//------------------------------------------------------------------------------
/*!
 * - ファイル: viewer_size.rs
 * - 概要: 専用画面の種類ごとに通常外寸と最大化状態を記憶します。
 * - バージョン: 01.02.00
 * - 作成日: 2026/12/21
 * - 制作者: Shunji Ogawa
 * - 著作権: Copyright (c) 2026 EnterSystem CO.,LTD.
 *
 * ライセンス:
 *
 * SPDX-License-Identifier: Apache-2.0
 * 本ファイルには Apache License, Version 2.0 が適用されます。
 * ライセンス全文はプロジェクトルートの LICENSE を参照してください。
 * <https://www.apache.org/licenses/LICENSE-2.0>
 *
 * 会社名: EnterSystem
 *
 */
//------------------------------------------------------------------------------

use crate::settings::{self, WindowSize};
use std::{
	cell::Cell,
	io,
	path::{Path, PathBuf},
	sync::{Mutex, MutexGuard, PoisonError},
};
use windows_sys::Win32::{
	Foundation::HWND,
	Graphics::Gdi as gdi,
	UI::{Shell, WindowsAndMessaging as wm},
};

/// 同種の画面では開いたファイルや接続先を問わず寸法を共有します。
#[derive(Clone, Copy)]
pub(super) enum Kind {
	/// 単一画像。
	Image,
	/// 画像一覧。
	Gallery,
	/// PDF 文書。
	Pdf,
	/// Markdown 文書。
	Markdown,
	/// HTML 編集。
	Html,
	/// バイナリ編集。
	Hex,
	/// 動画再生。
	Video,
	/// 音声再生。
	Audio,
	/// スクリーンショット編集。
	Capture,
	/// SSH 端末。
	Terminal,
}

/// Kind の順で個別に読み書きする設定ファイルです。
const FILES: [&str; 10] = [
	"image-window.ini",
	"gallery-window.ini",
	"pdf-window.ini",
	"markdown-window.ini",
	"html-window.ini",
	"hex-window.ini",
	"video-window.ini",
	"audio-window.ini",
	"capture-window.ini",
	"terminal-window.ini",
];

/// UI スレッドと起動側で受け渡す値です。
pub(crate) type Sizes = [Option<WindowSize>; FILES.len()];

thread_local! {
	/// 主画面と同一の UI スレッドで動く画面の最後に閉じた値です。
	static CURRENT: Cell<Sizes> = const { Cell::new([None; FILES.len()]) };
}

/// 端末専用の UI スレッド間で最後に閉じた値を共有します。
static TERMINAL: Mutex<Option<WindowSize>> = Mutex::new(None);

//------------------------------------------------------------------------------
/** 端末寸法を借ります。値の取得・代入中だけ保持し、Win32 呼び出しや I/O の前に解放します。 */
//------------------------------------------------------------------------------
fn terminal_size() -> MutexGuard<'static, Option<WindowSize>> {
	TERMINAL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 起動側だけで所有し、読み込みに失敗した設定は保存先から除きます。
pub(crate) struct Settings {
	/// ファイルごとの保存先と初期値です。
	entries: [Option<(PathBuf, Option<WindowSize>)>; FILES.len()],
}

impl Settings {
	//------------------------------------------------------------------------------
	/** 起動側で base と同じフォルダから読み込みます。設定先がなければセッション内だけで使用します。 */
	//------------------------------------------------------------------------------
	pub(crate) fn load(base: Option<&Path>) -> Self {
		let entries = FILES.map(|name| {
			let path = base?.with_file_name(name);
			let saved = crate::load_optional_size(&path).ok()?;
			Some((path, saved))
		});
		Self { entries }
	}

	//------------------------------------------------------------------------------
	/** UI へコピーする初期寸法を返します。未作成または破損時は画面本来の寸法を使います。 */
	//------------------------------------------------------------------------------
	pub(crate) fn initial(&self) -> Sizes {
		self.entries
			.each_ref()
			.map(|entry| entry.as_ref().and_then(|(_, size)| *size))
	}

	//------------------------------------------------------------------------------
	/** 起動側で変更のある sizes だけを保存し、他の保存を試してから最初の失敗を返します。 */
	//------------------------------------------------------------------------------
	pub(crate) fn save(self, sizes: Sizes) -> io::Result<()> {
		let mut result = Ok(());
		// 未使用の画面や別プロセスの記録を上書きしない。
		for (entry, size) in self.entries.into_iter().zip(sizes) {
			// 読めた設定と初回保存だけが対象。
			if let (Some((path, before)), Some(after)) = (entry, size)
				&& before != Some(after)
			{
				result = result.and(settings::save_window(&path, after));
			}
		}
		result
	}
}

//------------------------------------------------------------------------------
/** UI の起動前に initial を適用し、run の正常終了後に結果と閉じた各画面の寸法を返します。 */
//------------------------------------------------------------------------------
pub(crate) fn session<T>(
	initial: Sizes,
	run: impl FnOnce() -> io::Result<T>,
) -> io::Result<(T, Sizes)> {
	let terminal = Kind::Terminal as usize;
	*terminal_size() = initial[terminal];
	CURRENT.set(initial);
	let value = run()?;
	let mut sizes = CURRENT.get();
	sizes[terminal] = *terminal_size();
	Ok((value, sizes))
}

//------------------------------------------------------------------------------
/** UI 上で window の通常外寸と最大化状態を index に記録します。取得失敗や対象外の番号では以前の値を維持します。 */
//------------------------------------------------------------------------------
fn record(window: HWND, index: usize) {
	// ウィンドウから通常外寸を取得できなければ前の記録を維持する。
	let Some(mut size) = super::placement_of(window) else {
		return;
	};
	// 次に開く画面のモニターで配置を決めるため、位置は記録しない。
	size.position = None;
	// 独立した端末スレッドの記録を他の端末と起動側から参照できるようにする。
	if index == Kind::Terminal as usize {
		*terminal_size() = Some(size);
		return;
	}
	let mut sizes = CURRENT.get();
	// 登録済みの種類に対してだけ値を更新する。
	if let Some(slot) = sizes.get_mut(index) {
		*slot = Some(size);
		CURRENT.set(sizes);
	}
}

//------------------------------------------------------------------------------
/**
 * 登録した画面の破棄時に外寸を保存し、後続の処理へ通知を渡します。
 *
 * # Safety
 *
 * UI スレッド上の Windows から受けた window、msg、word、param と登録時の id、index のみを渡します。
 * index は整数であり、画面や Rust の参照を保持しません。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn observe(
	window: HWND,
	msg: u32,
	word: usize,
	param: isize,
	id: usize,
	index: usize,
) -> isize {
	// SAFETY: 通知中に有効な自画面のスタイルだけを照会する。
	if msg == wm::WM_DESTROY
		&& unsafe { wm::GetWindowLongW(window, wm::GWL_STYLE) } as u32 & wm::WS_THICKFRAME != 0
	{
		record(window, index);
	}
	// コールバックを同じ登録番号で解除する。
	if msg == wm::WM_NCDESTROY {
		// SAFETY: ウィンドウが失効する前に自分の登録だけを解除する。
		unsafe {
			Shell::RemoveWindowSubclass(window, Some(observe), id);
		}
	}
	// SAFETY: OS からの通知を同期中にそのまま次の処理へ渡す。
	unsafe { Shell::DefSubclassProc(window, msg, word, param) }
}

impl Kind {
	//------------------------------------------------------------------------------
	/** 全画面表示に入る直前の window を UI スレッドで記録します。全画面のまま終了してもこの値を使います。 */
	//------------------------------------------------------------------------------
	pub(super) fn before_fullscreen(self, window: HWND) {
		record(window, self as usize);
	}

	//------------------------------------------------------------------------------
	/** UI 所有の未表示 window に保存外寸を適用し初回表示命令を返します。未保存・失敗時は通常表示します。 */
	//------------------------------------------------------------------------------
	pub(super) fn prepare(self, window: HWND) -> wm::SHOW_WINDOW_CMD {
		let index = self as usize;
		// SAFETY: 同一スレッドの生成済み画面に整数だけを登録し、破棄時に解除する。
		unsafe {
			Shell::SetWindowSubclass(window, Some(observe), 1, index);
		}
		// 端末は最後に閉じた接続の寸法をスレッドをまたいで参照する。
		let saved = if index == Kind::Terminal as usize {
			*terminal_size()
		} else {
			CURRENT.get()[index]
		};
		// 初回は既存の配置を保つ。
		let Some(size) = saved else {
			return wm::SW_SHOW;
		};
		let mut info = gdi::MONITORINFO {
			cbSize: size_of::<gdi::MONITORINFO>() as u32,
			..Default::default()
		};
		// SAFETY: 生成時に親と同じモニターに配置した未表示画面から作業領域を同期取得する。
		unsafe {
			let display = gdi::MonitorFromWindow(window, gdi::MONITOR_DEFAULTTONEAREST);
			// 作業領域が不明なら作成時の配置を維持する。
			if gdi::GetMonitorInfoW(display, &mut info) == 0 {
				return wm::SW_SHOW;
			}
			let area = info.rcWork;
			let width = size.width.min(area.right - area.left);
			let height = size.height.min(area.bottom - area.top);
			// 作業領域の中央に収め、最大化解除時も画面外に出さない。
			if wm::SetWindowPos(
				window,
				std::ptr::null_mut(),
				area.left + (area.right - area.left - width) / 2,
				area.top + (area.bottom - area.top - height) / 2,
				width,
				height,
				wm::SWP_NOZORDER | wm::SWP_NOACTIVATE | wm::SWP_NOOWNERZORDER,
			) == 0
			{
				return wm::SW_SHOW;
			}
		}
		// 最小化したまま開かない。
		if size.maximized {
			wm::SW_SHOWMAXIMIZED
		} else {
			wm::SW_SHOW
		}
	}
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: address.rs
 * - 概要: アドレス欄の移動先を非同期で確認します。
 * - バージョン: 01.04.02
 * - 作成日: 2026/12/17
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
use super::{Entry, Key, Screen, frame::check, list, status, tabs, view};
use std::{
	ffi::OsString,
	io,
	os::windows::ffi::{OsStrExt, OsStringExt},
	path::PathBuf,
};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::SystemServices::{MK_CONTROL, MK_SHIFT};
use windows_sys::Win32::UI::{
	Controls as cc, Input::KeyboardAndMouse as kb, Shell, WindowsAndMessaging as wm,
};

//------------------------------------------------------------------------------
/** UI スレッドで作成済みのアドレス欄に、クリックの判定を登録します。失敗時に入力内容は変えません。 */
//------------------------------------------------------------------------------
pub(super) fn attach(field: HWND) -> io::Result<()> {
	// SAFETY: このスレッドが所有する編集欄に判定用の整数だけを持たせます。
	check(unsafe { Shell::SetWindowSubclass(field, Some(click), 1, 0) })
}

//------------------------------------------------------------------------------
/**
 * フォーカスを得た最初の左クリックだけ、標準のマウス処理後にパス全体を選択します。
 * 既に編集中のクリック、ドラッグ選択、キャンセル時には標準の結果を残します。
 *
 * # Safety
 * アドレス欄の所有スレッドで OS から受け取ったサブクラス通知に対してのみ使用します。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn click(
	field: HWND,
	msg: u32,
	w: WPARAM,
	l: LPARAM,
	id: usize,
	first: usize,
) -> LRESULT {
	// SAFETY: 既存のサブクラスに値だけを登録し、選択位置の出力先は同期呼出中だけ貸します。
	unsafe {
		match msg {
			wm::WM_LBUTTONDOWN => {
				let activate = kb::GetFocus() != field && w & (MK_SHIFT | MK_CONTROL) as usize == 0;
				Shell::SetWindowSubclass(field, Some(click), id, usize::from(activate));
			}
			wm::WM_LBUTTONUP if first != 0 => {
				Shell::SetWindowSubclass(field, Some(click), id, 0);
				let result = Shell::DefSubclassProc(field, msg, w, l);
				// 入力先が変わっていたら選択範囲に触れない
				if kb::GetFocus() == field {
					let (mut start, mut end) = (0u32, 0u32);
					wm::SendMessageW(
						field,
						cc::EM_GETSEL,
						&raw mut start as usize,
						&raw mut end as isize,
					);
					// ドラッグで指定済みの範囲を全選択で上書きしない
					if start == end {
						wm::SendMessageW(field, cc::EM_SETSEL, 0, -1);
					}
				}
				return result;
			}
			wm::WM_KILLFOCUS | wm::WM_CAPTURECHANGED | wm::WM_CANCELMODE if first != 0 => {
				Shell::SetWindowSubclass(field, Some(click), id, 0);
			}
			wm::WM_NCDESTROY => {
				Shell::RemoveWindowSubclass(field, Some(click), id);
			}
			_ => {}
		}
		Shell::DefSubclassProc(field, msg, w, l)
	}
}

/// 移動先の確認中も現在の一覧とタブを維持します。
#[derive(Default)]
pub(super) struct Navigation {
	/// キャンセル済みの結果を識別する連番。
	serial: u64,
	/// 最後に確定された入力だけが画面を変更できます。
	request: Option<Request>,
}

/// Enter を押した時点の対象。
struct Request {
	/// 元のペイン、タブと世代。
	source: Key,
	/// 編集再開の検出に使う元の入力。
	text: OsString,
	/// 表示中のフォルダを基準とした移動先。
	path: PathBuf,
	/// 列挙キューに投入済みかどうか。
	sent: bool,
}

impl Navigation {
	//------------------------------------------------------------------------------
	/** 現在の要求を破棄し、遅れて届く結果を無効にします。 */
	//------------------------------------------------------------------------------
	pub(super) fn cancel(&mut self) {
		self.request = None;
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドのアドレス欄を選択中のパスに戻します。失敗時もタブを維持します。
 */
//------------------------------------------------------------------------------
pub(super) fn restore(ui: &Screen) -> io::Result<()> {
	let pane = &ui.panes[ui.active];
	let text: Vec<_> = pane.tabs[pane.current]
		.path
		.as_os_str()
		.encode_wide()
		.chain([0])
		.collect();
	// SAFETY: 同期呼び出し中は終端付きバッファと子が有効
	check(unsafe { wm::SetWindowTextW(ui.address, text.as_ptr()) })
}

//------------------------------------------------------------------------------
/**
 * UI スレッドの編集内容を UTF-16 のまま取得し、空欄や取得失敗は空文字とします。
 */
//------------------------------------------------------------------------------
fn read(ui: &Screen) -> OsString {
	// SAFETY: 同一スレッドの編集欄を読み、終端を含む容量を渡す
	unsafe {
		let size = wm::GetWindowTextLengthW(ui.address) + 1;
		let mut buf = vec![0; size as usize];
		let n = wm::GetWindowTextW(ui.address, buf.as_mut_ptr(), size);
		OsString::from_wide(&buf[..n as usize])
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドの編集キーを処理し、消費した場合に true を返します。無効な入力では現在の場所を保持します。
 */
//------------------------------------------------------------------------------
pub(super) fn input(ui: &mut Screen, msg: &wm::MSG) -> io::Result<bool> {
	// 一覧やツリーに戻ったら未確定の入力を破棄し、表示中の場所と一致させる
	if msg.message == super::frame::COMMAND
		&& msg.hwnd == ui.frame.handle
		&& msg.wParam == (20 | ((wm::EN_KILLFOCUS as usize) << 16))
		&& ui.navigation.request.is_none()
	{
		let pane = &ui.panes[ui.active];
		// SAFETY: 同一スレッドの現在の入力先を参照し、再編集中の内容は変更しない
		let focus = unsafe { kb::GetFocus() };
		// 別の入力先に移った後の編集を妨げない
		if focus != ui.address
			&& !focus.is_null()
			&& read(ui) != pane.tabs[pane.current].path.as_os_str()
		{
			status::clear_notice(ui);
			view::sync(ui)?;
		}
		return Ok(true);
	}
	// 通常の編集と IME 処理は標準コントロールへ配送する
	if msg.hwnd != ui.address
		|| msg.message != wm::WM_KEYDOWN
		|| super::rename::composing(ui.address)
	{
		return Ok(false);
	}
	let key = super::keys::pressed(msg.wParam);
	match key.code {
		kb::VK_A if key.ctrl && !key.alt && !key.shift => {
			// SAFETY: 編集欄に全選択を指示する値だけを送る
			unsafe {
				wm::SendMessageW(ui.address, cc::EM_SETSEL, 0, -1);
			}
		}
		kb::VK_ESCAPE => {
			ui.navigation.cancel();
			restore(ui)?;
			// SAFETY: 現在の画面に属する一覧へ戻す
			unsafe {
				kb::SetFocus(ui.panes[ui.active].list);
			}
			status::clear_notice(ui);
			view::sync(ui)?;
		}
		kb::VK_RETURN => {
			ui.navigation.cancel();
			let text = read(ui);
			let pane = &ui.panes[ui.active];
			let t = ui.layout.language.labels();
			// 空欄を現在のパスに結合して誤って確定しない
			if text.is_empty() {
				status::notice(ui, t.address_error)?;
				return Ok(true);
			}
			// 相対入力を現在地から解決できない場合は移動を中止する
			let Ok(path) = std::path::absolute(pane.tabs[pane.current].path.join(&text)) else {
				status::notice(ui, t.address_error)?;
				return Ok(true);
			};
			request(ui, text, path)?;
		}
		_ => return Ok(false),
	}
	Ok(true)
}

//------------------------------------------------------------------------------
/**
 * キューに空きがあれば未送信の確認を投入し、満杯なら次のタイマーで再試行します。
 */
//------------------------------------------------------------------------------
pub(super) fn submit(ui: &mut Screen) {
	// 通常の一覧と別のペイン番号を予約する
	if let Some(req) = &mut ui.navigation.request
		&& !req.sent
	{
		let key = Key {
			pane: u64::MAX,
			tab: req.source.tab,
			generation: ui.navigation.serial,
		};
		req.sent = ui.scanner.request(key, req.path.clone());
	}
}

//------------------------------------------------------------------------------
/**
 * キーと入力が一致する成功結果だけを UI に反映します。失敗時は移動前の一覧と編集内容を残します。
 * 確認中に入力や表示先が変わった場合は、読み込み中の案内だけを解除します。
 */
//------------------------------------------------------------------------------
pub(super) fn finish(ui: &mut Screen, key: Key, result: io::Result<Vec<Entry>>) -> io::Result<()> {
	// 後から送った要求と別のタブを保護する
	if key.generation != ui.navigation.serial {
		return Ok(());
	}
	// 取り消された移動要求の結果を破棄する
	let Some(req) = ui.navigation.request.take() else {
		return Ok(());
	};
	// 入力やペインの世代が変わったら古い結果で移動しない
	if req.source != ui.panes[ui.active].key || req.text != read(ui) {
		status::clear_notice(ui);
		return status::sync(ui, true);
	}
	let t = ui.layout.language.labels();
	// 参照先の列挙失敗時も現在の一覧を維持する
	let Ok(entries) = result else {
		return status::notice(ui, t.address_error);
	};
	let pane = &mut ui.panes[ui.active];
	tabs::open(pane, req.path, false, ui.layout.language)?;
	// ロック時にタブ数の上限に達していれば、移動先を現在のタブに表示しない
	if pane.key == req.source {
		return status::notice(ui, t.address_error);
	}
	pane.pending = false;
	pane.entries = entries.into();
	list::refresh(pane, ui.layout.language)?;
	// SAFETY: 移動先の一覧は同じ UI スレッドの子
	unsafe {
		kb::SetFocus(pane.list);
	}
	status::clear_notice(ui);
	view::sync(ui)
}
//------------------------------------------------------------------------------
/** UI スレッドでお気に入りの絶対パスを表示し、移動を要求します。失敗時も元のタブを残します。 */
//------------------------------------------------------------------------------
pub(super) fn favorite(ui: &mut Screen, path: PathBuf) -> io::Result<()> {
	let text = path.as_os_str().to_owned();
	let buffer: Vec<_> = text.encode_wide().chain([0]).collect();
	ui.navigation.cancel();
	// SAFETY: 所有中の編集欄へ終端付きのパスを同期設定する。
	check(unsafe { wm::SetWindowTextW(ui.address, buffer.as_ptr()) })?;
	request(ui, text, path)
}

//------------------------------------------------------------------------------
/** 確定した表示値と移動先を所有し、要求元のタブと世代が有効な間だけ結果を反映します。 */
//------------------------------------------------------------------------------
fn request(ui: &mut Screen, text: OsString, path: PathBuf) -> io::Result<()> {
	ui.navigation.serial = ui
		.navigation
		.serial
		.checked_add(1)
		.ok_or_else(|| io::Error::other("世代上限"))?;
	ui.navigation.request = Some(Request {
		source: ui.panes[ui.active].key,
		text,
		path,
		sent: false,
	});
	status::notice(ui, ui.layout.language.labels().loading)?;
	submit(ui);
	Ok(())
}

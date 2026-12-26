//------------------------------------------------------------------------------
/*!
 * - ファイル: capture.rs
 * - 概要: 画面取得キーの登録、領域選択と編集画面の管理を行います
 * - バージョン: 01.06.00
 * - 作成日: 2026/12/19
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

mod editor;
mod note;
mod output;
mod select;

use super::{Screen, status, theme};
use output::{copy, save};
use std::{
	io,
	thread::{self, JoinHandle},
};
use windows_sys::Win32::{
	Foundation::HWND,
	UI::{Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
};

/// 選択範囲の画素を上から順に BGRA 形式で保持します
#[derive(Clone)]
struct Shot {
	/// 横の画素数です
	width: i32,
	/// 縦の画素数です
	height: i32,
	/// 各画素は青、緑、赤、不透明の4バイトです
	pixels: Vec<u8>,
}

/// 矩形選択を指示するグローバルキーとメニューの共通番号です
pub(super) const REGION: usize = 0x4710;
/// ウィンドウや子部品の選択を指示する共通番号です
pub(super) const OBJECT: usize = 0x4711;

/// 一つの主画面が所有する登録状態と、選択中・編集済みの画像です
pub(super) struct Session {
	/// キーを受け取る主画面です
	window: HWND,
	/// 自分で取得した登録だけを解除します
	registered: [bool; 2],
	/// 選択中も主画面の操作とファイル操作の完了処理を続けます
	selection: Option<JoinHandle<io::Result<Option<Shot>>>>,
	/// 次の取得時にも以前の編集内容を保持します
	editor: Option<editor::Editor>,
}

impl Drop for Session {
	//------------------------------------------------------------------------------
	/** UI スレッド上で登録済みのキーだけを解除し、別インスタンスの登録は維持します */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// 矩形とオブジェクトの両方について、登録時の成否と同じ順で後始末する
		for (id, owned) in [REGION, OBJECT].into_iter().zip(self.registered) {
			// この画面で取得したキーだけを解除し、他の登録を巻き込まない
			if owned {
				// SAFETY: 登録先のウィンドウと登録に使用した識別番号を使う
				unsafe {
					kb::UnregisterHotKey(self.window, id as i32);
				}
			}
		}
	}
}

impl Session {
	//------------------------------------------------------------------------------
	/** 主画面に二つのキーを独立に登録し、競合時はメニューからの操作を一覧の状態に併記します */
	//------------------------------------------------------------------------------
	pub(super) fn register(ui: &mut Screen) -> io::Result<Self> {
		let window = ui.frame.handle;
		let registered = [REGION, OBJECT].map(|id| {
			let modifiers =
				// オブジェクト選択だけ Shift を加え、長押しによる連続取得も防ぐ
				kb::MOD_CONTROL | kb::MOD_NOREPEAT | if id == OBJECT { kb::MOD_SHIFT } else { 0 };
			// SAFETY: 現在のスレッドの主画面を通知先にし、登録成功分だけを管理する
			unsafe {
				kb::RegisterHotKey(window, id as i32, modifiers, u32::from(kb::VK_SNAPSHOT)) != 0
			}
		});
		let session = Self {
			window,
			registered,
			selection: None,
			editor: None,
		};
		// 片方が競合しても使えるキーは残し、登録できなかったことを知らせる
		if !registered.into_iter().all(|v| v) {
			status::capture_unavailable(ui)?;
		}
		Ok(session)
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで編集入力または主画面の取得要求を処理し、既に選択中の重複要求は捨てます */
	//------------------------------------------------------------------------------
	pub(super) fn input(
		&mut self,
		ui: &mut Screen,
		msg: &wm::MSG,
		closing: bool,
	) -> io::Result<bool> {
		if !closing
			&& matches!(msg.message, wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK)
			&& let Some((width, height, pixels)) = super::editor::note_edit(ui, msg)
		{
			if editor::open(
				&mut self.editor,
				ui,
				Shot {
					width,
					height,
					pixels,
				},
			)
			.is_err()
			{
				status::notice(ui, ui.layout.language.labels().capture_error)?;
			}
			return Ok(true);
		}
		// 取得用のホットキーとメニュー操作を主画面で同じ処理にまとめる
		if msg.hwnd == self.window
			&& matches!(msg.message, wm::WM_HOTKEY | super::frame::COMMAND)
			&& matches!(msg.wParam, REGION | OBJECT)
		{
			// 終了中や範囲選択中に二つ目の選択画面を起動しない
			if !closing && self.selection.is_none() {
				let t = ui.layout.language.labels();
				let object = msg.wParam == OBJECT;
				// ウィンドウ指定と矩形指定で異なる確定方法を案内する
				let hint = if object {
					t.capture_object_hint
				} else {
					t.capture_region_hint
				};
				let dark = theme::dark();
				match thread::Builder::new()
					.name("capture".into())
					.spawn(move || {
						theme::set(dark);
						select::run(object, hint)
					}) {
					Ok(job) => self.selection = Some(job),
					Err(_) => status::notice(ui, t.capture_error)?,
				}
			}
			return Ok(true);
		}
		Ok(editor::input(&mut self.editor, msg, ui))
	}

	//------------------------------------------------------------------------------
	/** 終了時には確定した画像の保存だけが完了するまで待ちます */
	//------------------------------------------------------------------------------
	pub(super) fn saving(&self) -> bool {
		output::saving()
	}

	//------------------------------------------------------------------------------
	/** UI タイマーで完了済みの画像変換、選択と保存を回収します。取消時には新しい画面を作りません */
	//------------------------------------------------------------------------------
	pub(super) fn poll(&mut self, ui: &mut Screen, closing: bool) -> io::Result<()> {
		let t = ui.layout.language.labels();
		// 終了時に編集画面へ変換結果を反映しない
		if !closing && let Some(editor) = &self.editor {
			editor.poll_resize();
		}
		// 保存の完了は編集画面を閉じた後でも回収し、結果を通知する
		if let Some(result) = output::completed() {
			match result {
				Ok(path) => {
					// 保存先を表示中の一覧に新しい画像を反映する
					if let Some(parent) = path.parent() {
						super::reconcile(ui, Some(parent), None)?;
					}
					status::notice(ui, t.capture_saved)?;
				}
				Err(e) => status::notice(ui, &format!("{} ({e})", t.capture_error))?,
			}
		}
		// 選択の終了を確認してから回収し、終了処理中には新しいタブを開かない
		if self.selection.as_ref().is_some_and(JoinHandle::is_finished)
			&& let Some(job) = self.selection.take()
			&& !closing
		{
			let result = job
				.join()
				.unwrap_or_else(|_| Err(io::ErrorKind::Other.into()))
				.and_then(|shot| {
					shot.map(|image| {
						// SAFETY: 選択スレッドの終了後に、UI スレッドが所有する主画面だけを操作する
						unsafe {
							// 最小化した主画面に編集画面が隠れないよう、取得確定後に復元する
							if wm::IsIconic(self.window) != 0 {
								wm::ShowWindow(self.window, wm::SW_RESTORE);
							}
						}
						editor::open(&mut self.editor, ui, image)
					})
					.transpose()
				});
			match result {
				Ok(_) => (),
				Err(e) => status::notice(ui, &format!("{} ({e})", t.capture_error))?,
			}
		}
		Ok(())
	}
}

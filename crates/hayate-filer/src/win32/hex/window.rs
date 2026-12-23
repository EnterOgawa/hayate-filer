//------------------------------------------------------------------------------
/*!
 * - ファイル: window.rs
 * - 概要: バイナリエディターの表示部品と入力を主画面から分離します。
 * - バージョン: 01.04.00
 * - 作成日: 2026/12/18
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

use super::{Editor, Labels, Model, Request, Screen, State, frame, grid, wide};
use crate::win32::{keys, view::place};
use std::{io, path::Path};
use windows_sys::{
	Win32::{
		Foundation::{HWND, RECT},
		System::SystemServices::{SS_CENTERIMAGE, SS_NOPREFIX, SS_NOTIFY},
		UI::{Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
	},
	core::w,
};

const GRID: usize = 1300;
const ADDRESS: usize = 1301;
const GO: usize = 1302;
const SAVE: usize = 1303;
const UNDO: usize = 1304;
const REDO: usize = 1309;

//------------------------------------------------------------------------------
/** 編集画面の Ctrl との組み合わせをボタンと共通の操作番号に変換します。 */
//------------------------------------------------------------------------------
fn shortcut(code: u16, ctrl: bool) -> Option<usize> {
	match (ctrl, code) {
		(true, 0x47) => Some(GO),
		(true, 0x53) => Some(SAVE),
		(true, 0x59) => Some(REDO),
		(true, 0x5a) => Some(UNDO),
		_ => None,
	}
}


/// 編集画面のハンドルはすべて同一 UI スレッドで生成し、親の破棄で解放します。
pub(super) struct Window {
	/// 子とフォントの所有者です。
	pub frame: frame::Frame,
	/// 表示と移動で共有する可視行数・列数です。
	pub layout: grid::Layout,
	/// 16進数と文字列を描画する子です。
	pub grid: HWND,
	/// ジャンプ先の入力欄です。
	address: HWND,
	/// アドレスの見出しです。
	label: HWND,
	/// 入力した位置へ移動するボタンです。
	go: HWND,
	/// 明示的な保存要求です。
	save: HWND,
	/// 最後に変更したバイトを戻します。
	undo: HWND,
	/// 取り消した入力を再適用するボタンです。
	redo: HWND,
	/// 状態とエラーの表示欄です。
	status: HWND,
	/// 入力方法の案内です。
	hint: HWND,
	/// 基数の案内です。
	base: HWND,
	/// 変更マークを除いたタイトルです。
	title: String,
}

//------------------------------------------------------------------------------
/** UI 所有の control に text を同期的に表示します。渡した文字列は呼び出し後に破棄します。 */
//------------------------------------------------------------------------------
fn set_text(control: HWND, text: &str) {
	// SAFETY: 呼び出し中だけ終端付き UTF-16 を貸し、コントロール側で複製する。
	unsafe {
		wm::SetWindowTextW(control, wide(text).as_ptr());
	}
}

impl Window {
	//------------------------------------------------------------------------------
	/** ui を所有者として path の編集画面を作ります。失敗時は生成済みの子ごと親を破棄します。 */
	//------------------------------------------------------------------------------
	pub fn new(ui: &Screen, path: &Path) -> io::Result<Self> {
		let t = ui.layout.language.labels();
		let name = path.file_name().unwrap_or_default().to_string_lossy();
		let title = format!(
			"{} — {} — {name}  ({})",
			t.hex_title,
			crate::TITLE,
			path.parent().unwrap_or(path).display()
		);
		let u = ui.frame.px.max(12);
		let frame = frame::popup(&ui.frame, "HayateFiler.Hex", &title, 66 * u, 44 * u)?;
		// SAFETY: 作成した親の通常のサイズ変更を許し、主画面が所有するアイコンを借用する。
		unsafe {
			let hwnd = frame.handle;
			let style = wm::GetWindowLongW(hwnd, wm::GWL_STYLE) as u32;
			wm::SetWindowLongW(
				hwnd,
				wm::GWL_STYLE,
				(style | wm::WS_THICKFRAME | wm::WS_MAXIMIZEBOX | wm::WS_CLIPCHILDREN) as i32,
			);
			wm::SetWindowPos(
				hwnd,
				std::ptr::null_mut(),
				0,
				0,
				0,
				0,
				wm::SWP_NOMOVE
					| wm::SWP_NOSIZE
					| wm::SWP_NOZORDER
					| wm::SWP_NOACTIVATE
					| wm::SWP_FRAMECHANGED,
			);
			// 主画面のアイコンを借りられるときだけ編集画面にも設定する。
			if let Some(icons) = &ui.icons {
				wm::SendMessageW(
					hwnd,
					wm::WM_SETICON,
					wm::ICON_SMALL as usize,
					icons.title() as isize,
				);
			}
		}
		let label =
			|id, text| frame::child(&frame, w!("STATIC"), text, SS_CENTERIMAGE | SS_NOPREFIX, id);
		let button = |id, text| frame::child(&frame, w!("BUTTON"), text, wm::WS_TABSTOP, id);
		let address = frame::child(
			&frame,
			w!("EDIT"),
			"0x0",
			wm::WS_BORDER | wm::WS_TABSTOP | wm::ES_AUTOHSCROLL as u32,
			ADDRESS,
		)?;
		// SAFETY: この入力欄に貼り付けても読み取り用配列を超えないようにする。
		unsafe {
			wm::SendMessageW(address, cc::EM_SETLIMITTEXT, 48, 0);
		}
		let grid = frame::child(
			&frame,
			w!("STATIC"),
			"",
			SS_NOTIFY | wm::WS_TABSTOP | wm::WS_VSCROLL | wm::WS_BORDER,
			GRID,
		)?;
		grid::attach(grid)?;
		let mut window = Self {
			grid,
			address,
			title,
			label: label(1306, t.hex_address)?,
			base: label(1307, t.hex_address_hint)?,
			go: button(GO, t.hex_jump)?,
			undo: button(UNDO, t.hex_undo)?,
			redo: button(REDO, t.hex_redo)?,
			save: button(SAVE, t.hex_save)?,
			hint: label(1308, t.hex_hint)?,
			status: label(1305, t.hex_loading)?,
			layout: grid::Layout::measure(grid, u),
			frame,
		};
		window.arrange()?;
		Ok(window)
	}

	//------------------------------------------------------------------------------
	/** クライアント領域に合わせてツール列とグリッドを配置します。失敗時にデータは変更しません。 */
	//------------------------------------------------------------------------------
	fn arrange(&mut self) -> io::Result<()> {
		let mut rect = RECT::default();
		// SAFETY: UI 所有の親から呼び出し元の矩形へ書き出す。
		frame::check(unsafe { wm::GetClientRect(self.frame.handle, &mut rect) })?;
		let u = self.frame.px.max(12);
		let w = rect.right;
		let h = rect.bottom;
		let pad = u / 2;
		let btn = 6 * u;
		let edit = (w - 4 * btn - 8 * u).clamp(6 * u, 14 * u);
		let jump = 5 * u + edit + pad;
		place(self.label, pad, pad, 4 * u, 2 * u)?;
		place(self.address, 5 * u, pad + 2, edit, 2 * u - 4)?;
		place(self.go, jump, pad, btn, 2 * u)?;
		let start = (w - 3 * (btn + pad)).max(jump + btn + pad);
		place(
			self.base,
			jump + btn + pad,
			pad,
			(start - jump - btn - u).max(0),
			2 * u,
		)?;
		place(self.undo, start, pad, btn, 2 * u)?;
		place(self.redo, start + btn + pad, pad, btn, 2 * u)?;
		place(self.save, start + 2 * (btn + pad), pad, btn, 2 * u)?;
		place(self.grid, pad, 3 * u, (w - u).max(1), (h - 7 * u).max(1))?;
		place(self.status, u, h - 4 * u, (w - 2 * u).max(1), 2 * u)?;
		place(self.hint, u, h - 2 * u, (w - 2 * u).max(1), 2 * u)?;
		self.layout = grid::Layout::measure(self.grid, u);
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 非表示または最小化中なら元に戻し、グリッドへ入力を移します。 */
	//------------------------------------------------------------------------------
	pub fn focus(&self) {
		// SAFETY: 生成済みの親と同一スレッドのグリッドだけにフォーカスを設定する。
		unsafe {
			let h = self.frame.handle;
			wm::ShowWindow(
				h,
				// 初回表示だけ種類別の外寸を適用する。
				if wm::IsWindowVisible(h) == 0 {
					crate::win32::viewer_size::Kind::Hex.prepare(h)
				// 最小化した既存の画面は現在の寸法に戻す。
				} else if wm::IsIconic(h) != 0 {
					wm::SW_RESTORE
				} else {
					wm::SW_SHOW
				},
			);
			wm::SetForegroundWindow(h);
			kb::SetFocus(self.grid);
		}
	}

	//------------------------------------------------------------------------------
	/** 編集状態に合わせ、現在位置、バイト長、変更数、操作の可否を反映します。 */
	//------------------------------------------------------------------------------
	pub fn update(&self, m: &Model, t: &Labels, state: &State, writable: bool, notice: &str) {
		self.position(m, t, state, writable, notice);
		let dirty = !m.changes.is_empty();
		let idle = *state == State::Idle;
		set_text(
			self.frame.handle,
			&format!("{}{}", if dirty { "* " } else { "" }, self.title),
		);
		// SAFETY: UI スレッドが所有する子の操作可否だけを変更する。
		unsafe {
			kb::EnableWindow(self.save, i32::from(idle && writable && dirty));
			kb::EnableWindow(self.undo, i32::from(idle && writable && m.can_undo()));
			kb::EnableWindow(self.redo, i32::from(idle && writable && m.can_redo()));
			kb::EnableWindow(self.go, i32::from(m.len > 0 && *state != State::Saving));
		}
	}

	//------------------------------------------------------------------------------
	/** カーソルに連動する状態欄とアドレスだけを更新し、入力中の文字列は保持します。 */
	//------------------------------------------------------------------------------
	fn position(&self, m: &Model, t: &Labels, state: &State, writable: bool, notice: &str) {
		let info = match state {
			State::Opening | State::Reading => t.hex_loading,
			State::Saving => t.hex_saving,
			_ => notice,
		};
		// 書込権限が判明する前に読取専用と表示しない。
		let ro = if !writable && *state != State::Opening {
			t.hex_readonly
		} else {
			""
		};
		let address = format!("0x{:016X}", m.cursor);
		let text = format!(
			"{address}     {} {} B     {} {}     {ro}  {info}",
			t.hex_size,
			m.len,
			t.hex_changes,
			m.changes.len()
		);
		set_text(
			self.status,
			// 失敗時はアドレス情報より診断を優先して表示する。
			if *state == State::Failed { info } else { &text },
		);
		// SAFETY: 子の所有者は現在の UI スレッド。入力途中のアドレスを上書きしない。
		unsafe {
			// 入力中の移動先を現在位置で上書きしない。
			if kb::GetFocus() != self.address {
				set_text(self.address, &address);
			}
		}
	}
}

impl Editor {
	//------------------------------------------------------------------------------
	/** アドレスの書式とファイル境界を検査し、無効な場合はカーソル位置を維持します。 */
	//------------------------------------------------------------------------------
	fn jump(&mut self) {
		let mut buf = [0u16; 49];
		// SAFETY: 入力長の上限に終端一文字を加えた配列を貸す。
		let len =
			unsafe { wm::GetWindowTextW(self.window.address, buf.as_mut_ptr(), buf.len() as i32) };
		let text = String::from_utf16_lossy(&buf[..len as usize]);
		// 文書内の有効なバイト位置に限ってカーソルを移す。
		if let Some(pos) = super::model::address(&text, self.model.len) {
			self.locate(pos);
		} else {
			self.notice = self.t.hex_invalid.to_owned();
			self.address_focus();
		}
	}

	//------------------------------------------------------------------------------
	/** ジャンプ欄を全選択して次の入力で置き換えられるようにします。 */
	//------------------------------------------------------------------------------
	fn address_focus(&self) {
		// SAFETY: 自身の編集欄に選択範囲だけを送る。
		unsafe {
			kb::SetFocus(self.window.address);
			wm::SendMessageW(self.window.address, cc::EM_SETSEL, 0, -1);
		}
	}

	//------------------------------------------------------------------------------
	/** pos をファイル内に制限し、グリッドへの入力を再開します。 */
	//------------------------------------------------------------------------------
	fn locate(&mut self, pos: u64) {
		let l = self.window.layout;
		self.model.locate(pos, l.cols, l.rows);
		// SAFETY: 移動先はこの画面のグリッド。
		unsafe {
			kb::SetFocus(self.window.grid);
		}
	}

	//------------------------------------------------------------------------------
	/** 行スクロール後もカーソルを可視範囲に保ちます。 */
	//------------------------------------------------------------------------------
	fn scroll(&mut self, top: u64) {
		let l = self.window.layout;
		self.model.top = top.min(self.model.last_top(l.cols, l.rows)) * l.cols;
		let pos = self
			.model
			.cursor
			.clamp(self.model.top, self.model.top + l.cols * l.rows - 1);
		self.locate(pos);
	}

	//------------------------------------------------------------------------------
	/** 操作番号を処理します。履歴操作は入出力待ちでない書き込み可能時に限り、復元した入力桁を保持します。 */
	//------------------------------------------------------------------------------
	fn command(&mut self, id: usize) {
		let l = self.window.layout;
		match id {
			GO => self.jump(),
			UNDO | REDO if self.state == State::Idle && self.writable => {
				// 同じ表示範囲を基準に履歴を指定方向へ一段だけ進める。
				if id == UNDO {
					self.model.undo(l.cols, l.rows);
				} else {
					self.model.redo(l.cols, l.rows);
				}
				// SAFETY: 現在の UI スレッドが所有するグリッドへ入力を戻す。
				unsafe {
					kb::SetFocus(self.window.grid);
				}
			}
			SAVE if self.state == State::Idle
				&& self.writable
				&& !self.model.changes.is_empty() =>
			{
				self.send(Request::Save(self.model.changes.clone()), State::Saving);
				self.locate(self.model.cursor);
			}
			_ => {}
		}
	}

	//------------------------------------------------------------------------------
	/** ナビゲーションと16進入力を処理し、可視データの再構築が不要な場合に真を返します。 */
	//------------------------------------------------------------------------------
	fn key(&mut self, code: u16, ctrl: bool) -> bool {
		let l = self.window.layout;
		let p = self.model.cursor;
		let pos = match code {
			kb::VK_LEFT => p.saturating_sub(1),
			kb::VK_RIGHT => p + 1,
			kb::VK_UP => p.saturating_sub(l.cols),
			kb::VK_DOWN => p + l.cols,
			kb::VK_PRIOR => p.saturating_sub(l.cols * l.rows),
			kb::VK_NEXT => p + l.cols * l.rows,
			kb::VK_HOME if ctrl => 0,
			kb::VK_END if ctrl => self.model.len.saturating_sub(1),
			kb::VK_HOME => p / l.cols * l.cols,
			kb::VK_END => p / l.cols * l.cols + l.cols - 1,
			_ => {
				let digit = match code {
					0x30..=0x39 => code - 0x30,
					0x41..=0x46 => code - 0x41 + 10,
					0x60..=0x69 => code - 0x60,
					_ => return true,
				};
				// 修飾なしで変更可能なデータだけを編集し、履歴上限も通知する。
				if !ctrl
					&& self.writable
					&& self.state == State::Idle
					&& let Some(&b) = self.page.get(p.saturating_sub(self.start) as usize)
					&& !self.model.digit(b, digit as u8, l.cols, l.rows)
				{
					self.notice = self.t.hex_limit.to_owned();
				}
				return false;
			}
		};
		self.locate(pos);
		true
	}

	//------------------------------------------------------------------------------
	/** 編集画面の通知を処理し、閉じる要求なら真を返します。スクロール先は所有グリッドからのみ受け付けます。 */
	//------------------------------------------------------------------------------
	pub(super) fn input(&mut self, msg: &wm::MSG) -> bool {
		let l = self.window.layout;
		let grid = self.window.grid;
		let key = keys::pressed(msg.wParam);
		let down = msg.message == wm::WM_KEYDOWN;
		let action = shortcut(key.code, key.ctrl);
		// 閉じるボタンと Esc を同じ破棄確認へ渡す。
		if (msg.message == frame::COMMAND && msg.wParam == 2) || (down && key.code == kb::VK_ESCAPE)
		{
			return true;
		}
		let locked = matches!(self.state, State::Saving | State::Opening | State::Failed);
		let mut handled = true;
		let mut cursor_only = false;
		// 編集を止めている間も寸法変更は受け付け、グリッドの移動と値の入力を区別する。
		match msg.message {
			frame::RESIZE => {
				let low = self.model.low;
				// 配置成功後の列数と行数で表示位置を再計算する。
				if self.window.arrange().is_ok() {
					let layout = self.window.layout;
					self.model
						.locate(self.model.cursor, layout.cols, layout.rows);
					self.model.low = low;
				}
			}
			frame::COMMAND if matches!(msg.wParam, GO | UNDO | REDO | SAVE) && !locked => {
				self.notice.clear();
				self.command(msg.wParam);
			}
			wm::WM_KEYDOWN if action.is_some() && !locked => {
				self.notice.clear();
				// 割り当て済みのキーをボタンと同じ操作に振り分ける。
				if let Some(id) = action {
					// キーでのジャンプは移動先を入力する段階から始める。
					if id == GO {
						self.address_focus();
					} else {
						self.command(id);
					}
				}
			}
			wm::WM_KEYDOWN
				if msg.hwnd == self.window.address && key.code == kb::VK_RETURN && !locked =>
			{
				self.notice.clear();
				self.jump();
			}
			wm::WM_KEYDOWN if msg.hwnd == grid && key.code != kb::VK_TAB && !locked => {
				self.notice.clear();
				cursor_only = self.key(key.code, key.ctrl);
			}
			wm::WM_LBUTTONDOWN if msg.hwnd == grid && !locked => {
				cursor_only = true;
				// データ欄のクリックでも末尾より後ろの空き領域は選ばない。
				if let Some(offset) =
					l.hit(msg.lParam as i16 as i32, (msg.lParam >> 16) as i16 as i32)
					&& self.model.top + offset < self.model.len
				{
					self.notice.clear();
					self.locate(self.model.top + offset);
				}
			}
			wm::WM_MOUSEWHEEL if !locked => {
				let delta = (msg.wParam >> 16) as i16;
				self.scroll(
					(self.model.top / l.cols).saturating_add_signed(-3 * i64::from(delta) / 120),
				);
			}
			grid::SCROLL if !locked && msg.hwnd == grid => {
				self.scroll(msg.wParam as u64);
			}
			_ => handled = false,
		}
		// 表示中のデータだけで移動できれば位置表示の更新で済ませる。
		if cursor_only && grid::move_cursor(grid, l, &self.model) {
			self.window.position(
				&self.model,
				self.t,
				&self.state,
				self.writable,
				&self.notice,
			);
		// 編集やページ移動を伴う場合は表示中のデータも更新する。
		} else if handled {
			self.refresh();
		// 自前の操作通知を標準処理に二重配送しない。
		} else if msg.message != frame::COMMAND {
			// SAFETY: 只今の UI スレッドに届いた所有画面のメッセージだけを標準手順へ渡す。
			unsafe {
				// Tab 移動をダイアログ処理が消費した場合は再送しない。
				if !down
					|| key.code != kb::VK_TAB
					|| wm::IsDialogMessageW(self.window.frame.handle, msg) == 0
				{
					wm::TranslateMessage(msg);
					wm::DispatchMessageW(msg);
				}
			}
		}
		false
	}
}

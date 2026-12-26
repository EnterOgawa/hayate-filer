//------------------------------------------------------------------------------
/*!
 * - ファイル: dialog.rs
 * - 概要: 表の作成とセルの編集
 * - バージョン: 01.06.01
 * - 作成日: 2026/12/25
 * - 制作者: Shunji Ogawa
 * - 著作権: Copyright (c) 2026 EnterSystem CO.,LTD.
 *
 * ライセンス:
 * SPDX-License-Identifier: Apache-2.0
 * 本ファイルには Apache License, Version 2.0 が適用されます。
 * <https://www.apache.org/licenses/LICENSE-2.0>
 *
 * 会社名: EnterSystem
 */
//------------------------------------------------------------------------------

use super::*;
use crate::win32::{
	editor::{Action, Click, Editor, clipboard, dispatch, grid},
	keys, theme,
	workset_dialog::with_modal_owner,
};
use std::ptr::null_mut;
use windows_sys::Win32::{
	Foundation::{POINT, RECT},
	Graphics::Gdi as g,
};

/// 親の本文が子 HWND を所有し、ページと元の表を固定してセルを編集します
pub(in crate::win32::editor) struct Inline {
	/// 本文に重ねる複数行入力欄です
	field: HWND,
	/// 編集を開始したページです
	path: PathBuf,
	/// 表の論理行です
	row: usize,
	/// 行優先のセル番号です
	index: usize,
	/// セル座標で追跡する連続クリックです
	click: Option<Click>,
	/// 高精度ホイールの一目盛り未満の入力です
	wheel: i32,
	/// 画面外へ出た際に本文へ預けたフォーカスを復帰させます
	restore_focus: bool,
	/// 直前に確定したセルを含む表です
	table: Table,
}

//------------------------------------------------------------------------------
/** 本文の現在の描画位置に入力欄を合わせます。対象ページの変更や画面外では偽を返します */
//------------------------------------------------------------------------------
fn position(e: &Editor, cell: &Inline) -> bool {
	if !e.view.pages.first().is_some_and(|p| p.path == cell.path) {
		return false;
	}
	let body = e.win.h(0);
	let Some(r) = grid::cell_rect(body, cell.row, cell.index) else {
		return false;
	};
	// SAFETY: 同じ UI スレッドの本文とその子を使い、本文の書体を借用してセル内に配置する
	unsafe {
		let font = wm::SendMessageW(body, wm::WM_GETFONT, 0, 0);
		if wm::SendMessageW(cell.field, wm::WM_GETFONT, 0, 0) != font {
			wm::SendMessageW(cell.field, wm::WM_SETFONT, font as usize, 0);
		}
		wm::SetWindowPos(
			cell.field,
			wm::HWND_TOP,
			r.left,
			r.top,
			r.right - r.left,
			r.bottom - r.top,
			wm::SWP_NOACTIVATE | wm::SWP_SHOWWINDOW,
		) != 0
	}
}

//------------------------------------------------------------------------------
/** セルの文字を読み込み、全体が表示できる場合に限って入力を開始します */
//------------------------------------------------------------------------------
fn load(e: &Editor, cell: &Inline) -> bool {
	let value = cell.table.cells[cell.index].text.replace('\n', "\r\n");
	set(cell.field, &value);
	if text(cell.field) != value || !position(e, cell) {
		return false;
	}
	focus(cell.field, false);
	true
}

/// 本文の罫線やホバーの赤線と区別する編集枠の太さです
const EDIT_BORDER: i32 = 3;

//------------------------------------------------------------------------------
/**
 * セル欄の文字領域の外に配色に応じた太枠を確保し、標準処理のカーソル位置を保って Windows の設定と本文の幅の大きい方を使います
 *
 * # Safety
 *
 * UI スレッドで登録した子 EDIT のサブクラス通知だけを受け取り、カーソルの移動と破棄は EDIT に任せます
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn cell_proc(
	h: HWND,
	msg: u32,
	wp: usize,
	lp: isize,
	_: usize,
	_: usize,
) -> isize {
	// SAFETY: 受け取った引数のまま後続の手続きへ一度だけ渡し、フォーカスを得た自分のカーソルだけを更新する
	unsafe {
		// WM_NCCALCSIZE はどちらの形式も先頭が提案矩形。文字やキャレットに枠を重ねない
		if msg == wm::WM_NCCALCSIZE && lp != 0 {
			// SAFETY: 通知中だけ有効な RECT または NCCALCSIZE_PARAMS の先頭の RECT を更新する
			let r = &mut *(lp as *mut RECT);
			let inset = EDIT_BORDER.min(
				(r.right - r.left)
					.min(r.bottom - r.top)
					.saturating_sub(1)
					.max(0)
					/ 2,
			);
			g::InflateRect(r, -inset, -inset);
			return 0;
		}
		let result = Shell::DefSubclassProc(h, msg, wp, lp);
		// 標準の外枠だけを上描きし、クライアント領域の文字や選択色には触れない
		if msg == wm::WM_NCPAINT {
			let mut rect = RECT::default();
			if wm::GetWindowRect(h, &mut rect) != 0 {
				let dc = g::GetWindowDC(h);
				if !dc.is_null() {
					rect.right -= rect.left;
					rect.bottom -= rect.top;
					rect.left = 0;
					rect.top = 0;
					let old =
						g::SetDCBrushColor(dc, if theme::dark() { 0x9aff43 } else { 0x448300 });
					let brush = g::GetStockObject(g::DC_BRUSH);
					for _ in 0..EDIT_BORDER {
						g::FrameRect(dc, &rect, brush);
						g::InflateRect(&mut rect, -1, -1);
					}
					g::SetDCBrushColor(dc, old);
					g::ReleaseDC(h, dc);
				}
			}
		}
		if matches!(msg, wm::WM_SETFOCUS | wm::WM_SETFONT) && kb::GetFocus() == h {
			let mut pos = POINT::default();
			let mut width = 0u32;
			let height = grid::units(h, 16).0;
			if wm::GetCaretPos(&mut pos) != 0
				&& wm::SystemParametersInfoW(wm::SPI_GETCARETWIDTH, 0, (&raw mut width).cast(), 0)
					!= 0
				&& (width as i32) < grid::caret_width(height)
				&& wm::CreateCaret(h, null_mut(), grid::caret_width(height), height) != 0
			{
				wm::SetCaretPos(pos.x, pos.y);
				wm::ShowCaret(h);
			}
		}
		result
	}
}

//------------------------------------------------------------------------------
/** UI の本文に一つだけ編集欄を作ります。初期化に失敗したときは文書を変更しません */
//------------------------------------------------------------------------------
fn begin(e: &mut Editor, row: usize, index: usize, table: Table) -> io::Result<()> {
	let Some(page) = e.view.pages.first() else {
		return Ok(());
	};
	if !page.writable || index >= table.cells.len() || e.cell.is_some() {
		return Ok(());
	}
	let field = frame::child_of(
		&e.win.frame,
		e.win.h(0),
		w!("EDIT"),
		"",
		wm::WS_BORDER
			| (wm::ES_MULTILINE | wm::ES_WANTRETURN | wm::ES_AUTOVSCROLL | wm::ES_NOHIDESEL) as u32,
		9261,
	)?;
	// SAFETY: 作成した複数行欄に上限を文字数で設定する
	unsafe {
		// 子の寿命に限定し、登録できなければ標準のカーソルを使う
		Shell::SetWindowSubclass(field, Some(cell_proc), 1, 0);
		wm::SendMessageW(field, 0xc5, 8 * 1024 * 1024, 0);
	}
	let cell = Inline {
		click: None,
		wheel: 0,
		restore_focus: false,
		field,
		path: page.path.clone(),
		row,
		index,
		table,
	};
	e.click = None;
	if !load(e, &cell) {
		// SAFETY: 作成したばかりで親が生存する子を破棄する
		unsafe {
			wm::DestroyWindow(field);
		}
		return Err(io::Error::other("セル全体が見える位置で編集してください。"));
	}
	e.cell = Some(cell);
	Ok(())
}

//------------------------------------------------------------------------------
/** 編集中のセルだけを反映し、以前の内容を使ってワーカー側で競合を検出します */
//------------------------------------------------------------------------------
fn apply(e: &mut Editor, cell: &mut Inline) {
	let value = text(cell.field).replace("\r\n", "\n");
	if cell.table.cells[cell.index].text == value {
		return;
	}
	let original = Some((cell.row, cell.table.encode()));
	cell.table.cells[cell.index].text = value;
	e.send(Action::NoteTable(Box::new(Edit {
		original,
		table: cell.table.clone(),
	})));
}

//------------------------------------------------------------------------------
/** 同じ表の次のセルに移り、表示領域外では直前の入力を確定して本文へ戻します */
//------------------------------------------------------------------------------
fn move_to(e: &mut Editor, index: usize) {
	let Some(mut cell) = e.cell.take() else {
		return;
	};
	apply(e, &mut cell);
	cell.index = index;
	cell.click = None;
	cell.wheel = 0;
	let loaded = load(e, &cell);
	e.cell = Some(cell);
	if !loaded {
		end(e, false);
	}
}

//------------------------------------------------------------------------------
/** UI の入力欄を閉じ、キャンセル以外では同じページへの変更だけをキューへ渡します */
//------------------------------------------------------------------------------
fn end(e: &mut Editor, save: bool) {
	let Some(mut cell) = e.cell.take() else {
		return;
	};
	if save && e.view.pages.first().is_some_and(|p| p.path == cell.path) {
		apply(e, &mut cell);
	}
	// SAFETY: セル欄がフォーカスを持つ場合だけ本文へ戻し、この親の子を一度だけ破棄する
	unsafe {
		if kb::GetFocus() == cell.field {
			focus(e.win.h(0), false);
		}
		wm::DestroyWindow(cell.field);
	}
}

//------------------------------------------------------------------------------
/** 本文の移動や終了に先立って同じページのセルを確定します */
//------------------------------------------------------------------------------
pub(in crate::win32::editor) fn finish(e: &mut Editor) {
	end(e, true);
}

//------------------------------------------------------------------------------
/** ワーカーが本文を更新した後に位置を合わせ、新規作成した表に限り入力を開始します */
//------------------------------------------------------------------------------
pub(in crate::win32::editor) fn refresh(e: &mut Editor) {
	if let Some(mut cell) = e.cell.take() {
		if !e.view.pages.first().is_some_and(|p| p.path == cell.path)
			|| e.view.layout.table(cell.row).is_none()
		{
			e.cell = Some(cell);
			end(e, false);
			return;
		}
		let body = e.win.h(0);
		// 表示範囲外でも EDIT を作り直さず、選択方向、入力途中の文字、元に戻す履歴を残す
		let visible = position(e, &cell);
		// SAFETY: 同じ親の本文と子 EDIT の間だけでフォーカスを移し、別の画面からは奪わない
		unsafe {
			if !visible {
				if kb::GetFocus() == cell.field {
					cell.restore_focus = true;
					focus(body, false);
				}
				wm::ShowWindow(cell.field, wm::SW_HIDE);
			} else if cell.restore_focus {
				if kb::GetFocus() == body {
					focus(cell.field, false);
				}
				cell.restore_focus = false;
			}
		}
		e.cell = Some(cell);
	}
	if e.pending == 0
		&& let Some((path, row, encoded)) = e.new_table.take()
		&& e.view.pages.first().is_some_and(|p| p.path == path)
		&& let Some((t, _)) = e.view.layout.table(row)
		&& t.encode() == encoded
		&& let Err(err) = begin(e, row, 0, t.clone())
	{
		set(e.win.h(12), &err.to_string());
	}
}

//------------------------------------------------------------------------------
/** セル上のホイール量を一目盛りずつ標準 EDIT の上下移動へ変換し、改行と折り返しを同じように扱います */
//------------------------------------------------------------------------------
fn wheel(cell: &mut Inline, delta: i32) {
	cell.click = None;
	if crate::win32::rename::composing(cell.field) {
		return;
	}
	cell.wheel += delta;
	let steps = cell.wheel / 120;
	cell.wheel %= 120;
	let key = if steps > 0 { kb::VK_UP } else { kb::VK_DOWN };
	// SAFETY: フォーカスのある自画面の入力欄だけに同期配送し、本文のキー処理には流さない
	unsafe {
		for _ in 0..steps.abs() {
			wm::SendMessageW(cell.field, wm::WM_KEYDOWN, key as usize, 1);
			wm::SendMessageW(cell.field, wm::WM_KEYUP, key as usize, 1);
		}
	}
}

//------------------------------------------------------------------------------
/** 本文から編集欄に切り替わった押下もセル内の座標にそろえ、同じ位置の三度目だけ全文を選択します */
//------------------------------------------------------------------------------
fn click_cell(cell: &mut Inline, msg: &wm::MSG) {
	let field = cell.field;
	let mut pt = POINT {
		x: msg.lParam as i16 as i32,
		y: (msg.lParam >> 16) as i16 as i32,
	};
	if msg.hwnd != field {
		// SAFETY: 同じ UI スレッドの本文から子欄へ一つのクライアント座標を変換する
		unsafe {
			g::MapWindowPoints(msg.hwnd, field, &mut pt, 1);
		}
	}
	let pos = (pt.x, pt.y);
	let prior = cell
		.click
		.take()
		.filter(|c| c.follows(field, msg.time, pos));
	if prior.as_ref().is_some_and(|c| c.double) {
		focus(field, true);
		return;
	}
	cell.click = Some(Click {
		grid: field,
		pos,
		time: msg.time,
		double: prior.is_some() || msg.message == wm::WM_LBUTTONDBLCLK,
	});
	if msg.hwnd == field {
		dispatch(msg);
	} else {
		// 標準欄のヒット判定を使い、折り返しや全角文字を含む押下位置に挿入点を置く
		let lp = (pt.x as u16 as isize) | ((pt.y as u16 as isize) << 16);
		// SAFETY: 同じ欄で押下と解放を対にして入力捕捉を残さない
		unsafe {
			wm::SendMessageW(field, wm::WM_LBUTTONDOWN, 1, lp);
			wm::SendMessageW(field, wm::WM_LBUTTONUP, 0, lp);
		}
	}
}

//------------------------------------------------------------------------------
/** 本文の表の操作を処理し、標準入力欄には IME と通常の編集キーを直接渡します */
//------------------------------------------------------------------------------
pub(in crate::win32::editor) fn input(ui: &mut Screen, index: usize, msg: &wm::MSG) -> bool {
	let e = &mut ui.editors[index];
	if e.win.notes.is_none() {
		return false;
	}
	let owner = e.win.frame.handle;
	let body = e.win.h(0);
	if msg.hwnd == body && msg.message == wm::WM_MOUSEMOVE {
		grid::hover_cell(body, Some(msg.lParam));
	} else if msg.message == wm::WM_LBUTTONDOWN || msg.message == wm::WM_LBUTTONDBLCLK {
		grid::hover_cell(body, None);
	}
	let mut action = 0;
	let mut selected = None;
	if let Some(cell) = &mut e.cell {
		if msg.message == wm::WM_MOUSEWHEEL && msg.hwnd == cell.field {
			wheel(cell, msg.wParam as i32 >> 16);
			return true;
		}
		if matches!(
			msg.message,
			wm::WM_KEYDOWN | wm::WM_RBUTTONDOWN | wm::WM_MOUSEWHEEL | grid::SCROLL
		) {
			cell.click = None;
		}
		if msg.hwnd == cell.field
			&& matches!(msg.message, wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK)
		{
			click_cell(cell, msg);
			return true;
		}
		if msg.hwnd == body
			&& msg.message == wm::WM_NCLBUTTONDOWN
			&& (msg.wParam == wm::HTVSCROLL as usize || msg.wParam == wm::HTHSCROLL as usize)
		{
			return false;
		}
		if msg.hwnd == cell.field {
			if msg.message == wm::WM_RBUTTONDOWN {
				selected = Some((cell.row, cell.index));
				action = menu(owner, false, true);
				if action == 0 {
					return true;
				}
			} else if msg.message == wm::WM_KEYDOWN && !crate::win32::rename::composing(cell.field)
			{
				let k = keys::pressed(msg.wParam);
				match msg.wParam as u16 {
					kb::VK_ESCAPE => {
						finish(e);
						return true;
					}
					kb::VK_RETURN if k.ctrl => {
						finish(e);
						return true;
					}
					kb::VK_S if k.ctrl => {
						finish(e);
						e.send(Action::Save);
						return true;
					}
					kb::VK_A if k.ctrl => {
						focus(cell.field, true);
						return true;
					}
					kb::VK_TAB => {
						let count = cell.table.cells.len();
						let next = (cell.index + if k.shift { count - 1 } else { 1 }) % count;
						move_to(e, next);
						return true;
					}
					kb::VK_V if k.ctrl && clipboard_has_image() => {
						action = 15;
						selected = Some((cell.row, cell.index));
					}
					_ => {
						dispatch(msg);
						return true;
					}
				}
			} else {
				dispatch(msg);
				return true;
			}
		} else if msg.hwnd == body
			&& matches!(
				msg.message,
				wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK | wm::WM_RBUTTONDOWN
			)
			&& let Some((row, i)) = grid::table_at(body, msg.lParam)
			&& row == cell.row
		{
			if msg.message == wm::WM_RBUTTONDOWN {
				selected = Some((row, i));
				action = menu(owner, false, true);
				if action == 0 {
					return true;
				}
			} else {
				if cell.index != i {
					move_to(e, i);
				}
				if let Some(cell) = &mut e.cell {
					click_cell(cell, msg);
				}
				return true;
			}
		} else if matches!(
			msg.message,
			wm::WM_LBUTTONDOWN
				| wm::WM_RBUTTONDOWN
				| wm::WM_NCLBUTTONDOWN
				| frame::COMMAND
				| wm::WM_CLOSE
				| wm::WM_KEYDOWN
		) {
			finish(e);
		}
	}
	let mut insert_row = None;
	let mut create = false;
	// セルの確定後は、本文以外の座標を表に流用せず元の部品へ渡す
	if selected.is_none() && msg.hwnd != body {
		return false;
	}
	if msg.hwnd == body
		&& matches!(msg.message, wm::WM_RBUTTONDOWN | wm::WM_RBUTTONUP)
		&& selected.is_none()
		&& grid::table_at(body, msg.lParam).is_none()
	{
		if msg.message == wm::WM_RBUTTONDOWN
			|| e.cutting
			|| e.win.notes.as_ref().is_some_and(|n| n.busy())
		{
			return true;
		}
		let t = e.win.t;
		let writable = e.view.pages.first().is_some_and(|p| p.writable);
		let items = [
			(9260, "表を挿入(&T)…", ""),
			(0, "", ""),
			(19, t.hex_undo, "Ctrl+Z"),
			(20, t.hex_redo, "Ctrl+Y"),
			(0, "", ""),
			(33, t.context_cut, "Ctrl+X"),
			(32, t.context_copy, "Ctrl+C"),
			(34, t.context_paste, "Ctrl+V"),
			(35, t.context_all, "Ctrl+A"),
		];
		let mut point = POINT {
			x: msg.lParam as i16 as i32,
			y: (msg.lParam >> 16) as i16 as i32,
		};
		// SAFETY: 右ボタンを離した本文の座標を同じスレッドで画面座標に変換する
		unsafe {
			g::ClientToScreen(body, &mut point);
		}
		match popup(owner, items, writable, Some(point)) {
			9260 => {
				create = true;
				insert_row = grid::point(body, msg.lParam, false).and_then(|(row, _)| {
					e.view
						.pages
						.first()
						.map(|p| row.min(p.total.saturating_sub(1)))
				});
			}
			0 => return true,
			id => {
				focus(body, false);
				e.command(id);
				return true;
			}
		}
	}
	if create {
		if e.cutting
			|| e.win.notes.as_ref().is_some_and(|n| n.busy())
			|| !e.view.pages.first().is_some_and(|p| p.writable)
		{
			return true;
		}
		match dimensions(ui, owner) {
			Ok(Some(table)) => {
				let e = &mut ui.editors[index];
				let p = &e.view.pages[0];
				e.new_table = Some((
					p.path.clone(),
					insert_row.unwrap_or(p.pos.0 + usize::from(p.pos.1 > 0)),
					table.encode(),
				));
				if let Some(row) = insert_row {
					e.send(Action::Jump(row));
				}
				e.send(Action::NoteTable(Box::new(Edit {
					original: None,
					table,
				})));
			}
			Err(err) => set(ui.editors[index].win.h(12), &err.to_string()),
			_ => focus(body, false),
		}
		return true;
	}
	let (row, i) = if let Some(target) = selected {
		target
	} else if matches!(
		msg.message,
		wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK | wm::WM_RBUTTONDOWN
	) {
		let Some((row, i)) = grid::table_at(body, msg.lParam) else {
			return false;
		};
		if msg.message == wm::WM_RBUTTONDOWN {
			action = menu(owner, false, true);
			if action == 0 {
				return true;
			}
		}
		(row, i)
	} else if msg.message == wm::WM_KEYDOWN && msg.wParam == kb::VK_RETURN as usize {
		let Some(p) = e.view.pages.first() else {
			return false;
		};
		(p.pos.0, 0)
	} else {
		return false;
	};
	let Some((t, _)) = e.view.layout.table(row) else {
		return false;
	};
	if e.cutting
		|| e.win.notes.as_ref().is_some_and(|n| n.busy())
		|| !e.view.pages.first().is_some_and(|p| p.writable)
	{
		return true;
	}
	if action == 0 {
		if let Err(err) = begin(e, row, i, t.clone()) {
			set(e.win.h(12), &err.to_string());
		} else if msg.message != wm::WM_KEYDOWN
			&& let Some(cell) = &mut e.cell
		{
			click_cell(cell, msg);
		}
		return true;
	}
	let mut table = e.cell.as_ref().map_or(t, |v| &v.table).clone();
	if let Some(cell) = &e.cell {
		table.cells[cell.index].text = text(cell.field).replace("\r\n", "\n");
	}
	if action == 19 {
		let path = e.view.pages[0].path.clone();
		match crate::win32::workset_dialog::question_for(
			ui,
			owner,
			"表の削除",
			"この表全体を削除しますか？\r\nセルの文字と画像も本文から削除されます。",
		) {
			Ok(true) => {
				let e = &mut ui.editors[index];
				// 未確定の文字も先に履歴に残し、一度の取り消しで入力中の表に戻せるようにする
				finish(e);
				e.send(Action::RemoveTable(path, row, table.encode()));
				focus(body, false);
			}
			Ok(false) => (),
			Err(err) => set(ui.editors[index].win.h(12), &err.to_string()),
		}
		return true;
	}
	let original = Some((
		row,
		e.cell
			.as_ref()
			.map_or_else(|| t.encode(), |v| v.table.encode()),
	));
	if action == 17 {
		action = menu(owner, true, false);
	}
	if action == 0 {
		return true;
	}
	if action == 15 {
		if !paste_image(owner, &mut table.cells[i]) {
			set(e.win.h(12), "画像を貼り付けできません");
			return true;
		}
	} else if action == 18 {
		match edit(ui, owner, body, &mut table, i) {
			Ok(true) => (),
			Ok(false) => return true,
			Err(err) => {
				set(ui.editors[index].win.h(12), &err.to_string());
				return true;
			}
		}
	} else {
		table.change(action, i);
	}
	let e = &mut ui.editors[index];
	end(e, false);
	e.send(Action::NoteTable(Box::new(Edit { original, table })));
	focus(body, false);
	true
}

//------------------------------------------------------------------------------
/** クリップボード画像を復号できた場合だけ選択セルに追加します */
//------------------------------------------------------------------------------
fn paste_image(owner: HWND, cell: &mut Cell) -> bool {
	if cell.images.len() < 128
		&& let Ok(Some(bytes)) = clipboard::dib(owner)
	{
		let decoded = if bytes.starts_with(b"\x89PNG") {
			picture::decode(&bytes)
		} else {
			Ok(bytes)
		};
		if let Ok(dib) = decoded
			&& let Ok(p) = Preview::dib(&dib)
		{
			cell.images.push(Art {
				id: String::new(),
				pending: Some((dib.into(), false)),
				preview: Some(p),
			});
			return true;
		}
	}
	false
}

//------------------------------------------------------------------------------
/** 行数と列数が有効なときだけ空の表を生成します。取消時は本文を変更しません */
//------------------------------------------------------------------------------
fn dimensions(ui: &Screen, owner: HWND) -> io::Result<Option<Table>> {
	with_modal_owner(ui, owner, "表の挿入", (320, 125), |m| {
		let field = |label: &str, x, id| -> io::Result<HWND> {
			m.place(w!("STATIC"), label, 0, 0, (x, 16, 40, 22))?;
			m.place(
				w!("EDIT"),
				"3",
				wm::WS_BORDER | wm::WS_TABSTOP | wm::ES_NUMBER as u32,
				id,
				(x + 42, 12, 80, 24),
			)
		};
		let rows = field("行数", 14, 10)?;
		let cols = field("列数", 166, 11)?;
		let info = m.place(
			w!("STATIC"),
			"最大 128 列、合計 16,384 セル",
			0,
			0,
			(14, 48, 292, 22),
		)?;
		m.place(w!("BUTTON"), "挿入", wm::WS_TABSTOP, 1, (105, 84, 95, 26))?;
		let cancel = m.place(
			w!("BUTTON"),
			"キャンセル",
			wm::WS_TABSTOP,
			2,
			(210, 84, 95, 26),
		)?;
		m.show(rows);
		while m.next_action_fields(cancel, &[rows, cols], None, &[])? == 1 {
			let n = |h| text(h).parse().unwrap_or(0);
			if let Some(t) = Table::new(n(rows), n(cols)) {
				return Ok(Some(t));
			}
			set(info, "行数・列数が範囲外です。");
			focus(rows, true);
		}
		Ok(None)
	})
}

impl Table {
	//------------------------------------------------------------------------------
	/** 選択位置の後に行列を追加するか選択位置を削除し、次のセル位置を返します */
	//------------------------------------------------------------------------------
	fn change(&mut self, id: usize, i: usize) -> usize {
		let n = self.widths.len();
		let len = self.cells.len();
		let (r, c) = (i / n, i % n);
		match id {
			10 if len + n <= MAX_CELLS => {
				let at = (r + 1) * n;
				self.cells.splice(at..at, vec![Cell::default(); n]);
				return at + c;
			}
			11 if len > n => {
				self.cells.drain(r * n..r * n + n);
				return i.min(len - n - 1).min((len / n - 2) * n + c);
			}
			12 if n < MAX_COLS && len + len / n <= MAX_CELLS => {
				self.widths.insert(c + 1, self.widths[c]);
				let mut next = Vec::with_capacity(len + len / n);
				for (j, cell) in self.cells.drain(..).enumerate() {
					next.push(cell);
					if j % n == c {
						next.push(Cell::default())
					}
				}
				self.cells = next;
				return i + r + 1;
			}
			13 if n > 1 => {
				self.widths.remove(c);
				let mut j = 0;
				self.cells.retain(|_| {
					j += 1;
					(j - 1) % n != c
				});
				return r * (n - 1) + c.min(n - 2);
			}
			14 => self.border = !self.border,
			16 => {
				self.cells[i].images.pop();
			}
			20..=25 => {
				self.cells[i].color = [
					None,
					Some(0xfff2aa),
					Some(0xcce8ff),
					Some(0xd2f4ce),
					Some(0xffd8d8),
					Some(0xe7e7e7),
				][id - 20]
			}
			_ => (),
		}
		i
	}
}

//------------------------------------------------------------------------------
/** 本文上の表だけ削除を許可し、表の操作または背景色をポップアップから選び、取り消しは 0 を返します */
//------------------------------------------------------------------------------
fn menu(h: HWND, colors: bool, inline: bool) -> usize {
	let items: &[&str] = if colors {
		&["自動", "黄", "青", "緑", "赤", "灰"]
	} else {
		&[
			"下に行を追加",
			"行を削除",
			"右に列を追加",
			"列を削除",
			"罫線の切替",
			"画像を貼り付け",
			"最後の画像を外す",
			"背景色…",
			"表全体の編集・列幅調整…",
		]
	};
	let base = if colors { 20 } else { 10 };
	popup(
		h,
		items
			.iter()
			.enumerate()
			.map(|(i, label)| (base + i, *label, ""))
			.chain(
				[(0, "", ""), (19, "表を削除(&D)…", "")]
					.into_iter()
					.take(if inline { 2 } else { 0 }),
			),
		true,
		None,
	)
}

//------------------------------------------------------------------------------
/** 本文と表のメニューを同期表示し、取消・生成失敗は 0 を返します。読み取り専用なら変更操作を無効にします */
//------------------------------------------------------------------------------
fn popup<'a>(
	h: HWND,
	items: impl IntoIterator<Item = (usize, &'a str, &'a str)>,
	writable: bool,
	position: Option<POINT>,
) -> usize {
	// SAFETY: UI スレッドで生成したメニューを同期表示してから一度だけ解放します
	unsafe {
		let p = wm::CreatePopupMenu();
		if p.is_null() {
			return 0;
		}
		for (id, label, key) in items {
			if id == 0 {
				wm::AppendMenuW(p, wm::MF_SEPARATOR, 0, std::ptr::null());
				continue;
			}
			let flags = if writable || matches!(id, 32 | 35) {
				wm::MF_STRING
			} else {
				wm::MF_GRAYED
			};
			let title = if key.is_empty() {
				wide(label)
			} else {
				wide(&format!("{label}\t{key}"))
			};
			wm::AppendMenuW(p, flags, id, title.as_ptr());
		}
		let mut pt = position.unwrap_or_default();
		if position.is_none() {
			wm::GetCursorPos(&mut pt);
		}
		let id = theme::menu::track(h, p, || {
			wm::TrackPopupMenu(
				p,
				wm::TPM_RETURNCMD | wm::TPM_RIGHTBUTTON,
				pt.x,
				pt.y,
				0,
				h,
				std::ptr::null(),
			)
		});
		wm::DestroyMenu(p);
		id as usize
	}
}

//------------------------------------------------------------------------------
/** 表示中の表を描画します。入力欄は兄弟ウィンドウとして重なりから除外します */
//------------------------------------------------------------------------------
fn paint(h: HWND, t: &Table, geo: &Geometry, unit: (i32, i32), offset: (i32, i32)) {
	// SAFETY: UI スレッドで WM_PAINT の間だけ描画先と借用フォントを使います
	unsafe {
		let mut ps = g::PAINTSTRUCT::default();
		let dc = g::BeginPaint(h, &mut ps);
		if !dc.is_null() {
			let r = ps.rcPaint;
			let old = g::SelectObject(dc, wm::SendMessageW(h, wm::WM_GETFONT, 0, 0) as _);
			g::SetBkColor(dc, if theme::dark() { theme::BASE } else { 0xffffff });
			g::ExtTextOutW(
				dc,
				0,
				0,
				g::ETO_OPAQUE,
				&r,
				std::ptr::null(),
				0,
				std::ptr::null(),
			);
			t.draw(dc, geo, offset, unit, r);
			g::SelectObject(dc, old);
		}
		g::EndPaint(h, &ps);
	}
}

//------------------------------------------------------------------------------
/** 編集画面の選択セルを追従表示します。確定までは複製だけを変更します */
//------------------------------------------------------------------------------
fn edit(ui: &Screen, owner: HWND, body: HWND, t: &mut Table, mut i: usize) -> io::Result<bool> {
	with_modal_owner(ui, owner, "表の編集", (750, 452), |m| {
		let tab = wm::WS_TABSTOP;
		for (j, label) in [
			"行を追加",
			"行を削除",
			"列を追加",
			"列を削除",
			"罫線切替",
			"画像貼付",
			"画像を外す",
			"背景色",
		]
		.into_iter()
		.enumerate()
		{
			m.place(
				w!("BUTTON"),
				label,
				tab,
				10 + j,
				(10 + j as i32 * 92, 8, 86, 26),
			)?;
		}
		let field = m.place(
			w!("EDIT"),
			"",
			tab | wm::WS_BORDER
				| (wm::ES_MULTILINE | wm::ES_WANTRETURN | wm::ES_AUTOVSCROLL) as u32,
			30,
			(10, 42, 100, 25),
		)?;
		let canvas = m.place(
			w!("STATIC"),
			"",
			wm::WS_CLIPSIBLINGS | 0x100,
			31,
			(10, 42, 730, 360),
		)?;
		let info = m.place(w!("STATIC"), "", 0, 0, (10, 418, 524, 26))?;
		m.place(w!("BUTTON"), "OK", tab, 1, (540, 414, 94, 28))?;
		let cancel = m.place(w!("BUTTON"), "キャンセル", tab, 2, (646, 414, 94, 28))?;
		let unit = grid::units(body, 16);
		let mut rect = RECT::default();
		// SAFETY: 親の本文フォントはモーダル画面が閉じるまで有効です
		unsafe {
			let font = wm::SendMessageW(body, wm::WM_GETFONT, 0, 0);
			for h in [canvas, field] {
				wm::SendMessageW(h, wm::WM_SETFONT, font as usize, 0);
			}
			wm::SendMessageW(field, 0xc5, 8 * 1024 * 1024, 0);
			wm::GetClientRect(canvas, &mut rect);
		}
		m.show(field);
		let mut drag = None;
		let mut offset = (0, 0);
		let mut warning = "";
		loop {
			let n = t.widths.len();
			let (r, c) = (i / n, i % n);
			let geo = t.geometry(i32::MAX, unit);
			let follow = |v: i32, a: i32, b: i32, size: i32| v.min(size - b).max(-a).min(0);
			offset.0 = follow(offset.0, geo.x[c], geo.x[c + 1], rect.right);
			offset.1 = follow(offset.1, geo.y[r], geo.y[r + 1], rect.bottom);
			let x = geo.x[c] + offset.0;
			let y = geo.y[r] + offset.1;
			let w = (geo.x[c + 1] - geo.x[c] - 5).min(rect.right - x - 5);
			let mut lines = 0;
			wrap(
				&t.cells[i].text,
				(geo.x[c + 1] - geo.x[c] - 10) / unit.1.max(1),
				|_| lines += 1,
			);
			let h = (lines * unit.0 + 7).min(rect.bottom - y - 3);
			set(
				info,
				&format!(
					"{} 行 {} 列　Tab / Shift+Tab で移動　列境界をドラッグで調整　{warning}",
					r + 1,
					c + 1
				),
			);
			warning = "";
			let old = t.cells[i].text.replace('\n', "\r\n");
			set(field, &old);
			if text(field) != old {
				return Err(io::Error::other("セルの文字列を表示できません。"));
			}
			// SAFETY: 同じダイアログの子だけを UI スレッドで移動して再描画を予約します
			unsafe {
				wm::SetWindowPos(
					field,
					wm::HWND_TOP,
					10 * m.units / 12 + x + 2,
					42 * m.units / 12 + y + 1,
					w,
					h,
					wm::SWP_NOACTIVATE,
				);
				g::InvalidateRect(canvas, std::ptr::null(), 0);
			}
			focus(field, true);
			let mut target = i;
			let mut id = m.next_filtered(
				cancel,
				&[field],
				None,
				&[10, 11, 12, 13, 14, 15, 16, 17],
				|msg| {
					let key = msg.wParam as u16;
					if msg.hwnd == field
						&& msg.message == wm::WM_KEYDOWN
						&& !crate::win32::rename::composing(field)
					{
						let k = keys::pressed(msg.wParam);
						if key == kb::VK_TAB {
							return Some(if k.shift { 41 } else { 40 });
						}
						if key == kb::VK_RETURN && k.ctrl {
							return Some(1);
						}
						if key == kb::VK_V && k.ctrl && clipboard_has_image() {
							return Some(15);
						}
					}
					if msg.message == wm::WM_MOUSEWHEEL {
						return Some(if (msg.wParam >> 16) as i16 > 0 {
							42
						} else {
							43
						});
					}
					if msg.hwnd != canvas {
						return None;
					}
					let px = msg.lParam as i16 as i32 - offset.0;
					let py = (msg.lParam >> 16) as i16 as i32 - offset.1;
					let edge = geo.x.iter().skip(1).position(|v| (*v - px).abs() <= 3);
					match msg.message {
						wm::WM_PAINT => {
							paint(canvas, t, &geo, unit, offset);
							Some(0)
						}
						wm::WM_MOUSEMOVE if edge.is_some() || drag.is_some() => {
							// SAFETY: 使用するのはシステム共有のサイズ変更カーソルです
							unsafe {
								wm::SetCursor(wm::LoadCursorW(null_mut(), wm::IDC_SIZEWE));
							}
							Some(0)
						}
						wm::WM_LBUTTONDOWN if edge.is_some() => {
							drag = edge;
							// SAFETY: 列幅のドラッグ中だけ入力を捕捉します
							unsafe {
								kb::SetCapture(canvas);
							}
							Some(0)
						}
						wm::WM_LBUTTONUP if drag.is_some() => {
							// SAFETY: 自画面の捕捉を解除し、確定位置を画素幅に変換します
							unsafe {
								kb::ReleaseCapture();
							}
							if let Some(j) = drag.take() {
								t.widths[j] = (px - geo.x[j]).clamp(48, 1200)
							}
							Some(44)
						}
						wm::WM_LBUTTONDOWN | wm::WM_RBUTTONDOWN => {
							target = geo.hit(px, py)?;
							Some(if msg.message == wm::WM_RBUTTONDOWN {
								45
							} else {
								44
							})
						}
						_ => None,
					}
				},
			)?;
			if id == 2 {
				return Ok(false);
			}
			t.cells[i].text = text(field).replace("\r\n", "\n");
			if id == 1 {
				return Ok(true);
			}
			i = target;
			if id == 45 {
				id = menu(m.handle, false, false)
			}
			if id == 17 {
				id = menu(m.handle, true, false)
			}
			let count = t.cells.len();
			match id {
				40 => i = (i + 1) % count,
				41 => i = (i + count - 1) % count,
				42 if i >= n => i -= n,
				43 if i + n < count => i += n,
				15 => {
					if paste_image(m.handle, &mut t.cells[i]) {
						continue;
					}
					warning = "画像を貼り付けできません";
				}
				_ => {
					i = t.change(id, i);
					if (10..=13).contains(&id) && t.cells.len() == count {
						warning = "行・列の上限または下限です"
					}
				}
			}
		}
	})
}

//------------------------------------------------------------------------------
/** 画像形式のときだけ貼り付けをセルへ転送します */
//------------------------------------------------------------------------------
fn clipboard_has_image() -> bool {
	// SAFETY: 形式の有無だけを確認し、データの所有権は取得しません
	unsafe {
		use windows_sys::Win32::System::DataExchange::{
			IsClipboardFormatAvailable, RegisterClipboardFormatW,
		};
		IsClipboardFormatAvailable(8) != 0
			|| IsClipboardFormatAvailable(RegisterClipboardFormatW(w!("PNG"))) != 0
	}
}

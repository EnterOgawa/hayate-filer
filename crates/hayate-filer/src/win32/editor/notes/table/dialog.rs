//------------------------------------------------------------------------------
/*!
 * - ファイル: dialog.rs
 * - 概要: 表の作成とセルの編集
 * - バージョン: 01.00.00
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
	editor::{Action, Click, clipboard, grid},
	keys, theme,
	workset_dialog::with_modal_owner,
};
use std::ptr::null_mut;
use windows_sys::Win32::{
	Foundation::{POINT, RECT},
	Graphics::Gdi as g,
};

//------------------------------------------------------------------------------
/** Notes 本文の表を選択し、ダブルクリックまたは新規作成時だけ編集画面を開きます */
//------------------------------------------------------------------------------
pub(in crate::win32::editor) fn input(ui: &mut Screen, index: usize, msg: &wm::MSG) -> bool {
	let e = &mut ui.editors[index];
	let Some(notes) = &e.win.notes else {
		return false;
	};
	let owner = e.win.frame.handle;
	let body = e.win.h(0);
	let create = msg.hwnd == owner && msg.message == frame::COMMAND && msg.wParam & 65535 == 9260;
	let mut cell = 0;
	let mut original = None;
	let mut table = None;
	if !create {
		if msg.hwnd != body {
			return false;
		}
		let row = if matches!(msg.message, wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK) {
			let Some((row, i)) = grid::table_at(body, msg.lParam) else {
				return false;
			};
			let pos = (msg.lParam as i16 as i32, (msg.lParam >> 16) as i16 as i32);
			if msg.message != wm::WM_LBUTTONDBLCLK
				&& !e
					.click
					.take()
					.is_some_and(|c| c.follows(body, msg.time, pos))
			{
				e.click = Some(Click {
					grid: body,
					pos,
					time: msg.time,
					double: false,
				});
				focus(body, false);
				e.send(Action::Select(0, (row, 0), true));
				return true;
			}
			cell = i;
			row
		} else if msg.message == wm::WM_KEYDOWN && msg.wParam == kb::VK_RETURN as usize {
			let Some(page) = e.view.pages.first() else {
				return false;
			};
			page.pos.0
		} else {
			return false;
		};
		let Some((t, _)) = e.view.layout.table(row) else {
			return false;
		};
		original = Some((row, t.encode()));
		table = Some(t.clone());
	}
	if e.cutting || notes.busy() || !e.view.pages.first().is_some_and(|p| p.writable) {
		return true;
	}
	let result = (|| {
		let Some(mut t) = (match table {
			Some(t) => Some(t),
			None => dimensions(ui, owner)?,
		}) else {
			return Ok(None);
		};
		Ok::<_, io::Error>(
			edit(ui, owner, body, &mut t, cell)?.then_some(Edit { original, table: t }),
		)
	})();
	let e = &mut ui.editors[index];
	match result {
		Ok(Some(t)) => e.send(Action::NoteTable(Box::new(t))),
		Err(err) => set(e.win.h(12), &err.to_string()),
		_ => (),
	}
	focus(body, false);
	true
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
		m.place(w!("BUTTON"), "次へ", wm::WS_TABSTOP, 1, (105, 84, 95, 26))?;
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
/** 表の操作または背景色をポップアップから選び、取り消しは 0 を返します */
//------------------------------------------------------------------------------
fn menu(h: HWND, colors: bool) -> usize {
	// SAFETY: UI スレッドで生成したメニューを同期表示してから一度だけ解放します
	unsafe {
		let p = wm::CreatePopupMenu();
		if p.is_null() {
			return 0;
		}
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
			]
		};
		for (i, label) in items.iter().enumerate() {
			wm::AppendMenuW(
				p,
				wm::MF_STRING,
				(if colors { 20 } else { 10 }) + i,
				wide(label).as_ptr(),
			);
		}
		let mut pt = POINT::default();
		wm::GetCursorPos(&mut pt);
		let id = wm::TrackPopupMenu(p, wm::TPM_RETURNCMD, pt.x, pt.y, 0, h, std::ptr::null());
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
				id = menu(m.handle, false)
			}
			if id == 17 {
				id = menu(m.handle, true)
			}
			let count = t.cells.len();
			match id {
				40 => i = (i + 1) % count,
				41 => i = (i + count - 1) % count,
				42 if i >= n => i -= n,
				43 if i + n < count => i += n,
				15 => {
					let cell = &mut t.cells[i];
					if cell.images.len() < 128
						&& let Ok(Some(bytes)) = clipboard::dib(m.handle)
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
							continue;
						}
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

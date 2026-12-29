//------------------------------------------------------------------------------
/*!
 * - ファイル: table.rs
 * - 概要: 同期の差分を左右の仮想一覧で表示します
 * - バージョン: 01.01.00
 * - 作成日: 2026/12/29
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

use super::super::theme;
use super::{
	DIFF, Dialog, Frame, Kind, Labels, Preview, SCAN_PATH, display_path, frame, newer, w, wide,
};
use std::{
	cell::RefCell,
	collections::HashMap,
	io,
	rc::{Rc, Weak},
};
use windows_sys::Win32::{
	Foundation::{HWND, RECT},
	Graphics::Gdi as gdi,
	UI::{Controls as cc, Shell, WindowsAndMessaging as wm},
};

/// 同期元と同期先を並べる仮想一覧です
pub(super) const LIST: usize = 2440;
/// テキスト一覧との切り替えです
pub(super) const TOGGLE: usize = 2441;
/// 選択行の詳細を更新する通知です
pub(super) const DETAIL: usize = 2442;

thread_local! {
	/// 親への同期通知から画面を再借用せず、表示中の計画だけを参照します
	static VIEWS:RefCell<HashMap<usize,Weak<Preview>>>=RefCell::new(HashMap::new());
}

//------------------------------------------------------------------------------
/** UI スレッドで親 frame に言語 t、一覧幅 width、文字高 u に応じた列を追加します。失敗時は親とともに破棄します */
//------------------------------------------------------------------------------
pub(super) fn create(frame: &Frame, t: &Labels, width: i32, u: i32) -> io::Result<()> {
	let list = frame::child(
		frame,
		w!("SysListView32"),
		"",
		wm::WS_BORDER
			| wm::WS_TABSTOP
			| cc::LVS_REPORT
			| cc::LVS_SINGLESEL
			| cc::LVS_OWNERDATA
			| cc::LVS_NOSORTHEADER
			| cc::LVS_SHOWSELALWAYS,
		LIST,
	)?;
	let styles = cc::LVS_EX_FULLROWSELECT
		| cc::LVS_EX_DOUBLEBUFFER
		| cc::LVS_EX_GRIDLINES
		| cc::LVS_EX_LABELTIP;
	let name = ((width - 51 * u) / 2).max(12 * u);
	// SAFETY: 同一スレッド上の親と一覧を登録し、列名は同期送信中だけ貸します
	unsafe {
		wm::ShowWindow(list, wm::SW_HIDE);
		frame::check(Shell::SetWindowSubclass(
			frame.handle,
			Some(notify),
			LIST,
			list as usize,
		))?;
		wm::SendMessageW(
			list,
			cc::LVM_SETEXTENDEDLISTVIEWSTYLE,
			styles as usize,
			styles as isize,
		);
		for (i, (label, cx)) in [
			(t.sync_source, name),
			(t.size, 8 * u),
			(t.modified, 12 * u),
			(t.compare_state, 9 * u),
			(t.sync_target, name),
			(t.size, 8 * u),
			(t.modified, 12 * u),
		]
		.into_iter()
		.enumerate()
		{
			let mut title = wide(label);
			let column = cc::LVCOLUMNW {
				mask: cc::LVCF_FMT | cc::LVCF_WIDTH | cc::LVCF_TEXT,
				pszText: title.as_mut_ptr(),
				cx,
				fmt: match i {
					1 | 5 => cc::LVCFMT_RIGHT,
					3 => cc::LVCFMT_CENTER,
					_ => cc::LVCFMT_LEFT,
				},
				..Default::default()
			};
			frame::check(i32::from(
				wm::SendMessageW(list, cc::LVM_INSERTCOLUMNW, i, &raw const column as isize) >= 0,
			))?;
		}
	}
	Ok(())
}

impl Dialog {
	//------------------------------------------------------------------------------
	/** UI スレッドで比較結果 p の行数だけを一覧へ通知します。全件表示できない場合は承認を許可しません */
	//------------------------------------------------------------------------------
	pub(super) fn publish_table(&self, p: &Rc<Preview>) -> io::Result<()> {
		let list = self.child(LIST);
		let count = p.plans.len() + p.counts.iter().sum::<usize>();
		VIEWS.with_borrow_mut(|views| views.insert(list as usize, Rc::downgrade(p)));
		// SAFETY: 所有する仮想一覧へ件数を渡し、全行が登録できたことを確認します
		unsafe {
			wm::SendMessageW(list, cc::LVM_SETITEMCOUNT, count, 0);
			if wm::SendMessageW(list, cc::LVM_GETITEMCOUNT, 0, 0) as usize != count {
				return Err(io::ErrorKind::InvalidData.into());
			}
		}
		self.show_table(true);
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで旧計画を切り離し、進捗や失敗を表示する元の欄に戻します */
	//------------------------------------------------------------------------------
	pub(super) fn reset_table(&mut self) {
		self.hovered_action = None;
		let list = self.child(LIST);
		VIEWS.with_borrow_mut(|views| views.remove(&(list as usize)));
		// SAFETY: 所有する仮想一覧の旧選択と行数を消します
		unsafe {
			wm::SendMessageW(list, cc::LVM_SETITEMCOUNT, 0, 0);
		}
		self.show_table(false);
	}

	//------------------------------------------------------------------------------
	/** UI スレッドでスキップ選択の変更を表示行に反映します */
	//------------------------------------------------------------------------------
	pub(super) fn redraw_table(&self) {
		self.table_detail();
		// SAFETY: 一覧の次回描画を要求するだけです
		unsafe {
			gdi::InvalidateRect(self.child(LIST), std::ptr::null(), 0);
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで比較表とコピー用テキストを切り替え、計画と選択を維持します */
	//------------------------------------------------------------------------------
	pub(super) fn toggle_table(&mut self) {
		self.hovered_action = None;
		// SAFETY: 同じ画面の一覧の可視状態だけを取得します
		self.show_table(unsafe {
			wm::GetWindowLongW(self.child(LIST), wm::GWL_STYLE) as u32 & wm::WS_VISIBLE == 0
		});
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで visible が真なら比較表、偽なら文字一覧を表示します */
	//------------------------------------------------------------------------------
	fn show_table(&self, visible: bool) {
		self.set(
			TOGGLE,
			if visible {
				self.t.compare_text
			} else {
				self.t.compare_title
			},
		);
		self.set(SCAN_PATH, "");
		// SAFETY: どちらも同一の親が所有し、一度に片方のみ表示します
		unsafe {
			for (id, show) in [(DIFF, !visible), (LIST, visible)] {
				wm::ShowWindow(
					self.child(id),
					if show { wm::SW_SHOWNA } else { wm::SW_HIDE },
				);
			}
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドでマウス移動 msg の列と行を調べ、アイコンから外れたら選択行の表示に戻します */
	//------------------------------------------------------------------------------
	pub(super) fn hover_action(&mut self, msg: &wm::MSG) {
		let mut row = None;
		if msg.hwnd == self.child(LIST) {
			let mut hit = cc::LVHITTESTINFO::default();
			hit.pt.x = msg.lParam as i16 as i32;
			hit.pt.y = (msg.lParam >> 16) as i16 as i32;
			// SAFETY: 自画面の一覧に同期通知の間だけ出力領域を貸します
			let index = unsafe {
				wm::SendMessageW(msg.hwnd, cc::LVM_SUBITEMHITTEST, 0, &raw mut hit as isize)
			};
			if index >= 0 && hit.iSubItem == 3 {
				row = Some(index as usize);
			}
		}
		if row != self.hovered_action {
			self.hovered_action = row;
			self.table_detail();
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドでアイコンの操作名とパス、または選択行を示します。比較終了後の通知は無視します */
	//------------------------------------------------------------------------------
	pub(super) fn table_detail(&self) {
		let Some(p) = &self.preview else { return };
		let list = self.child(LIST);
		// SAFETY: 非表示の一覧はパス欄を更新しません
		if unsafe { wm::GetWindowLongW(list, wm::GWL_STYLE) } as u32 & wm::WS_VISIBLE == 0 {
			return;
		}
		// SAFETY: 所有する一覧から選択番号だけを読みます
		let index = unsafe {
			wm::SendMessageW(
				list,
				cc::LVM_GETNEXTITEM,
				usize::MAX,
				cc::LVNI_SELECTED as isize,
			)
		};
		let index = self.hovered_action.unwrap_or(index as usize);
		let detail = p.row(index).map_or_else(String::new, |(pi, ei)| {
			let pair = &p.resolved[pi];
			match ei {
				Some(i) => format!(
					"{}    {}",
					p.cell(self.frame.handle, index, 3),
					p.plans[pi].entries[i].path.display()
				),
				None => format!("{}   →   {}", pair.source.display(), pair.target.display()),
			}
		});
		self.set(SCAN_PATH, detail);
	}
}

impl Preview {
	//------------------------------------------------------------------------------
	/** 表示行 index をペア番号と差分番号に変換します。見出しは差分番号なし、範囲外は None です */
	//------------------------------------------------------------------------------
	fn row(&self, index: usize) -> Option<(usize, Option<usize>)> {
		let pi = self
			.offsets
			.partition_point(|&start| start <= index)
			.checked_sub(1)?;
		let offset = index - self.offsets[pi];
		(offset <= self.plans[pi].entries.len()).then(|| (pi, offset.checked_sub(1)))
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで親 hwnd のスキップ選択を照会します。該当しない行は偽です */
	//------------------------------------------------------------------------------
	fn skipped(&self, hwnd: HWND, pi: usize, ei: usize) -> bool {
		let Ok(i) = self.newer.binary_search_by_key(&(pi, ei), |r| r.key) else {
			return false;
		};
		// SAFETY: 同一画面の選択一覧へ有効な行番号だけを渡します
		unsafe {
			wm::SendMessageW(
				wm::GetDlgItem(hwnd, newer::LIST as i32),
				wm::LB_GETSEL,
				i,
				0,
			) != 0
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで親 hwnd の行 index、列 col の表示値を比較時の情報から作ります。無効な行は空欄です */
	//------------------------------------------------------------------------------
	fn cell(&self, hwnd: HWND, index: usize, col: i32) -> String {
		let Some((pi, ei)) = self.row(index) else {
			return String::new();
		};
		let Some(ei) = ei else {
			let pair = &self.resolved[pi];
			return match col {
				0 => display_path(&pair.source, &pair.source_volume, true),
				3 => format!("#{}", pi + 1),
				4 => display_path(&pair.target, &pair.target_volume, true),
				_ => String::new(),
			};
		};
		let plan = &self.plans[pi];
		let entry = &plan.entries[ei];
		let t = self.labels;
		if col == 3 {
			return match entry.kind {
				Kind::Add => format!("{} →", t.workset_add),
				Kind::Update if self.skipped(hwnd, pi, ei) => t.sync_skipped.into(),
				Kind::Update => format!("{} →", t.workset_update),
				Kind::Delete => t.favorite_delete.into(),
			};
		}
		let source = col < 3;
		if matches!(
			(source, entry.kind),
			(true, Kind::Delete) | (false, Kind::Add)
		) {
			return String::new();
		}
		if matches!(col, 0 | 4) {
			return format!(
				"{}{}",
				entry.path.display(),
				if entry.is_dir { "\\" } else { "" }
			);
		}
		let Some((size, time)) = plan.file_info(entry, source) else {
			return String::new();
		};
		if matches!(col, 1 | 5) {
			return format!("{size} B");
		}
		let fine = entry.kind == Kind::Update
			&& plan
				.file_info(entry, !source)
				.is_some_and(|(_, other)| time != other && time / 10_000_000 == other / 10_000_000);
		newer::local_time(time, fine)
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで list の行描画 draw の中央列を操作図形に置き換えます。action が None はスキップ、範囲を取得できなければ標準の文字を残します */
//------------------------------------------------------------------------------
fn paint_action(list: HWND, draw: &cc::NMCUSTOMDRAW, action: Option<Kind>) {
	let mut cell = RECT {
		top: 3,
		left: cc::LVIR_BOUNDS as i32,
		..Default::default()
	};
	// SAFETY: 通知元の一覧から同期的に列位置を取得し、借用した描画先の背景色を復元します
	unsafe {
		if wm::SendMessageW(
			list,
			cc::LVM_GETSUBITEMRECT,
			draw.dwItemSpec,
			&raw mut cell as isize,
		) == 0
		{
			return;
		}
		cell.right -= 1;
		cell.bottom -= 1;
		let size = (cell.bottom - cell.top - 2).min(cell.right - cell.left - 2);
		if size < 8 {
			return;
		}
		let dark = usize::from(theme::dark());
		let (paper, ink, blocks): (_, _, &[(i32, i32, i32, i32)]) = match action {
			// 追加は十字、更新は転送方向を表す太い右矢印です
			Some(Kind::Add) => (
				[0xe3f6dc, 0x2a3d29],
				[0x31720c, 0x88ef76],
				&[(5, 0, 8, 13), (0, 5, 13, 8)],
			),
			Some(Kind::Update) => (
				[0xcaf2ff, 0x293b48],
				[0x005497, 0x59ccff],
				&[
					(0, 5, 12, 8),
					(6, 1, 8, 12),
					(8, 2, 9, 11),
					(9, 3, 10, 10),
					(10, 4, 11, 9),
					(12, 6, 13, 7),
				],
			),
			// 削除は蓋付きのごみ箱、スキップは一時停止の二本線です
			Some(Kind::Delete) => (
				[0xe1e1ff, 0x2e2849],
				[0x2323c0, 0x8282ff],
				&[
					(5, 0, 8, 2),
					(0, 2, 13, 4),
					(2, 5, 4, 12),
					(6, 5, 7, 12),
					(9, 5, 11, 12),
					(3, 11, 10, 13),
				],
			),
			None => (
				[0xffeddd, 0x493727],
				[0xb75715, 0xffc38a],
				&[(2, 1, 5, 12), (8, 1, 11, 12)],
			),
		};
		let dc = draw.hdc;
		let original = gdi::SetBkColor(dc, paper[dark]);
		let fill = |rect: &RECT| {
			gdi::ExtTextOutW(
				dc,
				0,
				0,
				gdi::ETO_OPAQUE,
				rect,
				std::ptr::null(),
				0,
				std::ptr::null(),
			)
		};
		fill(&cell);
		gdi::SetBkColor(dc, ink[dark]);
		let x = cell.left + (cell.right - cell.left - size) / 2;
		let y = cell.top + (cell.bottom - cell.top - size) / 2;
		let scale = |v: i32| (v * size + 6) / 13;
		for &(l, t, r, b) in blocks {
			fill(&RECT {
				left: x + scale(l),
				top: y + scale(t),
				right: x + scale(r),
				bottom: y + scale(b),
			});
		}
		gdi::SetBkColor(dc, original);
	}
}

//------------------------------------------------------------------------------
/**
 * 仮想一覧の要求に同期応答し、選択変更だけを親のコマンドに送ります
 * # Safety
 * UI スレッドで登録した親と一覧が存続し、OS が通知種別に対応する構造体を渡すこと
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn notify(
	hwnd: HWND,
	msg: u32,
	wp: usize,
	lp: isize,
	_id: usize,
	list: usize,
) -> isize {
	// SAFETY: 通知元と種別を検証し、OS のバッファは通知中だけ借用します
	unsafe {
		if msg == wm::WM_NCDESTROY {
			VIEWS.with_borrow_mut(|views| views.remove(&list));
		}
		if msg != wm::WM_NOTIFY
			|| wp != LIST
			|| lp == 0
			|| (*(lp as *const cc::NMHDR)).hwndFrom as usize != list
		{
			return Shell::DefSubclassProc(hwnd, msg, wp, lp);
		}
		std::panic::catch_unwind(|| {
			let Some(p) = VIEWS.with_borrow(|v| v.get(&list).and_then(Weak::upgrade)) else {
				return 0;
			};
			match (*(lp as *const cc::NMHDR)).code {
				cc::LVN_ITEMCHANGED | cc::LVN_ODSTATECHANGED => {
					wm::PostMessageW(hwnd, frame::COMMAND, DETAIL, 0);
				}
				cc::LVN_GETDISPINFOW => {
					let item = &mut (*(lp as *mut cc::NMLVDISPINFOW)).item;
					if item.mask & cc::LVIF_TEXT != 0
						&& !item.pszText.is_null()
						&& item.cchTextMax > 0
					{
						let text = p.cell(hwnd, item.iItem as usize, item.iSubItem);
						let mut len = 0;
						// 終端とサロゲート対の領域を確保できた文字だけを返します
						for ch in text.chars() {
							if len + ch.len_utf16() >= item.cchTextMax as usize {
								break;
							}
							for unit in ch.encode_utf16(&mut [0; 2]) {
								item.pszText.add(len).write(*unit);
								len += 1;
							}
						}
						item.pszText.add(len).write(0);
					}
				}
				cc::NM_CUSTOMDRAW => {
					let draw = &mut *(lp as *mut cc::NMLVCUSTOMDRAW);
					if draw.nmcd.dwDrawStage == cc::CDDS_PREPAINT {
						return cc::CDRF_NOTIFYITEMDRAW as isize;
					}
					if draw.nmcd.dwDrawStage == cc::CDDS_ITEMPREPAINT
						&& let Some((pi, ei)) = p.row(draw.nmcd.dwItemSpec)
					{
						let palette = usize::from(theme::dark());
						let colors = match ei {
							None => [0xe9e5e1, 0x393633],
							Some(i) if p.skipped(hwnd, pi, i) => [0xffeddd, 0x493727],
							Some(i) => match p.plans[pi].entries[i].kind {
								Kind::Add => [0xe3f6dc, 0x2a3d29],
								Kind::Update => [0xcaf2ff, 0x293b48],
								Kind::Delete => [0xe1e1ff, 0x2e2849],
							},
						};
						if draw.nmcd.uItemState & cc::CDIS_SELECTED == 0 {
							draw.clrTextBk = colors[palette];
							draw.clrText = [0x262626, theme::TEXT][palette];
						}
						if ei.is_some() {
							return cc::CDRF_NOTIFYPOSTPAINT as isize;
						}
					}
					if draw.nmcd.dwDrawStage == cc::CDDS_ITEMPOSTPAINT
						&& let Some((pi, Some(i))) = p.row(draw.nmcd.dwItemSpec)
					{
						let action =
							(!p.skipped(hwnd, pi, i)).then_some(p.plans[pi].entries[i].kind);
						paint_action(list as HWND, &draw.nmcd, action);
					}
				}
				_ => {}
			}
			0
		})
		.unwrap_or(0)
	}
}

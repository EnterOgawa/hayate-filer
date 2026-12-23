//------------------------------------------------------------------------------
/*!
 * - ファイル: pages.rs
 * - 概要: 撮影画像の PDF 出力対象をタブ順に選択します。
 * - バージョン: 01.01.00
 * - 作成日: 2026/12/20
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

use super::{
	Editor, HWND, Rc, SS_NOPREFIX, Screen, Shell, Shot, TABS, cc, check, child, io, kb, w, wide, wm,
};
use crate::win32::workset_dialog;

const LIST: usize = 8601;
const ALL: usize = 8602;
const NONE: usize = 8603;
const OK: usize = 1;
const CANCEL: usize = 2;

//------------------------------------------------------------------------------
/** UI スレッドで所有する撮影タブの指定位置から表示名を複写します。取得できなければエラーを返します。 */
//------------------------------------------------------------------------------
pub(super) fn tab_name(tabs: HWND, index: usize) -> io::Result<String> {
	let mut buf = [0u16; 256];
	let mut tab = cc::TCITEMW {
		mask: cc::TCIF_TEXT,
		pszText: buf.as_mut_ptr(),
		cchTextMax: buf.len() as i32,
		..Default::default()
	};
	// SAFETY: 同じ画面のタブへ同期送信し、取得先は復帰まで保持する。
	check(
		unsafe { wm::SendMessageW(tabs, cc::TCM_GETITEMW, index, &raw mut tab as isize) } as i32,
	)?;
	let end = buf.iter().position(|&v| v == 0).unwrap_or(buf.len());
	Ok(String::from_utf16_lossy(&buf[..end]))
}

//------------------------------------------------------------------------------
/** UI スレッドで生存中の一覧の指定行がチェックされているかを返します。取得失敗時は対象外です。 */
//------------------------------------------------------------------------------
fn checked(list: HWND, row: usize) -> bool {
	// SAFETY: 同一画面の一覧へ行番号と状態マスクだけを同期送信する。
	unsafe {
		wm::SendMessageW(
			list,
			cc::LVM_GETITEMSTATE,
			row,
			cc::LVIS_STATEIMAGEMASK as isize,
		) == 2 << 12
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで全行のチェックを指定状態にします。失敗時は保存時に実際のチェック状態を読み取ります。 */
//------------------------------------------------------------------------------
fn set_all(list: HWND, enabled: bool) {
	let item = cc::LVITEMW {
		stateMask: cc::LVIS_STATEIMAGEMASK,
		state: (1 + u32::from(enabled)) << 12,
		..Default::default()
	};
	// SAFETY: 全行指定で同期送信が終わるまで状態を保持する。
	unsafe {
		wm::SendMessageW(
			list,
			cc::LVM_SETITEMSTATE,
			usize::MAX,
			&raw const item as isize,
		);
	}
}

//------------------------------------------------------------------------------
/** 選択画面の UI スレッドで一覧の変更通知を受けて保存可否を更新し、通常処理の結果を返します。data は子一覧のハンドルです。 */
//------------------------------------------------------------------------------
unsafe extern "system" fn notify(
	owner: HWND,
	msg: u32,
	wp: usize,
	lp: isize,
	id: usize,
	data: usize,
) -> isize {
	// SAFETY: この画面の通知中だけ NMHDR を参照し、親の破棄時にサブクラスを外す。
	unsafe {
		// 行の選択色とは独立したチェック状態を使う。
		if msg == wm::WM_NOTIFY
			&& wp == LIST
			&& lp != 0
			&& (*(lp as *const cc::NMHDR)).code == cc::LVN_ITEMCHANGED
		{
			let list = data as HWND;
			let count = wm::SendMessageW(list, cc::LVM_GETITEMCOUNT, 0, 0);
			let any = (0..count).any(|i| checked(list, i as usize));
			kb::EnableWindow(child(owner, OK), i32::from(any));
		}
		// 子一覧の寿命を越えて通知を参照しない。
		if msg == wm::WM_NCDESTROY {
			Shell::RemoveWindowSubclass(owner, Some(notify), id);
		}
		Shell::DefSubclassProc(owner, msg, wp, lp)
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで撮影時のタブ名と画像寸法を一覧に複写します。部品の初期化失敗時は出力せずエラーを返します。 */
//------------------------------------------------------------------------------
fn populate(
	list: HWND,
	tabs: HWND,
	heading: &str,
	width: i32,
	shots: &[Rc<Shot>],
) -> io::Result<()> {
	let styles = cc::LVS_EX_FULLROWSELECT | cc::LVS_EX_CHECKBOXES | cc::LVS_EX_DOUBLEBUFFER;
	let mut title = wide(heading);
	let column = cc::LVCOLUMNW {
		mask: cc::LVCF_WIDTH | cc::LVCF_TEXT,
		cx: width,
		pszText: title.as_mut_ptr(),
		..Default::default()
	};
	// SAFETY: 同じ UI スレッドのタブと一覧に同期送信し、入出力バッファを各呼び出し中保持する。
	unsafe {
		wm::SendMessageW(
			list,
			cc::LVM_SETEXTENDEDLISTVIEWSTYLE,
			styles as usize,
			styles as isize,
		);
		check(i32::from(
			wm::SendMessageW(list, cc::LVM_INSERTCOLUMNW, 0, &raw const column as isize) >= 0,
		))?;
		// 途中のタブが閉じられても元の番号で選べるよう実際の表示名を読む。
		for (i, shot) in shots.iter().enumerate() {
			let name = tab_name(tabs, i)?;
			let mut text = wide(&format!(
				"{}        {} × {} px",
				name.trim_end(),
				shot.width,
				shot.height
			));
			let row = cc::LVITEMW {
				mask: cc::LVIF_TEXT,
				iItem: i as i32,
				pszText: text.as_mut_ptr(),
				..Default::default()
			};
			check(i32::from(
				wm::SendMessageW(list, cc::LVM_INSERTITEMW, 0, &raw const row as isize) >= 0,
			))?;
		}
	}
	set_all(list, true);
	Ok(())
}

//------------------------------------------------------------------------------
/** UI スレッドで編集画面の画像をタブ順に選び、保存を依頼します。取消時は何も保存せず、失敗時も各タブと履歴を保持します。 */
//------------------------------------------------------------------------------
pub(super) fn save(editor: &Editor, ui: &Screen) -> io::Result<()> {
	let owner = editor.frame.handle;
	let t = editor.labels;
	let shots: Vec<_> = editor
		.album
		.borrow()
		.pages
		.iter()
		.map(|doc| doc.image.clone())
		.collect();
	let selected =
		workset_dialog::with_modal_owner(ui, owner, t.capture_pdf_tabs, (420, 324), |modal| {
			modal.place(
				w!("STATIC"),
				t.capture_pdf_hint,
				SS_NOPREFIX,
				8604,
				(12, 10, 396, 36),
			)?;
			let list = modal.place(
				cc::WC_LISTVIEWW,
				"",
				wm::WS_TABSTOP
					| wm::WS_BORDER
					| cc::LVS_REPORT
					| cc::LVS_NOSORTHEADER
					| cc::LVS_SHOWSELALWAYS,
				LIST,
				(12, 48, 396, 228),
			)?;
			populate(
				list,
				child(owner, TABS),
				t.capture_tab,
				370 * modal.units / 12,
				&shots,
			)?;
			modal.place(
				w!("BUTTON"),
				t.batch_all,
				wm::WS_TABSTOP,
				ALL,
				(12, 288, 92, 24),
			)?;
			modal.place(
				w!("BUTTON"),
				t.batch_none,
				wm::WS_TABSTOP,
				NONE,
				(110, 288, 92, 24),
			)?;
			modal.place(
				w!("BUTTON"),
				t.capture_save,
				wm::WS_TABSTOP,
				OK,
				(222, 288, 90, 24),
			)?;
			let cancel = modal.place(
				w!("BUTTON"),
				t.key_cancel,
				wm::WS_TABSTOP,
				CANCEL,
				(318, 288, 90, 24),
			)?;
			// SAFETY: 親子とも同じ UI スレッドで破棄し、ハンドル以外の参照は渡さない。
			unsafe {
				check(Shell::SetWindowSubclass(
					modal.handle,
					Some(notify),
					LIST,
					list as usize,
				))?;
			}
			modal.show(list);
			// 一括選択後も保存か取消が決まるまで選択を受け付ける。
			loop {
				match modal.next_action(cancel, None, &[ALL, NONE])? {
					ALL => set_all(list, true),
					NONE => set_all(list, false),
					OK => {
						let pages: Vec<_> = shots
							.iter()
							.enumerate()
							.filter(|(i, _)| checked(list, *i))
							.map(|(_, shot)| shot.clone())
							.collect();
						// Enter 経由でも空の文書は作らない。
						if !pages.is_empty() {
							return Ok(pages);
						}
					}
					_ => return Ok(Vec::new()),
				}
			}
		})?;
	// 保存先の問い合わせ前に選択画面を破棄し、編集画面を所有者に戻す。
	if !selected.is_empty() {
		super::super::output::save_pdf(owner, &selected, t.capture_pdf_tabs)?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: queries.rs
 * - 概要: 本文と同じ強調色で検索語の候補を表示します。
 * - バージョン: 01.01.01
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

use super::{
	frame,
	grid::{MARK_COUNT, Palette},
	wide, window,
};
use crate::win32::theme;
use std::io;
use windows_sys::{
	Win32::{
		Foundation::HWND,
		Graphics::Gdi as g,
		UI::{Controls as cc, Shell, WindowsAndMessaging as wm},
	},
	core::w,
};

/// 検索語の操作番号です。
const QUERY: usize = window::BASE + 2;

//------------------------------------------------------------------------------
/** UI スレッドで検索画面だけに候補描画を登録します。失敗時は親の生成を中止します。 */
//------------------------------------------------------------------------------
pub(super) fn install(owner: HWND) -> io::Result<()> {
	// SAFETY: 外部状態を参照せず、サブクラスの寿命は検索画面と同じ。
	frame::check(unsafe { Shell::SetWindowSubclass(owner, Some(draw), QUERY, 0) })
}

//------------------------------------------------------------------------------
/** 編集可能なコンボを初期化します。途中失敗時は所有する親が子を回収します。 */
//------------------------------------------------------------------------------
pub(super) fn create(owner: &frame::Frame, u: i32) -> io::Result<HWND> {
	let h = frame::child(
		owner,
		w!("COMBOBOX"),
		"",
		wm::WS_TABSTOP
			| wm::WS_VSCROLL
			| (wm::CBS_DROPDOWN | wm::CBS_AUTOHSCROLL | wm::CBS_OWNERDRAWFIXED | wm::CBS_HASSTRINGS)
				as u32,
		QUERY,
	)?;
	// SAFETY: 同期設定する高さは項目と編集欄のピクセル値。
	unsafe {
		wm::SendMessageW(h, wm::CB_SETITEMHEIGHT, 0, (u + 6) as isize);
		wm::SendMessageW(h, wm::CB_SETITEMHEIGHT, usize::MAX, (u + 2) as isize);
		wm::SendMessageW(h, wm::CB_SETDROPPEDWIDTH, (32 * u) as usize, 0);
	}
	super::super::view::place(h, 9 * u, u, 21 * u, 16 * u)?;
	Ok(h)
}

//------------------------------------------------------------------------------
/** 検索画面を開いた際に編集部分の全体を選択します。 */
//------------------------------------------------------------------------------
pub(super) fn focus(h: HWND) {
	window::focus(h, false);
	// SAFETY: 編集可能なコンボへ選択範囲だけを渡す。
	unsafe {
		wm::SendMessageW(h, wm::CB_SETEDITSEL, 0, -65536);
	}
}

//------------------------------------------------------------------------------
/** 候補欄 h で選んだ色番号を色指定欄 palette に反映します。未選択または無効な番号の場合は変更しません。 */
//------------------------------------------------------------------------------
pub(super) fn choose(h: HWND, palette: HWND) {
	// SAFETY: 所有中のコンボから整数の項目データだけを取得する。
	unsafe {
		let i = wm::SendMessageW(h, wm::CB_GETCURSEL, 0, 0);
		// 編集部分への直接入力では色指定欄を維持する。
		if i >= 0 {
			let color = wm::SendMessageW(h, wm::CB_GETITEMDATA, i as usize, 0) as usize;
			// 自動色の項目を飛ばし、有効な色番号だけを反映する。
			if color < MARK_COUNT {
				wm::SendMessageW(palette, wm::CB_SETCURSEL, color + 1, 0);
			}
		}
	}
}

//------------------------------------------------------------------------------
/** 強調語の追加と色変更を反映します。全解除でも入力中の検索語を残します。 */
//------------------------------------------------------------------------------
pub(super) fn update(h: HWND, marks: &[(String, usize)]) {
	// SAFETY: UI 所有のコンボは文字列を複製し、項目データには色番号だけを保持する。
	unsafe {
		// 全解除の際は候補だけを消し、入力中の検索語を復元する。
		if marks.is_empty() {
			let query = window::text(h);
			wm::SendMessageW(h, wm::CB_RESETCONTENT, 0, 0);
			window::set(h, &query);
			return;
		}
		let count = wm::SendMessageW(h, wm::CB_GETCOUNT, 0, 0).max(0) as usize;
		// 登録順に項目と配色を対応させ、既存項目の色変更も反映する。
		for (i, (word, color)) in marks.iter().enumerate() {
			// 新しい候補を追加できなければ、後続の色番号がずれないよう打ち切る。
			if i >= count
				&& wm::SendMessageW(h, wm::CB_ADDSTRING, 0, wide(word).as_ptr() as isize) < 0
			{
				break;
			}
			wm::SendMessageW(h, wm::CB_SETITEMDATA, i, *color as isize);
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 現在のテーマの本文と同じ配色で検索候補を描き、選択中は枠を付けます。他の通知は親へ返します。
 *
 * # Safety
 * 同一スレッドの検索画面で Windows が通知中だけ有効な描画情報を渡す必要があります。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn draw(
	h: HWND,
	msg: u32,
	wp: usize,
	lp: isize,
	_: usize,
	_: usize,
) -> isize {
	// SAFETY: WM_DRAWITEM の同期通知に限定し、受け取った DC と文字列を保持しない。
	unsafe {
		// 検索語欄の有効な所有者描画通知だけを専用構造体として扱う。
		if msg != wm::WM_DRAWITEM || wp != QUERY || lp == 0 {
			return Shell::DefSubclassProc(h, msg, wp, lp);
		}
		let item = &*(lp as *const cc::DRAWITEMSTRUCT);
		let palette = Palette::new(theme::dark());
		// 保存済みの色番号を描画の都度変換し、対象外の値で表を引かない。
		let Some(&color) = palette.marks.get(item.itemData) else {
			return 0;
		};
		let index = item.itemID as usize;
		let len = wm::SendMessageW(item.hwndItem, wm::CB_GETLBTEXTLEN, index, 0);
		// 候補の取得失敗を文字列の長さとして扱わない。
		if len < 0 {
			return 0;
		}
		let mut buf = vec![0u16; len as usize + 1];
		let n = wm::SendMessageW(
			item.hwndItem,
			wm::CB_GETLBTEXT,
			index,
			buf.as_mut_ptr() as isize,
		);
		// 読み取れなかった候補を空欄や途中の文字列で描かない。
		if n < 0 {
			return 0;
		}
		let dc = item.hDC;
		let bg = g::SetBkColor(dc, color);
		let fg = g::SetTextColor(dc, palette.text);
		let rect = &item.rcItem;
		g::ExtTextOutW(
			dc,
			rect.left + 4,
			rect.top + 3,
			g::ETO_OPAQUE | g::ETO_CLIPPED,
			rect,
			buf.as_ptr(),
			n as u32,
			std::ptr::null(),
		);
		g::SetTextColor(dc, fg);
		g::SetBkColor(dc, bg);
		// 選択中の候補は強調色を残し、枠線で選択状態を示す。
		if item.itemState & cc::ODS_SELECTED != 0 {
			g::DrawFocusRect(dc, rect);
		}
		1
	}
}

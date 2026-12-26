//------------------------------------------------------------------------------
/*!
 * - ファイル: menu.rs
 * - 概要: 編集メニューと下部キーの操作番号を共有します
 * - バージョン: 01.06.00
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
	frame, wide,
	window::{BASE, ENCODINGS},
};
use crate::language::Labels;
use std::io;
use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging as wm};

/// F1 から F10 までの操作番号です
pub(super) const KEYS: [usize; 10] = [36, 4, 38, 39, 9, 28, 11, 10, 14, 37];

/// 操作中の文書を印刷するコマンド番号です
pub(super) const PRINT: usize = 43;
/// 印刷専用の文字サイズをポイントで並べます
pub(super) const POINTS: [u8; 12] = [6, 7, 8, 9, 10, 11, 12, 14, 16, 18, 20, 24];
/// 文字サイズのメニュー番号の先頭です
pub(super) const SIZE_BASE: usize = 100;
/// 初期値は従来と同じ 10 ポイントです
pub(super) const DEFAULT_SIZE: usize = 4;

//------------------------------------------------------------------------------
/** 編集画面のファイルメニュー内で印刷の文字サイズを一つだけ選択します */
//------------------------------------------------------------------------------
pub(super) fn print_size(h: HWND, index: usize) {
	let start = (BASE + SIZE_BASE) as u32;
	// SAFETY: 同じ UI スレッドで所有中のメニューの連続した項目だけを更新する
	unsafe {
		wm::CheckMenuRadioItem(
			wm::GetMenu(h),
			start,
			start + POINTS.len() as u32 - 1,
			start + index as u32,
			wm::MF_BYCOMMAND,
		);
	}
}

//------------------------------------------------------------------------------
/** 言語に合わせたキーの説明を返します */
//------------------------------------------------------------------------------
pub(super) fn label(t: &Labels, id: usize) -> &str {
	match id {
		36 => t.ed_previous,
		4 => t.ed_find,
		38 => t.ed_definition,
		39 => t.ed_references,
		9 => t.ed_line,
		28 => t.ed_box,
		11 => "Grep",
		10 => t.ed_outline,
		14 => t.ed_space,
		37 => t.ed_pair,
		_ => unreachable!(),
	}
}

/// 親へ移譲するまでメニューを所有します
struct Menu(wm::HMENU);
impl Drop for Menu {
	//------------------------------------------------------------------------------
	/** 途中失敗した未登録メニューとその子を破棄します */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 親への登録後は所有権を移している
		unsafe {
			wm::DestroyMenu(self.0);
		}
	}
}
impl Menu {
	//------------------------------------------------------------------------------
	/** UI スレッドで空のメニューを作り、失敗時はハンドルを返しません */
	//------------------------------------------------------------------------------
	fn new(bar: bool) -> io::Result<Self> {
		// SAFETY: 引数なしで新規所有ハンドルを取得する
		let h = unsafe {
			// ウィンドウに接続する最上位のメニューとその配下を作り分ける
			if bar {
				wm::CreateMenu()
			} else {
				wm::CreatePopupMenu()
			}
		};
		frame::check(i32::from(!h.is_null()))?;
		Ok(Self(h))
	}
	//------------------------------------------------------------------------------
	/** 作成済みの子を移譲します。追加失敗時は子を破棄します */
	//------------------------------------------------------------------------------
	fn add(&self, name: &str, child: Self) -> io::Result<()> {
		// SAFETY: 登録まで双方の所有権と表題を保持する
		frame::check(unsafe {
			wm::AppendMenuW(self.0, wm::MF_POPUP, child.0 as usize, wide(name).as_ptr())
		})?;
		std::mem::forget(child);
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** 項目とキー表記を登録し、失敗は呼出側に返します */
	//------------------------------------------------------------------------------
	fn item(&self, id: usize, name: &str, key: &str) -> io::Result<()> {
		// キー割り当てのない項目は区切り用のタブを付けない
		let caption = if key.is_empty() {
			name.to_string()
		} else {
			format!("{name}\t{key}")
		};
		// SAFETY: 同期登録が終わるまで文字列を保持する
		frame::check(unsafe { wm::AppendMenuW(self.0, 0, id, wide(&caption).as_ptr()) })
	}
}

//------------------------------------------------------------------------------
/** 単独・比較に応じて編集画面にメニューを取り付けます。失敗時は未登録分を回収します */
//------------------------------------------------------------------------------
pub(super) fn install(h: HWND, t: &Labels, pair: bool) -> io::Result<()> {
	let bar = Menu::new(true)?;
	let file = Menu::new(false)?;
	let edit = Menu::new(false)?;
	let search = Menu::new(false)?;
	let view = Menu::new(false)?;
	let settings = Menu::new(false)?;
	search.item(BASE + 30, t.ed_search, "Ctrl+F")?;
	// F1 から F10 の操作を共通の割り当て順に各メニューへ振り分ける
	for (i, id) in KEYS.into_iter().enumerate() {
		let parent = match id {
			28 => &edit,
			14 => &view,
			_ => &search,
		};
		let alt = match id {
			9 => " / Ctrl+G",
			10 => " / Ctrl+O",
			_ => "",
		};
		parent.item(BASE + id, label(t, id), &format!("F{}{alt}", i + 1))?;
	}
	file.item(BASE + 7, t.hex_save, "Ctrl+S")?;
	file.item(BASE + PRINT, t.viewer_print, "Ctrl+P")?;
	let sizes = Menu::new(false)?;
	for (index, points) in POINTS.iter().enumerate() {
		sizes.item(BASE + SIZE_BASE + index, &format!("{points} pt"), "")?;
	}
	file.add(t.ed_print_size, sizes)?;
	file.item(BASE + 60, t.ed_reload, "")?;
	let enc = Menu::new(false)?;
	// 自動判定を除き、明示して開き直せる文字コードを列挙する
	for (i, s) in ENCODINGS.iter().enumerate().skip(1) {
		enc.item(BASE + 60 + i, s, "")?;
	}
	file.add(t.ed_reopen, enc)?;
	file.item(2, t.search_close, "Alt+F4")?;
	// 編集操作をキー表記と組にして操作番号の取り違えを防ぐ
	for (id, title, key) in [
		(19, t.hex_undo, "Ctrl+Z"),
		(20, t.hex_redo, "Ctrl+Y"),
		(33, t.context_cut, "Ctrl+X"),
		(32, t.context_copy, "Ctrl+C"),
		(34, t.context_paste, "Ctrl+V"),
		(35, t.context_all, "Ctrl+A"),
	] {
		edit.item(BASE + id, title, key)?;
	}
	// 左右への反映は二つの文書を比較するときだけ選べるようにする
	if pair {
		edit.item(BASE + 24, t.ed_left, "")?;
		edit.item(BASE + 25, t.ed_right, "")?;
	}
	search.item(BASE + 23, t.ed_cancel, "")?;
	let tabs = Menu::new(false)?;
	// 指定できるタブ幅の順に並べ、選択処理と操作番号を合わせる
	for (i, name) in ["2", "4", "8"].into_iter().enumerate() {
		tabs.item(BASE + 40 + i, name, "")?;
	}
	settings.add(t.ed_tab_width, tabs)?;
	settings.item(BASE + 31, t.ed_typeface, "")?;
	// 完成した各メニューを表示順に親へ移し、所有者を一本化する
	for (title, child) in [
		(t.menu_file, file),
		(t.ed_menu_edit, edit),
		(t.ed_menu_search, search),
		(t.menu_view, view),
		(t.menu_settings, settings),
	] {
		bar.add(title, child)?;
	}
	// SAFETY: 成功時のみ画面へメニューの所有権を移す
	frame::check(unsafe { wm::SetMenu(h, bar.0) })?;
	std::mem::forget(bar);
	tab(h, 41);
	print_size(h, DEFAULT_SIZE);
	super::super::theme::apply_menu(h);
	Ok(())
}

//------------------------------------------------------------------------------
/** 有効な画面のタブ幅を排他的に表示します */
//------------------------------------------------------------------------------
pub(super) fn tab(h: HWND, id: usize) {
	// SAFETY: 同じメニュー内の連続した操作番号を指定する
	unsafe {
		wm::CheckMenuRadioItem(
			wm::GetMenu(h),
			(BASE + 40) as u32,
			(BASE + 42) as u32,
			(BASE + id) as u32,
			wm::MF_BYCOMMAND,
		);
	}
}

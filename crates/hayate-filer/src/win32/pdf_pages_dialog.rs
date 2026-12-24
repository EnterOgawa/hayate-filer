//------------------------------------------------------------------------------
/*!
 * - ファイル: pdf_pages_dialog.rs
 * - 概要: PDF のページ範囲やファイルの分割数、結合順を確認します
 * - バージョン: 01.07.00
 * - 作成日: 2026/12/22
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

use std::{
	ffi::OsStr,
	io,
	path::{Path, PathBuf},
};

use windows_sys::{
	Win32::{
		Foundation::{GetLastError, HWND, SetLastError},
		System::SystemServices::{SS_NOPREFIX, SS_PATHELLIPSIS},
		UI::{Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
	},
	core::w,
};

use super::{
	Screen, wide,
	workset_dialog::{Modal, with_modal},
};
use crate::language::Labels;

// 共通モーダルの確定、取消と、この画面で扱う入力欄、一覧、移動ボタンの識別子
const OK: usize = 1;
const CANCEL: usize = 2;
const RANGES: usize = 1960;
const LIST: usize = 1961;
const UP: usize = 1962;
const DOWN: usize = 1963;
const SPINNER: usize = 1964;
const RESTORE_BAT: usize = 1965;
const COUNT_CHANGED: usize = RANGES | ((wm::EN_CHANGE as usize) << 16);
const SELECTION_CHANGED: usize = LIST | ((wm::LBN_SELCHANGE as usize) << 16);

//------------------------------------------------------------------------------
/**
 * UI スレッドで主画面 ui から受け取った選択 paths を確認します。
 * 1 件なら分割範囲（空欄は全ページを個別に出力）、複数なら結合順と空文字列を返します。
 * 選択なしと取消は None、画面や入力の取得失敗はエラーです。ファイルには触れません
 */
//------------------------------------------------------------------------------
pub(super) fn choose(
	ui: &Screen,
	mut paths: Vec<PathBuf>,
) -> io::Result<Option<(Vec<PathBuf>, String)>> {
	// 操作開始時のパスを維持し、確定時にだけ範囲または並べ替え結果を呼び出し元へ渡す
	let ranges = match paths.as_slice() {
		[] => None,
		[source] => split(ui, source, None)?.map(|(ranges, _)| ranges),
		_ => merge(ui, &mut paths, Merge::Pdf)?.then(String::new),
	};
	Ok(ranges.map(|value| (paths, value)))
}

/// バイト単位で処理する確定済みの入力です
pub(super) struct Parts {
	/// 結合時はこの順に読みます
	pub(super) paths: Vec<PathBuf>,
	/// 分割後のファイル数です。結合時は未指定です
	pub(super) count: Option<u64>,
	/// 今回の分割に限り復元用バッチも出力します
	pub(super) restore_bat: bool,
}

/// 結合の説明と並べ替え可否を決めます
#[derive(PartialEq)]
enum Merge {
	/// PDF のページ結合です
	Pdf,
	/// 通常ファイルの連結です
	Files,
	/// 番号順を固定して復元します
	Numbered,
}

//------------------------------------------------------------------------------
/** UI スレッドで paths の分割数を一覧の source_size で検査するか、結合順を確認します。取消は None、不揃いな分割片や表示失敗はエラーです */
//------------------------------------------------------------------------------
pub(super) fn choose_parts(
	ui: &Screen,
	mut paths: Vec<PathBuf>,
	source_size: Option<u64>,
) -> io::Result<Option<Parts>> {
	let (count, restore_bat) = match paths.as_slice() {
		[] => return Ok(None),
		[source] => {
			let Some((value, restore_bat)) = split(
				ui,
				source,
				Some(source_size.ok_or(io::ErrorKind::NotFound)?),
			)?
			else {
				return Ok(None);
			};
			(
				Some(parse_count(&value).ok_or(io::ErrorKind::InvalidInput)?),
				restore_bat,
			)
		}
		_ => {
			let mode = if super::file_parts::prepare_merge(&mut paths)? {
				Merge::Numbered
			} else {
				Merge::Files
			};
			if !merge(ui, &mut paths, mode)? {
				return Ok(None);
			}
			(None, false)
		}
	};
	Ok(Some(Parts {
		paths,
		count,
		restore_bat,
	}))
}

//------------------------------------------------------------------------------
/** 分割数 text は十進数字だけを許可し、空欄や桁あふれは None を返します */
//------------------------------------------------------------------------------
fn parse_count(text: &str) -> Option<u64> {
	let digits = text.trim();
	if !digits.bytes().all(|b| b.is_ascii_digit()) {
		return None;
	}
	digits.parse().ok()
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで modal の下部 top に言語 t の保存先の説明 hintと操作 action を配置します。
 * 取消ボタンの借用ハンドルを返します。失敗時は親が子を破棄します
 */
//------------------------------------------------------------------------------
fn footer(modal: &Modal<'_>, t: &Labels, action: &str, top: i32, hint: &str) -> io::Result<HWND> {
	modal.place(w!("STATIC"), hint, SS_NOPREFIX, 0, (12, top, 496, 20))?;
	modal.place(
		w!("BUTTON"),
		action,
		wm::WS_TABSTOP | wm::BS_DEFPUSHBUTTON as u32,
		OK,
		(292, top + 26, 112, 26),
	)?;
	modal.place(
		w!("BUTTON"),
		t.key_cancel,
		wm::WS_TABSTOP,
		CANCEL,
		(412, top + 26, 96, 26),
	)
}

//------------------------------------------------------------------------------
/** 入力 bytes を count 個に分けたときのサイズと個数を出力順で示します。分割できない場合は None です */
//------------------------------------------------------------------------------
fn preview(bytes: u64, count: u64) -> Option<String> {
	let (base, extra) = super::file_parts::distribution(bytes, count)?;
	let amount = |n| {
		let label = super::copy_dialog::amount(n);
		if n >= 1024 {
			format!("{label} ({n} B)")
		} else {
			label
		}
	};
	Some(if extra == 0 {
		amount(base)
	} else {
		format!(
			"{} × {}  /  {} × {}",
			amount(base + 1),
			extra,
			amount(base),
			count - extra
		)
	})
}

//------------------------------------------------------------------------------
/**
 * ui を所有するスレッドで source と分割例を表示し、bytes があれば分割数とバッチ作成指定、それ以外はページ範囲と偽を返します。
 * 取消は None、画面や入力の取得失敗はエラーです
 */
//------------------------------------------------------------------------------
fn split(ui: &Screen, source: &Path, bytes: Option<u64>) -> io::Result<Option<(String, bool)>> {
	let t = ui.layout.language.labels();
	let parts = bytes.is_some();
	let default_count = if parts { "2" } else { "" };
	let title = if parts { t.parts_split } else { t.pdf_split };
	let hint_bottom = if parts { 158 } else { 116 };
	let top = hint_bottom + if parts { 28 } else { 0 };
	with_modal(ui, title, (520, top + 64), |modal| {
		let offset = if let Some(length) = bytes {
			let amount = super::copy_dialog::amount(length);
			let exact = if length >= 1024 {
				format!("  ({length} B)")
			} else {
				String::new()
			};
			modal.place(
				w!("STATIC"),
				&format!("{}   {amount}{exact}", t.size),
				SS_NOPREFIX,
				0,
				(12, 36, 496, 18),
			)?;
			24
		} else {
			0
		};
		modal.place(
			w!("STATIC"),
			&source.to_string_lossy(),
			SS_NOPREFIX | SS_PATHELLIPSIS,
			0,
			(12, 12, 496, 18),
		)?;
		modal.place(
			w!("STATIC"),
			if parts {
				t.parts_count
			} else {
				t.pdf_split_hint
			},
			SS_NOPREFIX,
			0,
			(12, 38 + offset, 496, 18),
		)?;
		let field = modal.place(
			w!("EDIT"),
			default_count,
			wm::WS_TABSTOP | wm::WS_BORDER | wm::ES_AUTOHSCROLL as u32,
			RANGES,
			(12, 58 + offset, 496, 20),
		)?;
		let hint = modal.place(
			w!("STATIC"),
			if parts { "" } else { t.pdf_split_example },
			SS_NOPREFIX,
			0,
			(12, 85 + offset, 496, hint_bottom - offset - 88),
		)?;
		// チェック状態は保存せず、分割画面を開くたびにオフから始める
		let restore = if parts {
			Some(modal.place(
				w!("BUTTON"),
				t.parts_restore_bat,
				wm::WS_TABSTOP | wm::BS_AUTOCHECKBOX as u32,
				RESTORE_BAT,
				(12, hint_bottom, 496, 22),
			)?)
		} else {
			None
		};
		let cancel = footer(
			modal,
			t,
			title,
			top,
			if parts {
				t.parts_hint
			} else {
				t.pdf_output_hint
			},
		)?;
		let Some(length) = bytes else {
			modal.show(field);
			return if modal.next_action(cancel, Some(field), &[])? == OK {
				read_ranges(field).map(|ranges| Some((ranges, false)))
			} else {
				Ok(None)
			};
		};
		// PDF の範囲指定には付けず、分割数だけを標準の上下ボタンと連動させる
		let spinner = modal.place(
			cc::UPDOWN_CLASSW,
			"",
			cc::UDS_ALIGNRIGHT | cc::UDS_ARROWKEYS | cc::UDS_SETBUDDYINT | cc::UDS_NOTHOUSANDS,
			SPINNER,
			(488, 58 + offset, 20, 20),
		)?;
		let upper = length.clamp(2, super::file_parts::MAX_PARTS);
		// SAFETY: 同じモーダルの子同士を関連付け、32ビット範囲に収まる個数を同期設定する
		unsafe {
			wm::SendMessageW(spinner, cc::UDM_SETRANGE32, 2, upper as isize);
			wm::SendMessageW(spinner, cc::UDM_SETBUDDY, field as usize, 0);
			wm::SendMessageW(spinner, cc::UDM_SETPOS32, 0, 2);
			kb::EnableWindow(spinner, i32::from(upper > 2));
		}
		// SAFETY: 使用中のモーダルが所有する確定ボタンを借用する
		let button = unsafe { wm::GetDlgItem(modal.handle, OK as i32) };
		let mut action = COUNT_CHANGED;
		let mut initial = true;
		loop {
			// 入力変更時と確定時に同じ検査を行い、Enter でも無効な指定を受理しない
			let value = read_ranges(field)?;
			let sizes = parse_count(&value).and_then(|count| preview(length, count));
			if action == OK && sizes.is_some() {
				// SAFETY: この分割画面のチェックボックスを破棄前に同じスレッドで照会する
				let enabled = restore.is_some_and(|h| unsafe {
					wm::SendMessageW(h, wm::BM_GETCHECK, 0, 0) == cc::BST_CHECKED as isize
				});
				return Ok(Some((value, enabled)));
			}
			let text = match sizes.as_deref() {
				Some(label) => format!("{}   {label}", t.parts_size),
				None if length < 2 => t.parts_tiny.to_owned(),
				None => format!("{}  {}", t.parts_unavailable, t.parts_invalid),
			};
			// SAFETY: 同じ画面の子に同期的に案内と有効状態を反映する
			unsafe {
				wm::SetWindowTextW(hint, wide(&text).as_ptr());
				kb::EnableWindow(button, i32::from(sizes.is_some()));
			}
			if initial {
				modal.show(field);
				let end = default_count.len();
				// SAFETY: 初回だけ編集欄の数値部分を選択する
				unsafe { wm::SendMessageW(field, cc::EM_SETSEL, 0, end as isize) };
				initial = false;
			}
			action = modal.next_action(cancel, Some(field), &[COUNT_CHANGED])?;
			if !matches!(action, COUNT_CHANGED | OK) {
				return Ok(None);
			}
		}
	})
}

//------------------------------------------------------------------------------
/** UI スレッドで編集中の field を読み取ります。読み取り失敗や不正な UTF-16 を空欄として扱いません */
//------------------------------------------------------------------------------
fn read_ranges(field: HWND) -> io::Result<String> {
	// SAFETY: 所有中の EDIT を同じスレッドから照会し、長さ 0 のときだけ直後のエラー値を調べる
	let length = unsafe {
		SetLastError(0);
		let length = wm::GetWindowTextLengthW(field);
		// 読み取り不能なときに意図せず全ページを出力するのを防ぐ
		if length == 0 && GetLastError() != 0 {
			return Err(io::Error::last_os_error());
		}
		length
	};
	let capacity = length.checked_add(1).ok_or(io::ErrorKind::InvalidData)?;
	let mut text = vec![0_u16; capacity as usize];
	// SAFETY: 終端を含む UTF-16 単位数と同じ長さの領域を同期呼び出しの間だけ貸す
	let copied = unsafe { wm::GetWindowTextW(field, text.as_mut_ptr(), capacity) };
	// 途中までしか読めなかった範囲で分割を開始しない
	if copied != length {
		return Err(io::ErrorKind::InvalidData.into());
	}
	String::from_utf16(&text[..length as usize]).map_err(|_| io::ErrorKind::InvalidData.into())
}

//------------------------------------------------------------------------------
/**
 * 結合順の確認で複数の親を含む場合は path 全体を、共通の親を持つ場合はファイル名を借用します。
 * ファイル名を切り出せないパスは全体を返し、別の項目に置き換えません
 */
//------------------------------------------------------------------------------
fn merge_name(path: &Path, multiple_folders: bool) -> &OsStr {
	// 別のフォルダにある同名ファイルを並べ替えた後でも区別できるようにする
	if multiple_folders {
		path.as_os_str()
	} else {
		path.file_name().unwrap_or(path.as_os_str())
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで list の行 index に label を挿入し、横幅の算出用に終端込みの UTF-16 長を返します。
 * 挿入失敗、位置の不一致はエラーです
 */
//------------------------------------------------------------------------------
fn insert(list: HWND, index: usize, label: &OsStr) -> io::Result<usize> {
	let name = wide(&label.to_string_lossy());
	// SAFETY: 並べ替えを行わない標準一覧へ、同期呼び出し中だけ終端付きの表示名を貸す
	let row = unsafe { wm::SendMessageW(list, wm::LB_INSERTSTRING, index, name.as_ptr() as isize) };
	// 一部のファイルが欠けた状態や、表示と実際の結合順が違う状態を許さない
	match row {
		n if n == wm::LB_ERRSPACE as isize => Err(io::ErrorKind::OutOfMemory.into()),
		n if usize::try_from(n).ok() == Some(index) => Ok(name.len()),
		_ => Err(io::ErrorKind::InvalidData.into()),
	}
}

//------------------------------------------------------------------------------
/** 選択行 current を action に従い隣の行と交換します。範囲外や移動不能なら paths を維持して None を返します */
//------------------------------------------------------------------------------
fn move_file(paths: &mut [PathBuf], current: usize, action: usize) -> Option<usize> {
	// 無効な行や端での連続操作を、反対端への移動にしない
	let next = match action {
		UP if (1..paths.len()).contains(&current) => current - 1,
		DOWN if current < paths.len().saturating_sub(1) => current + 1,
		_ => return None,
	};
	paths.swap(current, next);
	Some(next)
}

//------------------------------------------------------------------------------
/**
 * UI スレッドでmode に応じて結合候補 paths の順序を確認し、確定時のみ true を返します。
 * 取消・画面操作失敗時には途中の並びを呼び出し元で破棄します。表示名からパスを復元しません
 */
//------------------------------------------------------------------------------
fn merge(ui: &Screen, paths: &mut [PathBuf], mode: Merge) -> io::Result<bool> {
	let t = ui.layout.language.labels();
	let (title, hint) = match mode {
		Merge::Pdf => (t.pdf_merge, t.pdf_merge_hint),
		Merge::Numbered => (t.parts_merge, t.parts_order),
		Merge::Files => (t.parts_merge, t.parts_merge_hint),
	};
	with_modal(ui, title, (520, 278), |modal| {
		modal.place(w!("STATIC"), hint, SS_NOPREFIX, 0, (12, 12, 496, 30))?;
		let list = modal.place(
			w!("LISTBOX"),
			"",
			wm::WS_TABSTOP
				| wm::WS_BORDER
				| wm::WS_VSCROLL
				| wm::WS_HSCROLL
				| (wm::LBS_NOTIFY | wm::LBS_NOINTEGRALHEIGHT) as u32,
			LIST,
			(12, 42, 392, 160),
		)?;
		let up = modal.place(
			w!("BUTTON"),
			t.favorite_up,
			wm::WS_TABSTOP,
			UP,
			(412, 42, 96, 26),
		)?;
		let down = modal.place(
			w!("BUTTON"),
			t.favorite_down,
			wm::WS_TABSTOP,
			DOWN,
			(412, 76, 96, 26),
		)?;
		let cancel = footer(modal, t, title, 214, t.pdf_output_hint)?;
		let multiple_folders = paths
			.windows(2)
			.any(|pair| pair[0].parent() != pair[1].parent());
		let mut longest = 0;
		// 開始時の順に全件登録し、長いファイル名は横スクロールで末尾まで確認できるようにする
		for (index, path) in paths.iter().enumerate() {
			longest = longest.max(insert(list, index, merge_name(path, multiple_folders))?);
		}
		// SAFETY: 所有する一覧に文字高を基準にした幅と、登録済みの先頭行を指定する
		unsafe {
			wm::SendMessageW(
				list,
				wm::LB_SETHORIZONTALEXTENT,
				longest * modal.units as usize,
				0,
			);
			// 選択がないまま移動ボタンを有効にしない
			if wm::SendMessageW(list, wm::LB_SETCURSEL, 0, 0) < 0 {
				return Err(io::ErrorKind::InvalidData.into());
			}
			kb::EnableWindow(up, 0);
			if mode == Merge::Numbered {
				kb::EnableWindow(down, 0);
			}
		}
		modal.show(list);
		// 確定または取消まで、選択が変わるたびに移動可能な方向だけを有効にする
		loop {
			let action =
				modal.next_action(cancel, None, &[OK, LIST, UP, DOWN, SELECTION_CHANGED])?;
			// 一覧上での Enter も確定操作として扱い、選択だけの変更では並べ替えない
			match action {
				OK | LIST => return Ok(true),
				SELECTION_CHANGED | UP | DOWN if mode == Merge::Numbered => continue,
				SELECTION_CHANGED | UP | DOWN => {}
				_ => return Ok(false),
			}
			// SAFETY: 同じ画面で所有する単一選択リストの行番号を操作のたびに照会する
			let selected = unsafe { wm::SendMessageW(list, wm::LB_GETCURSEL, 0, 0) };
			let mut current = usize::try_from(selected).map_err(|_| io::ErrorKind::InvalidData)?;
			// 移動できる場合だけ一覧の該当行を差し替え、同じファイルを選び続ける
			if let Some(next) = move_file(paths, current, action) {
				// SAFETY: 移動元は一覧から取得した登録済みの行。削除失敗なら結合を中止する
				if unsafe { wm::SendMessageW(list, wm::LB_DELETESTRING, current, 0) } < 0 {
					return Err(io::ErrorKind::InvalidData.into());
				}
				insert(list, next, merge_name(&paths[next], multiple_folders))?;
				// SAFETY: 同じ一覧に挿入した行へ選択を移し、移動ボタンが無効になっても入力を保つ
				unsafe {
					// 選択を復元できなければ途中の並びは破棄する
					if wm::SendMessageW(list, wm::LB_SETCURSEL, next, 0) < 0 {
						return Err(io::ErrorKind::InvalidData.into());
					}
					kb::SetFocus(list);
				}
				current = next;
			}
			// SAFETY: 同じスレッドが所有するボタンの有効状態だけを更新する
			unsafe {
				kb::EnableWindow(up, i32::from(current > 0));
				kb::EnableWindow(down, i32::from(current + 1 < paths.len()));
			}
		}
	})
}

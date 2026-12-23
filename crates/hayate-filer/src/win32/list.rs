//------------------------------------------------------------------------------
/*!
 * - ファイル: list.rs
 * - 概要: Win32 のファイル一覧に列と表示行を設定します。
 * - バージョン: 01.18.01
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

pub(super) mod live;
use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::rc::Rc;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{
	RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RedrawWindow,
};
use windows_sys::Win32::UI::Controls::{
	LVCF_FMT, LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT, LVCFMT_RIGHT, LVCOLUMNW, LVCOLUMNW_FORMAT,
	LVIF_IMAGE, LVIF_TEXT, LVITEMW, LVM_GETCOLUMNWIDTH, LVM_GETHEADER, LVM_GETNEXTITEM,
	LVM_INSERTCOLUMNW, LVM_SETCOLUMNW, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE,
	LVNI_SELECTED, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
	GetSystemMetrics, IsWindowVisible, SM_CXEDGE, SM_CXVSCROLL, SendMessageW, WM_SETREDRAW,
};

use super::{Pane, timestamp, transfer::Copies, wide};
use crate::listing::Entry;
use crate::settings::Language;
use windows_sys::Win32::UI::Controls as cc;

// 詳細表示で使用する各列のインデックス。
const NAME_COLUMN: usize = 0;
const SIZE_COLUMN: usize = 1;
const TYPE_COLUMN: usize = 2;
const MODIFIED_COLUMN: usize = 3;

// ペインの幅に応じて調整する名前列の最小幅と最大幅（ピクセル）。
const MIN_NAME_WIDTH_PX: i32 = 150;
const MAX_NAME_WIDTH_PX: i32 = 320;

// 名前、サイズ、種類、更新日時の列の初期幅（ピクセル）と配置。
const COLUMN_LAYOUT: [(i32, LVCOLUMNW_FORMAT); 4] = [
	(MAX_NAME_WIDTH_PX, LVCFMT_LEFT),
	(90, LVCFMT_RIGHT),
	(112, LVCFMT_LEFT),
	(146, LVCFMT_LEFT),
];

// 呼び出し元が装着する小アイコンのイメージリスト内のインデックス。
const DIRECTORY_IMAGE: i32 = 0;
const FILE_IMAGE: i32 = 1;

//------------------------------------------------------------------------------
/**
 * 名前、サイズ、項目の種類、更新日時の列を作成します。
 * 行全体の選択表示とダブルバッファを有効にします。
 *
 * # Arguments
 *
 * - `list`: 呼び出し元が所有する、作成直後の詳細表示用リストビュー。
 * - `language`: 作成する列見出しの言語。
 *
 * # Returns
 *
 * 全列を作成すると `Ok(())` を返します。
 *
 * # Errors
 *
 * 列を作成できない場合はエラーを返します。途中まで作成した列は残るため、
 * 呼び出し元が一覧を破棄して初期化をやり直します。
 */
//------------------------------------------------------------------------------
pub(super) fn init(list: HWND, language: Language) -> io::Result<()> {
	let styles = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
	// SAFETY: 所有スレッド上の有効なリストビューに、数値のスタイルだけを同期送信する。
	unsafe {
		SendMessageW(
			list,
			LVM_SETEXTENDEDLISTVIEWSTYLE,
			styles as usize,
			styles as isize,
		)
	};

	// 詳細表示の先頭から定義順に列を作成する。
	for (index, (caption, (width, format))) in headings(language)
		.into_iter()
		.zip(COLUMN_LAYOUT)
		.enumerate()
	{
		let mut caption = wide(caption);
		let column = LVCOLUMNW {
			mask: LVCF_FMT | LVCF_TEXT | LVCF_WIDTH,
			fmt: format,
			cx: width,
			pszText: caption.as_mut_ptr(),
			..Default::default()
		};
		// SAFETY: 一覧と NUL 終端の列名は同期呼び出し中に有効で、一覧が文字列を複製する。
		let inserted =
			unsafe { SendMessageW(list, LVM_INSERTCOLUMNW, index, &raw const column as isize) };
		// 列が欠けた一覧を使用させず、呼び出し元に破棄を委ねる。
		if inserted < 0 {
			return Err(io::Error::other("ファイル一覧の列を作成できませんでした。"));
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 詳細表示用の `list` の列見出しを `language` の表示に切り替えます。
 *
 * # Returns
 *
 * 全見出しの変更に成功した場合は `Ok(())` を返します。列の幅と行の状態を保持します。
 *
 * # Errors
 *
 * 見出し変更が拒否された場合にエラーを返します。それまでに変更した見出しは残ります。
 */
//------------------------------------------------------------------------------
pub(super) fn translate(list: HWND, language: Language) -> io::Result<()> {
	// 列の順で見出しだけを設定し、ユーザーによる列幅の変更を保持する。
	for (index, caption) in headings(language).into_iter().enumerate() {
		let mut caption = wide(caption);
		let column = LVCOLUMNW {
			mask: LVCF_TEXT,
			pszText: caption.as_mut_ptr(),
			..Default::default()
		};
		// SAFETY: 有効な一覧を所有するスレッドで、構造体と NUL 終端文字列を同期的に借用させる。
		let changed =
			unsafe { SendMessageW(list, LVM_SETCOLUMNW, index, &raw const column as isize) };
		// 変更に失敗した見出し以降の更新を中止する。
		if changed == 0 {
			return Err(io::Error::other(
				"ファイル一覧の列見出しを変更できませんでした。",
			));
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** `language` の列見出しを詳細表示の列番号順で返します。 */
//------------------------------------------------------------------------------
fn headings(language: Language) -> [&'static str; 4] {
	let labels = language.labels();
	[labels.name, labels.size, labels.kind, labels.modified]
}

//------------------------------------------------------------------------------
/**
 * 仮想一覧の参照先を、設定上限まで列挙した結果へ入れ替えます。
 *
 * # Arguments
 *
 * - `pane`: 一覧と列挙結果、およびこのペインの表示順。
 * - `language`: 項目の種類を表示する言語。
 *
 * # Returns
 *
 * 入れ替えに成功すると `Ok(())` を返します。空の入力は行を消去します。
 *
 * # Errors
 *
 * 件数の変更に失敗するとエラーを返します。表示中の一覧は結果にかかわらず再描画を再開します。
 */
//------------------------------------------------------------------------------
pub(super) fn fill(pane: &Pane, language: Language) -> io::Result<()> {
	let list = pane.list;
	// SAFETY: list は呼び出し元の所有スレッド上で有効なウィンドウハンドル。
	let visible = unsafe { IsWindowVisible(list) } != 0;
	// 非表示のペインは表示状態を変えないよう、表示中の一覧だけ再描画を止める。
	if visible {
		// SAFETY: 有効な一覧へポインターを含まない同期メッセージを送る。
		unsafe { SendMessageW(list, WM_SETREDRAW, 0, 0) };
	}
	let result = replace_rows(pane, language).and_then(|_| mark_sort(pane));
	// 再描画を止めた一覧は失敗した場合も復帰させる。
	if visible {
		// SAFETY: list は有効であり、NULL は一覧全体の再描画を指定する。
		let scheduled = unsafe {
			SendMessageW(list, WM_SETREDRAW, 1, 0);
			RedrawWindow(
				list,
				null(),
				null_mut(),
				RDW_ERASE | RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN,
			)
		};
		// 行更新の障害を優先し、行更新が成功した場合は再描画の障害を返す。
		if scheduled == 0 && result.is_ok() {
			return Err(io::Error::other("ファイル一覧を再描画できませんでした。"));
		}
	}
	result
}

/// 画面全体を借用せずに同期描画に応答するための読み取り専用データです。
struct Rows {
	/// 表示中の画像を照合する一覧の世代。
	key: super::Key,
	/// コントロールの所有スレッドでだけ比較するハンドルです。
	list: HWND,
	/// ワーカーが取得した項目をペインと共有します。
	entries: Rc<Vec<Entry>>,
	/// 表示位置から列挙位置への対応です。
	order: Rc<Vec<usize>>,
	/// 列の表示に使用する言語です。
	language: Language,
}

thread_local! {
	/// UI スレッドに属する最大三面。画面破棄後はスレッド終了時に解放されます。
	static ROWS: std::cell::RefCell<[Option<Rows>; 3]> = const { std::cell::RefCell::new([None,None,None]) };
}

//------------------------------------------------------------------------------
/** pane の旧選択を解除し、仮想一覧の表示順と言語を切り替えます。件数設定に失敗したら画面更新を中止します。 */
//------------------------------------------------------------------------------
fn replace_rows(pane: &Pane, language: Language) -> io::Result<()> {
	let list = pane.list;
	// SAFETY: 同一スレッドの仮想一覧の件数だけを変更し、選択とフォーカスをリセットする
	super::frame::check(unsafe { SendMessageW(list, cc::LVM_SETITEMCOUNT, 0, 0) } as i32)?;
	register(pane, language);
	// SAFETY: 仮想一覧へ登録済みの行数だけを同期送信する。
	super::frame::check(
		unsafe { SendMessageW(list, cc::LVM_SETITEMCOUNT, pane.order.len(), 0) } as i32,
	)
}

//------------------------------------------------------------------------------
/** 表示通知が参照する行情報を UI スレッド内で置き換えます。 */
//------------------------------------------------------------------------------
fn register(pane: &Pane, language: Language) {
	let list = pane.list;
	ROWS.with_borrow_mut(|all| {
		all[pane.key.pane as usize] = Some(Rows {
			key: pane.key,
			list,
			entries: Rc::clone(&pane.entries),
			order: Rc::clone(&pane.order),
			language,
		});
	});
}

//------------------------------------------------------------------------------
/**
 * 一覧から要求されたセルの文字列と画像を info に設定します。範囲外は無視します。
 *
 * # Safety
 *
 * UI スレッドの LVN_GETDISPINFOW 通知中だけ呼び出し、文字列要求時の出力先は
 * cchTextMax 個の UTF-16 コード単位を書き込める領域でなければなりません。
 */
//------------------------------------------------------------------------------
pub(super) unsafe fn display(info: &mut cc::NMLVDISPINFOW) {
	ROWS.with_borrow(|all| {
		// 通知元の仮想一覧が既に破棄されていれば応答しない
		let Some(rows) = all.iter().flatten().find(|r| r.list == info.hdr.hwndFrom) else {
			return;
		};
		let item = &mut info.item;
		// 更新前の行番号を新しい一覧に誤適用しない
		let Some(entry) = rows
			.order
			.get(item.iItem as usize)
			.and_then(|&i| rows.entries.get(i))
		else {
			return;
		};
		let extension = Path::new(&entry.name)
			.extension()
			.filter(|ext| !ext.is_empty());
		// 画像を要求された列だけに番号を返す
		if item.mask & LVIF_IMAGE != 0 {
			// 取得済みの固有アイコンを標準画像より優先する
			item.iImage = if let Some(icon) =
				super::file_icons::image(rows.key, rows.order[item.iItem as usize], entry.is_dir)
			{
				icon
			// 固有画像を待つフォルダには代替画像を使う
			} else if entry.is_dir {
				DIRECTORY_IMAGE
			} else {
				extension.map_or(FILE_IMAGE, super::icons::file_index)
			};
		}
		// 文字バッファを受け取った場合だけ表示名を書き込む
		if item.mask & LVIF_TEXT == 0 || item.pszText.is_null() || item.cchTextMax <= 0 {
			return;
		}
		let labels = rows.language.labels();
		let text = match item.iSubItem as usize {
			NAME_COLUMN => entry.name.to_string_lossy().into_owned(),
			SIZE_COLUMN => entry
				.size
				.map_or_else(String::new, |size| format!("{size} B")),
			TYPE_COLUMN if entry.is_dir => labels.folder.to_owned(),
			TYPE_COLUMN => extension.map_or_else(
				|| labels.file.to_owned(),
				|ext| format!("{} {}", ext.to_string_lossy(), labels.file),
			),
			MODIFIED_COLUMN => timestamp(entry.modified),
			_ => String::new(),
		};
		let mut text = wide(&text);
		let length = text.len().min(item.cchTextMax as usize);
		text[length - 1] = 0;
		// SAFETY: 通知先とは独立した終端付き文字列を、指定容量の範囲内で出力する
		unsafe {
			std::ptr::copy_nonoverlapping(text.as_ptr(), item.pszText, length);
		}
	});
}

//------------------------------------------------------------------------------
/**
 * 他の列と縦スクロールバーの幅を確保し、名前列に残りの幅を割り当てます。
 *
 * # Arguments
 *
 * - `list`: 初期化済みの詳細表示用リストビュー。
 * - `width`: 一覧ウィンドウに割り当てた幅（ピクセル）。
 * - `px`: 指定した文字高（ピクセル）。
 *
 * # Errors
 *
 * 見出しの再描画を予約できなければエラーを返し、一覧の内容は維持します。
 *
 * # Notes
 *
 * サイズ、項目の種類、更新日時の列幅は現在の設定を使用します。
 * 名前列は 9 pt 換算で 150～320 ピクセルで調整し、領域からはみ出す部分は水平スクロールで表示できます。
 */
//------------------------------------------------------------------------------
pub(super) fn resize(list: HWND, width: i32, px: i32) -> io::Result<()> {
	// SAFETY: 一覧と既存列は有効。各メッセージにはデータポインターを渡さない。
	unsafe {
		let size = SendMessageW(list, LVM_GETCOLUMNWIDTH, SIZE_COLUMN, 0) as i32;
		let kind = SendMessageW(list, LVM_GETCOLUMNWIDTH, TYPE_COLUMN, 0) as i32;
		let modified = SendMessageW(list, LVM_GETCOLUMNWIDTH, MODIFIED_COLUMN, 0) as i32;
		let frame = GetSystemMetrics(SM_CXVSCROLL) + 2 * GetSystemMetrics(SM_CXEDGE);
		let name_width = width
			.saturating_sub(size)
			.saturating_sub(kind)
			.saturating_sub(modified)
			.saturating_sub(frame)
			.clamp(MIN_NAME_WIDTH_PX * px / 12, MAX_NAME_WIDTH_PX * px / 12);
		// 上下の境界移動では列幅を変えず、見出しの一部だけが再描画されるのを避ける
		if SendMessageW(list, LVM_GETCOLUMNWIDTH, NAME_COLUMN, 0) != name_width as isize {
			SendMessageW(list, LVM_SETCOLUMNWIDTH, NAME_COLUMN, name_width as isize);
		}
		// 列見出しは一覧とは独立した子なので、移動後に全列をまとめて描き直す
		let header = SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND;
		// ヘッダーが存在する場合はサイズ変更後の見出しも描き直す
		if !header.is_null() {
			super::frame::check(RedrawWindow(
				header,
				null(),
				null_mut(),
				RDW_INVALIDATE | RDW_ERASE,
			))?;
		}
		Ok(())
	}
}

//------------------------------------------------------------------------------
/**
 * 単一選択リストビューで現在選択されている行を調べます。
 *
 * # Arguments
 *
 * - `list`: 初期化済みの単一選択リストビュー。
 *
 * # Returns
 *
 * 選択中の行の 0 始まりの番号を返します。選択がなければ `None` を返します。
 */
//------------------------------------------------------------------------------
fn selected(list: HWND) -> Option<usize> {
	// SAFETY: 有効な一覧に検索開始位置 -1 と選択フラグだけを同期送信する。
	let index = unsafe { SendMessageW(list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize) };
	usize::try_from(index).ok()
}

//------------------------------------------------------------------------------
/** 初期化時と文字高 px の変更時だけ一覧の列幅を調整し、通常の再配置では利用者の調整を残します。 */
//------------------------------------------------------------------------------
pub(super) fn scale_columns(list: HWND, px: i32) {
	// 可変幅の名前列を除いて各列を文字寸法に合わせる
	for (index, (width, _)) in COLUMN_LAYOUT.iter().enumerate().skip(1) {
		// SAFETY: 初期化済みの子に列番号と幅だけを送る
		unsafe {
			SendMessageW(list, LVM_SETCOLUMNWIDTH, index, (width * px / 12) as isize);
		}
	}
}

//------------------------------------------------------------------------------
/** 選択した表示行と元の列挙位置を返します。選択がない場合や不正な行は None とします。 */
//------------------------------------------------------------------------------
pub(super) fn selected_entry(pane: &Pane) -> Option<(usize, usize)> {
	let row = selected(pane.list)?;
	Some((row, *pane.order.get(row)?))
}

//------------------------------------------------------------------------------
/** 列挙直後の名前順の行へペインの並べ替えを適用します。描画失敗時は呼び出し元で画面を閉じます。 */
//------------------------------------------------------------------------------
pub(super) fn refresh(pane: &mut Pane, language: Language) -> io::Result<()> {
	// 列挙結果はすでに名前の昇順なので、初期表示では比較を省略する
	pane.order = if pane.sort == Default::default() {
		(0..pane.entries.len()).collect::<Vec<_>>().into()
	} else {
		pane.sort.order(&pane.entries).into()
	};
	fill(pane, language)
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで folder を表示する各ペインの old を new に置き換えます。
 * 行の件数、順序、選択、スクロール位置は保持します。削除済みや移動済みの行には触れません。
 * 既に進行している別操作の列挙だけは旧名の結果が届かないよう再予約します。
 */
//------------------------------------------------------------------------------
pub(super) fn renamed(
	ui: &mut super::Screen,
	folder: &Path,
	old: &std::ffi::OsStr,
	new: &std::ffi::OsStr,
) -> io::Result<()> {
	renamed_many(ui, folder, &[(old.to_owned(), new.to_owned())])
}

//------------------------------------------------------------------------------
/** 同時に確定した変更を一覧に反映します。先に全行の旧名を照合し、選択・表示位置・アドレス入力を保持します。 */
//------------------------------------------------------------------------------
pub(super) fn renamed_many(
	ui: &mut super::Screen,
	folder: &Path,
	changes: &[(std::ffi::OsString, std::ffi::OsString)],
) -> io::Result<()> {
	let names: std::collections::HashMap<_, _> =
		changes.iter().map(|(old, new)| (old, new)).collect();
	let mut tree = false;
	// 同じ変更を表示している全ペインを調べる
	for (number, pane) in ui.panes.iter_mut().enumerate() {
		// 別のフォルダにある同名項目には触れない
		if pane.tabs[pane.current].path != folder {
			continue;
		}
		// 改名前の名前を含む列挙結果が届くのを防ぐ
		if pane.request.is_some() {
			let copies = pane.copies.take();
			super::advance(pane)?;
			pane.copies = copies;
		}
		let updates: Vec<_> = pane
			.order
			.iter()
			.enumerate()
			.filter_map(|(row, &index)| {
				names
					.get(&pane.entries[index].name)
					.map(|&name| (row, index, name))
			})
			.collect();
		// 表示対象に変更がなければ共有一覧を複製しない
		if updates.is_empty() {
			continue;
		}
		ROWS.with_borrow_mut(|all| all[pane.key.pane as usize] = None);
		let entries = Rc::make_mut(&mut pane.entries);
		// 変更対象の列挙位置だけを新しい名前に差し替える
		for &(_, index, name) in &updates {
			tree |= number == ui.active && entries[index].is_dir;
			entries[index].name.clone_from(name);
			super::file_icons::forget(pane.key, index);
		}
		register(pane, ui.layout.language);
		// SAFETY: 再登録した同一一覧の変更範囲のみを無効化し、仮想一覧が可視行を描画する。
		unsafe {
			SendMessageW(
				pane.list,
				cc::LVM_REDRAWITEMS,
				updates[0].0,
				updates[updates.len() - 1].0 as isize,
			);
		}
	}
	// 現在のツリーに影響する改名だけを同期する
	if tree {
		super::view::sync_listing(ui)?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** UI スレッドで選択中の全項目を、表示順に元の列挙位置で返します。 */
//------------------------------------------------------------------------------
pub(super) fn selected_indices(pane: &Pane) -> Vec<usize> {
	let mut indices = Vec::new();
	let mut row = usize::MAX;
	// 最後の選択行に達するまで列挙位置を集める
	loop {
		// SAFETY: 自スレッドの一覧の次の選択位置だけを同期照会する。
		row = unsafe { SendMessageW(pane.list, LVM_GETNEXTITEM, row, LVNI_SELECTED as isize) }
			as usize;
		// 選択の終端や失効した行で探索を終える
		let Some(&index) = pane.order.get(row) else {
			break;
		};
		indices.push(index);
	}
	indices
}

//------------------------------------------------------------------------------
/** UI スレッドで column を並べ替え、末尾表示の予約を解除して選択を復元します。失敗時もファイルには触れません。 */
//------------------------------------------------------------------------------
pub(super) fn sort_by_column(pane: &mut Pane, column: usize, language: Language) -> io::Result<()> {
	let selected = selected_indices(pane);
	pane.copies = None;
	pane.sort.click(column);
	// 削除済みの列挙位置は並べ替えても表示対象に戻さない。
	if pane.order.len() == pane.entries.len() {
		// 改名済みの列挙位置は現在の名前順とは限らない。
		pane.order = pane.sort.order(&pane.entries).into();
		fill(pane, language)?;
	} else {
		let mut live = vec![false; pane.entries.len()];
		// 残っている行だけを並べ替えの対象にする
		for &i in pane.order.iter() {
			live[i] = true;
		}
		let mut sorted = pane.sort.order(&pane.entries);
		sorted.retain(|&i| live[i]);
		pane.order = sorted.into();
		fill(pane, language)?;
	}
	// 行番号ではなく列挙時の位置で同一の対象を復元する
	if selected.is_empty() {
		return Ok(());
	}
	let mut positions = vec![0; pane.entries.len()];
	// 列挙位置から新しい表示行への逆引きを作る
	for (row, &index) in pane.order.iter().enumerate() {
		positions[index] = row;
	}
	// 元の選択項目を新しい行の位置で復元する
	for (n, index) in selected.into_iter().enumerate() {
		let row = positions[index];
		// 複数選択時もフォーカスは先頭の一件に限る
		let state = cc::LVIS_SELECTED | if n == 0 { cc::LVIS_FOCUSED } else { 0 };
		let item = LVITEMW {
			state,
			stateMask: state,
			..Default::default()
		};
		// SAFETY: 同じ UI スレッドで有効な行に同期送信し、構造体は呼び出し終了まで有効
		unsafe {
			super::frame::check(SendMessageW(
				pane.list,
				cc::LVM_SETITEMSTATE,
				row,
				&raw const item as isize,
			) as i32)?;
			// 再選択した先頭行を操作できる位置までスクロールする
			if n == 0 {
				SendMessageW(pane.list, cc::LVM_ENSUREVISIBLE, row, 0);
			}
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** ペインの並べ替え方向を見出しの矢印で示します。書式を取得できない場合は既存の配置を維持して失敗を返します。 */
//------------------------------------------------------------------------------
fn mark_sort(pane: &Pane) -> io::Result<()> {
	// SAFETY: 一覧が所有するヘッダーへ同期送信し、各書式の読み書き中は構造体を保持する
	unsafe {
		let header = SendMessageW(pane.list, LVM_GETHEADER, 0, 0) as HWND;
		// 全列で旧方向の矢印を解除してから見出しを更新する
		for column in 0..COLUMN_LAYOUT.len() {
			let mut info = cc::HDITEMW {
				mask: cc::HDI_FORMAT,
				..Default::default()
			};
			super::frame::check(SendMessageW(
				header,
				cc::HDM_GETITEMW,
				column,
				&raw mut info as isize,
			) as i32)?;
			let old = info.fmt;
			info.fmt &= !(cc::HDF_SORTUP | cc::HDF_SORTDOWN);
			// 現在の並べ替え基準だけを強調する
			if column == pane.sort.column {
				// 降順か昇順かを矢印の向きに変換する
				info.fmt |= if pane.sort.descending {
					cc::HDF_SORTDOWN
				} else {
					cc::HDF_SORTUP
				};
			}
			// 表示が変わる列だけを再設定する
			if old != info.fmt {
				super::frame::check(SendMessageW(
					header,
					cc::HDM_SETITEMW,
					column,
					&raw const info as isize,
				) as i32)?;
			}
		}
	}
	Ok(())
}

/// 削除後の表示順に写した先頭行とカーソルの位置です。
struct DeletePosition {
	/// 旧先頭行より上で残った件数です。
	top: usize,
	/// 削除したフォーカス行または選択行より上で残った件数です。
	cursor: Option<usize>,
}

/// 一覧の更新後に見せる位置です。フォーカスと選択は個別に復元します。
enum Position {
	/// 手動更新時は単一選択が見える範囲で先頭項目を保ちます。
	Reveal,
	/// 残っている先頭項目を同じ位置に保ちます。
	Keep,
	/// 追加した項目の最後の行まで移動します。
	Bottom,
	/// 書庫作成とシェルの出力名が不明なときは選択を保ったまま末尾を表示します。
	ScrollOnly,
	/// 削除で詰めた行の位置を使います。
	Deleted(DeletePosition),
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで pane 固有の表示位置と選択を取得し、削除後の行順と復元位置を返します。
 * is_removed は元の列挙位置を受け取ります。表示中の一覧は変更しません。
 */
//------------------------------------------------------------------------------
fn remaining_rows(
	pane: &Pane,
	is_removed: impl FnMut(usize) -> bool,
) -> (Vec<usize>, DeletePosition) {
	// SAFETY: UI スレッドで所有する一覧の先頭行とフォーカス行を同期取得する。
	let (top, focus) = unsafe {
		(
			SendMessageW(pane.list, cc::LVM_GETTOPINDEX, 0, 0).max(0) as usize,
			usize::try_from(SendMessageW(
				pane.list,
				LVM_GETNEXTITEM,
				usize::MAX,
				cc::LVNI_FOCUSED as isize,
			))
			.ok(),
		)
	};
	compact_rows(&pane.order, top, focus, selected(pane.list), is_removed)
}

//------------------------------------------------------------------------------
/**
 * 旧表示順 order から is_removed が真となる列挙位置を除き、表示先頭 top とカーソルを詰めます。
 * 消えたフォーカス行 focus を優先し、残る場合や未設定時は最初の選択行 selection の削除を追跡します。
 * 対象行が消えていなければカーソル位置は指定しません。
 */
//------------------------------------------------------------------------------
fn compact_rows(
	order: &[usize],
	top: usize,
	focus: Option<usize>,
	selection: Option<usize>,
	mut is_removed: impl FnMut(usize) -> bool,
) -> (Vec<usize>, DeletePosition) {
	let mut remaining = Vec::with_capacity(order.len());
	let mut position = DeletePosition { top, cursor: None };
	// 並べ替え済みの行を表示順に調べ、削除対象より前に残る件数を求める。
	for (row, &index) in order.iter().enumerate() {
		// 残存行の順序とアイコン取得に使う列挙位置は変えない。
		if !is_removed(index) {
			remaining.push(index);
			continue;
		}
		// 表示先頭より前の削除分だけ上に詰める。
		if row < top {
			position.top -= 1;
		}
		// フォーカスより先に選択行の削除が判明しても、フォーカス位置を優先する。
		if Some(row) == focus || (Some(row) == selection && position.cursor.is_none()) {
			position.cursor = Some(remaining.len());
		}
	}
	(remaining, position)
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで確定済みの削除行を表示順から外し、選択と表示位置を復元します。
 *
 * # Arguments
 *
 * - `ui`: 一覧を所有する画面。
 * - `paths`: 同じフォルダー内で削除できた項目のパス。
 *
 * # Errors
 *
 * 一覧や状態の更新に失敗した場合はエラーを返します。ファイルの削除は確定済みです。
 *
 * # Notes
 *
 * 元の列挙位置はアイコン表示のために保持します。操作中のアドレス入力は変更しません。
 */
//------------------------------------------------------------------------------
pub(super) fn removed(ui: &mut super::Screen, paths: &[std::path::PathBuf]) -> io::Result<()> {
	// 削除結果がない場合は一覧と選択をそのまま維持する。
	let Some(folder) = paths.first().and_then(|p| p.parent()) else {
		return Ok(());
	};
	let names: HashSet<_> = paths.iter().filter_map(|p| p.file_name()).collect();
	let mut tree = false;
	// 削除元を表示する面ごとに残る行を求める
	for (i, pane) in ui.panes.iter_mut().enumerate() {
		// 他のフォルダにある同名の行は残す
		if pane.tabs[pane.current].path != folder {
			continue;
		}
		// 操作前に発行された列挙結果が後から届いても削除項目を復活させない。
		if pane.request.is_some() {
			super::advance(pane)?;
		}
		// 操作中のペインからフォルダが消えたときだけツリーも同期する。
		let (order, position) = remaining_rows(pane, |index| {
			let entry = &pane.entries[index];
			let deleted = names.contains(entry.name.as_os_str());
			tree |= deleted && i == ui.active && entry.is_dir;
			deleted
		});
		// 表示上限外の項目だけなら選択を変更しない。
		if order.len() != pane.order.len() {
			patch(
				pane,
				Rc::clone(&pane.entries),
				order.into(),
				Position::Deleted(position),
				ui.layout.language,
			)?;
		}
	}
	// ツリーに影響する削除だけを共通表示へ反映する
	if tree {
		super::view::sync_listing(ui)
	} else {
		super::status::sync(ui, true)
	}
}

//------------------------------------------------------------------------------
/**
 * 新しい列挙結果 entries の表示順 order から copies の出力だけを末尾へ移します。
 * シェルが決めた複製名は、直前の一覧 previous の表示対象 visible との名前・属性差で識別します。
 * 各グループの列順を保ち、対象が表示上限の外にある場合などは表示位置を維持します。
 */
//------------------------------------------------------------------------------
fn append_copies(
	order: &mut Vec<usize>,
	entries: &[Entry],
	copies: &Copies,
	previous: &[Entry],
	visible: &[usize],
) -> Position {
	// 通常コピーは確定名だけを使い、シェルが命名した場合だけ旧一覧の名前を集める。
	let known: std::collections::HashMap<_, _> = match copies {
		Copies::Names(_) | Copies::Archive(_) => Default::default(),
		Copies::Shell | Copies::ShellNames(_) => visible
			.iter()
			.map(|&i| (&previous[i].name, &previous[i]))
			.collect(),
	};
	let mut added = Vec::new();
	order.retain(|&index| {
		let name = &entries[index].name;
		let copied = match copies {
			Copies::Names(names) | Copies::Archive(names) => names.contains(name),
			Copies::Shell => !known.contains_key(name),
			Copies::ShellNames(names) => {
				names.contains(name) && known.get(name).is_none_or(|old| **old != entries[index])
			}
		};
		// 対象の列挙番号だけを取り出し、アイコンと操作対象の対応を変えない。
		if copied {
			added.push(index);
		}
		!copied
	});
	// 競合のスキップなどで新規行がないときはスクロールしない。
	if added.is_empty() {
		return Position::Keep;
	}
	order.extend(added);
	if matches!(copies, Copies::Archive(_) | Copies::Shell) {
		Position::ScrollOnly
	} else {
		Position::Bottom
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで pane を離れる直前の表示順だけをタブに記録します。
 * 初回の列挙中やエラー時には前回の記録を上書きしません。
 */
//------------------------------------------------------------------------------
pub(super) fn remember_order(pane: &mut Pane) {
	if pane.error.is_none() && !(pane.order.is_empty() && (pane.pending || pane.request.is_some()))
	{
		let names = pane
			.order
			.iter()
			.map(|&i| pane.entries[i].name.clone())
			.collect();
		pane.tabs[pane.current].previous = Some((pane.sort, names));
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで pane の選択を変えずに末尾行を表示します。空の一覧は移動しません。 */
//------------------------------------------------------------------------------
fn show_last(pane: &Pane) {
	if let Some(row) = pane.order.len().checked_sub(1) {
		// SAFETY: 同一 UI スレッドの仮想一覧に登録済みの行番号を同期送信する。
		unsafe {
			SendMessageW(pane.list, cc::LVM_ENSUREVISIBLE, row, 0);
		}
	}
}

//------------------------------------------------------------------------------
/**
 * entries の列順 order を、previous に残る名前順と新着の順に組み直します。
 * 消えた名前は省き、新着同士は列順を保ちます。追加があれば真を返します。
 */
//------------------------------------------------------------------------------
fn retain_order<'a>(
	order: &mut Vec<usize>,
	entries: &[Entry],
	previous: impl Iterator<Item = &'a std::ffi::OsString>,
) -> bool {
	let mut indices: std::collections::HashMap<_, _> =
		order.iter().map(|&i| (&entries[i].name, i)).collect();
	let mut next = Vec::with_capacity(order.len());
	// 行番号は再列挙で変わるため、旧表示名を新しい列挙位置に引き直す。
	next.extend(previous.filter_map(|name| indices.remove(name)));
	let added = !indices.is_empty();
	if added {
		next.extend(
			order
				.iter()
				.copied()
				.filter(|&i| indices.contains_key(&entries[i].name)),
		);
	}
	*order = next;
	added
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで実際の名前と属性を照合し、手動更新以外では新着を末尾に表示します。
 * copies があれば今回の出力だけを末尾へ移し、次の更新には引き継ぎません。
 * reveal は手動更新時だけ単一選択の表示を優先します。
 * Win32 の更新失敗時はエラーを返します。ファイルの確定結果は変更しません。
 */
//------------------------------------------------------------------------------
pub(super) fn reconcile(
	pane: &mut Pane,
	entries: Rc<Vec<Entry>>,
	copies: Option<&Copies>,
	reveal: bool,
	language: Language,
) -> io::Result<()> {
	// 名前の昇順ではワーカーが用意した列挙順をそのまま使う。
	let mut order = if pane.sort == Default::default() {
		(0..entries.len()).collect()
	} else {
		pane.sort.order(&entries)
	};
	let saved = pane.tabs[pane.current].previous.take();
	// F5 と列指定変更時は再整列し、通常の照合では前回から残る行を動かさない。
	let added = if reveal {
		false
	} else if let Some((sort, names)) = saved {
		sort == pane.sort && retain_order(&mut order, &entries, names.iter())
	} else {
		retain_order(
			&mut order,
			&entries,
			pane.order.iter().map(|&i| &pane.entries[i].name),
		)
	};
	let position = if let Some(copies) = copies {
		append_copies(&mut order, &entries, copies, &pane.entries, &pane.order)
	} else if reveal {
		Position::Reveal
	} else if added {
		Position::ScrollOnly
	} else {
		Position::Keep
	};
	patch(pane, entries, order.into(), position, language)
}

//------------------------------------------------------------------------------
/**
 * 削除位置 cursor と更新後の件数 count から残存行の選択・フォーカス states を補います。
 * had_selection が偽なら新しい選択を作りません。空の一覧や残存するフォーカスを維持する場合は
 * 範囲選択の新しい起点を返さず、選択行へフォーカスを移した場合だけその表示行を返します。
 */
//------------------------------------------------------------------------------
fn restore_after_deletion(
	states: &mut Vec<(usize, u32)>,
	cursor: usize,
	count: usize,
	had_selection: bool,
) -> Option<usize> {
	let last = count.checked_sub(1)?;
	let has_focus = states
		.iter()
		.any(|(_, state)| state & cc::LVIS_FOCUSED != 0);
	// 一部の選択が残るときは選択行を増やさず、消えたフォーカスだけを補う。
	if let Some((row, state)) = states
		.iter_mut()
		.find(|(_, state)| *state & cc::LVIS_SELECTED != 0)
	{
		// 既存のフォーカスと選択が別の行にあっても同じ項目に残す。
		if has_focus {
			return None;
		}
		*state |= cc::LVIS_FOCUSED;
		return Some(*row);
	}
	// すべての選択が消えたら削除位置へ移り、末尾の削除時だけ直前の行を使う。
	let row = cursor.min(last);
	let mut state = cc::LVIS_FOCUSED;
	// 元から選択のないペインではフォーカス行だけを補う。
	if had_selection {
		state |= cc::LVIS_SELECTED;
	}
	states.clear();
	states.push((row, state));
	had_selection.then_some(row)
}

//------------------------------------------------------------------------------
/**
 * 同一 UI スレッドの一覧を一度の件数変更で更新し、貼り付け後は最後の出力を選択し、それ以外では残存する選択を復元します。
 * 削除で選択行がすべて消えた場合は、その位置の次の行を選択し、末尾では最後の行を選択します。
 *
 * # Arguments
 *
 * - `pane`: 更新する一覧と、その更新前の表示順。
 * - `entries`: 更新後の列挙結果。
 * - `order`: 更新後の表示行と列挙位置の対応。
 * - `position`: 先頭項目の維持、手動更新時の単一選択、コピー後の末尾表示または削除後の位置。
 * - `language`: 一覧の表示言語。
 *
 * # Errors
 *
 * 件数を設定できない場合はエラーを返します。登録済みの一覧情報は呼び出し元で破棄します。
 */
//------------------------------------------------------------------------------
fn patch(
	pane: &mut Pane,
	entries: Rc<Vec<Entry>>,
	order: Rc<Vec<usize>>,
	position: Position,
	language: Language,
) -> io::Result<()> {
	let list = pane.list;
	// SAFETY: 自スレッドの一覧から数値の表示位置とフォーカス行だけを同期取得する。
	let (top, focus) = unsafe {
		(
			SendMessageW(list, cc::LVM_GETTOPINDEX, 0, 0).max(0) as usize,
			SendMessageW(list, LVM_GETNEXTITEM, usize::MAX, cc::LVNI_FOCUSED as isize) as usize,
		)
	};
	let bottom = matches!(position, Position::Bottom);
	let selected = if bottom {
		Vec::new()
	} else {
		selected_indices(pane)
	};
	let single = match selected.as_slice() {
		[i] => Some(&pane.entries[*i].name),
		_ => None,
	};
	// 選択が複数ある場合だけ名前の照合用に集合を作る
	let multiple: HashSet<_> = if selected.len() > 1 {
		selected.iter().map(|&i| &pane.entries[i].name).collect()
	} else {
		HashSet::new()
	};
	let reveal_single = single.is_some() && matches!(position, Position::Reveal);
	let mut reveal_row = None;
	let focused = pane.order.get(focus).map(|&i| &pane.entries[i].name);
	let mut states = Vec::new();
	// コピー後は末尾を基準に、件数変更後の一画面の行数で最終ページの先頭に調整する。
	let (mut target, anchor, cursor) = match position {
		Position::Keep | Position::Reveal => (
			top,
			pane.order.get(top).map(|&i| &pane.entries[i].name),
			None,
		),
		Position::Bottom | Position::ScrollOnly => (order.len(), None, None),
		Position::Deleted(position) => (position.top, None, position.cursor),
	};
	// 貼り付け後は旧選択を復元せず、出力グループの最終行を選択する。
	if bottom {
		reveal_row = order.len().checked_sub(1);
		if let Some(row) = reveal_row {
			states.push((row, cc::LVIS_SELECTED | cc::LVIS_FOCUSED));
		}
	} else {
		// 更新後の行順で表示位置と選択をまとめて照合する
		for (row, &i) in order.iter().enumerate() {
			let name = &entries[i].name;
			// 以前の先頭項目をスクロールの基準にする
			if Some(name) == anchor {
				target = row;
			}
			let mut state = 0;
			// 並び替え後も同じ項目に入力位置を戻す
			if Some(name) == focused {
				state |= cc::LVIS_FOCUSED;
			}
			// 表示位置に依存せず残存する名前を選択する
			if single.map_or_else(|| multiple.contains(name), |only| only == name) {
				state |= cc::LVIS_SELECTED;
				// 単一選択が残った場合だけ移動先を記録する
				if reveal_single {
					reveal_row = Some(row);
				}
			}
			// 復元する状態がある行だけを控える
			if state != 0 {
				states.push((row, state));
			}
		}
	}
	// 削除対象にカーソルが含まれるときだけ代わりの行を探す。
	let selection_mark = cursor
		.and_then(|row| restore_after_deletion(&mut states, row, order.len(), !selected.is_empty()))
		.or(reveal_row);
	let mut item = LVITEMW {
		stateMask: cc::LVIS_SELECTED | cc::LVIS_FOCUSED,
		..Default::default()
	};
	// SAFETY: 同期送信中は item と旧行が有効。選択が別項目にずれないよう先に解除する。
	unsafe {
		SendMessageW(
			list,
			cc::LVM_SETITEMSTATE,
			usize::MAX,
			&raw const item as isize,
		);
	}
	pane.entries = entries;
	pane.order = order;
	register(pane, language);
	// SAFETY: 新しい行情報を登録済み。子ウィンドウは UI スレッドが所有し、構造体は各同期呼び出し中有効。
	unsafe {
		super::frame::check(SendMessageW(
			list,
			cc::LVM_SETITEMCOUNT,
			pane.order.len(),
			cc::LVSICF_NOSCROLL as isize,
		) as i32)?;
		// 新しい仮想件数の範囲で選択状態を再設定する
		for (row, state) in states {
			item.state = state;
			SendMessageW(list, cc::LVM_SETITEMSTATE, row, &raw const item as isize);
		}
		// 新たな選択先を Shift による範囲選択の起点にも使う。
		if let Some(row) = selection_mark {
			SendMessageW(list, cc::LVM_SETSELECTIONMARK, 0, row as isize);
		}
		// 項目が残らなければ行位置の調整は不要になる
		if pane.order.is_empty() {
			return Ok(());
		}
		let page = SendMessageW(list, cc::LVM_GETCOUNTPERPAGE, 0, 0).max(1) as usize;
		let mut first = target.min(pane.order.len().saturating_sub(page));
		// 選択行が外れる場合だけ最小限スクロールする
		if let Some(row) = reveal_row {
			first = first.clamp(row.saturating_sub(page - 1), row);
		}
		let current = SendMessageW(list, cc::LVM_GETTOPINDEX, 0, 0);
		let mut bounds = windows_sys::Win32::Foundation::RECT::default();
		// 移動が必要なら実際の行高から移動量を求める
		if current != first as isize
			&& SendMessageW(list, cc::LVM_GETITEMRECT, 0, &raw mut bounds as isize) != 0
		{
			let dy = (first as isize - current) * (bounds.bottom - bounds.top) as isize;
			SendMessageW(list, cc::LVM_SCROLL, 0, dy);
		}
		// 行高取得やスクロール量の丸めに左右されず、最終行全体を可視にする。
		if bottom {
			SendMessageW(list, cc::LVM_ENSUREVISIBLE, pane.order.len() - 1, 0);
		}
		SendMessageW(
			list,
			cc::LVM_REDRAWITEMS,
			first,
			(first + page).min(pane.order.len() - 1) as isize,
		);
	}
	Ok(())
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: rows.rs
 * - 概要: 検索結果と容量順の一覧に、同じ集計結果から表示文字と選択パスを提供します。
 * - バージョン: 01.02.00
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

use std::io;
use std::ptr::null_mut;
use std::sync::Arc;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::{Controls as cc, WindowsAndMessaging as wm};

use super::{Dialog, LEFT, RIGHT};
use crate::language::Labels;
use crate::search::{Entry, Results};
use crate::win32::{frame::check, icons, wide};

//------------------------------------------------------------------------------
/** バイト数 `bytes` を空き容量欄と同じ二進接頭辞で表示します。1 KiB 未満は整数です。 */
//------------------------------------------------------------------------------
fn size(bytes: u64) -> String {
	// 小さなファイルの違いは 1 バイト単位で比較できるようにする。
	if bytes < 1024 {
		return format!("{bytes} B");
	}
	let mut value = bytes as f64 / 1024.0;
	// 最大の u64 まで表せる範囲で読みやすい単位を選ぶ。
	for unit in ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"] {
		// より大きい単位に移すと 1 未満になるところで止める。
		if value < 1024.0 {
			return format!("{value:.1} {unit}");
		}
		value /= 1024.0;
	}
	format!("{bytes} B")
}

//------------------------------------------------------------------------------
/** `results` の走査状況と全体の合計を翻訳 `t` に合わせます。親子の集計値を足し直しません。 */
//------------------------------------------------------------------------------
pub(super) fn summary(results: &Results, t: &Labels) -> String {
	let total = &results.progress;
	// 読み取れなかった項目の件数は、集計中も完了後も先頭近くに表示する。
	let state = if results.complete {
		t.search_done
	} else {
		t.search_scanning
	};
	let mut text = state.to_owned();
	// 正常時は省略し、除外のある集計と区別する。
	if total.skipped > 0 {
		text.push_str("   ");
		text.push_str(
			&t.search_skipped
				.replace("{count}", &total.skipped.to_string()),
		);
	}
	text.push_str(&format!(
		"   {} {}   {} {}   {} {}",
		t.folders,
		total.folders,
		t.search_files,
		total.files,
		t.size,
		size(total.bytes)
	));
	// 表示単位を丸めた場合は正確な合計も併記する。
	if total.bytes >= 1024 {
		text.push_str(&format!(" ({} B)", total.bytes));
	}
	text
}

//------------------------------------------------------------------------------
/** 同じ UI スレッドの子 `target` に `text` を同期転送します。失敗時は OS エラーを返します。 */
//------------------------------------------------------------------------------
pub(super) fn text(target: HWND, text: &str) -> io::Result<()> {
	// SAFETY: NUL 終端した UTF-16 のバッファをコントロールが複製するまで所有する。
	check(unsafe { wm::SetWindowTextW(target, wide(text).as_ptr()) })
}

//------------------------------------------------------------------------------
/**
 * `dialog` の仮想一覧 `list` で以前の行を無効にし、対応する選択パスを解除します。
 * エラー時には古い選択で別のパスを示さないよう、呼び出し元で結果の更新を止めます。
 */
//------------------------------------------------------------------------------
pub(super) fn clear(dialog: &Dialog, list: HWND) -> io::Result<()> {
	reset_location(dialog, list)?;
	count(list, 0)
}

//------------------------------------------------------------------------------
/** `dialog` の `list` に対応する選択パスを開始場所に戻します。表示できなければエラーを返します。 */
//------------------------------------------------------------------------------
fn reset_location(dialog: &Dialog, list: HWND) -> io::Result<()> {
	// もう一方のペインを選択しているときは、選択と場所を維持する。
	if dialog.selection.get() == list {
		dialog.selection.set(null_mut());
		text(dialog.controls.location, &dialog.root.to_string_lossy())?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 登録済みの表示行数 `value` を仮想一覧 `list` へ通知します。未対応の件数なら更新を中止します。 */
//------------------------------------------------------------------------------
fn count(list: HWND, value: usize) -> io::Result<()> {
	// SAFETY: 同一スレッドの一覧に件数のみを同期送信する。行自体は画面に保持する。
	check(unsafe { wm::SendMessageW(list, cc::LVM_SETITEMCOUNT, value, 0) } as i32)
}

//------------------------------------------------------------------------------
/**
 * `dialog` に最新の `results` を登録してから、一覧と見出しを更新します。
 * 同じ集計に対する検索ワード変更では右の一覧に触れません。
 * 更新失敗時にも登録済みの行だけを参照できる状態を維持します。
 */
//------------------------------------------------------------------------------
pub(super) fn apply(dialog: &Dialog, results: Results) -> io::Result<()> {
	let fields = &dialog.controls;
	let t = dialog.labels;
	let status = summary(&results, t);
	let left = results.matches.len();
	let right = results.entries.len();
	let changed = dialog
		.rows
		.borrow()
		.as_ref()
		.is_none_or(|before| !Arc::ptr_eq(&before.entries, &results.entries));
	clear(dialog, fields.left)?;
	// 集計が進んで並びが変わると、同じ行番号が別の項目を指す可能性がある。
	if changed {
		clear(dialog, fields.right)?;
	}
	dialog.rows.replace(Some(results));
	let heading = |label: &str, value| format!("{label}  ({value} {})", t.items);
	count(fields.left, left)?;
	text(fields.matches, &heading(t.search_results, left))?;
	// 名前の絞り込みによって容量順ペインのスクロール位置や選択を変更しない。
	if changed {
		count(fields.right, right)?;
		text(fields.largest, &heading(t.search_largest, right))?;
	}
	// 全件の順位が確定してから元の表示位置に戻す
	if dialog.rows.borrow().as_ref().is_some_and(|r| r.complete)
		&& let Some((list, row, top)) = dialog.restore.take()
	{
		// 選択元の一覧に対応する行数を参照する
		let count = if list == fields.left { left } else { right };
		// 残存行がある場合だけ選択位置を範囲内に収める
		if count > 0 {
			let row = row.min(count - 1);
			crate::win32::context::select(list, row, cc::LVIS_SELECTED | cc::LVIS_FOCUSED)?;
			// SAFETY: 再集計済みで有効な行だけを同じ UI スレッドで表示する。
			unsafe {
				wm::SendMessageW(list, cc::LVM_ENSUREVISIBLE, count - 1, 0);
				wm::SendMessageW(list, cc::LVM_ENSUREVISIBLE, top.min(count - 1), 0);
				wm::SendMessageW(list, cc::LVM_ENSUREVISIBLE, row, 0);
			}
		}
	}
	text(fields.status, &status)
}

//------------------------------------------------------------------------------
/**
 * `dialog` の左右どちらの一覧かを `id` で判定し、表示位置 `row` に対応する項目を操作用に複製します。
 * 初期化前または更新時の範囲外の通知には `None` を返します。
 */
//------------------------------------------------------------------------------
pub(super) fn entry(dialog: &Dialog, id: usize, row: i32) -> Option<Arc<Entry>> {
	lookup(dialog.rows.borrow().as_ref()?, id, row)
		.cloned()
		.map(Arc::new)
}

//------------------------------------------------------------------------------
/** results の一覧 id と表示位置 row に対応する行を借用します。不正な位置では None を返します。 */
//------------------------------------------------------------------------------
fn lookup(results: &Results, id: usize, row: i32) -> Option<&Entry> {
	let row = usize::try_from(row).ok()?;
	match id {
		LEFT => results.entries.named(*results.matches.get(row)?),
		RIGHT => results.entries.get(row),
		_ => None,
	}
}

//------------------------------------------------------------------------------
/**
 * `dialog` の一覧の描画と選択通知に応答します。表示専用のパスはファイル操作に転用しません。
 * 選択パスの表示に失敗した場合は OS エラーを返します。
 *
 * # Safety
 *
 * `param` は同じ UI スレッドの WM_NOTIFY 中だけ有効な NMHDR で、通知種別に対応する
 * 構造体を指します。文字列要求時は指定された UTF-16 コード単位数の出力先が必要です。
 */
//------------------------------------------------------------------------------
pub(super) unsafe fn notify(dialog: &Dialog, param: isize) -> io::Result<()> {
	// SAFETY: 通知の先頭の共通情報だけを取得し、確認後に対応する構造体へ変換する。
	let header = unsafe { *(param as *const cc::NMHDR) };
	let id = header.idFrom;
	// 初期化中の別の子、見出しなどからの通知は表示対象外。
	if !((id == LEFT && header.hwndFrom == dialog.controls.left)
		|| (id == RIGHT && header.hwndFrom == dialog.controls.right))
	{
		return Ok(());
	}
	// 通知引数の借用と、再入を伴う可能性があるパス欄への同期送信を分ける。
	match header.code {
		cc::LVN_GETDISPINFOW => {
			// SAFETY: Unicode 仮想一覧の表示通知中だけ、書き込み可能な項目を借用する。
			let item = unsafe { &mut (*(param as *mut cc::NMLVDISPINFOW)).item };
			// 範囲外だった場合は通知元のバッファを変更しない。
			if let Some(rows) = dialog.rows.borrow().as_ref()
				&& let Some(value) = lookup(rows, id, item.iItem)
			{
				// SAFETY: 同期通知の項目をそのまま渡し、参照を残さない。
				unsafe { display(item, value) };
			}
		}
		cc::LVN_ITEMCHANGED | cc::LVN_ODSTATECHANGED => {
			// 単一選択のため、仮想一覧が範囲で通知した場合も選択行は一つだけ。
			let (row, before, after) = if header.code == cc::LVN_ITEMCHANGED {
				// SAFETY: 項目の状態変更通知から、変更された行とフラグだけを複製する。
				let change = unsafe { *(param as *const cc::NMLISTVIEW) };
				// 描画用の情報の変更を選択の変更と解釈しない。
				if change.uChanged & cc::LVIF_STATE == 0 {
					return Ok(());
				}
				(change.iItem, change.uOldState, change.uNewState)
			} else {
				// SAFETY: 仮想一覧の範囲通知を対応する構造体で受け取る。
				let change = unsafe { *(param as *const cc::NMLVODSTATECHANGE) };
				(change.iFrom, change.uOldState, change.uNewState)
			};
			// フォーカス移動だけではパス欄を変更しない。
			if (before ^ after) & cc::LVIS_SELECTED == 0 {
				return Ok(());
			}
			// 解除時はその一覧で選んだ場所だけを外し、他方の一覧の選択は維持する。
			if after & cc::LVIS_SELECTED == 0 {
				return reset_location(dialog, header.hwndFrom);
			}
			// 更新前の行を指す通知は無視する。
			if let Some(selected) = entry(dialog, id, row) {
				dialog.selection.set(header.hwndFrom);
				let path = dialog.root.join(&selected.relative);
				text(dialog.controls.location, &path.to_string_lossy())?;
			}
		}
		_ => {}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 仮想一覧 `item` が要求した `entry` のセルだけを作成します。
 *
 * # Safety
 *
 * 表示通知中に呼び出し、文字列の出力先は `cchTextMax` 個の UTF-16 コード単位を書き込める
 * 独立した領域でなければなりません。
 */
//------------------------------------------------------------------------------
unsafe fn display(item: &mut cc::LVITEMW, entry: &Entry) {
	// 共用画像リスト先頭のフォルダ、ファイルと、既存の拡張子別画像を利用する。
	if item.mask & cc::LVIF_IMAGE != 0 {
		// ファイルシステムやシェルへ参照しにいかず、集計済みの属性だけを使う。
		item.iImage = if entry.is_dir {
			0
		} else {
			entry.relative.extension().map_or(1, icons::file_index)
		};
	}
	// 文字列なしの通知や出力領域がない場合には一文字も書き込まない。
	if item.mask & cc::LVIF_TEXT == 0 || item.pszText.is_null() || item.cchTextMax <= 0 {
		return;
	}
	// アイコンが未取得でも末尾の区切りでフォルダを判別できるようにする。
	let value = match item.iSubItem {
		0 if entry.is_dir => format!("{}\\", entry.relative.display()),
		0 => entry.relative.to_string_lossy().into_owned(),
		1 => entry.files.to_string(),
		2 => size(entry.bytes),
		_ => String::new(),
	};
	let mut buffer = wide(&value);
	let mut length = buffer.len().min(item.cchTextMax as usize);
	// 終端直前が上位サロゲートになる場合は、対の直前で打ち切る。
	if length >= 2 && (0xd800..=0xdbff).contains(&buffer[length - 2]) {
		length -= 1;
	}
	buffer[length - 1] = 0;
	// SAFETY: 出力先の初期化状態に依存せず、終端を含めて指定容量内の独立した領域に複製する。
	unsafe { std::ptr::copy_nonoverlapping(buffer.as_ptr(), item.pszText, length) };
}

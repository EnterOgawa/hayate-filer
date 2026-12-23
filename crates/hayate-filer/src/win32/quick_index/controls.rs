//------------------------------------------------------------------------------
/*!
 * - ファイル: controls.rs
 * - 概要: 重複ファイル検索の入力欄、仮想一覧、ボタンを作成して配置します。
 * - バージョン: 01.03.00
 * - 作成日: 2026/12/23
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

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::System::{
	Com::CoTaskMemFree,
	SystemServices::{SS_CENTERIMAGE, SS_ENDELLIPSIS, SS_NOPREFIX},
};
use windows_sys::Win32::UI::{
	Controls as cc, Input::KeyboardAndMouse as kb, Shell, WindowsAndMessaging as wm,
};
use windows_sys::core::w;

use super::{
	ADD, CLOSE, CURRENT_FOLDER, Dialog, LIST, LOCATION, OPEN, QUERY, ROOTS, SEARCH, STATUS, STOP,
	current,
};
use crate::language::Labels;
use crate::win32::{frame, frame::check, timestamp, view::place, wide};

// 操作のない文字ラベルと、先頭に配置する説明の識別番号。
const SOURCE_LABEL: usize = 2321;
const QUERY_LABEL: usize = 2322;
const GUIDE: usize = 2323;

//------------------------------------------------------------------------------
/** `frame` に属する検索タブの子を UI スレッドで作成し、`t` の翻訳を設定します。失敗時は呼び出し側でページごと破棄します。 */
//------------------------------------------------------------------------------
pub(super) fn create(frame: &frame::Frame, t: &Labels) -> io::Result<()> {
	let hwnd = frame.handle;
	let unit = frame.px.max(12);
	let label = |id, text: &str| {
		frame::child(
			frame,
			w!("STATIC"),
			text,
			SS_CENTERIMAGE | SS_NOPREFIX | SS_ENDELLIPSIS,
			id,
		)
	};
	let button = |id, text: &str| frame::child(frame, w!("BUTTON"), text, wm::WS_TABSTOP, id);
	let edit = wm::WS_BORDER | wm::WS_TABSTOP | wm::ES_AUTOHSCROLL as u32;
	label(SOURCE_LABEL, t.dup_roots)?;
	let roots = frame::child(
		frame,
		w!("EDIT"),
		"",
		edit | wm::WS_VSCROLL | (wm::ES_MULTILINE | wm::ES_WANTRETURN | wm::ES_AUTOVSCROLL) as u32,
		ROOTS,
	)?;
	button(ADD, t.dup_add_folder)?;
	button(CURRENT_FOLDER, t.dup_add_current)?;
	label(QUERY_LABEL, t.dup_query)?;
	frame::child(frame, w!("EDIT"), "", edit, QUERY)?;
	button(SEARCH, t.dup_search)?;
	label(GUIDE, t.dup_examples)?;

	button(STOP, t.ed_cancel)?;
	let list = frame::child(
		frame,
		cc::WC_LISTVIEWW,
		"",
		wm::WS_TABSTOP
			| wm::WS_BORDER
			| cc::LVS_REPORT
			| cc::LVS_SINGLESEL
			| cc::LVS_OWNERDATA
			| cc::LVS_SHOWSELALWAYS
			| cc::LVS_NOSORTHEADER,
		LIST,
	)?;
	label(STATUS, "")?;
	button(OPEN, t.dup_open)?;
	button(LOCATION, t.dup_location)?;
	button(CLOSE, t.search_close)?;
	let list_style = cc::LVS_EX_FULLROWSELECT | cc::LVS_EX_DOUBLEBUFFER | cc::LVS_EX_LABELTIP;
	// SAFETY: 各子に数値のみ設定する。サブクラスへ状態のアドレスを渡さず、破棄時に登録を外す。
	unsafe {
		wm::SendMessageW(roots, cc::EM_SETLIMITTEXT, 1 << 20, 0);
		wm::SendMessageW(
			list,
			cc::LVM_SETEXTENDEDLISTVIEWSTYLE,
			list_style as usize,
			list_style as isize,
		);
		check(Shell::SetWindowSubclass(
			hwnd,
			Some(notify),
			LIST,
			list as usize,
		))?;
	}
	// 右端の親パス列だけは画面に残った幅を使用する。
	for (id, (text, width, align)) in [
		(t.name, 19, cc::LVCFMT_LEFT),
		(t.dup_group, 6, cc::LVCFMT_RIGHT),
		(t.dup_bytes, 12, cc::LVCFMT_RIGHT),
		(t.modified, 13, cc::LVCFMT_LEFT),
		(t.folder, 22, cc::LVCFMT_LEFT),
	]
	.into_iter()
	.enumerate()
	{
		let mut name = wide(text);
		let column = cc::LVCOLUMNW {
			mask: cc::LVCF_TEXT | cc::LVCF_WIDTH | cc::LVCF_FMT,
			pszText: name.as_mut_ptr(),
			cx: width * unit,
			fmt: align,
			..Default::default()
		};
		// SAFETY: 終端を含む列名と列定義は同期呼び出しを終えるまで有効。
		check(i32::from(
			unsafe {
				wm::SendMessageW(list, cc::LVM_INSERTCOLUMNW, id, &raw const column as isize)
			} >= 0,
		))?;
	}
	Ok(())
}

impl Dialog {
	//------------------------------------------------------------------------------
	/** 生存中の検索画面で作成済みの `id` の子を借ります。所有権は親に残ります。 */
	//------------------------------------------------------------------------------
	pub(super) fn child(&self, id: usize) -> HWND {
		// SAFETY: UI スレッドの親に対し、作成時に使った範囲内の番号だけを渡す。
		unsafe { wm::GetDlgItem(self.frame.handle, id as i32) }
	}

	//------------------------------------------------------------------------------
	/** `id` の子へ `text` を反映します。同期転送に失敗した場合は OS エラーを返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn text(&self, id: usize, text: &str) -> io::Result<()> {
		// SAFETY: 対象の子に同期転送する間だけ終端付きの文字列を保持する。
		check(unsafe { wm::SetWindowTextW(self.child(id), wide(text).as_ptr()) })
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで `id` の編集内容を UTF-16 のまま取得します。読み取りが不完全な場合は処理を始めません。 */
	//------------------------------------------------------------------------------
	pub(super) fn read(&self, id: usize) -> io::Result<Vec<u16>> {
		let field = self.child(id);
		// SAFETY: 自画面の編集欄に必要な文字数だけを問い合わせる。
		let length = unsafe { wm::GetWindowTextLengthW(field) };
		let capacity = length.checked_add(1).ok_or(io::ErrorKind::InvalidData)?;
		let mut buffer = vec![0u16; capacity as usize];
		// SAFETY: 終端を含む容量を UTF-16 単位で渡し、転送前後で文字数を確認する。
		if unsafe { wm::GetWindowTextW(field, buffer.as_mut_ptr(), capacity) } != length {
			return Err(io::Error::last_os_error());
		}
		buffer.truncate(length as usize);
		Ok(buffer)
	}

	//------------------------------------------------------------------------------
	/** 対象欄の空行を除き、各行を元の OS パスとして返します。入力取得失敗は呼び出し元へ返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn roots(&self) -> io::Result<Vec<PathBuf>> {
		Ok(self
			.read(ROOTS)?
			.split(|&c| matches!(c, 10 | 13))
			.filter(|line| !line.is_empty())
			.map(|line| PathBuf::from(OsString::from_wide(line)))
			.collect())
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで `paths` を対象欄に一行ずつ設定します。設定失敗時は検索を開始しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn set_roots(&self, paths: &[PathBuf]) -> io::Result<()> {
		let mut text = Vec::new();
		// 元の OS 文字列を維持し、パス自体に含まれる空白やセミコロンを区切りにしない。
		for path in paths {
			// 項目の間だけ改行を置き、入力末尾に空行を増やさない。
			if !text.is_empty() {
				text.extend([13, 10]);
			}
			text.extend(path.as_os_str().encode_wide());
		}
		text.push(0);
		// SAFETY: 終端を含む UTF-16 パス全体を同期転送中保持する。
		check(unsafe { wm::SetWindowTextW(self.child(ROOTS), text.as_ptr()) })
	}

	//------------------------------------------------------------------------------
	/** `path` が未登録なら対象欄へ追加します。現在の索引は次の検索成功まで維持します。 */
	//------------------------------------------------------------------------------
	pub(super) fn add_root(&self, path: &Path) -> io::Result<()> {
		let mut roots = self.roots()?;
		// 既存の項目を二重表示しない。
		if !roots.iter().any(|item| item == path) {
			roots.push(path.to_owned());
			self.set_roots(&roots)?;
			let edit = self.child(ROOTS);
			// SAFETY: 所有中の編集欄に対して、末尾の追加箇所へスクロールする値だけを渡す。
			unsafe {
				wm::SendMessageW(edit, cc::EM_SETSEL, usize::MAX, -1);
				wm::SendMessageW(edit, cc::EM_SCROLLCARET, 0, 0);
			}
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 検索中は対象と条件の変更を止め、中止だけを有効にします。 */
	//------------------------------------------------------------------------------
	pub(super) fn enable(&self, busy: bool) {
		// UI スレッドで、今回の操作開始時の対象を保持できるよう変更箇所を制限する。
		for id in [ROOTS, ADD, CURRENT_FOLDER, SEARCH, QUERY, STOP] {
			// 中止ボタンだけは現在の処理に応じて個別に状態を決める。
			let active = if id == STOP { busy } else { !busy };
			// SAFETY: 同じ UI スレッドで生成した子の状態だけを変更する。
			unsafe { kb::EnableWindow(self.child(id), i32::from(active)) };
		}
	}

	//------------------------------------------------------------------------------
	/** 検索画面の文字高と現在のウィンドウ幅に合わせて再配置します。配置失敗時も内容は維持します。 */
	//------------------------------------------------------------------------------
	pub(super) fn arrange(&self) -> io::Result<()> {
		let mut rect = RECT::default();
		// SAFETY: 現在のクライアント領域を取得する間、書き込み用の構造体を保持する。
		check(unsafe { wm::GetClientRect(self.frame.handle, &mut rect) })?;
		let u = self.frame.px.max(12);
		let gap = u / 2;
		let row = u * 2;
		let right = rect.right - u;
		let width = right - u;
		let field = 12 * u;
		let button = 8 * u;
		let folder_button = 15 * u;
		let put = |id, x, y, w, h| place(self.child(id), x, y, w, h);
		put(SOURCE_LABEL, u, u, field - u, row)?;
		put(
			ROOTS,
			field,
			u,
			right - field - folder_button - gap,
			2 * row + gap,
		)?;
		put(ADD, right - folder_button, u, folder_button, row)?;
		put(
			CURRENT_FOLDER,
			right - folder_button,
			u + row + gap,
			folder_button,
			row,
		)?;
		let query = u + 2 * row + 2 * gap;
		put(QUERY_LABEL, u, query, field - u, row)?;
		put(
			QUERY,
			field,
			query + 2,
			right - field - button - gap,
			row - 4,
		)?;
		put(SEARCH, right - button, query, button, row)?;
		put(GUIDE, field, query + row, right - field - button - gap, row)?;
		put(STOP, right - button, query + row, button, row)?;
		let bottom = rect.bottom - u - row;
		let top = query + 2 * row + gap;
		put(LIST, u, top, width, bottom - top - row - gap)?;
		put(STATUS, u, bottom - row, width, row)?;
		put(OPEN, u, bottom, button, row)?;
		put(LOCATION, u + button + gap, bottom, 12 * u, row)?;
		put(CLOSE, right - button, bottom, button, row)?;
		let list = self.child(LIST);
		// SAFETY: 有効な仮想一覧へ列番号とピクセル数だけを同期送信する。
		unsafe {
			let fixed = (0..4)
				.map(|i| wm::SendMessageW(list, cc::LVM_GETCOLUMNWIDTH, i, 0) as i32)
				.sum::<i32>();
			let remainder = width - fixed - wm::GetSystemMetrics(wm::SM_CXVSCROLL) - 6;
			wm::SendMessageW(
				list,
				cc::LVM_SETCOLUMNWIDTH,
				4,
				remainder.max(16 * u) as isize,
			);
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 検索画面に属するフォルダー選択画面で決定した絶対パスを返します。取り消した場合は None、変換失敗時はエラーです。 */
	//------------------------------------------------------------------------------
	pub(super) fn browse(&self) -> io::Result<Option<PathBuf>> {
		let mut name = [0u16; 260];
		let title = wide(self.labels.dup_browse);
		let info = Shell::BROWSEINFOW {
			hwndOwner: self.parent,
			pszDisplayName: name.as_mut_ptr(),
			lpszTitle: title.as_ptr(),
			ulFlags: Shell::BIF_RETURNONLYFSDIRS | Shell::BIF_NEWDIALOGSTYLE | Shell::BIF_EDITBOX,
			..Default::default()
		};
		let mut buffer = vec![0u16; 32768];
		// SAFETY: UI の STA で呼び出し、終端付きの案内と表示名出力を関数が戻るまで保持する。
		let pidl = unsafe { Shell::SHBrowseForFolderW(&info) };
		// 取消時は元の対象欄を変えない。
		if pidl.is_null() {
			return Ok(None);
		}
		// SAFETY: シェルから得た PIDL を同期変換した後、成功・失敗ともに所有者が一度だけ返す。
		let ok = unsafe {
			let result = Shell::SHGetPathFromIDListEx(
				pidl,
				buffer.as_mut_ptr(),
				buffer.len() as u32,
				Shell::GPFIDL_DEFAULT,
			);
			CoTaskMemFree(pidl.cast());
			result
		};
		check(ok)?;
		let count = buffer
			.iter()
			.position(|&c| c == 0)
			.ok_or(io::ErrorKind::InvalidData)?;
		Ok(Some(PathBuf::from(OsString::from_wide(&buffer[..count]))))
	}

	//------------------------------------------------------------------------------
	/** 現在の表示行 `row` と列 `column` に対応する文字列を返します。画面更新中の無効な番号なら None です。 */
	//------------------------------------------------------------------------------
	fn cell(&self, row: usize, column: i32) -> Option<String> {
		let rows = self.rows.borrow();
		let result = rows.as_ref()?;
		let entry = result.catalog.entry(*result.rows.get(row)?);
		// 表示専用の変換をこの関数に限定し、選択操作では元の OS 名を使う。
		Some(match column {
			0 => entry.name.to_string_lossy().into_owned(),
			1 => result
				.groups
				.get(row)
				.map(u32::to_string)
				.unwrap_or_default(),
			2 => entry
				.bytes
				.map_or_else(|| self.labels.folder.to_owned(), |bytes| bytes.to_string()),
			3 => {
				const EPOCH: u64 = 116_444_736_000_000_000;
				let delta = entry.modified.abs_diff(EPOCH);
				let duration = Duration::new(delta / 10_000_000, (delta % 10_000_000) as u32 * 100);
				// Unix の起点より古い時刻も、主画面と同じ現地時刻の書式にする。
				timestamp(if entry.modified >= EPOCH {
					UNIX_EPOCH.checked_add(duration)
				} else {
					UNIX_EPOCH.checked_sub(duration)
				})
			}
			4 => entry.folder.display().to_string(),
			_ => return None,
		})
	}
}

//------------------------------------------------------------------------------
/**
 * 子ページ `window` で操作通知と `list` の仮想行表示を処理し、その他の通知を共通手順に渡します。
 *
 * # Safety
 *
 * 作成スレッドのサブクラス通知だけを渡します。`param` は通知に応じた有効な領域を指し、
 * Unicode の行表示要求では指定された文字容量に書き込める必要があります。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn notify(
	window: HWND,
	msg: u32,
	word: usize,
	param: isize,
	id: usize,
	list: usize,
) -> isize {
	let handled = std::panic::catch_unwind(|| {
		// 破棄後のコールバックや別画面の通知で状態を使い回さない。
		if msg == wm::WM_NCDESTROY {
			// SAFETY: 同じ UI スレッドで登録したサブクラスを最後の通知で解除する。
			unsafe { Shell::RemoveWindowSubclass(window, Some(notify), id) };
			return false;
		}
		// 作成途中と終了後は共通の処理に任せる。
		let Some(dialog) = current(window) else {
			return false;
		};
		// 同期通知のポインターは保持せず、操作番号だけを同じページの入力処理へ渡す。
		if msg == wm::WM_COMMAND {
			// SAFETY: 同一スレッドのページに数値だけを送る。
			unsafe { wm::PostMessageW(window, frame::COMMAND, word, 0) };
			return true;
		}
		// 登録した一覧以外からの通知を表示構造体として扱わない。
		if msg != wm::WM_NOTIFY || word != LIST || param == 0 {
			return false;
		}
		// SAFETY: WM_NOTIFY の共通先頭部分だけを読み、種別と発行元を照合する。
		let header = unsafe { *(param as *const cc::NMHDR) };
		// ヘッダーなど別の部品からの通知には書き込まない。
		if header.hwndFrom as usize != list || header.code != cc::LVN_GETDISPINFOW {
			return false;
		}
		// SAFETY: 照合済みの Unicode の表示通知。この呼び出し中に限り書き込み先を借用する。
		let item = unsafe { &mut (*(param as *mut cc::NMLVDISPINFOW)).item };
		// 文字列が要求されていないときは出力領域に触れない。
		if item.mask & cc::LVIF_TEXT != 0 && !item.pszText.is_null() && item.cchTextMax > 0 {
			let value = dialog
				.cell(item.iItem as usize, item.iSubItem)
				.unwrap_or_default();
			let mut chars = wide(&value);
			let mut length = chars.len().min(item.cchTextMax as usize);
			// UTF-16 のサロゲート対の途中で切らない。
			if length > 1 && (0xd800..=0xdbff).contains(&chars[length - 2]) {
				length -= 1;
			}
			chars[length - 1] = 0;
			// SAFETY: 要求容量を上限とし、終端を含めて独立した出力先へコピーする。
			unsafe { std::ptr::copy_nonoverlapping(chars.as_ptr(), item.pszText, length) };
		}
		true
	});
	// 未処理の通知は標準処理へ送り、異常時は当該画面だけを閉じる。
	match handled {
		Ok(true) => 0,
		// SAFETY: 未処理の通知を引数を変更せず次のサブクラスへ渡す。
		Ok(false) => unsafe { Shell::DefSubclassProc(window, msg, word, param) },
		Err(_) => {
			// SAFETY: 例外を OS 境界へ伝えず、失敗した検索画面の終了だけを要求する。
			unsafe { wm::PostMessageW(wm::GetParent(window), wm::WM_CLOSE, 0, 0) };
			0
		}
	}
}

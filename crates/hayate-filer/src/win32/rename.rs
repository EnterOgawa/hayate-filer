//------------------------------------------------------------------------------
/*!
 * - ファイル: rename.rs
 * - 概要: 一覧で選んだ項目の名前を編集し、上書きせずに変更します。
 * - バージョン: 01.11.01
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

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};

use windows_sys::Win32::Foundation::{HANDLE, HWND, RECT};
use windows_sys::Win32::Storage::FileSystem as fs;
use windows_sys::Win32::UI::Input::{Ime as ime, KeyboardAndMouse as kb};
use windows_sys::Win32::UI::{Controls as cc, Shell, WindowsAndMessaging as wm};
use windows_sys::core::w;

use super::{Screen, frame, list, operation_history, status};

mod batch;
mod batch_rules;
pub(super) mod batch_worker;
mod creation;

//------------------------------------------------------------------------------
/** 操作中のフォルダーに新規項目を作成し、失敗時は既存の項目を保持します。 */
//------------------------------------------------------------------------------
pub(super) fn create(ui: &mut Screen, directory: bool) -> io::Result<()> {
	poll_job(ui)?;
	creation::start(ui, directory)
}

// UTF-16 コード単位での最大名長。終端の領域は別に確保する。
const NAME_MAX: usize = 255;
// 上限超過を判定する一文字と終端を含める
const NAME_BUFFER: usize = NAME_MAX + 2;
// Windows の拡張長パス用。終端を含む UTF-16 コード単位の容量。
const PATH_BUFFER: usize = 32_768;
// 編集欄の枠、文字余白、キャレットのために文字幅へ足す余白（ピクセル）。
const EDIT_PADDING: i32 = 8;
const EDIT_MIN_WIDTH: i32 = 24;

/// 編集欄と受理前後のワーカーを UI スレッドで管理します。
#[derive(Default)]
pub(super) struct Rename {
	/// UI が所有する変更履歴と一括改名・履歴操作の実行状態です。
	pub(super) history: operation_history::History,
	/// 未確定の間だけ保持する編集欄とワーカーの送信口です。
	edit: Option<Editor>,
	/// キャンセル後の取得処理も含め、稼働中のワーカーを最大一件保持します。
	job: Option<Job>,
	/// 作成結果と対象一覧の再列挙を待つ間だけ保持します。
	creation: Option<creation::Pending>,
}

/// 元の選択に重ねた、一覧が所有する EDIT コントロールです。
struct Editor {
	/// 一覧の破棄または編集の終了時に破棄します。
	handle: HWND,
	/// 編集終了後にフォーカスを返す一覧です。
	list: HWND,
	/// 編集欄の左端から一覧のクライアント領域右端までの幅（ピクセル）です。
	max_width: i32,
	/// 入力に変化がないかを判断する、選択時の名前です。
	original: OsString,
	/// 新しい名前だけを渡します。送信前に破棄するとワーカーにキャンセルを伝えます。
	commit: SyncSender<OsString>,
}

/// ワーカーの完了は表示用の列挙要求から独立して受け取ります。
struct Job {
	/// サムネイルから依頼された場合だけ結果の宛先を保持します。
	gallery: Option<super::viewer::gallery::Origin>,
	/// 改名結果を反映する元のフォルダです。
	folder: PathBuf,
	/// ワーカーの確定結果です。実体を確認できるときだけ復元情報を受け取ります。
	result: Receiver<io::Result<Option<batch_worker::Undo>>>,
	/// 送信済みの旧名と新名です。操作の完了までアプリの終了を延期します。
	committed: Option<(OsString, OsString)>,
}

//------------------------------------------------------------------------------
/**
 * 単独選択は直接編集し、複数選択は一括リネーム画面で結果を確認します。
 * 対象と表示先を確定してからワーカーへ渡し、編集をキャンセルした場合は変更しません。
 *
 * # Errors
 *
 * ワーカーを起動できない場合や編集欄の生成に失敗した場合は案内を表示します。
 * 案内の表示自体に失敗した場合は呼び出し元へエラーを返します。
 */
//------------------------------------------------------------------------------
pub(super) fn start(ui: &mut Screen) -> io::Result<()> {
	// 一括改名や履歴の反映が終わるまでは別の名前編集を開始しない。
	if ui.rename.history.running() {
		return status::notice(ui, ui.layout.language.labels().context_busy);
	}
	// SAFETY: 所有する一覧から現在の選択件数のみを取得する。
	if unsafe { wm::SendMessageW(ui.panes[ui.active].list, cc::LVM_GETSELECTEDCOUNT, 0, 0) } > 1 {
		poll_job(ui)?;
		return batch::open(ui);
	}
	begin(ui, None)
}

//------------------------------------------------------------------------------
/** 現地の日付を一度だけ取得し、選択ファイルの改名を開始します。案内の表示失敗を返します。 */
//------------------------------------------------------------------------------
pub(super) fn add_date(ui: &mut Screen) -> io::Result<()> {
	let mut now = windows_sys::Win32::Foundation::SYSTEMTIME::default();
	// SAFETY: 呼び出し中だけ書き込み可能なローカル変数を渡す。
	unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut now) };
	begin(
		ui,
		Some(format!("{:04}{:02}{:02}_", now.wYear, now.wMonth, now.wDay)),
	)
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで選択対象を固定し、日付指定時は編集欄を経ずに改名します。
 * 当日分の重複は避け、無効な名前や起動失敗時は元の項目を保持し案内の表示結果を返します。
 */
//------------------------------------------------------------------------------
fn begin(ui: &mut Screen, date: Option<String>) -> io::Result<()> {
	let labels = ui.layout.language.labels();
	// 編集をやり直さず、起動済みのワーカーがある間は新規要求を増やさない。
	if ui.rename.edit.is_some() {
		return Ok(());
	}
	// 直前の取消が既に完了した場合は次のタイマーを待たずに受け付ける
	poll_job(ui)?;
	// 作成後の編集や直前の改名が残っていれば同じ対象の再操作を保留する。
	if ui.rename.creation.is_some() || ui.rename.job.is_some() || ui.rename.history.running() {
		return status::notice(ui, labels.rename_pending);
	}
	let pane = &ui.panes[ui.active];
	// SAFETY: 所有中の仮想一覧に選択件数を問い合わせる。
	if unsafe { wm::SendMessageW(pane.list, cc::LVM_GETSELECTEDCOUNT, 0, 0) } != 1 {
		return status::notice(ui, labels.rename_no_selection);
	}
	let selected = list::selected_entry(pane)
		.and_then(|(row, index)| pane.entries.get(index).map(|entry| (row, entry)));
	// 未選択や列挙中の行を対象にしない。
	let Some((index, entry)) = selected else {
		return status::notice(ui, labels.rename_no_selection);
	};
	// Windows の予約名として解決される可能性がある既存項目を通常パスで開かない。
	if !valid_name(&entry.name) {
		return status::notice(ui, labels.rename_invalid);
	}
	let folder = pane.tabs[pane.current].path.clone();
	let original = entry.name.clone();
	let source = folder.join(&original);
	let (tx, result) = mpsc::sync_channel(1);
	// 日付指定は入力を待たずに変更先を固定し、手動編集と区別する。
	let (request, committed) = if let Some(prefix) = date {
		// フォルダと当日分の接頭辞が既に付いたファイルは変更しない。
		if entry.is_dir || original.as_encoded_bytes().starts_with(prefix.as_bytes()) {
			return Ok(());
		}
		let mut name = OsString::from(prefix);
		name.push(&original);
		// 日付を加えた後で名前の上限や使用禁止の条件を再確認する。
		if !valid_name(&name) {
			return status::notice(ui, labels.rename_invalid);
		}
		(Request::Dated(name.clone()), Some((original, name)))
	} else {
		let (commit, request) = mpsc::sync_channel(1);
		let selection_end = initial_selection(&original, entry.is_dir);
		let list = pane.list;
		// 入力欄を作れなければ改名用のワーカーを開始しない。
		let Ok((handle, max_width)) = open_editor(ui, list, index, &original, selection_end) else {
			return status::notice(ui, labels.rename_failed);
		};
		ui.rename.edit = Some(Editor {
			handle,
			list,
			max_width,
			original,
			commit,
		});
		(Request::Edit(request), None)
	};
	// 確定済みなら処理待ち、未確定なら編集方法を案内する。
	let notice = if committed.is_some() {
		labels.rename_pending
	} else {
		labels.rename_edit
	};
	let worker = std::thread::Builder::new().spawn(move || {
		let outcome = perform(&source, request);
		// 編集取消や終了で受信先がなくなった場合は結果の表示先もない。
		let _ = tx.send(outcome);
	});
	// 起動できなければ領域を元に戻し、作業を始めない。
	if worker.is_err() {
		close_editor(ui);
		return status::notice(ui, labels.rename_failed);
	}
	ui.rename.job = Some(Job {
		gallery: None,
		folder,
		result,
		committed,
	});
	status::notice(ui, notice)
}

//------------------------------------------------------------------------------
/**
 * `list` の表示行 `index` の名前位置に `original` を表示する編集欄を作り、親のフォントを借用します。
 * 文字高に枠と余白を加え、対象行の高さを上限として上下中央へ配置します。
 * `selection_end` は初期選択の終端（UTF-16 コード単位）です。ハンドルと伸縮できる最大幅を返します。
 * 作成・移動・初期化に失敗した場合は生成した欄を破棄し、一覧のデータは維持します。
 */
//------------------------------------------------------------------------------
fn open_editor(
	ui: &Screen,
	list: HWND,
	index: usize,
	original: &OsStr,
	selection_end: usize,
) -> io::Result<(HWND, i32)> {
	let mut row = RECT {
		left: cc::LVIR_LABEL as i32,
		..Default::default()
	};
	let mut area = RECT::default();
	// SAFETY: 有効な一覧を所有するスレッド上で、矩形を書き込めるバッファを同期的に渡す。
	unsafe {
		wm::SendMessageW(list, cc::LVM_ENSUREVISIBLE, index, 0);
		frame::check(i32::from(
			wm::SendMessageW(list, cc::LVM_GETITEMRECT, index, &raw mut row as isize) != 0,
		))?;
		frame::check(wm::GetClientRect(list, &mut area))?;
	}
	let x = row.left.max(0);
	let max_width = area.right - x;
	let row_height = row.bottom - row.top;
	let height = (ui.frame.px + 5).min(row_height).min(area.bottom);
	// 編集を受け取れない領域にはコントロールを作らない。
	if max_width <= 0 || height <= 0 {
		return Err(io::Error::other("名前の編集領域がありません。"));
	}
	let y = (row.top + (row_height - height) / 2).clamp(0, area.bottom - height);
	let handle = frame::child_of(
		&ui.frame,
		list,
		w!("EDIT"),
		"",
		wm::WS_BORDER | wm::ES_AUTOHSCROLL as u32,
		0,
	)?;
	let text: Vec<u16> = original.encode_wide().chain([0]).collect();
	let width = editor_width(list, &text, ui.frame.px).min(max_width);
	// SAFETY: 作成した同一スレッドの EDIT と NUL 終端バッファは同期呼び出しの間有効。
	let initialized = unsafe {
		wm::SendMessageW(handle, cc::EM_LIMITTEXT, NAME_BUFFER - 1, 0);
		wm::MoveWindow(handle, x, y, width, height, 1) != 0
			&& wm::SetWindowTextW(handle, text.as_ptr()) != 0
			&& Shell::SetWindowSubclass(handle, Some(ime_width), max_width as usize, 0) != 0
	};
	// 不完全な編集欄を残さない。
	if !initialized {
		let error = io::Error::last_os_error();
		// SAFETY: この関数が生成し、他で所有していない子を同じスレッドで破棄する。
		unsafe { wm::DestroyWindow(handle) };
		return Err(error);
	}
	// SAFETY: 有効な EDIT にフォーカスを移し、UTF-16 の位置で指定部分だけを選択する。
	unsafe {
		kb::SetFocus(handle);
		wm::SendMessageW(handle, cc::EM_SETSEL, 0, selection_end as isize);
	}
	Ok((handle, max_width))
}

//------------------------------------------------------------------------------
/** `name` の初期選択範囲の末尾を、先頭からの UTF-16 コード単位で返します。 */
//------------------------------------------------------------------------------
fn initial_selection(name: &OsStr, is_dir: bool) -> usize {
	// フォルダのドットは名前の一部。ファイルでは最後の拡張子だけを除く。
	let base = if is_dir {
		name
	} else {
		Path::new(name).file_stem().unwrap_or(name)
	};
	base.encode_wide().count()
}

//------------------------------------------------------------------------------
/** 一覧 list のフォントで終端付きの text を測り、次の全角一文字分の余裕 px を加えた希望幅を返します。 */
//------------------------------------------------------------------------------
fn editor_width(list: HWND, text: &[u16], px: i32) -> i32 {
	// SAFETY: 一覧は同じ UI スレッドに属し、UTF-16 バッファは終端付きで同期呼び出し中に有効。
	let width =
		unsafe { wm::SendMessageW(list, cc::LVM_GETSTRINGWIDTHW, 0, text.as_ptr() as isize) }
			as i32;
	// EDIT は文字入力の処理中に横スクロールするため、次の幅調整を待たずに一文字分を用意する。
	(width + EDIT_PADDING + px).max(EDIT_MIN_WIDTH)
}

//------------------------------------------------------------------------------
/**
 * 名前欄 handle の IME 開始・終了を同期通知でも受け取り、標準処理の前に変換用の横幅を確保します。
 * id は作成時の最大幅、active は変換中なら 1 です。通知 msg、word、param はそのまま次へ渡します。
 * 幅の更新に失敗しても入力を破棄せず、通常の幅調整で再試行します。
 *
 * # Safety
 *
 * UI スレッドで登録した EDIT のサブクラスとしてのみ呼び出します。登録値は整数で参照を保持しません。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn ime_width(
	handle: HWND,
	msg: u32,
	word: usize,
	param: isize,
	id: usize,
	active: usize,
) -> isize {
	// IME が変換文字の配置を決める前に、未確定の文字列用の領域を確保する。
	if active == 0
		&& (msg == wm::WM_IME_STARTCOMPOSITION
			|| (msg == wm::WM_IME_COMPOSITION && param & ime::GCS_COMPSTR as isize != 0))
	{
		// SAFETY: 同じサブクラスの登録値だけを更新し、同一スレッドの欄の幅だけを変更する。
		unsafe {
			Shell::SetWindowSubclass(handle, Some(ime_width), id, 1);
		}
		let _ = resize_editor(handle, id as i32);
	} else if msg == wm::WM_IME_ENDCOMPOSITION {
		// SAFETY: 変換終了後の次の幅調整で確定文字を測れるよう、同じ登録のフラグを戻す。
		unsafe {
			Shell::SetWindowSubclass(handle, Some(ime_width), id, 0);
		}
	} else if msg == wm::WM_NCDESTROY {
		// SAFETY: 自分の登録だけを最終通知で解除する。
		unsafe {
			Shell::RemoveWindowSubclass(handle, Some(ime_width), id);
		}
	}
	// SAFETY: Windows から受け取った引数を変更せず、標準の一行編集処理を続ける。
	unsafe { Shell::DefSubclassProc(handle, msg, word, param) }
}

//------------------------------------------------------------------------------
/**
 * 変換中は edit を一覧右端まで広げ、それ以外は確定文字と次の入力幅 px に合わせます。
 * 全文が収まるときだけ横スクロールを戻します。取得・配置失敗はエラーを返します。
 */
//------------------------------------------------------------------------------
fn fit_editor(edit: &Editor, px: i32) -> io::Result<()> {
	let mut active = 0;
	// SAFETY: 作成時に最大幅を識別子として登録した欄から、変換状態の整数だけを受け取る。
	frame::check(unsafe {
		Shell::GetWindowSubclass(
			edit.handle,
			Some(ime_width),
			edit.max_width as usize,
			&mut active,
		)
	})?;
	// IME の未確定文字は GetWindowTextW に含まれないため、変換中の縮小を防ぐ。
	if active != 0 {
		return resize_editor(edit.handle, edit.max_width);
	}
	let mut text = [0; NAME_BUFFER];
	// SAFETY: 同じ UI スレッドの EDIT から終端を含む容量内で読み取る。
	unsafe {
		wm::GetWindowTextW(edit.handle, text.as_mut_ptr(), NAME_BUFFER as i32);
	}
	let width = editor_width(edit.list, &text, px);
	resize_editor(edit.handle, width.min(edit.max_width))?;
	// 貼り付けや長い名前の削除後には、欄を広げても一行 EDIT が以前の表示開始位置を保持する。
	if text[0] != 0 && width - px <= edit.max_width {
		// SAFETY: 同一スレッドの一行 EDIT へ同期送信する。名前は最大256単位で選択位置は各16ビットに収まる。
		unsafe {
			let field = edit.handle;
			// 一行 EDIT では先頭文字のクライアント X 座標を符号付きで調べる。
			let first = wm::SendMessageW(field, cc::EM_POSFROMCHAR, 0, 0);
			if first != -1 && (first as i16) < 0 {
				let selection = wm::SendMessageW(field, cc::EM_GETSEL, 0, 0);
				let start = selection & 0xffff;
				let end = selection >> 16;
				// 選択範囲の向きやドラッグを変えず、キャレットだけの場合に表示位置を直す。
				if start == end {
					wm::SendMessageW(field, cc::EM_SETSEL, 0, 0);
					wm::SendMessageW(field, cc::EM_SCROLLCARET, 0, 0);
					wm::SendMessageW(field, cc::EM_SETSEL, start as usize, end);
				}
			}
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** UI スレッドで handle の位置と高さを保って幅を width にし、照会・配置失敗時はエラーを返します。 */
//------------------------------------------------------------------------------
fn resize_editor(handle: HWND, width: i32) -> io::Result<()> {
	let mut bounds = RECT::default();
	// SAFETY: 同じ UI スレッドの EDIT の矩形を呼び出し中だけ貸す領域へ取得する。
	frame::check(unsafe { wm::GetWindowRect(handle, &mut bounds) })?;
	// 文字幅が変わらないときは再描画や EDIT 内の横スクロール位置を変えない。
	if width == bounds.right - bounds.left {
		return Ok(());
	}
	// SAFETY: 同じスレッドの EDIT を移動または再活性化せず、その幅だけを設定する。
	frame::check(unsafe {
		wm::SetWindowPos(
			handle,
			null_mut(),
			0,
			0,
			width,
			bounds.bottom - bounds.top,
			wm::SWP_NOMOVE | wm::SWP_NOZORDER | wm::SWP_NOACTIVATE,
		)
	})
}

//------------------------------------------------------------------------------
/**
 * `msg` が名前の編集欄に届いた場合、確定・取消または通常の編集として処理します。
 * 消費したメッセージは `true` を返します。別のコントロールに触れた場合は編集を取り消します。
 * 画面への案内に失敗した場合は呼び出し元へエラーを返します。
 */
//------------------------------------------------------------------------------
pub(super) fn input(ui: &mut Screen, msg: &wm::MSG) -> io::Result<bool> {
	// 未編集中は通常の画面へ渡す。
	let Some(edit) = &ui.rename.edit else {
		return Ok(false);
	};
	let labels = ui.layout.language.labels();
	// 別面へのクリック、スクロール、メニュー操作や画面の再配置では未確定の入力を破棄する。
	if msg.hwnd != edit.handle {
		let main_command = msg.hwnd == ui.frame.handle
			&& (msg.message == frame::RESIZE
				|| (msg.message == frame::COMMAND && msg.wParam <= u16::MAX as usize));
		let mouse = matches!(
			msg.message,
			wm::WM_LBUTTONDOWN | wm::WM_RBUTTONDOWN | wm::WM_MBUTTONDOWN | wm::WM_MOUSEWHEEL
		);
		// SAFETY: メッセージの宛先と親を値で照会し、IME の候補ウィンドウには干渉しない。
		let leaves_editor = main_command
			|| (mouse
				&& (msg.hwnd == ui.frame.handle
					|| unsafe { wm::IsChild(ui.frame.handle, msg.hwnd) } != 0));
		// クリック先の操作は処理し、未確定の改名だけを取り消す。
		if leaves_editor {
			close_editor(ui);
			status::clear_notice(ui);
		}
		return Ok(false);
	}
	// IME の確定・取消を、名前全体の確定・取消として扱わない。
	match (msg.message, msg.wParam as u16) {
		(wm::WM_KEYDOWN, kb::VK_RETURN) if !composing(edit.handle) => commit_name(ui)?,
		(wm::WM_KEYDOWN, kb::VK_ESCAPE) if !composing(edit.handle) => {
			close_editor(ui);
			status::notice(ui, labels.rename_cancelled)?;
		}
		_ => {
			dispatch(msg);
			// 入力した文字や IME の確定、削除で幅が変われば直ちに反映する。
			if matches!(
				msg.message,
				wm::WM_CHAR
					| wm::WM_KEYDOWN
					| wm::WM_IME_COMPOSITION
					| wm::WM_PASTE
					| wm::WM_CUT
					| wm::WM_CLEAR
					| wm::WM_UNDO
			) {
				fit_editor(edit, ui.frame.px)?;
			}
		}
	}
	Ok(true)
}

//------------------------------------------------------------------------------
/** `msg` を UI スレッド上の通常の編集入力として OS へ渡します。 */
//------------------------------------------------------------------------------
fn dispatch(msg: &wm::MSG) {
	// SAFETY: OS から受け取ったメッセージを変えず、対象の UI スレッドで同期的に配送する。
	unsafe {
		wm::TranslateMessage(msg);
		wm::DispatchMessageW(msg);
	}
}

//------------------------------------------------------------------------------
/** `handle` の IME に未確定の合成テキストがある場合に `true` を返します。 */
//------------------------------------------------------------------------------
pub(super) fn composing(handle: HWND) -> bool {
	// SAFETY: 同じ UI スレッドの EDIT から入力コンテキストを一時的に借用する。
	let context = unsafe { ime::ImmGetContext(handle) };
	// IME を使えないコントロールは通常の入力として扱う。
	if context.is_null() {
		return false;
	}
	// SAFETY: 借りたコンテキストに対して必要なバッファ長だけを問い合わせ、同じ HWND に返す。
	unsafe {
		let length = ime::ImmGetCompositionStringW(context, ime::GCS_COMPSTR, null_mut(), 0);
		ime::ImmReleaseContext(handle, context);
		length > 0
	}
}

//------------------------------------------------------------------------------
/**
 * EDIT の入力を検証し、名前を変更する場合だけワーカーへ一度送ります。
 * 不正な名前は編集欄を保持し、同名の入力と送信失敗ではファイルを変更しません。
 */
//------------------------------------------------------------------------------
fn commit_name(ui: &mut Screen) -> io::Result<()> {
	let labels = ui.layout.language.labels();
	// 編集欄の破棄後に届く操作で改名を再実行しない。
	let Some(edit) = &ui.rename.edit else {
		return Ok(());
	};
	let mut text = [0; NAME_BUFFER];
	// SAFETY: 有効な EDIT と終端込みの書き込み可能なバッファを同期呼び出しに渡す。
	let length = unsafe { wm::GetWindowTextW(edit.handle, text.as_mut_ptr(), NAME_BUFFER as i32) };
	let name = OsString::from_wide(&text[..length as usize]);
	// 操作できない名前を送信する前に、入力の修正を促す。
	if !valid_name(&name) {
		return status::notice(ui, labels.rename_invalid);
	}
	// 大文字小文字まで同じ名前はファイルを変更しない。
	if name == edit.original {
		close_editor(ui);
		return status::notice(ui, labels.rename_cancelled);
	}
	let original = edit.original.clone();
	let sent = edit.commit.try_send(name.clone()).is_ok();
	close_editor(ui);
	// 初期のファイル取得に失敗していれば送信先は既に終了している。
	if !sent {
		return status::notice(ui, labels.rename_failed);
	}
	// 編集欄とワーカーは対で作られ、完了処理は UI スレッドだけが行う。
	if let Some(job) = &mut ui.rename.job {
		job.committed = Some((original, name));
	}
	status::notice(ui, labels.rename_pending)
}

//------------------------------------------------------------------------------
/** 編集欄を閉じ、元の一覧へ必要に応じてフォーカスを戻します。未確定なら送信口の破棄で取り消します。 */
//------------------------------------------------------------------------------
fn close_editor(ui: &mut Screen) {
	// 先に状態を外すと、破棄による同期通知で同じ編集欄を参照しない。
	if let Some(edit) = ui.rename.edit.take() {
		// SAFETY: 編集欄と元の一覧は UI スレッドが生成し、親の存続中に使う。
		unsafe {
			// 別の部品に移ったフォーカスを奪わず、編集中のときだけ一覧へ戻す。
			if kb::GetFocus() == edit.handle {
				kb::SetFocus(edit.list);
			}
			wm::DestroyWindow(edit.handle);
		}
	}
}

//------------------------------------------------------------------------------
/** `ui` が終了を延期すべき、受理済みの作成、改名または履歴操作を保持する間だけ `true` を返します。 */
//------------------------------------------------------------------------------
pub(super) fn busy(ui: &Screen) -> bool {
	ui.rename.history.running()
		|| ui
			.rename
			.creation
			.as_ref()
			.is_some_and(creation::Pending::writing)
		|| ui
			.rename
			.job
			.as_ref()
			.is_some_and(|job| job.committed.is_some())
}

//------------------------------------------------------------------------------
/**
 * 作成・改名・履歴操作の最終結果を待たずに確認し、改名成功時は元の場所の該当行だけを変更します。
 * 失敗時は案内を表示し、既存の一覧を保持します。
 */
//------------------------------------------------------------------------------
pub(super) fn poll(ui: &mut Screen) -> io::Result<()> {
	poll_job(ui)?;
	operation_history::poll(ui)?;
	creation::poll(ui)
}

//------------------------------------------------------------------------------
/** UI スレッドで改名結果を回収して成功分を一度だけ記録し、失敗や取消では履歴を維持します。 */
//------------------------------------------------------------------------------
fn poll_job(ui: &mut Screen) -> io::Result<()> {
	// 同期メッセージで届いた貼り付けや文字列設定も、次回タイマーで幅に反映する。
	if let Some(edit) = &ui.rename.edit {
		fit_editor(edit, ui.frame.px)?;
	}
	// ワーカーが動作中なら UI はそのまま処理を続ける。
	let Some(job) = &ui.rename.job else {
		return Ok(());
	};
	let result = match job.result.try_recv() {
		Ok(result) => result,
		Err(TryRecvError::Empty) => return Ok(()),
		Err(TryRecvError::Disconnected) => {
			Err(io::Error::other("名前変更ワーカーが終了しました。"))
		}
	};
	// ワーカーから回収すべき要求がない場合は表示を維持する。
	let Some(job) = ui.rename.job.take() else {
		return Ok(());
	};
	// 取消済みの編集結果は表示を変えない。
	if job.committed.is_none() && ui.rename.edit.is_none() {
		return Ok(());
	}
	close_editor(ui);
	let labels = ui.layout.language.labels();
	let notice = match (result, job.committed) {
		(Ok(record), Some((original, name))) => {
			ui.rename
				.history
				.renamed(record, &job.folder, &original, &name);
			super::viewer::gallery::renamed(
				ui,
				&job.folder.join(&original),
				job.folder.join(&name),
			);
			list::renamed(ui, &job.folder, &original, &name)?;
			labels.rename_done
		}
		(Err(error), _) if error.kind() == io::ErrorKind::AlreadyExists => labels.rename_exists,
		_ => labels.rename_failed,
	};
	if let Some(origin) = job.gallery {
		origin.notice(ui, notice);
	}
	status::notice(ui, notice)
}

//------------------------------------------------------------------------------
/** `name` が Windows で予約名やパスを指定しない有効な一要素なら `true` を返します。 */
//------------------------------------------------------------------------------
pub(super) fn valid_name(name: &OsStr) -> bool {
	let units: Vec<_> = name.encode_wide().collect();
	// 空欄、長すぎる名前、パス区切り、データストリーム、文末の空白・ピリオドを拒否する。
	if units.is_empty()
		|| units.len() > NAME_MAX
		|| matches!(units.last(), Some(32 | 46))
		|| units
			.iter()
			.any(|&unit| unit < 32 || (unit <= 127 && b"<>:\"/\\|?*".contains(&(unit as u8))))
	{
		return false;
	}
	let base = name.to_string_lossy();
	let stem = base
		.split('.')
		.next()
		.unwrap_or_default()
		.trim_end_matches(' ')
		.to_ascii_uppercase();
	// 予約済みデバイス名は拡張子を付けても Windows の通常のパスに使用できない。
	!matches!(
		stem.as_str(),
		"CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
	) && !stem
		.strip_prefix("COM")
		.or_else(|| stem.strip_prefix("LPT"))
		.is_some_and(|number| {
			matches!(
				number,
				"1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
			)
		})
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで owner の画像 source をワーカーに渡し、入力確定後だけ改名します。
 * 取消では送信口を破棄し、競合時は origin に失敗を通知します。開始失敗はエラーです。
 */
//------------------------------------------------------------------------------
pub(super) fn image(
	ui: &mut Screen,
	owner: HWND,
	source: PathBuf,
	origin: super::viewer::gallery::Origin,
) -> io::Result<()> {
	if ui.rename.job.is_some() || ui.rename.creation.is_some() || busy(ui) {
		origin.notice(ui, ui.layout.language.labels().context_busy);
		return Ok(());
	}
	let original = source
		.file_name()
		.ok_or(io::ErrorKind::InvalidInput)?
		.to_owned();
	let folder = source
		.parent()
		.ok_or(io::ErrorKind::InvalidInput)?
		.to_owned();
	let (tx, result) = mpsc::sync_channel(1);
	let (commit, rx) = mpsc::sync_channel(1);
	std::thread::Builder::new().spawn(move || {
		let _ = tx.send(perform(&source, Request::Image(rx)));
	})?;
	let Some(value) = super::workset_dialog::image_name(
		ui,
		owner,
		original.to_str().ok_or(io::ErrorKind::InvalidData)?,
		initial_selection(&original, false),
	)?
	else {
		return Ok(());
	};
	let name = OsString::from(value);
	if name != original {
		commit
			.try_send(name.clone())
			.map_err(|_| io::ErrorKind::BrokenPipe)?;
		ui.rename.job = Some(Job {
			folder,
			result,
			committed: Some((original, name)),
			gallery: Some(origin),
		});
	}
	Ok(())
}

/// 編集確定を待つ改名と、確定済みの日付付きファイル名です。
enum Request {
	/// 編集欄から受け取る名前。切断は取り消しです。
	Edit(Receiver<OsString>),
	/// サムネイルのファイルだけを対象とし、入力取消時は変更しません。
	Image(Receiver<OsString>),
	/// ファイルだけに適用する新しい名前です。
	Dated(OsString),
}

//------------------------------------------------------------------------------
/**
 * ワーカーで `source` を固定し、`request` に従い確定済みの名前へ変更します。
 * 編集取消時は名前を維持し、競合や対象の種類の不一致は OS エラーを返します。
 * 変更成功後は同じハンドルで識別できた場合に限り、逆操作の情報を返します。
 */
//------------------------------------------------------------------------------
fn perform(source: &Path, request: Request) -> io::Result<Option<batch_worker::Undo>> {
	let folder = source
		.parent()
		.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "親フォルダがありません。"))?;
	let directory = open_directory(folder)?;
	let file = open_source(source, !matches!(request, Request::Edit(_)))?;
	let name = match request {
		Request::Dated(name) => Some(name),
		Request::Edit(receiver) | Request::Image(receiver) => receiver.recv().ok(),
	};
	// 取消や入力側の終了ではハンドルを閉じるだけにする。
	if let Some(name) = name {
		rename_open_file(&file, &directory, &name)?;
		return Ok(batch_worker::Undo::single(source, name, &directory, &file));
	}
	Ok(None)
}

//------------------------------------------------------------------------------
/** `folder` を改名先の基準として開き、同じディレクトリを操作終了まで保持します。 */
//------------------------------------------------------------------------------
fn open_directory(folder: &Path) -> io::Result<File> {
	OpenOptions::new()
		.access_mode(fs::FILE_TRAVERSE | fs::FILE_READ_ATTRIBUTES)
		.share_mode(fs::FILE_SHARE_READ | fs::FILE_SHARE_WRITE)
		.custom_flags(fs::FILE_FLAG_BACKUP_SEMANTICS)
		.open(folder)
}

//------------------------------------------------------------------------------
/**
 * ピン留めした `directory` の拡張長の絶対パスを取得します。
 * ワーカー上で呼び出し、共有の権限などにより取得できない場合はエラーを返します。
 */
//------------------------------------------------------------------------------
fn directory_path(directory: &File) -> io::Result<PathBuf> {
	// SAFETY: 有効な親ディレクトリハンドルを借用し、NULL と容量0で必要な文字数だけを取得する。
	let size = unsafe {
		fs::GetFinalPathNameByHandleW(
			directory.as_raw_handle(),
			null_mut(),
			0,
			fs::FILE_NAME_OPENED,
		)
	};
	// 取得失敗の直後に OS エラーを保存する。
	if size == 0 {
		return Err(io::Error::last_os_error());
	}
	let mut path = vec![0; size as usize];
	// SAFETY: 同じディレクトリを保持したまま、問い合わせで得た文字数分のバッファを渡す。
	let length = unsafe {
		fs::GetFinalPathNameByHandleW(
			directory.as_raw_handle(),
			path.as_mut_ptr(),
			size,
			fs::FILE_NAME_OPENED,
		)
	};
	// 取得に失敗した場合と、バッファに収まらない場合を区別する。
	if length == 0 {
		return Err(io::Error::last_os_error());
	}
	// バッファ確保後に必要な長さが増えたパスを途中まで使わない。
	if length >= size {
		return Err(io::Error::other("親フォルダのパスを取得できませんでした。"));
	}
	Ok(PathBuf::from(OsString::from_wide(&path[..length as usize])))
}

//------------------------------------------------------------------------------
/**
 * `file_only` のときはディレクトリを開くフラグを付けません。
 * `source` 自体を改名用のアクセスで開きます。最後の再解析ポイントの先へは進みません。
 * ハンドルの存続中は、別の操作による対象の削除や名前変更を許可しません。
 */
//------------------------------------------------------------------------------
fn open_source(source: &Path, file_only: bool) -> io::Result<File> {
	// ファイル専用の操作ではフォルダを開けるフラグを付けない。
	let flags = if file_only {
		0
	} else {
		fs::FILE_FLAG_BACKUP_SEMANTICS
	};
	OpenOptions::new()
		.access_mode(fs::DELETE)
		.share_mode(fs::FILE_SHARE_READ | fs::FILE_SHARE_WRITE)
		.custom_flags(fs::FILE_FLAG_OPEN_REPARSE_POINT | flags)
		.open(source)
}

/// Win32 の `FILE_RENAME_INFO` に新しい名前の領域を持たせた固定長バッファです。
#[repr(C)]
struct RenameInfo {
	/// 上書き禁止を表す 0。先頭の Win32 union と同じ幅です。
	flags: u32,
	/// 絶対パスを指定するので NULL です。
	root_directory: HANDLE,
	/// 終端を除く新しい名前のバイト数です。
	name_length: u32,
	/// NUL 終端された改名先の絶対パスの UTF-16 バッファです。
	name: [u16; PATH_BUFFER],
}

const _: () = assert!(
	std::mem::offset_of!(RenameInfo, name) == std::mem::offset_of!(fs::FILE_RENAME_INFO, FileName)
);

//------------------------------------------------------------------------------
/**
 * DELETE 権限のある `file` を同一ボリュームの `directory` 内の `name` に変更します。
 * 両ハンドルはワーカーが保有し、既存の項目を置き換えません。
 * 不正な名前や競合による失敗時は、元の項目と既存の移動先を保持します。
 */
//------------------------------------------------------------------------------
pub(super) fn rename_open_file(file: &File, directory: &File, name: &OsStr) -> io::Result<()> {
	// UI を通らない呼び出しでも、パスや予約名を OS に渡さない。
	if !valid_name(name) {
		return Err(io::Error::new(
			io::ErrorKind::InvalidInput,
			"無効なファイル名です。",
		));
	}
	let destination = directory_path(directory)?.join(name);
	let path: Vec<_> = destination.as_os_str().encode_wide().collect();
	rename_handle(file.as_handle(), &path)
}

//------------------------------------------------------------------------------
/**
 * DELETE 権限のある file を、検査済みの絶対パス path（終端を除く UTF-16）へ改名します。
 * ハンドルはワーカーから借り、長さ超過・競合・改名失敗時には既存の項目を保持します。
 */
//------------------------------------------------------------------------------
pub(super) fn rename_handle(file: BorrowedHandle<'_>, path: &[u16]) -> io::Result<()> {
	// バッファ内に絶対パスと NUL 終端の両方を確保する。
	if path.len() >= PATH_BUFFER {
		return Err(io::Error::new(
			io::ErrorKind::InvalidInput,
			"改名先のパスが長すぎます。",
		));
	}
	let mut info = RenameInfo {
		flags: 0,
		root_directory: null_mut(),
		name_length: std::mem::size_of_val(path) as u32,
		name: [0; PATH_BUFFER],
	};
	info.name[..path.len()].copy_from_slice(path);
	// SAFETY: DELETE で開いた有効なファイルと、Win32 のヘッダに後続する初期化済みバッファを渡す。
	let renamed = unsafe {
		fs::SetFileInformationByHandle(
			file.as_raw_handle(),
			fs::FileRenameInfo,
			(&raw const info).cast(),
			(std::mem::offset_of!(RenameInfo, name) + (path.len() + 1) * size_of::<u16>()) as u32,
		)
	};
	frame::check(renamed)
}

//------------------------------------------------------------------------------
/** UI スレッドで名前入力中、作成中、または履歴操作の確定待ちの行があるかを返します。 */
//------------------------------------------------------------------------------
pub(super) fn editing(ui: &Screen) -> bool {
	ui.rename.history.running() || ui.rename.job.is_some() || ui.rename.creation.is_some()
}

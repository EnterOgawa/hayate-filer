//------------------------------------------------------------------------------
/*!
 * - ファイル: search_dialog.rs
 * - 概要: 操作開始時のフォルダを対象に、名前の検索と容量分析を別ウィンドウに表示します。
 * - バージョン: 01.05.00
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

mod actions;
pub(super) use actions::{Target, removed};
mod controls;
mod rows;

use std::cell::{Cell, RefCell};
use std::io;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{self as gdi, HFONT};
use windows_sys::Win32::UI::{
	Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm,
};

use super::{Screen, frame, frame::check, keys, quick_index, rename};
use crate::language::Labels;
use crate::search::{Results, Search};

// 検索画面の子の通知番号。閉じる操作には標準のキャンセル番号を使用する。
const TABS: usize = 2350;
const QUERY: usize = 1100;
const LEFT: usize = 1101;
const RIGHT: usize = 1102;
const CLOSE: usize = 2;
// 列挙または絞り込みの応答を待っている間だけ使うタイマー。
const POLL: usize = 1;
const INTERVAL_MS: u32 = 65;

/// UI スレッドの検索画面一つに対応する状態です。主画面のタブの切り替えには追従しません。
struct Dialog {
	/// 所有者は主画面。閉じる操作または所有者の破棄で OS が子とタイマーをまとめて破棄します。
	window: HWND,
	/// 画面を開いた時点のフォルダです。
	root: PathBuf,
	/// 開いたときの表示言語です。
	labels: &'static Labels,
	/// 文字サイズを変更した主画面が古いフォントを解放しても維持する専用フォントです。
	font: HFONT,
	/// 配置に使う文字高（ピクセル）です。
	px: i32,
	/// 初回のタブ選択時に使う検索画面の文字サイズです。
	points: u8,
	/// 現在表示しているページです。0 は従来の容量分析です。
	page: Cell<usize>,
	/// ウィンドウ所有の入力欄と二つの仮想一覧です。
	controls: controls::Controls,
	/// このダイアログ専用の検索要求と結果の窓口です。失敗時に破棄します。
	search: RefCell<Option<Search>>,
	/// 同期描画に必要な最新世代の行です。
	rows: RefCell<Option<Results>>,
	/// 選択パスを表示している一覧です。未選択なら NULL です。
	selection: Cell<HWND>,
	/// メニューを開く直前の選択と位置。メッセージにはポインタを渡しません。
	menu: RefCell<Option<(actions::Target, windows_sys::Win32::Foundation::POINT)>>,
	/// 再集計後に戻す一覧、選択行と先頭行です。
	restore: Cell<Option<(HWND, usize, usize)>>,
	/// 閉じた画面と同じパスで開き直した画面を区別します。
	token: std::sync::Arc<()>,
}

impl Drop for Dialog {
	//------------------------------------------------------------------------------
	/** 画面の破棄後にフォントを解放します。検索通信路の破棄で中断を伝え、終了待ちは行いません。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 子の破棄後に UI スレッドで唯一の所有者から専用フォントを返す。
		unsafe { gdi::DeleteObject(self.font) };
	}
}

thread_local! {
	/// UI スレッドごとに一つだけ保持します。再入中は共有所有権だけを複製し、排他借用を持ち越しません。
	static CURRENT: RefCell<Option<Rc<Dialog>>> = const { RefCell::new(None) };
}

//------------------------------------------------------------------------------
/** 主画面の破棄前に同じ UI スレッドの検索画面を閉じます。未表示なら何もせず、検索終了を待ちません。 */
//------------------------------------------------------------------------------
pub(super) fn close() {
	// 破棄通知が CURRENT を解除するため、借用を終えてから破棄する。
	if let Some(window) = CURRENT.with_borrow(|slot| slot.as_ref().map(|d| d.window)) {
		// SAFETY: このスレッドで保持中の画面だけを同期破棄する。
		unsafe { wm::DestroyWindow(window) };
	}
}

//------------------------------------------------------------------------------
/**
 * `ui` と同じスレッドで `root` を対象にした検索画面を開き、検索完了を待たずに戻ります。
 *
 * # Returns
 *
 * 提示できれば成功です。同じ場所の画面があれば入力欄へ戻し、別の場所では新規に検索します。
 *
 * # Errors
 *
 * 作成・切り替えに失敗した場合には作成途中の画面を破棄し、主画面とファイルを維持します。
 * 開いた後の走査失敗は検索画面に表示します。
 */
//------------------------------------------------------------------------------
pub(super) fn open(ui: &Screen, root: &Path) -> io::Result<()> {
	let previous = CURRENT.with_borrow(Clone::clone);
	// 同一フォルダでの再操作で同じ走査を重ねない。失敗後や表示設定変更後は作り直す。
	if let Some(dialog) = &previous
		&& dialog.root == root
		&& dialog.search.borrow().is_some()
		&& dialog.px == ui.frame.px
		&& std::ptr::eq(dialog.labels, ui.layout.language.labels())
	{
		select(dialog, 0)?;
		show(dialog);
		return Ok(());
	}
	let window = controls::window(ui, root)?;
	// 初期化中は主画面がフォントの所有者。表示後の変更に備えて最後に専用フォントへ切り替える。
	let setup = (|| -> io::Result<Dialog> {
		let controls = controls::create(ui, window, root)?;
		let search = Search::start(root.to_owned())?;
		schedule(window)?;
		let (font, px) = frame::make_font(ui.frame.points)?;
		controls::set_font(&controls, font);
		Ok(Dialog {
			window,
			root: root.to_owned(),
			labels: ui.layout.language.labels(),
			font,
			px,
			points: ui.frame.points,
			page: Cell::new(0),
			controls,
			search: RefCell::new(Some(search)),
			rows: RefCell::new(None),
			selection: Cell::new(null_mut()),
			menu: RefCell::default(),
			restore: Cell::default(),
			token: std::sync::Arc::new(()),
		})
	})();
	// 新しい画面を作成できたときだけ前回の画面へ終了を通知する。
	let result = match (&setup, previous) {
		(Ok(_), Some(old)) => {
			// SAFETY: 同じスレッドに一つだけ登録したウィンドウ。破棄通知が旧登録を外す。
			check(unsafe { wm::DestroyWindow(old.window) })
		}
		_ => Ok(()),
	};
	// 未表示の子がフォントを借用しなくなってから検索通信路とフォントを解放する。
	if setup.is_err() || result.is_err() {
		// SAFETY: 登録前の画面と親に属するすべての子を作成スレッドで一度だけ破棄する。
		check(unsafe { wm::DestroyWindow(window) })?;
	}
	result?;
	let dialog = Rc::new(setup?);
	CURRENT.replace(Some(Rc::clone(&dialog)));
	show(&dialog);
	Ok(())
}

//------------------------------------------------------------------------------
/** UI スレッドで `dialog` の `page` を表示します。新しいページには親の翻訳を渡し、作成できない場合は元のページを維持します。 */
//------------------------------------------------------------------------------
fn select(dialog: &Dialog, page: usize) -> io::Result<()> {
	let tabs = dialog.controls.tabs;
	let old = dialog.page.get();
	if page > 1 {
		return Ok(());
	}
	// 選択したページだけを初期化し、検索の開始はそのページの操作に任せる。
	if page != 0
		&& let Err(error) =
			quick_index::prepare(dialog.window, &dialog.root, dialog.points, dialog.labels)
	{
		// SAFETY: 作成に失敗したタブの選択を元に戻す。
		unsafe { wm::SendMessageW(tabs, cc::TCM_SETCURSEL, old, 0) };
		return Err(error);
	}
	// SAFETY: 設定済みのタブに有効な番号だけを同期送信する。
	unsafe { wm::SendMessageW(tabs, cc::TCM_SETCURSEL, page, 0) };
	dialog.page.set(page);
	if old == 0 && page != 0 {
		controls::visible(&dialog.controls, false);
	}
	quick_index::arrange(dialog.window, controls::tab_height(dialog.px), page, true)?;
	if page == 0 && old != 0 {
		controls::visible(&dialog.controls, true);
		// SAFETY: 子を再表示した後、既存の検索ワードに入力を戻す。
		unsafe { kb::SetFocus(dialog.controls.query) };
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 表示可能な `dialog` を手前に戻し、検索ワードの入力に備えて既存の入力を選択します。 */
//------------------------------------------------------------------------------
fn show(dialog: &Dialog) {
	// SAFETY: 同一スレッドで作成済みの画面と子に対し、値だけを同期送信する。
	unsafe {
		// 最小化していたときだけ元の大きさに戻し、最大化のままの画面は維持する。
		let mode = if wm::IsIconic(dialog.window) != 0 {
			wm::SW_RESTORE
		} else {
			wm::SW_SHOW
		};
		wm::ShowWindow(dialog.window, mode);
		wm::SetForegroundWindow(dialog.window);
		kb::SetFocus(dialog.controls.query);
		wm::SendMessageW(dialog.controls.query, cc::EM_SETSEL, 0, -1);
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで `msg` の宛先が検索画面またはその子なら、主画面のショートカットより先に
 * 検索画面へ配送して真を返します。一覧操作は ui の割当で jobs または basket に渡し、closing 中は受け付けません。IME の確定と取り消しは入力欄へ渡します。
 */
//------------------------------------------------------------------------------
pub(super) fn input(
	msg: &wm::MSG,
	ui: &Screen,
	jobs: &mut super::file_job::Jobs,
	basket: &mut Option<super::basket::Dialog>,
	closing: bool,
) -> bool {
	// 検索画面がないときは主画面のループにそのまま返す。
	let Some(dialog) = CURRENT.with_borrow(Clone::clone) else {
		return false;
	};
	// SAFETY: ハンドルの親子関係だけを調べる。他の画面の入力は取り込まない。
	if msg.hwnd != dialog.window && unsafe { wm::IsChild(dialog.window, msg.hwnd) } == 0 {
		return false;
	}
	// 検索ワードの変換中は Esc や Enter を画面全体の操作として解釈しない。
	if !closing && actions::input(&dialog, msg, ui, jobs, basket) {
		return true;
	}
	// 検索語の変換中は IME にキーを渡す
	if msg.message == wm::WM_KEYDOWN
		&& !(msg.hwnd == dialog.controls.query && rename::composing(msg.hwnd))
	{
		let key = keys::pressed(msg.wParam);
		// 通常の入力欄の選択とダイアログ内の移動だけを扱う。
		match key.code {
			kb::VK_ESCAPE => {
				// IME の取消直後のキーリピートでは検索画面まで閉じない。
				if msg.lParam & (1 << 30) == 0 {
					// SAFETY: このスレッドで管理する検索画面だけを同期的に閉じる。
					unsafe { wm::SendMessageW(dialog.window, wm::WM_CLOSE, 0, 0) };
				}
				return true;
			}
			kb::VK_A
				if key.ctrl
					&& [dialog.controls.query, dialog.controls.location].contains(&msg.hwnd) =>
			{
				// SAFETY: 画面内の EDIT 自身に文字列全体の選択を指示する。
				unsafe { wm::SendMessageW(msg.hwnd, cc::EM_SETSEL, 0, -1) };
				return true;
			}
			kb::VK_RETURN if msg.hwnd == dialog.controls.query => return true,
			kb::VK_TAB | kb::VK_RETURN
				// SAFETY: 宛先を確認した入力を取得元の UI スレッドで同期処理する。
				if unsafe { wm::IsDialogMessageW(dialog.window, msg) } != 0 =>
			{
				return true;
			}
			_ => {}
		}
	}
	// SAFETY: UI ループで取得した未処理のメッセージを、取得したスレッドでそのまま配送する。
	unsafe {
		wm::TranslateMessage(msg);
		wm::DispatchMessageW(msg);
	}
	true
}

//------------------------------------------------------------------------------
/** `window` 所有の応答用タイマーを開始または再設定します。作成失敗時にはエラーを返します。 */
//------------------------------------------------------------------------------
fn schedule(window: HWND) -> io::Result<()> {
	// SAFETY: コールバックを登録せず、ウィンドウ破棄時にもタイマーが解除される。
	check(i32::from(
		unsafe { wm::SetTimer(window, POLL, INTERVAL_MS, None) } != 0,
	))
}

//------------------------------------------------------------------------------
/**
 * `dialog` の検索ワードを新しい世代として送信し、前の語に対する表示だけを消します。
 * 入力欄の取得、表示またはタイマー設定失敗時には呼び出し元が検索を終了します。
 */
//------------------------------------------------------------------------------
fn query(dialog: &Dialog) -> io::Result<()> {
	let fields = &dialog.controls;
	// SAFETY: 同一スレッドの単一行 EDIT へ同期的に文字列長を問い合わせる。
	let length = unsafe { wm::GetWindowTextLengthW(fields.query) };
	let capacity = length.checked_add(1).ok_or(io::ErrorKind::InvalidData)?;
	let mut buffer = vec![0_u16; capacity as usize];
	// SAFETY: 終端を含む容量だけを UTF-16 コード単位で指定し、同期転送後に内容を読む。
	if unsafe { wm::GetWindowTextW(fields.query, buffer.as_mut_ptr(), capacity) } != length {
		return Err(io::Error::last_os_error());
	}
	let value = String::from_utf16_lossy(&buffer[..length as usize]);
	// エラー通知後の遅れた変更通知は無視する。
	if let Some(search) = dialog.search.borrow_mut().as_mut() {
		search.set_query(value);
	} else {
		return Ok(());
	}
	// 一覧への通知前に以前の表示順を失効させる。容量順の行は保持する。
	if let Some(results) = dialog.rows.borrow_mut().as_mut() {
		results.matches = Default::default();
	}
	rows::clear(dialog, fields.left)?;
	rows::text(fields.matches, dialog.labels.search_results)?;
	schedule(dialog.window)
}

//------------------------------------------------------------------------------
/**
 * `dialog` の最新世代の結果を一つだけ待たずに受け取ります。完了後は次の入力まで休止します。
 * 検索失敗や一覧の更新失敗は呼び出し元に返します。
 */
//------------------------------------------------------------------------------
fn poll(dialog: &Dialog) -> io::Result<()> {
	let results = dialog
		.search
		.borrow_mut()
		.as_mut()
		.map(Search::poll)
		.transpose()?
		.flatten();
	// 古い世代や未着では一覧を更新しない。
	let Some(results) = results else {
		return Ok(());
	};
	// 検索完了後にアイドル時のポーリングを残さない。
	if results.complete {
		// SAFETY: 受信中のタイマーは画面と同じ UI スレッドで設定している。
		check(unsafe { wm::KillTimer(dialog.window, POLL) })?;
	}
	rows::apply(dialog, results)
}

//------------------------------------------------------------------------------
/**
 * 検索ウィンドウの作成から破棄まで、入力と同期描画を担当します。
 *
 * # Arguments
 *
 * `window` は通知先、`message` は種別、`word` と `param` は OS のメッセージ引数です。
 *
 * # Returns
 *
 * 処理済みなら 0、それ以外は標準手続きの結果を返します。検索失敗後は状態を残して通知します。
 *
 * # Safety
 *
 * 登録クラスの所有スレッドで OS が呼び出し、通知種別に応じた有効な引数を渡します。
 * WM_NOTIFY と WM_GETMINMAXINFO の引数を指す領域は同期呼び出し中有効です。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn procedure(
	window: HWND,
	message: u32,
	word: WPARAM,
	param: LPARAM,
) -> LRESULT {
	let result = std::panic::catch_unwind(|| -> io::Result<bool> {
		// 作成途中や作り直す前の別の画面では現在の結果を使わない。
		let Some(dialog) = CURRENT
			.with_borrow(Clone::clone)
			.filter(|current| current.window == window)
		else {
			return Ok(false);
		};
		// UI 操作ごとに状態を借り、OS に再入する前に排他的な借用を終える。
		match message {
			wm::WM_CONTEXTMENU
				if [dialog.controls.left, dialog.controls.right].contains(&(word as HWND)) =>
			{
				// メニューの失敗を検索結果の消去と区別して表示する
				if actions::menu(&dialog, word as HWND, param).is_err() {
					rows::text(dialog.controls.status, dialog.labels.context_error)?;
				}
			}
			wm::WM_DESTROY => {
				quick_index::dismiss();
				return Ok(false);
			}
			wm::WM_NCDESTROY => {
				CURRENT.take();
				return Ok(false);
			}
			wm::WM_GETMINMAXINFO if param != 0 => {
				// SAFETY: この通知中だけ書き込み可能な OS の追跡サイズを更新する。
				let size = unsafe { &mut (*(param as *mut wm::MINMAXINFO)).ptMinTrackSize };
				size.x = (48 * dialog.px).max(620);
				size.y = (29 * dialog.px).max(360);
			}
			wm::WM_SIZE if word != wm::SIZE_MINIMIZED as usize => {
				controls::arrange(window, &dialog.controls, dialog.px)?;
				quick_index::arrange(
					window,
					controls::tab_height(dialog.px),
					dialog.page.get(),
					false,
				)?;
			}
			wm::WM_NOTIFY if word == TABS && param != 0 => {
				// SAFETY: タブが送った同期通知の共通部分だけを参照する。
				let header = unsafe { &*(param as *const cc::NMHDR) };
				if header.hwndFrom != dialog.controls.tabs || header.code != cc::TCN_SELCHANGE {
					return Ok(false);
				}
				// SAFETY: 生成済みのタブから選択番号だけを取得する。
				let page =
					unsafe { wm::SendMessageW(dialog.controls.tabs, cc::TCM_GETCURSEL, 0, 0) };
				if select(&dialog, page as usize).is_err() {
					rows::text(dialog.controls.status, dialog.labels.search_failed)?;
				}
			}
			wm::WM_COMMAND if word == CLOSE => {
				// SAFETY: 同一スレッドで検索画面とその子だけを破棄する。
				check(unsafe { wm::DestroyWindow(window) })?;
			}
			wm::WM_COMMAND if word & 0xffff == QUERY && word >> 16 == wm::EN_CHANGE as usize => {
				dialog.restore.set(None);
				query(&dialog)?
			}
			wm::WM_TIMER if word == POLL => poll(&dialog)?,
			wm::WM_NOTIFY if param != 0 && matches!(word, LEFT | RIGHT) => {
				// SAFETY: 登録した仮想一覧の同期通知であり、引数は呼び出しを越えて保持しない。
				unsafe { rows::notify(&dialog, param) }?;
			}
			_ => return Ok(false),
		}
		Ok(true)
	});
	// 予期しない異常はコールバック外へ伝播させず、今回の画面の処理を終了する。
	match result {
		Ok(Ok(true)) => 0,
		// SAFETY: 未処理の引数は OS の通知中にそのまま標準手続きへ渡す。
		Ok(Ok(false)) => unsafe { wm::DefWindowProcW(window, message, word, param) },
		Ok(Err(_)) => {
			// まだ同じ画面が開いている場合に限り、失敗理由を画面内で案内する。
			if let Some(dialog) = CURRENT
				.with_borrow(Clone::clone)
				.filter(|current| current.window == window)
				&& dialog.search.take().is_some()
			{
				// SAFETY: 検索の受信先を外した後、タイマーと新規入力を止める。タイマー解除済みでもよい。
				unsafe {
					wm::KillTimer(window, POLL);
					kb::EnableWindow(dialog.controls.query, 0);
				}
				// 失敗を表示できない状態では、前回の結果を正常終了として残さない。
				if rows::text(dialog.controls.status, dialog.labels.search_failed).is_err() {
					// SAFETY: 検索画面だけを既定の終了処理へ渡す。
					unsafe { wm::PostMessageW(window, wm::WM_CLOSE, 0, 0) };
				}
			}
			0
		}
		Err(_) => {
			// SAFETY: 画面の一貫性を保証できないため、同じ UI スレッドのループを異常終了させる。
			unsafe { wm::PostQuitMessage(1) };
			0
		}
	}
}

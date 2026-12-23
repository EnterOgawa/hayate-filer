//------------------------------------------------------------------------------
/*!
 * - ファイル: controls.rs
 * - 概要: 検索と容量分析のウィンドウ、入力欄、二つの仮想一覧を作成して配置します。
 * - バージョン: 01.03.00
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
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_CLASS_ALREADY_EXISTS, HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{self as gdi, HFONT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemServices::{SS_CENTERIMAGE, SS_ENDELLIPSIS, SS_NOPREFIX};
use windows_sys::Win32::UI::{Controls as cc, WindowsAndMessaging as wm};
use windows_sys::core::w;

use super::{CLOSE, LEFT, QUERY, RIGHT, procedure};
use crate::language::Labels;
use crate::win32::{Screen, frame, frame::check, view::place, wide};

// 検索用ウィンドウ内の通知番号。閉じる操作には標準の取消番号を使う。
const STATUS: usize = 1103;
const LOCATION: usize = 1104;
const PROMPT: usize = 1105;
const MATCH_HEADING: usize = 1106;
const SIZE_HEADING: usize = 1107;

/// UI スレッドで検索ウィンドウの生存中だけ借用する子コントロールです。
pub(super) struct Controls {
	/// 検索種別を選ぶ共通タブです。
	pub(super) tabs: HWND,
	/// 検索ワードの入力欄です。
	pub(super) query: HWND,
	/// 名前の絞り込み結果です。
	pub(super) left: HWND,
	/// 容量順の全項目です。
	pub(super) right: HWND,
	/// 進捗、合計、失敗を表示する領域です。
	pub(super) status: HWND,
	/// 選択項目の絶対パスをコピーできる読み取り専用欄です。
	pub(super) location: HWND,
	/// 左の一覧の件数付き見出しです。
	pub(super) matches: HWND,
	/// 右の一覧の件数付き見出しです。
	pub(super) largest: HWND,
	/// 入力欄のラベルです。
	prompt: HWND,
	/// 閉じるボタンです。
	close: HWND,
}

//------------------------------------------------------------------------------
/**
 * 主画面 `ui` のモニター内に、対象 `root` とバージョンを示す非表示の検索画面を作成します。
 *
 * # Returns
 *
 * 主画面と独立して前後を切り替えられるウィンドウです。呼び出し元が初期化失敗時に破棄します。
 *
 * # Errors
 *
 * クラス登録、表示位置の取得、ウィンドウ作成に失敗した場合は主画面を維持します。
 */
//------------------------------------------------------------------------------
pub(super) fn window(ui: &Screen, root: &Path) -> io::Result<HWND> {
	let owner = ui.frame.handle;
	// SAFETY: プロセスのモジュールとシステム所有のカーソル、ブラシを借用する。
	let class = unsafe {
		wm::WNDCLASSW {
			lpfnWndProc: Some(procedure),
			hInstance: GetModuleHandleW(null()),
			hCursor: wm::LoadCursorW(null_mut(), wm::IDC_ARROW),
			hbrBackground: gdi::GetSysColorBrush(gdi::COLOR_BTNFACE),
			lpszClassName: w!("HayateFiler.Search"),
			..Default::default()
		}
	};
	// SAFETY: クラス名とコールバックはプロセスの終了まで有効。再表示時は同じ登録を使う。
	if unsafe { wm::RegisterClassW(&class) } == 0 {
		let error = io::Error::last_os_error();
		// 初回の登録失敗を既存の登録と取り違えない。
		if error.raw_os_error() != Some(ERROR_CLASS_ALREADY_EXISTS as i32) {
			return Err(error);
		}
	}
	let mut parent = RECT::default();
	let mut monitor = gdi::MONITORINFO {
		cbSize: size_of::<gdi::MONITORINFO>() as u32,
		..Default::default()
	};
	// SAFETY: 有効な親と初期化済みの出力構造体を同期照会中だけ貸す。
	unsafe {
		check(wm::GetWindowRect(owner, &mut parent))?;
		let display = gdi::MonitorFromWindow(owner, gdi::MONITOR_DEFAULTTONEAREST);
		check(gdi::GetMonitorInfoW(display, &mut monitor))?;
	}
	let area = monitor.rcWork;
	let unit = ui.frame.px.max(12);
	let width = (86 * unit).min(area.right - area.left);
	let height = (47 * unit).min(area.bottom - area.top);
	let x = parent.left + (parent.right - parent.left - width) / 2;
	let y = parent.top + (parent.bottom - parent.top - height) / 2;
	let title = wide(&format!(
		"{} — {} — {}",
		ui.layout.language.labels().search_title,
		crate::TITLE,
		root.display()
	));
	// SAFETY: 所有者と同じ UI スレッドで作成し、文字列は返却まで有効。状態ポインターは渡さない。
	let handle = unsafe {
		wm::CreateWindowExW(
			0,
			class.lpszClassName,
			title.as_ptr(),
			wm::WS_OVERLAPPEDWINDOW | wm::WS_CLIPCHILDREN,
			x.clamp(area.left, area.right - width),
			y.clamp(area.top, area.bottom - height),
			width,
			height,
			null_mut(),
			null_mut(),
			class.hInstance,
			null(),
		)
	};
	check(i32::from(!handle.is_null()))?;
	// タイトル用のアイコンが読み込み済みなら、主画面の所有物を検索画面の寿命中だけ借りる。
	if let Some(icons) = &ui.icons {
		// SAFETY: 所有ウィンドウの破棄は主画面とそのアイコンの解放より先に完了する。
		unsafe {
			wm::SendMessageW(
				handle,
				wm::WM_SETICON,
				wm::ICON_SMALL as usize,
				icons.title() as isize,
			)
		};
	}
	Ok(handle)
}

//------------------------------------------------------------------------------
/**
 * `ui` と同じスレッドの `window` に子を作り、未選択時の表示に `root` を使います。
 * 主画面の翻訳とフォントを使い、表示前に検索専用のフォントへ切り替えます。
 * 失敗時は呼び出し元が親と一緒に作成済みの子を回収します。
 */
//------------------------------------------------------------------------------
pub(super) fn create(ui: &Screen, window: HWND, root: &Path) -> io::Result<Controls> {
	let t = ui.layout.language.labels();
	let child =
		|class, label: &str, style, id| frame::child_of(&ui.frame, window, class, label, style, id);
	let label = |text: &str, id| {
		child(
			w!("STATIC"),
			text,
			SS_NOPREFIX | SS_CENTERIMAGE | SS_ENDELLIPSIS,
			id,
		)
	};
	let edit = wm::WS_BORDER | wm::WS_TABSTOP | wm::ES_AUTOHSCROLL as u32;
	let list = |id| {
		child(
			cc::WC_LISTVIEWW,
			"",
			wm::WS_BORDER
				| wm::WS_TABSTOP
				| cc::LVS_REPORT
				| cc::LVS_SINGLESEL
				| cc::LVS_OWNERDATA
				| cc::LVS_NOSORTHEADER
				| cc::LVS_SHAREIMAGELISTS,
			id,
		)
	};
	let tabs = child(
		cc::WC_TABCONTROLW,
		"",
		wm::WS_TABSTOP | wm::WS_CLIPSIBLINGS,
		super::TABS,
	)?;
	for (index, name) in [t.dup_analysis_tab, t.dup_title].into_iter().enumerate() {
		let mut label = wide(name);
		let item = cc::TCITEMW {
			mask: cc::TCIF_TEXT,
			pszText: label.as_mut_ptr(),
			..Default::default()
		};
		// SAFETY: 同期挿入が終わるまでタブの文字列と項目構造体を保持する。
		check(i32::from(
			unsafe { wm::SendMessageW(tabs, cc::TCM_INSERTITEMW, index, &raw const item as isize) }
				>= 0,
		))?;
	}
	let fields = Controls {
		tabs,
		prompt: label(t.search_word, PROMPT)?,
		query: child(w!("EDIT"), "", edit, QUERY)?,
		matches: label(t.search_results, MATCH_HEADING)?,
		left: list(LEFT)?,
		largest: label(t.search_largest, SIZE_HEADING)?,
		right: list(RIGHT)?,
		location: child(
			w!("EDIT"),
			&root.to_string_lossy(),
			edit | wm::ES_READONLY as u32,
			LOCATION,
		)?,
		status: label(t.search_scanning, STATUS)?,
		close: child(w!("BUTTON"), t.search_close, wm::WS_TABSTOP, CLOSE)?,
	};
	// SAFETY: ツリーの共用画像番号は関連付けアイコンへの切替後も変わらない。所有権は主画面に残す。
	let images =
		unsafe { wm::SendMessageW(ui.tree, cc::TVM_GETIMAGELIST, cc::TVSIL_NORMAL as usize, 0) };
	// どちらの一覧でもパス、ファイル数、容量を同じ位置で比較できるようにする。
	for list in [fields.left, fields.right] {
		columns(list, t, ui.frame.px.max(12), images)?;
	}
	arrange(window, &fields, ui.frame.px)?;
	Ok(fields)
}

//------------------------------------------------------------------------------
/**
 * 作成直後の仮想一覧 `list` に翻訳 `t` と文字高 `unit` に応じた列を設定します。
 * `images` は借用画像リストで、未取得の 0 も許容します。列作成失敗時には以降の作成を中止します。
 */
//------------------------------------------------------------------------------
fn columns(list: HWND, t: &Labels, unit: i32, images: isize) -> io::Result<()> {
	let styles = cc::LVS_EX_FULLROWSELECT | cc::LVS_EX_DOUBLEBUFFER | cc::LVS_EX_LABELTIP;
	// SAFETY: 同じ UI スレッドで共有スタイルの一覧に数値と主画面所有の画像リストだけを渡す。
	unsafe {
		wm::SendMessageW(
			list,
			cc::LVM_SETEXTENDEDLISTVIEWSTYLE,
			styles as usize,
			styles as isize,
		);
		wm::SendMessageW(list, cc::LVM_SETIMAGELIST, cc::LVSIL_SMALL as usize, images);
	}
	// 仮想一覧の表示通知と同じ列順で、数値は右端を揃える。
	for (index, (text, width, format)) in [
		(t.search_path, 12, cc::LVCFMT_LEFT),
		(t.search_files, 7, cc::LVCFMT_RIGHT),
		(t.size, 8, cc::LVCFMT_RIGHT),
	]
	.into_iter()
	.enumerate()
	{
		let mut name = wide(text);
		let column = cc::LVCOLUMNW {
			mask: cc::LVCF_TEXT | cc::LVCF_FMT | cc::LVCF_WIDTH,
			pszText: name.as_mut_ptr(),
			fmt: format,
			cx: width * unit,
			..Default::default()
		};
		// SAFETY: 列名は NUL 終端し、列の情報とともに同期的な複製が完了するまで保持する。
		if unsafe {
			wm::SendMessageW(
				list,
				cc::LVM_INSERTCOLUMNW,
				index,
				&raw const column as isize,
			)
		} < 0
		{
			return Err(io::Error::other(t.dup_search_columns_error));
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * すべての `fields` に専用の `font` を設定します。呼び出し元が子の破棄後までフォントを所有します。
 */
//------------------------------------------------------------------------------
pub(super) fn set_font(fields: &Controls, font: HFONT) {
	// 子とリストビュー内部の見出し、長いパス用のヒントにも同じフォントを使う。
	for handle in [
		fields.tabs,
		fields.query,
		fields.prompt,
		fields.left,
		fields.right,
		fields.matches,
		fields.largest,
		fields.status,
		fields.location,
		fields.close,
	] {
		// SAFETY: すべて同じ UI スレッドで作成済みの子で、初回描画まで再描画を保留できる。
		unsafe { wm::SendMessageW(handle, wm::WM_SETFONT, font as usize, 0) };
	}
	// 両一覧で OS が作成した内部コントロールだけを対象にする。
	for list in [fields.left, fields.right] {
		// 各メッセージは作成されていない場合に NULL を返す。
		for request in [cc::LVM_GETHEADER, cc::LVM_GETTOOLTIPS] {
			// SAFETY: 生成済みの子ハンドルだけを数値で取得し、破棄は一覧に任せる。
			let target = unsafe { wm::SendMessageW(list, request, 0, 0) } as HWND;
			// ヒント未作成の環境でも一覧本体は利用できる。
			if !target.is_null() {
				// SAFETY: この一覧の内部コントロールは検索ウィンドウより先に破棄される。
				unsafe { wm::SendMessageW(target, wm::WM_SETFONT, font as usize, 0) };
			}
		}
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで `window` の現在の大きさと文字高 `px` に合わせて `fields` を再配置します。
 * 失敗時は配置済みの位置を残します。列の幅を変えても件数とサイズの列幅は維持します。
 */
//------------------------------------------------------------------------------
pub(super) fn arrange(window: HWND, fields: &Controls, px: i32) -> io::Result<()> {
	let mut bounds = RECT::default();
	// SAFETY: 作成済みのウィンドウに対し、同期呼び出し中の出力矩形を貸す。
	check(unsafe { wm::GetClientRect(window, &mut bounds) })?;
	let unit = px.max(12);
	let gap = unit * 3 / 4;
	let width = bounds.right - gap * 2;
	let half = (width - gap) / 2;
	let edit = px + 6;
	let label = 7 * unit;
	let bar = tab_height(px);
	place(fields.tabs, gap, gap / 2, width, bar - gap / 2)?;
	let input = bar + gap;
	let header = input + edit + gap / 2;
	let top = header + unit * 2;
	let button = 7 * unit;
	let bottom = bounds.bottom - gap - (unit + 14);
	let path = bottom - gap - edit;
	place(fields.prompt, gap, input, label, edit)?;
	place(fields.query, gap + label, input, width - label, edit)?;
	place(fields.location, gap, path, width, edit)?;
	place(fields.status, gap, bottom, width - gap - button, unit + 14)?;
	place(
		fields.close,
		gap + width - button,
		bottom,
		button,
		unit + 14,
	)?;
	// 左右の欄を均等にし、端数は右側の余白で吸収する。
	for (x, heading, list) in [
		(gap, fields.matches, fields.left),
		(gap * 2 + half, fields.largest, fields.right),
	] {
		place(heading, x, header, half, top - header)?;
		place(list, x, top, half, path - gap - top)?;
		// SAFETY: 幅を変更する前に、存在する数値列とシステムのスクロールバーの幅を照会する。
		let fixed = unsafe {
			wm::GetSystemMetrics(wm::SM_CXVSCROLL)
				+ 2 * wm::GetSystemMetrics(wm::SM_CXEDGE)
				+ wm::SendMessageW(list, cc::LVM_GETCOLUMNWIDTH, 1, 0) as i32
				+ wm::SendMessageW(list, cc::LVM_GETCOLUMNWIDTH, 2, 0) as i32
		};
		let column = (half - fixed).max(9 * unit);
		check(
			// SAFETY: 所有する一覧のパス列に対し、列番号と幅の数値だけを送る。
			unsafe { wm::SendMessageW(list, cc::LVM_SETCOLUMNWIDTH, 0, column as isize) } as i32,
		)?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 文字高に合わせ、検索方式のタブと下のページとの境界位置を返します。 */
//------------------------------------------------------------------------------
pub(super) fn tab_height(px: i32) -> i32 {
	px.max(12) * 2 + 8
}

//------------------------------------------------------------------------------
/** UI スレッドで容量分析の子だけを一括で表示・非表示にします。選択や入力は保持します。 */
//------------------------------------------------------------------------------
pub(super) fn visible(fields: &Controls, show: bool) {
	for child in [
		fields.query,
		fields.prompt,
		fields.left,
		fields.right,
		fields.matches,
		fields.largest,
		fields.status,
		fields.location,
		fields.close,
	] {
		// SAFETY: 検索画面に所有される生存中の子だけを操作する。
		unsafe { wm::ShowWindow(child, if show { wm::SW_SHOWNA } else { wm::SW_HIDE }) };
	}
}

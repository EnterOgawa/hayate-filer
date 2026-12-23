//------------------------------------------------------------------------------
/*!
 * - ファイル: controls.rs
 * - 概要: FTP 転送画面とサイトマネージャーのコントロールを配置します。
 * - バージョン: 01.12.01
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

mod layout;

pub(super) use layout::arrange;

use std::io;

use windows_sys::{
	Win32::{
		Foundation::HWND,
		Graphics::Gdi as gdi,
		System::SystemServices::{SS_CENTERIMAGE, SS_NOPREFIX},
		UI::{Controls as cc, WindowsAndMessaging as wm},
	},
	core::w,
};

use super::super::{Screen, frame, frame::check, view::place, wide};
use crate::language::Labels;

/// 標準の閉じるボタンの番号です。
pub(super) const CLOSE: usize = 2;
/// 接続先ホスト欄の番号です。
pub(super) const HOST: usize = 1701;
/// 接続先ポート欄の番号です。
pub(super) const PORT: usize = 1702;
/// ユーザー欄の番号です。
pub(super) const USER: usize = 1703;
/// パスワード欄の番号です。
pub(super) const PASSWORD: usize = 1704;
/// 接続ボタンの番号です。
pub(super) const CONNECT: usize = 1705;
/// ローカル一覧の番号です。
pub(super) const LOCAL: usize = 1710;
/// リモート一覧の番号です。
pub(super) const REMOTE: usize = 1711;
/// 送信メニューの番号です。
pub(super) const UPLOAD: usize = 1712;
/// 受信メニューの番号です。
pub(super) const DOWNLOAD: usize = 1713;
/// 状態表示欄の番号です。
pub(super) const STATUS: usize = 1714;
/// リモートの親フォルダーへ移動する操作の番号です。
pub(super) const UP: usize = 1715;
/// 両一覧を再読み込みする操作の番号です。
pub(super) const REFRESH: usize = 1716;
/// ローカルパス表示欄の番号です。
pub(super) const LOCAL_PATH: usize = 1717;
/// リモートパス表示欄の番号です。
pub(super) const REMOTE_PATH: usize = 1718;
/// 処理のキャンセルボタンの番号です。
pub(super) const CANCEL: usize = 1719;
/// 転送進捗バーの番号です。
pub(super) const PROGRESS: usize = 1720;

/// 登録ホストの選択欄です。
pub(super) const SITES: usize = 1721;
/// 登録名を編集します。
pub(super) const SITE_NAME: usize = 1722;
/// 登録削除を要求します。
pub(super) const DELETE_SITE: usize = 1724;
/// FTP・FTPS・SFTP を選びます。
pub(super) const SECURITY: usize = 1725;
/// 選択した方式の説明です。
pub(super) const WARNING: usize = 1726;

/// サイト管理を開きます。
pub(super) const MANAGER: usize = 1727;
/// 登録順の一覧です。
pub(super) const SITE_LIST: usize = 1728;
/// 空の接続先を編集します。
pub(super) const NEW_SITE: usize = 1729;
/// 選択中の登録を複製します。
pub(super) const DUPLICATE: usize = 1730;
/// 転送操作へ戻ります。
pub(super) const BACK: usize = 1731;
/// 秘密鍵は参照先だけを保持します。
pub(super) const KEY_FILE: usize = 1732;
/// 鍵の選択操作です。
pub(super) const BROWSE: usize = 1733;
/// 利用者が照合したホスト鍵です。
pub(super) const PIN: usize = 1734;
/// 今回受け取ったホスト鍵です。
pub(super) const PRESENTED: usize = 1735;
/// 開始フォルダの入力欄です。
pub(super) const INITIAL: usize = 1736;
/// サイト設定を読み込みます。
pub(super) const IMPORT: usize = 1737;
/// サイト設定を書き出します。
pub(super) const EXPORT: usize = 1738;
/// 指紋を確認した後にのみ押せる接続ボタンです。
pub(super) const TRUST: usize = 1739;
/// パスワードを保存するか選びます。
pub(super) const REMEMBER: usize = 1740;
/// 管理画面だけに置く本人確認ボタンです。
pub(super) const REVEAL: usize = 1741;
/// 通信に使用しない一時表示専用の読み取り欄です。
pub(super) const PREVIEW: usize = 1742;
/// 未着手の転送だけを並べます。
pub(super) const WAITING: usize = 1743;
/// 画面で選択した待機項目を取り消します。
pub(super) const REMOVE_WAITING: usize = 1744;
/// 入力欄に対応するラベル番号の差です。
pub(super) const LABEL: usize = 100;

const EDIT: u32 = wm::WS_BORDER | wm::WS_TABSTOP | wm::ES_AUTOHSCROLL as u32;

//------------------------------------------------------------------------------
/**
 * 主画面と同じ UI スレッドで、共通テーマとフォントを使う FTP 画面を作成します。
 *
 * # Arguments
 * - `ui`: 親ウィンドウと表示言語を取得するために呼び出し中だけ借用します。
 *
 * # Returns
 * 接続情報と両側の一覧を初期状態にした、非表示の画面を返します。子は画面が所有します。
 *
 * # Errors
 * 画面・部品・列の作成または配置に失敗した場合は、作成済みの子を画面と一緒に破棄します。
 */
//------------------------------------------------------------------------------
pub(super) fn create(ui: &Screen) -> io::Result<frame::Frame> {
	let t = ui.layout.language.labels();
	let (frame, width, height) = popup(&ui.frame, "HayateFiler.Ftp", t.ftp_title)?;
	// 主画面のアイコンを取得できている場合だけ、共通のタイトルアイコンを設定する。
	if let Some(icons) = &ui.icons {
		// SAFETY: 主画面が保持するアイコンは FTP 画面とすべての子の破棄まで有効。
		unsafe {
			wm::SendMessageW(
				frame.handle,
				wm::WM_SETICON,
				wm::ICON_SMALL as usize,
				icons.title() as isize,
			);
		}
	}
	let label = |text: &str, id| caption(&frame, text, id);
	let button = |text: &str, id| frame::child(&frame, w!("BUTTON"), text, wm::WS_TABSTOP, id);
	// 作成順が Tab の移動順になる。サイズ変更では作成済みの子をそのまま移動する。
	combo(&frame, SITES)?;
	security(&frame, t)?;
	label(t.ftp_sites, SITES + LABEL)?;
	label(t.ftp_security, SECURITY + LABEL)?;
	button(t.ftp_manager, MANAGER)?;
	label(t.ftp_host, HOST + LABEL)?;
	let host = frame::child(
		&frame,
		w!("COMBOBOX"),
		"",
		wm::WS_TABSTOP | wm::WS_VSCROLL | (wm::CBS_DROPDOWN | wm::CBS_AUTOHSCROLL) as u32,
		HOST,
	)?;
	// 標準コンボが決める折り畳み時の高さを、初回配置の前に確定させる。
	let unit = frame.px.max(12);
	place(host, 0, 0, 12 * unit, 16 * unit)?;
	// 標準の単一行入力欄は初回だけ初期値を設定する。
	for (title, id, initial, style) in [
		(t.ftp_port, PORT, "21", EDIT | wm::ES_NUMBER as u32),
		(t.ftp_user, USER, "", EDIT),
		(t.ftp_password, PASSWORD, "", EDIT | wm::ES_PASSWORD as u32),
	] {
		label(title, id + LABEL)?;
		field(&frame, id, initial, style)?;
	}
	button(t.ftp_connect, CONNECT)?;
	// 選択したサイトの詳細を転送画面に保持し、接続と管理画面への復元に使う。
	for id in [SITE_NAME, KEY_FILE, PIN, INITIAL, PRESENTED] {
		let edit = frame::child(&frame, w!("EDIT"), "", wm::ES_AUTOHSCROLL as u32, id)?;
		// SAFETY: まだ表示していない親の子を、所有スレッドで非表示にする。
		unsafe {
			wm::ShowWindow(edit, wm::SW_HIDE);
		}
	}
	remember(&frame, t)?;
	frame::child(&frame, w!("STATIC"), t.ftp_protected, SS_NOPREFIX, WARNING)?;
	// 両側の一覧と列を一度だけ作成し、再配置では仮想一覧の選択と行数を保つ。
	for (title, id, path) in [
		(t.ftp_local, LOCAL, LOCAL_PATH),
		(t.ftp_remote, REMOTE, REMOTE_PATH),
	] {
		label(title, id + LABEL)?;
		frame::child(&frame, w!("EDIT"), "", EDIT | wm::ES_READONLY as u32, path)?;
		list(&frame, t, id)?;
	}
	frame::child(
		&frame,
		w!("LISTBOX"),
		"",
		wm::WS_BORDER | wm::WS_TABSTOP | wm::WS_VSCROLL | wm::LBS_NOINTEGRALHEIGHT as u32,
		WAITING,
	)?;
	label(t.ftp_waiting, WAITING + LABEL)?;
	button(t.ftp_remove_waiting, REMOVE_WAITING)?;
	frame::child(&frame, cc::PROGRESS_CLASSW, "", cc::PBS_SMOOTH, PROGRESS)?;
	button(t.ftp_cancel, CANCEL)?;
	button(t.search_close, CLOSE)?;
	label("", STATUS)?;
	layout::install(&frame, width, height)?;
	Ok(frame)
}

//------------------------------------------------------------------------------
/**
 * 登録一覧と編集欄を持つ非表示のサイトマネージャーを作ります。
 * `owner` は一緒に表示する転送画面、`t` は作成時の表示言語です。
 * 所有者と同じ UI スレッドで使用し、所有者より先に破棄します。
 * 作成または配置に失敗した場合は、作成済みの部品を画面と一緒に破棄します。
 */
//------------------------------------------------------------------------------
pub(super) fn create_manager(owner: &frame::Frame, t: &'static Labels) -> io::Result<frame::Frame> {
	let (frame, width, height) = popup(owner, "HayateFiler.SiteManager", t.ftp_manager)?;
	// SAFETY: 転送画面が借用しているアイコンはこの画面の破棄まで有効。
	unsafe {
		let icon = wm::SendMessageW(owner.handle, wm::WM_GETICON, wm::ICON_SMALL as usize, 0);
		wm::SendMessageW(frame.handle, wm::WM_SETICON, wm::ICON_SMALL as usize, icon);
	}
	let unit = frame.px.max(12);
	let pad = unit / 2;
	let inner = width - 2 * pad;
	let left = inner / 3;
	let x = left + 3 * pad;
	let right = inner - left - 2 * pad;
	let bottom = height - 5 * unit;
	let step = ((bottom - 6 * unit) / 11).min(4 * unit);
	let row = (2 * unit).min(step);
	let button = |text: &str, id| frame::child(&frame, w!("BUTTON"), text, wm::WS_TABSTOP, id);
	let sites_caption = caption(&frame, t.ftp_sites, SITES + LABEL)?;
	place(sites_caption, pad, pad, left, row)?;
	let sites = frame::child(
		&frame,
		w!("LISTBOX"),
		"",
		wm::WS_BORDER
			| wm::WS_TABSTOP
			| wm::WS_VSCROLL
			| wm::LBS_NOTIFY as u32
			| wm::LBS_NOINTEGRALHEIGHT as u32,
		SITE_LIST,
	)?;
	place(sites, pad, pad + row, left, bottom - 3 * row - 3 * pad)?;
	let action_width = (left - 2 * pad) / 3;
	// 一覧の直下に、登録を増減する操作をまとめる。
	for (i, (id, text)) in [
		(NEW_SITE, t.ftp_new),
		(DUPLICATE, t.ftp_duplicate),
		(DELETE_SITE, t.ftp_delete),
	]
	.into_iter()
	.enumerate()
	{
		place(
			button(text, id)?,
			pad + i as i32 * (action_width + pad),
			bottom - 2 * row - pad,
			action_width,
			row,
		)?;
	}
	let half = (left - pad) / 2;
	place(button(t.ftp_import, IMPORT)?, pad, bottom - row, half, row)?;
	place(
		button(t.ftp_export, EXPORT)?,
		2 * pad + half,
		bottom - row,
		half,
		row,
	)?;

	let label_width = (11 * unit).min(right / 3);
	let mut y = pad;
	// 右側に登録内容を入力順で配置し、保存の選択はパスワード欄の直下に置く。
	for (id, text, initial, style) in [
		(SITE_NAME, t.ftp_name, "", EDIT),
		(HOST, t.ftp_host, "", EDIT),
		(PORT, t.ftp_port, "21", EDIT | wm::ES_NUMBER as u32),
		(SECURITY, t.ftp_security, "", 0),
		(USER, t.ftp_user, "", EDIT),
		(KEY_FILE, t.ftp_key, "", EDIT),
		(PASSWORD, t.ftp_password, "", EDIT | wm::ES_PASSWORD as u32),
		(PIN, t.ftp_pin, "", EDIT),
		(PRESENTED, t.ftp_actual, "", EDIT | wm::ES_READONLY as u32),
		(INITIAL, t.ftp_start, "", EDIT),
	] {
		place(caption(&frame, text, id + LABEL)?, x, y, label_width, row)?;
		let mut edit_width = right - label_width;
		// 秘密鍵の参照と本人確認を右端に揃える。
		if matches!(id, KEY_FILE | PASSWORD) {
			let browse = (7 * unit).min(edit_width / 3);
			edit_width -= browse + pad;
			place(
				// ファイル選択ボタンは鍵ファイルの入力欄だけに添える。
				if id == KEY_FILE {
					button(t.ftp_browse, BROWSE)?
				} else {
					button(t.ftp_reveal, REVEAL)?
				},
				x + right - browse,
				y,
				browse,
				row,
			)?;
		}
		// 方式だけは選択式とし、選択肢の展開分も高さに含める。
		if id == SECURITY {
			place(
				security(&frame, t)?,
				x + label_width,
				y,
				edit_width,
				8 * unit,
			)?;
		} else {
			place_edit(
				&frame,
				field(&frame, id, initial, style)?,
				x + label_width,
				y,
				edit_width,
				row,
			)?;
		}
		// 保存情報を確認する専用欄を作り、通信に使う入力値と分ける。
		if id == PASSWORD {
			let preview = field(
				&frame,
				PREVIEW,
				"",
				wm::WS_BORDER | wm::ES_READONLY as u32 | wm::ES_AUTOHSCROLL as u32,
			)?;
			place_edit(&frame, preview, x + label_width, y, edit_width, row)?;
			// SAFETY: 本人確認の完了までは空の専用欄を非表示にします。
			unsafe {
				wm::ShowWindow(preview, wm::SW_HIDE);
			}
		}
		y += step;
		// パスワードと対応する行にチェックボックスを追加する。
		if id == PASSWORD {
			place(remember(&frame, t)?, x + label_width, y, edit_width, row)?;
			y += step;
		}
	}
	let trust_width = (13 * unit).min(right / 3);
	place(
		button(t.ftp_trust, TRUST)?,
		x + right - trust_width,
		y,
		trust_width,
		row,
	)?;
	let warning = frame::child(&frame, w!("STATIC"), t.ftp_protected, SS_NOPREFIX, WARNING)?;
	place(
		warning,
		x,
		y,
		right - trust_width - pad,
		(bottom - row - y - pad).max(unit),
	)?;
	let action_width = (right - pad) / 2;
	// 接続と画面を閉じる操作を編集欄の直下に揃える。
	for (i, (id, text)) in [(CONNECT, t.ftp_connect), (BACK, t.ftp_back)]
		.into_iter()
		.enumerate()
	{
		place(
			button(text, id)?,
			x + i as i32 * (action_width + pad),
			bottom - row,
			action_width,
			row,
		)?;
	}
	place(
		caption(&frame, t.ftp_hint, STATUS)?,
		pad,
		height - 2 * unit - pad,
		inner,
		row,
	)?;
	Ok(frame)
}

//------------------------------------------------------------------------------
/**
 * `owner` の作業領域に収まる `name` クラスの非表示画面と、クライアントの幅・高さを返します。
 * `title` には本体名とバージョンを付けます。呼び出しは所有者と同じ UI スレッドに限ります。
 * 画面の生成に失敗した場合は、取得済みの資源を解放します。
 */
//------------------------------------------------------------------------------
fn popup(owner: &frame::Frame, name: &str, title: &str) -> io::Result<(frame::Frame, i32, i32)> {
	let unit = owner.px.max(12);
	let title = format!("{title} — {}", crate::TITLE);
	let mut monitor = gdi::MONITORINFO {
		cbSize: size_of::<gdi::MONITORINFO>() as u32,
		..Default::default()
	};
	// SAFETY: 所有者のモニター情報を、同期呼び出し中だけ有効な構造体へ取得する。
	unsafe {
		let display = gdi::MonitorFromWindow(owner.handle, gdi::MONITOR_DEFAULTTONEAREST);
		check(gdi::GetMonitorInfoW(display, &mut monitor))?;
	}
	let work = monitor.rcWork;
	let width = (82 * unit).min((work.right - work.left - 2 * unit).max(1));
	let height = (48 * unit).min((work.bottom - work.top - 4 * unit).max(1));
	let frame = frame::popup(owner, name, &title, width, height)?;
	Ok((frame, width, height))
}

//------------------------------------------------------------------------------
/** `frame` が所有する表示用ラベルを `text` と `id` で作ります。作成失敗は呼び出し元に返します。 */
//------------------------------------------------------------------------------
fn caption(frame: &frame::Frame, text: &str, id: usize) -> io::Result<HWND> {
	frame::child(frame, w!("STATIC"), text, SS_CENTERIMAGE | SS_NOPREFIX, id)
}

//------------------------------------------------------------------------------
/** `frame` が所有する選択専用コンボを `id` で作ります。作成失敗は呼び出し元に返します。 */
//------------------------------------------------------------------------------
fn combo(frame: &frame::Frame, id: usize) -> io::Result<HWND> {
	frame::child(
		frame,
		w!("COMBOBOX"),
		"",
		wm::WS_TABSTOP | wm::WS_VSCROLL | wm::CBS_DROPDOWNLIST as u32,
		id,
	)
}

//------------------------------------------------------------------------------
/** `frame` が所有する接続方式の選択欄を作り、初期値を明示的 FTPS にします。失敗時は作成済みの子を親に残します。 */
//------------------------------------------------------------------------------
fn security(frame: &frame::Frame, t: &Labels) -> io::Result<HWND> {
	let secure = combo(frame, SECURITY)?;
	// SAFETY: 同じ UI スレッドの非所有描画コンボへ、文字列を同期呼び出し中だけ貸す。
	unsafe {
		// 登録情報の方式番号に対応する順に選択肢を追加する。
		for mode in [t.ftp_tls, t.ftp_none, "SFTP (SSH)", t.ftp_prefer] {
			check(i32::from(
				wm::SendMessageW(secure, wm::CB_ADDSTRING, 0, wide(mode).as_ptr() as isize) >= 0,
			))?;
		}
		check(i32::from(
			wm::SendMessageW(secure, wm::CB_SETCURSEL, 0, 0) == 0,
		))?;
	}
	Ok(secure)
}

//------------------------------------------------------------------------------
/** UI スレッドで単一行の編集欄を指定行の中央に配置します。移動の失敗は呼び出し元へ返します。 */
//------------------------------------------------------------------------------
fn place_edit(
	frame: &frame::Frame,
	edit: HWND,
	x: i32,
	y: i32,
	width: i32,
	row: i32,
) -> io::Result<()> {
	// 標準 EDIT は上端から描画するため、作業セット名と同じく文字高に枠と余白の分だけ加える。
	let height = (frame.px + 5).min(row);
	place(edit, x, y + (row - height) / 2, width, height)
}

//------------------------------------------------------------------------------
/** `frame` が所有する `id` の入力欄に `initial` と `style` を設定します。作成失敗は呼び出し元に返します。 */
//------------------------------------------------------------------------------
fn field(frame: &frame::Frame, id: usize, initial: &str, style: u32) -> io::Result<HWND> {
	let edit = frame::child(frame, w!("EDIT"), initial, style, id)?;
	// 数値としての範囲は接続時に検証し、入力欄ではポートの桁数だけを制限する。
	if id == PORT {
		// SAFETY: UI スレッド所有の編集欄に上限の文字数を値で渡す。
		unsafe { wm::SendMessageW(edit, cc::EM_SETLIMITTEXT, 5, 0) };
	}
	Ok(edit)
}

//------------------------------------------------------------------------------
/** `frame` が所有するパスワード保存欄をチェック済みで作ります。作成失敗は呼び出し元に返します。 */
//------------------------------------------------------------------------------
fn remember(frame: &frame::Frame, t: &Labels) -> io::Result<HWND> {
	let control = frame::child(
		frame,
		w!("BUTTON"),
		t.ftp_remember,
		wm::WS_TABSTOP | wm::BS_AUTOCHECKBOX as u32,
		REMEMBER,
	)?;
	// SAFETY: UI スレッド所有の標準チェックボックスに初期状態を値で渡す。
	unsafe { wm::SendMessageW(control, wm::BM_SETCHECK, cc::BST_CHECKED as usize, 0) };
	Ok(control)
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで frame に id の仮想一覧と t の列見出しを追加し、列幅は配置時に決めます。
 * リモート側だけ種別と権限を含みます。失敗時は作成済みの部品を frame に残します。
 */
//------------------------------------------------------------------------------
fn list(frame: &frame::Frame, t: &Labels, id: usize) -> io::Result<()> {
	let hwnd = frame::child(
		frame,
		cc::WC_LISTVIEWW,
		"",
		wm::WS_BORDER
			| wm::WS_TABSTOP
			| cc::LVS_REPORT
			| cc::LVS_OWNERDATA
			| cc::LVS_SHAREIMAGELISTS
			| cc::LVS_NOSORTHEADER
			| cc::LVS_SHOWSELALWAYS,
		id,
	)?;
	let styles = cc::LVS_EX_FULLROWSELECT | cc::LVS_EX_DOUBLEBUFFER | cc::LVS_EX_LABELTIP;
	// SAFETY: 同一スレッドの一覧へ整数のスタイルと同期呼び出し中だけ有効な列定義を渡す。
	unsafe {
		wm::SendMessageW(
			hwnd,
			cc::LVM_SETEXTENDEDLISTVIEWSTYLE,
			styles as usize,
			styles as isize,
		);
		let remote = id == REMOTE;
		// サイズの列は左右ともに右揃えとし、列の順序は表示通知の番号に合わせる。
		for (index, (caption, fmt)) in [
			(t.name, cc::LVCFMT_LEFT),
			(t.size, cc::LVCFMT_RIGHT),
			(t.kind, cc::LVCFMT_LEFT),
			(t.ftp_permissions, cc::LVCFMT_LEFT),
		]
		.into_iter()
		// 種類と権限の列はサーバー一覧に限って作成する。
		.take(if remote { 4 } else { 2 })
		.enumerate()
		{
			let mut text = wide(caption);
			let column = cc::LVCOLUMNW {
				mask: cc::LVCF_FMT | cc::LVCF_TEXT,
				fmt,
				pszText: text.as_mut_ptr(),
				..Default::default()
			};
			check(i32::from(
				wm::SendMessageW(
					hwnd,
					cc::LVM_INSERTCOLUMNW,
					index,
					&raw const column as isize,
				) >= 0,
			))?;
		}
	}
	Ok(())
}

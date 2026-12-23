//------------------------------------------------------------------------------
/*!
 * - ファイル: layout.rs
 * - 概要: FTP／SFTP 転送画面のサイズ変更中に、接続欄、両一覧、待機項目と進捗を再配置します。
 * - バージョン: 01.00.01
 * - 作成日: 2026/12/19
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

use std::{io, ptr::null_mut};

use windows_sys::Win32::{
	Foundation::{HWND, RECT},
	UI::{Controls as cc, Shell, WindowsAndMessaging as wm},
};

use super::{
	CANCEL, CLOSE, CONNECT, HOST, LABEL, LOCAL, LOCAL_PATH, MANAGER, PASSWORD, PORT, PROGRESS,
	REMEMBER, REMOTE, REMOTE_PATH, REMOVE_WAITING, SECURITY, SITES, STATUS, USER, WAITING, WARNING,
	check, frame,
};

// 接続欄を二段にしたときも、一覧見出しと複数行のファイル名を残せるクライアント寸法。
const MIN_WIDTH: i32 = 48;
const MIN_HEIGHT: i32 = 36;

/// 転送画面の子一つの位置と寸法です。単位はクライアント領域のピクセルです。
#[derive(Clone, Copy)]
struct Placement {
	/// 作成時のコントロール番号です。
	id: usize,
	/// 左端です。
	x: i32,
	/// 上端です。
	y: i32,
	/// 左右の枠を含む幅です。
	width: i32,
	/// コンボでは候補の高さも含みます。
	height: i32,
}

//------------------------------------------------------------------------------
/**
 * 幅 width、高さ height の転送画面で、表示する子の配置を返します。
 * px は文字高、host_height は候補を閉じたホスト欄の実測高です。いずれもピクセル単位です。
 */
//------------------------------------------------------------------------------
fn positions(width: i32, height: i32, px: i32, host_height: i32) -> [Placement; 29] {
	let unit = px.max(12);
	let pad = unit / 2;
	let inner = width - 2 * pad;
	let row = 2 * unit;
	let area = |id, x, y, width, height| Placement {
		id,
		x,
		y,
		width,
		height,
	};
	let edit_height = (px + 5).min(row);
	let edit = |id, x, y, width| area(id, x, y + (row - edit_height) / 2, width, edit_height);

	let mode = (16 * unit).min(inner / 3);
	let sites = inner - 2 * mode - 2 * pad;
	let mode_x = sites + 2 * pad;
	let host_y = pad + 4 * unit;
	let port = 6 * unit;
	let connect = 9 * unit;
	let field_height = 3 * unit + pad;
	// 狭い場合だけ、認証情報と接続ボタンをホスト・ポートの下に移す。
	let (host, user, user_x, user_y) = if inner < 58 * unit {
		(
			inner - port - pad,
			(inner - connect - 2 * pad) / 2,
			pad,
			host_y + field_height,
		)
	} else {
		let user = 12 * unit;
		let host = inner - port - 2 * user - connect - 4 * pad;
		(host, user, host + port + 3 * pad, host_y)
	};
	let host_offset = (row - host_height).max(0) / 2;
	let port_x = host + 2 * pad;
	let password_x = user_x + user + pad;
	let connect_x = width - pad - connect;
	let password = connect_x - password_x - pad;
	let warning_y = user_y + field_height;
	let remember = (14 * unit).min(inner / 3);
	let remember_x = width - pad - remember;

	// 両一覧は余りの 1 ピクセルを右に割り当て、下端の待機一覧までを等しい高さにする。
	let left = (inner - pad) / 2;
	let right = inner - pad - left;
	let remote_x = width - pad - right;
	let heading_y = warning_y + row + 2 * pad;
	let path_y = heading_y + row;
	let list_y = path_y + row + pad;
	let footer_y = height - 2 * row - pad;
	let queue_y = footer_y - 5 * unit - pad;
	let list_height = queue_y - list_y - pad;
	let action = (9 * unit).min(inner / 6);
	let close_x = width - pad - action;
	let cancel_x = close_x - pad - action;
	[
		area(SITES + LABEL, pad, pad, sites, unit),
		area(SITES, pad, pad + unit, sites, 14 * unit),
		area(SECURITY + LABEL, mode_x, pad, mode, unit),
		area(SECURITY, mode_x, pad + unit, mode, 14 * unit),
		area(MANAGER, width - pad - mode, pad + unit, mode, row),
		area(HOST + LABEL, pad, host_y, host, unit),
		area(HOST, pad, host_y + unit + host_offset, host, 16 * unit),
		area(PORT + LABEL, port_x, host_y, port, unit),
		edit(PORT, port_x, host_y + unit, port),
		area(USER + LABEL, user_x, user_y, user, unit),
		edit(USER, user_x, user_y + unit, user),
		area(PASSWORD + LABEL, password_x, user_y, password, unit),
		edit(PASSWORD, password_x, user_y + unit, password),
		area(CONNECT, connect_x, user_y + unit, connect, row),
		area(REMEMBER, remember_x, warning_y, remember, row),
		area(WARNING, pad, warning_y, remember_x - 2 * pad, row + pad),
		area(LOCAL + LABEL, pad, heading_y, left, row),
		edit(LOCAL_PATH, pad, path_y, left),
		area(LOCAL, pad, list_y, left, list_height),
		area(REMOTE + LABEL, remote_x, heading_y, right, row),
		edit(REMOTE_PATH, remote_x, path_y, right),
		area(REMOTE, remote_x, list_y, right, list_height),
		area(WAITING, pad, queue_y, inner - action - pad, 5 * unit),
		area(WAITING + LABEL, close_x, queue_y, action, row),
		area(REMOVE_WAITING, close_x, queue_y + 3 * unit, action, row),
		area(PROGRESS, pad, footer_y + pad, cancel_x - 2 * pad, unit),
		area(CANCEL, cancel_x, footer_y, action, row),
		area(CLOSE, close_x, footer_y, action, row),
		area(STATUS, pad, footer_y + row, inner, row),
	]
}

//------------------------------------------------------------------------------
/** 一覧で使用できる幅 available を文字高 unit に応じて分けます。remote 側だけ種類と権限の幅を取ります。 */
//------------------------------------------------------------------------------
fn columns(available: i32, unit: i32, remote: bool) -> [i32; 4] {
	// サーバー側では種類と権限の表示幅も残してサイズ列を配分する。
	let size = (9 * unit).min(available / if remote { 4 } else { 3 });
	// 種類と権限の列には上限を設け、余った分を名前の表示に回す。
	let (kind, permissions) = if remote {
		((8 * unit).min(available / 5), (9 * unit).min(available / 4))
	} else {
		(0, 0)
	};
	[
		available - size - kind - permissions,
		size,
		kind,
		permissions,
	]
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで window の作成済みの子を文字高 px と現在の表示領域に合わせます。
 * 予約失敗時は配置を変更せず、確定や列幅更新に失敗した場合も編集内容、選択、転送状態を保ちます。
 */
//------------------------------------------------------------------------------
pub(in crate::win32::ftp) fn arrange(window: HWND, px: i32) -> io::Result<()> {
	let mut client = RECT::default();
	let mut host = RECT::default();
	// SAFETY: 転送画面とその子だけを所有スレッドで参照し、取得した寸法だけを使う。
	let scrollbar = unsafe {
		check(wm::GetClientRect(window, &mut client))?;
		check(wm::GetWindowRect(
			wm::GetDlgItem(window, HOST as i32),
			&mut host,
		))?;
		wm::GetSystemMetrics(wm::SM_CXVSCROLL)
	};
	let controls = positions(client.right, client.bottom, px, host.bottom - host.top).map(|area| {
		// SAFETY: 同期処理中だけ親に属する子のハンドルを借用し、画面の状態への参照は保持しない。
		(unsafe { wm::GetDlgItem(window, area.id as i32) }, area)
	});
	// 作成途中や破棄中の不完全な画面に対して一部だけの配置を行わない。
	if controls.iter().any(|(child, _)| child.is_null()) {
		return Err(io::ErrorKind::NotFound.into());
	}
	// SAFETY: 計 29 個の子は共通の親が所有し、失敗した予約を再使用しない。
	let mut batch = unsafe { wm::BeginDeferWindowPos(controls.len() as i32) };
	check(i32::from(!batch.is_null()))?;
	// 操作中の入力欄のフォーカスと Tab 順を維持したまま一括で移動する。
	for &(child, area) in &controls {
		// SAFETY: 同じ親の子だけを登録し、OS が破棄した予約には確定処理を行わない。
		batch = unsafe {
			wm::DeferWindowPos(
				batch,
				child,
				null_mut(),
				area.x,
				area.y,
				area.width.max(0),
				area.height.max(0),
				wm::SWP_NOACTIVATE | wm::SWP_NOZORDER,
			)
		};
		check(i32::from(!batch.is_null()))?;
	}
	// SAFETY: 予約済みの子を所有スレッドで一度だけ移動する。
	check(unsafe { wm::EndDeferWindowPos(batch) })?;
	// 行データを再登録せず、両一覧で実際に変わる列の幅だけを設定する。
	for (child, area) in controls {
		// 一覧以外の子には列の通知を送らない。
		if !matches!(area.id, LOCAL | REMOTE) {
			continue;
		}
		let remote = area.id == REMOTE;
		let widths = columns((area.width - scrollbar - 2).max(0), px.max(12), remote);
		// ローカルの二列またはリモートの四列を既存の順序で更新する。
		for (index, width) in widths
			.into_iter()
			// 一覧ごとに実際に生成した列の幅だけを更新する。
			.take(if remote { 4 } else { 2 })
			.enumerate()
		{
			// SAFETY: 同一 UI スレッドの仮想一覧へ列番号とピクセル数を値で渡す。
			unsafe {
				// 高さだけを変更したときは列の再描画を避ける。
				if wm::SendMessageW(child, cc::LVM_GETCOLUMNWIDTH, index, 0) != width as isize {
					check(
						wm::SendMessageW(child, cc::LVM_SETCOLUMNWIDTH, index, width as isize)
							as i32,
					)?;
				}
			}
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** style の枠を含め、クライアント領域 width × height に必要な外寸を返します。計算失敗時は変更しません。 */
//------------------------------------------------------------------------------
fn outer(style: u32, width: i32, height: i32) -> io::Result<(i32, i32)> {
	let mut bounds = RECT {
		right: width,
		bottom: height,
		..RECT::default()
	};
	// SAFETY: メニューを持たない自前の画面の寸法を、同期呼出し中だけ有効な矩形で取得する。
	check(unsafe { wm::AdjustWindowRect(&mut bounds, style, 0) })?;
	Ok((bounds.right - bounds.left, bounds.bottom - bounds.top))
}

//------------------------------------------------------------------------------
/**
 * 作成済みの転送画面 frame にサイズ変更枠と最大化を追加し、初期の本文幅 width と高さ height を維持します。
 * UI スレッドで表示前に呼び出します。失敗時は呼出元が子を含む画面を破棄します。
 */
//------------------------------------------------------------------------------
pub(super) fn install(frame: &frame::Frame, width: i32, height: i32) -> io::Result<()> {
	let window = frame.handle;
	// SAFETY: 未表示で所有中の転送画面だけを変更し、サブクラスには文字高の値だけを渡す。
	unsafe {
		let style = wm::GetWindowLongW(window, wm::GWL_STYLE) as u32
			| wm::WS_THICKFRAME
			| wm::WS_MAXIMIZEBOX
			| wm::WS_CLIPCHILDREN;
		let (width, height) = outer(style, width, height)?;
		// 元のウィンドウは必ずタイトルバーを持ち、変更前のスタイルはゼロにならない。
		check(wm::SetWindowLongW(window, wm::GWL_STYLE, style as i32))?;
		check(wm::SetWindowPos(
			window,
			null_mut(),
			0,
			0,
			width,
			height,
			wm::SWP_NOMOVE | wm::SWP_NOZORDER | wm::SWP_NOACTIVATE | wm::SWP_FRAMECHANGED,
		))?;
		arrange(window, frame.px)?;
		check(Shell::SetWindowSubclass(
			window,
			Some(resize),
			1,
			frame.px as usize,
		))
	}
}

//------------------------------------------------------------------------------
/**
 * 転送画面の最小外寸を設定し、OS のドラッグ中も同期通知で子を再配置します。
 * 再配置失敗時は共通手続きを通し、通常のメッセージループから再試行します。
 *
 * # Safety
 *
 * 登録した UI スレッドで OS が window に対応する通知引数を渡し、WM_GETMINMAXINFO の param は
 * 呼出中だけ書き込める MINMAXINFO を指します。data は作成時の文字高です。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn resize(
	window: HWND,
	message: u32,
	word: usize,
	param: isize,
	id: usize,
	data: usize,
) -> isize {
	let px = data as i32;
	// ドラッグと最大化・復元は同じ手順で扱い、最小化時は元の配置を保持する。
	match message {
		wm::WM_GETMINMAXINFO if param != 0 => {
			let unit = px.max(12);
			// SAFETY: 登録済みの転送画面から現在の枠の種類だけを取得する。
			let style = unsafe { wm::GetWindowLongW(window, wm::GWL_STYLE) } as u32;
			// 枠の計算ができない場合は OS の既定値を維持する。
			if let Ok((width, height)) = outer(style, MIN_WIDTH * unit, MIN_HEIGHT * unit) {
				// SAFETY: この同期通知中だけ、OS が渡した最小追跡寸法に書き込む。
				let min = unsafe { &mut (*(param as *mut wm::MINMAXINFO)).ptMinTrackSize };
				min.x = min.x.max(width);
				min.y = min.y.max(height);
				return 0;
			}
		}
		wm::WM_SIZE if word != wm::SIZE_MINIMIZED as usize => {
			// 再入時に編集内容や転送状態を借用せず、失敗と巻き戻しをコールバック内で処理する。
			if matches!(std::panic::catch_unwind(|| arrange(window, px)), Ok(Ok(()))) {
				return 0;
			}
		}
		wm::WM_NCDESTROY => {
			// SAFETY: 登録した同じ親・手続き・識別子で、破棄前に通知を解除する。
			unsafe { Shell::RemoveWindowSubclass(window, Some(resize), id) };
		}
		_ => {}
	}
	// SAFETY: 借用を残さず未処理の通知を元の引数で共通手続きへ渡す。
	unsafe { Shell::DefSubclassProc(window, message, word, param) }
}

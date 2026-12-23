//------------------------------------------------------------------------------
/*!
 * - ファイル: folder.rs
 * - 概要: 転送画面のフォルダ名入力とリモート容量の表示を行います。
 * - バージョン: 01.00.00
 * - 作成日: 2026/12/20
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

use super::super::{rename, workset_dialog};
use super::{Action, LOCAL, Labels, REMOTE, ROWS, STATUS, Screen, client::Space, io, wide, wm};
use windows_sys::core::w;

//------------------------------------------------------------------------------
/** バイト数を見出し用に二進単位で短く表します。 */
//------------------------------------------------------------------------------
fn amount(bytes: u64) -> String {
	let mut value = bytes as f64;
	// 小さな容量は単位の切替による丸めを避ける。
	if bytes < 1024 {
		return format!("{bytes} B");
	}
	// 桁数に応じた単位で表示し、最大単位で打ち切る。
	for unit in ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"] {
		value /= 1024.;
		// これ以上単位を大きくすると 1 未満になる時点で確定する。
		if value < 1024. {
			return format!("{value:.2} {unit}");
		}
	}
	format!("{bytes} B")
}

//------------------------------------------------------------------------------
/** 一覧取得時の容量を言語 t の見出しに加えます。未取得時は以前の数値を残しません。 */
//------------------------------------------------------------------------------
pub(super) fn heading(t: &Labels, space: Option<Space>) -> String {
	let (kind, used, total) = match space {
		Some(Space::Quota(used, total)) => (t.ftp_quota, used, total),
		Some(Space::Disk(used, total)) => (t.ftp_disk, used, total),
		None => return t.ftp_remote.into(),
	};
	format!(
		"{}    {kind}   {} / {}",
		t.ftp_remote,
		amount(used),
		amount(total)
	)
}

//------------------------------------------------------------------------------
/** UI スレッドで転送一覧 id の新規名を問い合わせます。不正な名前は再入力、取消時や初期化失敗時には作成しません。 */
//------------------------------------------------------------------------------
fn prompt(ui: &Screen, id: usize) -> io::Result<Option<String>> {
	let d = ui.ftp.as_ref().ok_or(io::ErrorKind::NotConnected)?;
	let t = d.t;
	// どちらの一覧が対象かをタイトルに明示する。
	let side = if id == LOCAL {
		t.ftp_local
	} else {
		t.ftp_remote
	};
	let title = format!("{} — {side}", t.ftp_new_folder);
	workset_dialog::with_modal_owner(ui, d.frame.handle, &title, (420, 130), |modal| {
		modal.place(w!("STATIC"), t.name, 0, 8900, (12, 10, 396, 17))?;
		let field = modal.place(
			w!("EDIT"),
			"",
			wm::WS_TABSTOP | wm::WS_BORDER | wm::ES_AUTOHSCROLL as u32,
			8901,
			(12, 31, 396, 18),
		)?;
		let hint = modal.place(w!("STATIC"), "", 0, 8902, (12, 57, 396, 30))?;
		modal.place(w!("BUTTON"), t.key_ok, wm::WS_TABSTOP, 1, (222, 95, 90, 23))?;
		let cancel = modal.place(
			w!("BUTTON"),
			t.key_cancel,
			wm::WS_TABSTOP,
			2,
			(318, 95, 90, 23),
		)?;
		modal.show(field);
		// 入力が長すぎても途中までを別名として採用しない。
		while modal.next_action(cancel, Some(field), &[])? == 1 {
			let mut buf = [0u16; 257];
			// SAFETY: 同一 UI スレッドの入力欄に終端を含むバッファを同期的に貸す。
			let n = unsafe { wm::GetWindowTextW(field, buf.as_mut_ptr(), buf.len() as i32) };
			// FTP のパスや複数階層を受け取らず、両一覧で安全に扱える単一名に限る。
			if let Ok(name) = String::from_utf16(&buf[..n as usize])
				&& name == name.trim()
				&& rename::valid_name(name.as_ref())
			{
				return Ok(Some(name));
			}
			// SAFETY: このダイアログが保持する案内欄に同期で複写する。
			unsafe {
				wm::SetWindowTextW(hint, wide(t.ftp_invalid_folder).as_ptr());
			}
		}
		Ok(None)
	})
}

//------------------------------------------------------------------------------
/** UI スレッドで一覧 id の現在地を固定してワーカーに作成を依頼します。切断・処理中・競合時は開始しません。 */
//------------------------------------------------------------------------------
pub(super) fn create(ui: &mut Screen, id: usize) {
	// 操作待ちの転送画面の一覧に限定する。
	let Some(d) = ui.ftp.as_ref() else {
		return;
	};
	// 転送中はパスを固定し、未接続時はローカルだけを許可する。
	if d.busy
		|| d.closing
		|| d.manager.active
		|| d.stopping
		|| !(id == LOCAL || id == REMOTE && d.connected)
	{
		return;
	}
	let name = match prompt(ui, id) {
		Ok(Some(name)) => name,
		Ok(None) => return,
		Err(_) => {
			d.set(STATUS, d.t.ftp_failed);
			return;
		}
	};
	// 一覧にある同名項目には要求を送らず、確認後に生じた競合は作成先にも判定させる。
	if ROWS.with_borrow(|rows| {
		rows[id - LOCAL]
			.as_ref()
			.is_some_and(|data| data.items.iter().any(|item| item.name == name))
	}) {
		d.set(STATUS, d.t.ftp_conflict);
		return;
	}
	// 入力中は親の操作が無効であり、同じセッションの現在地に対して一件だけ投入する。
	if let Some(d) = ui.ftp.as_mut() {
		d.start(match id {
			LOCAL => Action::CreateLocal(name),
			_ => Action::CreateRemote(name),
		});
	}
}

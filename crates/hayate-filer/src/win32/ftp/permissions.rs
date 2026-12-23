//------------------------------------------------------------------------------
/*!
 * - ファイル: permissions.rs
 * - 概要: リモートの読み取り、書き込み、実行権限を編集します。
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

use super::super::workset_dialog;
use super::{Action, Dialog, Entry, Screen, io, kb, wide, wm};
use windows_sys::{
	Win32::{Foundation::HWND, System::SystemServices::SS_NOPREFIX},
	core::w,
};

const MODE: usize = 8910;
const CHANGE: usize = MODE | ((wm::EN_CHANGE as usize) << 16);
const FIRST: usize = 8911;

//------------------------------------------------------------------------------
/** 一覧の Unix 表示 text を特殊ビット込みで復元します。FTP の操作権限や欠落値は推測しません。 */
//------------------------------------------------------------------------------
fn parse(text: &str) -> Option<u32> {
	let bytes = text.as_bytes();
	// 種別と三組の権限がそろった通常ファイルまたはフォルダだけを解釈する。
	if bytes.len() != 10 || !matches!(bytes[0], b'-' | b'd' | b'?') {
		return None;
	}
	let mut mode = 0;
	// 小文字の s/t だけが実行権限も兼ねる。
	for (i, &ch) in bytes[1..].iter().enumerate() {
		let bit = 1 << (8 - i);
		match (i, ch) {
			(_, b'-') => {}
			(0 | 3 | 6, b'r') | (1 | 4 | 7, b'w') | (2 | 5 | 8, b'x') => mode |= bit,
			(2 | 5, b's' | b'S') | (8, b't' | b'T') => {
				mode |= 0o4000 >> (i / 3);
				// 大文字は実行を許可しない特殊ビットのみの表記。
				if ch.is_ascii_lowercase() {
					mode |= bit;
				}
			}
			_ => return None,
		}
	}
	Some(mode)
}

//------------------------------------------------------------------------------
/** UI スレッドで有効な入力欄 field の全体が8進数3桁なら値を返します。入力途中や過長時は未確定とします。 */
//------------------------------------------------------------------------------
fn number(field: HWND) -> Option<u32> {
	let mut buf = [0u16; 5];
	// SAFETY: 入力欄から終端を含めて配列長まで同期取得する。
	let n = unsafe { wm::GetWindowTextW(field, buf.as_mut_ptr(), 5) };
	// 先頭3桁だけを採用して意図しない権限を設定しない。
	if n != 3 || !buf[..3].iter().all(|v| (48..=55).contains(v)) {
		return None;
	}
	Some(u32::from(
		(buf[0] - 48) * 64 + (buf[1] - 48) * 8 + buf[2] - 48,
	))
}

//------------------------------------------------------------------------------
/** UI スレッドで選択時の entry の権限を編集し、確定値だけを返します。取消・初期化失敗時は通信しません。 */
//------------------------------------------------------------------------------
fn prompt(ui: &Screen, d: &Dialog, entry: &Entry) -> io::Result<Option<u32>> {
	let t = d.t;
	let current = entry.permissions.as_deref().and_then(parse);
	let initial = current
		.map(|m| format!("{:03o}", m & 0o777))
		.unwrap_or_default();
	workset_dialog::with_modal_owner(
		ui,
		d.frame.handle,
		t.ftp_change_permissions,
		(412, 238),
		|modal| {
			modal.place(
				w!("STATIC"),
				&entry.name,
				SS_NOPREFIX,
				8920,
				(12, 10, 388, 24),
			)?;
			let mut boxes = [std::ptr::null_mut(); 9];
			// 行に対象者、列に読み取り・書き込み・実行を並べ、Tab 順も同じにする。
			for (i, who) in [t.ftp_owner, t.ftp_group, t.ftp_other]
				.into_iter()
				.enumerate()
			{
				let y = 38 + 28 * i as i32;
				modal.place(w!("STATIC"), who, 0, 8921 + i, (12, y + 3, 88, 18))?;
				// 各チェック欄に対応するビットを上位から割り当てる。
				for (j, label) in [t.ftp_read, t.ftp_write, t.ftp_execute]
					.into_iter()
					.enumerate()
				{
					let k = i * 3 + j;
					boxes[k] = modal.place(
						w!("BUTTON"),
						label,
						wm::WS_TABSTOP | wm::BS_AUTOCHECKBOX as u32,
						FIRST + k,
						(106 + j as i32 * 99, y, 96, 20),
					)?;
				}
			}
			modal.place(w!("STATIC"), t.ftp_octal, 0, 8924, (12, 134, 94, 18))?;
			let field = modal.place(
				w!("EDIT"),
				&initial,
				wm::WS_TABSTOP | wm::WS_BORDER | wm::ES_AUTOHSCROLL as u32,
				MODE,
				(106, 131, 72, 18),
			)?;
			let hint = match current {
				None => t.ftp_unknown_mode,
				Some(mode) if mode & 0o7000 != 0 => t.ftp_special_mode,
				_ => "",
			};
			modal.place(w!("STATIC"), hint, 0, 8925, (12, 161, 388, 32))?;
			let ok = modal.place(
				w!("BUTTON"),
				t.key_ok,
				wm::WS_TABSTOP,
				1,
				(214, 202, 90, 24),
			)?;
			let cancel = modal.place(
				w!("BUTTON"),
				t.key_cancel,
				wm::WS_TABSTOP,
				2,
				(310, 202, 90, 24),
			)?;
			let mut actions: Vec<_> = (FIRST..FIRST + 9).collect();
			actions.push(CHANGE);
			let sync = || {
				let value = number(field);
				// SAFETY: 同じダイアログ内の有効なチェック欄とボタンにだけ状態を送る。
				unsafe {
					// 未知または不正な権限を全解除と見なして確定しない。
					for (i, h) in boxes.iter().enumerate() {
						kb::EnableWindow(*h, i32::from(value.is_some()));
						let checked = value.is_some_and(|m| m & (1 << (8 - i)) != 0);
						wm::SendMessageW(*h, wm::BM_SETCHECK, usize::from(checked), 0);
					}
					kb::EnableWindow(ok, i32::from(value.is_some()));
				}
			};
			sync();
			let mut reflected = number(field);
			modal.show(field);
			// 数値入力とチェックの片方が変更されるたびに他方を更新する。
			loop {
				match modal.next_action(cancel, Some(field), &actions)? {
					1 => {
						// Enter 経由でも無効な値は送らない。
						if let Some(value) = number(field) {
							return Ok(Some(value | (current.unwrap_or(0) & 0o7000)));
						}
					}
					2 => return Ok(None),
					CHANGE => {
						let value = number(field);
						// チェック操作で書いた数値の遅延通知が後続のチェックを元に戻さないようにする。
						if reflected != value {
							reflected = value;
							sync();
						}
					}
					_ => {
						let mut mode = 0u32;
						// SAFETY: 同期的に選択状態を読み取り、終端付き文字列を入力欄に複写する。
						unsafe {
							// 実際のチェック状態から9ビットを再構成する。
							for (i, h) in boxes.iter().enumerate() {
								// チェック済みの許可項目だけを反映する。
								if wm::SendMessageW(*h, wm::BM_GETCHECK, 0, 0) == 1 {
									mode |= 1 << (8 - i);
								}
							}
							reflected = Some(mode);
							super::frame::check(wm::SetWindowTextW(
								field,
								wide(&format!("{mode:03o}")).as_ptr(),
							))?;
						}
					}
				}
			}
		},
	)
}

//------------------------------------------------------------------------------
/** UI スレッドで選択済みのリモート項目 entry の変更を受け付けます。取消・同一値では要求を送らず、入力画面の失敗は状態欄で知らせます。 */
//------------------------------------------------------------------------------
pub(super) fn edit(ui: &mut Screen, entry: Entry) {
	// 切断時や処理中は新たな変更を始めない。
	let Some(d) = ui.ftp.as_ref() else {
		return;
	};
	// リンクや複数操作が競合する状態を除外する。
	if !d.connected || d.busy || d.closing || entry.link {
		return;
	}
	match prompt(ui, d, &entry) {
		Ok(Some(mode)) if entry.permissions.as_deref().and_then(parse) != Some(mode) => {
			// 確定後に所有権を移し、再照合と通信はワーカーで処理する。
			if let Some(d) = ui.ftp.as_mut() {
				d.start(Action::Chmod(entry, mode));
			}
		}
		Err(_) => d.set(super::STATUS, d.t.ftp_failed),
		_ => {}
	}
}

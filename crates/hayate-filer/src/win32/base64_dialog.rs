//------------------------------------------------------------------------------
/*!
 * - ファイル: base64_dialog.rs
 * - 概要: Base64 と UTF-8 テキストを相互変換します。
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

use super::{Screen, frame::check, wide, workset_dialog::with_modal};
use base64ct::{Base64, Base64Unpadded, Encoding};
use std::io;
use windows_sys::{
	Win32::{
		Foundation::HWND,
		UI::{Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
	},
	core::w,
};
use zeroize::Zeroizing;

const INPUT: usize = 1850;
const ENCODE: usize = 1852;
const DECODE: usize = 1853;
const CLEAR: usize = 1854;
const COPY: usize = 1855;
const CHANGED: usize = INPUT | ((wm::EN_CHANGE as usize) << 16);
const LIMIT: usize = 1_048_576;

/// 変換できない理由。入力内容をエラーに含めません。
#[derive(Debug, PartialEq)]
enum Failure {
	/// 入力が空です。
	Empty,
	/// Base64 の形式が不正です。
	Invalid,
	/// Windows の文字欄に表示できません。
	Binary,
}

//------------------------------------------------------------------------------
/** 入力を UTF-8 で符号化し、逆方向では空白を除いて復元します。失敗時に部分結果は返しません。 */
//------------------------------------------------------------------------------
fn convert(input: &str, encode: bool) -> Result<Zeroizing<String>, Failure> {
	// 未入力と変換できない文字列を区別する
	if input.is_empty() {
		return Err(Failure::Empty);
	}
	// 符号化では入力の空白もそのまま含める
	if encode {
		return Ok(Zeroizing::new(Base64::encode_string(input.as_bytes())));
	}
	let text = Zeroizing::new(input.split_ascii_whitespace().collect::<String>());
	// 空白を除いた結果が空なら入力を促す
	if text.is_empty() {
		return Err(Failure::Empty);
	}
	let bytes = Zeroizing::new(
		// 末尾のパディングに対応する復号方法を選ぶ
		if text.ends_with('=') {
			Base64::decode_vec(&text)
		} else {
			Base64Unpadded::decode_vec(&text)
		}
		.map_err(|_| Failure::Invalid)?,
	);
	// 終端文字を含む結果が途中で途切れるのを防ぐ
	if bytes.contains(&0) {
		return Err(Failure::Binary);
	}
	Ok(Zeroizing::new(
		std::str::from_utf8(&bytes)
			.map_err(|_| Failure::Binary)?
			.to_owned(),
	))
}

//------------------------------------------------------------------------------
/** 所有する UI スレッドで子欄の表示を置き換え、設定失敗は呼び出し元に返します。 */
//------------------------------------------------------------------------------
fn display(field: HWND, text: &str) -> io::Result<()> {
	let units = Zeroizing::new(wide(text));
	// SAFETY: 終端付きの文字列は同期呼び出しが完了するまで保持します。
	check(unsafe { wm::SetWindowTextW(field, units.as_ptr()) })
}

//------------------------------------------------------------------------------
/** 所有する編集欄を UI スレッドで読みます。上限超過・不正な UTF-16 は受け付けません。 */
//------------------------------------------------------------------------------
fn read_text(field: HWND, limit: usize) -> Option<Zeroizing<String>> {
	// SAFETY: 現在の画面が所有する編集欄を同期参照します。
	let len = unsafe { wm::GetWindowTextLengthW(field) } as usize;
	// 上限を超える入力を読み取る前に断る
	if len > limit {
		return None;
	}
	let mut units = Zeroizing::new(vec![0u16; len + 1]);
	// SAFETY: 終端を含めた確保済みの要素数を渡します。
	let count =
		unsafe { wm::GetWindowTextW(field, units.as_mut_ptr(), units.len() as i32) } as usize;
	// 入力が読み取り中に変わった場合は途中結果を捨てる
	if count != len {
		return None;
	}
	String::from_utf16(&units[..count]).ok().map(Zeroizing::new)
}

//------------------------------------------------------------------------------
/** 主画面の所有スレッドで変換画面を開きます。終了や失敗時は入力と結果を保存せず画面を破棄します。 */
//------------------------------------------------------------------------------
pub(super) fn open(ui: &Screen) -> io::Result<()> {
	let t = ui.layout.language.labels();
	with_modal(ui, "Base64", (560, 330), |modal| {
		let edit = wm::WS_TABSTOP
			| wm::WS_BORDER
			| wm::WS_VSCROLL
			| (wm::ES_MULTILINE | wm::ES_AUTOVSCROLL | wm::ES_WANTRETURN) as u32;
		modal.place(w!("STATIC"), t.base64_input, 0, 0, (12, 10, 536, 18))?;
		let input = modal.place(w!("EDIT"), "", edit, INPUT, (12, 30, 536, 92))?;
		// 変換操作ごとのラベルを対応するボタンに設定する
		for (i, (id, label)) in [
			(DECODE, t.base64_decode),
			(ENCODE, t.base64_encode),
			(CLEAR, t.base64_clear),
		]
		.into_iter()
		.enumerate()
		{
			modal.place(
				w!("BUTTON"),
				label,
				wm::WS_TABSTOP,
				id,
				(12 + 112 * i as i32, 130, 104, 24),
			)?;
		}
		modal.place(w!("STATIC"), t.base64_output, 0, 0, (12, 168, 360, 18))?;
		let output = modal.place(
			w!("EDIT"),
			"",
			edit | wm::ES_READONLY as u32,
			1851,
			(12, 188, 536, 92),
		)?;
		let copy = modal.place(
			w!("BUTTON"),
			t.hash_copy,
			wm::WS_TABSTOP,
			COPY,
			(428, 158, 120, 24),
		)?;
		let status = modal.place(w!("STATIC"), t.base64_hint, 0, 1856, (12, 290, 432, 36))?;
		let close = modal.place(
			w!("BUTTON"),
			t.search_close,
			wm::WS_TABSTOP,
			2,
			(452, 290, 96, 24),
		)?;
		// SAFETY: 編集欄は画面に所有され、上限を超えた入力を判定できるよう余裕を設けます。
		unsafe {
			wm::SendMessageW(input, cc::EM_SETLIMITTEXT, 4 * LIMIT + 1, 0);
			wm::SendMessageW(output, cc::EM_SETLIMITTEXT, 4 * LIMIT, 0);
			kb::EnableWindow(copy, 0);
		}
		modal.show(input);
		// 閉じる操作またはエラーまで変換要求を受け取る
		loop {
			let action =
				modal.next_action(close, Some(input), &[ENCODE, DECODE, COPY, CLEAR, CHANGED])?;
			// 利用者の指定時にだけ結果をクリップボードへ送る
			if action == COPY {
				// SAFETY: 読み取り専用の結果欄に限り、利用者の操作時だけコピーします。
				unsafe {
					wm::SendMessageW(output, cc::EM_SETSEL, 0, -1);
					wm::SendMessageW(output, wm::WM_COPY, 0, 0);
				}
				continue;
			}
			// 変換に関係しない終了要求を処理する
			if !matches!(action, ENCODE | DECODE | CLEAR | CHANGED) {
				return Ok(());
			}
			display(output, "")?;

			// SAFETY: 表示を消したので結果のコピーを停止します。
			unsafe {
				kb::EnableWindow(copy, 0);
			}
			// 元の入力に対応しない変換結果を消す
			if matches!(action, CLEAR | CHANGED) {
				// 明示的な消去でだけ入力欄も空にする
				if action == CLEAR {
					display(input, "")?;

					// SAFETY: 空にした入力欄の編集履歴を消去し、同じ欄に入力を戻します。
					unsafe {
						wm::SendMessageW(input, cc::EM_EMPTYUNDOBUFFER, 0, 0);
						kb::SetFocus(input);
					}
				}
				display(status, t.base64_hint)?;
				continue;
			}
			// 復号前の文字列表現には符号化時より長い入力を許容する
			let Some(value) = read_text(input, if action == ENCODE { LIMIT } else { 4 * LIMIT })
			else {
				display(status, t.base64_limit)?;
				continue;
			};
			let message = match convert(&value, action == ENCODE) {
				Ok(result) => {
					display(output, &result)?;
					// SAFETY: 結果の設定に成功した場合だけ、所有するボタンを有効にします。
					unsafe {
						kb::EnableWindow(copy, 1);
					}
					t.base64_done
				}
				Err(Failure::Empty) => t.base64_empty,
				Err(Failure::Invalid) => t.base64_invalid,
				Err(Failure::Binary) => t.base64_binary,
			};
			display(status, message)?;
		}
	})
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: keys.rs
 * - 概要: Win32 のキー入力と貼り付けを SSH 端末へ送る UTF-8 と制御列に変換します。
 * - バージョン: 01.00.00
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

use windows_sys::Win32::{
	Foundation::{HWND, POINT, RECT},
	UI::{
		Input::{Ime as ime, KeyboardAndMouse as kb},
		WindowsAndMessaging as wm,
	},
};

use crate::win32::editor;

// xterm 形式では 1 に Shift、Alt、Ctrl の各ビットを加えて修飾を表す。
const SHIFT: u8 = 1;
const ALT: u8 = 2;
const CTRL: u8 = 4;

/// 一つの端末ウィンドウの文字入力を UI スレッドで処理します。
#[derive(Default)]
pub(super) struct Keys {
	/// 次の文字メッセージで下位サロゲートを待っている UTF-16 の上位サロゲート。
	surrogate: Option<u16>,
	/// IME 変換中、未確定のキー操作を IME に委ねている場合は真。
	composing: bool,
}

impl Keys {
	//------------------------------------------------------------------------------
	/** 専用 UI スレッドで msg と引数を端末モードに応じて変換します。空は送信不要、None は標準処理へ渡します。貼り付け時の再入に備え、画面の借用は保持しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn input(
		&mut self,
		hwnd: HWND,
		msg: u32,
		w: usize,
		l: isize,
		application_cursor: bool,
		bracketed_paste: bool,
	) -> Option<Vec<u8>> {
		// Win32 キーメッセージの下位 16 ビットは連続入力の回数。
		let repeat = ((l & 0xffff) as usize).max(1);
		// 変換操作は IME に委ね、特殊キーと確定済みの文字を送信する。
		match msg {
			wm::WM_IME_STARTCOMPOSITION => {
				self.composing = true;
				None
			}
			wm::WM_IME_ENDCOMPOSITION => {
				self.composing = false;
				None
			}
			wm::WM_KILLFOCUS => {
				*self = Self::default();
				None
			}
			wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN if !self.composing => {
				let key = u16::try_from(w).ok()?;
				virtual_key(key, modifiers(), application_cursor)
					.map(|sequence| sequence.repeat(repeat))
			}
			wm::WM_KEYUP | wm::WM_SYSKEYUP if w == usize::from(kb::VK_F10) => Some(Vec::new()),
			wm::WM_CHAR | wm::WM_SYSCHAR | wm::WM_IME_CHAR => {
				// Alt+Space はシステムメニューのキーとして維持する。
				if msg == wm::WM_SYSCHAR && w == usize::from(b' ') {
					return None;
				}
				// サロゲートの途中や不正な入力には文字を割り当てない。
				let Some(value) = u16::try_from(w).ok().and_then(|unit| self.decode(unit)) else {
					return Some(Vec::new());
				};
				let modifiers = modifiers();
				let meta = msg == wm::WM_SYSCHAR && l & (1 << 29) != 0 && modifiers & CTRL == 0;
				// 確定した IME 文字には物理キーに基づく変換を適用しない。
				let sequence = if msg == wm::WM_IME_CHAR {
					character(value, false, false, false)
				} else {
					let backspace = matches!(value, '\x08' | '\x7f') && backspace_message(l);
					character(value, meta, modifiers & SHIFT != 0, backspace)
				};
				Some(sequence.repeat(repeat))
			}
			wm::WM_UNICHAR => {
				self.surrogate = None;
				Some(
					u32::try_from(w)
						.ok()
						.filter(|&code| code != wm::UNICODE_NOCHAR)
						.and_then(char::from_u32)
						.map(|value| character(value, false, false, false).repeat(repeat))
						.unwrap_or_default(),
				)
			}
			wm::WM_PASTE => Some(paste(hwnd, bracketed_paste)),
			_ => None,
		}
	}

	//------------------------------------------------------------------------------
	/** UTF-16 の一単位を受け取り、揃った文字を返します。孤立したサロゲートは送信しません。 */
	//------------------------------------------------------------------------------
	fn decode(&mut self, unit: u16) -> Option<char> {
		let previous = self.surrogate.take();
		// 上位単位を保留し、下位単位と揃ってから Unicode スカラー値を復元する。
		match unit {
			0xd800..=0xdbff => {
				self.surrogate = Some(unit);
				None
			}
			0xdc00..=0xdfff => {
				let high = u32::from(previous?) - 0xd800;
				let low = u32::from(unit) - 0xdc00;
				char::from_u32(0x10000 + (high << 10) + low)
			}
			_ => char::from_u32(u32::from(unit)),
		}
	}
}

//------------------------------------------------------------------------------
/** この UI スレッドの入力メッセージに対応する Shift、Alt、Ctrl の状態を返します。 */
//------------------------------------------------------------------------------
fn modifiers() -> u8 {
	// SAFETY: 自スレッドで引数に固定の仮想キーコードだけを渡す。
	unsafe {
		u8::from(kb::GetKeyState(i32::from(kb::VK_SHIFT)) < 0) * SHIFT
			+ u8::from(kb::GetKeyState(i32::from(kb::VK_MENU)) < 0) * ALT
			+ u8::from(kb::GetKeyState(i32::from(kb::VK_CONTROL)) < 0) * CTRL
	}
}

//------------------------------------------------------------------------------
/** 文字メッセージ l を照合し、Backspace キーから生成された場合に真を返します。 */
//------------------------------------------------------------------------------
fn backspace_message(l: isize) -> bool {
	let scan = ((l >> 16) & 0xff) as u32;
	// SAFETY: 現在の入力レイアウトで定数の仮想キーからスキャンコードを取得する。
	scan != 0 && scan == unsafe { kb::MapVirtualKeyW(u32::from(kb::VK_BACK), kb::MAPVK_VK_TO_VSC) }
}

//------------------------------------------------------------------------------
/**
 * key と修飾ビットから xterm 形式の入力を構成します。
 * application_cursor が真なら修飾なしのカーソルキーにアプリケーション形式を使います。
 * 文字メッセージで処理するキーと OS の予約キーには None を返します。
 */
//------------------------------------------------------------------------------
fn virtual_key(key: u16, modifiers: u8, application_cursor: bool) -> Option<Vec<u8>> {
	let parameter = modifiers + 1;
	// Alt+F4 はウィンドウを閉じる操作として維持する。
	if key == kb::VK_F4 && modifiers & ALT != 0 {
		return None;
	}
	// カーソルキーと F1～F4 はモードに応じて CSI と SS3 を使い分ける。
	let final_byte = match key {
		kb::VK_UP => 'A',
		kb::VK_DOWN => 'B',
		kb::VK_RIGHT => 'C',
		kb::VK_LEFT => 'D',
		kb::VK_HOME => 'H',
		kb::VK_END => 'F',
		kb::VK_F1 => 'P',
		kb::VK_F2 => 'Q',
		kb::VK_F3 => 'R',
		kb::VK_F4 => 'S',
		_ => {
			// 残りの特殊キーは CSI の第 1 引数で区別する。
			let number = match key {
				kb::VK_INSERT => 2,
				kb::VK_DELETE => 3,
				kb::VK_PRIOR => 5,
				kb::VK_NEXT => 6,
				kb::VK_F5 => 15,
				kb::VK_F6 => 17,
				kb::VK_F7 => 18,
				kb::VK_F8 => 19,
				kb::VK_F9 => 20,
				kb::VK_F10 => 21,
				kb::VK_F11 => 23,
				kb::VK_F12 => 24,
				_ => return None,
			};
			// 修飾なしではパラメータを省略し、端末の terminfo と一致させる。
			return Some(if modifiers == 0 {
				format!("\x1b[{number}~").into_bytes()
			} else {
				format!("\x1b[{number};{parameter}~").into_bytes()
			});
		}
	};
	// 修飾付きではカーソルモードにかかわらず CSI にパラメータを付ける。
	Some(if modifiers != 0 {
		format!("\x1b[1;{parameter}{final_byte}").into_bytes()
	} else if application_cursor || (kb::VK_F1..=kb::VK_F4).contains(&key) {
		format!("\x1bO{final_byte}").into_bytes()
	} else {
		format!("\x1b[{final_byte}").into_bytes()
	})
}

//------------------------------------------------------------------------------
/**
 * 確定文字 value を UTF-8 に変換します。
 * meta は ESC 接頭辞、shift は逆方向 Tab、backspace は物理キーによる消去を表します。
 */
//------------------------------------------------------------------------------
fn character(mut value: char, meta: bool, shift: bool, backspace: bool) -> Vec<u8> {
	// Ctrl+H の制御文字は保持し、物理 Backspace は端末の消去値にそろえる。
	if backspace {
		value = if value == '\x08' { '\x7f' } else { '\x08' };
	}
	// Shift+Tab は文字メッセージで届くため、逆方向の制御列へ変換する。
	if value == '\t' && shift {
		return b"\x1b[Z".to_vec();
	}
	let mut encoded = [0; 4];
	let encoded = value.encode_utf8(&mut encoded);
	let mut bytes = Vec::with_capacity(encoded.len() + usize::from(meta));
	// Alt 修飾の文字には ESC を前置する。
	if meta {
		bytes.push(0x1b);
	}
	bytes.extend_from_slice(encoded.as_bytes());
	bytes
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで hwnd のクリップボード本文を読み、送信バイト列にします。
 * 取得失敗または有効な本文が空の場合は、空の列を返します。
 * 遅延描画で再入し得るため、状態を借用したまま呼び出しません。
 */
//------------------------------------------------------------------------------
pub(super) fn paste(hwnd: HWND, bracketed_paste: bool) -> Vec<u8> {
	editor::read_clipboard_text(hwnd)
		.map(|text| paste_bytes(&text, bracketed_paste))
		.unwrap_or_default()
}

//------------------------------------------------------------------------------
/**
 * text の改行を端末の CR にそろえ、文字と Tab を貼り付けます。
 * bracketed が真の場合、有効な本文を開始・終了の制御列で囲みます。
 */
//------------------------------------------------------------------------------
fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
	let mut bytes = Vec::new();
	let mut characters = text.chars().peekable();
	// 本文を一度走査し、改行・Tab 以外の制御文字による端末操作を防ぐ。
	while let Some(value) = characters.next() {
		// CRLF は一組の改行として送る。
		if value == '\r' {
			characters.next_if_eq(&'\n');
		}
		// リモート側の入力は Enter と同じ CR で行を区切る。
		match value {
			'\n' | '\r' => bytes.push(b'\r'),
			'\t' => bytes.push(b'\t'),
			value if !value.is_control() => {
				let mut encoded = [0; 4];
				bytes.extend_from_slice(value.encode_utf8(&mut encoded).as_bytes());
			}
			_ => {}
		}
	}
	// 相手が要求し、有効な本文がある場合だけ開始・終了を追加する。
	if bracketed && !bytes.is_empty() {
		let mut wrapped = Vec::with_capacity(bytes.len() + 12);
		wrapped.extend_from_slice(b"\x1b[200~");
		wrapped.extend_from_slice(&bytes);
		wrapped.extend_from_slice(b"\x1b[201~");
		return wrapped;
	}
	bytes
}

//------------------------------------------------------------------------------
/**
 * クライアント座標 x、y とセルの高さ height（ピクセル）で IME の変換と候補の位置を指定します。
 * UI スレッドで実行し、フォーカスがない場合やコンテキストを取得できない場合は変更しません。
 * IME の通知で再入するため、呼び出し元は UI 状態の借用を終了してから実行します。
 */
//------------------------------------------------------------------------------
pub(super) fn ime_position(hwnd: HWND, x: i32, y: i32, height: i32) {
	// SAFETY: 所有ウィンドウのフォーカスを UI スレッドで確認する。
	if unsafe { kb::GetFocus() } != hwnd {
		return;
	}
	// SAFETY: フォーカスのある所有ウィンドウの入力コンテキストを借用する。
	let context = unsafe { ime::ImmGetContext(hwnd) };
	// 入力コンテキストを持たない場合は位置を設定できない。
	if context.is_null() {
		return;
	}
	let position = POINT { x, y };
	let composition = ime::COMPOSITIONFORM {
		dwStyle: ime::CFS_POINT,
		ptCurrentPos: position,
		..Default::default()
	};
	let candidate = ime::CANDIDATEFORM {
		dwIndex: 0,
		dwStyle: ime::CFS_EXCLUDE,
		ptCurrentPos: position,
		rcArea: RECT {
			left: x,
			top: y,
			right: x.saturating_add(1),
			bottom: y.saturating_add(height),
		},
	};
	// SAFETY: 位置構造体は同期呼び出し中だけ参照させ、コンテキストを同じスレッドと窓で返す。
	unsafe {
		ime::ImmSetCompositionWindow(context, &composition);
		ime::ImmSetCandidateWindow(context, &candidate);
		ime::ImmReleaseContext(hwnd, context);
	}
}

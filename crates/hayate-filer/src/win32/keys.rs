//------------------------------------------------------------------------------
/*!
 * - ファイル: keys.rs
 * - 概要: ショートカットキーの確認と割り当て変更を行います。
 * - バージョン: 01.09.01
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
use super::{
	Screen,
	frame::{self, check},
	toolbar, wide,
};
use crate::shortcuts::{Bindings, COMMANDS, Key};
use std::{
	io,
	ptr::{null, null_mut},
};
use windows_sys::{
	Win32::{
		Foundation::{HWND, RECT},
		System::LibraryLoader::GetModuleHandleW,
		UI::{Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
	},
	core::w,
};

thread_local! {
	/// 起動通知の投稿からモーダル画面の破棄まで、同じ UI スレッドで再要求を抑えます。
	static REQUESTED:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};
}

//------------------------------------------------------------------------------
/** 主画面の起動通知を一度だけ受け付けます。処理待ちまたは表示中は偽を返します。 */
//------------------------------------------------------------------------------
pub(super) fn request() -> bool {
	!REQUESTED.replace(true)
}

/// 割り当て欄の通知番号に加える値。
const FIELD: usize = 200;
/// 既定値を編集用コピーへ戻すボタン。
const RESET: usize = 220;
/// 全項目が収まるよう、ボタンの高さに行間 2 ピクセルを加えます。
const ROW_PADDING: i32 = 15;

//------------------------------------------------------------------------------
/**
 * UI スレッドでキー通知の仮想キーと同時に押された修飾キーを取得します。
 */
//------------------------------------------------------------------------------
pub(super) fn pressed(word: usize) -> Key {
	// SAFETY: 現在のスレッドのキー状態を値で参照する
	unsafe {
		Key {
			code: word as u16,
			ctrl: kb::GetKeyState(kb::VK_CONTROL.into()) < 0,
			shift: kb::GetKeyState(kb::VK_SHIFT.into()) < 0,
			alt: kb::GetKeyState(kb::VK_MENU.into()) < 0,
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 画面の所有者とフォントを借り、確定された設定だけを返します。取消時は None、失敗時も親を再び有効にします。
 */
//------------------------------------------------------------------------------
pub(super) fn edit(ui: &Screen) -> io::Result<Option<Bindings>> {
	// モーダルループは親宛ての通知を受け取らないので、重複は投稿元で抑止する。
	let result = show_dialog(ui);
	REQUESTED.set(false);
	result
}

//------------------------------------------------------------------------------
/** 一回の要求に対して画面を作成し、取消時も所有者へ操作を戻します。 */
//------------------------------------------------------------------------------
fn show_dialog(ui: &Screen) -> io::Result<Option<Bindings>> {
	let owner = ui.frame.handle;
	let width = ui.frame.px.max(12) * 35 + 14;
	let height = 130 + COMMANDS.len() as i32 * (ui.frame.px + ROW_PADDING);
	let mut rect = RECT::default();
	let title = wide(&format!(
		"{} — {}",
		ui.layout.language.labels().key_title,
		crate::TITLE
	));
	// SAFETY: 登録済みのクラスと有効な所有者を使用し、作成中だけ終端付きの名前を貸す
	let dialog = unsafe {
		check(wm::GetWindowRect(owner, &mut rect))?;
		wm::CreateWindowExW(
			wm::WS_EX_DLGMODALFRAME,
			w!("HayateFiler.Main"),
			title.as_ptr(),
			wm::WS_POPUP | wm::WS_CAPTION | wm::WS_SYSMENU,
			rect.left + (rect.right - rect.left - width) / 2,
			rect.top + (rect.bottom - rect.top - height) / 2,
			width,
			height,
			owner,
			null_mut(),
			GetModuleHandleW(null()),
			null(),
		)
	};
	check(i32::from(!dialog.is_null()))?;
	// SAFETY: 両ウィンドウは同じ UI スレッドが管理し、終了時まで親は生存する
	unsafe {
		kb::EnableWindow(owner, 0);
	}
	let result = run(ui, dialog);
	// SAFETY: 取得したウィンドウと子をここで一度だけ破棄し、所有者を有効に戻す
	unsafe {
		kb::EnableWindow(owner, 1);
		check(wm::DestroyWindow(dialog))?;
	}
	result
}

//------------------------------------------------------------------------------
/**
 * 指定した UI スレッドの子に文字列を複製し、設定失敗は呼び出し元へ返します。
 */
//------------------------------------------------------------------------------
fn set(control: HWND, text: &str) -> io::Result<()> {
	// SAFETY: 同期呼び出し中だけ文字列を貸す
	check(unsafe { wm::SetWindowTextW(control, wide(text).as_ptr()) })
}

//------------------------------------------------------------------------------
/**
 * 編集用コピーで全欄を更新します。失敗しても確定済みの設定には触れません。
 */
//------------------------------------------------------------------------------
fn show(fields: &[(usize, HWND)], bindings: Bindings) -> io::Result<()> {
	// 未割り当ても選択できるよう横線を表示する
	for &(id, control) in fields {
		set(
			control,
			&bindings.get(id).map_or_else(|| "—".to_owned(), Key::label),
		)?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 指定した設定画面に操作を並べ、UI スレッドでキー入力を受け取ります。
 * Delete 単独は空欄に割り当て、割り当て済みの欄では解除します。
 * 取消や失敗時は編集中のコピーだけを破棄します。
 */
//------------------------------------------------------------------------------
fn run(ui: &Screen, dialog: HWND) -> io::Result<Option<Bindings>> {
	let t = ui.layout.language.labels();
	let mut draft = ui.bindings;
	let row_height = ui.frame.px + ROW_PADDING;
	let buttons_y = 54 + COMMANDS.len() as i32 * row_height;
	let scale = |v: i32| v * ui.frame.px.max(12) / 12;
	let add = |id, text: &str, button, x, y, width| -> io::Result<HWND> {
		// 割り当てを変更する欄だけを操作対象にする
		let (class, style) = if button {
			(w!("BUTTON"), wm::WS_TABSTOP)
		} else {
			(w!("STATIC"), 0)
		};
		let control = frame::child_of(&ui.frame, dialog, class, text, style, id)?;
		// SAFETY: 作成した子を表示前に配置する
		check(unsafe { wm::MoveWindow(control, scale(x), y, scale(width), ui.frame.px + 13, 0) })?;
		Ok(control)
	};
	let hint = add(300, t.key_help, false, 16, 13, 388)?;
	let mut fields = Vec::new();
	let names = toolbar(ui.layout.language);
	// 操作番号はメニューと共通にする
	for (i, id) in COMMANDS.into_iter().enumerate() {
		let label = names.iter().find(|v| v.0 == id).map_or(
			match id {
				super::LOCK => t.lock_tab,
				crate::shortcuts::COPY => t.context_copy,
				crate::shortcuts::CUT => t.context_cut,
				crate::shortcuts::PASTE => t.context_paste,
				crate::shortcuts::SELECT_ALL => t.context_all,
				crate::shortcuts::RECYCLE => t.context_recycle,
				crate::shortcuts::SEARCH => t.search_title,
				crate::shortcuts::HEX => t.hex_title,
				crate::shortcuts::COMPARE => t.compare_title,
				crate::shortcuts::EDITOR => t.editor_title,
				crate::shortcuts::COMMAND_PROMPT => t.command_prompt,
				crate::shortcuts::POWERSHELL => t.powershell,
				_ => t.rename,
			},
			|v| v.1,
		);
		let y = 44 + i as i32 * row_height;
		add(400 + id, label, false, 18, y + 6, 175)?;
		fields.push((id, add(FIELD + id, "", true, 195, y, 201)?));
	}
	add(RESET, t.key_reset, true, 16, buttons_y, 144)?;
	add(1, t.key_ok, true, 207, buttons_y, 88)?;
	add(2, t.key_cancel, true, 300, buttons_y, 96)?;
	show(&fields, draft)?;
	// SAFETY: すべての子が使用可能な状態で、最初の欄にフォーカスを置く
	unsafe {
		wm::ShowWindow(dialog, wm::SW_SHOW);
		kb::SetFocus(fields[0].1);
	}
	let mut msg = wm::MSG::default();
	// 親向けの通知は外側のループに残す
	loop {
		// SAFETY: 設定画面とその子だけを受け付ける
		let result = unsafe { wm::GetMessageW(&mut msg, dialog, 0, 0) };
		// 取得エラーを通常の終了と区別する
		if result < 0 {
			return Err(io::Error::last_os_error());
		}
		// 親の終了要求を内側のループで消費しない
		if result == 0 {
			// SAFETY: 外側のループに終了コードを渡す
			unsafe {
				wm::PostQuitMessage(msg.wParam as i32);
			}
			return Ok(None);
		}
		// この画面への終了通知だけを一度で処理する
		if msg.hwnd == dialog
			&& (msg.message == wm::WM_CLOSE
				|| msg.message == wm::WM_SYSCOMMAND && msg.wParam & 0xfff0 == wm::SC_CLOSE as usize)
		{
			return Ok(None);
		}
		// ボタンからの要求を割り当てキーとして記録しない
		if msg.message == frame::COMMAND {
			match msg.wParam {
				1 => return Ok(Some(draft)),
				2 => return Ok(None),
				RESET => {
					draft = Bindings::default();
					show(&fields, draft)?;
					set(hint, t.key_help)?;
				}
				_ => {}
			}
			continue;
		}
		// 編集欄のキーは一覧操作へ配送しない
		if matches!(msg.message, wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN) {
			let key = pressed(msg.wParam);
			// Esc では変更を確定しない
			if key.code == kb::VK_ESCAPE {
				return Ok(None);
			}
			// 操作に割り当てられるキーだけを対象欄から受け取る
			if let Some(&(id, _)) = fields.iter().find(|v| v.1 == msg.hwnd)
				&& !matches!(
					key.code,
					kb::VK_TAB | kb::VK_SHIFT | kb::VK_CONTROL | kb::VK_MENU
				)
				&& !(key.alt && !key.ctrl && !key.shift && key.code == kb::VK_F4)
			{
				// Delete 単独で解除と再設定を行い、長押しで状態が往復するのを防ぐ
				let value = if key.code == kb::VK_DELETE && !(key.ctrl || key.shift || key.alt) {
					// WM_KEYDOWN のビット 30 は、通知前からキーが押されていたことを示す
					if msg.lParam & (1 << 30) != 0 {
						continue;
					}
					draft.get(id).is_none().then_some(key)
				} else {
					Some(key)
				};
				// 割り当ての変更を全欄に反映して競合の解消を示す
				if draft.assign(id, value) {
					show(&fields, draft)?;
					set(hint, t.key_help)?;
				} else {
					set(hint, t.key_conflict)?;
				}
				continue;
			}
		}
		// SAFETY: 対象と通知はいずれもこの UI スレッドに属し、手続きは編集状態を借用しない
		unsafe {
			// ダイアログ内の移動で未処理のキーを通常配送する
			if wm::IsDialogMessageW(dialog, &msg) == 0 {
				wm::TranslateMessage(&msg);
				wm::DispatchMessageW(&msg);
			}
		}
	}
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: toolbox.rs
 * - 概要: 一覧のツールメニューとキー操作の実行条件を共有します
 * - バージョン: 01.06.00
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

use super::{Screen, frame, keys, operation_history, rename, status};
use std::io;
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

pub(super) const NOTES: usize = 6112;
pub(super) const OPEN_NOTES: usize = 6113;
pub(super) const BASKET: usize = 6100;
pub(super) const ADD: usize = 6101;
pub(super) const BACK: usize = 6102;
pub(super) const FORWARD: usize = 6103;
const LOG: usize = 6104;
const UNDO: usize = 6105;
const REDO: usize = 6106;
pub(super) const EXPORT: usize = 6109;
pub(super) const IMPORT: usize = 6110;
pub(super) const SECURE_EXPORT: usize = 6111;

//------------------------------------------------------------------------------
/** t の表示名と bindings に応じたショートカットを主画面の順に返します。番号ゼロは区切りです */
//------------------------------------------------------------------------------
pub(super) fn items(
	t: &crate::language::Labels,
	bindings: super::Bindings,
) -> [(usize, &'static str, &'static str); 14] {
	// 既存の割り当てが優先される場合、実行できないキーを表示しない
	let hint = |code, suffix| {
		let key = crate::shortcuts::Key {
			code,
			ctrl: true,
			alt: false,
			shift: false,
		};
		if bindings.command(key).is_some() {
			""
		} else {
			suffix
		}
	};
	[
		(NOTES, "Hayate Notes", "…"),
		(BASKET, t.basket_title, "…"),
		(ADD, t.tool_add, "\tShift+→"),
		(0, "", ""),
		(BACK, t.tool_back, "\tAlt+←"),
		(FORWARD, t.tool_forward, "\tAlt+→"),
		(0, "", ""),
		(LOG, t.history_title, "…"),
		(UNDO, t.capture_undo, hint(90, "\tCtrl+Z")),
		(REDO, t.capture_redo, hint(89, "\tCtrl+Y")),
		(0, "", ""),
		(EXPORT, t.backup_export, "…"),
		(SECURE_EXPORT, t.backup_secure_export, "…"),
		(IMPORT, t.backup_import, "…"),
	]
}

//------------------------------------------------------------------------------
/** 主画面のメニューまたは移動可否が変化したときだけ履歴項目を更新します。
 * 前回のハンドルは比較にだけ用い、失敗した場合は次の通知で再試行します
 */
//------------------------------------------------------------------------------
pub(super) fn sync_history(ui: &Screen, previous: &mut Option<(wm::HMENU, [bool; 2])>) {
	let state = super::tabs::travel_state(&ui.panes[ui.active]);
	// SAFETY: UI スレッドで主画面が現在所有するメニューだけを同期操作する
	unsafe {
		let menu = wm::GetMenu(ui.frame.handle);
		if menu.is_null() || *previous == Some((menu, state)) {
			return;
		}
		for (id, enabled) in [BACK, FORWARD].into_iter().zip(state) {
			let flags = if enabled {
				wm::MF_ENABLED
			} else {
				wm::MF_GRAYED
			};
			if wm::EnableMenuItem(menu, id as u32, wm::MF_BYCOMMAND | flags) == -1 {
				return;
			}
		}
		*previous = Some((menu, state));
	}
}

//------------------------------------------------------------------------------
/** 主画面のメニューと一覧の初回キー押下を識別します。入力欄や既存の割り当ては横取りしません */
//------------------------------------------------------------------------------
pub(super) fn action(ui: &Screen, msg: &wm::MSG) -> Option<usize> {
	if msg.message == frame::COMMAND && msg.hwnd == ui.frame.handle {
		if msg.wParam == OPEN_NOTES {
			return Some(OPEN_NOTES);
		}
		return items(ui.layout.language.labels(), ui.bindings)
			.iter()
			.any(|&(id, _, _)| id != 0 && id == msg.wParam)
			.then_some(msg.wParam);
	}
	if !matches!(msg.message, wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN)
		|| msg.hwnd != ui.panes[ui.active].list
	{
		return None;
	}
	let key = keys::pressed(msg.wParam);
	let command = shortcut(key)?;
	if ui.bindings.command(key).is_some()
		|| super::favorite_menu::shortcut(ui.favorites.items.as_ref(), key).is_some()
	{
		return None;
	}
	Some(command)
}

/** 一覧の修飾キーを判定します。割り当て済みのキーは呼び出し側で優先します */
pub(super) fn shortcut(key: crate::shortcuts::Key) -> Option<usize> {
	match (key.ctrl, key.alt, key.shift, key.code) {
		(false, false, true, 39) => Some(ADD),
		(false, true, false, 37) => Some(BACK),
		(false, true, false, 39) => Some(FORWARD),
		(true, false, false, 90) => Some(UNDO),
		(true, false, false, 89) => Some(REDO),
		_ => None,
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで id の操作を開始します。変更中は復元を拒否し、履歴の端ではファイルに触れません */
//------------------------------------------------------------------------------
pub(super) fn execute(ui: &mut Screen, id: usize, busy: bool) -> io::Result<()> {
	match id {
		BACK | FORWARD => super::command(ui, id).map(|_| ()),

		LOG | UNDO | REDO if busy || rename::busy(ui) => {
			status::notice(ui, ui.layout.language.labels().context_busy)
		}
		LOG => operation_history::show(ui),
		UNDO if operation_history::can_undo(ui) => operation_history::undo(ui),
		REDO if operation_history::can_redo(ui) => operation_history::redo(ui),
		_ => status::notice(ui, ui.layout.language.labels().tool_empty),
	}
}

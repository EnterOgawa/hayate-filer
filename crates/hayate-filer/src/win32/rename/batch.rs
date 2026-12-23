//------------------------------------------------------------------------------
/*!
 * - ファイル: batch.rs
 * - 概要: 一括改名の対象とプレビューを確定し、履歴を管理する処理に引き渡します。
 * - バージョン: 01.01.00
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

use std::{ffi::OsString, io};

use super::{Screen, list, operation_history, status};

mod dialog;
mod preview;

/// 旧名、新名、選択時のディレクトリ属性をまとめた実行単位です。
type Pair = (OsString, OsString, bool);

//------------------------------------------------------------------------------
/** 表示順で対象を固定します。取消時は何も開始せず、画面作成失敗は案内します。 */
//------------------------------------------------------------------------------
pub(super) fn open(ui: &mut Screen) -> io::Result<()> {
	let t = ui.layout.language.labels();
	// 個別編集や作成途中に一括改名の対象を確定しない。
	if super::editing(ui) {
		return status::notice(ui, t.context_busy);
	}
	let pane = &ui.panes[ui.active];
	let folder = pane.tabs[pane.current].path.clone();
	let indices = list::selected_indices(pane);
	// 複数の選択が確認できる場合だけ一括改名へ進む。
	if indices.len() < 2 {
		return status::notice(ui, t.rename_no_selection);
	}
	let items = indices
		.into_iter()
		.map(|i| {
			let e = &pane.entries[i];
			preview::Item {
				name: e.name.clone(),
				dir: e.is_dir,
				modified: e.modified,
			}
		})
		.collect::<std::sync::Arc<[_]>>();
	let occupied = pane
		.order
		.iter()
		.map(|&i| pane.entries[i].name.clone())
		.collect();
	match dialog::show(
		ui,
		&items,
		preview::start(folder.clone(), items.clone(), occupied),
	) {
		Ok(Some(pairs)) => operation_history::batch(ui, folder, pairs),
		Ok(None) => Ok(()),
		Err(_) => status::notice(ui, t.rename_failed),
	}
}

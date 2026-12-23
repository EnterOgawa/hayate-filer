//------------------------------------------------------------------------------
/*!
 * - ファイル: prompt.rs
 * - 概要: 暗号化した設定バックアップのパスワードを入力します。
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

use std::io;
use zeroize::Zeroizing;

use super::super::{Screen, workset_dialog};

/**
 * `ui` を所有する UI スレッドでバックアップのパスワードを入力します。
 * `import` が真なら一欄、偽なら確認欄を設けます。空欄は確定できません。
 * 確定で消去付きの UTF-8 文字列を返し、取消で `None` を返します。画面、読み取り、
 * 文字変換の失敗はエラーを返します。結果を返す際に画面を破棄し、設定とファイルは変更しません。
 */
pub(super) fn ask(ui: &mut Screen, import: bool) -> io::Result<Option<Zeroizing<String>>> {
	let Some(input) = workset_dialog::backup_password(ui, import)? else {
		return Ok(None);
	};
	// 変換途中の内容も消去できる領域に書き、容量を先に確保して再確保による複製を避ける。
	let capacity = input
		.len()
		.checked_mul(3)
		.ok_or(io::ErrorKind::InvalidData)?;
	let mut password = Zeroizing::new(String::with_capacity(capacity));
	for character in char::decode_utf16(input.iter().copied()) {
		password.push(character.map_err(|_| io::ErrorKind::InvalidData)?);
	}
	Ok(Some(password))
}

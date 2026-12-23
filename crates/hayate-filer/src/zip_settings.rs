//------------------------------------------------------------------------------
/*!
 * - ファイル: zip_settings.rs
 * - 概要: ZIP の圧縮設定を版付きのファイルで保存・復元します。
 * - バージョン: 01.01.00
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

use std::io::{self, Read, Write};
use std::ops::RangeInclusive;
use std::path::Path;

use crate::settings;

/// 設定と画面で使用できる圧縮レベルです。
pub(crate) const LEVELS: RangeInclusive<u8> = 0..=3;
// 版 1 の三行を CRLF で記録しても超えない読み取り上限（バイト）
const READ_LIMIT_BYTES: u64 = 64;

/// 新しく作る ZIP に使用する設定です。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ZipSettings {
	/// 0 は無圧縮、1 は速度優先、2 は標準、3 は高圧縮です。
	pub level: u8,
	/// フォルダ 1 件を圧縮するときにそのフォルダ自体を格納する場合は真です。
	pub include_root: bool,
}

impl Default for ZipSettings {
	//------------------------------------------------------------------------------
	/** 標準の圧縮レベルで選択フォルダも格納する既定値を返します。 */
	//------------------------------------------------------------------------------
	fn default() -> Self {
		Self {
			level: 2,
			include_root: true,
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 起動スレッドで `path` の圧縮設定を読み込みます。
 *
 * # Returns
 *
 * 設定ファイルがなければ既定値、有効な設定があれば記録した値を返します。
 *
 * # Errors
 *
 * 版や値が不正な場合、または読めない場合は元の内容を保持してエラーを返します。
 */
//------------------------------------------------------------------------------
pub(crate) fn load(path: &Path) -> io::Result<ZipSettings> {
	// 初回起動時はファイルを作らず既定値で開始する
	let Some(file) = settings::open_settings(path)? else {
		return Ok(ZipSettings::default());
	};
	let mut text = String::new();
	file.take(READ_LIMIT_BYTES).read_to_string(&mut text)?;
	let invalid = || io::Error::new(io::ErrorKind::InvalidData, "圧縮設定が不正です。");
	let mut lines = text.lines();
	// 途中まで読んだファイルや未知の版を採用しない
	if text.len() as u64 == READ_LIMIT_BYTES || lines.next() != Some("version=1") {
		return Err(invalid());
	}
	let level = lines
		.next()
		.and_then(|line| line.strip_prefix("level="))
		.filter(|value| value.len() == 1)
		.and_then(|value| value.parse().ok())
		.filter(|level| LEVELS.contains(level))
		.ok_or_else(invalid)?;
	let include_root = lines
		.next()
		.and_then(|line| line.strip_prefix("include_root="))
		.and_then(|value| value.parse().ok())
		.filter(|_| lines.next().is_none())
		.ok_or_else(invalid)?;
	Ok(ZipSettings {
		level,
		include_root,
	})
}

//------------------------------------------------------------------------------
/**
 * 正常終了時に起動スレッドで確定値 `options` を `path` へ保存します。
 *
 * # Returns
 *
 * 検証済みの設定へ置換できた場合に成功します。
 *
 * # Errors
 *
 * 圧縮レベルの範囲外、既存設定の破損、書き込みや置換失敗時は既存設定を維持します。
 */
//------------------------------------------------------------------------------
pub(crate) fn save(path: &Path, options: ZipSettings) -> io::Result<()> {
	// 不正な圧縮レベルを書き込む前に拒否する
	if !LEVELS.contains(&options.level) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	settings::replace(path, load, |file| {
		writeln!(
			file,
			"version=1\nlevel={}\ninclude_root={}",
			options.level, options.include_root
		)
	})
}

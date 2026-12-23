//------------------------------------------------------------------------------
/*!
 * - ファイル: backup.rs
 * - 概要: 暗号化する設定バックアップに FTP と SSH の登録先・保存済み認証情報を出し入れします。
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

use super::{
	sites::{self, Site},
	vault::{self, Credential},
};
use std::{
	collections::HashSet,
	fs::{self, File},
	io::{self, Read, Write},
	os::windows::fs::MetadataExt,
	path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use zeroize::Zeroizing;

// 暗号化対象の登録情報ブロックの識別子と版。
const HEADER: &[u8] = b"HFR\x01";
// 実際の秘密の上限を超える値で保存停止を表す。
const DISABLED: u32 = u32::MAX;

//------------------------------------------------------------------------------
/** 登録一覧 `items` にサイトマネージャーで同名と扱う登録があれば、一式を変更せずに拒否します。 */
//------------------------------------------------------------------------------
fn check_names(items: &[Site]) -> io::Result<()> {
	let mut names = HashSet::with_capacity(items.len());
	// 重複名の秘密を別の登録に対応付けたり、同じ暗号文を二重に書いたりしない。
	if items
		.iter()
		.any(|site| !names.insert(site.name.to_lowercase()))
	{
		return Err(io::ErrorKind::InvalidData.into());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * ワーカーで登録一覧と利用できる保存値を読み、暗号化用のバイト列を返します。
 *
 * # Arguments
 *
 * - `root`: 読み取り元の設定ルートです。登録一覧がなければ空の一覧を記録します。
 *
 * # Returns
 *
 * 呼び出し側が暗号化し、破棄時に消去する平文です。平文のままファイルに書きません。
 *
 * # Errors
 *
 * 登録の不正、保存先の異常、読取・復号の失敗時は元の設定を変更せず、部分結果を返しません。
 */
//------------------------------------------------------------------------------
pub(in crate::win32) fn collect(root: &Path) -> io::Result<Zeroizing<Vec<u8>>> {
	let items = sites::load_from(&root.join(sites::SITES_FILE))?;
	check_names(&items)?;
	let dir = root.join(vault::DIRECTORY);
	// 設定外のフォルダを参照しない。保存が一件もない環境ではフォルダ自体が存在しない。
	match fs::symlink_metadata(&dir) {
		Ok(meta) if meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 => {
		}
		Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
		Err(error) if error.kind() == io::ErrorKind::NotFound => {}
		Err(error) => return Err(error),
	}
	let mut listing = Vec::new();
	sites::write_sites(&mut listing, &items)?;
	let length = u32::try_from(listing.len()).map_err(|_| io::ErrorKind::InvalidData)?;
	let mut credentials = Vec::with_capacity(items.len());
	let mut capacity = HEADER.len() + 4 + listing.len();
	// 登録と認証条件の合う保存値だけを読み、孤立したファイルを収集しない。
	for site in &items {
		let entry = vault::snapshot(&dir, site)?;
		// 登録は最大 256 件、各暗号文は最大 256 KiB なので 32 ビットの usize にも収まる。
		capacity += 4;
		// 保存停止と未保存は本文を持たない。
		if let Credential::Saved(value) = &entry {
			capacity += value.len();
		}
		credentials.push(entry);
	}

	// 秘密の書き込み中に再確保が発生すると、旧領域を消去できないため一括で確保する。
	let mut bytes = Zeroizing::new(Vec::with_capacity(capacity));
	bytes.extend_from_slice(HEADER);
	bytes.extend_from_slice(&length.to_le_bytes());
	bytes.extend_from_slice(&listing);
	// 登録ごとに状態を一つ記録し、保存値は転記した順に消去する。
	for entry in credentials {
		// 未保存と保存停止は長さ欄だけで識別する。
		match entry {
			Credential::Disabled => bytes.extend_from_slice(&DISABLED.to_le_bytes()),
			Credential::Missing => bytes.extend_from_slice(&0u32.to_le_bytes()),
			Credential::Saved(value) => {
				let length = u32::try_from(value.len()).map_err(|_| io::ErrorKind::InvalidData)?;
				bytes.extend_from_slice(&length.to_le_bytes());
				bytes.extend_from_slice(value.as_bytes());
			}
		}
	}
	Ok(bytes)
}

//------------------------------------------------------------------------------
/** `rest` の先頭 4 バイトを読み取って長さまたは保存停止の印を返します。欠損時は復元全体を中止します。 */
//------------------------------------------------------------------------------
fn read_length(rest: &mut &[u8]) -> io::Result<u32> {
	let mut bytes = [0; 4];
	rest.read_exact(&mut bytes)?;
	Ok(u32::from_le_bytes(bytes))
}

//------------------------------------------------------------------------------
/** `rest` から `length` バイトを借用して残りを進めます。欠損と不正な UTF-8 は内容を示さず拒否します。 */
//------------------------------------------------------------------------------
fn read_text<'a>(rest: &mut &'a [u8], length: u32) -> io::Result<&'a str> {
	let (bytes, next) = rest
		.split_at_checked(length as usize)
		.ok_or(io::ErrorKind::InvalidData)?;
	*rest = next;
	str::from_utf8(bytes).map_err(|_| io::ErrorKind::InvalidData.into())
}

//------------------------------------------------------------------------------
/**
 * ワーカーで全件を検証した後、復元先の利用者用に保存値を再保護して配置します。
 *
 * # Arguments
 *
 * - `dir`: 呼び出し側が専有する新規作業フォルダです。既存の設定ルートは指定しません。
 * - `bytes`: 認証・復号済みの登録情報です。秘密はこの呼び出し中だけ借用します。
 *
 * # Returns
 *
 * 一括で置換する登録一覧と認証情報フォルダの相対名です。保存値がない場合も空のフォルダを作ります。
 *
 * # Errors
 *
 * 版・登録・保存値の不正は出力前に拒否します。再保護や書き込みの失敗時は作業領域に
 * 一部が残ることがあります。確定処理と失敗時の作業領域の回収は呼び出し側が担当します。
 */
//------------------------------------------------------------------------------
pub(in crate::win32) fn stage(dir: &Path, bytes: &[u8]) -> io::Result<Vec<PathBuf>> {
	let mut rest = bytes
		.strip_prefix(HEADER)
		.ok_or(io::ErrorKind::InvalidData)?;
	let length = read_length(&mut rest)?;
	let listing = read_text(&mut rest, length)?;
	let items = sites::parse_sites(listing)?;
	check_names(&items)?;
	let mut credentials = Vec::with_capacity(items.len());
	// 件数は検証済みの登録一覧から決め、秘密の長さをメモリ確保には使わない。
	for site in &items {
		// 保存状態、長さとホスト鍵の確認状態が矛盾する入力を拒否する。
		credentials.push(match read_length(&mut rest)? {
			DISABLED => Credential::Disabled,
			0 => Credential::Missing,
			length if length as usize <= vault::BLOB_LIMIT && vault::eligible(site) => {
				Credential::Saved(read_text(&mut rest, length)?)
			}
			_ => return Err(io::ErrorKind::InvalidData.into()),
		});
	}
	// 余分な認証情報があれば一部だけを採用しない。
	if !rest.is_empty() {
		return Err(io::ErrorKind::InvalidData.into());
	}
	let passwords = dir.join(vault::DIRECTORY);
	fs::create_dir(&passwords)?;
	let mut file = File::create_new(dir.join(sites::SITES_FILE))?;
	file.write_all(listing.as_bytes())?;
	file.sync_all()?;
	// ファイル名は登録条件から再計算する。入力のパスを出力先として使わない。
	for (site, entry) in items.iter().zip(credentials) {
		vault::stage(&passwords, site, entry)?;
	}
	Ok(vec![sites::SITES_FILE.into(), vault::DIRECTORY.into()])
}

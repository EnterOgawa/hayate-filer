//------------------------------------------------------------------------------
/*!
 * - ファイル: catalog.rs
 * - 概要: 同期元と同期先の組を名前付きで保存・復元します。
 * - バージョン: 01.03.00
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

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf, Prefix};

use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;

use crate::settings;

const LEGACY_HEADER: [u8; 8] = *b"HFSYNC\x01\x00";
const HEADER: [u8; 8] = *b"HFSYNC\x02\x00";
const VOLUME_HEADER: [u8; 8] = *b"HFSYNC\x03\x00";
const MAX_ITEMS: usize = 1000;
// 版1の全登録が各一組を持つ場合と同じ上限を、版2以降の総組数に適用する。
const MAX_TOTAL_PAIRS: usize = MAX_ITEMS;
const MAX_NAME_UNITS: usize = 255;
const MAX_PATH_UNITS: usize = 32_767;
// Win32 のボリュームラベルを格納する UTF-16 コード単位数の上限。
const MAX_VOLUME_LABEL_UNITS: usize = 260;

/// 名前と順序付きの同期対象を保持する登録項目です。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::win32) struct Item {
	/// 一覧に表示する名前です。同名判定では大文字・小文字を区別しません。
	pub(super) name: String,
	/// 同期元と同期先の組を登録順に保持します。
	pub(super) pairs: Vec<Pair>,
}

/// 一方向に反映する同期元と同期先の組です。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Pair {
	/// 読み取り側を登録したときの絶対パスです。
	pub(super) source: PathBuf,
	/// 反映先を登録したときの絶対パスです。
	pub(super) target: PathBuf,
	/// 読み取り側に指定したボリュームのラベルとシリアル番号です。指定なしは `None` です。
	pub(super) source_volume: Option<(String, u32)>,
	/// 反映先に指定したボリュームのラベルとシリアル番号です。指定なしは `None` です。
	pub(super) target_volume: Option<(String, u32)>,
}

//------------------------------------------------------------------------------
/**
 * ワーカーで設定ファイル `path` を読み、登録順の一覧を返します。未作成なら空の一覧を返します。
 * 版1の登録は一組を持つ登録として復元し、版1と版2ではボリューム指定を持ちません。
 * 未知の版、内容の不整合、読み込み失敗時はエラーを返し、設定ファイルを保持します。
 */
//------------------------------------------------------------------------------
pub(in crate::win32) fn load(path: &Path) -> io::Result<Vec<Item>> {
	// 初回起動で設定が存在しないときはファイルを作らず空の一覧から始める。
	let Some(file) = settings::open_settings(path)? else {
		return Ok(Vec::new());
	};
	let invalid = || io::Error::from(io::ErrorKind::InvalidData);
	let mut reader = BufReader::new(file);
	let mut header = [0; HEADER.len()];
	reader.read_exact(&mut header)?;
	// 形式を識別できないデータを旧版として解釈しない。
	if !matches!(header, LEGACY_HEADER | HEADER | VOLUME_HEADER) {
		return Err(invalid());
	}
	let count = usize::from(read_word(&mut reader)?);
	// 登録件数の上限を超える領域を確保しない。
	if count > MAX_ITEMS {
		return Err(invalid());
	}
	let mut items = Vec::with_capacity(count);
	let mut remaining_pairs = MAX_TOTAL_PAIRS;
	// ヘッダに記録された登録数だけ名前と同期ペアを順番に復元する。
	for _ in 0..count {
		let name =
			String::from_utf16(&read_field(&mut reader, MAX_NAME_UNITS)?).map_err(|_| invalid())?;
		// 旧形式ではペア数の欄がないため一組として読み取る。
		let pair_count = if header == LEGACY_HEADER {
			1
		} else {
			usize::from(read_word(&mut reader)?)
		};
		// 空の登録や全体の残り枠を超えるペア数は受け付けない。
		if pair_count == 0 || pair_count > remaining_pairs {
			return Err(invalid());
		}
		remaining_pairs -= pair_count;
		let mut pairs = Vec::with_capacity(pair_count);
		// 指定された組数分のパスと、版3に記録されたボリューム指定を復元する。
		for _ in 0..pair_count {
			let source = OsString::from_wide(&read_field(&mut reader, MAX_PATH_UNITS)?).into();
			let target = OsString::from_wide(&read_field(&mut reader, MAX_PATH_UNITS)?).into();
			// 旧版はパスの直後に別の組や登録が続くため、指定欄を読まない。
			let (source_volume, target_volume) = if header == VOLUME_HEADER {
				(read_volume(&mut reader)?, read_volume(&mut reader)?)
			} else {
				(None, None)
			};
			pairs.push(Pair {
				source,
				target,
				source_volume,
				target_volume,
			});
		}
		items.push(Item { name, pairs });
	}
	// 余分なデータや不正な登録を含む設定から一部だけを読み込まない。
	if !reader.fill_buf()?.is_empty() || !valid_items(&items) {
		return Err(invalid());
	}
	Ok(items)
}

//------------------------------------------------------------------------------
/**
 * ワーカーで `path` を排他し、ディスク上の一覧と `before` が一致する場合に `after` を保存します。
 * ボリューム指定があれば版3、なければ版2で一時ファイルへ書き込み、
 * 既存設定の検証を終えてから保存先を置換します。
 * 入力不正、競合、読み書きや置換の失敗時は既存の設定を保持します。作成した親フォルダは残ります。
 */
//------------------------------------------------------------------------------
pub(super) fn save(path: &Path, before: &[Item], after: &[Item]) -> io::Result<()> {
	// 保存条件に合わない登録は親フォルダの作成前に拒否する。
	if !valid_items(after) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	fs::create_dir_all(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
	// 既存の排他ファイルは開かず、自分で作成したものだけをハンドル解放時に削除する
	let _lock = File::options()
		.write(true)
		.create_new(true)
		.share_mode(0)
		.custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
		.open(path.with_added_extension("lock"))?;
	// 編集後に別の保存が確定していれば既存の内容を保つ。
	if load(path)? != before {
		return Err(io::ErrorKind::AlreadyExists.into());
	}
	let has_volumes = after
		.iter()
		.flat_map(|item| &item.pairs)
		.any(|pair| pair.source_volume.is_some() || pair.target_volume.is_some());
	settings::replace(path, load, |writer| {
		// ボリューム指定のない設定は従来の版で書き込み、旧版での読込に対応する。
		writer.write_all(if has_volumes { &VOLUME_HEADER } else { &HEADER })?;
		writer.write_all(&(after.len() as u16).to_le_bytes())?;
		// 登録の並びを保ち、全項目にペア数を明記して保存する。
		for item in after {
			write_field(writer, item.name.encode_utf16())?;
			writer.write_all(&(item.pairs.len() as u16).to_le_bytes())?;
			// 各組の同期元、同期先の順を保ち、元のパスをそのまま書き出す。
			for pair in &item.pairs {
				write_field(writer, pair.source.as_os_str().encode_wide())?;
				write_field(writer, pair.target.as_os_str().encode_wide())?;
				// 版3では指定していない組も含め、両側の有無を明記する。
				if has_volumes {
					write_volume(writer, pair.source_volume.as_ref())?;
					write_volume(writer, pair.target_volume.as_ref())?;
				}
			}
		}
		Ok(())
	})
}

//------------------------------------------------------------------------------
/**
 * `items` の件数、総組数、各欄の長さを検査します。名前が一意で、登録ごとに有効な同期対象の
 * 組が一つ以上あり、パスとボリューム指定がともに一致する組の重複がなければ真を返します。
 * 接続できない共有も保存できるように、登録フォルダの存在は照会しません。
 */
//------------------------------------------------------------------------------
fn valid_items(items: &[Item]) -> bool {
	// 重複検査の領域を確保する前に登録数とペア総数を制限する。
	if items.len() > MAX_ITEMS
		|| items.iter().map(|item| item.pairs.len()).sum::<usize>() > MAX_TOTAL_PAIRS
	{
		return false;
	}
	let mut names = HashSet::with_capacity(items.len());
	items.iter().all(|item| {
		let mut pairs = HashSet::with_capacity(item.pairs.len());
		!item.name.is_empty()
			&& item.name == item.name.trim()
			&& !item.name.chars().any(char::is_control)
			&& item.name.encode_utf16().count() <= MAX_NAME_UNITS
			&& names.insert(item.name.to_lowercase())
			&& !item.pairs.is_empty()
			&& item.pairs.iter().all(|pair| {
				valid_endpoint(&pair.source, pair.source_volume.as_ref())
					&& valid_endpoint(&pair.target, pair.target_volume.as_ref())
					&& pairs.insert(pair)
			})
	})
}

//------------------------------------------------------------------------------
/**
 * `path` が保存可能な絶対パスであれば真を返します。`volume` の指定時はドライブ文字付きで、
 * ラベルが空でなく、保存可能なことも確認します。
 * パスやボリュームにはアクセスしません。
 */
//------------------------------------------------------------------------------
fn valid_endpoint(path: &Path, volume: Option<&(String, u32)>) -> bool {
	path.is_absolute()
		&& !path.as_os_str().as_encoded_bytes().contains(&0)
		&& path.as_os_str().encode_wide().count() <= MAX_PATH_UNITS
		&& volume.is_none_or(|(label, _)| {
			matches!(
				path.components().next(),
				Some(Component::Prefix(prefix))
					if matches!(prefix.kind(), Prefix::Disk(_))
			) && !label.is_empty()
				&& !label.contains('\0')
				&& label.encode_utf16().count() <= MAX_VOLUME_LABEL_UNITS
		})
}

//------------------------------------------------------------------------------
/**
 * `reader` から版3のボリューム指定欄を読みます。指定があればラベルとシリアル番号を返し、
 * 有無の値、文字列、データ長が不正な場合は途中の値を返さず失敗します。
 */
//------------------------------------------------------------------------------
fn read_volume(reader: &mut impl Read) -> io::Result<Option<(String, u32)>> {
	// 有無の値から後続欄の有無を厳密に判定する。
	match read_word(reader)? {
		0 => Ok(None),
		1 => {
			let label = String::from_utf16(&read_field(reader, MAX_VOLUME_LABEL_UNITS)?)
				.map_err(|_| io::ErrorKind::InvalidData)?;
			let mut serial = [0; 4];
			reader.read_exact(&mut serial)?;
			Ok(Some((label, u32::from_le_bytes(serial))))
		}
		_ => Err(io::ErrorKind::InvalidData.into()),
	}
}

//------------------------------------------------------------------------------
/**
 * `writer` に検証済みの `volume` を版3の指定欄として書き込みます。
 * 書込みが失敗した場合はエラーを返し、部分出力は呼出し元が回収します。
 */
//------------------------------------------------------------------------------
fn write_volume(writer: &mut impl Write, volume: Option<&(String, u32)>) -> io::Result<()> {
	// 未指定の場合は後続欄がないことを記録する。
	let Some((label, serial)) = volume else {
		return writer.write_all(&0_u16.to_le_bytes());
	};
	writer.write_all(&1_u16.to_le_bytes())?;
	write_field(writer, label.encode_utf16())?;
	writer.write_all(&serial.to_le_bytes())
}

//------------------------------------------------------------------------------
/** `reader` からリトルエンディアンの u16 を一つ読み、途中で切れていればエラーを返します。 */
//------------------------------------------------------------------------------
fn read_word(reader: &mut impl Read) -> io::Result<u16> {
	let mut bytes = [0; 2];
	reader.read_exact(&mut bytes)?;
	Ok(u16::from_le_bytes(bytes))
}

//------------------------------------------------------------------------------
/**
 * `reader` から長さ付きの欄を読み、所有する UTF-16 コード単位の列を返します。
 * 長さが `max_units` を超える場合は領域確保の前に失敗し、読み込み失敗時も途中の値を返しません。
 */
//------------------------------------------------------------------------------
fn read_field(reader: &mut impl Read, max_units: usize) -> io::Result<Vec<u16>> {
	let units = usize::from(read_word(reader)?);
	// 欄ごとの文字数上限を読み取り前に適用する。
	if units > max_units {
		return Err(io::ErrorKind::InvalidData.into());
	}
	(0..units).map(|_| read_word(reader)).collect()
}

//------------------------------------------------------------------------------
/**
 * 長さを u16 の範囲内で検証済みの `units` を `writer` に長さ付きで書き込みます。
 * 出力に失敗した場合はエラーを返し、部分出力は呼出し元が回収します。
 */
//------------------------------------------------------------------------------
fn write_field(writer: &mut impl Write, units: impl Iterator<Item = u16>) -> io::Result<()> {
	let units: Vec<_> = units.collect();
	writer.write_all(&(units.len() as u16).to_le_bytes())?;
	// すべての UTF-16 コード単位を保存形式のバイト順で並べる。
	for word in units {
		writer.write_all(&word.to_le_bytes())?;
	}
	Ok(())
}

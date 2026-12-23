//------------------------------------------------------------------------------
/*!
 * - ファイル: zip.rs
 * - 概要: ZIP と ZIP64 の中央ディレクトリを読み、危険な属性とローカルヘッダーの不一致を検出します。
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

use std::{
	fs::File,
	io::{self, BufReader, Read, Seek, SeekFrom},
};

use super::{ITEM_LIMIT, invalid, tgz};

// ZIP の終端レコードの固定長と、末尾コメントを含めて探索する最大の byte 数。
const END_LENGTH: usize = 22;
const SEARCH_LIMIT: usize = END_LENGTH + u16::MAX as usize;
// 検査中に保持する名前の総量。UTF-16 一単位あたり最大 3 byte の UTF-8 を見込む。
const NAME_LIMIT: usize = 3 * (32 << 20);

/// DLL の ZIP 読み取り順（ローカルヘッダーの位置順）で照合する検査情報です。
pub(super) struct Entry {
	/// 7z.dll が ZIP 項目を報告する中央ディレクトリでの位置です。
	pub(super) order: usize,
	/// 本文の復号が必要な項目です。
	pub(super) encrypted: bool,
	/// ZIP の AES 方式で CRC を使用しない AE-2 のときだけ真です。
	pub(super) authenticated: bool,
	/// UNIX または DOS の属性によるディレクトリ指定です。
	pub(super) directory: bool,
	/// 中央ディレクトリに記録された展開サイズ（byte）です。
	pub(super) size: u64,
	/// 展開した本文の CRC32 です。
	pub(super) crc: u32,
}

/// 名前を DLL に渡す前に、ローカルヘッダーと元のバイト列で照合するための情報です。
struct Header {
	/// ローカルヘッダーの先頭位置（byte）です。
	offset: u64,
	/// 本文の格納サイズ（byte）です。
	compressed: u64,
	/// 文字コード等のフラグと圧縮方式を合わせた 4 byte です。
	flags_method: u32,
	/// AES 指定時にローカルと中央で比較する 0x9901 追加欄です。
	aes: Option<[u8; 7]>,
	/// NUL の混入と空名を検査した、文字コード変換前の名前です。
	name: Vec<u8>,
	/// デコード時にも照合する展開情報です。
	entry: Entry,
}

//------------------------------------------------------------------------------
/** 可変長のレコードから指定位置の固定長フィールドを読みます。途中で切れていたら拒否します。 */
//------------------------------------------------------------------------------
fn field<const N: usize>(bytes: &[u8], start: usize) -> io::Result<[u8; N]> {
	bytes
		.get(start..)
		.and_then(|tail| tail.first_chunk())
		.copied()
		.ok_or_else(invalid)
}

//------------------------------------------------------------------------------
/** 終端レコードで分割書庫を排除し、中央ディレクトリの開始位置と項目数を取得します。 */
//------------------------------------------------------------------------------
fn directory(file: &mut File) -> io::Result<(u64, u64, usize)> {
	let length = file.metadata()?.len();
	let start = length.saturating_sub(SEARCH_LIMIT as u64);
	let mut tail = vec![0; (length - start) as usize];
	file.seek(SeekFrom::Start(start))?;
	file.read_exact(&mut tail)?;
	// コメントに署名が現れた場合に備え、宣言された末尾と実際のファイル長を照合する。
	let at = tail
		.windows(END_LENGTH)
		.enumerate()
		.rev()
		.find(|(i, record)| {
			record.starts_with(b"PK\x05\x06")
				&& *i + END_LENGTH + usize::from(u16::from_le_bytes([record[20], record[21]]))
					== tail.len()
		})
		.map(|(i, _)| i)
		.ok_or_else(invalid)?;
	let end = &tail[at..];
	// 複数のディスクにまたがる項目は全体を検査できない。
	if end[4..8] != [0; 4] || end[8..10] != end[10..12] {
		return Err(invalid());
	}
	let mut boundary = start + at as u64;
	let mut count = u64::from(u16::from_le_bytes(field(end, 10)?));
	let mut size = u64::from(u32::from_le_bytes(field(end, 12)?));
	let mut offset = u64::from(u32::from_le_bytes(field(end, 16)?));
	// ZIP64 は通常の終端の直前に 20 byte のロケーターを置く。
	if let Some(position) = boundary.checked_sub(20) {
		let mut locator = [0; 20];
		file.seek(SeekFrom::Start(position))?;
		file.read_exact(&mut locator)?;
		// 大きな位置や件数が記録されていれば ZIP64 の値を使う。
		if locator.starts_with(b"PK\x06\x07") {
			boundary = u64::from_le_bytes(field(&locator, 8)?);
			let mut record = [0; 56];
			file.seek(SeekFrom::Start(boundary))?;
			file.read_exact(&mut record)?;
			let record_size = u64::from_le_bytes(field(&record, 4)?);
			// ZIP64 終端も一枚のディスクに収まり、ロケーター直前で終了することを確認する。
			if locator[4..8] != [0; 4]
				|| locator[16..] != [1, 0, 0, 0]
				|| !record.starts_with(b"PK\x06\x06")
				|| record[16..24] != [0; 8]
				|| record[24..32] != record[32..40]
				|| record_size < 44
				|| position
					.checked_sub(record_size)
					.and_then(|n| n.checked_sub(12))
					!= Some(boundary)
			{
				return Err(invalid());
			}
			count = u64::from_le_bytes(field(&record, 32)?);
			size = u64::from_le_bytes(field(&record, 40)?);
			offset = u64::from_le_bytes(field(&record, 48)?);
		}
	}
	// 項目数の上限と中央ディレクトリの範囲を確定するまで確保を行わない。
	if count > ITEM_LIMIT as u64
		|| offset.checked_add(size) != Some(boundary)
		|| (count == 0 && boundary != 0)
	{
		return Err(invalid());
	}
	Ok((offset, boundary, count as usize))
}

//------------------------------------------------------------------------------
/** ZIP64 の拡張欄が必要な値だけを指定順に補い、不足・範囲外では項目全体を拒否します。 */
//------------------------------------------------------------------------------
fn sizes(fixed: &[u8], mut extra: &[u8]) -> io::Result<[u64; 3]> {
	let mut values = [
		u64::from(u32::from_le_bytes(field(fixed, 24)?)),
		u64::from(u32::from_le_bytes(field(fixed, 20)?)),
		u64::from(u32::from_le_bytes(field(fixed, 42)?)),
	];
	// 通常の ZIP では任意の拡張フィールドの解釈を必要としない。
	if !values.contains(&u64::from(u32::MAX)) {
		return Ok(values);
	}
	// 識別子 1 の ZIP64 拡張欄が見つかるまで、宣言した長さの範囲だけを進める。
	while !extra.is_empty() {
		let id = u16::from_le_bytes(field(extra, 0)?);
		let length = usize::from(u16::from_le_bytes(field(extra, 2)?));
		let mut data = extra.get(4..4 + length).ok_or_else(invalid)?;
		// 元のフィールドが全ビット 1 のときだけ対応する 8 byte が存在する。
		if id == 1 {
			// 展開サイズ、圧縮サイズ、ヘッダー位置の順に値を読み出す。
			for value in &mut values {
				// 32 bit 欄に収まっている値はそのまま保持する。
				if *value == u64::from(u32::MAX) {
					*value = u64::from_le_bytes(field(data, 0)?);
					data = &data[8..];
				}
			}
			return Ok(values);
		}
		extra = &extra[4 + length..];
	}
	Err(invalid())
}

//------------------------------------------------------------------------------
/** AES 方式の追加欄を検査し、版、ベンダー、鍵長、実際の圧縮方式を含む 7 バイトを返します。 */
//------------------------------------------------------------------------------
fn aes_field(mut extra: &[u8]) -> io::Result<[u8; 7]> {
	let mut found = None;
	// AES 方式の識別子 0x9901 が一件だけ含まれることを確認する。
	while !extra.is_empty() {
		let id = u16::from_le_bytes(field(extra, 0)?);
		let length = usize::from(u16::from_le_bytes(field(extra, 2)?));
		let data = extra.get(4..4 + length).ok_or_else(invalid)?;
		// 予約された版、ベンダー、鍵長の指定を通常の AE-2 として扱わない。
		if id == 0x9901 {
			// 複数の指定があると DLL 側の解釈と検査結果が異なる可能性がある。
			if found.is_some() || !matches!(data, [1 | 2, 0, b'A', b'E', 1..=3, _, _]) {
				return Err(invalid());
			}
			found = Some(field(data, 0)?);
		}
		extra = &extra[4 + length..];
	}
	found.ok_or_else(invalid)
}

//------------------------------------------------------------------------------
/** 中央ディレクトリの order 番目を検査し、変換前の名前と本文の照合情報を返します。 */
//------------------------------------------------------------------------------
fn header(
	reader: &mut BufReader<&mut File>,
	budget: &mut usize,
	order: usize,
) -> io::Result<Header> {
	let mut fixed = [0; 46];
	reader.read_exact(&mut fixed)?;
	let flags_method = u32::from_le_bytes(field(&fixed, 8)?);
	let attrs = u32::from_le_bytes(field(&fixed, 38)?);
	let kind = attrs >> 28;
	let length = usize::from(u16::from_le_bytes(field(&fixed, 28)?));
	// リンク・特殊ファイル・再解析ポイント・ヘッダーの隠蔽・PKWARE 強力暗号・分割は拒否する。
	if !fixed.starts_with(b"PK\x01\x02")
		|| fixed[34..36] != [0; 2]
		|| !matches!(kind, 0 | 4 | 8)
		|| attrs & 0x400 != 0
		|| flags_method & 0x2040 != 0
		|| length == 0
	{
		return Err(invalid());
	}
	*budget = budget.checked_sub(length).ok_or_else(invalid)?;
	let mut name = vec![0; length];
	reader.read_exact(&mut name)?;
	// C 文字列で途中までしか見えない名前と、UTF-8 指定に反する名前を認めない。
	if name.contains(&0) || (flags_method & 0x0800 != 0 && std::str::from_utf8(&name).is_err()) {
		return Err(invalid());
	}
	let mut extra = vec![0; usize::from(u16::from_le_bytes(field(&fixed, 30)?))];
	reader.read_exact(&mut extra)?;
	reader.seek_relative(i64::from(u16::from_le_bytes(field(&fixed, 32)?)))?;
	let [size, compressed, offset] = sizes(&fixed, &extra)?;
	let directory = kind == 4 || attrs & 0x10 != 0;
	let crc = u32::from_le_bytes(field(&fixed, 16)?);
	let encrypted = flags_method & 1 != 0;
	let aes = (flags_method >> 16 == 99)
		.then(|| aes_field(&extra))
		.transpose()?;
	let authenticated = aes.is_some_and(|data| data[0] == 2);
	// AES の指定には暗号化フラグを要求し、AE-2 で無効な CRC 欄の流用を防ぐ。
	if (aes.is_some() && !encrypted) || (authenticated && crc != 0) {
		return Err(invalid());
	}
	// 空ファイルに対する不正な CRC も本文を読む前に検査する。
	if size > tgz::DATA_LIMIT || (directory && size != 0) || (size == 0 && crc != 0) {
		return Err(invalid());
	}
	Ok(Header {
		offset,
		compressed,
		flags_method,
		aes,
		name,
		entry: Entry {
			order,
			encrypted,
			authenticated,
			directory,
			size,
			crc,
		},
	})
}

//------------------------------------------------------------------------------
/**
 * ワーカー内の検査済みハンドルで、ヘッダーと本文の領域を照合します。
 *
 * # Returns
 *
 * ローカルヘッダー順の検査情報です。入力位置を先頭へ戻してから返します。
 *
 * # Errors
 *
 * 中央・ローカルの名前やフラグの不一致、重なり、
 * 不正な属性、上限超過、読み取り失敗で処理を中止し、不完全な情報は返しません。
 */
//------------------------------------------------------------------------------
pub(super) fn inspect(file: &mut File) -> io::Result<Vec<Entry>> {
	let (offset, boundary, count) = directory(file)?;
	let mut reader = BufReader::with_capacity(64 * 1024, file);
	reader.seek(SeekFrom::Start(offset))?;
	let mut headers = Vec::with_capacity(count);
	let mut budget = NAME_LIMIT;
	let mut remaining = tgz::DATA_LIMIT;
	// 宣言した件数だけ読み、名前と展開量の累計を制限する。
	for order in 0..count {
		let next = header(&mut reader, &mut budget, order)?;
		remaining = remaining.checked_sub(next.entry.size).ok_or_else(invalid)?;
		headers.push(next);
	}
	// 件数の少なすぎる偽の終端や、終端を越えて続く中央ディレクトリを拒否する。
	if reader.stream_position()? != boundary {
		return Err(invalid());
	}
	headers.sort_unstable_by_key(|header| header.offset);
	let mut checked = Vec::with_capacity(count);
	let mut position = 0;
	let mut data_end = 0;
	let mut name = Vec::new();
	reader.rewind()?;
	// ローカルヘッダーを先頭から照合し、同一の本文を複数回参照する重複や重なりを拒否する。
	for header in headers {
		// 前のヘッダーと本文の領域に次の項目が入らないことを確認する。
		if header.offset < data_end || header.offset >= offset {
			return Err(invalid());
		}
		reader.seek_relative(i64::try_from(header.offset - position).map_err(|_| invalid())?)?;
		let mut local = [0; 30];
		reader.read_exact(&mut local)?;
		name.resize(usize::from(u16::from_le_bytes(field(&local, 26)?)), 0);
		reader.read_exact(&mut name)?;
		let extra = u64::from(u16::from_le_bytes(field(&local, 28)?));
		position = header.offset + 30 + name.len() as u64;
		// 名前と解釈にかかわるフラグ、圧縮方式、本文の末尾を照合する。
		if !local.starts_with(b"PK\x03\x04")
			|| name != header.name
			|| u32::from_le_bytes(field(&local, 6)?) != header.flags_method
			|| position + extra > offset
			|| header.compressed > offset - position - extra
		{
			return Err(invalid());
		}
		data_end = position + extra + header.compressed;
		// ヘッダーの食い違いで本文の認証方式や圧縮方式が変わることを防ぐ。
		if let Some(expected) = header.aes {
			let mut local_extra = vec![0; extra as usize];
			reader.read_exact(&mut local_extra)?;
			position += extra;
			// 中央ディレクトリで検査した追加欄のみを復号時に許可する。
			if aes_field(&local_extra)? != expected {
				return Err(invalid());
			}
		}
		checked.push(header.entry);
	}
	reader.rewind()?;
	Ok(checked)
}

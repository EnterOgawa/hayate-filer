//------------------------------------------------------------------------------
/*!
 * - ファイル: listing.rs
 * - 概要: FTP の MLSD と LIST から項目名、種類、権限を取得します。
 * - バージョン: 01.04.00
 * - 作成日: 2026/12/18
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

use super::{Channel, Entry, filename, unix_mode, wire};
use std::{
	io::{self, BufReader},
	sync::atomic::AtomicBool,
	time::Instant,
};

/// 複数の一覧を同時に保持する間のメモリー使用量を制限するための最大項目数です。
pub(in crate::win32::ftp) const MAX_ITEMS: usize = 100_000;
/// 行末と無視する行も含めた一覧の受信上限です。
pub(in crate::win32::ftp) const MAX_BYTES: usize = 32 << 20;

//------------------------------------------------------------------------------
/** 解析不能または一部が欠落した一覧を示します。サーバーから受け取った文字列は含めません。 */
//------------------------------------------------------------------------------
fn invalid() -> io::Error {
	io::ErrorKind::InvalidData.into()
}

//------------------------------------------------------------------------------
/**
 * MLSD の一行 line から名前、種類、サイズ、権限、識別子と更新日時を取り出します。
 * 現在位置と親は省き、必須属性や名前を確定できない場合は行全体を拒否します。
 * UNIX.mode が有効なら種別付きの権限、なければ Perm の操作権限を保持します。
 * リンク先の名前、サイズ、操作権限からリンク先の種類を推測しません。
 */
//------------------------------------------------------------------------------
fn machine(line: &str) -> io::Result<Option<Entry>> {
	let (facts, name) = line.split_once(' ').ok_or_else(invalid)?;
	let mut kind = None;
	let mut size = None;
	let mut mode = None;
	let mut perm = None;
	let mut unique = None;
	let mut modified = None;
	// 属性順や大小文字の違いを許し、ファイル名の中の空白は解釈しない。
	for fact in facts.split_terminator(';') {
		let (key, value) = fact.split_once('=').ok_or_else(invalid)?;
		// 属性の重複を許して項目の種類やファイル長が変わることを防ぐ。
		if key.eq_ignore_ascii_case("type") && kind.replace(value).is_some() {
			return Err(invalid());
		}
		// サイズも一つだけ受け付け、ゼロや 4 GiB 以上の値を区別する。
		if key.eq_ignore_ascii_case("size")
			&& size
				.replace(value.parse::<u64>().map_err(|_| invalid())?)
				.is_some()
		{
			return Err(invalid());
		}
		// 一覧に含まれる権限と照合情報も、属性ごとに一つだけ受け付ける。
		if (key.eq_ignore_ascii_case("unix.mode") && mode.replace(value).is_some())
			|| (key.eq_ignore_ascii_case("perm") && perm.replace(value).is_some())
			|| (key.eq_ignore_ascii_case("unique") && unique.replace(value).is_some())
			|| (key.eq_ignore_ascii_case("modify") && modified.replace(value).is_some())
		{
			return Err(invalid());
		}
	}
	let kind = kind.ok_or_else(invalid)?;
	// cdir、pdir はディレクトリ自身の情報であり、子の操作対象にしない。
	if kind.eq_ignore_ascii_case("cdir") || kind.eq_ignore_ascii_case("pdir") {
		return Ok(None);
	}
	// UNIX.mode の未指定や解釈できない値を権限なしと取り違えない。
	let mode = mode
		.filter(|value| value.bytes().all(|byte| matches!(byte, b'0'..=b'7')))
		.and_then(|value| u32::from_str_radix(value, 8).ok())
		.filter(|&value| value <= 0o177777);
	let kind = machine_kind(kind, mode)?;
	// FTP の操作権限は Unix のモードと別形式で示す。明示された空の Perm も保持する。
	let permissions = mode.map(|mode| unix_mode(kind, mode)).or_else(|| {
		perm.filter(|value| value.bytes().all(|byte| byte.is_ascii_alphabetic()))
			.map(|value| format!("Perm={value}"))
	});
	// 属性の並び順に依存せず、値に使えない区切り文字で二つの照合情報を区別する。
	let revision = unique.or(modified).map(|_| {
		format!(
			"{};{}",
			unique.unwrap_or_default(),
			modified.unwrap_or_default()
		)
	});
	entry(name, kind, size, permissions, revision)
}

//------------------------------------------------------------------------------
/**
 * MLSD の type 属性 kind と任意の Unix モード mode から Unix 表記用の種別を返します。
 * 未知の Unix 固有種別は '?' で保持し、解析対象外の形式はエラーにします。
 * Unix モードが特殊項目を明示した場合は type=file であってもその種類を保持します。
 */
//------------------------------------------------------------------------------
fn machine_kind(kind: &str, mode: Option<u32>) -> io::Result<char> {
	// ディレクトリの標準表記はそのまま保持する。
	if kind.eq_ignore_ascii_case("dir") {
		return Ok('d');
	}
	// 通常の Unix 権限ビットだけの報告では標準の file 種別を使用する。
	if kind.eq_ignore_ascii_case("file") {
		return Ok(match mode.unwrap_or_default() & 0o170000 {
			0o010000 => 'p',
			0o020000 => 'c',
			0o040000 => 'd',
			0o060000 => 'b',
			0o120000 => 'l',
			0o140000 => 's',
			_ => '-',
		});
	}
	// Unix 固有の表記を識別し、種別の後ろのリンク先や装置番号は名前として扱わない。
	let (prefix, specific) = kind.split_once('=').ok_or_else(invalid)?;
	// 知らない形式は項目名の競合判定に使える一覧として確定しない。
	if !prefix.eq_ignore_ascii_case("os.unix") || specific.is_empty() {
		return Err(invalid());
	}
	let (specific, _) = specific.split_once([':', '-']).unwrap_or((specific, ""));
	// OS 固有の未知項目も名前の競合判定に残し、通常ファイルとしては扱わない。
	Ok(match specific.to_ascii_lowercase().as_str() {
		"slink" | "symlink" => 'l',
		"chr" | "char" => 'c',
		"blk" | "block" => 'b',
		"fifo" => 'p',
		"socket" => 's',
		_ => '?',
	})
}

//------------------------------------------------------------------------------
/** LIST の先頭にある一つの固定項目を読み、rest を次の項目へ進めます。項目が欠けていれば失敗します。 */
//------------------------------------------------------------------------------
fn field<'a>(rest: &mut &'a str) -> io::Result<&'a str> {
	let (word, tail) = rest
		.trim_ascii_start()
		.split_once([' ', '\t'])
		.ok_or_else(invalid)?;
	*rest = tail;
	Ok(word)
}

//------------------------------------------------------------------------------
/** UNIX と Windows の LIST を読みます。表示専用の合計行は省き、名前を確定できない形式は拒否します。 */
//------------------------------------------------------------------------------
fn traditional(line: &str) -> io::Result<Option<Entry>> {
	let mut rest = line;
	let first = field(&mut rest)?;
	// UNIX の合計行をファイルとして扱わない。
	if first == "total" && rest.trim_ascii().parse::<u64>().is_ok() {
		return Ok(None);
	}
	// UNIX の権限文字列と Windows の日付を区別し、固定項目の後ろを一つの名前として保持する。
	match first.chars().next() {
		Some(kind @ ('-' | 'd' | 'l' | 'p' | 'c' | 'b' | 's')) if first.len() >= 10 => {
			unix(first, kind, rest)
		}
		Some('0'..='9') if first.contains(['-', '/']) => {
			let time = field(&mut rest)?;
			// 想定した時刻欄がなければ列の位置を推測しない。
			if !time.contains(':') {
				return Err(invalid());
			}
			let marker = field(&mut rest)?;
			let dir = marker.eq_ignore_ascii_case("<DIR>");
			// サイズ欄がディレクトリの表示になっている場合は数値に変換しない。
			let size = if dir {
				None
			} else {
				Some(marker.parse::<u64>().map_err(|_| invalid())?)
			};
			entry(
				rest.trim_ascii_start(),
				// DOS 形式のフォルダ印を一覧共通の種別に変換する。
				if dir { 'd' } else { '-' },
				size,
				None,
				Some(format!("{first} {time}")),
			)
		}
		_ => Err(invalid()),
	}
}

//------------------------------------------------------------------------------
/**
 * 権限欄 mode、項目種別 kind、残りの欄 rest から Unix 形式の一行を解析します。
 * 欄の不足や曖昧な名前では失敗し、未通知の権限は空欄にします。
 * リンク先の表示文字列は保持せず、リンク自体の長さは転送量に含めません。
 */
//------------------------------------------------------------------------------
fn unix(mode: &str, kind: char, mut rest: &str) -> io::Result<Option<Entry>> {
	// リンク数、所有者、グループを読み飛ばす。
	for _ in 0..3 {
		field(&mut rest)?;
	}
	let length = field(&mut rest)?;
	// デバイスでは長さの代わりに、コンマで区切った二つの装置番号が並ぶことがある。
	let size = if matches!(kind, 'c' | 'b')
		&& let Some((major, minor)) = length.split_once(',')
	{
		// コンマの後に欄区切りがある形式だけ、次の欄を副番号として読む。
		let minor = if minor.is_empty() {
			field(&mut rest)?
		} else {
			minor
		};
		major.parse::<u64>().map_err(|_| invalid())?;
		minor.parse::<u64>().map_err(|_| invalid())?;
		None
	} else {
		Some(length.parse::<u64>().map_err(|_| invalid())?)
	};
	// 表示される月、日、時刻または年はサーバー上の表記のまま再照合する。
	let revision = format!(
		"{} {} {}",
		field(&mut rest)?,
		field(&mut rest)?,
		field(&mut rest)?
	);
	// 矢印が複数なら、目的のリンク名を確定できないので一覧を拒否する。
	let name = if kind == 'l' {
		let (name, target) = rest.split_once(" -> ").ok_or_else(invalid)?;
		// 区切りの後ろにリンク先がなければ既知の一覧形式として扱えない。
		if target.is_empty() || target.contains(" -> ") {
			return Err(invalid());
		}
		name
	} else {
		rest
	};
	// ACL 等の付記は除き、Unix の権限として解釈できる先頭 10 文字だけを保持する。
	let permissions = mode.get(..10).filter(|mode| {
		matches!(
			mode.as_bytes(),
			[
				_,
				b'r' | b'-',
				b'w' | b'-',
				b'x' | b's' | b'S' | b'-',
				b'r' | b'-',
				b'w' | b'-',
				b'x' | b's' | b'S' | b'-',
				b'r' | b'-',
				b'w' | b'-',
				b'x' | b't' | b'T' | b'-',
			]
		)
	});
	entry(
		name,
		kind,
		size,
		permissions.map(str::to_owned),
		Some(revision),
	)
}

//------------------------------------------------------------------------------
/**
 * 名前 name、種類 kind、バイト数 size、権限 permissions と照合情報 revision を一覧の一件にします。
 * 現在位置と親は省き、単一名称として扱えないときは失敗します。
 * 通常ファイルだけに転送可否とサイズを設定し、権限の所有権を結果へ移します。
 */
//------------------------------------------------------------------------------
fn entry(
	name: &str,
	kind: char,
	size: Option<u64>,
	permissions: Option<String>,
	revision: Option<String>,
) -> io::Result<Option<Entry>> {
	// 親への移動は専用操作に任せる。
	if matches!(name, "." | "..") {
		return Ok(None);
	}
	filename("LIST", name).map_err(|_| invalid())?;
	Ok(Some(Entry {
		name: name.to_owned(),
		dir: kind == 'd',
		size: size.filter(|_| kind == '-'),
		link: kind == 'l',
		permissions,
		revision,
		transferable: kind == '-',
	}))
}

//------------------------------------------------------------------------------
/**
 * 平文または暗号化済みの data を所有し stage の一覧を順番に読みます。
 * EOF で接続を閉じ、制御側の完了確認は呼び出し側に任せます。
 * stop や読取失敗、上限超過、解釈不能な行のときはそれまでの全項目を破棄します。
 */
//------------------------------------------------------------------------------
pub(super) fn receive(
	data: Channel,
	stage: &'static str,
	stop: &AtomicBool,
) -> io::Result<Vec<Entry>> {
	let mut reader = BufReader::new(data);
	let mut entries = Vec::new();
	let mut bytes = Vec::new();
	let mut total = 0;
	// 各行を個別に制限しながら、データ接続の末尾か失敗まで読む。
	loop {
		let n = wire::line(
			&mut reader,
			&mut bytes,
			stage,
			stop,
			Instant::now() + wire::IDLE,
		)?;
		// 完了応答を確認できるよう制御側へ戻す。
		if n == 0 {
			return Ok(entries);
		}
		total += n;
		// 同名のファイルを見落とすおそれがあるため上限までの部分結果は返さない。
		if total > MAX_BYTES {
			return Err(wire::error(stage, io::ErrorKind::FileTooLarge));
		}
		// 空行は項目数には含めず、バイト数の制限だけに含める。
		if bytes.is_empty() {
			continue;
		}
		let line = std::str::from_utf8(&bytes)
			.map_err(|_| wire::error(stage, io::ErrorKind::InvalidData))?;
		// 成功した命令の形式だけを解釈し、壊れた一覧を別形式で読み替えない。
		let parsed = if stage == "MLSD" {
			machine(line)
		} else {
			traditional(line)
		};
		// 行単位のエラーには受信内容を含めずコマンド名を添える。
		if let Some(entry) = parsed.map_err(|e| wire::error(stage, e.kind()))? {
			// 追加によって項目の上限を超える場合はここまでの取得結果も無効にする。
			if entries.len() >= MAX_ITEMS {
				return Err(wire::error(stage, io::ErrorKind::FileTooLarge));
			}
			entries.push(entry);
		}
	}
}

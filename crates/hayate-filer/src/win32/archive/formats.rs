//------------------------------------------------------------------------------
/*!
 * - ファイル: formats.rs
 * - 概要: ZIP、TAR 系、単一ストリームなどの一覧・選択コピー・展開を行います。
 * - バージョン: 01.02.00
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

mod library;
mod reader;
mod seven_read;
mod zip;

pub(super) use library::{Library, symbol};

use std::{
	fs::{self, File},
	io::{self, BufReader, Read},
	path::Path,
};

use flate2::read::MultiGzDecoder;

use super::{ITEM_LIMIT, Member, other, single, tgz};

//------------------------------------------------------------------------------
/**
 * ワーカーで書庫を読み、暗黙の親フォルダと選択照合用の指紋を含む一覧を返します。
 *
 * # Arguments
 *
 * - `path`: 操作開始時の書庫の絶対パス。
 *
 * # Errors
 *
 * 読み取り、指紋計算、形式・パス・容量の検査に失敗した場合、入力を変更せず
 * 部分的な一覧も返しません。単一ストリームは終端まで読んでサイズを確定します。
 */
//------------------------------------------------------------------------------
pub(super) fn contents(path: &Path) -> io::Result<Vec<Member>> {
	let mut input = tgz::open(path)?;
	let digest = tgz::fingerprint(&mut input)?;
	let mut listing = tgz::Listing::default();
	scan(path, &mut input, Target::List(&mut listing))?;
	Ok(listing.finish(digest))
}

//------------------------------------------------------------------------------
/**
 * 一覧を取得した書庫から選択項目とその子孫を、内部階層を保持して取り出します。
 *
 * # Arguments
 *
 * - `path`: 一覧の取得元の絶対パス。
 * - `items`: 同じ指紋を持つ選択済みの一覧項目。
 * - `destination`: 呼び出し元が排他的に所有する空の作業フォルダの絶対パス。
 *
 * # Returns
 *
 * 全選択を取り出すと成功します。
 *
 * # Errors
 *
 * 書庫が変わった場合は書き込みを開始しません。検査や読み書きの失敗時には、
 * 作業フォルダの途中結果を呼び出し側で破棄します。元の書庫は変更しません。
 */
//------------------------------------------------------------------------------
pub(super) fn copy_members(path: &Path, items: &[Member], destination: &Path) -> io::Result<()> {
	let first = items.first().ok_or(io::ErrorKind::InvalidInput)?;
	let mut input = tgz::open(path)?;
	// 同じファイルハンドルで指紋を照合し、読み取り終了まで書き換え・削除を共有しない。
	if items
		.iter()
		.any(|item| item.fingerprint != first.fingerprint)
		|| tgz::fingerprint(&mut input)? != first.fingerprint
	{
		return Err(io::Error::new(
			io::ErrorKind::InvalidData,
			"一覧取得時と書庫の内容が異なります。",
		));
	}
	let output = tgz::Output::new(destination, Some(items))?;
	scan(path, &mut input, Target::Export(output))
}

//------------------------------------------------------------------------------
/**
 * ワーカーで書庫全体を展開して、元の書庫と同じフォルダへ上書きせずに確定します。
 *
 * # Arguments
 *
 * - `path`: 元の書庫の絶対パス。
 * - `name`: 対応する拡張子を取り除いた展開先名。
 * - `stage`: 書庫と同じ親にある呼び出し元専用の作業フォルダ。
 *
 * # Returns
 *
 * 単一ストリームは通常ファイル、複数項目を格納できる書庫はフォルダとして確定します。
 *
 * # Errors
 *
 * 形式不正、破損、競合、上限超過、読み書きの失敗時は確定しません。元の書庫と
 * 既存の出力を保持し、作業フォルダは成功時・失敗時とも呼び出し側で回収します。
 */
//------------------------------------------------------------------------------
pub(super) fn extract(path: &Path, name: &str, stage: &Path) -> io::Result<()> {
	let (stem, extension) = other(path).ok_or(io::ErrorKind::InvalidInput)?;
	// 指定名と書庫を対応付け、Windows のパスとして安全な一要素だけを確定先に使う。
	if name != stem || !tgz::valid(name) {
		return Err(invalid());
	}
	let destination = path.with_file_name(name);
	// 既存の出力があれば展開前に停止する。競合の最終検査は置換しない移動で行う。
	if destination.try_exists()? {
		return Err(io::ErrorKind::AlreadyExists.into());
	}
	let mut input = tgz::open(path)?;
	let content = stage.join("content");
	fs::create_dir(&content)?;
	let output = tgz::Output::new(&content, None)?;
	scan(path, &mut input, Target::Export(output))?;

	// 単一ストリームには書庫を囲むフォルダを追加しない。
	if single(extension) {
		tgz::move_new(&content.join(name), &destination)
	} else {
		tgz::commit(&content, &destination, name)
	}
}

/// 名前の検査・上限・選択の規則を共有する走査の出力先です。
enum Target<'a> {
	/// ファイルを作らずにサイズと階層を登録します。
	List(&'a mut tgz::Listing),
	/// 作業フォルダへ、選択された項目または書庫全体を作成します。
	Export(tgz::Output),
}

impl Target<'_> {
	//------------------------------------------------------------------------------
	/** 検査した内部相対名、種類、展開サイズを登録し、書き出す通常ファイルだけを新規作成します。 */
	//------------------------------------------------------------------------------
	fn open(&mut self, name: &str, directory: bool, size: u64) -> io::Result<Option<File>> {
		// 一覧の生成中、または選択されていない項目の場合は書き出し先を持たない。
		match self {
			Self::List(listing) => {
				listing.add(name, directory, size)?;
				Ok(None)
			}
			Self::Export(output) => output.open(name, directory, size),
		}
	}

	//------------------------------------------------------------------------------
	/** 書庫名から得た名前で単一ストリームを扱い、実サイズの上限と正常な終端を検査します。 */
	//------------------------------------------------------------------------------
	fn stream(&mut self, name: &str, mut input: impl Read) -> io::Result<()> {
		// 圧縮ヘッダーに元のファイル名が含まれていても、出力先には採用しない。
		if !tgz::valid(name) {
			return Err(invalid());
		}
		let mut limited = input.by_ref().take(tgz::DATA_LIMIT);
		// 展開サイズが未記録のため、読み取り量を制限して実測し、一覧に反映する。
		match self {
			Self::List(listing) => {
				let size = io::copy(&mut limited, &mut io::sink())?;
				listing.add(name, false, size)?;
			}
			Self::Export(output) => {
				let mut file = output.open(name, false, 0)?.ok_or_else(invalid)?;
				io::copy(&mut limited, &mut file)?;
			}
		}
		// 上限ちょうどで停止した場合も、次のバイトが存在しないことを検証する。
		if input.read(&mut [0])? != 0 {
			return Err(invalid());
		}
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** 開いた書庫を拡張子に対応する方式だけで走査し、全項目の処理後に選択漏れも検査します。 */
//------------------------------------------------------------------------------
fn scan(path: &Path, input: &mut File, mut target: Target<'_>) -> io::Result<()> {
	let (name, extension) = other(path).ok_or(io::ErrorKind::InvalidInput)?;
	// TAR 系は外側の圧縮方式によらず、TGZ と同じ TAR ヘッダー・終端検査を使う。
	match extension {
		"tar" => tgz::scan(BufReader::new(input), |n, d, s| target.open(n, d, s))?,
		"gz" => target.stream(name, MultiGzDecoder::new(BufReader::new(input)))?,
		"7z" | "rar" | "lzh" | "lha" | "cab" | "iso" => {
			// 7z.dll には出力状態の所有権を渡し、この呼び出し内で選択漏れまで検査する。
			return seven_read::entries(input, extension, target);
		}
		"zip" => return reader::entries(input, target),
		_ => reader::stream(input, extension, |stream| {
			// 同じ圧縮方式でも複合拡張子の場合だけ TAR の解釈を行う。
			if single(extension) {
				target.stream(name, stream)
			} else {
				tgz::scan(stream, |n, d, s| target.open(n, d, s))
			}
		})?,
	}
	// 選択が無効なまま途中結果を確定しない。
	if let Target::Export(output) = target {
		output.finish()?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 入力の形式、展開量、項目の検査に失敗したことを通知します。 */
//------------------------------------------------------------------------------
fn invalid() -> io::Error {
	io::Error::new(
		io::ErrorKind::InvalidData,
		"書庫が破損しているか、未対応の形式、危険な項目または展開上限の超過があります。",
	)
}

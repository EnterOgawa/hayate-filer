//------------------------------------------------------------------------------
/*!
 * - ファイル: compress.rs
 * - 概要: ZIP、7z、TAR 系と単一ストリームの圧縮対象を検査し、書庫を確定します。
 * - バージョン: 01.04.00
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

mod seven_write;
mod writer;

use std::{
	ffi::OsString,
	fs::{self, File, Metadata, OpenOptions},
	io,
	os::windows::fs::{MetadataExt, OpenOptionsExt},
	path::{Path, PathBuf},
};

use windows_sys::Win32::Storage::FileSystem::{
	FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
	FILE_SHARE_READ,
};

use super::{ITEM_LIMIT, tgz};
use crate::zip_settings::ZipSettings;

/// 共通の走査から、検査が済んだ項目だけを形式別の書き込み処理へ渡します。
trait ItemWriter {
	//------------------------------------------------------------------------------
	/** 内部相対名と開いた入力を借りて一項目を登録します。失敗時は書庫全体を中止します。 */
	//------------------------------------------------------------------------------
	fn add(&mut self, name: &str, source: &File, metadata: &Metadata) -> io::Result<()>;
}

/// 子孫の出力が終わるまで保持する一階層分の列挙状態です。
struct Folder {
	/// 走査中のフォルダを再解析ポイントに差し替えられないよう、削除と書き込みを共有しません。
	_guard: File,
	/// この階層でまだ書き込んでいない項目です。
	children: fs::ReadDir,
	/// この階層までの格納名です。ルートを省略する場合に限り空です。
	name: String,
}

//------------------------------------------------------------------------------
/** 対象の形式、名前、種類または数量の検査に失敗したことを返します。 */
//------------------------------------------------------------------------------
fn invalid() -> io::Error {
	io::Error::new(
		io::ErrorKind::InvalidInput,
		"圧縮対象の形式、パス、項目数またはサイズが無効です。",
	)
}

//------------------------------------------------------------------------------
/**
 * 指定した絶対パスの項目をリンク先へ移動せずに開き、実際の属性と共に返します。
 * 再解析ポイントや特殊ファイルは拒否します。ハンドル保持中は書き込みと削除を共有しません。
 */
//------------------------------------------------------------------------------
fn open(path: &Path) -> io::Result<(File, Metadata)> {
	let source = OpenOptions::new()
		.read(true)
		.share_mode(FILE_SHARE_READ)
		.custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
		.open(path)?;
	let metadata = source.metadata()?;
	// 項目が開く直前にリンクに置き換わった場合も、その先のデータを読み出さない。
	if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
		|| !(metadata.is_file() || metadata.is_dir())
	{
		return Err(invalid());
	}
	Ok((source, metadata))
}

//------------------------------------------------------------------------------
/** 通常ファイルの本文の byte 数を返します。フォルダの管理領域は書庫へ記録しません。 */
//------------------------------------------------------------------------------
fn payload_size(metadata: &Metadata) -> u64 {
	// ファイルシステムがフォルダに非ゼロのサイズを返す場合も本文を持たせない。
	if metadata.is_dir() { 0 } else { metadata.len() }
}

//------------------------------------------------------------------------------
/**
 * 開いた一項目を登録し、フォルダの場合は子孫を列挙する状態を返します。
 * 空の名前は単一フォルダのルート省略を表します。失敗時は書庫全体を中止します。
 */
//------------------------------------------------------------------------------
fn add_item(
	listing: &mut tgz::Listing,
	writer: &mut dyn ItemWriter,
	path: &Path,
	(source, metadata): (File, Metadata),
	name: String,
) -> io::Result<Option<Folder>> {
	// フォルダに区切りが追加されても展開側のパス長と階層数の上限を超えないようにする。
	if metadata.is_dir() && (name.len() >= 32_767 || name.split('/').count() >= 256) {
		return Err(invalid());
	}
	// ルートを省略する場合も、子孫の列挙中は親のハンドルを保持する。
	if !name.is_empty() {
		listing.add(&name, metadata.is_dir(), payload_size(&metadata))?;
		writer.add(&name, &source, &metadata)?;
	}
	// 通常ファイルの本文は登録時に出力するか、書き込み側が入力のハンドルを保持する。
	if !metadata.is_dir() {
		return Ok(None);
	}
	Ok(Some(Folder {
		_guard: source,
		children: fs::read_dir(path)?,
		name,
	}))
}

//------------------------------------------------------------------------------
/**
 * 選択した一項目と子孫を、階層の深さに依存する再帰呼び出しを避けて登録します。
 * 入力や出力の失敗時は列挙用のハンドルを解放し、書庫の確定を中止します。
 */
//------------------------------------------------------------------------------
fn append(
	listing: &mut tgz::Listing,
	writer: &mut dyn ItemWriter,
	path: &Path,
	source: (File, Metadata),
	name: &str,
) -> io::Result<()> {
	let mut pending = Vec::new();
	// フォルダの場合だけ、列挙中の階層を保持する。
	if let Some(root) = add_item(listing, writer, path, source, name.to_owned())? {
		pending.push(root);
	}
	// 一つずつ子を取り出し、最上位の列挙を終えるか失敗するまで深さ優先で進める。
	while let Some(folder) = pending.last_mut() {
		// 子のないフォルダも記録済み。列挙を終えた階層のハンドルを解放する。
		let Some(child) = folder.children.next() else {
			pending.pop();
			continue;
		};
		let child = child?.path();
		let part = component(&child)?;
		// 単一フォルダの省略時は、先頭に区切り文字を入れず子を直下に並べる。
		let relative = if folder.name.is_empty() {
			part.to_owned()
		} else {
			format!("{}/{part}", folder.name)
		};
		// 列挙のためのスタックには、次に辿るフォルダだけを積む。
		if let Some(next) = add_item(listing, writer, &child, open(&child)?, relative)? {
			pending.push(next);
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 書庫へ格納できる末尾の名前を借用し、復元できない Windows 名は拒否します。 */
//------------------------------------------------------------------------------
fn component(path: &Path) -> io::Result<&str> {
	path.file_name()
		.and_then(|name| name.to_str())
		.filter(|name| tgz::valid(name))
		.ok_or_else(invalid)
}

//------------------------------------------------------------------------------
/**
 * ワーカーで選択全体を一件の書庫にまとめ、全項目と終端の出力に成功した場合だけ移動します。
 * 先頭の項目名から出力名を決め、単一ストリームでは元の拡張子を保存します。
 * ZIP は異なる親の項目も各末尾名で格納し、重複や作業領域の取り込みを拒否します。
 * 今回のパスワードを取得し、ZIP と 7z 以外の形式で指定された場合は書き込み前に中止します。
 * 同名なら複合拡張子の前に連番を付け、確定したファイル名を返します。
 * 不正な形式、入力、I/O エラーでは入力と既存出力を保持し、作業領域を呼び出し元に返します。
 */
//------------------------------------------------------------------------------
pub(super) fn create(
	paths: &[PathBuf],
	extension: &str,
	stage: &Path,
	options: ZipSettings,
) -> io::Result<OsString> {
	// パスワードを指定したときは対応する形式だけを 7z.dll に渡し、平文出力への切り替えを防ぐ。
	let password = super::password().map(super::Secret::new);
	let libarchive = match extension {
		"7z" => None,
		"zip" if password.is_some() => None,
		_ if password.is_some() => return Err(invalid()),
		"zip" => Some((c"zip", None)),
		"tar" => Some((c"paxr", None)),
		"tar.gz" | "tgz" => Some((c"paxr", Some(c"gzip"))),
		"tar.bz2" => Some((c"paxr", Some(c"bzip2"))),
		"tar.xz" => Some((c"paxr", Some(c"xz"))),
		"tar.zst" => Some((c"paxr", Some(c"zstd"))),
		"gz" => Some((c"raw", Some(c"gzip"))),
		"bz2" => Some((c"raw", Some(c"bzip2"))),
		"xz" => Some((c"raw", Some(c"xz"))),
		"zst" => Some((c"raw", Some(c"zstd"))),
		_ => return Err(invalid()),
	};
	let first = paths.first().ok_or_else(invalid)?;
	let parent = stage.parent().ok_or_else(invalid)?;
	// 出力は必ず先頭項目の隣に置く。別の親を許可した ZIP も各入力の実体を後続で照合する。
	if !stage.is_absolute()
		|| paths.len() > ITEM_LIMIT
		|| first.parent() != Some(parent)
		|| paths
			.iter()
			.any(|p| !p.is_absolute() || p.starts_with(stage))
	{
		return Err(invalid());
	}
	let first_name = component(first)?;
	let first_source = open(first)?;
	let directory = first_source.1.is_dir();
	let stream = super::single(extension);
	// 単一ストリームは階層や複数の名前を保持できない。
	if stream && (paths.len() != 1 || directory) {
		return Err(io::Error::new(
			io::ErrorKind::InvalidInput,
			"通常ファイルを1つ選択してください。",
		));
	}
	// フォルダ名の末尾や単一ストリームの拡張子は削らない。
	let base = if directory || stream {
		first_name
	} else {
		first
			.file_stem()
			.and_then(|stem| stem.to_str())
			.ok_or_else(invalid)?
	};
	// 拡張子を除いた出力名も、解凍時に安全な名前として復元できることを確認する。
	if !tgz::valid(base) {
		return Err(invalid());
	}
	component(&parent.join(format!("{base}.{extension}")))?;
	// 確定まで作業フォルダの差し替えを防ぐ。再解析ポイントに置き換わっていた場合も停止する。
	let (_stage_guard, attributes) = open(stage)?;
	// 同名の通常ファイルへの差し替えでも出力を開始しない。
	if !attributes.is_dir() {
		return Err(invalid());
	}
	let stage_path = fs::canonicalize(stage)?;
	let working = stage.join("content");
	let output = OpenOptions::new()
		.write(true)
		.create_new(true)
		.share_mode(0)
		.open(&working)?;
	// 書き込む前に一覧・展開と同じ上限、重複、名前の検査を適用する。
	let visit = |writer: &mut dyn ItemWriter| {
		let mut listing = tgz::Listing::default();
		let mut opened = Some(first_source);
		// 選択順に処理し、検査または書き込みに失敗した時点で書庫全体を中止する。
		for path in paths {
			let name = component(path)?;
			// 先頭項目は出力名の決定に使用したハンドルをそのまま使う。
			let source = match opened.take() {
				Some(first) => first,
				None => open(path)?,
			};
			// 大小文字や短い別名を介して作業フォルダ自身が選択されても取り込まない。
			if source.1.is_dir() && stage_path.starts_with(fs::canonicalize(path)?) {
				return Err(invalid());
			}
			// ルート省略は単一フォルダの ZIP だけに適用する。
			let omit = extension == "zip" && !options.include_root && paths.len() == 1 && directory;
			// 親を含めない設定では直下の項目を起点にする
			let root = if omit { "" } else { name };
			append(&mut listing, writer, path, source, root)?;
		}
		Ok(())
	};
	// DLL や書き込みの失敗では、別の方式で再試行せず作業領域ごと破棄する。
	match libarchive {
		Some((format, filter)) => writer::write(&output, format, filter, options.level, visit)?,
		None => {
			let zip_level = (extension == "zip").then_some(options.level);
			seven_write::write(&output, zip_level, password, visit)?;
		}
	}
	output.sync_all()?;
	drop(output);
	// 完成済みの一時ファイルを上書き禁止で確定する。競合しても再圧縮しない。
	let mut number = 1u64;
	// 未使用の名前で確定するか実際の書き込み障害が出るまで試す
	loop {
		// 初回だけ連番を付けない元の名前を試す
		let name = if number == 1 {
			format!("{base}.{extension}")
		} else {
			format!("{base} ({number}).{extension}")
		};
		let destination = parent.join(&name);
		component(&destination)?;
		match tgz::move_new(&working, &destination) {
			Ok(()) => return Ok(name.into()),
			Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
			// 同名のディレクトリをアクセス拒否として返す媒体もある。
			Err(error)
				if error.kind() == io::ErrorKind::PermissionDenied
					&& fs::symlink_metadata(&destination).is_ok_and(|m| m.is_dir()) => {}
			Err(error) => return Err(error),
		}
		number = number.checked_add(1).ok_or_else(invalid)?;
	}
}

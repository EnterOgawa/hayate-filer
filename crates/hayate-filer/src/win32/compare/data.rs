//------------------------------------------------------------------------------
/*!
 * - ファイル: data.rs
 * - 概要: 内蔵比較の入力検査、バイナリ差分の抽出とフォルダの再帰比較を行います。
 * - バージョン: 01.01.01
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

use std::collections::{BTreeMap, btree_map};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Storage::FileSystem::{
	FILE_ATTRIBUTE_DEVICE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
	FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
};

use super::text;

/// テキストへ復号する前に片側で保持できる最大バイト数です。
pub(super) const TEXT_LIMIT: u64 = 8 * 1024 * 1024;
// 一度に比較する片側のバイト数。次の読み込み前に中止要求を確認する。
const BLOCK_SIZE: usize = 128 * 1024;
// バイナリの一行に表示する差分の最大バイト数。
const ROW_BYTES: usize = 16;
// バイナリ差分とフォルダの結果をそれぞれ保持できる最大行数。
const ROW_LIMIT: usize = 100_000;
// 深い階層で同じ親の名前を多数の行が持つときも、結果の相対パスの総バイト数を制限する。
const PATH_BUDGET: usize = 128 * 1024 * 1024;
// デバイスとリンク先は比較しない。
const EXCLUDED: u32 = FILE_ATTRIBUTE_DEVICE | FILE_ATTRIBUTE_REPARSE_POINT;

/// 一行分の連続したバイナリ差分です。両側が空の最終行だけは未表示分を集計します。
pub(super) struct Span {
	/// 入力の先頭を 0 とする差分開始バイト位置です。
	pub(super) offset: u64,
	/// この行の差分バイト数です。集計時も一致する部分は数えません。
	pub(super) len: u64,
	/// 左の差分です。右にしかない部分と集計行では空です。
	pub(super) left: Vec<u8>,
	/// 右の差分です。左にしかない部分と集計行では空です。
	pub(super) right: Vec<u8>,
}

/// 左右の同じ相対パスに対する比較結果です。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Status {
	/// 指定した方式で内容が一致しました。共通フォルダでは子孫を含みます。
	Same,
	/// 内容または子孫の構成が異なります。
	Different,
	/// 左だけに存在します。
	Left,
	/// 右だけに存在します。
	Right,
	/// ファイルとフォルダが同じ相対パスにあります。
	Type,
	/// 列挙、読み込み、指定した方式での復号のいずれかに失敗しました。
	Error,
	/// 再解析ポイントなどのため、参照先を調べていません。
	Skipped,
}

/// 両方のルートを除く一項目の比較結果です。
pub(super) struct Item {
	/// 親フォルダーの結果行。起点直下は None です。
	pub(super) parent: Option<usize>,
	/// どちらか一方でもフォルダーであることを示します。
	pub(super) directory: bool,
	/// 表示用の変換をしていない、ルートからの相対パスです。
	pub(super) path: PathBuf,
	/// この項目の判定です。
	pub(super) state: Status,
	/// 左、右の列挙で名前が得られた側です。失敗や除外の行でも実在する側だけに表示します。
	pub(super) present: [bool; 2],
	/// 左、右の通常ファイルのバイト数です。フォルダや欠落側は空欄です。
	pub(super) sizes: [Option<u64>; 2],
	/// 両側が通常ファイルで、再比較先として選択可能なときに真です。
	pub(super) pair: bool,
}

//------------------------------------------------------------------------------
/** 中止要求を検出したら Interrupted を返し、未確定の結果を呼び出し元で破棄します。 */
//------------------------------------------------------------------------------
fn check_stop(stop: &AtomicBool) -> io::Result<()> {
	// 共有するのは停止の有無だけであり、別の値の公開順序には依存しない。
	if stop.load(Ordering::Relaxed) {
		return Err(io::ErrorKind::Interrupted.into());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 取得したハンドルで種類を検査し、読み取り専用のファイルと論理バイト数を返します。
 * 絶対パスの末尾のリンク、別ストリーム、種類の相違を拒否します。
 * 成功時はハンドルが生きている間、書き込みと削除を共有しません。失敗時は解放します。
 */
//------------------------------------------------------------------------------
fn open(path: &Path, directory: bool) -> io::Result<(File, u64)> {
	// デバイス名前空間や、末尾の省略で別の項目を指す名前を開かない。
	if !path.is_absolute()
		|| !matches!(
			path.components().next(),
			Some(Component::Prefix(prefix))
				if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)
					| Prefix::UNC(..) | Prefix::VerbatimUNC(..))
		)
		|| path.file_name().is_some_and(|name| {
			let bytes = name.as_encoded_bytes();
			bytes.contains(&b':') || bytes.ends_with(b".") || bytes.ends_with(b" ")
		}) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let file = File::options()
		.read(true)
		.share_mode(FILE_SHARE_READ)
		.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
		.open(path)?;
	let meta = file.metadata()?;
	// 列挙後に種類が変わったときも未検査の参照先へ進まない。
	if meta.file_attributes() & EXCLUDED != 0
		|| meta.is_dir() != directory
		|| meta.is_file() == directory
	{
		return Err(io::ErrorKind::InvalidInput.into());
	}
	Ok((file, meta.len()))
}

//------------------------------------------------------------------------------
/**
 * 比較ワーカーで絶対パスのテキスト候補を開き、未変換の全バイトを返します。
 * 上限超過は FileTooLarge、中止は Interrupted、その他の失敗は元の I/O エラーを返します。
 * 途中までの入力は返さず、成功時も失敗時もファイルを閉じます。
 */
//------------------------------------------------------------------------------
pub(super) fn read_text(path: &Path, stop: &AtomicBool) -> io::Result<Vec<u8>> {
	check_stop(stop)?;
	let (file, length) = open(path, false)?;
	read_bytes(file, length, stop)
}

//------------------------------------------------------------------------------
/** 先頭位置にある入力を引き取り、上限内の指定バイト数だけ読み取ります。短い読み出しは失敗です。 */
//------------------------------------------------------------------------------
fn read_bytes(mut file: File, length: u64, stop: &AtomicBool) -> io::Result<Vec<u8>> {
	// テキストの上限内なら Windows の usize に切り詰めずに収まる。
	if length > TEXT_LIMIT {
		return Err(io::ErrorKind::FileTooLarge.into());
	}
	let mut bytes = vec![0; length as usize];
	// 空入力では I/O を発行せず、長い入力でも一回の読み込みごとに中止できる。
	for block in bytes.chunks_mut(BLOCK_SIZE) {
		check_stop(stop)?;
		file.read_exact(block)?;
	}
	check_stop(stop)?;
	Ok(bytes)
}

//------------------------------------------------------------------------------
/**
 * 比較ワーカーで左右の通常ファイルを同じバイト位置ごとに照合します。
 *
 * # Arguments
 *
 * - `paths`: 開始時に確定した左、右の絶対パスです。
 * - `stop`: 呼び出し中に中止を要求するフラグです。
 *
 * # Returns
 *
 * 差分を先頭から 16 バイトずつ返します。一致は空で、表示上限を超えた分は最終行へ集計します。
 *
 * # Errors
 *
 * 中止は Interrupted、入力不正や読み取り失敗は元のエラーを返します。
 * 両入力を閉じ、失敗時に部分結果を返しません。
 */
//------------------------------------------------------------------------------
pub(super) fn binary(paths: &[PathBuf; 2], stop: &AtomicBool) -> io::Result<Vec<Span>> {
	check_stop(stop)?;
	let left = open(&paths[0], false)?;
	check_stop(stop)?;
	let right = open(&paths[1], false)?;
	let mut rows = Vec::new();
	compare_bytes(left, right, stop, Some(&mut rows))?;
	Ok(rows)
}

//------------------------------------------------------------------------------
/**
 * 両入力と各論理長を引き取り、内容が一致すれば真を返します。
 * 行の出力先がある場合は最後まで差分を集め、ない場合は最初の不一致で打ち切ります。
 * 中止と読み取り失敗では入力を閉じ、呼び出し元が未完成の行を破棄します。
 */
//------------------------------------------------------------------------------
fn compare_bytes(
	(mut left, left_len): (File, u64),
	(mut right, right_len): (File, u64),
	stop: &AtomicBool,
	mut rows: Option<&mut Vec<Span>>,
) -> io::Result<bool> {
	// フォルダ比較ではサイズ差だけでバイナリの不一致を確定できる。
	if rows.is_none() && left_len != right_len {
		return Ok(false);
	}
	let end = left_len.max(right_len);
	let mut a = vec![0; left_len.min(BLOCK_SIZE as u64) as usize];
	let mut b = vec![0; right_len.min(BLOCK_SIZE as u64) as usize];
	let mut offset = 0;
	let mut equal = true;
	// 長い側の末尾まで進む。各回の長さは残量とバッファ容量以下なので位置はあふれない。
	while offset < end {
		let left_size = left_len.saturating_sub(offset).min(BLOCK_SIZE as u64) as usize;
		let right_size = right_len.saturating_sub(offset).min(BLOCK_SIZE as u64) as usize;
		check_stop(stop)?;
		left.read_exact(&mut a[..left_size])?;
		check_stop(stop)?;
		right.read_exact(&mut b[..right_size])?;
		// 一致するブロックはバイトごとの走査を省く。
		if a[..left_size] != b[..right_size] {
			// フォルダ比較には差分の位置も内容も保持しない。
			let Some(result) = rows.as_deref_mut() else {
				return Ok(false);
			};
			add_block(result, offset, &a[..left_size], &b[..right_size]);
			equal = false;
		}
		offset += left_size.max(right_size) as u64;
	}
	check_stop(stop)?;
	Ok(equal)
}

//------------------------------------------------------------------------------
/**
 * 同じ絶対バイト位置から読み取った両ブロックの差分だけを順に追加します。
 * ブロック境界をまたぐ連続差分は一行にまとめ、片側だけの末尾は別の行から開始します。
 * 入力位置と集計値はともに長い側の論理長以下です。
 */
//------------------------------------------------------------------------------
fn add_block(rows: &mut Vec<Span>, offset: u64, left: &[u8], right: &[u8]) {
	let common = left.len().min(right.len());
	let length = left.len().max(right.len());
	let mut pos = 0;
	// 一致部分を飛ばし、未処理の差分を一行に収まる長さだけ取り出す。
	while pos < length {
		// 片側だけの末尾は値が 0 でも差分とする。
		if pos < common && left[pos] == right[pos] {
			pos += 1;
			continue;
		}
		let start = offset + pos as u64;
		let continues = rows.last().is_some_and(|row| {
			row.len < ROW_BYTES as u64
				&& row.offset + row.len == start
				&& row.left.is_empty() == (pos >= left.len())
				&& row.right.is_empty() == (pos >= right.len())
		});
		// 不連続な差分や片側の有無が異なる部分を混ぜず、各行の位置を確定する。
		if !continues {
			// 上限を超える場合は最終行を集計に切り替え、一致バイトを除く残数だけ加える。
			if rows.len() == ROW_LIMIT {
				let last = &mut rows[ROW_LIMIT - 1];
				last.left.clear();
				last.right.clear();
				let same = (pos..common).filter(|&i| left[i] == right[i]).count();
				last.len += (length - pos - same) as u64;
				return;
			}
			rows.push(Span {
				offset: start,
				len: 0,
				left: Vec::with_capacity(ROW_BYTES),
				right: Vec::with_capacity(ROW_BYTES),
			});
		}
		// 継続先がない場合は直前に追加しているため、必ず最終行が存在する。
		let last = rows.len() - 1;
		let row = &mut rows[last];
		let limit = (pos + ROW_BYTES - row.len as usize).min(length);
		// 両側があるときだけ、次の一致位置でこの行を閉じる。
		let end = if pos < common {
			let limit = limit.min(common);
			(pos + 1..limit)
				.find(|&i| left[i] == right[i])
				.unwrap_or(limit)
		} else {
			limit
		};
		row.left
			.extend_from_slice(left.get(pos..end).unwrap_or_default());
		row.right
			.extend_from_slice(right.get(pos..end).unwrap_or_default());
		row.len += (end - pos) as u64;
		pos = end;
	}
}

/// 列挙時に判別した片側の種類です。取得失敗を欠落として扱いません。
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Entry {
	/// この側の一覧にはありません。
	#[default]
	Missing,
	/// 子を列挙できるフォルダの候補です。
	Directory,
	/// 通常ファイルの候補と、列挙時の論理バイト数です。
	File(u64),
	/// 参照先を開かない種類です。
	Excluded,
	/// 名前以外の情報を取得できませんでした。
	Failed,
}

/// 深さ優先で列挙する一階層です。両側の子孫を処理し終えたときに破棄します。
struct Folder {
	/// 起点の場合だけ空にする、この階層自身の結果行の添字です。
	index: Option<usize>,
	/// 大文字小文字を含めて元の名前が一致する項目を左右で一組にします。
	children: btree_map::IntoIter<OsString, [Entry; 2]>,
	/// 子の処理中にフォルダがリンクへ差し替わるのを防ぐ、左右のハンドルです。
	_guards: [Option<File>; 2],
}

//------------------------------------------------------------------------------
/**
 * 指定階層の存在する側だけを開き、名前で対応付けた子とハンドルを返します。
 * 残り件数からは成功時だけ子の数を引きます。列挙失敗時は部分的な一覧を破棄し、
 * 相手の読み取り失敗を「片側のみ」として返しません。
 */
//------------------------------------------------------------------------------
fn children(
	roots: &[PathBuf; 2],
	relative: &Path,
	directories: [bool; 2],
	index: Option<usize>,
	remaining: &mut usize,
	stop: &AtomicBool,
) -> io::Result<Folder> {
	let mut entries = BTreeMap::<OsString, [Entry; 2]>::new();
	let mut guards = [None, None];
	// 左右それぞれについて、存在が確定したフォルダだけを開く。
	for (side, exists) in directories.into_iter().enumerate() {
		// 片側だけのフォルダで、ない側を開いてエラーにしない。
		if !exists {
			continue;
		}
		check_stop(stop)?;
		// 起点に空の名前を連結して、開けない末尾区切りを加えるのを防ぐ。
		let path = if relative.as_os_str().is_empty() {
			roots[side].clone()
		} else {
			roots[side].join(relative)
		};
		guards[side] = Some(open(&path, true)?.0);
		// 拾った名前ごとに中止と上限を確認し、全階層での結果件数を制限する。
		for child in fs::read_dir(&path)? {
			check_stop(stop)?;
			let child = child?;
			let pair = entries.entry(child.file_name()).or_default();
			// 同じ側に重複がある場合、別の対象に上書きして比較を続けない。
			if pair[side] != Entry::Missing {
				return Err(io::ErrorKind::InvalidData.into());
			}
			// 列挙で得た項目自身の属性で判断し、リンク先を照会しない。
			pair[side] = match child.metadata() {
				Err(_) => Entry::Failed,
				Ok(meta) if meta.file_attributes() & EXCLUDED != 0 => Entry::Excluded,
				Ok(meta) if meta.is_dir() => Entry::Directory,
				Ok(meta) if meta.is_file() => Entry::File(meta.len()),
				Ok(_) => Entry::Excluded,
			};
			// 下位の階層で超過した場合も部分結果は公開しない。
			if entries.len() > *remaining {
				return Err(io::ErrorKind::FileTooLarge.into());
			}
		}
	}
	*remaining -= entries.len();
	Ok(Folder {
		index,
		children: entries.into_iter(),
		_guards: guards,
	})
}

//------------------------------------------------------------------------------
/**
 * 両側の通常ファイルを開いて実際の長さで表示値を更新し、内容の一致を返します。
 * 自動判定では復号可能なときだけ改行と文字コードの違いを吸収します。
 * 明示した方式での判定不能、中止、読み取り失敗はエラーにし、入力を閉じます。
 */
//------------------------------------------------------------------------------
fn same_files(
	roots: &[PathBuf; 2],
	item: &mut Item,
	mode: usize,
	enc: [usize; 2],
	stop: &AtomicBool,
) -> io::Result<bool> {
	let left = open(&roots[0].join(&item.path), false)?;
	check_stop(stop)?;
	let right = open(&roots[1].join(&item.path), false)?;
	item.sizes = [Some(left.1), Some(right.1)];
	// 自動判定の上限外は全体をメモリに載せず、バイナリ指定と同じ単位で照合する。
	if mode == 2 || (mode == 0 && left.1.max(right.1) > TEXT_LIMIT) {
		return compare_bytes(left, right, stop, None);
	}
	let a = read_bytes(left.0, left.1, stop)?;
	let b = read_bytes(right.0, right.1, stop)?;
	// 入力と解釈が同一で、復号可能性の検証が不要な場合だけ復号を省く。
	if mode == 0 && enc == [0, 0] && a == b {
		return Ok(true);
	}
	let first = text::decode(&a, enc[0]);
	check_stop(stop)?;
	let second = text::decode(&b, enc[1]);
	// 文字コードを明示した側の失敗は、バイナリでの一致に置き換えない。
	match (first, second) {
		(Some((a, _)), Some((b, _))) => Ok(a == b),
		(None, _) if enc[0] != 0 => Err(io::ErrorKind::InvalidData.into()),
		(_, None) if enc[1] != 0 => Err(io::ErrorKind::InvalidData.into()),
		_ if mode == 0 => Ok(a == b),
		_ => Err(io::ErrorKind::InvalidData.into()),
	}
}

//------------------------------------------------------------------------------
/**
 * 一項目の名前と両側の種類から結果行を作ります。通常ファイルの組だけを内容照合し、
 * 個別の読み取り失敗はその行に残します。共通フォルダの状態は子の処理後に確定します。
 */
//------------------------------------------------------------------------------
fn compare_item(
	roots: &[PathBuf; 2],
	path: PathBuf,
	entries: [Entry; 2],
	mode: usize,
	enc: [usize; 2],
	stop: &AtomicBool,
) -> Item {
	// 通常ファイルだけが長さと再比較先を持つ。サイズ 0 は欠落と区別する。
	let sizes = entries.map(|entry| match entry {
		Entry::File(size) => Some(size),
		_ => None,
	});
	let mut item = Item {
		parent: None,
		directory: entries.contains(&Entry::Directory),
		path,
		state: Status::Same,
		present: entries.map(|entry| entry != Entry::Missing),
		sizes,
		pair: sizes.iter().all(Option::is_some),
	};
	// 判定不能を存在差や種類違いと区別し、再解析ポイントの先へは進まない。
	item.state = match entries {
		[Entry::Failed, _] | [_, Entry::Failed] => Status::Error,
		[Entry::Excluded, _] | [_, Entry::Excluded] => Status::Skipped,
		[Entry::Missing, _] => Status::Right,
		[_, Entry::Missing] => Status::Left,
		[Entry::Directory, Entry::Directory] => Status::Same,
		[Entry::File(_), Entry::File(_)] => match same_files(roots, &mut item, mode, enc, stop) {
			Ok(true) => Status::Same,
			Ok(false) => Status::Different,
			Err(_) => Status::Error,
		},
		_ => Status::Type,
	};
	item
}

//------------------------------------------------------------------------------
/** 子一件の判定を共通の親に反映します。失敗、除外、相違の順で優先し、親自身の有無は保ちます。 */
//------------------------------------------------------------------------------
fn include_child(parent: Status, child: Status) -> Status {
	// 判定できない子を持つフォルダを一致にしない。
	match (parent, child) {
		(Status::Left | Status::Right | Status::Type, _) => parent,
		(Status::Error, _) | (_, Status::Error) => Status::Error,
		(Status::Skipped, _) | (_, Status::Skipped) => Status::Skipped,
		(Status::Same, Status::Same) => Status::Same,
		_ => Status::Different,
	}
}

//------------------------------------------------------------------------------
/**
 * 比較ワーカーで左右のフォルダを起点に、片側にしかない階層も含めて走査します。
 *
 * # Arguments
 *
 * - `paths`: 開始時に確定した左、右のルートの絶対パスです。
 * - `mode`: 0 は自動、1 はテキスト、2 はバイナリです。
 * - `enc`: 左、右の文字コード選択番号です。各側の 0 は自動です。
 * - `stop`: 比較の中止を要求するフラグです。
 *
 * # Returns
 *
 * ルートを除く各相対パスの結果を親から子の順で返します。共通のフォルダには
 * 子孫の結果を反映します。個別の失敗と除外は該当行に残します。
 *
 * # Errors
 *
 * ルートの列挙失敗、再解析ポイントの起点、不正な方式、中止、件数または
 * パス保持量の上限超過時は全ハンドルを解放し、部分結果を破棄します。
 */
//------------------------------------------------------------------------------
pub(super) fn folders(
	paths: &[PathBuf; 2],
	mode: usize,
	enc: [usize; 2],
	stop: &AtomicBool,
) -> io::Result<Vec<Item>> {
	check_stop(stop)?;
	// 未定義の方式を暗黙に別の方式で扱わない。
	if mode > 2 {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let mut remaining = ROW_LIMIT;
	let mut path_bytes = PATH_BUDGET;
	let mut stack = vec![children(
		paths,
		Path::new(""),
		[true; 2],
		None,
		&mut remaining,
		stop,
	)?];
	let mut items = Vec::<Item>::new();
	let mut finished = None;
	// 最後の階層を処理し、空になれば親へ戻る。深さに応じた関数再帰は行わない。
	while let Some(folder) = stack.last_mut() {
		check_stop(stop)?;
		// 直前の子の全処理が終わってから、その結果を一度だけ親へ伝える。
		if let (Some(parent), Some(state)) = (folder.index, finished.take()) {
			items[parent].state = include_child(items[parent].state, state);
		}
		// 空フォルダも一件として残し、完了した階層のハンドルだけを解放する。
		let Some((name, entries)) = folder.children.next() else {
			finished = folder.index.map(|index| items[index].state);
			stack.pop();
			continue;
		};
		let path = folder
			.index
			.map_or_else(|| PathBuf::from(&name), |i| items[i].path.join(&name));
		path_bytes = path_bytes
			.checked_sub(path.as_os_str().len())
			.ok_or(io::ErrorKind::FileTooLarge)?;
		let mut item = compare_item(paths, path, entries, mode, enc, stop);
		item.parent = folder.index;
		let directories = entries.map(|kind| kind == Entry::Directory);
		// 種類違いでもフォルダの側を降りる。相手の属性が不明なときは片側扱いにしない。
		if directories.contains(&true) && !matches!(item.state, Status::Error | Status::Skipped) {
			// 個別の列挙失敗なら兄弟の照合を継続する。上限超過や中止は全体を打ち切る。
			match children(
				paths,
				&item.path,
				directories,
				Some(items.len()),
				&mut remaining,
				stop,
			) {
				Ok(next) => {
					items.push(item);
					stack.push(next);
					continue;
				}
				Err(err)
					if matches!(
						err.kind(),
						io::ErrorKind::FileTooLarge | io::ErrorKind::Interrupted
					) =>
				{
					return Err(err);
				}
				Err(_) => item.state = Status::Error,
			}
		}
		finished = Some(item.state);
		items.push(item);
	}
	check_stop(stop)?;
	Ok(items)
}

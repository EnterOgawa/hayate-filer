//------------------------------------------------------------------------------
/*!
 * - ファイル: site.rs
 * - 概要: HTML 編集のサイト内を列挙し、開いた文書の原本を照合して保存します。
 * - バージョン: 01.00.02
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

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf, Prefix};

use windows_sys::Win32::Storage::FileSystem as win;

use crate::win32::{
	editor::{Document, Revision},
	rename::valid_name,
};

// WebView に全文を渡すため、UTF-8 本文と置換する論理行数の両方を制限する。
const MAX_TEXT_BYTES: usize = 8 << 20;
const MAX_LINES: usize = 200_000;
// プレビュー用の画像・フォント等はファイルごとに読込量を制限する。
const MAX_RESOURCE_BYTES: u64 = 32 << 20;
// サイト一覧はファイル数だけでなく空のフォルダと相対パスの合計長にも上限を設ける。
const MAX_ENTRIES: usize = 100_000;
const MAX_PATH_BYTES: usize = 16 << 20;
const MAX_DEPTH: usize = 256;

/// 編集ワーカーが所有し、複数のタブの読込・保存を直列に実行するサイトです。
pub(super) struct Site {
	/// 起動時の index の親です。
	root: PathBuf,
	/// サイトを閉じるまで親階層の改名や差し替えを防ぎます。
	_parents: Vec<File>,
	/// 読込または保存に成功した相対パスごとの原本です。本文や原本のハンドルは保持しません。
	revisions: HashMap<String, Revision>,
}

impl Site {
	//------------------------------------------------------------------------------
	/** ワーカーで index の絶対パスから範囲を固定し、リンクや特殊名では全ハンドルを閉じて拒否します。 */
	//------------------------------------------------------------------------------
	pub(super) fn new(index: &Path) -> io::Result<Self> {
		let name = index
			.file_name()
			.and_then(|s| s.to_str())
			.ok_or(io::ErrorKind::InvalidInput)?;
		// 起点をスクリプトや任意のフォルダへ拡大しない。
		if !name.eq_ignore_ascii_case("index.html") && !name.eq_ignore_ascii_case("index.htm") {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let root = index.parent().ok_or(io::ErrorKind::InvalidInput)?;
		let parents = pin_root(root)?;
		let entry = fs::symlink_metadata(index)?;
		// 最後の要素もたどらず確認する。実際の読込時にも文書側で再検査する。
		if !entry.is_file() || is_special(&entry) {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		Ok(Self {
			root: root.to_owned(),
			_parents: parents,
			revisions: HashMap::new(),
		})
	}

	//------------------------------------------------------------------------------
	/** 列挙ワーカーに渡すサイトの絶対パスを返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn root(&self) -> &Path {
		&self.root
	}

	//------------------------------------------------------------------------------
	/** サイト内の相対パスから LF に揃えた本文を返し、読込や容量検査の失敗時は前の照合情報を保ちます。 */
	//------------------------------------------------------------------------------
	pub(super) fn load(&mut self, path: &str) -> io::Result<String> {
		let (mut document, _parents) = open(&self.root, path, 0)?;
		let mut text = String::new();
		// 末尾改行後の空行も含むため、最後の行の後に余分な改行を補わない。
		for row in 0..document.len() {
			// 空の先頭行も 1 行として扱う。
			if row != 0 {
				text.push('\n');
			}
			let line = document.line(row)?;
			// 旧来の文字コードから UTF-8 へ変換したあとの増加分も制限する。
			if text.len() + line.len() > MAX_TEXT_BYTES {
				return Err(io::ErrorKind::FileTooLarge.into());
			}
			text.push_str(&line);
		}
		self.revisions.insert(path.to_owned(), document.revision());
		Ok(text)
	}

	//------------------------------------------------------------------------------
	/** 読込済みの文書を元の符号化・改行で保存します。競合では原本を保ち、置換後の失敗は退避先も返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn save(&mut self, path: &str, text: &str) -> io::Result<()> {
		let revision = self
			.revisions
			.get_mut(path)
			.ok_or(io::ErrorKind::InvalidInput)?;
		// 全文置換用に行を確保する前に外部入力を検査する。
		if text.len() > MAX_TEXT_BYTES || text.bytes().filter(|&b| b == b'\n').count() >= MAX_LINES
		{
			return Err(io::ErrorKind::FileTooLarge.into());
		}
		let (mut document, _parents) = open(&self.root, path, revision.encoding)?;
		// 同名ファイルへの差し替えや同サイズでの変更でも古いタブから上書きしない。
		if document.revision() != *revision {
			return Err(io::ErrorKind::AlreadyExists.into());
		}
		let lines: Vec<_> = text.split('\n').collect();
		let mut start = 0;
		let mut end = document.len();
		let mut next = lines.len();
		// 前後の未変更区間は元のバイト列を転記し、途中への挿入でも後続の混在改行を保つ。
		while start < end && start < next && document.line(start)? == lines[start] {
			start += 1;
		}
		// 前方と重ならない末尾の一致範囲を除く。
		while end > start && next > start && document.line(end - 1)? == lines[next - 1] {
			end -= 1;
			next -= 1;
		}
		// 表示上の変更がない場合は更新時刻とファイル ID を維持する。
		if start == end && start == next {
			return Ok(());
		}
		document.replace(
			start..end,
			lines[start..next].iter().map(|&s| s.to_owned()).collect(),
		)?;
		document.save()?;
		*revision = document.revision();
		Ok(())
	}
}

//------------------------------------------------------------------------------
/**
 * 固定済みの root を基準に相対パスを検査し、文書と保存完了まで保持する親ハンドルを返します。
 * encoding が 0 の場合は自動判定します。対象外、上限超過や読込失敗時はすべて閉じます。
 */
//------------------------------------------------------------------------------
fn open(root: &Path, path: &str, encoding: usize) -> io::Result<(Document, Vec<File>)> {
	// 列挙された画像などを編集対象に含めない。
	if !Path::new(path).extension().is_some_and(|extension| {
		["html", "htm", "css", "js"]
			.iter()
			.any(|ext| extension.eq_ignore_ascii_case(ext))
	}) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let (full, parents) = resolve(root, path)?;
	let document = Document::open_with_progress(&full, encoding, &mut |_, size| {
		// UTF-16 と CRLF で保存した本文も再読込できるバイト数を確保する。
		if size > (2 * (MAX_TEXT_BYTES + MAX_LINES) + 3) as u64 {
			return Err(io::ErrorKind::FileTooLarge.into());
		}
		Ok(())
	})?;
	// 非常に短い行が続く文書の編集メモリを抑える。
	if document.len() > MAX_LINES {
		return Err(io::ErrorKind::FileTooLarge.into());
	}
	Ok((document, parents))
}

//------------------------------------------------------------------------------
/**
 * ワーカーで root 配下のプレビュー用ファイルを最大 32 MiB まで読み込みます。
 * path は呼び出し元で URL を復号し、拡張子を検査した相対パスです。
 * 表示解析用 JS の上限は 512 KiB とし、編集用の読込には適用しません。
 * 再解析ポイント、特殊名、上限超過や短い読込では本文を渡しません。
 */
//------------------------------------------------------------------------------
pub(super) fn resource(root: &Path, path: &str) -> io::Result<Vec<u8>> {
	let _root = pin_root(root)?;
	let (full, _parents) = resolve(root, path)?;
	let mut file = File::options()
		.read(true)
		.share_mode(win::FILE_SHARE_READ | win::FILE_SHARE_DELETE)
		.custom_flags(win::FILE_FLAG_OPEN_REPARSE_POINT)
		.open(full)?;
	let entry = file.metadata()?;
	// 末尾がリンクに差し替わっていてもリンク先を読み込まない。
	if !entry.is_file() || is_special(&entry) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	// ハンドルから取得したサイズに限り確保し、サイズ検査後の増加にも追従しない。
	let limit = if path.to_ascii_lowercase().ends_with(".js") {
		512 << 10
	} else {
		MAX_RESOURCE_BYTES
	};
	// 読込バッファを確保する前に種類ごとの容量上限を適用する。
	if entry.len() > limit {
		return Err(io::ErrorKind::FileTooLarge.into());
	}
	let mut bytes = vec![0; entry.len() as usize];
	file.read_exact(&mut bytes)?;
	Ok(bytes)
}

//------------------------------------------------------------------------------
/**
 * 固定済みの root に相対パスを結合し、途中の親を改名から保護するハンドルとともに返します。
 * 特殊名やリンクではすべて閉じます。末尾は呼び出し元がリンクをたどらず開いて検査します。
 */
//------------------------------------------------------------------------------
fn resolve(root: &Path, path: &str) -> io::Result<(PathBuf, Vec<File>)> {
	// 正規化で捨てられる . や ..、空の要素、別ストリーム、デバイス名も結合前に拒否する。
	if path.matches('/').count() > MAX_DEPTH
		|| !path.split('/').all(|name| valid_name(name.as_ref()))
	{
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let mut full = root.to_owned();
	let mut parents = Vec::new();
	let mut parts = path.split('/').peekable();
	// 拡張長パスでも / を Win32 に渡さず、各親を開いてから次の要素を解決する。
	while let Some(name) = parts.next() {
		full.push(name);
		// 最後の要素はファイルとして開くため、親の固定から除く。
		if parts.peek().is_some() {
			parents.push(pin(&full)?);
		}
	}
	Ok((full, parents))
}

//------------------------------------------------------------------------------
/** root のドライブまたは共有から順に通常のフォルダを固定し、失敗時はすべて閉じます。 */
//------------------------------------------------------------------------------
fn pin_root(root: &Path) -> io::Result<Vec<File>> {
	// デバイス名前空間、相対指定、親参照、予約名を扱わない。
	if !root.is_absolute()
		|| !matches!(root.components().next(), Some(Component::Prefix(p))
			if matches!(p.kind(), Prefix::Disk(_) | Prefix::UNC(..) |
				Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(..)))
		|| root
			.components()
			.skip(2)
			.any(|c| !matches!(c, Component::Normal(n) if valid_name(n)))
	{
		return Err(io::ErrorKind::InvalidInput.into());
	}
	root.ancestors()
		.collect::<Vec<_>>()
		.into_iter()
		.rev()
		.map(pin)
		.collect()
}

//------------------------------------------------------------------------------
/** path 自身を改名を共有せずに開き、リンクまたはフォルダ以外の場合は閉じて拒否します。 */
//------------------------------------------------------------------------------
fn pin(path: &Path) -> io::Result<File> {
	let file = File::options()
		.access_mode(win::FILE_READ_ATTRIBUTES | win::FILE_TRAVERSE)
		.share_mode(win::FILE_SHARE_READ | win::FILE_SHARE_WRITE)
		.custom_flags(win::FILE_FLAG_OPEN_REPARSE_POINT | win::FILE_FLAG_BACKUP_SEMANTICS)
		.open(path)?;
	let entry = file.metadata()?;
	// 名前で再検査すると直前に取得したハンドルと別のものを参照し得る。
	if !entry.is_dir() || is_special(&entry) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	Ok(file)
}

//------------------------------------------------------------------------------
/** 属性が再解析ポイントまたはデバイスを示すときだけ true を返します。 */
//------------------------------------------------------------------------------
fn is_special(entry: &fs::Metadata) -> bool {
	entry.file_attributes() & (win::FILE_ATTRIBUTE_REPARSE_POINT | win::FILE_ATTRIBUTE_DEVICE) != 0
}

//------------------------------------------------------------------------------
/**
 * 列挙ワーカーで root 以下の通常ファイルをスラッシュ区切りの相対パスで返します。
 * リンクや特殊名は除外します。列挙失敗や上限超過では途中の一覧を返しません。
 */
//------------------------------------------------------------------------------
pub(super) fn scan(root: &Path) -> io::Result<Vec<String>> {
	let _parents = pin_root(root)?;
	let mut paths = Vec::new();
	let mut remaining = MAX_ENTRIES;
	let mut bytes = MAX_PATH_BYTES;
	let mut stack = vec![(None, fs::read_dir(root)?)];
	// 深いサイトも再帰せず、各階層の親を固定したまま順に列挙する。
	while let Some((_, children)) = stack.last_mut() {
		// その階層を列挙し終えた時点でだけフォルダを閉じる。
		let Some(entry) = children.next() else {
			stack.pop();
			continue;
		};
		let entry = entry?;
		remaining = remaining
			.checked_sub(1)
			.ok_or(io::ErrorKind::FileTooLarge)?;
		let metadata = entry.metadata()?;
		// 再解析ポイントはたどらず、サイト外の子孫や循環を除く。
		if is_special(&metadata) || !valid_name(&entry.file_name()) {
			continue;
		}
		let path = entry.path();
		// 階層ごとのハンドル数を制限し、一覧を途中で打ち切った状態で成功としない。
		if metadata.is_dir() {
			// スタックの先頭 1 件はサイトのルートであるため、深さの制限には含めない。
			if stack.len() > MAX_DEPTH {
				return Err(io::ErrorKind::FileTooLarge.into());
			}
			stack.push((Some(pin(&path)?), fs::read_dir(path)?));
		// 通常ファイルの相対名だけを一覧の容量に加算し、ブラウザー用の区切りに直す。
		} else if metadata.is_file() {
			let name = path
				.strip_prefix(root)
				.ok()
				.and_then(Path::to_str)
				.ok_or(io::ErrorKind::InvalidData)?;
			bytes = bytes
				.checked_sub(name.len())
				.ok_or(io::ErrorKind::FileTooLarge)?;
			paths.push(name.replace('\\', "/"));
		}
	}
	paths.sort_unstable();
	Ok(paths)
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: tgz.rs
 * - 概要: TGZ の内容一覧・選択コピー・展開と、書庫共通の検査を行います
 * - バージョン: 01.03.00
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

use super::{ITEM_LIMIT, Member};
use flate2::read::MultiGzDecoder;
use std::{
	cell::Cell,
	collections::{HashMap, HashSet},
	fs::{self, File, OpenOptions},
	io::{self, Read, Seek},
	os::windows::{
		ffi::OsStrExt,
		fs::{MetadataExt, OpenOptionsExt},
	},
	path::{Path, PathBuf},
	ptr::{null, null_mut},
};
use windows_sys::Win32::{
	Security::Cryptography::{
		BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash, BCryptDestroyHash,
		BCryptFinishHash, BCryptHashData,
	},
	Storage::FileSystem::{
		FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, MoveFileW,
	},
};

/// 項目間の拡張ヘッダーを含む読み込み上限。長い名前の処理中もメモリ消費を抑えます
const HEADER_LIMIT: u64 = 4 << 20;

/// 1 書庫あたりの展開データの累計上限（byte）です
pub(super) const DATA_LIMIT: u64 = 64 << 30;

// ZIP と同様に暗黙の親を含む一覧の名前総量を UTF-16 コード単位で制限する
const NAME_LIMIT: usize = 32 << 20;

//------------------------------------------------------------------------------
/** 借用したファイル名から大文字小文字を問わず複合拡張子を除き、対象外なら None を返します */
//------------------------------------------------------------------------------
pub(super) fn stem(path: &Path) -> Option<&str> {
	let name = path.file_name()?.to_str()?;
	// 複合拡張子と短縮形のうち、一致するものだけを名前から除く
	for suffix in [".tar.gz", ".tgz"] {
		// 分割位置が UTF-8 の文字の途中にある場合は一致しない
		if let Some((base, ext)) = name.split_at_checked(name.len().saturating_sub(suffix.len()))
			&& ext.eq_ignore_ascii_case(suffix)
		{
			return Some(base);
		}
	}
	None
}

//------------------------------------------------------------------------------
/** 形式・展開先・サイズの検証に失敗したことを呼び出し元へ返します */
//------------------------------------------------------------------------------
fn invalid() -> io::Error {
	io::Error::new(
		io::ErrorKind::InvalidData,
		"書庫の形式、パス、項目数またはサイズが不正です。",
	)
}

//------------------------------------------------------------------------------
/**
 * ワーカーで書庫を開き、読み取り中の書き込みと削除を共有しません
 *
 * # Arguments
 *
 * - `path`: 開く書庫の絶対パス
 *
 * # Returns
 *
 * 読み取り専用の通常ファイルです。呼び出し元が指紋照合と読み取りの完了まで保持します
 *
 * # Errors
 *
 * 不正なパス、通常ファイル以外、再解析ポイント、共有違反や I/O エラーを返します。
 * 失敗時にハンドルを解放し、入力を変更しません
 */
//------------------------------------------------------------------------------
pub(super) fn open(path: &Path) -> io::Result<File> {
	// 作業ディレクトリの影響を受けるパスは受け付けない
	if !path.is_absolute() {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let file = OpenOptions::new()
		.read(true)
		.share_mode(FILE_SHARE_READ)
		.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
		.open(path)?;
	let metadata = file.metadata()?;
	// 名前ではなく、実際に読み出すハンドルの属性を検査する
	if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
		return Err(invalid());
	}
	Ok(file)
}

/// 読み出す圧縮データの SHA-256 を計算する、ワーカー内だけのストリームです
struct DigestReader<'a> {
	/// 読み取り中はファイル位置を排他的に使用します
	input: &'a mut File,
	/// BCryptCreateHash で取得し、この値の破棄時に一度だけ解放するハンドルです
	hash: BCRYPT_HASH_HANDLE,
}

//------------------------------------------------------------------------------
/** CNG の NTSTATUS が失敗を示す場合に、元の診断コードを含むエラーを返します */
//------------------------------------------------------------------------------
fn check_hash(status: i32) -> io::Result<()> {
	// 失敗した指紋を選択対象の照合に使わない
	if status < 0 {
		return Err(io::Error::other(format!(
			"書庫の SHA-256 を計算できません（{status:#x}）。"
		)));
	}
	Ok(())
}

impl<'a> DigestReader<'a> {
	//------------------------------------------------------------------------------
	/** ファイルの現在位置から計算を開始します。ハンドルを取得できなければ入力を読みません */
	//------------------------------------------------------------------------------
	fn new(input: &'a mut File) -> io::Result<Self> {
		let mut hash = null_mut();
		// SAFETY: SHA-256 疑似ハンドルを借用し、有効な出力先を渡す。作業領域は CNG が所有する
		check_hash(unsafe {
			BCryptCreateHash(
				BCRYPT_SHA256_ALG_HANDLE,
				&mut hash,
				null_mut(),
				0,
				null(),
				0,
				0,
			)
		})?;
		Ok(Self { input, hash })
	}

	//------------------------------------------------------------------------------
	/** 読み切ったデータの指紋を返します。確定失敗時もハンドルを解放し、部分値は返しません */
	//------------------------------------------------------------------------------
	fn finish(self) -> io::Result<[u8; 32]> {
		let mut bytes = [0; 32];
		// SAFETY: 未確定の所有ハンドルと、SHA-256 の出力長に一致する 32 byte の領域を渡す
		check_hash(unsafe { BCryptFinishHash(self.hash, bytes.as_mut_ptr(), 32, 0) })?;
		Ok(bytes)
	}
}

impl Read for DigestReader<'_> {
	//------------------------------------------------------------------------------
	/** `Read` で返すバイトだけを指紋に加えます。失敗時に進んだファイル位置は戻しません */
	//------------------------------------------------------------------------------
	fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		let count = self.input.read(buf)?;
		// EOF や空の出力領域ではハッシュの状態を変更しない
		if count != 0 {
			let length = u32::try_from(count).map_err(|_| invalid())?;
			// SAFETY: 所有ハンドルは有効で、buf の先頭 length byte は読み込み済み
			check_hash(unsafe { BCryptHashData(self.hash, buf.as_ptr(), length, 0) })?;
		}
		Ok(count)
	}
}

impl Drop for DigestReader<'_> {
	//------------------------------------------------------------------------------
	/** 読み取り失敗時を含め、ワーカー上で SHA-256 の計算領域を解放します */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 作成に成功したハンドルを一度だけ解放する。Drop 内では解放失敗を再試行しない
		unsafe { BCryptDestroyHash(self.hash) };
	}
}

//------------------------------------------------------------------------------
/**
 * ワーカー上で借用した書庫の先頭から末尾までを読み、SHA-256 の指紋を返します
 *
 * # Errors
 *
 * 読み取り、計算、シークの失敗を返します。成功時だけ入力の先頭位置を保証します
 */
//------------------------------------------------------------------------------
pub(super) fn fingerprint(input: &mut File) -> io::Result<[u8; 32]> {
	input.rewind()?;
	let mut reader = DigestReader::new(input)?;
	io::copy(&mut reader, &mut io::sink())?;
	let digest = reader.finish()?;
	input.rewind()?;
	Ok(digest)
}

/// TAR が内部で読み込む拡張ヘッダーにも上限を適用するストリームです
struct Limited<'a, R> {
	/// 展開済みの TAR を順番に返す入力です
	input: R,
	/// 現在のヘッダーまたは本文で読み出せる残りバイト数です
	left: &'a Cell<u64>,
}

impl<R: Read> Read for Limited<'_, R> {
	//------------------------------------------------------------------------------
	/** 指定領域へ上限内で読み出し、超過または入力エラー時には処理を打ち切ります */
	//------------------------------------------------------------------------------
	fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		let left = self.left.get();
		// 上限をストリームの正常な末尾と誤認させない
		if left == 0 && !buf.is_empty() {
			return Err(invalid());
		}
		let len = left.min(buf.len() as u64) as usize;
		let count = self.input.read(&mut buf[..len])?;
		self.left.set(left - count as u64);
		Ok(count)
	}
}

//------------------------------------------------------------------------------
/** Windows の単一パス要素として利用できれば true を返します。予約名、親参照、別ストリームは拒否します */
//------------------------------------------------------------------------------
pub(super) fn valid(part: &str) -> bool {
	let device = part
		.split('.')
		.next()
		.unwrap_or_default()
		.trim_end()
		.to_ascii_uppercase();
	!part.is_empty()
		&& part.encode_utf16().count() <= 255
		&& !part.ends_with(['.', ' '])
		&& !part.chars().any(|c| c < ' ' || r#"<>:"/\|?*"#.contains(c))
		&& !matches!(
			device.as_str(),
			"CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
		)
		&& !["COM", "LPT"].iter().any(|prefix| {
			device
				.strip_prefix(prefix)
				.is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n))
		})
}

//------------------------------------------------------------------------------
/**
 * 借用した UTF-8 の内部名を相対パスに変換します。フォルダの "." は空のパスを返します。
 * 絶対パス、不正な階層や名前、区切り文字で終わるファイルは出力作成前に拒否します
 */
//------------------------------------------------------------------------------
pub(super) fn relative(bytes: &[u8], directory: bool) -> io::Result<PathBuf> {
	let name = std::str::from_utf8(bytes).map_err(|_| invalid())?;
	// 先頭の区切りを除去して絶対パスを受理することを防ぐ
	if name.starts_with(['/', '\\']) || name.len() > 32_767 {
		return Err(invalid());
	}
	let mut path = PathBuf::new();
	// 書庫の区切りと Windows の区切りの両方を解釈し、親参照を正規化の前に拒否する
	for (index, part) in name.split(['/', '\\']).enumerate() {
		// 深すぎる入力は省略表記も含めて拒否する
		if index >= 256 {
			return Err(invalid());
		}
		// 先頭の "./"、連続する区切り、末尾のフォルダ区切りは省略する
		if part == "." || part.is_empty() {
			continue;
		}
		// 絶対パスに切り替わる成分や予約名を PathBuf に連結しない
		if !valid(part) {
			return Err(invalid());
		}
		path.push(part);
	}
	// ルートやディレクトリを通常ファイルとして作成しない
	if !directory && (path.as_os_str().is_empty() || name.ends_with(['/', '\\'])) {
		return Err(invalid());
	}
	Ok(path)
}

/// 暗黙の親を含む一覧を、書庫内で初めて現れた順に構築します
#[derive(Default)]
pub(super) struct Listing {
	/// TGZ では同じ親のフォルダ情報がファイルごとに繰り返されることがあります
	merge_directories: bool,
	/// 画面に渡す行です。書庫全体の指紋は確定時にまとめて付与します
	rows: Vec<Member>,
	/// 大文字に揃えた名前ごとの行番号と、明示された項目かを保持します
	index: HashMap<String, (usize, bool)>,
	/// 登録した名前の長さの合計（UTF-16 コード単位）です
	characters: usize,
	/// ファイルの展開サイズの合計（byte）です
	bytes: u64,
}

impl Listing {
	//------------------------------------------------------------------------------
	/** 相対名、フォルダ区分、展開サイズ（byte）を登録します。失敗時は呼び出し元が一覧を破棄します */
	//------------------------------------------------------------------------------
	pub(super) fn add(&mut self, name: &str, directory: bool, size: u64) -> io::Result<()> {
		// 展開の有無によらず、選択外の項目も含めて累計を制限する
		if name.len() > 32_767 || (directory && size != 0) || size > DATA_LIMIT - self.bytes {
			return Err(invalid());
		}
		self.bytes += size;
		let mut end = 0;
		let mut key = String::new();
		// 親から子へ順に、検査済みの部分だけを登録する。末尾の項目だけを明示登録とする
		for (depth, part) in name.split('/').enumerate() {
			// 書庫の形式にかかわらず、出力前に Windows の各パス要素を検査する
			if depth >= 256 || !valid(part) {
				return Err(invalid());
			}
			end += part.len();
			let prefix = &name[..end];
			let leaf = end == name.len();
			let is_directory = !leaf || directory;
			key.extend(part.chars().flat_map(char::to_uppercase));
			// 暗黙の親と、後から現れた同じ名前のフォルダは一行にまとめる
			if let Some((row, explicit)) = self.index.get_mut(&key) {
				let previous = &self.rows[*row];
				// 表記違い、ファイルとフォルダの競合、通常ファイルの二重登録は常に拒否する
				if previous.name != prefix
					|| previous.directory != is_directory
					|| (leaf && *explicit && !(directory && self.merge_directories))
				{
					return Err(invalid());
				}
				*explicit |= leaf;
			} else {
				self.characters += prefix.encode_utf16().count();
				// 名前を保持する前に、暗黙の親も含めた一覧のメモリ量を制限する
				if self.rows.len() >= ITEM_LIMIT || self.characters > NAME_LIMIT {
					return Err(invalid());
				}
				self.index.insert(key.clone(), (self.rows.len(), leaf));
				self.rows.push(Member {
					name: prefix.to_owned(),
					// ファイルのサイズを暗黙の親に付与しない
					size: if is_directory { 0 } else { size },
					directory: is_directory,
					fingerprint: [0; 32],
				});
			}
			end += 1;
			key.push('/');
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 完全に読み取った書庫の指紋を全行に付け、名前の索引を解放して一覧だけを返します */
	//------------------------------------------------------------------------------
	pub(super) fn finish(mut self, fingerprint: [u8; 32]) -> Vec<Member> {
		// 各行だけをコピーしても元の書庫との照合ができるようにする
		for row in &mut self.rows {
			row.fingerprint = fingerprint;
		}
		self.rows
	}
}

/// 書庫の全展開または選択コピーに使う、一つの作業領域の出力状態です
pub(super) struct Output {
	/// 呼び出し元が排他的に所有し、失敗時には削除するフォルダです
	destination: Box<Path>,
	/// 選択した名前と、書庫で見つかったかどうかです。全展開時は None です
	selected: Option<HashMap<String, bool>>,
	/// この操作で作成したフォルダだけを再利用します
	created: HashSet<PathBuf>,
	/// 未選択項目も含め、一覧と同一の衝突検査・上限制限を行います
	listing: Listing,
}

impl Output {
	//------------------------------------------------------------------------------
	/** 全展開（None）または選択項目の出力先と選択名を複製します。空の通常フォルダだけを受け付けます */
	//------------------------------------------------------------------------------
	pub(super) fn new(destination: &Path, items: Option<&[Member]>) -> io::Result<Self> {
		// 選択コピーで対象がなければ展開を始めない
		if !destination.is_absolute() || matches!(items, Some([])) {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let metadata = fs::symlink_metadata(destination)?;
		// リンク経由の書き込みと、他の処理が使用中の領域への混入を防ぐ
		if !metadata.is_dir()
			|| metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
			|| fs::read_dir(destination)?.next().transpose()?.is_some()
		{
			return Err(io::ErrorKind::InvalidInput.into());
		}
		Ok(Self {
			destination: destination.into(),
			selected: items.map(|items| {
				items
					.iter()
					.map(|item| (item.name.clone(), false))
					.collect()
			}),
			created: HashSet::new(),
			listing: Listing::default(),
		})
	}

	//------------------------------------------------------------------------------
	/** 相対名・区分・展開サイズを検査し、選択した通常ファイルだけ新規作成します。失敗時は呼び出し元が片付けます */
	//------------------------------------------------------------------------------
	pub(super) fn open(
		&mut self,
		name: &str,
		directory: bool,
		size: u64,
	) -> io::Result<Option<File>> {
		self.listing.add(name, directory, size)?;
		// フォルダ選択は子孫にも適用する。親子を同時に選んだ場合も一度だけ出力する
		if let Some(selected) = &mut self.selected {
			let mut matched = false;
			let mut current = name;
			// 暗黙の親も検出し、親子の重複選択について全ての一致を記録する
			loop {
				// 完全に一致した成分だけを選択し、似た接頭辞を持つ兄弟への混入を防ぐ
				if let Some(found) = selected.get_mut(current) {
					*found = true;
					matched = true;
				}
				// 最上位の名前まで検査したら、当該項目の出力を判断する
				let Some((parent, _)) = current.rsplit_once('/') else {
					break;
				};
				current = parent;
			}
			// 選択されていない枝のフォルダも作らない
			if !matched {
				return Ok(None);
			}
		}
		let mut path = self.destination.to_path_buf();
		let mut parts = name.split('/').peekable();
		// 検査した名前から一段ずつ新規作成し、短い別名などで既存項目に到達した場合は中止する
		while let Some(part) = parts.next() {
			path.push(part);
			// ファイルの上書きは許可せず、本文の書き込みは形式ごとの処理へ委ねる
			if !directory && parts.peek().is_none() {
				return File::create_new(path).map(Some);
			}
			// 同じ表記で作成済みの親だけを再利用する
			if !self.created.contains(&path) {
				fs::create_dir(&path)?;
				self.created.insert(path.clone());
			}
		}
		Ok(None)
	}

	//------------------------------------------------------------------------------
	/** 全項目の検査後に選択の取りこぼしがないことを確認します。失敗時の削除は呼び出し元が行います */
	//------------------------------------------------------------------------------
	pub(super) fn finish(self) -> io::Result<()> {
		// 存在しない選択を含む場合は部分的な結果をクリップボードに渡さない
		if self
			.selected
			.is_some_and(|items| items.values().any(|found| !found))
		{
			return Err(invalid());
		}
		Ok(())
	}
}

//------------------------------------------------------------------------------
/**
 * ワーカーで TAR を先頭から検査し、指定された通常ファイルだけを取り出します
 *
 * # Arguments
 *
 * - `input`: TAR の先頭から読めるストリーム。復号や伸長は呼び出し元で指定します
 * - `open`: 内部の相対パス、フォルダ区分、展開サイズ（byte）を受け取ります。
 *   出力先を返すと本文を書き込み、None では検査のため本文を読み捨てます
 *
 * # Errors
 *
 * リンクや特殊項目、不正なパス、上限超過、読み書きの失敗を返します。
 * 末尾の検査が完了するまで結果を確定せず、失敗時は呼び出し元が部分出力を破棄します
 */
//------------------------------------------------------------------------------
pub(super) fn scan(
	input: impl Read,
	mut open: impl FnMut(&str, bool, u64) -> io::Result<Option<File>>,
) -> io::Result<()> {
	let left = Cell::new(HEADER_LIMIT);
	let mut archive = tar::Archive::new(Limited { input, left: &left });
	let mut remaining = DATA_LIMIT;
	// ヘッダーの順に全項目を処理し、選択外も含めた展開量と項目数を制限する
	for (index, entry) in archive.entries()?.enumerate() {
		let mut item = entry?;
		let kind = item.header().entry_type();
		// リンクや特殊ファイル、データを持つフォルダは取り出さない
		if index >= ITEM_LIMIT
			|| !(kind.is_file() || kind.is_dir())
			|| (kind.is_dir() && item.size() != 0)
		{
			return Err(invalid());
		}
		let path = relative(&item.path_bytes(), kind.is_dir())?;
		remaining = remaining.checked_sub(item.size()).ok_or_else(invalid)?;
		// TAR の "./" は作業領域自身を指すため一覧にも出力にも含めない
		if !path.as_os_str().is_empty() {
			let name = path.to_str().ok_or_else(invalid)?.replace('\\', "/");
			let output = open(&name, kind.is_dir(), item.size())?;
			left.set(item.size() + 1);
			// 非選択時にも本文を消費し、末尾まで整合性を確認する
			let count = match output {
				Some(mut file) => io::copy(&mut item, &mut file)?,
				None => io::copy(&mut item, &mut io::sink())?,
			};
			// 宣言されたデータが足りない場合は書庫全体を失敗とする
			if count != item.size() {
				return Err(invalid());
			}
		}
		left.set(HEADER_LIMIT);
	}
	// 終端ブロックの後も CRC とサイズの検査が完了するまで読み、非ゼロの追記を拒否する
	if HEADER_LIMIT - left.get() < 512 {
		return Err(invalid());
	}
	let mut tail = archive.into_inner();
	let mut buf = [0; 8192];
	// 余白を読み切り、圧縮ストリームの検査エラーも伝播する
	loop {
		let n = tail.read(&mut buf)?;
		// 入力が終わった時点で全ての検査が完了する
		if n == 0 {
			break;
		}
		// 終端以降に別の項目が隠れている書庫は受け付けない
		if buf[..n].iter().any(|&b| b != 0) {
			return Err(invalid());
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 絶対パスの TGZ をワーカーで一度読み、書庫の指紋と暗黙の親を含む一覧を返します
 *
 * # Errors
 *
 * 読み取り、検査、指紋計算に失敗した場合は一覧を破棄します。外部への書き込みは行いません
 */
//------------------------------------------------------------------------------
pub(super) fn contents(path: &Path) -> io::Result<Vec<Member>> {
	let mut source = open(path)?;
	let mut reader = DigestReader::new(&mut source)?;
	let mut listing = Listing {
		merge_directories: true,
		..Listing::default()
	};
	scan(MultiGzDecoder::new(&mut reader), |name, directory, size| {
		listing.add(name, directory, size)?;
		Ok(None)
	})?;
	Ok(listing.finish(reader.finish()?))
}

//------------------------------------------------------------------------------
/**
 * ワーカーで書庫の指紋を照合し、選択した項目を階層付きで出力します
 *
 * # Arguments
 *
 * - `path`: 一覧を作成した TGZ の絶対パス
 * - `items`: 呼び出し元が同じ書庫の指紋を持つことを検査した選択項目
 * - `destination`: 呼び出し元が排他的に所有する空の作業フォルダ
 *
 * # Errors
 *
 * 差し替え検出時は書き込みを開始しません。作業中の失敗では呼び出し元が出力を破棄します
 */
//------------------------------------------------------------------------------
pub(super) fn copy_members(path: &Path, items: &[Member], destination: &Path) -> io::Result<()> {
	let first = items.first().ok_or(io::ErrorKind::InvalidInput)?;
	let mut source = open(path)?;
	// 書き換えを共有しない同じハンドルを照合からコピー完了まで使う
	if fingerprint(&mut source)? != first.fingerprint {
		return Err(io::Error::new(
			io::ErrorKind::InvalidData,
			"一覧を開いた後に書庫が変更されました。",
		));
	}
	let mut output = Output::new(destination, Some(items))?;
	output.listing.merge_directories = true;
	scan(MultiGzDecoder::new(source), |name, directory, size| {
		output.open(name, directory, size)
	})?;
	output.finish()
}

//------------------------------------------------------------------------------
/**
 * ワーカー上で source の通常ファイルとフォルダだけを stage に展開し、同じ親の name へ移します。
 * 既存項目には書き込まず、破損・競合・上限超過時の作業領域の削除は呼び出し元が行います
 */
//------------------------------------------------------------------------------
pub(super) fn extract(source: &Path, name: &str, stage: &Path) -> io::Result<()> {
	// 書庫名から出力先の親を変更できないようにする
	if !valid(name) {
		return Err(invalid());
	}
	let destination = source.with_file_name(name);
	// 競合が判明していれば、作業領域への書き込みを開始しない
	if destination.try_exists()? {
		return Err(io::ErrorKind::AlreadyExists.into());
	}
	let content = stage.join("content");
	fs::create_dir(&content)?;
	let input = MultiGzDecoder::new(open(source)?);
	let mut output = Output::new(&content, None)?;
	output.listing.merge_directories = true;
	scan(input, |name, directory, size| {
		output.open(name, directory, size)
	})?;
	output.finish()?;
	commit(&content, &destination, name)
}

//------------------------------------------------------------------------------
/**
 * 検査済みの作業領域 content を destination へ移します。唯一の同名ルート name は重ねません。
 * 読み取りや移動に失敗した場合、確定前の成果物は呼び出し元の作業領域に残ります
 */
//------------------------------------------------------------------------------
pub(super) fn commit(content: &Path, destination: &Path, name: &str) -> io::Result<()> {
	let mut children = fs::read_dir(content)?;
	// ルートが複数ある場合やファイルだけの場合は全体をフォルダとして移す
	let completed = match children.next().transpose()? {
		Some(child)
			if children.next().transpose()?.is_none()
				&& child.file_type()?.is_dir()
				&& child.file_name().eq_ignore_ascii_case(name) =>
		{
			child.path()
		}
		_ => content.to_path_buf(),
	};
	move_new(&completed, destination)
}

//------------------------------------------------------------------------------
/**
 * 所有する作業用ファイルまたはフォルダを、同じボリュームの未使用の絶対パスへ移します。
 * 競合や移動失敗時は既存項目を上書きせず、作業用項目は呼び出し元が削除します
 */
//------------------------------------------------------------------------------
pub(super) fn move_new(completed: &Path, destination: &Path) -> io::Result<()> {
	let wide = |path: &Path| {
		path.as_os_str()
			.encode_wide()
			.chain([0])
			.collect::<Vec<_>>()
	};
	let from = wide(completed);
	let to = wide(destination);
	// 途中の NUL による別パスへの移動を防ぐ
	if !completed.is_absolute()
		|| !destination.is_absolute()
		|| from[..from.len() - 1].contains(&0)
		|| to[..to.len() - 1].contains(&0)
	{
		return Err(io::ErrorKind::InvalidInput.into());
	}
	// SAFETY: 両方とも呼び出し中有効な NUL 終端文字列。MoveFileW は既存の宛先を置換しない
	if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

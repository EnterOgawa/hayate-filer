//------------------------------------------------------------------------------
/*!
 * - ファイル: picture.rs
 * - 概要: ノートへのページ取り込みと画像の保存・プレビュー
 * - バージョン: 01.10.00
 * - 作成日: 2026/12/25
 * - 制作者: Shunji Ogawa
 * - 著作権: Copyright (c) 2026 EnterSystem CO.,LTD.
 *
 * ライセンス:
 * SPDX-License-Identifier: Apache-2.0
 * 本ファイルには Apache License, Version 2.0 が適用されます。
 * <https://www.apache.org/licenses/LICENSE-2.0>
 *
 * 会社名: EnterSystem
 */
//------------------------------------------------------------------------------

use super::{
	super::{clipboard, storage::Document},
	*,
};
use std::{
	collections::HashMap,
	fs::{self, File},
	io::{Read, Write},
	path::Path,
	sync::Arc,
};
use windows_sys::Win32::Graphics::Gdi as g;

pub(super) const ASSETS: &str = ".HayateNotesImages";

const MAX: usize = 64 * 1024 * 1024;

/// 一回のページ貼り付けで取得した標準形式です
pub(in crate::win32::editor) struct Clip {
	/// 矩形のテキスト選択です
	rect: bool,
	/// 編集可能な本文です
	text: String,
	/// 画像として提供されたページ表示です
	image: Option<Vec<u8>>,
	/// コピー元ファイルです
	files: Vec<PathBuf>,
}

//------------------------------------------------------------------------------
/** 新規ファイルだけを作成し、書込失敗では今回の不完全な出力を取り除きます */
//------------------------------------------------------------------------------
fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
	let mut output = File::create_new(path)?;
	if let Err(err) = output.write_all(bytes).and_then(|_| output.sync_all()) {
		drop(output);
		let _ = fs::remove_file(path);
		return Err(err);
	}
	Ok(())
}

impl Clip {
	//------------------------------------------------------------------------------
	/** UI スレッドで本文と実ファイルを取得し、どちらもなければ画像を読みます。途中で更新された場合は取り込みません */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn read(owner: HWND) -> io::Result<Self> {
		// SAFETY: データを保持せず OS の更新番号だけを読む
		let sequence =
			|| unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() };
		let before = sequence();
		let files = clipboard::files(owner)?;
		let (text, rect) = match clipboard::read(owner) {
			Ok(pair) => pair,
			Err(e) if e.kind() == io::ErrorKind::NotFound || !files.is_empty() => {
				(String::new(), false)
			}
			Err(e) => return Err(e),
		};
		let clip = Self::choose(text, rect, files, || clipboard::dib(owner))?;
		if sequence() != before {
			return Err(io::Error::other(
				"クリップボードが変わりました。再度貼り付けてください。",
			));
		}
		Ok(clip)
	}

	//------------------------------------------------------------------------------
	/** 本文や添付を優先し、全体のプレビュー画像は必要なときだけ取得します */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn choose(
		mut text: String,
		rect: bool,
		files: Vec<PathBuf>,
		bitmap: impl FnOnce() -> io::Result<Option<Vec<u8>>>,
	) -> io::Result<Self> {
		let image = if files.is_empty() && text.trim().is_empty() {
			bitmap()?
		} else {
			None
		};
		if image.is_some() {
			text.clear();
		} else if files.is_empty() && text.is_empty() {
			return Err(io::Error::other(
				"本文、画像またはファイルをコピーしてください。",
			));
		}
		Ok(Self {
			text,
			rect,
			image,
			files,
		})
	}

	//------------------------------------------------------------------------------
	/** 本文への貼り付けを一回の編集にまとめ、文字だけの場合は矩形指定を引き継ぎます */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn action(self, rect: bool) -> super::super::Action {
		use super::super::Action;
		if !self.files.is_empty() {
			Action::NoteFiles(self.text, self.files)
		} else if let Some(image) = self.image {
			Action::NoteImage(image)
		} else {
			Action::Insert(self.text, rect || self.rect)
		}
	}

	//------------------------------------------------------------------------------
	/** root 内の選択した parent に先頭行を名前としたページを新規保存し、同名なら連番を付けます */
	//------------------------------------------------------------------------------
	pub(super) fn page(self, root: &Path, parent: &Path) -> io::Result<PathBuf> {
		let mut body = self.text;
		if body.trim().is_empty()
			&& let Some(first) = self.files.first()
		{
			body = first
				.file_name()
				.unwrap_or_default()
				.to_string_lossy()
				.into_owned();
		}
		let title: String = body
			.lines()
			.map(str::trim)
			.find(|l| !l.is_empty())
			.unwrap_or("画像")
			.to_owned();
		if !self.files.is_empty() {
			body.push_str("\n\n");
			body.push_str(&Cache::new(root.to_owned()).attach(&self.files)?);
		}
		if let Some(dib) = self.image {
			let mark = Cache::new(root.to_owned()).save(dib)?;
			if !body.is_empty() {
				body.push_str("\n\n");
			}
			body.push_str(&mark);
		}
		write_page(parent, &title, &body)
	}
}

//------------------------------------------------------------------------------
/** 指定したタイトルから安全なファイル名を作り、本文だけを新規保存します。既存名には連番を付けます */
//------------------------------------------------------------------------------
pub(super) fn write_page(parent: &Path, title: &str, body: &str) -> io::Result<PathBuf> {
	let title: String = title
		.chars()
		.take(60)
		.map(|c| {
			if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
				'_'
			} else {
				c
			}
		})
		.collect();
	let title = title.trim_end_matches([' ', '.']);
	let title =
		if title.is_empty() || !crate::win32::rename::valid_name(format!("{title}.txt").as_ref()) {
			"貼り付けたページ"
		} else {
			title
		};
	for i in 1..=10000 {
		let path = parent.join(if i == 1 {
			format!("{title}.txt")
		} else {
			format!("{title} ({i}).txt")
		});
		match write(&path, body.as_bytes()) {
			Ok(()) => return Ok(path),
			Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
			Err(e) => return Err(e),
		}
	}
	Err(io::ErrorKind::AlreadyExists.into())
}

/// 検証済みの無圧縮画像です
struct Bitmap {
	/// 横画素数です
	width: i32,
	/// 上下方向を含む高さです
	height: i32,
	/// 画素当たりのビット数です
	bits: u16,
	/// 画素列です
	data: Vec<u8>,
}

impl Bitmap {
	//------------------------------------------------------------------------------
	/** Windows DIB の寸法・色形式と必要長を検査し、余分な領域を保存しません */
	//------------------------------------------------------------------------------
	fn parse(data: &[u8]) -> io::Result<Self> {
		let bad = || io::Error::other("24 / 32 ビットの標準ビットマップを使用してください。");
		if data.len() < 40 {
			return Err(bad());
		}
		let word = |i: usize| i32::from_le_bytes(data[i..i + 4].try_into().unwrap());
		let (header, width, height, bits) = (
			word(0),
			word(4),
			word(8),
			u16::from_le_bytes([data[14], data[15]]),
		);
		if !matches!(header, 40 | 108 | 124)
			|| !(1..=32768).contains(&width)
			|| !(1..=32768).contains(&height.unsigned_abs())
			|| data[12..14] != [1, 0]
			|| !matches!(bits, 24 | 32)
			|| !matches!(word(16), 0 | 3)
			|| word(32) != 0
		{
			return Err(bad());
		}
		let mut offset = header as usize;
		if word(16) == 3 {
			if data.len() < 52
				|| bits != 32
				|| [word(40), word(44), word(48)] != [0xff0000, 0xff00, 0xff]
			{
				return Err(bad());
			}
			offset = offset.max(52);
		}
		let bytes =
			(width as usize * bits as usize).div_ceil(32) * 4 * height.unsigned_abs() as usize;
		if bytes > MAX {
			return Err(bad());
		}
		Ok(Self {
			width,
			height,
			bits,
			data: data.get(offset..offset + bytes).ok_or_else(bad)?.to_vec(),
		})
	}
}

/// 一画面内に必要な画像を編集ワーカーで保持します
pub(in crate::win32::editor) struct Cache {
	/// ノートのルートです
	root: PathBuf,
	/// ファイル名ごとの表示中画像です
	loaded: HashMap<String, Arc<Bitmap>>,
	/// 画像の文書位置と画面位置の対応です
	pub(in crate::win32::editor) layout: Layout,
	/// 本文の画素幅と一行の高さです
	metrics: (usize, usize),
	/// 計測した行高と半角幅です
	pub(in crate::win32::editor) unit: (i32, i32),
}

/// 本文の一行を占める画像の表示範囲です
#[derive(Clone)]
struct Span {
	/// 利用者が設定した表示幅です。未指定なら原寸を上限にします
	width: Option<usize>,
	/// 表の内容と現在の画面寸法での配置です
	table: Option<(Arc<super::table::Table>, Arc<super::table::Geometry>)>,
	/// 参照行の番号です
	line: usize,
	/// 画像先頭の画面行です
	top: usize,
	/// 表示上の高さです
	rows: usize,
	/// 添付の識別子です
	id: String,
	/// 元の画素寸法です
	size: (usize, usize),
}

/// 本文の編集行とスクロール位置を相互変換する読み取り専用の配置です
#[derive(Default, Clone)]
pub(in crate::win32::editor) struct Layout(Arc<Vec<Span>>);

impl Layout {
	//------------------------------------------------------------------------------
	/** 指定された本文行に配置した表とセルの境界を返します */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn table(
		&self,
		line: usize,
	) -> Option<(&super::table::Table, &super::table::Geometry)> {
		let s = &self.0[self.0.binary_search_by_key(&line, |s| s.line).ok()?];
		s.table.as_ref().map(|(t, g)| (t.as_ref(), g.as_ref()))
	}
	//------------------------------------------------------------------------------
	/** 指定した論理行の先頭画面行を返します。文末を指定すると表示全体の高さになります */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn screen(&self, line: usize) -> usize {
		let i = self.0.partition_point(|s| s.line < line);
		if i == 0 {
			return line;
		}
		let s = &self.0[i - 1];
		s.top + s.rows + (line - s.line - 1)
	}
	//------------------------------------------------------------------------------
	/** 画像の途中の画面行はすべて同一の参照行に対応付けます */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn line(&self, row: usize) -> usize {
		let i = self.0.partition_point(|s| s.top <= row);
		if i == 0 {
			return row;
		}
		let s = &self.0[i - 1];
		s.line + (row + 1).saturating_sub(s.top + s.rows)
	}
}

/// 可視領域と交差する画像です
#[derive(Clone)]
pub(in crate::win32::editor) struct Preview {
	/// 本文で指定された画像幅です。表内では設定しません
	width: Option<usize>,
	/// 開始行です
	top: usize,
	/// 画像が占める画面上の行数です
	rows: usize,
	/// 描画に使う不変画像です
	image: Arc<Bitmap>,
}

//------------------------------------------------------------------------------
/** 作業スレッドで圧縮画像を上限内の上から下への DIB に変換します。失敗時も WinRT を解放します */
//------------------------------------------------------------------------------
pub(super) fn decode(bytes: &[u8]) -> io::Result<Vec<u8>> {
	use windows::{
		Graphics::Imaging::{
			BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat, BitmapTransform,
			ColorManagementMode, ExifOrientationMode,
		},
		Storage::Streams::{DataWriter, InMemoryRandomAccessStream},
		Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
	};
	if bytes.len() > MAX {
		return Err(io::ErrorKind::InvalidData.into());
	}
	// SAFETY: ワーカーで初期化し、下のクロージャで生成した全オブジェクトの解放後に解除する
	unsafe { RoInitialize(RO_INIT_MULTITHREADED) }?;
	let result = (|| -> io::Result<Vec<u8>> {
		let stream = InMemoryRandomAccessStream::new()?;
		let writer = DataWriter::CreateDataWriter(&stream)?;
		writer.WriteBytes(bytes)?;
		if writer.StoreAsync()?.join()? as usize != bytes.len() {
			return Err(io::ErrorKind::WriteZero.into());
		}
		writer.DetachStream()?;
		stream.Seek(0)?;
		let decoder = BitmapDecoder::CreateAsync(&stream)?.join()?;
		let (w, h) = (decoder.PixelWidth()?, decoder.PixelHeight()?);
		if !(1..=32768).contains(&w)
			|| !(1..=32768).contains(&h)
			|| w as usize * h as usize > MAX / 4
		{
			return Err(io::ErrorKind::InvalidData.into());
		}
		let pixels = decoder
			.GetPixelDataTransformedAsync(
				BitmapPixelFormat::Bgra8,
				BitmapAlphaMode::Straight,
				&BitmapTransform::new()?,
				ExifOrientationMode::IgnoreExifOrientation,
				ColorManagementMode::DoNotColorManage,
			)?
			.join()?
			.DetachPixelData()?;
		let mut dib = vec![0; 40];
		for (i, n) in [
			(0, 40),
			(4, w as i32),
			(8, -(h as i32)),
			(12, 1 | (32 << 16)),
		] {
			dib[i..i + 4].copy_from_slice(&n.to_le_bytes());
		}
		dib.extend_from_slice(&pixels);
		Ok(dib)
	})();
	// SAFETY: 同じワーカー上で初期化成功一回に対応する
	unsafe { RoUninitialize() };
	result
}

//------------------------------------------------------------------------------
/** 従来の画像行と表示幅付きの画像行だけを受け取り、数値以外のファイル名を拒否します */
//------------------------------------------------------------------------------
pub(in crate::win32::editor) fn reference(line: &str) -> Option<(&str, Option<usize>)> {
	let value = line
		.strip_prefix("![画像](.HayateNotesImages/")?
		.strip_suffix(')')?;
	let (name, width) = if let Some((name, size)) = value.split_once(" \"width=") {
		let width = size.strip_suffix('"')?.parse::<usize>().ok()?;
		if !(1..=32768).contains(&width) {
			return None;
		}
		(name, Some(width))
	} else {
		(value, None)
	};
	let id = name.strip_suffix(".bmp")?;
	(!id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_digit()))
		.then_some((id, width))
}

impl Cache {
	//------------------------------------------------------------------------------
	/** 添付行だけを照合し、ノート直下の専用領域にある通常ファイルを返します。欠落や領域外への参照は拒否します */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn attachment(&self, line: &str) -> io::Result<Option<PathBuf>> {
		let Some((name, relative)) = line
			.strip_prefix('[')
			.and_then(|s| s.strip_suffix(')'))
			.and_then(|s| s.split_once("](.HayateNotesImages/"))
		else {
			return Ok(None);
		};
		let Some((id, file)) = relative.split_once('/') else {
			return Err(io::ErrorKind::InvalidData.into());
		};
		if name != file
			|| !crate::win32::rename::valid_name(file.as_ref())
			|| id.is_empty()
			|| id.len() > 39
			|| !id.bytes().all(|c| c.is_ascii_digit())
		{
			return Err(io::Error::other("添付ファイルの参照が正しくありません。"));
		}
		let dir = self.directory()?;
		let slot = dir.join(id);
		let path = slot.join(file);
		if !fs::symlink_metadata(&slot)?.file_type().is_dir()
			|| !fs::symlink_metadata(&path)?.file_type().is_file()
			|| path.canonicalize()? != dir.canonicalize()?.join(id).join(file)
		{
			return Err(io::ErrorKind::PermissionDenied.into());
		}
		Ok(Some(path))
	}

	//------------------------------------------------------------------------------
	/** 原本を残して専用フォルダに添付を複製し、画像には表示用の参照も追加します。失敗時は完成済みの複製を残します */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn attach(&self, paths: &[PathBuf]) -> io::Result<String> {
		if let Err(e) = fs::create_dir(self.root.join(ASSETS))
			&& e.kind() != io::ErrorKind::AlreadyExists
		{
			return Err(e);
		}
		let dir = self.directory()?;
		let mut body = String::new();
		for path in paths {
			let name = path
				.file_name()
				.and_then(|v| v.to_str())
				.filter(|v| crate::win32::rename::valid_name(v.as_ref()))
				.ok_or(io::ErrorKind::InvalidInput)?;
			if !path.is_absolute() || !fs::metadata(path)?.is_file() {
				return Err(io::Error::other("添付するファイルを選択してください。"));
			}
			let id = std::time::SystemTime::now()
				.duration_since(std::time::UNIX_EPOCH)
				.unwrap_or_default()
				.as_nanos();
			let slot = dir.join(id.to_string());
			fs::create_dir(&slot)?;
			let target = slot.join(name);
			let mut input = File::open(path)?;
			let mut output = File::create_new(&target)?;
			if let Err(e) = io::copy(&mut input, &mut output).and_then(|_| output.sync_all()) {
				drop(output);
				let _ = fs::remove_file(&target);
				let _ = fs::remove_dir(&slot);
				return Err(e);
			}
			drop(output);
			body.push_str(&format!("[{name}]({ASSETS}/{id}/{name})\n"));
			if let Some(ext) = path.extension().and_then(|v| v.to_str())
				&& matches!(
					ext.to_ascii_lowercase().as_str(),
					"png" | "jpg" | "jpeg" | "gif" | "bmp" | "tif" | "tiff" | "webp"
				)
				&& fs::metadata(&target)?.len() <= MAX as u64
				&& let Ok(bytes) = fs::read(&target)
				&& let Ok(dib) = decode(&bytes)
				&& let Ok(mark) = self.save(dib)
			{
				body.push_str(&mark);
			}
		}
		Ok(body)
	}

	//------------------------------------------------------------------------------
	/** root のノートだけを対象に空のキャッシュを用意します */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn new(root: PathBuf) -> Self {
		Self {
			root,
			loaded: HashMap::new(),
			layout: Layout::default(),
			metrics: (0, 0),
			unit: (16, 8),
		}
	}

	//------------------------------------------------------------------------------
	/** 画像の保存場所を検証し、外部リンクへの書き込みを拒否します */
	//------------------------------------------------------------------------------
	fn directory(&self) -> io::Result<PathBuf> {
		let dir = self.root.join(ASSETS);
		if !fs::symlink_metadata(&dir)?.file_type().is_dir()
			|| dir.canonicalize()?.parent() != Some(self.root.canonicalize()?.as_path())
		{
			return Err(io::ErrorKind::PermissionDenied.into());
		}
		Ok(dir)
	}

	//------------------------------------------------------------------------------
	/** 画像を新規 BMP に保存できた場合だけ本文に埋め込む参照と余白を返します */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn save(&self, dib: Vec<u8>) -> io::Result<String> {
		self.save_tracked(dib, &mut Vec::new())
	}

	//------------------------------------------------------------------------------
	/** 保存に成功した画像だけを作成済み一覧に記録し、本文用の参照を返します */
	//------------------------------------------------------------------------------
	pub(super) fn save_tracked(
		&self,
		dib: Vec<u8>,
		created: &mut Vec<PathBuf>,
	) -> io::Result<String> {
		let dib = if dib.starts_with(b"\x89PNG\r\n\x1a\n") {
			decode(&dib)?
		} else {
			dib
		};
		let b = Bitmap::parse(&dib)?;
		let mut bytes = vec![0u8; 54];
		bytes[..2].copy_from_slice(b"BM");
		for (i, n) in [
			(2, b.data.len() as i32 + 54),
			(10, 54),
			(14, 40),
			(18, b.width),
			(22, b.height),
			(26, 1 | ((b.bits as i32) << 16)),
		] {
			bytes[i..i + 4].copy_from_slice(&n.to_le_bytes());
		}
		bytes.extend_from_slice(&b.data);
		if let Err(err) = fs::create_dir(self.root.join(ASSETS))
			&& err.kind() != io::ErrorKind::AlreadyExists
		{
			return Err(err);
		}
		let id = std::time::SystemTime::now()
			.duration_since(std::time::UNIX_EPOCH)
			.unwrap_or_default()
			.as_nanos();
		let path = self.directory()?.join(format!("{id}.bmp"));
		write(&path, &bytes)?;
		created.push(path);
		Ok(format!("![画像]({ASSETS}/{id}.bmp)\n"))
	}

	//------------------------------------------------------------------------------
	/** 数字だけの識別子に限り専用フォルダから読みます。不正な画像では参照文字列を残します */
	//------------------------------------------------------------------------------
	fn load(&self, id: &str) -> io::Result<Bitmap> {
		let path = self.directory()?.join(format!("{id}.bmp"));
		if !fs::symlink_metadata(&path)?.file_type().is_file()
			|| !path.canonicalize()?.starts_with(self.root.canonicalize()?)
		{
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let mut buf = Vec::new();
		File::open(path)?
			.take(MAX as u64 + 54)
			.read_to_end(&mut buf)?;
		Bitmap::parse(buf.get(14..).ok_or(io::ErrorKind::InvalidData)?)
	}

	//------------------------------------------------------------------------------
	/** ワーカーで変更行の画像識別子を調べ、書体・幅に合わせて本文と重ならない高さを確保します */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn arrange(
		&mut self,
		doc: &mut Document,
		width: usize,
		dy: usize,
	) {
		let metrics = (width.max(1), dy.max(1));
		if doc.layout_changes.is_none() && self.metrics == metrics {
			return;
		}
		self.metrics = metrics;
		if let Some(range) = doc.layout_changes.take() {
			let mut spans = std::mem::take(&mut self.layout.0);
			let entries = Arc::make_mut(&mut spans);
			entries.retain(|s| s.line < doc.len() && !range.contains(&s.line));
			let mut used: usize = entries
				.iter()
				.filter_map(|s| s.table.as_ref())
				.flat_map(|(t, _)| &t.cells)
				.flat_map(|c| &c.images)
				.filter_map(|a| a.preview.as_ref())
				.map(|p| p.image.data.len())
				.sum();
			for line in range.start..range.end.min(doc.len()) {
				let Ok(text) = doc.line(line) else { continue };
				if let Some(mut table) = super::table::Table::parse(&text) {
					for a in table.cells.iter_mut().flat_map(|c| &mut c.images) {
						if used >= MAX {
							break;
						}
						if let Ok(bitmap) = self.load(&a.id) {
							used += bitmap.data.len();
							if used <= MAX {
								a.preview = Some(Preview {
									width: None,
									top: 0,
									rows: 8,
									image: Arc::new(bitmap),
								})
							}
						}
					}
					entries.push(Span {
						width: None,
						line,
						top: 0,
						rows: 1,
						id: String::new(),
						size: (1, 1),
						table: Some((Arc::new(table), Arc::default())),
					});
					continue;
				}
				let Some((id, width)) = reference(&text) else {
					continue;
				};
				let Ok(size) = self.dimensions(id) else {
					continue;
				};
				entries.push(Span {
					width,
					table: None,
					line,
					top: 0,
					rows: 1,
					id: id.to_owned(),
					size,
				});
			}
			entries.sort_unstable_by_key(|s| s.line);
			self.layout.0 = spans;
		}
		let mut added = 0;
		for s in Arc::make_mut(&mut self.layout.0) {
			s.top = s.line + added;
			if let Some((t, g)) = &mut s.table {
				if s.size != metrics || g.height() == 0 {
					*g = Arc::new(t.geometry(width as i32, self.unit));
					s.size = metrics;
				}
				s.rows = (g.height() as usize).div_ceil(metrics.1);
				added += s.rows - 1;
				continue;
			}
			let (w, h) = s.size;
			s.rows = (h * s.width.unwrap_or(w).min(metrics.0))
				.min(32768 * w)
				.div_ceil(w * metrics.1)
				.max(1);
			added += s.rows - 1;
		}
	}

	//------------------------------------------------------------------------------
	/** 配置には検証した専用 BMP の先頭だけを読み、画素の読み込みは表示時に限定します */
	//------------------------------------------------------------------------------
	fn dimensions(&self, id: &str) -> io::Result<(usize, usize)> {
		let path = self.directory()?.join(format!("{id}.bmp"));
		if !fs::symlink_metadata(&path)?.file_type().is_file()
			|| !path.canonicalize()?.starts_with(self.root.canonicalize()?)
		{
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let mut buf = [0u8; 26];
		File::open(path)?.read_exact(&mut buf)?;
		let w = u32::from_le_bytes(buf[18..22].try_into().unwrap());
		let h = i32::from_le_bytes(buf[22..26].try_into().unwrap()).unsigned_abs();
		if &buf[..2] != b"BM" || !(1..=32768).contains(&w) || !(1..=32768).contains(&h) {
			return Err(io::ErrorKind::InvalidData.into());
		}
		Ok((w as usize, h as usize))
	}

	//------------------------------------------------------------------------------
	/** 開始画面行と行数から表示する画像だけを取得します。破損時は本文の参照を残します */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn visible(&mut self, start: usize, count: usize) -> Vec<Preview> {
		let mut active = HashMap::new();
		let mut out = Vec::new();
		let mut size = 0;
		let i = self.layout.0.partition_point(|s| s.top + s.rows <= start);
		for span in self.layout.0[i..]
			.iter()
			.take_while(|s| s.top < start + count)
		{
			if span.table.is_some() {
				continue;
			}
			let id = &span.id;
			let Some(image) = self
				.loaded
				.get(id)
				.cloned()
				.or_else(|| self.load(id).ok().map(Arc::new))
			else {
				continue;
			};
			size += image.data.len();
			if size > MAX {
				break;
			}
			active.insert(id.clone(), image.clone());
			out.push(Preview {
				width: span.width,
				top: span.top,
				rows: span.rows,
				image,
			});
		}
		self.loaded = active;
		out
	}
}

impl Preview {
	//------------------------------------------------------------------------------
	/** 貼り付け前に画像を検査してセル内の表示用に保持します */
	//------------------------------------------------------------------------------
	pub(super) fn dib(data: &[u8]) -> io::Result<Self> {
		Ok(Self {
			width: None,
			top: 0,
			rows: 8,
			image: Arc::new(Bitmap::parse(data)?),
		})
	}
	//------------------------------------------------------------------------------
	/** 画像の先頭に対応する画面行を返します */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn start(&self) -> usize {
		self.top
	}

	//------------------------------------------------------------------------------
	/** 表示可能な幅と行高から画像の実描画寸法を返します */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn extent(&self, width: i32, dy: i32) -> (i32, i32) {
		let b = &self.image;
		let h = b.height.abs();
		let scale = (width.min(self.width.unwrap_or(b.width as usize) as i32) as f64
			/ b.width as f64)
			.min((self.rows as f64 * dy as f64) / h as f64);
		let (w, high) = (
			(b.width as f64 * scale).round() as i32,
			(h as f64 * scale).round() as i32,
		);
		(w.max(1), high.max(1))
	}

	//------------------------------------------------------------------------------
	/** 検査済みの BMP を編集用の上から下の不透明 BGRA に複製し、原画像は変更しません */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn pixels(&self) -> (i32, i32, Vec<u8>) {
		let b = &self.image;
		let w = b.width as usize;
		let h = b.height.unsigned_abs() as usize;
		let bytes = b.bits as usize / 8;
		let stride = (w * bytes).next_multiple_of(4);
		let mut pixels = vec![255; w * h * 4];
		for (y, row) in pixels.chunks_exact_mut(w * 4).enumerate() {
			let start = if b.height < 0 { y } else { h - 1 - y } * stride;
			for (out, src) in row
				.as_chunks_mut::<4>()
				.0
				.iter_mut()
				.zip(b.data[start..start + w * bytes].chunks_exact(bytes))
			{
				out[..3].copy_from_slice(&src[..3]);
			}
		}
		(b.width, b.height.abs(), pixels)
	}

	//------------------------------------------------------------------------------
	/** 画像全体を一度だけ描画し、画面外の上部とルーラーをクリップします */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn draw(
		&self,
		dc: g::HDC,
		row: usize,
		x: i32,
		y: i32,
		dy: i32,
		width: i32,
	) {
		if row >= self.top + self.rows || width <= 0 {
			return;
		}
		let b = &self.image;
		let h = b.height.abs();
		let (w, high) = self.extent(width, dy);
		let shift = row.saturating_sub(self.top) as i32 * dy;
		if shift >= high {
			return;
		}
		let info = g::BITMAPINFO {
			bmiHeader: g::BITMAPINFOHEADER {
				biSize: 40,
				biWidth: b.width,
				biHeight: b.height,
				biPlanes: 1,
				biBitCount: b.bits,
				..Default::default()
			},
			..Default::default()
		};
		// SAFETY: 画素数と長さを検証済みの不変バッファを同期描画中保持し、行単位のクリップを復元する
		unsafe {
			let saved = g::SaveDC(dc);
			if saved == 0 {
				return;
			}
			g::IntersectClipRect(dc, x, y, x + width, y + self.rows as i32 * dy - shift);
			g::StretchDIBits(
				dc,
				x,
				y - shift,
				w,
				high,
				0,
				0,
				b.width,
				h,
				b.data.as_ptr().cast(),
				&info,
				g::DIB_RGB_COLORS,
				g::SRCCOPY,
			);
			g::RestoreDC(dc, saved);
		}
	}
}

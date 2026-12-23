//------------------------------------------------------------------------------
/*!
 * - ファイル: pages.rs
 * - 概要: 文書の行位置を間引いて記録し、最近のページだけを保持します。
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

use std::collections::VecDeque;
use std::fs::File;
use std::hash::{DefaultHasher, Hasher};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;

use super::{LINE_BYTES, codec::Format};

// 短い行では 1,000 行単位、長い行が続く場合は約 1 MiB ごとに次のページを始める。
const PAGE_LINES: usize = 1_000;
const PAGE_BYTES: u64 = 1 << 20;
// 本文の保持量は行数とバイト数の両方で制限する。
const CACHE_PAGES: usize = 10;
const CACHE_BYTES: usize = 16 << 20;
/// 索引作成時の読取単位（バイト）です。
pub(super) const BLOCK_BYTES: usize = 256 << 10;

/// 各行に続く元の改行です。改行のない末尾は None で表します。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::win32::editor) enum Ending {
	/// Windows の改行です。
	CrLf,
	/// 復帰のみの改行です。
	Cr,
	/// 改行文字のみの改行です。
	Lf,
}

impl Ending {
	//------------------------------------------------------------------------------
	/** 改行の ASCII 表現です。UTF-16 の文書では保存時に同じ順序で再符号化します。 */
	//------------------------------------------------------------------------------
	pub(super) fn as_str(self) -> &'static str {
		// 1 行ごとに記録した改行を元と同じ順序で出力する。
		match self {
			Self::CrLf => "\r\n",
			Self::Cr => "\r",
			Self::Lf => "\n",
		}
	}
}

/// 原本のページ境界です。行番号もバイト位置も 0 を起点とします。
#[derive(Clone, Copy)]
struct Anchor {
	/// 原本の行番号です。
	line: usize,
	/// 署名を含めて数えた、ページ先頭のバイト位置です。
	offset: u64,
}

/// 開いた原本と対応する疎な行索引です。
pub(super) struct Index {
	/// 開いた文書の符号化です。
	pub(super) format: Format,
	/// 行挿入時に使う最初の改行形式です。改行がない場合は CRLF です。
	pub(super) default_ending: Ending,
	/// 最終改行後の空行を含む総行数です。
	pub(super) lines: usize,
	/// 署名を含む原本のバイト数です。
	size: u64,
	/// 置換時の更新時刻変更と本文変更を区別するための一時的な照合値です。
	pub(super) checksum: u64,
	/// ページごとの開始位置だけを保持します。
	anchors: Vec<Anchor>,
}

/// キャッシュ内に限って保持する行本体と改行の位置です。
#[derive(Clone, Copy)]
struct Row {
	/// 改行を除いた本文の先頭バイト位置です。
	start: u64,
	/// 本文の直後のバイト位置です。
	end: u64,
	/// 原本の改行です。
	ending: Option<Ending>,
}

/// 編集済みの行と混ぜず、同じページは再復号時にもディスクを参照しません。
struct Page {
	/// 原本における開始位置です。
	anchor: Anchor,
	/// 読取時のバイト列をそのまま保持します。
	bytes: Vec<u8>,
	/// ページ先頭行からの相対行番号で参照します。
	rows: Vec<Row>,
}

/// 読み取り中の原本と、そのハンドル専用の行索引・キャッシュです。
pub(super) struct Source {
	/// 共用書き込みを許さず、ワーカーが破棄するまで同じ原本を参照します。
	file: File,
	/// 行番号とバイト位置を対応付けます。
	pub(super) index: Index,
	/// 最終アクセスが新しいページを先頭に保持します。
	cache: VecDeque<Page>,
}

//------------------------------------------------------------------------------
/** 本文の範囲と続く改行を順に返します。UTF-16 のコード単位の途中では判定しません。 */
//------------------------------------------------------------------------------
fn rows(bytes: &[u8], format: Format) -> impl Iterator<Item = (Range<usize>, Ending)> {
	let width = format.unit_bytes();
	let cr = format.ascii(b'\r');
	let lf = format.ascii(b'\n');
	let mut start = 0;
	std::iter::from_fn(move || {
		let rest = &bytes[start..];
		// 対応する旧来の符号化では改行コードはマルチバイト文字中に現れない。
		let skip = match width {
			1 => rest.iter().position(|b| matches!(b, b'\r' | b'\n'))?,
			_ => {
				rest.as_chunks::<2>()
					.0
					.iter()
					.position(|u| *u == cr || *u == lf)?
					* 2
			}
		};
		let end = start + skip;
		let body = start..end;
		start = end + width;
		// CR のすぐあとだけ LF を同じ改行に含め、空行を増やさない。
		let ending = if bytes[end..].starts_with(&lf[..width]) {
			Ending::Lf
		// CR に続く LF もここで消費し、次の行の先頭に残さない。
		} else if bytes[start..].starts_with(&lf[..width]) {
			start += width;
			Ending::CrLf
		} else {
			Ending::Cr
		};
		Some((body, ending))
	})
}

//------------------------------------------------------------------------------
/** 未完了の読取区間から、末尾の CR と区間をまたぐ文字を含まない最後の改行直後を返します。 */
//------------------------------------------------------------------------------
fn boundary(bytes: &[u8], filled: usize, format: Format) -> usize {
	let width = format.unit_bytes();
	let cr = format.ascii(b'\r');
	let lf = format.ascii(b'\n');
	// 末尾の CR は次の LF と対になる可能性があるので次の読取で処理する。
	let known = bytes.strip_suffix(&cr[..width]).unwrap_or(bytes);
	// 以前の読取で未処理の部分は最後の CR だけを再検査する。
	let start = filled.saturating_sub(width);
	known[start..]
		.chunks_exact(width)
		.rposition(|unit| unit == &cr[..width] || unit == &lf[..width])
		.map_or(0, |i| start + (i + 1) * width)
}

impl Index {
	//------------------------------------------------------------------------------
	/** file を requested（0 は自動）で走査し、開始時と読取後に progress を呼びます。失敗時は索引を破棄します。 */
	//------------------------------------------------------------------------------
	pub(super) fn open(
		file: &mut File,
		requested: usize,
		progress: &mut dyn FnMut(u64, u64) -> io::Result<()>,
	) -> io::Result<Self> {
		let size = file.metadata()?.len();
		progress(0, size)?;
		// 先頭の標本の上限は 1 ブロックであり、ファイル全体の大きさには依存しない。
		let mut sample = vec![0; size.min(BLOCK_BYTES as u64) as usize];
		file.read_exact(&mut sample)?;
		let format = Format::probe(&sample, requested, size == sample.len() as u64)?;
		// 文字コードの標本を先頭区間としても使い、短いファイル全体を再読込しない。
		sample.drain(..format.bom.len());
		Self::build(file, format, size, sample, progress)
	}

	//------------------------------------------------------------------------------
	/** 署名の直後から行境界を記録します。奇数長の UTF-16 や長すぎる単独行は確定前に拒否します。 */
	//------------------------------------------------------------------------------
	pub(super) fn scan(file: &mut File, format: Format) -> io::Result<Self> {
		let size = file.metadata()?.len();
		file.rewind()?;
		let mut signature = [0; 3];
		let bom = &mut signature[..format.bom.len()];
		file.read_exact(bom)?;
		// 出力先では署名を推測し直さず、保存前の形式と実際のバイト列を比較する。
		if bom != format.bom {
			return Err(io::ErrorKind::InvalidData.into());
		}
		// 保存時の再検証では読込画面に通知せず、開く操作の中止要求とも切り離す。
		Self::build(file, format, size, Vec::new(), |_, _| Ok(()))
	}

	//------------------------------------------------------------------------------
	/** bytes と file の残りを format で検証し、読込量と総量 size を progress に渡します。失敗時は索引を破棄します。 */
	//------------------------------------------------------------------------------
	fn build(
		file: &mut File,
		format: Format,
		size: u64,
		mut bytes: Vec<u8>,
		mut progress: impl FnMut(u64, u64) -> io::Result<()>,
	) -> io::Result<Self> {
		let width = format.unit_bytes();
		let mut offset = format.bom.len() as u64;
		// UTF-16 の途中で終わる入力を後続のコード単位処理へ渡さない。
		if size < offset || !(size - offset).is_multiple_of(width as u64) {
			return Err(io::ErrorKind::InvalidData.into());
		}
		let mut anchor = Anchor { line: 0, offset };
		let mut checksum = DefaultHasher::new();
		let mut index = Self {
			format,
			default_ending: Ending::CrLf,
			lines: 1,
			size,
			checksum: 0,
			anchors: vec![anchor],
		};
		let mut filled = 0;
		// バッファに未完の行だけを残し、全バイトを検証するまで繰り返す。
		while offset < size {
			// 初回は標本で既に 1 ブロック読み込んでいる場合がある。
			if bytes.len() == filled {
				let append = (size - offset - filled as u64).min(BLOCK_BYTES as u64) as usize;
				bytes.resize(filled + append, 0);
				file.read_exact(&mut bytes[filled..])?;
			}
			let last = size - offset == bytes.len() as u64;
			// 途中では CRLF・日本語・サロゲート対が分断されない行境界で処理する。
			let cut = if last {
				bytes.len()
			} else {
				boundary(&bytes, filled, format)
			};
			// 未完の単独行が無制限に伸びないよう、末尾の CR 1 個だけは保留する。
			if bytes.len() - cut > LINE_BYTES + width {
				return Err(io::ErrorKind::FileTooLarge.into());
			}
			index.format.validate(&bytes[..cut])?;
			// 同じ保存処理内の再読込にだけ使い、永続的な同一性の判定には使用しない。
			checksum.write(&bytes[..cut]);
			let mut end = 0;
			// 一定行数またはバイト数に達した行の直後だけを次のページの先頭とする。
			for (body, ending) in rows(&bytes[..cut], format) {
				// 後続の全文書で同じ上限を適用する。ファイル全体の行数制限は設けない。
				if body.len() > LINE_BYTES {
					return Err(io::ErrorKind::FileTooLarge.into());
				}
				// 新規行にも文書先頭で使用されている改行を使う。
				if index.lines == 1 {
					index.default_ending = ending;
				}
				end = body.end + ending.as_str().len() * width;
				let next = offset + end as u64;
				// 直前のページの開始行は、まだ最終行を含む現在の行数以下。
				if index.lines - anchor.line >= PAGE_LINES || next - anchor.offset >= PAGE_BYTES {
					anchor = Anchor {
						line: index.lines,
						offset: next,
					};
					index.anchors.try_reserve(1).map_err(io::Error::other)?;
					index.anchors.push(anchor);
				}
				index.lines = index
					.lines
					.checked_add(1)
					.ok_or(io::ErrorKind::FileTooLarge)?;
			}
			// 最終行だけは改行なしで終わるため独立に長さを検査する。
			if cut - end > LINE_BYTES {
				return Err(io::ErrorKind::FileTooLarge.into());
			}
			offset += cut as u64;
			bytes.copy_within(cut.., 0);
			bytes.truncate(bytes.len() - cut);
			filled = bytes.len();
			// 検証済みの区間に次回へ持ち越す行を加えると、原本の読取位置に一致する。
			if !last {
				progress(offset + filled as u64, size)?;
			}
		}
		index.checksum = checksum.finish();
		// 空文書や署名だけの文書も含め、全行の検証に成功した後に一度だけ終端を通知する。
		progress(size, size)?;
		Ok(index)
	}
}

impl Source {

	//------------------------------------------------------------------------------
	/** 同一の内容を指すハンドルと完成した索引を引き取り、空のキャッシュで開始します。 */
	//------------------------------------------------------------------------------
	pub(super) fn new(file: File, index: Index) -> Self {
		Self {
			file,
			index,
			cache: VecDeque::new(),
		}
	}

	//------------------------------------------------------------------------------
	/** 原本の行を含むページだけを読み、最終ページには改行のない行を追加します。 */
	//------------------------------------------------------------------------------
	fn load(&mut self, line: usize) -> io::Result<Page> {
		let number = self.index.anchors.partition_point(|a| a.line <= line) - 1;
		let anchor = self.index.anchors[number];
		let next = self.index.anchors.get(number + 1);
		let end = next.map_or(self.index.size, |a| a.offset);
		let count = next.map_or(self.index.lines, |a| a.line) - anchor.line;
		let size = usize::try_from(end - anchor.offset).map_err(|_| io::ErrorKind::FileTooLarge)?;
		let mut bytes = vec![0; size];
		self.file.seek(SeekFrom::Start(anchor.offset))?;
		self.file.read_exact(&mut bytes)?;
		let mut entries = Vec::with_capacity(count);
		let format = self.index.format;
		let mut tail = anchor.offset;
		// 保存時の無変換コピーにも利用できる絶対オフセットで記録する。
		for (body, ending) in rows(&bytes, format) {
			let start = anchor.offset + body.start as u64;
			let end = anchor.offset + body.end as u64;
			tail = end + (ending.as_str().len() * format.unit_bytes()) as u64;
			entries.push(Row {
				start,
				end,
				ending: Some(ending),
			});
		}
		// 最終改行直後や空ファイルも空行 1 行として読み出せるようにする。
		if next.is_none() {
			entries.push(Row {
				start: tail,
				end,
				ending: None,
			});
		}
		// 再読込できなかったページで既存キャッシュを置き換えない。
		if entries.len() != count {
			return Err(io::ErrorKind::InvalidData.into());
		}
		Ok(Page {
			anchor,
			bytes,
			rows: entries,
		})
	}

	//------------------------------------------------------------------------------
	/** 原本の 0 始まりの行に対応するページを先頭へ移し、行位置を返します。 */
	//------------------------------------------------------------------------------
	fn row(&mut self, line: usize) -> io::Result<Row> {
		// 同一ページ内の連続検索では全索引の二分探索を省略する。
		let hit = self.cache.iter().position(|page| {
			(page.anchor.line..page.anchor.line + page.rows.len()).contains(&line)
		});
		// キャッシュ外のときだけディスクへアクセスする。
		match hit {
			Some(0) => {}
			Some(i) => self.cache.make_contiguous()[..=i].rotate_right(1),
			None => {
				let page = self.load(line)?;
				let mut total =
					self.cache.iter().map(|p| p.bytes.len()).sum::<usize>() + page.bytes.len();
				// 1 ページは 1 MiB ＋最大 1 行なので、容量内に必ず単独で収まる。
				while self.cache.len() >= CACHE_PAGES || total > CACHE_BYTES {
					let oldest = self.cache.pop_back().ok_or(io::ErrorKind::FileTooLarge)?;
					total -= oldest.bytes.len();
				}
				self.cache.push_front(page);
			}
		}
		let page = &self.cache[0];
		page.rows
			.get(line - page.anchor.line)
			.copied()
			.ok_or(io::ErrorKind::InvalidInput.into())
	}

	//------------------------------------------------------------------------------
	/** 原本の指定行を改行抜きで復号します。先頭以外の U+FEFF は本文に残します。 */
	//------------------------------------------------------------------------------
	pub(super) fn line(&mut self, line: usize) -> io::Result<String> {
		let row = self.row(line)?;
		let page = &self.cache[0];
		// ページ内の相対位置は保持中のバイト配列長以下。
		let start = (row.start - page.anchor.offset) as usize;
		let end = (row.end - page.anchor.offset) as usize;
		self.index.format.decode(&page.bytes[start..end])
	}

	//------------------------------------------------------------------------------
	/** 原本で行の直後に使われた改行を返します。最終行は挿入時の既定形式を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn ending(&mut self, line: usize) -> io::Result<Ending> {
		Ok(self.row(line)?.ending.unwrap_or(self.index.default_ending))
	}

	//------------------------------------------------------------------------------
	/** 原本の連続した非空の行範囲を無変換で送り、最後の行の改行だけを呼び出し側へ返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn copy(
		&mut self,
		range: Range<usize>,
		writer: &mut impl Write,
		after_cr: bool,
		more: bool,
	) -> io::Result<Ending> {
		let first = self.row(range.start)?;
		let start = first.start;
		let ending = first.ending.unwrap_or(self.index.default_ending);
		// CR の後に LF だけの空行が続くときは、前の改行を CRLF にして空行を保つ。
		if after_cr && start == first.end && ending == Ending::Lf && (more || range.len() > 1) {
			self.index.format.write("\n", writer)?;
		}
		let last = self.row(range.end - 1)?;
		let length = last.end - start;
		let page = &self.cache[0];
		// 変更行が点在していても、同じページの未変更区間を繰り返しシークしない。
		if range.start >= page.anchor.line {
			let from = (start - page.anchor.offset) as usize;
			let to = (last.end - page.anchor.offset) as usize;
			writer.write_all(&page.bytes[from..to])?;
		} else {
			self.file.seek(SeekFrom::Start(start))?;
			// 原本の途中切断を正常な短縮保存として扱わない。
			if io::copy(&mut Read::by_ref(&mut self.file).take(length), writer)? != length {
				return Err(io::ErrorKind::UnexpectedEof.into());
			}
		}
		Ok(last.ending.unwrap_or(self.index.default_ending))
	}
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: table.rs
 * - 概要: 本文中の表を一行のテキストとして保存し、画面用のセル配置を計算
 * - バージョン: 01.01.00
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

use super::picture::{Cache, Preview};
use super::*;
use std::sync::Arc;
mod dialog;
mod draw;
pub(in crate::win32::editor) use dialog::{Inline, finish, input, refresh};

pub(super) const PREFIX: &str = "!HayateTable1|";
pub(super) const MAX_CELLS: usize = 16384;
pub(super) const MAX_COLS: usize = 128;

/// 保存済み画像の識別子または確定前に受け取った画像です
#[derive(Clone)]
pub(super) struct Art {
	/// 既存のノート画像の番号です
	pub id: String,
	/// 編集画面での貼り付けは DIB、OneNote は圧縮画像です
	pub pending: Option<(Arc<Vec<u8>>, bool)>,
	/// 可視セルに描く検証済みの画像です
	pub preview: Option<Preview>,
}

/// 一つのセルの内容です
#[derive(Clone, Default)]
pub(super) struct Cell {
	/// 改行を含む文字列です
	pub text: String,
	/// RGB の背景色です。未指定なら現在のテーマに従います
	pub color: Option<u32>,
	/// 本文の下に並べる画像です
	pub images: Vec<Art>,
}

/// 行優先で並べた表です
#[derive(Clone)]
pub(in crate::win32::editor) struct Table {
	/// 列ごとの基準幅です
	pub(super) widths: Vec<i32>,
	/// すべての行で同じ列数を保ちます
	pub(super) cells: Vec<Cell>,
	/// 罫線の有無です
	pub(super) border: bool,
}

/// 編集対象の旧内容と行を確定時に照合します
pub(in crate::win32::editor) struct Edit {
	/// 新規挿入の場合は None です
	pub original: Option<(usize, String)>,
	/// 変更後の表です
	pub table: Table,
}

/// 表示とマウス判定で共有する列境界と行境界です
#[derive(Clone, Default)]
pub(in crate::win32::editor) struct Geometry {
	/// 左端からの座標です
	x: Vec<i32>,
	/// 上端からの座標です
	y: Vec<i32>,
}

impl Geometry {
	//------------------------------------------------------------------------------
	/** 表 t のセル番号 i に対応する表内の矩形を返します。範囲外は編集しません */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn bounds(
		&self,
		i: usize,
		t: &Table,
	) -> Option<(i32, i32, i32, i32)> {
		let n = t.widths.len();
		let (r, c) = (i / n, i % n);
		Some((
			*self.x.get(c)?,
			*self.y.get(r)?,
			*self.x.get(c + 1)?,
			*self.y.get(r + 1)?,
		))
	}

	//------------------------------------------------------------------------------
	/** 表の末尾までの高さを返します */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn height(&self) -> i32 {
		self.y.last().copied().unwrap_or(0)
	}
	//------------------------------------------------------------------------------
	/** 表内の画素座標から行優先のセル番号を求めます */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn hit(&self, x: i32, y: i32) -> Option<usize> {
		let col = self.x.partition_point(|p| *p <= x);
		let row = self.y.partition_point(|p| *p <= y);
		if col == 0 || row == 0 || col >= self.x.len() || row >= self.y.len() {
			return None;
		}
		Some((row - 1) * (self.x.len() - 1) + col - 1)
	}
}

//------------------------------------------------------------------------------
/** セルの改行と区切り文字を復元します。壊れたエスケープは通常の本文として扱います */
//------------------------------------------------------------------------------
fn unescape(s: &str) -> Option<String> {
	let mut out = String::new();
	let mut chars = s.chars();
	while let Some(c) = chars.next() {
		out.push(if c == '\\' {
			match chars.next()? {
				'n' => '\n',
				'p' => '|',
				'\\' => '\\',
				_ => return None,
			}
		} else {
			c
		})
	}
	Some(out)
}

impl Table {
	//------------------------------------------------------------------------------
	/** 空の表を生成します。負荷が過大な寸法は拒否します */
	//------------------------------------------------------------------------------
	pub(super) fn new(rows: usize, cols: usize) -> Option<Self> {
		let n = rows.checked_mul(cols)?;
		if !(1..=MAX_CELLS).contains(&n) || cols > MAX_COLS {
			return None;
		}
		Some(Self {
			widths: vec![150; cols],
			cells: vec![Cell::default(); n],
			border: true,
		})
	}
	//------------------------------------------------------------------------------
	/** テキスト行を検査し、全セルが有効な場合だけ表に復元します */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn parse(s: &str) -> Option<Self> {
		let mut fields = s.strip_prefix(PREFIX)?.split('|');
		let border = match fields.next()? {
			"1" => true,
			"0" => false,
			_ => return None,
		};
		let widths: Vec<_> = fields
			.next()?
			.split(',')
			.take(MAX_COLS + 1)
			.map(|w| w.parse::<i32>().ok().filter(|x| (48..=1200).contains(x)))
			.collect::<Option<_>>()?;
		if widths.is_empty() || widths.len() > MAX_COLS {
			return None;
		}
		let mut cells = vec![];
		for field in fields {
			if cells.len() >= MAX_CELLS {
				return None;
			}
			let (bg, rest) = field.split_once(';')?;
			let (ids, text) = rest.split_once(';')?;
			let color = if bg.is_empty() {
				None
			} else {
				Some(
					u32::from_str_radix(bg, 16)
						.ok()
						.filter(|v| *v <= 0xffffff)?,
				)
			};
			let mut images = vec![];
			if !ids.is_empty() {
				for id in ids.split(',') {
					if id.is_empty()
						|| id.len() > 32
						|| !id.bytes().all(|c| c.is_ascii_digit())
						|| images.len() >= 128
					{
						return None;
					}
					images.push(Art {
						id: id.to_owned(),
						pending: None,
						preview: None,
					});
				}
			}
			cells.push(Cell {
				text: unescape(text)?,
				images,
				color,
			});
		}
		if cells.is_empty() || !cells.len().is_multiple_of(widths.len()) {
			return None;
		}
		Some(Self {
			widths,
			cells,
			border,
		})
	}
	//------------------------------------------------------------------------------
	/** 未保存の画像だけをワーカーで保存して識別子を埋めます。画像作成失敗時は本文を変更しません */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn store(
		mut self,
		cache: &Cache,
		created: &mut Vec<PathBuf>,
	) -> io::Result<String> {
		for cell in &mut self.cells {
			for image in &mut cell.images {
				if let Some((bytes, encoded)) = image.pending.take() {
					let dib = if encoded {
						picture::decode(&bytes)?
					} else {
						Arc::unwrap_or_clone(bytes)
					};
					let mark = cache.save_tracked(dib, created)?;
					image.id = mark
						.trim()
						.rsplit_once('/')
						.and_then(|(_, s)| s.strip_suffix(".bmp)"))
						.ok_or(io::ErrorKind::InvalidData)?
						.to_owned();
				}
			}
		}
		Ok(self.encode())
	}
	//------------------------------------------------------------------------------
	/** 読み取れる文字を残し、改行と予約文字だけをエスケープします */
	//------------------------------------------------------------------------------
	pub(super) fn encode(&self) -> String {
		use std::fmt::Write;
		let mut s = format!(
			"{PREFIX}{}|{}",
			u8::from(self.border),
			self.widths
				.iter()
				.map(i32::to_string)
				.collect::<Vec<_>>()
				.join(",")
		);
		for c in &self.cells {
			s.push('|');
			if let Some(color) = c.color {
				let _ = write!(s, "{color:06X}");
			}
			s.push(';');
			for (i, a) in c.images.iter().enumerate() {
				if i != 0 {
					s.push(',')
				}
				s.push_str(&a.id)
			}
			s.push(';');
			for ch in c.text.chars() {
				match ch {
					'\\' => s.push_str("\\\\"),
					'|' => s.push_str("\\p"),
					'\r' => {}
					'\n' => s.push_str("\\n"),
					_ => s.push(ch),
				}
			}
		}
		s
	}
	//------------------------------------------------------------------------------
	/** 区切り記号や画像番号を検索結果に含めず、本文を行順に返します */
	//------------------------------------------------------------------------------
	pub(super) fn searchable(&self) -> String {
		self.cells
			.iter()
			.map(|c| c.text.replace('\n', " "))
			.collect::<Vec<_>>()
			.join("  ")
	}
	//------------------------------------------------------------------------------
	/** 指定された半角幅と行高で折り返し、最も高いセルに行を合わせます */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn geometry(&self, width: i32, (dy, dx): (i32, i32)) -> Geometry {
		let full: i32 = self.widths.iter().sum();
		let mut x = vec![0];
		for w in &self.widths {
			let pixels = (*w * width.max(1).min(full) / full).max(4 * dx + 10);
			x.push(x.last().unwrap() + pixels);
		}
		let mut y = vec![0];
		for row in self.cells.chunks(self.widths.len()) {
			let mut high = dy + 10;
			for (i, c) in row.iter().enumerate() {
				let w = x[i + 1] - x[i] - 10;
				let mut lines = 0;
				wrap(&c.text, w / dx.max(1), |_| lines += 1);
				let images: i32 = c
					.images
					.iter()
					.map(|a| a.preview.as_ref().map_or(dy, |p| p.extent(w, dy).1) + 4)
					.sum();
				high = high.max(lines * dy + 10 + images);
			}
			y.push(y.last().unwrap() + high);
		}
		Geometry { x, y }
	}
}

//------------------------------------------------------------------------------
/** 明示改行と全角幅を尊重してセル内の描画行を列挙します */
//------------------------------------------------------------------------------
fn wrap(text: &str, limit: i32, mut line: impl FnMut(&str)) {
	for part in text.split('\n') {
		let mut start = 0;
		let mut n = 0;
		for (i, ch) in part.char_indices() {
			let next = super::super::model::next(n, ch, 4);
			if n > 0 && next > limit.max(1) as usize {
				line(&part[start..i]);
				start = i;
				n = 0;
			}
			n = super::super::model::next(n, ch, 4);
		}
		line(&part[start..])
	}
}

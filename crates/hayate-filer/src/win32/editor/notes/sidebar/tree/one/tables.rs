//------------------------------------------------------------------------------
/*!
 * - ファイル: tables.rs
 * - 概要: OneNote の列幅、背景色、段落と画像をセル単位で復元
 * - バージョン: 01.00.00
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

use super::*;
use crate::win32::editor::notes::table::{Art, Cell, MAX_CELLS, MAX_COLS};
use quick_xml::events::BytesStart;

//------------------------------------------------------------------------------
/** 省略可能な属性を読み、値が不正なら既定値に委ねます */
//------------------------------------------------------------------------------
fn attr(e: &BytesStart<'_>, key: &str) -> Option<String> {
	e.try_get_attribute(key)
		.ok()
		.flatten()?
		.normalized_value(quick_xml::XmlVersion::Implicit1_0)
		.ok()
		.map(|s| s.into_owned())
}
/// 読み込み中の表です
pub(super) struct Builder {
	/// 行ごとのセルです
	rows: Vec<Vec<Cell>>,
	/// ポイントから画素に換算した列幅です
	widths: Vec<i32>,
	/// 罫線の表示指定です
	border: bool,
	/// 先頭の空段落も区別します
	paragraph: bool,
}
impl Builder {
	//------------------------------------------------------------------------------
	/** 表の開始タグから罫線の状態を取り出します */
	//------------------------------------------------------------------------------
	pub(super) fn new(e: &BytesStart<'_>) -> Self {
		Self {
			rows: vec![],
			widths: vec![],
			border: !matches!(attr(e, "bordersVisible").as_deref(), Some("false" | "0")),
			paragraph: false,
		}
	}
	//------------------------------------------------------------------------------
	/** 列・行・セルの開始順に器を用意し、過大な表は保存前に拒否します */
	//------------------------------------------------------------------------------
	pub(super) fn start(&mut self, e: &BytesStart<'_>) -> io::Result<()> {
		let bad = io::ErrorKind::InvalidData;
		match e.local_name().as_ref() {
			"Column" => {
				let i = attr(e, "index")
					.and_then(|v| v.parse().ok())
					.unwrap_or(self.widths.len());
				if i >= MAX_COLS {
					return Err(bad.into());
				}
				self.widths.resize((i + 1).max(self.widths.len()), 150);
				if let Some(w) = attr(e, "width")
					.and_then(|v| v.parse::<f64>().ok())
					.filter(|v| v.is_finite() && *v > 0.0)
				{
					self.widths[i] = ((w * 4. / 3.).round() as i32).clamp(48, 1200)
				}
			}
			"Row" if self.rows.len() < MAX_CELLS => self.rows.push(vec![]),
			"Cell" => {
				let n = self.rows.len();
				let row = self.rows.last_mut().ok_or(bad)?;
				if row.len() >= MAX_COLS || n * (row.len() + 1) > MAX_CELLS {
					return Err(bad.into());
				}
				let color = attr(e, "shadingColor")
					.and_then(|s| u32::from_str_radix(s.trim_start_matches('#'), 16).ok())
					.filter(|v| *v <= 0xffffff);
				row.push(Cell {
					color,
					..Default::default()
				});
				self.paragraph = false;
			}
			_ => return Err(bad.into()),
		}
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** 行の外にデータがある表は誤配置せずに拒否します */
	//------------------------------------------------------------------------------
	fn cell(&mut self) -> io::Result<&mut Cell> {
		self.rows
			.last_mut()
			.and_then(|r| r.last_mut())
			.ok_or(io::ErrorKind::InvalidData.into())
	}
	//------------------------------------------------------------------------------
	/** セル内の段落を改行で区切ります */
	//------------------------------------------------------------------------------
	pub(super) fn text(&mut self, s: String) -> io::Result<()> {
		if self.paragraph {
			self.cell()?.text.push('\n')
		}
		self.paragraph = true;
		self.cell()?.text.push_str(&s);
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** 受け取った圧縮画像を保存時まで保持します */
	//------------------------------------------------------------------------------
	pub(super) fn image(&mut self, b: Vec<u8>) -> io::Result<()> {
		let c = self.cell()?;
		if c.images.len() >= 128 {
			return Err(io::ErrorKind::InvalidData.into());
		}
		c.images.push(Art {
			id: String::new(),
			pending: Some((b.into(), true)),
			preview: None,
		});
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** 行末の欠けたセルを空欄で補って行優先に並べます */
	//------------------------------------------------------------------------------
	pub(super) fn finish(self) -> io::Result<Table> {
		let n = self
			.rows
			.iter()
			.map(Vec::len)
			.max()
			.unwrap_or(0)
			.max(self.widths.len());
		let mut t = Table::new(self.rows.len(), n).ok_or(io::ErrorKind::InvalidData)?;
		t.border = self.border;
		t.widths[..self.widths.len()].copy_from_slice(&self.widths);
		for (dst, row) in t.cells.chunks_mut(n).zip(self.rows) {
			for (c, v) in dst.iter_mut().zip(row) {
				*c = v
			}
		}
		Ok(t)
	}
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: split.rs
 * - 概要: 原本をメモリ上で描画し領域別に独立した PDF を出力
 * - バージョン: 01.00.00
 * - 作成日: 2026/12/25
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

use super::{
	super::pdf_pages,
	bitmap::{self, Bitmap},
};
use flate2::{Compression, write::ZlibEncoder};
use std::{
	io::{self, Write},
	path::Path,
	sync::mpsc::{Receiver, Sender},
};
use windows::Data::Pdf::PdfDocument;

/// プレビューと出力で共有する分割位置（左端・上端からの千分率）です
#[derive(Clone, Copy)]
pub(super) struct Cuts {
	/// 左右に分ける境界です
	pub x: Option<usize>,
	/// 上下に分ける境界です
	pub y: Option<usize>,
}

/// 確定した要求だけをワーカーへ送ります
pub(super) enum Request {
	/// 1起算のプレビュー対象と最大寸法です
	View(u32, u32, u32),
	/// 区間、分割位置、解像度を固定して書き出します
	Save(String, Cuts, u32),
}

/// 作業スレッドから画面に引き渡す値です
pub(super) enum Update {
	/// プレビュー画像と全ページ数です
	Preview(Bitmap, u32),
	/// 保存済み件数と予定件数です
	Progress(usize, usize),
	/// 最終結果です
	Done(io::Result<usize>),
}

//------------------------------------------------------------------------------
/** 分割境界を画素に合わせます。どの画素も一つの領域にだけ含めます */
//------------------------------------------------------------------------------
pub(super) fn boundary(side: usize, position: usize) -> usize {
	(side * position + 500) / 1000
}

impl Cuts {
	//------------------------------------------------------------------------------
	/** 左上から右、下の順で重なりのない矩形を返し、空の領域は拒否します */
	//------------------------------------------------------------------------------
	fn regions(self, image: &Bitmap) -> io::Result<Vec<[usize; 4]>> {
		let axis = |n: usize, cut: Option<usize>| {
			if let Some(p) = cut {
				let edge = boundary(n, p);
				if edge == 0 || edge >= n {
					return Err(io::ErrorKind::InvalidInput);
				}
				Ok(vec![(0, edge), (edge, n)])
			} else {
				Ok(vec![(0, n)])
			}
		};
		let xs = axis(image.width as usize, self.x)?;
		let mut areas = Vec::new();
		for (top, bottom) in axis(image.height as usize, self.y)? {
			for &(left, right) in &xs {
				areas.push([left, top, right, bottom])
			}
		}
		Ok(areas)
	}
}

//------------------------------------------------------------------------------
/** 領域内の RGB だけを行ごとに圧縮します。隣の領域やアルファ値は一切書き込みません */
//------------------------------------------------------------------------------
fn compress(image: &Bitmap, [l, t, r, b]: [usize; 4]) -> io::Result<Vec<u8>> {
	let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
	let mut row = Vec::with_capacity((r - l) * 3);
	for y in t..b {
		let start = y * image.width as usize;
		row.clear();
		for px in image.pixels[(start + l) * 4..(start + r) * 4]
			.as_chunks::<4>()
			.0
		{
			row.extend_from_slice(&[px[2], px[1], px[0]]);
		}
		encoder.write_all(&row)?;
	}
	encoder.finish()
}

//------------------------------------------------------------------------------
/** 表示向きの用紙をプレビュー枠内または指定した印刷解像度で描画し、成否を問わずページを閉じます */
//------------------------------------------------------------------------------
fn render(
	doc: &PdfDocument,
	index: u32,
	scale: impl FnOnce(f64, f64) -> f64,
) -> io::Result<Bitmap> {
	let page = doc.GetPage(index)?;
	let result = (|| {
		let size = page.Size()?;
		let (w, h) = (f64::from(size.Width), f64::from(size.Height));
		let ratio = scale(w, h);
		bitmap::raster(
			&page,
			(ratio * w).round() as u32,
			(ratio * h).round() as u32,
		)
	})();
	let closed = page.Close();
	let image = result?;
	closed?;
	Ok(image)
}

//------------------------------------------------------------------------------
/** 同じ検証済み原本で確認と出力を行います。中止時も公開済みのファイルを残し、件数を通知します */
//------------------------------------------------------------------------------
pub(super) fn run(
	path: &Path,
	commands: Receiver<Request>,
	updates: &Sender<Update>,
) -> io::Result<usize> {
	let mut remaining = pdf_pages::MAX_INPUT_BYTES;
	let (bytes, doc, pages) = pdf_pages::snapshot(path, &mut remaining)?;
	drop(doc);
	bitmap::with_document(&bytes, |doc| {
		let count = doc.PageCount()?;
		if count as usize != pages.len() {
			return Err(io::ErrorKind::InvalidData.into());
		}
		while let Ok(command) = commands.recv() {
			match command {
				Request::View(n, w, h) => {
					let image = render(doc, n - 1, |x, y| (w as f64 / x).min(h as f64 / y))?;
					if updates.send(Update::Preview(image, count)).is_err() {
						break;
					}
				}
				Request::Save(range, cut, dpi) => {
					let groups = pdf_pages::intervals(&range, count as usize)?;
					let total = groups.iter().map(|g| g.len()).sum::<usize>()
						* if cut.x.is_some() && cut.y.is_some() {
							4
						} else {
							2
						};
					let mut saved = 0;
					let result: io::Result<()> = (|| {
						for index in groups.into_iter().flatten() {
							if !matches!(
								commands.try_recv(),
								Err(std::sync::mpsc::TryRecvError::Empty)
							) {
								return Err(io::ErrorKind::Interrupted.into());
							}
							let img = render(doc, index as u32, |_, _| dpi as f64 / 96.0)?;
							for area in cut.regions(&img)? {
								if !matches!(
									commands.try_recv(),
									Err(std::sync::mpsc::TryRecvError::Empty)
								) {
									return Err(io::ErrorKind::Interrupted.into());
								}
								let [l, t, r, b] = area;
								let rgb = compress(&img, area)?;
								pdf_pages::save_image(
									path,
									&format!("{:03}", saved + 1),
									[r - l, b - t],
									dpi,
									rgb,
								)?;
								saved += 1;
								let _ = updates.send(Update::Progress(saved, total));
							}
						}
						Ok(())
					})();
					result.map_err(|e| {
						io::Error::new(e.kind(), format!("{saved} / {total} 件保存済み。{e}"))
					})?;
					return Ok(saved);
				}
			}
		}
		Ok(0)
	})
}

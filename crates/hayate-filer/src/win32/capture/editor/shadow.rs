//------------------------------------------------------------------------------
/*!
 * - ファイル: shadow.rs
 * - 概要: 注釈の輪郭から画像の右下に短い半透明の影を描きます。
 * - バージョン: 01.04.00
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

use std::io;

use super::super::note;
use super::{Point, Shot, Style, Tool, points, render};

/// 右と下への移動量二画素に、ぼかしの一画素を足した復元用の余白です。
pub(super) const MARGIN: i32 = 3;

// 円本体から右下へずらす距離と、ずらした円の外側に向かうぼかしの幅です。
const NUMBER_OFFSET: i32 = 4;
const NUMBER_FEATHER: i32 = 4;

/// 連番の影を復元するときに、円の右端と下端に追加する原寸の画素数です。
pub(super) const NUMBER_MARGIN: i32 = NUMBER_OFFSET + NUMBER_FEATHER;

/// 一つの注釈が覆う横方向の区間です。交差や折り返しを含め同じ影は一度だけ合成します。
struct Mask {
	/// 原寸画像の一行の画素数です。
	width: usize,
	/// 各行で塗られた半開区間です。大きな枠や斜線でも内側の空白は保持しません。
	rows: Vec<Vec<(usize, usize)>>,
}

impl Mask {
	//------------------------------------------------------------------------------
	/** 描画先 image の寸法で空の区間列を作ります。画像の画素は複製しません。 */
	//------------------------------------------------------------------------------
	fn new(image: &Shot) -> Self {
		Self {
			width: image.width as usize,
			rows: vec![Vec::new(); image.height as usize],
		}
	}

	//------------------------------------------------------------------------------
	/** 描画と共通の両端を含む矩形から画像内の部分だけを記録します。 */
	//------------------------------------------------------------------------------
	fn block(&mut self, (x, y): Point, (u, v): Point) {
		let left = x.max(0) as usize;
		let right = (u + 1).max(0).min(self.width as i32) as usize;
		// 左右にはみ出す矢尻で空の区間を作らない。
		if left >= right {
			return;
		}
		// 縦の範囲も描画先に制限し、明らかに連続する区間はその場でまとめる。
		for row in y.max(0)..=v.min(self.rows.len() as i32 - 1) {
			let runs = &mut self.rows[row as usize];
			// 太いペンの連続した点を一本の線と扱い、中間の区間数を抑える。
			if let Some((a, b)) = runs.last_mut()
				&& *a <= right
				&& left <= *b
			{
				*a = (*a).min(left);
				*b = (*b).max(right);
			} else {
				runs.push((left, right));
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 同じ寸法の image に、縦横とも二画素ずらした黒い影を最大 25% の濃さで一度だけ合成します。 */
	//------------------------------------------------------------------------------
	fn paint(mut self, image: &mut Shot) {
		// 閉じた図形の角や自由線の交差で重なる区間を一本にする。
		for runs in &mut self.rows {
			runs.sort_unstable();
			runs.dedup_by(|next, prev| {
				// 左端の順なので、重なる区間では右端だけを広げる。
				if next.0 <= prev.1 {
					prev.1 = prev.1.max(next.1);
					true
				} else {
					false
				}
			});
		}
		let pixels = image.pixels.as_chunks_mut::<4>().0;
		let mut changes = Vec::new();
		// 上三行から届く影の濃度が切り替わる位置だけを集め、広い空白や塗りの内部を飛ばす。
		for y in 1..self.rows.len() {
			changes.clear();
			// 縦横にそれぞれ 1:2:1 の重みで一画素ぼかす。重みの総和は 16。
			for dy in 1..=y.min(MARGIN as usize) {
				// 前の行の各区間で、影の開始と終了に等しい量の増減を設定する。
				for &(left, right) in &self.rows[y - dy] {
					// 右端で切った影が次の行へ回り込まないよう、各区間を幅以内に収める。
					for dx in 1..=MARGIN as usize {
						let weight = (1 + i32::from(dx == 2)) * (1 + i32::from(dy == 2));
						changes.push(((left + dx).min(self.width), weight));
						changes.push(((right + dx).min(self.width), -weight));
					}
				}
			}
			// この行に影がなければ注釈自体の範囲も調べる必要はない。
			if changes.is_empty() {
				continue;
			}
			// 注釈本体の下の影は見えない。確定時の描画済み画素にも影を重ねない。
			for &(left, right) in &self.rows[y] {
				changes.push((left, -16));
				changes.push((right, 16));
			}
			changes.sort_unstable();
			let (mut start, mut amount) = (0, 0);
			let row = y * self.width;
			// 濃度が正の区間だけを暗くする。元のアルファ値は保持する。
			for &(end, delta) in &changes {
				// 同じ横位置の増減は、次の区間を塗る前にすべて合算する。
				if start < end && amount > 0 {
					let light = (64 - amount) as u16;
					// 一様な影の区間ごとに下地の三成分を同じ割合で減らす。
					for pixel in &mut pixels[row + start..row + end] {
						// 各成分を 64 分率で四捨五入し、青・緑・赤の順序を保つ。
						for channel in &mut pixel[..3] {
							*channel = ((u16::from(*channel) * light + 32) / 64) as u8;
						}
					}
				}
				amount += delta;
				start = end;
			}
		}
	}
}

//------------------------------------------------------------------------------
/** 図形または一筆の全区間を原寸・指定の線幅で追跡し、image の注釈外だけに影を描きます。 */
//------------------------------------------------------------------------------
pub(super) fn stroke(
	image: &mut Shot,
	tool: Tool,
	style: Style,
	segments: impl IntoIterator<Item = (Point, Point)>,
) {
	let mut mask = Mask::new(image);
	let mut phase = render::Phase::default();
	// 交差部分も含めた一筆分を合成してから、影を一度だけ落とす。
	for (start, end) in segments {
		render::trace(tool, start, end, style, &mut phase, |a, b| mask.block(a, b));
	}
	mask.paint(image);
}

//------------------------------------------------------------------------------
/**
 * 原寸画像 image に中心座標 (x, y)、半径 radius の連番から右下へ広がる影を合成します。
 * 円の輪郭からの距離に従って影を最大 25% の濃さから透明へぼかし、画素のアルファは保ちます。
 * 画像の端では円の中心を動かさず、影を画像内に切り詰めます。
 */
//------------------------------------------------------------------------------
pub(super) fn number(image: &mut Shot, (x, y): Point, radius: i32) {
	let outer = f64::from(radius + NUMBER_FEATHER);
	let opaque_radius = (f64::from(radius) - 0.5).powi(2);
	let pixels = image.pixels.as_chunks_mut::<4>().0;
	// 最大の影が届く矩形のうち、画像内にある画素だけを走査する。
	for row in (y - radius).max(0)..=(y + radius + NUMBER_MARGIN).min(image.height - 1) {
		let dy = row - y;
		// 円の位置は画像端でも変えず、各行を同じ中心から測る。
		for col in (x - radius).max(0)..=(x + radius + NUMBER_MARGIN).min(image.width - 1) {
			let dx = col - x;
			// 連番本体で完全に覆われる画素への書き込みを省く。
			if f64::from(dx * dx + dy * dy) <= opaque_radius {
				continue;
			}
			let distance = f64::from(dx - NUMBER_OFFSET).hypot(f64::from(dy - NUMBER_OFFSET));
			let coverage = ((outer - distance) / f64::from(2 * NUMBER_FEATHER)).clamp(0.0, 1.0);
			// 影の外側は下地の画素をそのまま保つ。
			if coverage == 0.0 {
				continue;
			}
			// 濃さの変化を両端で緩め、縮小表示でも輪郭に硬い段差を生じにくくする。
			let opacity = 0.25 * coverage * coverage * (3.0 - 2.0 * coverage);
			let pixel = &mut pixels[row as usize * image.width as usize + col as usize];
			// 元のアルファ値は残し、色の三成分だけを同じ割合で暗くする。
			for channel in &mut pixel[..3] {
				*channel = (f64::from(*channel) * (1.0 - opacity)).round() as u8;
			}
		}
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで原寸の文字列 value を at から wrap の幅で測定し、字形の影だけを image に重ねます。
 * 文字サイズ、太字設定、残りの行幅は実際の描画と共通です。文字の測定・描画に失敗したときは画像を保ちます。
 */
//------------------------------------------------------------------------------
pub(super) fn text(
	image: &mut Shot,
	(x, y): Point,
	value: &str,
	style: Style,
	wrap: Option<i32>,
) -> io::Result<()> {
	// 空白には字形がない。元画像の色によらず黒字と白地の差から字形を得る。
	if value.trim().is_empty() {
		return Ok(());
	}
	let label = note::wrapped_label(
		value,
		[0, 0, 0, 255],
		[255; 4],
		points(style.width),
		(image.width - x, image.height - y),
		wrap.unwrap_or(image.width - x).min(image.width - x),
		style.bold,
	)?;
	let mut mask = Mask::new(image);
	let pixels = label.pixels.as_chunks::<4>().0;
	// 文字以外の余白が四角い影にならないよう、字形のある画素だけを記録する。
	for (row, line) in pixels.chunks_exact(label.width as usize).enumerate() {
		// 共通書体の白地に黒で描いた本文を、緑成分の半分の濃さで二値化する。
		for (col, pixel) in line.iter().enumerate() {
			// 文字の縁取りは影に含めない。
			if pixel[1] < 128 {
				let point = (x + col as i32, y + row as i32);
				mask.block(point, point);
			}
		}
	}
	mask.paint(image);
	Ok(())
}

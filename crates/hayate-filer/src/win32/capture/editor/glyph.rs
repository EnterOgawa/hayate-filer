//------------------------------------------------------------------------------
/*!
 * - ファイル: glyph.rs
 * - 概要: 画像編集の道具と操作ボタンを、表示寸法と配色に合わせて描きます。
 * - バージョン: 01.05.00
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

use super::{
	CLOSE, COPY, DELETE, DISCARD, EDIT, PDF, REDO, SAVE, TOOLS, Tool, UNDO, palette::Part,
	toolbar::DONE, viewport,
};

// 一辺 24 の共通座標で形を決め、各出力画素を縦横 4 分割して被覆率を求める。
const GRID: f32 = 24.0;
const SCALE: usize = 4;
// 色は RGB 順。零は透明な標本として、枠の内側を抜く処理にも使う。
const CLEAR: u32 = 0;
const WHITE: u32 = 0xffffff;
const NAVY: u32 = 0x17365b;
const GOLD: u32 = 0xffcf39;
// 連番の三つの色指定には部位ごとのボタン番号を使う。
const RING: usize = Part::Border as usize;
const DIGIT: usize = Part::Digits as usize;
const DISC: usize = Part::Fill as usize;

/// アイコンの左上を原点とする、表示倍率に依存しない座標です。
type Point = (i32, i32);

/// 背景の明るさに応じて切り替える輪郭色です。
struct Colors {
	/// マウスの矢印、ペンの輪郭などの基本色です。
	ink: u32,
	/// ファイル操作と拡大鏡の色です。
	blue: u32,
	/// 赤い注釈と削除操作の色です。
	red: u32,
	/// 番号の白抜き文字に合わせた地色です。
	badge: u32,
	/// 編集の完了と倍率の増加を示す色です。
	green: u32,
	/// 文字入力を示す色です。
	violet: u32,
	/// マーカーと鉛筆の輪郭色です。
	amber: u32,
}

//------------------------------------------------------------------------------
/** 画素データの色とは独立に、暗色時はボタンの上で線が沈まないよう明度を上げます。 */
//------------------------------------------------------------------------------
fn colors(dark: bool) -> Colors {
	// 暗い選択背景と通常色の背景の両方で線を見分けられるようにする。
	if dark {
		Colors {
			ink: 0xe7f1ff,
			blue: 0x79c4ff,
			red: 0xff8183,
			badge: 0xe93c51,
			green: 0x65e4a8,
			violet: 0xc8abff,
			amber: 0xffbe55,
		}
	} else {
		Colors {
			ink: 0x243c54,
			blue: 0x146bcc,
			red: 0xda2d40,
			badge: 0xd4243c,
			green: 0x108149,
			violet: 0x6540be,
			amber: 0xa96300,
		}
	}
}

/// 一枚の描画中だけ保持する、不透明色または透明の標本です。
struct Canvas {
	/// 標本数で測った一辺の長さです。
	side: usize,
	/// 標本間の距離を共通座標で表した値です。
	step: f32,
	/// 上から下、左から右の走査順に格納します。
	samples: Vec<u32>,
}

impl Canvas {
	//------------------------------------------------------------------------------
	/** 共通座標の外接矩形内で、図形に含まれる標本だけを指定色で置き換えます。 */
	//------------------------------------------------------------------------------
	fn paint(&mut self, area: [f32; 4], color: u32, inside: impl Fn(f32, f32) -> bool) {
		let [left, top, right, bottom] = area;
		let start = |v: f32| (v / self.step).floor() as usize;
		let end = |v: f32| ((v / self.step).ceil() as usize).min(self.side);
		// 各行の中心を走査し、外接矩形の外側には触れない。
		for row in start(top)..end(bottom) {
			let y = (row as f32 + 0.5) * self.step;
			// 画素境界でなく各標本の中心で図形への包含を調べる。
			for col in start(left)..end(right) {
				// 重なった箇所は後から描いた図柄で覆う。
				if inside((col as f32 + 0.5) * self.step, y) {
					self.samples[row * self.side + col] = color;
				}
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 対角の二点と半径を指定し、角丸の矩形を塗ります。半径零では四隅を残します。 */
	//------------------------------------------------------------------------------
	fn rect(&mut self, (x, y): Point, (u, v): Point, radius: i32, color: u32) {
		let [l, t, r, b] = [x, y, u, v].map(|n| n as f32);
		let d = radius as f32;
		self.paint([l, t, r, b], color, |x, y| {
			let dx = (l + d - x).max(x - r + d).max(0.0);
			let dy = (t + d - y).max(y - b + d).max(0.0);
			dx * dx + dy * dy <= d * d
		});
	}

	//------------------------------------------------------------------------------
	/** 中心と縦横の半径を指定して楕円を塗ります。円形のくり抜きにも同じ境界を使います。 */
	//------------------------------------------------------------------------------
	fn oval(&mut self, (x, y): Point, (rx, ry): Point, color: u32) {
		let [x, y, rx, ry] = [x, y, rx, ry].map(|n| n as f32);
		self.paint([x - rx, y - ry, x + rx, y + ry], color, |u, v| {
			((u - x) / rx).powi(2) + ((v - y) / ry).powi(2) <= 1.0
		});
	}

	//------------------------------------------------------------------------------
	/** 点列を指定幅の線でつなぎます。端と継ぎ目を丸め、斜線も同じ太さに保ちます。 */
	//------------------------------------------------------------------------------
	fn path(&mut self, points: &[Point], width: f32, color: u32) {
		let rad = width * 0.5;
		// 線分ごとに外接矩形を限定し、始点と終点を含む最短距離から被覆を求める。
		for &[(x, y), (u, v)] in points.array_windows() {
			let [x, y, u, v] = [x, y, u, v].map(|n| n as f32);
			let (dx, dy) = (u - x, v - y);
			let scale = 1.0 / (dx * dx + dy * dy).max(1.0);
			let area = [
				x.min(u) - rad,
				y.min(v) - rad,
				x.max(u) + rad,
				y.max(v) + rad,
			];
			self.paint(area, color, |a, b| {
				let (a, b) = (a - x, b - y);
				let t = ((a * dx + b * dy) * scale).clamp(0.0, 1.0);
				(a - t * dx).powi(2) + (b - t * dy).powi(2) <= rad * rad
			});
		}
	}

	//------------------------------------------------------------------------------
	/** 閉じた多角形を走査線との交点の組で塗ります。頂点を通る行でも同じ辺を二度数えません。 */
	//------------------------------------------------------------------------------
	fn polygon(&mut self, points: &[Point], color: u32) {
		let mut crossings = Vec::with_capacity(points.len());
		// 形状の辺と水平線が交わる位置を行ごとに取得する。
		for row in 0..self.side {
			let y = (row as f32 + 0.5) * self.step;
			crossings.clear();
			// 末尾から先頭への辺まで含め、端点は片側だけを算入する。
			for (&(x, a), &(u, b)) in points.iter().zip(points.iter().cycle().skip(1)) {
				// 水平な辺は数えず、傾斜がある辺では標本中心の直後を境界にする。
				if (a as f32 > y) != (b as f32 > y) {
					let at = x as f32 + (y - a as f32) * (u - x) as f32 / (b - a) as f32;
					crossings.push(((at / self.step - 0.5).ceil() as usize).min(self.side));
				}
			}
			crossings.sort_unstable();
			// 左から進入・退出を一組として、内側だけに色を設定する。
			for &[left, right] in crossings.as_chunks::<2>().0 {
				let base = row * self.side;
				self.samples[base + left..base + right].fill(color);
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 一画素内の全標本を平均して、半透明の縁もアルファ乗算済みの BGRA 順に変換します。 */
	//------------------------------------------------------------------------------
	fn finish(self) -> Vec<u8> {
		const COUNT: u32 = (SCALE * SCALE) as u32;
		let size = self.side / SCALE;
		let mut result = Vec::with_capacity(size * size * 4);
		// 出力画素を上から順にまとめ、行の反転を不要にする。
		for row in self.samples.chunks_exact(self.side * SCALE) {
			// 一辺 SCALE の領域に含まれる標本から一つの BGRA 画素を求める。
			for col in (0..self.side).step_by(SCALE) {
				let mut sum = [0u32; 4];
				// 縦に並ぶ小区画の各行を同じ出力画素に加算する。
				for line in row.chunks_exact(self.side) {
					// 透明な標本は分母にだけ残し、半透明部分の RGB も被覆率で縮小する。
					for &rgb in &line[col..col + SCALE] {
						// 色付きの標本は全て不透明として数える。
						if rgb != CLEAR {
							sum[0] += rgb & 255;
							sum[1] += (rgb >> 8) & 255;
							sum[2] += (rgb >> 16) & 255;
							sum[3] += 255;
						}
					}
				}
				result.extend(sum.map(|n| ((n + COUNT / 2) / COUNT) as u8));
			}
		}
		result
	}
}

//------------------------------------------------------------------------------
/**
 * 選択・注釈・切り抜きの道具 `tool` を、配色 `p` で描画面 `c` に描きます。
 * 四角と角丸四角は同じ輪郭色を使い、角の丸みで区別します。描画面と配色は呼び出し中だけ借用します。
 */
//------------------------------------------------------------------------------
fn draw_tool(c: &mut Canvas, tool: Tool, p: &Colors) {
	// 図形は出力時の形、ペンとマーカーは異なるペン先とインクで区別する。
	match tool {
		Tool::Select => {
			c.polygon(
				&[
					(4, 1),
					(21, 13),
					(14, 14),
					(18, 21),
					(14, 23),
					(10, 16),
					(4, 21),
				],
				p.ink,
			);
			c.polygon(&[(6, 5), (16, 12), (11, 13), (6, 17)], p.blue);
		}
		Tool::Rectangle | Tool::Fill => {
			c.rect((2, 4), (22, 20), 2, p.red);
			// 枠だけの道具では内側から背景を透かす。
			if tool == Tool::Rectangle {
				c.rect((5, 7), (19, 17), 1, CLEAR);
			}
		}
		Tool::RoundedRectangle => {
			c.rect((2, 4), (22, 20), 6, p.red);
			c.rect((5, 7), (19, 17), 3, CLEAR);
		}
		Tool::Ellipse => {
			c.oval((12, 12), (11, 9), p.red);
			c.oval((12, 12), (8, 6), CLEAR);
		}
		Tool::Line => {
			c.path(&[(5, 19), (19, 5)], 3.0, p.blue);
			// 線分を決める二点には白抜きのハンドルを付ける。
			for at in [(5, 19), (19, 5)] {
				c.oval(at, (3, 3), p.blue);
				c.oval(at, (1, 1), WHITE);
			}
		}
		Tool::Arrow => {
			c.path(&[(4, 20), (16, 8)], 3.6, p.red);
			c.polygon(&[(22, 2), (18, 15), (9, 6)], p.red);
		}
		Tool::Pen => {
			c.path(&[(3, 21), (12, 21)], 2.0, p.blue);
			c.polygon(&[(3, 21), (6, 10), (13, 6), (18, 11), (14, 18)], p.blue);
			c.path(&[(5, 19), (10, 14)], 1.5, WHITE);
			c.oval((10, 14), (2, 2), WHITE);
			c.polygon(&[(10, 7), (16, 1), (23, 8), (17, 14)], p.ink);
		}
		Tool::Highlight => {
			c.rect((1, 18), (22, 22), 1, GOLD);
			c.polygon(&[(2, 18), (8, 12), (12, 16), (10, 18)], p.ink);
			c.polygon(&[(5, 12), (16, 1), (23, 8), (12, 19)], p.amber);
			c.polygon(&[(8, 12), (16, 4), (20, 8), (12, 16)], GOLD);
		}
		Tool::Bubble => {
			c.rect((1, 3), (23, 18), 4, p.blue);
			c.polygon(&[(5, 16), (5, 23), (13, 16)], p.blue);
			// 吹き出し内の三点で文字のある注釈を表す。
			for x in [6, 12, 18] {
				c.oval((x, 10), (2, 2), WHITE);
			}
		}
		Tool::Text => {
			c.path(&[(4, 8), (4, 4), (20, 4), (20, 8)], 3.0, p.violet);
			c.path(&[(12, 5), (12, 19)], 4.0, p.violet);
			c.path(&[(8, 20), (16, 20)], 3.0, p.violet);
		}
		Tool::Number => {
			c.oval((12, 12), (10, 10), p.badge);
			c.path(&[(9, 10), (12, 7), (12, 17)], 2.6, WHITE);
			c.path(&[(9, 17), (15, 17)], 2.6, WHITE);
		}
		Tool::Mosaic => {
			let tiles = [p.blue, 0x32bdb7, p.violet, 0x91c9f6];
			// 上下左右の小区画と色を変えて、モザイクの境目を残す。
			for (i, index) in [0, 3, 1, 2, 1, 0, 3, 0, 2].into_iter().enumerate() {
				let x = 2 + i as i32 % 3 * 7;
				let y = 2 + i as i32 / 3 * 7;
				c.rect((x, y), (x + 6, y + 6), 1, tiles[index]);
			}
		}
		Tool::Crop => {
			c.path(&[(3, 6), (18, 6), (18, 21)], 3.0, p.blue);
			c.path(&[(6, 3), (6, 18), (21, 18)], 3.0, p.ink);
		}
	}
}

//------------------------------------------------------------------------------
/** 編集状態の変更、履歴、出力、表示倍率と連番の各操作を描きます。未知の番号は透明のままです。 */
//------------------------------------------------------------------------------
fn draw_action(c: &mut Canvas, id: usize, p: &Colors) {
	// 同種の操作は同じ形を使い、向きや内側の記号で動作の違いを示す。
	match id {
		super::THUMBNAILS => {
			c.rect((1, 2), (11, 11), 2, p.blue);
			c.rect((13, 2), (23, 11), 2, p.blue);
			c.rect((1, 13), (11, 22), 2, p.blue);
			c.rect((13, 13), (23, 22), 2, p.green);
		}
		super::ADD_TIP | super::REMOVE_TIP => {
			let add = id == super::ADD_TIP;
			// 先端を増やす操作と減らす操作を色でも区別する。
			let color = if add { p.green } else { p.red };
			c.polygon(&[(2, 2), (16, 2), (3, 20)], p.blue);
			c.path(&[(10, 16), (22, 16)], 3.0, color);
			// 追加の記号だけに縦線を重ねてプラスにする。
			if add {
				c.path(&[(16, 10), (16, 22)], 3.0, color);
			}
		}
		EDIT => {
			c.polygon(&[(2, 22), (4, 15), (17, 2), (22, 7), (9, 20)], p.amber);
			c.polygon(&[(4, 15), (14, 5), (17, 8), (7, 18)], GOLD);
			c.polygon(&[(2, 22), (4, 15), (9, 20)], 0xffd4a6);
			c.polygon(&[(2, 22), (3, 18), (6, 21)], p.ink);
			c.polygon(&[(13, 6), (17, 2), (22, 7), (18, 11)], p.red);
			c.path(&[(13, 6), (18, 11)], 2.0, p.ink);
		}
		DISCARD => {
			c.path(
				&[
					(4, 9),
					(15, 9),
					(18, 10),
					(20, 13),
					(20, 16),
					(18, 19),
					(15, 20),
					(10, 20),
				],
				3.0,
				p.red,
			);
			c.path(&[(10, 3), (4, 9), (10, 15)], 3.0, p.red);
		}
		DONE => c.path(&[(3, 12), (9, 18), (21, 5)], 3.8, p.green),
		UNDO | REDO => {
			// やり直しの矢印は左右反転し、取り消しと同じ曲線を使う。
			let mirror = |(x, y)| (if id == REDO { 24 - x } else { x }, y);
			let curve = [(8, 9), (14, 9), (17, 10), (19, 12), (20, 15), (20, 19)];
			c.path(&curve.map(mirror), 3.4, p.blue);
			c.polygon(&[(1, 9), (10, 2), (10, 16)].map(mirror), p.blue);
		}
		DELETE => {
			c.rect((9, 2), (15, 6), 1, p.red);
			c.rect((3, 4), (21, 7), 1, p.red);
			c.rect((5, 8), (19, 22), 2, p.red);
			c.rect((9, 10), (11, 19), 1, CLEAR);
			c.rect((13, 10), (15, 19), 1, CLEAR);
		}
		COPY => {
			c.rect((2, 2), (16, 18), 2, p.blue);
			c.rect((4, 4), (14, 16), 1, CLEAR);
			c.rect((8, 6), (22, 22), 2, p.blue);
			c.rect((10, 8), (20, 20), 1, WHITE);
			c.rect((12, 11), (18, 13), 1, NAVY);
			c.rect((12, 15), (17, 17), 1, NAVY);
		}
		PDF => {
			c.rect((1, 1), (16, 18), 2, p.red);
			c.rect((3, 3), (14, 16), 1, WHITE);
			c.rect((6, 5), (23, 23), 2, p.red);
			c.rect((8, 7), (21, 21), 1, WHITE);
			c.path(
				&[(10, 19), (13, 15), (14, 9), (16, 14), (19, 17), (13, 16)],
				1.6,
				p.red,
			);
		}
		SAVE => {
			c.polygon(&[(2, 2), (17, 2), (22, 7), (22, 22), (2, 22)], p.blue);
			c.rect((6, 2), (16, 9), 1, NAVY);
			c.rect((12, 3), (14, 8), 0, WHITE);
			c.rect((5, 12), (19, 20), 1, WHITE);
			c.rect((7, 15), (17, 17), 1, NAVY);
		}
		CLOSE => {
			c.path(&[(5, 5), (19, 19)], 3.5, p.red);
			c.path(&[(5, 19), (19, 5)], 3.5, p.red);
		}
		viewport::FIT => {
			c.rect((7, 8), (17, 16), 1, p.blue);
			// 四隅は表示可能範囲を示す。
			for (x, y) in [(3, 4), (21, 4), (3, 20), (21, 20)] {
				// 左右どちらの角でも横線を内側へ伸ばす。
				let dx = if x < 12 { 4 } else { -4 };
				// 上下の角を向かい合わせ、画像を囲む目印にする。
				let dy = if y < 12 { 4 } else { -4 };
				c.path(&[(x + dx, y), (x, y), (x, y + dy)], 2.5, p.ink);
			}
		}
		viewport::IN | viewport::OUT => {
			c.path(&[(15, 15), (21, 21)], 4.0, p.ink);
			c.oval((10, 10), (9, 9), p.blue);
			c.oval((10, 10), (6, 6), CLEAR);
			// 色に加えて正負の記号でも見分けられるようにする。
			if id == viewport::IN {
				c.path(&[(7, 10), (13, 10)], 2.4, p.green);
				c.path(&[(10, 7), (10, 13)], 2.4, p.green);
			} else {
				c.path(&[(7, 10), (13, 10)], 2.4, p.red);
			}
		}
		RING => {
			c.oval((12, 12), (10, 10), p.red);
			c.oval((12, 12), (7, 7), CLEAR);
		}
		DIGIT => {
			c.path(&[(7, 8), (12, 4), (12, 20)], 3.5, p.red);
			c.path(&[(7, 20), (17, 20)], 3.5, p.red);
		}
		DISC => c.oval((12, 12), (10, 10), p.red),
		_ => {}
	}
}

//------------------------------------------------------------------------------
/**
 * ボタン番号 id、正方形の一辺 size と暗色指定 dark に合わせ、上から順にアルファ乗算済みの
 * BGRA 画素を返します。呼び出し元が画素を所有します。一辺が 1～256 画素の範囲外なら空の配列を返します。
 */
//------------------------------------------------------------------------------
pub(super) fn pixels(id: usize, size: i32, dark: bool) -> Vec<u8> {
	// ボタン用の寸法に限定し、標本数の乗算と一時メモリの上限を保証する。
	if !(1..=256).contains(&size) {
		return Vec::new();
	}
	let side = size as usize * SCALE;
	let mut canvas = Canvas {
		side,
		step: GRID / side as f32,
		samples: vec![CLEAR; side * side],
	};
	let palette = colors(dark);
	// ツールの選択通知とそれ以外の操作を同じ描画面で処理する。
	if let Some(tool) = TOOLS.into_iter().find(|&tool| tool as usize == id) {
		draw_tool(&mut canvas, tool, &palette);
	} else {
		draw_action(&mut canvas, id, &palette);
	}
	canvas.finish()
}

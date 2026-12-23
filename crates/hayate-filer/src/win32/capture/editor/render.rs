//------------------------------------------------------------------------------
/*!
 * - ファイル: render.rs
 * - 概要: 取得した画像の原寸で注釈、図形、モザイクと番号を描きます。
 * - バージョン: 01.08.00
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

use std::f64::consts::FRAC_PI_2;
use std::io;

use super::super::note;
use super::{ArrowHead, MAX_STROKE_WIDTH, Point, Shot, Stroke, Style, Tool, YELLOW};

/// 上から下に並べた画像の 1 画素です。各成分は青、緑、赤、不透明度の順です。
type Pixel = [u8; 4];

/// 一回の描画操作が借りる画素と、原寸画像の境界です。表示テーマは画素に反映しません。
struct Brush<'a> {
	/// プレビューを含む書き込み先です。
	target: &'a mut [Pixel],
	/// 操作開始時の原画です。復元、蛍光ペン、モザイクに使用します。
	source: &'a [Pixel],
	/// 検証済みの一行あたりの画素数です。
	width: i32,
	/// 検証済みの行数です。
	height: i32,
	/// 原画と指定色を合成する蛍光ペンです。
	highlight: bool,
	/// 図形を動かす前に、以前の描画範囲を原画に戻します。
	restore: bool,
}

impl<'a> Brush<'a> {
	//------------------------------------------------------------------------------
	/** 原画を参照せずに描ける不透明な筆を作ります。描画中だけ検証済みの image を借用します。 */
	//------------------------------------------------------------------------------
	fn ink(image: &'a mut Shot) -> Self {
		Self {
			target: image.pixels.as_chunks_mut::<4>().0,
			source: &[],
			width: image.width,
			height: image.height,
			highlight: false,
			restore: false,
		}
	}

	//------------------------------------------------------------------------------
	/** 左上から右下までの両端を含む領域に color を反映し、画像を越える部分は書き込みません。 */
	//------------------------------------------------------------------------------
	fn block(&mut self, (left, top): Point, (right, bottom): Point, color: Pixel) {
		let left = left.max(0);
		let right = right.min(self.width - 1);
		// 矢印の頭が左右の端を完全に越えた場合は別の走査行へ回り込ませない。
		if left > right {
			return;
		}
		// 横一列ずつ処理し、塗りつぶしと復元では画素ごとの分岐を避ける。
		for y in top.max(0)..=bottom.min(self.height - 1) {
			let row = y as usize * self.width as usize;
			let range = row + left as usize..=row + right as usize;
			let line = &mut self.target[range.clone()];
			// 仮描画を消すときは蛍光の合成処理よりも復元を優先する。
			if self.restore {
				line.copy_from_slice(&self.source[range]);
			// 蛍光ペンでは下の画像が見えるようにインクを合成する。
			} else if self.highlight {
				// 仮表示を更新しても濃くならないように、各画素は必ず開始時の色と合成する。
				for (pixel, old) in line.iter_mut().zip(&self.source[range]) {
					// 既定の黄色は従来と同じ比率で青を抑え、ほかの色は各成分を半分ずつ混ぜる。
					*pixel = if color == YELLOW {
						[old[0] / 4, old[1] / 2 + 125, old[2] / 2 + 128, 255]
					} else {
						std::array::from_fn(|i| old[i].midpoint(color[i]))
					};
				}
			} else {
				line.fill(color);
			}
		}
	}
}

/// 一筆の線種の繰り返し位置です。ペンを押した時点と再描画の最初に初期化します。
#[derive(Default)]
pub(super) struct Phase {
	/// 始点からの原寸の道のりです。斜線や曲線の端数を次の区間へ引き継ぎます。
	distance: f64,
}

/// 原寸での軌跡を、描画と影の両方に共通の矩形列に変換します。
struct Pen<'a, F> {
	/// 中心画素から左と上へ広げる画素数です。
	leading: i32,
	/// 中心画素から右と下へ広げる画素数です。
	trailing: i32,
	/// 図形の輪郭と矢印の軸、自由線に使う線種です。
	stroke: Stroke,
	/// 一続きの線分と円弧で共有する繰り返し位置です。
	phase: &'a mut Phase,
	/// 両端を含む画素範囲を受け取る処理です。画像の外側は受け手が除外します。
	block: F,
}

impl<F: FnMut(Point, Point)> Pen<'_, F> {
	//------------------------------------------------------------------------------
	/** 線や楕円の中心を (x, y) に置き、指定幅で一筆分を塗ります。 */
	//------------------------------------------------------------------------------
	fn dot(&mut self, x: i32, y: i32) {
		(self.block)(
			(x - self.leading, y - self.leading),
			(x + self.trailing, y + self.trailing),
		);
	}

	//------------------------------------------------------------------------------
	/** 原寸の両端点を実線で結びます。一点のクリックでもペンの幅を保ち、画像の外は受け手が切り詰めます。 */
	//------------------------------------------------------------------------------
	fn line(&mut self, (x, y): Point, (u, v): Point) {
		// 枠、水平線、垂直線では同じ画素を線幅の回数だけ上書きしない。
		if x == u || y == v {
			(self.block)(
				(x.min(u) - self.leading, y.min(v) - self.leading),
				(x.max(u) + self.trailing, y.max(v) + self.trailing),
			);
			return;
		}
		let dx = i64::from(u) - i64::from(x);
		let dy = i64::from(v) - i64::from(y);
		let steps = dx.abs().max(dy.abs());
		// 長い軸で一画素ずつ進め、速いドラッグでも端点間の線を途切れさせない。
		for i in 0..=steps {
			let cx = i64::from(x) + dx * i / steps;
			let cy = i64::from(y) + dy * i / steps;
			self.dot(cx as i32, cy as i32);
		}
	}

	//------------------------------------------------------------------------------
	/** 両端を指定の線種で結び、一筆の始点を基準に線種の繰り返し位置を終点まで進めます。 */
	//------------------------------------------------------------------------------
	fn segment(&mut self, start: Point, end: Point) {
		// 筆先の広がりを含め、横線の長い部分は線幅の4倍、点は1倍、空白は2倍とする。
		let unit = 3 * (self.leading + self.trailing + 1) as u64;
		let (period, dash, dot) = match self.stroke {
			Stroke::Solid => return self.line(start, end),
			Stroke::Dash => (2 * unit, unit, 0),
			Stroke::Dot => (unit, 0, 0),
			Stroke::DashDot => (3 * unit, unit, 2 * unit),
		};
		let dx = f64::from(end.0) - f64::from(start.0);
		let dy = f64::from(end.1) - f64::from(start.1);
		let length = dx.hypot(dy);
		let from = self.phase.distance;
		self.phase.distance += length;
		// ゼロ長の最初の区間も位置0を含むので、クリックだけで一点を描ける。
		for step in from.ceil() as u64..=self.phase.distance as u64 {
			let at = step % period;
			// 空白では本体も影も出力しない。線分のつなぎ目でも点の間隔を保つ。
			if at <= dash || at == dot {
				let t = (step as f64 - from) / length.max(1.0);
				let x = start.0 + (dx * t).round() as i32;
				let y = start.1 + (dy * t).round() as i32;
				self.dot(x, y);
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 原寸の三頂点で囲まれる範囲を、画像の境界を扱う block へ一行ずつ渡します。 */
	//------------------------------------------------------------------------------
	fn fill_triangle(&mut self, vertices: [Point; 3]) {
		let [tip, a, b] = vertices;
		let left = tip.0.min(a.0).min(b.0);
		let right = tip.0.max(a.0).max(b.0);
		let top = tip.1.min(a.1).min(b.1);
		let bottom = tip.1.max(a.1).max(b.1);
		// 各行の左右から最初に三角形に入る列を求め、その間を一度に塗る。
		for y in top..=bottom {
			let mut interior = (left..=right).filter(|&x| in_triangle((x, y), vertices));
			// 丸めによって行に画素が入らない場合は何も書かない。
			if let Some(first) = interior.next() {
				let last = interior.next_back().unwrap_or(first);
				(self.block)((first, y), (last, y));
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 原寸の終点 end に style の形状で矢尻を描き、作用した画素範囲を block に渡します。 */
	//------------------------------------------------------------------------------
	fn arrow_head(&mut self, start: Point, end: Point, style: Style) {
		let [a, b] = wings(start, end, style);
		// 三角の内部だけを先に塗り、三形状で両側の線を共有する。
		if style.head == ArrowHead::Filled {
			self.fill_triangle([end, a, b]);
		}
		self.line(end, a);
		self.line(end, b);
		// 閉じた形状には底辺も描く。
		if style.head != ArrowHead::Open {
			self.line(a, b);
		}
	}

	//------------------------------------------------------------------------------
	/** 左上と右下で示す枠を上辺から時計回りに一周し、各辺を横半径 rx、縦半径 ry の弧でつなぎます。 */
	//------------------------------------------------------------------------------
	fn outline(&mut self, start: Point, end: Point, rx: f64, ry: f64) {
		let (left, top) = start;
		let (right, bottom) = end;
		// 短辺が一画素のときは折り返しの線で空白を埋めない。
		if left == right || top == bottom {
			self.segment(start, end);
			return;
		}
		let [x0, y0, x1, y1] = [left, top, right, bottom].map(f64::from);
		let centers = [
			(x1 - rx, y0 + ry),
			(x1 - rx, y1 - ry),
			(x0 + rx, y1 - ry),
			(x0 + rx, y0 + ry),
		];
		// 円弧を短い弦に分ける。半径の平方根に比例させ、丸め前の弦と弧のずれを0.1画素以内に抑える。
		let steps = (2.0 * rx.max(ry).sqrt()).ceil() as u32;
		let mut previous = ((x0 + rx).round() as i32, top);
		// 各角の開始点までは直線、以降は四分円または楕円の四分の一をなぞる。
		for (quarter, (cx, cy)) in centers.into_iter().enumerate() {
			// 半径ゼロでは角の頂点を一度だけ通る。
			for i in 0..=steps {
				let angle = (quarter as f64 + f64::from(i) / f64::from(steps.max(1))) * FRAC_PI_2;
				let (sin, cos) = angle.sin_cos();
				let next = (
					(cx + rx * sin).round() as i32,
					(cy - ry * cos).round() as i32,
				);
				self.segment(previous, next);
				previous = next;
			}
		}
	}
}

impl Brush<'_> {
	//------------------------------------------------------------------------------
	/** 画像内の両端を含む領域を side 画素の正方形に分け、原画の各成分の平均で置き換えます。 */
	//------------------------------------------------------------------------------
	fn mosaic(&mut self, (left, top): Point, (right, bottom): Point, side: i32) {
		// 上から順にブロックを並べ、最下段では選択内に残った行だけを使う。
		for y in (top..=bottom).step_by(side as usize) {
			let last_y = (y + side - 1).min(bottom);
			// 左端を基準にし、右端の不完全なブロックにも選択外の色を混ぜない。
			for x in (left..=right).step_by(side as usize) {
				let last_x = (x + side - 1).min(right);
				let mut sums = [0u32; 3];
				// 最大 36 × 36 画素の色成分の合計は u32 に収まる。
				for row in y..=last_y {
					let offset = row as usize * self.width as usize;
					// 対象列だけの青、緑、赤を加算する。
					for pixel in &self.source[offset + x as usize..=offset + last_x as usize] {
						sums[0] += u32::from(pixel[0]);
						sums[1] += u32::from(pixel[1]);
						sums[2] += u32::from(pixel[2]);
					}
				}
				let count = ((last_x - x + 1) * (last_y - y + 1)) as u32;
				let [b, g, r] = sums.map(|sum| (sum / count) as u8);
				self.block((x, y), (last_x, last_y), [b, g, r, 255]);
			}
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 検証済みの原寸画像 image に tool の軌跡または矩形領域を style の指定で描きます。
 * start と end は画像内の両端画素です。restore が真なら同じ範囲を原画 before で復元します。
 * 復元、蛍光ペン、モザイクには同じ寸法の原画が必要です。寸法や画素列長の不一致時は描画しません。
 * 選択、切り抜き、文字と番号は専用の操作に任せ、画像には触れません。
 */
//------------------------------------------------------------------------------
pub(super) fn annotate(
	image: &mut Shot,
	before: &Shot,
	tool: Tool,
	start: Point,
	end: Point,
	style: Style,
	restore: bool,
) {
	// 何も描かない道具と、始点に戻した図形のために画素を触らない。
	if matches!(
		tool,
		Tool::Select | Tool::Crop | Tool::Text | Tool::Bubble | Tool::Number
	) || start == end && tool != Tool::Pen
	{
		return;
	}
	// 原画参照が必要な操作で、別の寸法の画像を読み出さない。
	if (restore || matches!(tool, Tool::Highlight | Tool::Mosaic))
		&& (image.width != before.width
			|| image.height != before.height
			|| image.pixels.len() != before.pixels.len())
	{
		return;
	}
	let mut brush = Brush {
		source: before.pixels.as_chunks::<4>().0,
		highlight: tool == Tool::Highlight,
		restore,
		..Brush::ink(image)
	};
	// モザイクの計算だけは操作前の画像を区画ごとに平均する。
	if tool == Tool::Mosaic && !restore {
		let left = start.0.min(end.0).max(0);
		let top = start.1.min(end.1).max(0);
		let right = start.0.max(end.0).min(brush.width - 1);
		let bottom = start.1.max(end.1).min(brush.height - 1);
		brush.mosaic((left, top), (right, bottom), style.width.clamp(1, 9) * 4);
	} else {
		trace(tool, start, end, style, &mut Phase::default(), |a, b| {
			brush.block(a, b, style.color)
		});
	}
}

//------------------------------------------------------------------------------
/**
 * 検証済みの原寸画像 image に自由線の一区間を描き、終点での繰り返し位置を phase に残します。
 * ドラッグ中も再描画時も、一筆の間は同じ style と phase を使い、画像外の部分は描きません。
 */
//------------------------------------------------------------------------------
pub(super) fn pen_segment(
	image: &mut Shot,
	start: Point,
	end: Point,
	style: Style,
	phase: &mut Phase,
) {
	let mut brush = Brush::ink(image);
	trace(Tool::Pen, start, end, style, phase, |a, b| {
		brush.block(a, b, style.color)
	});
}

//------------------------------------------------------------------------------
/** 描画と選択判定に使う角丸四角の半径を、対角の二点から短辺の約3分の1、最大24画素で返します。 */
//------------------------------------------------------------------------------
pub(super) fn corner_radius(start: Point, end: Point) -> i32 {
	let side = start.0.abs_diff(end.0).min(start.1.abs_diff(end.1));
	(side / 3).min(24) as i32
}

//------------------------------------------------------------------------------
/**
 * 原寸の両端と style から描画範囲を求め、block に両端を含む矩形を渡します。画像境界と色は呼び出し元が扱います。
 * 描画と影はそれぞれ一筆ごとに phase を初期化し、連続する線分では前の区間の続きから描きます。
 */
//------------------------------------------------------------------------------
pub(super) fn trace(
	tool: Tool,
	start: Point,
	end: Point,
	style: Style,
	phase: &mut Phase,
	block: impl FnMut(Point, Point),
) {
	let width = style.width.clamp(1, MAX_STROKE_WIDTH);
	// 偶数幅では左上側を一画素多くし、中心を含む筆先を指定幅にそろえる。
	let mut brush = Pen {
		leading: width / 2,
		trailing: (width - 1) / 2,
		stroke: style.stroke,
		phase,
		block,
	};
	let min = (start.0.min(end.0), start.1.min(end.1));
	let max = (start.0.max(end.0), start.1.max(end.1));
	// 閉じた図形はドラッグ方向にかかわらず同じ位置から線種を繰り返す。
	match tool {
		Tool::Pen | Tool::Line => brush.segment(start, end),
		Tool::Rectangle => brush.outline(min, max, 0.0, 0.0),
		Tool::RoundedRectangle => {
			let r = f64::from(corner_radius(min, max));
			brush.outline(min, max, r, r);
		}
		Tool::Ellipse => {
			let rx = f64::from(max.0 - min.0) / 2.0;
			let ry = f64::from(max.1 - min.1) / 2.0;
			brush.outline(min, max, rx, ry);
		}
		Tool::Arrow => {
			let [shaft_start, shaft_end] = arrow_shaft(start, end, style);
			brush.segment(shaft_start, shaft_end);
			brush.arrow_head(start, end, style);
			// 両向きでは始点側にも反対向きの矢尻を描く。
			if style.double_arrow {
				brush.arrow_head(end, start, style);
			}
		}
		Tool::Highlight | Tool::Mosaic | Tool::Fill => (brush.block)(min, max),
		Tool::Select | Tool::Crop | Tool::Text | Tool::Bubble | Tool::Number => {}
	}
}

//------------------------------------------------------------------------------
/** 原寸の両端と形状から、矢印の軸の二端点を返します。閉じた先端では線幅の広がりを底辺で止めます。 */
//------------------------------------------------------------------------------
pub(super) fn arrow_shaft(start: Point, end: Point, style: Style) -> [Point; 2] {
	// 開いた矢尻は両方の端点まで軸を伸ばす。
	if style.head == ArrowHead::Open {
		return [start, end];
	}
	let base = |origin, tip| {
		let [a, b] = wings(origin, tip, style);
		(a.0.midpoint(b.0), a.1.midpoint(b.1))
	};
	// 両端矢印の軸は始点側の矢尻の底辺から引く。
	let shaft_start = if style.double_arrow {
		base(end, start)
	} else {
		start
	};
	let shaft_end = base(start, end);
	let dx = f64::from(shaft_end.0) - f64::from(shaft_start.0);
	let dy = f64::from(shaft_end.1) - f64::from(shaft_start.1);
	let length_squared = dx * dx + dy * dy;
	// 狭い隙間では両端を中央で止め、短縮によって方向が反転するのを防ぐ。
	let limit = if style.double_arrow { 0.5 } else { 1.0 };
	let spread = f64::from(style.width.clamp(1, MAX_STROKE_WIDTH) / 2);
	let trim = (spread * (dx.abs() + dy.abs()) / length_squared.max(1.0)).min(limit);
	let at = |fraction| {
		let x: f64 = f64::from(shaft_start.0) + dx * fraction;
		let y: f64 = f64::from(shaft_start.1) + dy * fraction;
		(x.round() as i32, y.round() as i32)
	};
	// 両向きのときだけ始点側にも線幅を確保する。
	let shaft_start = if style.double_arrow {
		at(trim)
	} else {
		shaft_start
	};
	[shaft_start, at(1.0 - trim)]
}

//------------------------------------------------------------------------------
/** 原寸の point が矢尻の三辺上か内側にあれば真を返し、面積がない場合は偽を返します。 */
//------------------------------------------------------------------------------
pub(super) fn in_triangle(point: Point, [a, b, c]: [Point; 3]) -> bool {
	let side = |(x, y): Point, (u, v): Point, (p, q): Point| {
		let dx = i64::from(u) - i64::from(x);
		let dy = i64::from(v) - i64::from(y);
		dx * (i64::from(q) - i64::from(y)) - dy * (i64::from(p) - i64::from(x))
	};
	let orientation = side(a, b, c).signum();
	// 頂点の時計回り・反時計回りを問わず、全辺の内側にある画素を選ぶ。
	orientation != 0
		&& [(a, b), (b, c), (c, a)]
			.into_iter()
			.all(|(from, to)| side(from, to, point) * orientation >= 0)
}

//------------------------------------------------------------------------------
/** 始点 start と終点 end を結ぶ矢印の先端二辺の端点を返します。短い矢印では軸に合わせて縮めます。 */
//------------------------------------------------------------------------------
pub(super) fn wings(start: Point, end: Point, style: Style) -> [Point; 2] {
	let x = f64::from(start.0) - f64::from(end.0);
	let y = f64::from(start.1) - f64::from(end.1);
	let length = 10.0 + 2.0 * f64::from(style.width.clamp(1, MAX_STROKE_WIDTH));
	let scale = (length / x.hypot(y).max(1.0)).min(0.45);
	// 軸に直交する方向を左右に振り分け、ゼロ長の場合は同じ終点を二回返す。
	[-0.5, 0.5].map(|side| {
		let u = f64::from(end.0) + (x - side * y) * scale;
		let v = f64::from(end.1) + (y + side * x) * scale;
		(u.round() as i32, v.round() as i32)
	})
}

//------------------------------------------------------------------------------
/** 番号の中心から外縁までの画素数を6から96の範囲で返します。選択枠や復元範囲にも描画時と同じ半径を使います。 */
//------------------------------------------------------------------------------
pub(super) fn radius(style: Style) -> i32 {
	10 + style.width.clamp(-4, 86)
}

//------------------------------------------------------------------------------
/** 0～255 の濃さ opacity に従って文字または円の輪郭を合成し、原寸の BGRA 画素を返します。 */
//------------------------------------------------------------------------------
fn blend(background: Pixel, ink: Pixel, opacity: u8) -> Pixel {
	let alpha = u32::from(opacity);
	std::array::from_fn(|i| {
		let sum = u32::from(background[i]) * (255 - alpha) + u32::from(ink[i]) * alpha;
		((sum + 127) / 255) as u8
	})
}

/// 番号の実際の文字部分と、円の中心を基準にした縮小用の情報です。
struct Digits {
	/// 共通書体の白地に黒で描いた数字です。書体由来の余白は位置決めに含めません。
	mask: Shot,
	/// マスク上の配置基準です。「1」は縦棒の中心を使います。偶数幅と奇数幅の半画素差も保持します。
	center: (f64, f64),
	/// 出力の一画素に対応するマスクの一辺の長さです。
	step: f64,
}

impl Digits {
	//------------------------------------------------------------------------------
	/** UI スレッドで value を描き、実画素から半径 inner 用の倍率と配置基準を求めます。描画失敗・空ならエラーを返します。 */
	//------------------------------------------------------------------------------
	fn new(value: usize, inner: i32) -> io::Result<Self> {
		let digits = value.to_string();
		// 大きな連番でも数字の高さが頭打ちにならないよう、円の内径に合わせてマスクを用意する。
		let pt = (inner * 2).clamp(36, 192) as u8;
		let em = (i32::from(pt) * 4 + 1) / 3;
		let width = em * digits.len() as i32 + 4;
		let height = em + 16;
		let mut mask = Shot {
			width,
			height,
			pixels: vec![255; width as usize * height as usize * 4],
		};
		let text = note::draw(&mut mask, (0, 0), &digits, [0, 0, 0, 255], pt)?;
		let (mut left, mut top, mut right, mut bottom) = (text.right, text.bottom, 0, 0);
		let pixels = mask.pixels.as_chunks::<4>().0;
		// 文字の左右の余白と行の上下の余白を除き、全桁を囲む半開矩形を求める。
		for y in 0..text.bottom {
			// 白地に描かれた数字の縁も含めて測る。
			for x in 0..text.right {
				// 白い背景と同色の縁取りは数字に含めない。
				if pixels[(y * width + x) as usize] != [255; 4] {
					left = left.min(x);
					right = right.max(x + 1);
					top = top.min(y);
					bottom = bottom.max(y + 1);
				}
			}
		}
		// 数字が描かれなかった場合は空の丸印を残さない。
		if left >= right || top >= bottom {
			return Err(io::ErrorKind::InvalidData.into());
		}
		let mut center_x = f64::from(left + right) / 2.0;
		// 「1」の左上の飾りは幅に含めず、中央の走査線で縦棒の濃度重心を求める。
		if value == 1 {
			let row = (top + bottom) / 2 * width;
			let mut weight = 0.0;
			let mut moment = 0.0;
			// 数字の中央の行を横切り、縦棒の濃さと位置の積を集計する。
			for x in left..right {
				let [b, g, r, _] = pixels[(row + x) as usize];
				let ink = 765.0 - f64::from(b) - f64::from(g) - f64::from(r);
				weight += ink;
				moment += (f64::from(x) + 0.5) * ink;
			}
			// 縦棒を検出できなければ外接矩形の中心を維持する。
			if weight > 0.0 {
				center_x = moment / weight;
			}
		}
		let diagonal = f64::from(right - left).hypot(f64::from(bottom - top));
		Ok(Self {
			mask,
			center: (center_x, f64::from(top + bottom) / 2.0),
			step: (diagonal / f64::from(inner * 2)).max(1.0),
		})
	}

	//------------------------------------------------------------------------------
	/** 円中心からの画素差 dx、dy に対応するマスクの平均濃度を返します。文字の外側は透明です。 */
	//------------------------------------------------------------------------------
	fn opacity(&self, dx: i32, dy: i32) -> u8 {
		let span = |middle: f64, offset: i32| {
			let start = middle + (f64::from(offset) - 0.5) * self.step;
			(start.round() as i32, (start + self.step).round() as i32)
		};
		let (left, right) = span(self.center.0, dx);
		let (top, bottom) = span(self.center.1, dy);
		let mut sum = 0u32;
		let pixels = self.mask.pixels.as_chunks::<4>().0;
		// マスクの外側を透明として、内側に入る画素だけを加算する。
		for y in top.max(0)..bottom.min(self.mask.height) {
			// 色の縁が残らないように三成分の平均で濃度を決める。
			for x in left.max(0)..right.min(self.mask.width) {
				let [b, g, r, _] = pixels[(y * self.mask.width + x) as usize];
				sum += 765 - u32::from(b) - u32::from(g) - u32::from(r);
			}
		}
		let count = (3 * (right - left) * (bottom - top)) as u32;
		((sum + count / 2) / count) as u8
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで image の画素 at を中心に、style の枠色、文字色、背景色で連番 value を描きます。
 * 単独の「1」は縦棒、それ以外は数字の外接矩形を円の中央に揃え、原画の外へは書きません。
 * 共通書体の描画に失敗したときは円も番号も描かずに画像を保ち、エラーを返します。
 */
//------------------------------------------------------------------------------
pub(super) fn number(image: &mut Shot, at: Point, style: Style, value: usize) -> io::Result<()> {
	let r = radius(style);
	let rim = (style.width / 2 + 2).clamp(2, 4);
	let digits = Digits::new(value, r - rim - 1)?;
	let pixels = image.pixels.as_chunks_mut::<4>().0;
	// 画像の内側にある行だけを上からたどり、外縁の半画素をなめらかに合成する。
	for y in (at.1 - r).max(0)..=(at.1 + r).min(image.height - 1) {
		let dy = y - at.1;
		// 左右端で円が切れたときも番号の中心を動かさない。
		for x in (at.0 - r).max(0)..=(at.0 + r).min(image.width - 1) {
			let dx = x - at.0;
			let distance = f64::from(dx * dx + dy * dy).sqrt();
			let edge = f64::from(r) + 0.5 - distance;
			// 外側の元画像はそのまま残す。
			if edge <= 0.0 {
				continue;
			}
			let target = &mut pixels[y as usize * image.width as usize + x as usize];
			// 外周の一画素では原画から枠の指定色へ徐々に切り替える。
			if edge < 1.0 {
				*target = blend(*target, style.color, (edge * 255.0).round() as u8);
				continue;
			}
			// 円の内側へ向けて枠と塗りの境界だけを滑らかにする。
			if edge < f64::from(rim + 1) {
				let fill = (edge - f64::from(rim)).max(0.0);
				*target = blend(style.color, style.fill_color, (fill * 255.0).round() as u8);
				continue;
			}
			*target = blend(style.fill_color, style.text_color, digits.opacity(dx, dy));
		}
	}
	Ok(())
}

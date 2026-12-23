//------------------------------------------------------------------------------
/*!
 * - ファイル: bubble.rs
 * - 概要: 複数の箇所を指す吹き出しの描画と選択判定を行います。
 * - バージョン: 01.06.01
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
use windows_sys::Win32::Foundation::RECT;

use super::super::note;
use super::{Point, Shot, Style, points};

/// 影は本体としっぽの外形から右下へ 3 画素ずらします。
const SHADOW_OFFSET: i32 = 3;
/// 影の濃さを連続的に変える、輪郭の内外の画素数です。
const BLUR: i32 = 5;
/// 本文と先端を移動したとき、影も含めて元の画像に戻すための外周の余白です。
pub(super) const SHADOW_MARGIN: i32 = SHADOW_OFFSET + BLUR;

/// 先端は画像上に固定し、つかんだ枠の位置は本文に対する比率で保持します。
#[derive(Clone, Copy)]
pub(super) struct Tip {
	/// 画像上の指示先です。
	pub(super) point: Point,
	/// 枠からドラッグした始点です。クリック時は自動配置します。
	start: Option<(f64, f64)>,
}

impl From<Point> for Tip {
	//------------------------------------------------------------------------------
	/** 指示先だけを指定した場合は本文の位置に応じて付け根を決めます。 */
	//------------------------------------------------------------------------------
	fn from(point: Point) -> Self {
		Self { point, start: None }
	}
}

impl Tip {
	//------------------------------------------------------------------------------
	/** 本文の縁からのドラッグだけ始点を記憶し、それ以外は指示先から自動配置します。 */
	//------------------------------------------------------------------------------
	pub(super) fn new(rect: RECT, start: Point, point: Point) -> Self {
		let relative = on_border(rect, start).then(|| {
			(
				(f64::from(start.0 - rect.left) + 0.5) / f64::from(rect.right - rect.left),
				(f64::from(start.1 - rect.top) + 0.5) / f64::from(rect.bottom - rect.top),
			)
		});
		Self {
			point,
			start: relative,
		}
	}
}

//------------------------------------------------------------------------------
/** 角丸の実際の輪郭に沿って内側6画素をドラッグ可能な枠とします。 */
//------------------------------------------------------------------------------
pub(super) fn on_border(rect: RECT, point: Point) -> bool {
	rect.left < rect.right
		&& rect.top < rect.bottom
		&& (0.0..6.0).contains(&Body::new(rect).depth(point))
}

/// 角丸矩形を構成する円の中心が動ける範囲と半径です。
struct Body {
	/// 本文の余白と枠を含む半開矩形です。
	rect: RECT,
	/// 原寸画素での角の半径です。
	radius: f64,
}

impl Body {
	//------------------------------------------------------------------------------
	/** 短辺の約3分の1を角丸半径とし、大きな吹き出しでは24画素に制限します。 */
	//------------------------------------------------------------------------------
	fn new(rect: RECT) -> Self {
		let side = (rect.right - rect.left).min(rect.bottom - rect.top);
		Self {
			rect,
			radius: (f64::from(side) * 0.34).min(24.0),
		}
	}

	//------------------------------------------------------------------------------
	/** 画像上の点に最も近く、本体に収まる円の中心を返します。座標は画素の中心で測ります。 */
	//------------------------------------------------------------------------------
	fn center(&self, x: f64, y: f64) -> (f64, f64) {
		let r = self.radius;
		let rect = self.rect;
		(
			x.clamp(f64::from(rect.left) + r, f64::from(rect.right) - r),
			y.clamp(f64::from(rect.top) + r, f64::from(rect.bottom) - r),
		)
	}

	//------------------------------------------------------------------------------
	/** 指定画素での本体の輪郭から内側への距離を返します。外側は負、内部の最大値は角の半径です。 */
	//------------------------------------------------------------------------------
	fn depth(&self, (x, y): Point) -> f64 {
		let (x, y) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
		let (cx, cy) = self.center(x, y);
		let (dx, dy) = (x - cx, y - cy);
		self.radius - (dx * dx + dy * dy).sqrt()
	}

	//------------------------------------------------------------------------------
	/** 枠の始点と先端の絶対位置に応じたしっぽを返します。本文に隠れた先端は移動で外へ出るまで描きません。 */
	//------------------------------------------------------------------------------
	fn tail(&self, tip: Tip) -> Option<Tail> {
		let (x, y) = tip.point;
		let rect = self.rect;
		// 本文内では枠に新しい線を作らず、同じ座標も安全に扱う。
		if (rect.left..rect.right).contains(&x) && (rect.top..rect.bottom).contains(&y) {
			return None;
		}
		let (x, y) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
		let w = f64::from(rect.right - rect.left);
		let h = f64::from(rect.bottom - rect.top);
		let mx = f64::from(rect.left) + w * 0.5;
		let my = f64::from(rect.top) + h * 0.5;
		// 本文を横切る向きになった場合だけ、外へ出る辺を選び直す。
		if let Some((rx, ry)) = tip.start
			&& let Some(tail) = self.anchored(
				(f64::from(rect.left) + rx * w, f64::from(rect.top) + ry * h),
				(x, y),
			) {
			return Some(tail);
		}
		// 中心と先端を結ぶ線が通る辺を選び、根元をその辺の中央半分に収める。
		let vertical = (y - my).abs() * w >= (x - mx).abs() * h;
		// 上下の辺を使う場合は横方向を付け根の軸とし、左右なら軸を入れ替える。
		let (along, across, length, thickness) = if vertical {
			(x - mx, y - my, w, h)
		} else {
			(y - my, x - mx, h, w)
		};
		let anchor = along.clamp(-length * 0.25, length * 0.25);
		let run = along - anchor;
		let rise = across.abs() - thickness * 0.5;
		// 斜めでも辺に沿う根元が約17画素となるよう、開き角と付け根の奥行きを補正する。
		let half = 8.5_f64.min(length * 0.18) * rise / run.hypot(rise);
		let radius = (half + (half - 0.5) * half / (rise + half)).clamp(0.5, self.radius.max(0.5));
		let spread = length * 0.5 - self.radius;
		let u = (anchor - run * radius / rise).clamp(-spread, spread);
		let v = (thickness * 0.5 - radius) * across.signum();
		// 付け根の円を本文の内側に保ち、角から横へはみ出すのを防ぐ。
		let (cx, cy) = if vertical {
			(mx + u, my + v)
		} else {
			(mx + v, my + u)
		};
		Some(Tail::new((cx, cy), (x, y), radius))
	}

	//------------------------------------------------------------------------------
	/** 始点を角丸の輪郭へ投影し、外向きに伸ばす場合だけ付け根を本文内に収めて返します。 */
	//------------------------------------------------------------------------------
	fn anchored(&self, (sx, sy): (f64, f64), (x, y): (f64, f64)) -> Option<Tail> {
		let (u, v) = self.center(sx, sy);
		let distance = (sx - u).hypot(sy - v);
		// 押下点から外向きの方向を求められないときは付け根を作らない。
		if distance == 0.0 {
			return None;
		}
		let (nx, ny) = ((sx - u) / distance, (sy - v) / distance);
		let (ax, ay) = (u + nx * self.radius, v + ny * self.radius);
		let rise = (x - ax) * nx + (y - ay) * ny;
		// 枠の内側へ向かう先端で本文を覆わない。
		if rise <= 0.0 {
			return None;
		}
		let radius = (7.0 * rise / (x - ax).hypot(y - ay)).clamp(0.5, self.radius);
		// 斜めに引いたときも軸が始点を通るよう、根元の円を線に沿って内側へ戻す。
		let back = radius / rise;
		let (bx, by) = (ax - (x - ax) * back, ay - (y - ay) * back);
		let (cx, cy) = self.center(bx, by);
		let offset = self.radius - radius;
		let (px, py) = (bx - cx, by - cy);
		let k = offset / px.hypot(py).max(offset).max(f64::EPSILON);
		Some(Tail::new((cx + px * k, cy + py * k), (x, y), radius))
	}
}

/// 丸い付け根から先端まで直線で細くなる、一つのしっぽです。
struct Tail {
	/// 付け根の中心です。
	center: (f64, f64),
	/// 付け根から先端までの座標差です。
	vector: (f64, f64),
	/// 先端までの長さです。
	length: f64,
	/// 中心線と斜辺のなす角の正弦です。
	sin: f64,
	/// 中心線と斜辺のなす角の余弦です。
	cos: f64,
	/// 本体と接する円の半径です。
	radius: f64,
}

impl Tail {
	//------------------------------------------------------------------------------
	/** 本体内の付け根の円と半径半画素の先端に共通する接線を左右の斜辺にします。 */
	//------------------------------------------------------------------------------
	fn new(center: (f64, f64), end: (f64, f64), radius: f64) -> Self {
		let vector = (end.0 - center.0, end.1 - center.1);
		let length = vector.0.hypot(vector.1);
		let sin = (radius - 0.5) / length;
		Self {
			center,
			vector,
			length,
			sin,
			cos: (1.0 - sin * sin).sqrt(),
			radius,
		}
	}

	//------------------------------------------------------------------------------
	/** 付け根、斜辺、先端のうち最も近い輪郭から画素までの距離を、内側を正として返します。 */
	//------------------------------------------------------------------------------
	fn depth(&self, (x, y): Point) -> f64 {
		let (dx, dy) = (self.vector.0 / self.length, self.vector.1 / self.length);
		let x = f64::from(x) + 0.5 - self.center.0;
		let y = f64::from(y) + 0.5 - self.center.1;
		let along = x * dx + y * dy;
		let across = (x * dy - y * dx).abs();
		let projection = along * self.cos - across * self.sin;
		// 接点の外では延長線を使わず、両端の円周から測る。
		if projection <= 0.0 {
			self.radius - (x * x + y * y).sqrt()
		// 先端の接点より先では小さい円の輪郭までの距離を使う。
		} else if projection >= self.length * self.cos {
			let end = along - self.length;
			0.5 - (end * end + across * across).sqrt()
		} else {
			self.radius - along * self.sin - across * self.cos
		}
	}

	//------------------------------------------------------------------------------
	/** 行 y にかかる中心線の前後を半径とぼかし幅だけ広げ、斜めのしっぽでも周囲だけを走査します。 */
	//------------------------------------------------------------------------------
	fn span(&self, y: i32, blur: i32) -> Option<(i32, i32)> {
		let (x0, y0) = self.center;
		let (dx, dy) = self.vector;
		let y = f64::from(y) + 0.5 - y0;
		let r = self.radius + 0.5 + f64::from(blur);
		// 付け根と先端の両方から離れた行は除く。
		if y < dy.min(0.0) - r || y > dy.max(0.0) + r {
			return None;
		}
		// 水平な場合はゼロ除算を避けて軸の全長を使う。
		let (a, b) = if dy.abs() < 1.0 {
			(x0, x0 + dx)
		} else {
			let at = |h: f64| x0 + dx * (h / dy).clamp(0.0, 1.0);
			(at(y - r), at(y + r))
		};
		Some(((a.min(b) - r).floor() as i32, (a.max(b) + r).ceil() as i32))
	}
}

//------------------------------------------------------------------------------
/** 本文矩形 rect と全先端 tips を描画時と同じ形に組み、画像上の point が枠または内部にあるかを返します。 */
//------------------------------------------------------------------------------
pub(super) fn hit(rect: RECT, tips: &[Tip], point: Point) -> bool {
	// 本文の測定前はしっぽも選択しない。
	if rect.left >= rect.right || rect.top >= rect.bottom {
		return false;
	}
	let body = Body::new(rect);
	body.depth(point) >= 0.0
		|| tips
			.iter()
			.filter_map(|&tip| body.tail(tip))
			.any(|tail| tail.depth(point) >= 0.0)
}

//------------------------------------------------------------------------------
/** 二色間の境界にある画素を、内側の色の割合 amount に応じて滑らかに合成します。 */
//------------------------------------------------------------------------------
fn blend(outer: [u8; 4], inner: [u8; 4], amount: f64) -> [u8; 4] {
	std::array::from_fn(|i| {
		(f64::from(outer[i]) * (1.0 - amount) + f64::from(inner[i]) * amount).round() as u8
	})
}

//------------------------------------------------------------------------------
/** 影、輪郭と塗りの順に同じ外形で合成します。重なりに仕切り線を残さず、影を重ね塗りしません。 */
//------------------------------------------------------------------------------
fn paint(image: &mut Shot, body: &Body, tips: &[Tip], style: Style) {
	let rect = body.rect;
	let tails: Vec<_> = tips.iter().filter_map(|&p| body.tail(p)).collect();
	let (top, bottom) = tips.iter().fold((rect.top, rect.bottom), |(a, b), tip| {
		let y = tip.point.1;
		(a.min(y), b.max(y.saturating_add(1)))
	});
	let stroke = f64::from((style.width / 2 + 1).clamp(1, 4));
	let pixels = image.pixels.as_chunks_mut::<4>().0;
	let mut depths = vec![-f64::from(SHADOW_MARGIN); image.width as usize];
	// 輪郭からの距離を使って右下に柔らかい影を付け、同じ形を原位置で重ねる。
	for (offset, blur) in [(SHADOW_OFFSET, BLUR), (0, 0)] {
		let first = top.saturating_sub(blur).max(-offset);
		let last = bottom.saturating_add(blur).min(image.height - offset);
		// 一画面分の作業画像を持たず、各画素で最も内側になる距離だけを残す。
		for y in first..last {
			let (mut left, mut right) = (image.width, 0);
			let mut add = |a: i32, b: i32| {
				let a = a.saturating_add(offset).max(0);
				let b = b.saturating_add(offset).min(image.width);
				left = left.min(a);
				right = right.max(b);
				a..b
			};
			// 本体は矩形の左右で走査を打ち切る。
			if (rect.top.saturating_sub(blur)..rect.bottom.saturating_add(blur)).contains(&y) {
				// 端の一部が画像の外なら書き込みを制限する。
				for x in add(
					rect.left.saturating_sub(blur),
					rect.right.saturating_add(blur),
				) {
					depths[x as usize] = body.depth((x - offset, y));
				}
			}
			// 交差するしっぽも一度だけ着色するため距離の最大値を採る。
			for tail in &tails {
				// この行でしっぽにかかる区間だけを調べる。
				if let Some((a, b)) = tail.span(y, blur) {
					// 外周に最も近い候補が他の図形に隠れていればその内部を残す。
					for x in add(a, b) {
						let d = &mut depths[x as usize];
						*d = d.max(tail.depth((x - offset, y)));
					}
				}
			}
			let row = (y + offset) as usize * image.width as usize;
			// 原画と枠、枠と背景の境界では一画素幅で色を混ぜる。
			for x in left..right {
				let depth = std::mem::replace(&mut depths[x as usize], -f64::from(SHADOW_MARGIN));
				let pixel = &mut pixels[row + x as usize];
				// ぼかしの両端は傾きがゼロになるよう滑らかにし、本体が完全に覆う画素は省く。
				if blur > 0 {
					let radius = f64::from(blur);
					// 外形から片側 5 画素の範囲だけを暗くする。
					if depth.abs() < radius {
						let t = 0.5 + depth / (2.0 * radius);
						*pixel = blend(*pixel, [0, 0, 0, 255], 0.32 * t * t * (3.0 - 2.0 * t));
					}
					continue;
				}
				let edge = depth + 0.5;
				// 輪郭に触れない位置で原画を書き換えない。
				if edge <= 0.0 {
					continue;
				}
				// 外周では原画を、内周では塗りを透かす。
				*pixel = if edge < 1.0 {
					blend(*pixel, style.color, edge)
				// 輪郭の中央では指定色をそのまま残し、線の太さを保つ。
				} else if edge <= stroke {
					style.color
				// 内側の境界一画素だけを塗り色となじませる。
				} else if edge < stroke + 1.0 {
					blend(style.color, style.fill_color, edge - stroke)
				} else {
					style.fill_color
				};
			}
		}
	}
}

/// 短い注釈で左右の余白を本文幅に応じて縮め始める本体の幅です。
const FULL_WIDTH: i32 = 140;
/// 左右それぞれの余白の上限です。
const SIDE: i32 = 43;
/// 本文がこの幅に達すると、左右の余白は上限に達します。
const INNER_WIDTH: i32 = FULL_WIDTH - 2 * SIDE;
/// 上下各 1 画素の描画余白を含む 18 画素の本文と合わせて高さを 62 画素にします。
const VERTICAL: i32 = 22;
// 寸法指定時は角丸と輪郭を避けつつ、折り返す前に本文へ幅を譲る。
const SIZED_PADDING: i32 = 12;

//------------------------------------------------------------------------------
/** 共通フォントの原寸の文字高に note の上下各 1 画素を加え、一文字分の最小寸法とします。 */
//------------------------------------------------------------------------------
pub(super) fn line_height(size: u8) -> i32 {
	(i32::from(size) * 96 + 36) / 72 + 2
}

//------------------------------------------------------------------------------
/** 利用できる幅と高さ、文字のポイント数に合わせ、左右と上下の余白を別々に縮めます。 */
//------------------------------------------------------------------------------
fn padding(width: i32, height: i32, size: u8) -> Point {
	let line = line_height(size);
	let width = width.min(FULL_WIDTH);
	let x = (width * SIDE + FULL_WIDTH / 2) / FULL_WIDTH;
	(
		x.min((width - line) / 2).max(4),
		((height - line) / 2).clamp(4, VERTICAL),
	)
}

//------------------------------------------------------------------------------
/** 本体の半開矩形 rect とポイント数 size から、直接編集を重ねる行頭と本文の範囲を原寸画素で返します。 */
//------------------------------------------------------------------------------
pub(super) fn content(rect: RECT, size: u8) -> RECT {
	let (x, y) = padding(rect.right - rect.left, rect.bottom - rect.top, size);
	// 共通の文字描画が四辺に残す一画素は編集欄から除く。
	RECT {
		left: rect.left + x + 1,
		top: rect.top + y + 1,
		right: rect.right - x - 1,
		bottom: rect.bottom - y - 1,
	}
}

//------------------------------------------------------------------------------
/**
 * ドラッグ中の作業画像 image に、原寸の半開矩形 rect を style の枠と塗り、影で仮表示します。
 * 面積のない矩形は描かず、画像の外へは書き込みません。
 */
//------------------------------------------------------------------------------
pub(super) fn preview(image: &mut Shot, rect: RECT, style: Style) {
	// 押下直後や一方向だけに動いたときは角丸の半径を計算しない。
	if rect.left < rect.right && rect.top < rect.bottom {
		paint(image, &Body::new(rect), &[], style);
	}
}


//------------------------------------------------------------------------------
/**
 * UI スレッドで吹き出しを描画し、本文を直接編集する位置も同時に決めます。
 *
 * # Arguments
 *
 * - `image` は描画先、`at` は本体左上の原寸座標です。
 * - `value` は本文、`style` は枠、塗り、文字の太字を含む設定、`tips` は画像上の各先端です。
 * - `requested` はドラッグで決めた幅と高さです。指定時は幅に応じて折り返し、
 *   本文が収まらないときだけ広げます。省略時は本文から寸法を決めます。
 *
 * # Returns
 *
 * 先端と影を除く本体、描画余白を除く本文の順で、原寸の半開矩形を返します。
 *
 * # Errors
 *
 * 指定寸法が正でない場合、文字の測定・描画や矩形の計算に失敗した場合は画像を保ちます。
 */
//------------------------------------------------------------------------------
pub(super) fn draw_sized(
	image: &mut Shot,
	at: Point,
	value: &str,
	style: Style,
	tips: &[Tip],
	requested: Option<Point>,
) -> io::Result<(RECT, RECT)> {
	let size = points(style.width);
	let available = (
		image.width - at.0.clamp(0, image.width),
		image.height - at.1.clamp(0, image.height),
	);
	let minimum = line_height(size);
	// 小さな指定でも一文字を確保し、指定の高さを越えた行は画像の下端まで受け付ける。
	let (wrap, (px, py)) = match requested {
		Some((width, height)) => {
			// 無効な寸法を自動配置として扱わない。
			if width <= 0 || height <= 0 {
				return Err(io::ErrorKind::InvalidInput.into());
			}
			let inset = |side: i32| ((side - minimum) / 2).clamp(4, SIZED_PADDING);
			(width, (inset(width), inset(height)))
		}
		None => (available.0, padding(available.0, available.1, size)),
	};
	let text = note::wrapped_label(
		value,
		style.text_color,
		style.fill_color,
		size,
		(
			(available.0 - 2 * px).max(minimum),
			(available.1 - 2 * py).max(minimum),
		),
		(wrap - 2 * px).max(minimum),
		style.bold,
	)?;
	// 指定寸法を下限とし、自動配置の場合だけ本文幅から左右の余白を逆算する。
	let (width, height) = match requested {
		Some((w, h)) => (w.max(text.width + 2 * px), h.max(text.height + 2 * py)),
		None => {
			let side = (text.width.min(INNER_WIDTH) * SIDE + INNER_WIDTH / 2) / INNER_WIDTH;
			let width = (text.width + 2 * side).min(available.0).max(text.width + 8);
			(width, text.height + 2 * py)
		}
	};
	let end =
		|start: i32, length: i32| start.checked_add(length).ok_or(io::ErrorKind::InvalidInput);
	let rect = RECT {
		left: at.0,
		top: at.1,
		right: end(at.0, width)?,
		bottom: end(at.1, height)?,
	};
	// 指定時は複数行を一つのまとまりとして中央に置き、入力欄と各行の左端を揃える。
	let area = if requested.is_some() {
		let x = rect.left + (width - text.width) / 2;
		let y = rect.top + (height - text.height) / 2;
		RECT {
			left: x + 1,
			top: y + 1,
			right: x + text.width - 1,
			bottom: y + text.height - 1,
		}
	} else {
		content(rect, size)
	};
	paint(image, &Body::new(rect), tips, style);
	let (x, y) = (area.left - 1, area.top - 1);
	let left = x.max(0);
	let right = (x + text.width).min(image.width);
	// 本文がすべて横にはみ出しているときは転記しない。
	if left < right {
		let len = (right - left) as usize * 4;
		// 画像の端に合わせて転記する行と列だけを切り取る。
		for line in y.max(0)..(y + text.height).min(image.height) {
			let from = ((line - y) as usize * text.width as usize + (left - x) as usize) * 4;
			let to = (line as usize * image.width as usize + left as usize) * 4;
			image.pixels[to..to + len].copy_from_slice(&text.pixels[from..from + len]);
		}
	}
	Ok((rect, area))
}

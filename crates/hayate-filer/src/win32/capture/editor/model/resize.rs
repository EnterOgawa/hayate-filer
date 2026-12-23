//------------------------------------------------------------------------------
/*!
 * - ファイル: resize.rs
 * - 概要: 取得画像の注釈ごとにサイズ変更のつまみとドラッグ後の形を求めます。
 * - バージョン: 01.03.01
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

use super::super::{points, text_width};
use super::{Mark, Point, RECT, Shape, Shot, Tool, bounds, bubble, offset, render};

//------------------------------------------------------------------------------
/** 原寸の半開矩形から、左上、右上、左下、右下の順で各隅の画素を返します。 */
//------------------------------------------------------------------------------
pub(in super::super) fn corners(rect: RECT) -> [Point; 4] {
	[
		(rect.left, rect.top),
		(rect.right - 1, rect.top),
		(rect.left, rect.bottom - 1),
		(rect.right - 1, rect.bottom - 1),
	]
}

//------------------------------------------------------------------------------
/**
 * rect の index 番の隅を delta 画素だけ動かし、対角を固定した半開矩形を返します。
 * 各辺を minimum 画素以上に保ちます。元から小さい辺や image の外にはみ出した辺は
 * それ以上縮めたり、外へ広げたりしません。制限後に変化がなければ None を返します。
 */
//------------------------------------------------------------------------------
pub(in super::super) fn resized_rect(
	rect: RECT,
	index: usize,
	delta: Point,
	image: &Shot,
	minimum: i32,
) -> Option<RECT> {
	let grips = corners(rect);
	let (x, y) = *grips.get(index)?;
	let (u, v) = grips[3 - index];
	let edge = |start: i32, fixed: i32, change: i32, limit: i32| {
		let moved = start.saturating_add(change).clamp(0, start.max(limit - 1));
		// 元から一画素の図形はどちら側にも開けるようにする。
		match start.cmp(&fixed) {
			std::cmp::Ordering::Less => moved.min(start.max(fixed - (minimum - 1))),
			std::cmp::Ordering::Greater => moved.max(start.min(fixed + (minimum - 1))),
			std::cmp::Ordering::Equal => moved,
		}
	};
	let to = (
		edge(x, u, delta.0, image.width),
		edge(y, v, delta.1, image.height),
	);
	(to != (x, y)).then(|| bounds(to, (u, v)))
}

//------------------------------------------------------------------------------
/**
 * 自由線の絶対位置 point を元の矩形 from から新しい矩形 to へ写します。
 * 端の画素同士が一致するよう区間数を使い、幅または高さが一画素の軸は原点を保ちます。
 */
//------------------------------------------------------------------------------
fn scaled_point(point: Point, from: RECT, to: RECT) -> Point {
	let scale = |position: i32, start: i32, end: i32, left: i32, right: i32| {
		let span = i64::from((end - start - 1).max(1));
		// 画像内の非負の差同士を i64 で乗算し、変換後の辺の内側で最も近い画素を選ぶ。
		let value = i64::from(position - start) * i64::from(right - left - 1);
		left + ((value + span / 2) / span) as i32
	};
	(
		scale(point.0, from.left, from.right, to.left, to.right),
		scale(point.1, from.top, from.bottom, to.top, to.bottom),
	)
}

impl Mark {
	//------------------------------------------------------------------------------
	/** 自由線の中心が全区間で同じ画素にある場合だけ真を返します。 */
	//------------------------------------------------------------------------------
	fn is_dot(&self) -> bool {
		matches!(self.shape, Shape::Stroke(..))
			&& self.rect.right - self.rect.left == 1
			&& self.rect.bottom - self.rect.top == 1
	}

	//------------------------------------------------------------------------------
	/** 原寸で直線と矢印の始点、終点を返します。ほかは左上、右上、左下、右下の順です。 */
	//------------------------------------------------------------------------------
	pub(super) fn grips(&self) -> Vec<Point> {
		// 単独の点には拡縮できる中心線がないため、実際の筆幅の外周を使う。
		match self.shape {
			Shape::Figure(Tool::Line | Tool::Arrow, end) => vec![self.at, end],
			_ if self.is_dot() => corners(self.frame()).to_vec(),
			_ => corners(self.rect).to_vec(),
		}
	}

	//------------------------------------------------------------------------------
	/** 元の注釈と画像 image を保ち、つまみ index を delta 画素動かした複製を返します。無効・不変時は None です。 */
	//------------------------------------------------------------------------------
	pub(super) fn resized(&self, index: usize, delta: Point, image: &Shot) -> Option<Self> {
		// 開始位置へ戻した場合は寸法や書式の内部表現も変えない。
		if index >= 4 || delta == (0, 0) || image.width <= 0 || image.height <= 0 {
			return None;
		}
		let mut next = self.clone();
		// どの隅も外向きに引くと正になるよう、縦横の移動量を揃える。
		let dx = f64::from(delta.0) * [-1.0, 1.0][index % 2];
		let dy = f64::from(delta.1) * [-1.0, 1.0][index / 2];
		// 点列や本文の情報を保ち、道具ごとに再描画に必要な要素だけを変更する。
		match &mut next.shape {
			Shape::Figure(Tool::Line | Tool::Arrow, end) => {
				// 線の操作位置は四隅ではなく二つの端点に限る。
				let grip = match index {
					0 => &mut next.at,
					1 => &mut *end,
					_ => return None,
				};
				let to = (
					grip.0.saturating_add(delta.0).clamp(0, image.width - 1),
					grip.1.saturating_add(delta.1).clamp(0, image.height - 1),
				);
				// 画像端で同じ点に留まる場合は再描画しない。
				if *grip == to {
					return None;
				}
				*grip = to;
				// 始点と終点の区別を残し、矢尻の向きを保つ。
				if next.at == *end {
					return None;
				}
				next.rect = bounds(next.at, *end);
			}
			Shape::Figure(_, end) => {
				next.rect = resized_rect(self.rect, index, delta, image, 2)?;
				next.at = (next.rect.left, next.rect.top);
				*end = (next.rect.right - 1, next.rect.bottom - 1);
			}
			Shape::Bubble { requested, .. } => {
				// 本文一文字と上下左右の最小余白を確保し、各先端は絶対位置のまま共有する。
				let minimum = bubble::line_height(points(self.style.width)) + 8;
				let r = resized_rect(self.rect, index, delta, image, minimum)?;
				next.at = (r.left, r.top);
				next.rect = r;
				*requested = Some((r.right - r.left, r.bottom - r.top));
			}
			Shape::Stroke(_, _) if self.is_dot() => {
				// ペンの中心画素を残して左右対称に太さを変える。
				let radius = f64::from(self.style.width / 2) + (dx + dy) / 2.0;
				next.style.width = 2 * radius.round().clamp(0.0, 4.0) as i32 + 1;
				// 筆幅の最小・最大値や丸めで変化しなければ記録しない。
				if next.style.width == self.style.width {
					return None;
				}
			}
			Shape::Stroke(_, path) => {
				let mut movement = delta;
				// 垂直な軌跡では横方向の移動を無視する。
				if self.rect.right - self.rect.left == 1 {
					movement.0 = 0;
				}
				// 水平な軌跡では縦方向の移動を無視する。
				if self.rect.bottom - self.rect.top == 1 {
					movement.1 = 0;
				}
				let rect = resized_rect(self.rect, index, movement, image, 2)?;
				next.rect = rect;
				next.at = scaled_point(self.at, self.rect, rect);
				*path = path
					.iter()
					.map(|&p| {
						let (x, y) = scaled_point(offset(self.at, p), self.rect, rect);
						(x - next.at.0, y - next.at.1)
					})
					.collect();
			}
			Shape::Number(_) => {
				// 中心を保ち、対角方向の移動分だけ半径を増減する。
				let old = render::radius(self.style);
				let radius = (f64::from(old) + (dx + dy) / 2.0).round().clamp(6.0, 96.0) as i32;
				// 同じ半径への丸めで履歴を増やさない。
				if radius == old {
					return None;
				}
				next.style.width = radius - 10;
				next.rect = bounds(
					offset(self.at, (-radius, -radius)),
					offset(self.at, (radius, radius)),
				);
			}
			Shape::Text(_, requested) => {
				// 対角線への射影で縦横共通の倍率を決め、文字を変形させずポイント数で拡縮する。
				let r = self.rect;
				let w = f64::from(r.right - r.left);
				let h = f64::from(r.bottom - r.top);
				let factor = 1.0 + (dx * w + dy * h) / (w * w + h * h);
				let old = points(self.style.width);
				let size = (f64::from(old) * factor).round().clamp(6.0, 128.0) as u8;
				// 同じポイント数なら標準の太さの選択状態も維持する。
				if size == old {
					return None;
				}
				next.style.width = text_width(size);
				// 文字の実寸は呼び出し側の描画で確定する。
				let scale = f64::from(size) / f64::from(old);
				// 手動で指定した枠は文字の倍率に合わせて伸縮し、画像寸法を上限にする。
				if let Some((w, h)) = requested {
					*w = ((f64::from(*w) * scale).round() as i32).clamp(1, image.width);
					*h = ((f64::from(*h) * scale).round() as i32).clamp(1, image.height);
				}
				// 左側を引くときは右端、上側を引くときは下端を基準に画像内へ起点を置く。
				if index.is_multiple_of(2) {
					next.at.0 = (r.right - (w * scale).round() as i32).clamp(0, r.right - 1);
				}
				// ポイント数を丸めた後の倍率で行頭を合わせる。
				if index < 2 {
					next.at.1 = (r.bottom - (h * scale).round() as i32).clamp(0, r.bottom - 1);
				}
			}
		}
		Some(next)
	}
}

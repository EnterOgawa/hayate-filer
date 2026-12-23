//------------------------------------------------------------------------------
/*!
 * - ファイル: transform.rs
 * - 概要: 画像の回転、拡大縮小、移動と用紙への配置を計算します。
 * - バージョン: 01.01.01
 * - 作成日: 2026/12/17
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

/// (width, height) の各辺が正である画像または出力先の寸法です。
type Dimensions = (i32, i32);

/// 一枚の画像に対する表示条件です。初期状態で全体が収まります。
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct View {
	/// UI が指定したプレビュー用の背景です。印刷では無効です。
	pub(super) dark: bool,
	/// 時計回りの回転を 90 度単位で表します。常に 0～3 です。
	turns: u8,
	/// 指定倍率。未指定なら元の大きさを上限に画面へ合わせます。
	scale: Option<f64>,
	/// 中央位置からドラッグした距離です。正なら右・下に動きます。
	offset: (i32, i32),
}

impl View {
	//------------------------------------------------------------------------------
	/** 右回転なら時計回り、左回転なら反時計回りに 90 度回し、表示位置を中央へ戻します。 */
	//------------------------------------------------------------------------------
	pub(super) fn rotate(&mut self, clockwise: bool) {
		// 左回転を右三回分とみなし四方向の範囲に保つ
		self.turns = (self.turns + if clockwise { 1 } else { 3 }) % 4;
		self.offset = (0, 0);
	}

	//------------------------------------------------------------------------------
	/** 回転後の幅と高さを返します。画像の解像度は変えません。 */
	//------------------------------------------------------------------------------
	fn oriented(self, (width, height): Dimensions) -> Dimensions {
		// 90 度と 270 度では長辺の向きが入れ替わる。
		if self.turns % 2 == 1 {
			(height, width)
		} else {
			(width, height)
		}
	}

	//------------------------------------------------------------------------------
	/** 縦横比を維持し、画像全体が出力先に収まる最大の倍率を返します。 */
	//------------------------------------------------------------------------------
	fn fit(self, source: Dimensions, area: Dimensions) -> f64 {
		let (width, height) = self.oriented(source);
		(f64::from(area.0) / f64::from(width)).min(f64::from(area.1) / f64::from(height))
	}

	//------------------------------------------------------------------------------
	/** 画面と画像の寸法から現在の表示倍率を取得します。1.0 が原寸です。 */
	//------------------------------------------------------------------------------
	fn factor(self, source: Dimensions, area: Dimensions) -> f64 {
		self.scale
			.unwrap_or_else(|| self.fit(source, area).min(1.0))
	}

	//------------------------------------------------------------------------------
	/** 倍率だけを原寸または自動に戻し、回転を保ったまま中央へ配置します。 */
	//------------------------------------------------------------------------------
	pub(super) fn reset(&mut self, actual_size: bool) {
		self.scale = actual_size.then_some(1.0);
		self.offset = (0, 0);
	}

	//------------------------------------------------------------------------------
	/** 画面中央の位置を保って一段階拡大・縮小し、極端な倍率を制限します。 */
	//------------------------------------------------------------------------------
	pub(super) fn zoom(&mut self, source: Dimensions, area: Dimensions, enlarge: bool) {
		const STEP: f64 = 1.25;
		let before = self.factor(source, area);
		// 縮小も段階の逆数で行い、同じ回数で元の表示に戻せるようにする。
		let next = if enlarge {
			before * STEP
		} else {
			before / STEP
		};
		let after = next.clamp(0.001, 32.0);
		let rescale = |distance| (f64::from(distance) * after / before).round() as i32;
		self.scale = Some(after);
		self.offset = (rescale(self.offset.0), rescale(self.offset.1));
		self.pan(source, area, (0, 0));
	}

	//------------------------------------------------------------------------------
	/** 画像がはみ出す軸だけ移動し、ドラッグで画像の端が表示枠の内側に入るのを防ぎます。 */
	//------------------------------------------------------------------------------
	pub(super) fn pan(&mut self, source: Dimensions, area: Dimensions, delta: (i32, i32)) {
		let (width, height) = self.oriented(source);
		let factor = self.factor(source, area);
		let bounded = |axis: i32, extent: i32, offset: i32, delta: i32| {
			let excess = ((f64::from(axis) * factor).round() as i32 - extent).max(0);
			offset
				.saturating_add(delta)
				.clamp(-(excess + 1) / 2, excess / 2)
		};
		self.offset = (
			bounded(width, area.0, self.offset.0, delta.0),
			bounded(height, area.1, self.offset.1, delta.1),
		);
	}

	//------------------------------------------------------------------------------
	/** 表示中の画像の元寸法、実際の拡大率、時計回りの角度を状態欄向けに返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn description(self, source: Dimensions, area: Dimensions) -> String {
		let percent = self.factor(source, area) * 100.0;
		let angle = u16::from(self.turns) * 90;
		format!(
			"{} × {} px    {percent:.1}%    {angle}°",
			source.0, source.1
		)
	}

	//------------------------------------------------------------------------------
	/** 印刷用には表示位置と倍率を取り除き、回転後の全体を印刷可能領域に収めます。 */
	//------------------------------------------------------------------------------
	pub(super) fn page(self, source: Dimensions, paper: Dimensions) -> Self {
		Self {
			turns: self.turns,
			dark: false,
			scale: Some(self.fit(source, paper)),
			offset: (0, 0),
		}
	}

	//------------------------------------------------------------------------------
	/** 表示と印刷で共用する、元画像の左上・右上・左下の出力先座標を順に返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn corners(self, source: Dimensions, area: Dimensions) -> [(i32, i32); 3] {
		let (width, height) = self.oriented(source);
		let factor = self.factor(source, area);
		// 画面より細い線状の画像でも最低 1 ピクセルを残す。
		let width = ((f64::from(width) * factor).round() as i32).max(1);
		let height = ((f64::from(height) * factor).round() as i32).max(1);
		let left = (area.0 - width) / 2 + self.offset.0;
		let top = (area.1 - height) / 2 + self.offset.1;
		let right = left + width;
		let bottom = top + height;
		// 3 頂点の順序で回転を表す。左右反転や不要な中間画像を作らない。
		match self.turns {
			1 => [(right, top), (right, bottom), (left, top)],
			2 => [(right, bottom), (left, bottom), (right, top)],
			3 => [(left, bottom), (left, top), (right, bottom)],
			_ => [(left, top), (right, top), (left, bottom)],
		}
	}
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: resample.rs
 * - 概要: 編集開始時にキャプチャ画像を指定した画素数へ変換します。
 * - バージョン: 01.00.01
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

use super::Shot;

// 画面取得と同じ 256 MiB までとし、極端に長い辺を描画や作業行へ渡さない。
const MAX_PIXELS: usize = 67_108_864;
const MAX_EDGE: usize = 32_767;

/// 一方向の拡縮に必要な画素数と、行・列の入れ替えに対応する間隔です。
struct Axis {
	/// 元画像のこの方向の画素数です。
	source: usize,
	/// 出力画像のこの方向の画素数です。
	target: usize,
	/// 元画像で隣の画素に進むときの増分（画素）です。
	read_step: usize,
	/// 出力画像で隣の画素に進むときの増分（画素）です。
	write_step: usize,
}

impl Axis {
	//------------------------------------------------------------------------------
	/** 方向ごとの整数重みの総和を返します。拡大では画素の中心を整数で表せる単位にします。 */
	//------------------------------------------------------------------------------
	fn total(&self) -> usize {
		// 縮小では出力一画素の幅、拡大では入力一画素の幅を集計する。
		if self.target <= self.source {
			self.source
		} else {
			2 * self.target
		}
	}

	//------------------------------------------------------------------------------
	/** 出力位置 at に寄与する元画素の番号と重みを返します。端の外側は最寄りの色を延長します。 */
	//------------------------------------------------------------------------------
	fn samples(&self, at: usize) -> impl Iterator<Item = (usize, u64)> {
		// 縮小は出力画素の全幅、拡大は中心の左右に半画素分ずつを重ねて二点補間する。
		let (start, unit) = if self.target <= self.source {
			(at * self.source, self.target)
		} else {
			let unit = 2 * self.target;
			let left = ((2 * at + 1) * self.source).saturating_sub(self.target);
			(left.min((self.source - 1) * unit), unit)
		};
		// 両辺とも最大 32,767 画素なので、各境界は 2 × 32,767² 以下で表せる。
		let end = start + self.total();
		(start / unit..end.div_ceil(unit)).map(move |i| {
			let overlap = end.min((i + 1) * unit) - start.max(i * unit);
			(i, overlap as u64)
		})
	}
}

//------------------------------------------------------------------------------
/** 各辺と総画素数が安全な範囲なら、符号なしの幅と高さを返します。確保は行いません。 */
//------------------------------------------------------------------------------
fn dimensions(width: i32, height: i32) -> Option<(usize, usize)> {
	let width = usize::try_from(width).ok()?;
	let height = usize::try_from(height).ok()?;
	// 乗算前に辺の範囲と積の上限を確認し、極端な縦横比の入力も制限する。
	if !(1..=MAX_EDGE).contains(&width)
		|| !(1..=MAX_EDGE).contains(&height)
		|| width > MAX_PIXELS / height
	{
		return None;
	}
	Some((width, height))
}

//------------------------------------------------------------------------------
/** 要素数 count の上限まで追加できる空の領域を確保します。確保失敗は編集側に返します。 */
//------------------------------------------------------------------------------
fn buffer<T>(count: usize) -> io::Result<Vec<T>> {
	let mut values = Vec::new();
	values
		.try_reserve_exact(count)
		.map_err(|_| io::ErrorKind::OutOfMemory)?;
	Ok(values)
}

//------------------------------------------------------------------------------
/**
 * 不透明な BGRA 画像 image を、指定した width × height 画素に拡縮して返します。
 * 縮小軸は面積平均、拡大軸は画素中心に基づく線形補間を使用します。両軸の計算後に一度だけ丸めます。
 * 画像や編集状態を変更せず、入出力の寸法不正、画素数不一致、確保失敗では部分画像を破棄します。
 * 描画ハンドルを使わず、呼び出し中だけ元画像を借用します。
 */
//------------------------------------------------------------------------------
pub(super) fn resize(image: &Shot, width: i32, height: i32) -> io::Result<Shot> {
	let (sw, sh) = dimensions(image.width, image.height).ok_or(io::ErrorKind::InvalidData)?;
	let (dw, dh) = dimensions(width, height).ok_or(io::ErrorKind::InvalidInput)?;
	// 画素が足りない場合も余分な場合も、別の行の内容を取り込まない。
	if image.pixels.len() != sw * sh * 4 {
		return Err(io::ErrorKind::InvalidData.into());
	}
	let mut pixels = buffer(dw * dh * 4)?;
	// 原寸の指定では画素をそのまま保持し、補間用の領域も確保しない。
	if (sw, sh) == (dw, dh) {
		pixels.extend_from_slice(&image.pixels);
		return Ok(Shot {
			width,
			height,
			pixels,
		});
	}

	let mut columns = Axis {
		source: sw,
		target: dw,
		read_step: 1,
		write_step: 1,
	};
	let mut rows = Axis {
		source: sh,
		target: dh,
		read_step: sw,
		write_step: dw,
	};
	// 縦に拡大し横に縮小する場合、列を作業行にして先に縮小し、中間画素数の膨張を防ぐ。
	if dw < sw && dh > sh {
		std::mem::swap(&mut columns, &mut rows);
	}
	// 縮小時は出力境界ごとに高々一つの元画素が分割され、拡大時は一列に二画素までを参照する。
	let mut weights = buffer((columns.source + columns.target).max(2 * columns.target))?;
	let mut ends = buffer(columns.target)?;
	// 各列の参照範囲と重みを一度だけ求め、すべての行で使い回す。
	for x in 0..columns.target {
		weights.extend(columns.samples(x));
		ends.push(weights.len());
	}
	let mut line = buffer(columns.source)?;
	line.resize(columns.source, [0u64; 3]);
	pixels.resize(dw * dh * 4, 0);
	let input = image.pixels.as_chunks::<4>().0;
	let output = pixels.as_chunks_mut::<4>().0;
	// 重みの積は最大 (2 × 32,767)² で、色成分を掛けた和も u64 に収まる。
	let divisor = rows.total() as u64 * columns.total() as u64;
	// 出力行ごとに元の複数行を一行へ集約し、画像全体の中間バッファを作らない。
	for y in 0..rows.target {
		line.fill([0; 3]);
		// 出力行に実際に重なる元の行だけを走査する。
		for (source_y, weight) in rows.samples(y) {
			let offset = source_y * rows.read_step;
			// 上から並ぶ BGRA の各色を、横方向の拡縮が終わるまで整数のまま保持する。
			for (x, sum) in line.iter_mut().enumerate() {
				let [blue, green, red, _] = input[offset + x * columns.read_step];
				sum[0] += u64::from(blue) * weight;
				sum[1] += u64::from(green) * weight;
				sum[2] += u64::from(red) * weight;
			}
		}
		// 横方向の重みを掛け合わせ、全画素を不透明な BGRA で書き出す。
		let mut start = 0;
		// 出力列ごとに対応する元画素の範囲を使い切って次の列へ進む。
		for (x, &end) in ends.iter().enumerate() {
			let mut sum = [divisor / 2; 3];
			// 非整数倍率でも端の画素の寄与を欠かさずに合計する。
			for &(source_x, weight) in &weights[start..end] {
				let [blue, green, red] = line[source_x];
				sum[0] += blue * weight;
				sum[1] += green * weight;
				sum[2] += red * weight;
			}
			start = end;
			// 正の重みで平均した色は丸めても元の成分範囲 0～255 に収まる。
			output[y * rows.write_step + x * columns.write_step] = [
				(sum[0] / divisor) as u8,
				(sum[1] / divisor) as u8,
				(sum[2] / divisor) as u8,
				255,
			];
		}
	}
	Ok(Shot {
		width,
		height,
		pixels,
	})
}

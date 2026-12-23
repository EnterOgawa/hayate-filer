//------------------------------------------------------------------------------
/*!
 * - ファイル: layout.rs
 * - 概要: ファイル一覧のペインを右領域内に配置し、境界の移動範囲を計算します。
 * - バージョン: 01.01.00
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

/// ペイン間の標準間隔（ピクセル）。
pub(super) const PANE_GAP_PX: i32 = 4;

// 基本画面で配置する最大面数。
const MAX_LAYOUT_PANES: usize = 3;

/// 一覧とタブを表示できる分割方向の最小寸法。狭い画面では縮小します。
pub(super) const MIN_PANE_SPAN: i32 = 80;

/// クライアント座標で領域を表します。
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) struct Rect {
	/// 左端の x 座標（ピクセル）。
	pub x: i32,
	/// 上端の y 座標（ピクセル）。
	pub y: i32,
	/// 領域の幅（ピクセル）。
	pub width: i32,
	/// 領域の高さ（ピクセル）。
	pub height: i32,
}

//------------------------------------------------------------------------------
/**
 * 右領域のペインを、指定された方向に順番に割り当てます。
 *
 * # Arguments
 *
 * - `area`: 分割する右領域。負の寸法は 0 とし、右端と下端は座標の上限までとします。
 * - `count`: 配置する面数（0～3）。
 * - `columns`: `true` は左から右、`false` は上から下です。
 * - `preferred`: 分割方向の各面の希望サイズ。比率として使い、`None` は均等配置です。
 *
 * # Returns
 *
 * 並び順にペインの領域を返します。0 面または上限超過の場合は空です。
 * ペイン間の幅は最大 4 ピクセルとし、狭い領域では各面の寸法を優先します。
 * 等分時の余りは先頭のペインから 1 ピクセルずつ割り当てます。
 * 分割方向の寸法が面数未満の場合、一部またはすべてのペインの寸法が 0 になります。
 *
 * # Notes
 *
 * 入力や共有状態を変更せず、任意のスレッドから呼び出せます。
 */
//------------------------------------------------------------------------------
pub(super) fn panes(
	area: Rect,
	count: usize,
	columns: bool,
	preferred: Option<[i32; MAX_LAYOUT_PANES]>,
) -> Vec<Rect> {
	// 範囲外の面数では配置を行わず、除算と寸法計算に使う面数を確定する。
	let count = match count {
		1..=MAX_LAYOUT_PANES => count as i32,
		_ => return Vec::new(),
	};
	let area = Rect {
		width: area.width.clamp(0, i32::MAX.saturating_sub(area.x)),
		height: area.height.clamp(0, i32::MAX.saturating_sub(area.y)),
		..area
	};

	// 配置方向の辺だけを分配し、直交する辺は各面で共有する。
	let span = if columns { area.width } else { area.height };
	let gap_count = count - 1;
	// 1 面なら領域全体を使用し、複数面なら各面に 1px を残せる間隔を優先する。
	let gap = if gap_count == 0 {
		0
	} else {
		PANE_GAP_PX.min((span - count).max(0) / gap_count)
	};
	let content_span = span - gap_count * gap;
	let pane_span = content_span / count;
	let remainder = content_span % count;
	let minimum = MIN_PANE_SPAN.min(pane_span);
	let weights = preferred
		.unwrap_or_default()
		.map(|size| i128::from(size.max(0)));
	let weight: i128 = weights[..count as usize].iter().sum();
	let mut cumulative = 0;
	let mut used = 0;

	(0..count)
		.map(|index| {
			let completed = index + 1;
			cumulative += weights[index as usize];
			// 移動済みの境界は比率を使い、初期配置では先頭から端数を配分する。
			let desired = if weight > 0 {
				((cumulative * i128::from(content_span) + weight / 2) / weight) as i32
			} else {
				completed * pane_span + completed.min(remainder)
			};
			let end = desired.clamp(used + minimum, content_span - (count - completed) * minimum);
			let offset = used + index * gap;
			let size = end - used;
			used = end;
			// 分割方向を変更しても、戻り値の順序は維持する。
			if columns {
				Rect {
					x: area.x + offset,
					width: size,
					..area
				}
			} else {
				Rect {
					y: area.y + offset,
					height: size,
					..area
				}
			}
		})
		.collect()
}

//------------------------------------------------------------------------------
/**
 * 表示中の境界を移動し、接する 2 面の寸法だけを変更します。
 *
 * # Arguments
 *
 * - `cells`: `panes` が返した現在のペイン配置。
 * - `columns`: 配置方向。`true` は左右、`false` は上下です。
 * - `boundary`: 境界より前にある面の番号。
 * - `delta`: 境界を移動するピクセル数。負なら左または上に移動します。
 *
 * # Returns
 *
 * 移動後の各面の寸法を返します。境界がない場合や最小寸法の制約で移動しない場合は `None` です。
 */
//------------------------------------------------------------------------------
pub(super) fn move_boundary(
	cells: &[Rect],
	columns: bool,
	boundary: usize,
	delta: i32,
) -> Option<[i32; MAX_LAYOUT_PANES]> {
	// 存在する 2 面の間だけを操作する。
	if boundary >= cells.len().saturating_sub(1) || cells.len() > MAX_LAYOUT_PANES {
		return None;
	}
	let mut sizes = [0; MAX_LAYOUT_PANES];
	// 操作方向の寸法だけを取り出し、隣接面以外に影響しないようにする。
	for (size, cell) in sizes.iter_mut().zip(cells) {
		// 左右配置では幅を操作対象とする。
		*size = if columns { cell.width } else { cell.height };
	}
	let minimum = MIN_PANE_SPAN.min(sizes.iter().sum::<i32>() / cells.len() as i32);
	let change = delta.clamp(minimum - sizes[boundary], sizes[boundary + 1] - minimum);
	// 位置が変わらなければ保存サイズと描画を更新しない。
	if change == 0 {
		return None;
	}
	sizes[boundary] += change;
	sizes[boundary + 1] -= change;
	Some(sizes)
}

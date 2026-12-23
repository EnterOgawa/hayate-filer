//------------------------------------------------------------------------------
/*!
 * - ファイル: changes.rs
 * - 概要: 対応するテキスト行から左右の文字差分を抽出します。
 * - バージョン: 01.00.00
 * - 作成日: 2026/12/18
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

use std::ops::Range;

// 1 行分の探索表は 2 MiB 分のセルまで。短い側は最大 1,023 文字なので共通部分列長は u16 に収まる。
const MAX_LINE_CELLS: usize = 1_048_576;
// 変更行が多数ある場合も表の計算量と追加の区間数を比較全体で制限する。
const MAX_REPORT_CELLS: usize = 16 * MAX_LINE_CELLS;
const MAX_EXTRA_RANGES: usize = 262_144;

/// 比較ワーカーが 1 回のテキスト比較に使う文字差分の作業領域です。
/// 入力行への参照は保持しません。一致行は差分なし、挿入と削除は片側を空範囲として扱います。
pub(super) struct CharacterDiff {
	/// 今後の行で計算できる探索表の合計セル数です。
	remaining_cells: usize,
	/// 各変更行の最初の 1 組を除いて、結果に追加できる左右の範囲の組数です。
	remaining_extra: usize,
	/// 左右の各文字位置から末尾までの最長共通部分列の長さです。
	lengths: Vec<u16>,
}

impl CharacterDiff {
	//------------------------------------------------------------------------------
	/** 新たな比較用に上限を初期化します。探索表は変更行が現れるまで確保しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn new() -> Self {
		Self {
			remaining_cells: MAX_REPORT_CELLS,
			remaining_extra: MAX_EXTRA_RANGES,
			lengths: Vec::new(),
		}
	}

	//------------------------------------------------------------------------------
	/** 左右の差分を行頭から UTF-16 単位で順に返します。上限超過時は両端の一致を除いた 1 組にまとめます。 */
	//------------------------------------------------------------------------------
	pub(super) fn ranges(&mut self, left: &str, right: &str) -> Vec<[Range<usize>; 2]> {
		// 長い行でも両端の一致には探索表を使わない。文字境界で切ってから表示位置に直す。
		let prefix = left
			.chars()
			.zip(right.chars())
			.take_while(|(a, b)| a == b)
			.map(|(ch, _)| ch.len_utf8())
			.sum::<usize>();
		let start = left[..prefix].encode_utf16().count();
		let left = &left[prefix..];
		let right = &right[prefix..];
		let suffix = left
			.chars()
			.rev()
			.zip(right.chars().rev())
			.take_while(|(a, b)| a == b)
			.map(|(ch, _)| ch.len_utf8())
			.sum::<usize>();
		let left = &left[..left.len() - suffix];
		let right = &right[..right.len() - suffix];
		// 一致した行に空範囲の印を出さない。
		if left.is_empty() && right.is_empty() {
			return Vec::new();
		}
		let single = || vec![[left, right].map(|line| start..start + line.encode_utf16().count())];
		// 片側だけの差分は必ず連続している。区間を増やせない場合も表を使わない。
		if left.is_empty() || right.is_empty() || self.remaining_extra == 0 {
			return single();
		}

		// 空の接尾辞用に縦横を 1 ずつ増やす。積の桁あふれは上限超過として扱う。
		let height = left.chars().count() + 1;
		let width = right.chars().count() + 1;
		let cells = height.saturating_mul(width);
		// 互いに 1 文字だけの置換や上限超過時は、文字配列も探索表も確保しない。
		if (height == 2 && width == 2) || cells > MAX_LINE_CELLS || cells > self.remaining_cells {
			return single();
		}
		self.remaining_cells -= cells;
		let left: Vec<_> = left.chars().collect();
		let right: Vec<_> = right.chars().collect();
		self.lengths.clear();
		self.lengths.resize(cells, 0);
		// 末尾側で確定した長さを使い、先頭から最長の共通部分列をたどれるようにする。
		for (i, a) in left.iter().enumerate().rev() {
			// 最終列の 0 を起点に、この文字と対応できる右の位置を末尾から調べる。
			for (j, b) in right.iter().enumerate().rev() {
				let at = i * width + j;
				// 同じ文字は両側で使い、異なれば片側を進めて多くの一致を残す。
				self.lengths[at] = if a == b {
					self.lengths[at + width + 1] + 1
				} else {
					self.lengths[at + width].max(self.lengths[at + 1])
				};
			}
		}
		let ranges = self.gaps(&left, &right, start);
		// 全体の上限を超えた行も途中で切らず、最後の差分まで含める。
		if ranges.len() > self.remaining_extra + 1 {
			return single();
		}
		self.remaining_extra -= ranges.len() - 1;
		ranges
	}

	//------------------------------------------------------------------------------
	/** 両端の一致を除いた左右の文字列をたどり、UTF-16 の `start` を起点に差分をまとめます。 */
	//------------------------------------------------------------------------------
	fn gaps(&self, left: &[char], right: &[char], start: usize) -> Vec<[Range<usize>; 2]> {
		let width = right.len() + 1;
		let (mut i, mut j) = (0, 0);
		let (mut left_pos, mut right_pos) = (start, start);
		let mut ranges = Vec::with_capacity(1);
		// 両側が末尾に達するまで、差分とその直後の一致文字を順に消費する。
		loop {
			let (begin_left, begin_right) = (left_pos, right_pos);
			// 次の一致または両側の末尾まで、片側ずつ文字全体の長さだけ進める。
			while left.get(i) != right.get(j) {
				let at = i * width + j;
				// 片側が尽きたら残った側を使い、同じ長さの共通部分列なら左を先に進める。
				if j == right.len()
					|| (i < left.len() && self.lengths[at + width] >= self.lengths[at + 1])
				{
					left_pos += left[i].len_utf16();
					i += 1;
				} else {
					right_pos += right[j].len_utf16();
					j += 1;
				}
			}
			// 一致文字同士の間には差分を追加しない。
			if begin_left != left_pos || begin_right != right_pos {
				ranges.push([begin_left..left_pos, begin_right..right_pos]);
			}
			// 不一致区間の後に共通文字がなければ両側とも末尾。
			let Some(common) = left.get(i) else {
				break;
			};
			left_pos += common.len_utf16();
			right_pos += common.len_utf16();
			i += 1;
			j += 1;
		}
		ranges
	}
}

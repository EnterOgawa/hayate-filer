//------------------------------------------------------------------------------
/*!
 * - ファイル: sort.rs
 * - 概要: 一覧の列と方向から、列挙結果を変更せず表示順を求めます。
 * - バージョン: 01.00.02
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

use std::cmp::Ordering;
use std::path::Path;

use crate::listing::Entry;

/// 一覧ごとの並べ替え条件です。初期状態は名前の昇順です。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Sort {
	/// 名前、サイズ、種類、更新日時の順で 0 から始まる列番号。
	pub column: usize,
	/// 主キーの値が判明している項目を降順にするときだけ真。
	pub descending: bool,
}

impl Sort {
	//------------------------------------------------------------------------------
	/** 同じ列のクリックで方向を反転し、別の列なら昇順で開始します。範囲外は無視します。 */
	//------------------------------------------------------------------------------
	pub(crate) fn click(&mut self, column: usize) {
		// 表示していない列の通知では並べ替え条件を変えない
		if column <= 3 {
			self.descending = self.column == column && !self.descending;
			self.column = column;
		}
	}

	//------------------------------------------------------------------------------
	/** entries を変更せず、表示行ごとに元の添字を返します。同名で同値なら入力順を保ちます。 */
	//------------------------------------------------------------------------------
	pub(crate) fn order(self, entries: &[Entry]) -> Vec<usize> {
		// 列挙時と同じ小文字変換を一項目につき一回だけ行う
		let names: Vec<_> = entries
			.iter()
			.map(|item| item.name.to_string_lossy().to_lowercase())
			.collect();
		// 種類順のときだけ小文字名から借用する。フォルダはピリオドがあっても同じ種類。
		let extensions = if self.column == 2 {
			names
				.iter()
				.zip(entries)
				.map(|(name, entry)| {
					Path::new(name)
						.extension()
						.filter(|ext| !entry.is_dir && !ext.is_empty())
				})
				.collect::<Vec<_>>()
		} else {
			Vec::new()
		};
		let mut order: Vec<_> = (0..entries.len()).collect();
		order.sort_by(|&i, &j| {
			let (left, right) = (&entries[i], &entries[j]);
			// フォルダ優先と同値時の名前昇順は固定し、指定列の比較だけ方向を変える
			right
				.is_dir
				.cmp(&left.is_dir)
				.then_with(|| match self.column {
					1 => self.compare(left.size, right.size),
					2 => self.compare(extensions[i], extensions[j]),
					3 => self.compare(left.modified, right.modified),
					_ => self.compare(Some(&names[i]), Some(&names[j])),
				})
				.then_with(|| names[i].cmp(&names[j]))
		});
		order
	}

	//------------------------------------------------------------------------------
	/** 二つの列値を指定方向で比較します。未取得の値は昇順でも降順でも末尾に置きます。 */
	//------------------------------------------------------------------------------
	fn compare<T: Ord>(self, left: Option<T>, right: Option<T>) -> Ordering {
		// 両方の値が取得済みのときだけ大小を比較する
		match (left, right) {
			(Some(a), Some(b)) if self.descending => b.cmp(&a),
			(Some(a), Some(b)) => a.cmp(&b),
			(a, b) => a.is_none().cmp(&b.is_none()),
		}
	}
}

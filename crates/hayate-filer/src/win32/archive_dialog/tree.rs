//------------------------------------------------------------------------------
/*!
 * - ファイル: tree.rs
 * - 概要: 書庫内の項目と仮想一覧の表示行を対応付け、フォルダの開閉状態を管理します。
 * - バージョン: 01.00.00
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

use super::super::archive::Member;
use std::collections::HashMap;

/// 元の書庫一覧の位置を固定番号とする一項目の表示情報です。
struct Node {
	/// 直上のフォルダの固定番号です。最上位には親がありません。
	parent: Option<usize>,
	/// 最上位を 0 とする階層の深さです。
	depth: usize,
	/// 子を持つフォルダだけが開閉状態を持ちます。
	expanded: Option<bool>,
	/// 同じ親の中に続く兄弟があるときは、枝線を下へ延ばします。
	has_next_sibling: bool,
	/// 現在の表示行です。閉じたフォルダの下にある項目は None です。
	row: Option<usize>,
}

/// 書庫の選択コピーに必要な元の名前と指紋を保持し、表示順だけを切り替えます。
#[derive(Default)]
pub(super) struct Tree {
	/// 読み取り時の順序のまま所有する全項目です。
	members: Vec<Member>,
	/// 各項目の固定番号で参照する表示情報です。
	nodes: Vec<Node>,
	/// 親の直後にその子孫を並べた、全展開時の固定番号列です。
	order: Vec<usize>,
	/// 仮想一覧が現在表示する行から固定番号への対応です。
	visible: Vec<usize>,
}

impl Tree {
	//--------------------------------------------------------------------------
	/** 検査済みの members を受け取り、暗黙の親を含む全階層を開いた状態にします。兄弟は入力順を維持します。 */
	//--------------------------------------------------------------------------
	pub(super) fn new(members: Vec<Member>) -> Self {
		// 名前は構築中だけ借り、項目の順序や書庫内の完全な相対名は変えない。
		let folders: HashMap<_, _> = members
			.iter()
			.enumerate()
			.filter(|(_, item)| item.directory)
			.map(|(index, item)| (item.name.as_str(), index))
			.collect();
		let mut nodes = Vec::with_capacity(members.len());
		let mut children = vec![Vec::new(); members.len()];
		let mut pending = Vec::new();
		// 離れて記録された同じ親の項目も、書庫内で出会った順にまとめる。
		for (index, item) in members.iter().enumerate() {
			let parent = item
				.name
				.rsplit_once('/')
				.and_then(|(name, _)| folders.get(name).copied());
			// 親がない項目は最上位に残し、表示用の架空のコピー対象は作らない。
			if let Some(parent) = parent {
				children[parent].push(index);
			} else {
				pending.push(index);
			}
			nodes.push(Node {
				parent,
				depth: 0,
				expanded: None,
				has_next_sibling: false,
				row: None,
			});
		}
		drop(folders);
		let mut order = Vec::with_capacity(members.len());
		pending.reverse();
		// 後入れ先出しのため子は逆順に積み、再帰を使わず親の直後に最初の子を置く。
		while let Some(index) = pending.pop() {
			let depth = nodes[index]
				.parent
				.map_or(0, |parent| nodes[parent].depth + 1);
			// 子を積む前に残る次の項目が同じ親なら兄弟であり、開閉による表示可否も一致する。
			let has_next_sibling = pending
				.last()
				.is_some_and(|&next| nodes[next].parent == nodes[index].parent);
			let node = &mut nodes[index];
			node.depth = depth;
			node.has_next_sibling = has_next_sibling;
			node.expanded = (!children[index].is_empty()).then_some(true);
			node.row = Some(order.len());
			order.push(index);
			pending.extend(children[index].iter().rev().copied());
		}
		Self {
			members,
			nodes,
			visible: order.clone(),
			order,
		}
	}

	//--------------------------------------------------------------------------
	/** 仮想一覧へ通知する可視行の総数を返します。 */
	//--------------------------------------------------------------------------
	pub(super) fn len(&self) -> usize {
		self.visible.len()
	}

	//--------------------------------------------------------------------------
	/** 表示行 row の元の項目を借用します。行が存在しなければ None です。 */
	//--------------------------------------------------------------------------
	pub(super) fn get(&self, row: usize) -> Option<&Member> {
		self.members.get(self.index(row)?)
	}

	//--------------------------------------------------------------------------
	/** 表示行 row の階層の深さを返します。最上位と範囲外では 0 です。 */
	//--------------------------------------------------------------------------
	pub(super) fn depth(&self, row: usize) -> usize {
		self.index(row).map_or(0, |index| self.nodes[index].depth)
	}

	//--------------------------------------------------------------------------
	/** 表示行 row の開閉状態を返します。子のない項目と範囲外では None です。 */
	//--------------------------------------------------------------------------
	pub(super) fn expanded(&self, row: usize) -> Option<bool> {
		self.nodes[self.index(row)?].expanded
	}

	//--------------------------------------------------------------------------
	/** 表示行 row の親の表示行を返します。最上位と範囲外では None です。 */
	//--------------------------------------------------------------------------
	pub(super) fn parent(&self, row: usize) -> Option<usize> {
		self.row(self.nodes[self.index(row)?].parent?)
	}

	//--------------------------------------------------------------------------
	/** 表示行 row の次に同じ親を持つ兄弟があれば真を返します。末尾と範囲外では偽です。 */
	//--------------------------------------------------------------------------
	pub(super) fn has_next_sibling(&self, row: usize) -> bool {
		self.index(row)
			.is_some_and(|index| self.nodes[index].has_next_sibling)
	}

	//--------------------------------------------------------------------------
	/** 表示行 row の枝を開閉したときだけ真を返します。非表示になる子孫の開閉状態を保持します。 */
	//--------------------------------------------------------------------------
	pub(super) fn toggle(&mut self, row: usize) -> bool {
		// 範囲外、ファイル、空のフォルダでは行の対応を変更しない。
		let Some(expanded) = self.expanded(row) else {
			return false;
		};
		self.nodes[self.visible[row]].expanded = Some(!expanded);
		self.visible.clear();
		// 全展開時の順序では親が先に現れるため、一回の走査で子孫の表示可否を決められる。
		for &index in &self.order {
			let hidden = self.nodes[index].parent.is_some_and(|parent| {
				let folder = &self.nodes[parent];
				folder.row.is_none() || folder.expanded == Some(false)
			});
			// 閉じた祖先の下では固定番号だけを保持し、別の可視項目の行を返さない。
			if hidden {
				self.nodes[index].row = None;
			} else {
				self.nodes[index].row = Some(self.visible.len());
				self.visible.push(index);
			}
		}
		true
	}

	//--------------------------------------------------------------------------
	/** 表示行 row の固定番号を返します。範囲外では None です。 */
	//--------------------------------------------------------------------------
	pub(super) fn index(&self, row: usize) -> Option<usize> {
		self.visible.get(row).copied()
	}

	//--------------------------------------------------------------------------
	/** 固定番号 index の現在の表示行を返します。非表示または範囲外では None です。 */
	//--------------------------------------------------------------------------
	pub(super) fn row(&self, index: usize) -> Option<usize> {
		self.nodes.get(index)?.row
	}
}

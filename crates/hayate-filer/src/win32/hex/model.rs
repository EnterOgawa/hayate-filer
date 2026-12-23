//------------------------------------------------------------------------------
/*!
 * - ファイル: model.rs
 * - 概要: 64ビットのアドレスと上書き編集、取り消しを管理します。
 * - バージョン: 01.01.01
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

use std::{collections::BTreeMap, sync::Arc};

/// アドレスをキーとし、読込時と編集後のバイトを対で保持します。
pub(super) type Changes = BTreeMap<u64, (u8, u8)>;

/// 編集中の一件を含む履歴の上限。繰り返し同じ位置を編集しても増え続けないようにします。
const LIMIT: usize = 1024 * 1024;

/// 16進入力の上下二桁をまとめた履歴です。
#[derive(Clone, Copy)]
struct Edit {
	/// ファイル内のバイト位置です。
	pos: u64,
	/// 最後に保存された値です。
	original: u8,
	/// 今回の入力直前の値です。
	before: u8,
	/// 入力済みの桁を反映した値です。
	after: u8,
	/// 下位桁まで入力して次の位置へ進んだかを示します。
	complete: bool,
}

/// 表示と独立した編集状態です。ファイル全体のサイズに比例したメモリを確保しません。
#[derive(Default)]
pub(super) struct Model {
	/// ファイルの論理バイト長。
	pub len: u64,
	/// 編集位置。空ファイルは 0 とします。
	pub cursor: u64,
	/// 先頭に表示する行の先頭バイト。
	pub top: u64,
	/// 次の入力が下位4ビットである場合に真。
	pub low: bool,
	/// 保存中だけワーカーも共有する差分。
	pub changes: Arc<Changes>,
	/// 保存以降の履歴。適用済みの範囲より後ろはやり直し対象です。
	history: Vec<Edit>,
	/// 適用済みの履歴件数です。
	applied: usize,
}

//------------------------------------------------------------------------------
/** 0x または接頭辞なしを16進、0d を10進として読みます。空欄、範囲外、符号、桁あふれは拒否します。 */
//------------------------------------------------------------------------------
pub(super) fn address(text: &str, len: u64) -> Option<u64> {
	let text = text.trim();
	// 十進指定の接頭辞がある場合は既定の十六進解釈を使わない。
	let (digits, base) = if let Some(s) = text.strip_prefix("0d") {
		(s, 10)
	} else {
		(
			text.strip_prefix("0x")
				.or_else(|| text.strip_prefix("0X"))
				.unwrap_or(text),
			16,
		)
	};
	let n = u64::from_str_radix(digits, base).ok()?;
	(!digits.starts_with('+') && n < len).then_some(n)
}

impl Model {
	//------------------------------------------------------------------------------
	/** 表示可能な行数 rows と列数 cols（ともに正）から先頭行の最大値を返します。 */
	//------------------------------------------------------------------------------
	pub fn last_top(&self, cols: u64, rows: u64) -> u64 {
		self.len.div_ceil(cols).saturating_sub(rows)
	}

	//------------------------------------------------------------------------------
	/** 移動先を実データ内に制限し、画面の外に出た場合だけ先頭行を移します。 */
	//------------------------------------------------------------------------------
	pub fn locate(&mut self, pos: u64, cols: u64, rows: u64) {
		self.cursor = pos.min(self.len.saturating_sub(1));
		let line = self.cursor / cols;
		let first = (self.top / cols).min(self.last_top(cols, rows));
		self.top = first.clamp((line + 1).saturating_sub(rows), line) * cols;
		self.low = false;
	}

	//------------------------------------------------------------------------------
	/** 現在位置へ16進一桁を上書きし、以降のやり直しを破棄します。履歴上限なら偽を返し状態を保ちます。 */
	//------------------------------------------------------------------------------
	pub fn digit(&mut self, original: u8, value: u8, cols: u64, rows: u64) -> bool {
		let pos = self.cursor;
		let now = self.changes.get(&pos).map_or(original, |p| p.1);
		// 履歴上限でも入力済みの上位桁に続く下位桁だけは確定できるようにする。
		if !self.low && self.applied >= LIMIT {
			return false;
		}
		self.history.truncate(self.applied);
		// 同じバイトの二桁目は直前の履歴にまとめる。
		if self.low {
			let next = (now & 0xf0) | value;
			let edit = &mut self.history[self.applied - 1];
			edit.after = next;
			edit.complete = true;
			// 二桁の入力で変更前と同じ値に戻った場合は履歴を取り除く。
			if edit.before == next {
				self.history.pop();
				self.applied -= 1;
			}
			self.update(pos, original, next);
			self.locate(pos + 1, cols, rows);
		} else {
			let next = (now & 0x0f) | (value << 4);
			self.history.push(Edit {
				pos,
				original,
				before: now,
				after: next,
				complete: false,
			});
			self.applied += 1;
			self.update(pos, original, next);
			self.low = true;
		}
		true
	}

	//------------------------------------------------------------------------------
	/** 元と同じ値になった位置を除き、変更箇所だけを保存対象にします。 */
	//------------------------------------------------------------------------------
	fn update(&mut self, pos: u64, original: u8, value: u8) {
		let changes = Arc::make_mut(&mut self.changes);
		// 元のバイトと一致した変更は保存対象から外す。
		if original == value {
			changes.remove(&pos);
		} else {
			changes.insert(pos, (original, value));
		}
	}

	//------------------------------------------------------------------------------
	/** 直前の一バイトをやり直せる状態で戻し同じ位置へ移動します。履歴がなければ何もしません。 */
	//------------------------------------------------------------------------------
	pub fn undo(&mut self, cols: u64, rows: u64) {
		// 先頭を越えて履歴を戻さない。
		if self.can_undo() {
			self.applied -= 1;
			let edit = self.history[self.applied];
			self.update(edit.pos, edit.original, edit.before);
			self.locate(edit.pos, cols, rows);
		}
	}

	//------------------------------------------------------------------------------
	/** 次の履歴を再適用し、入力直後の位置と桁を復元します。対象がなければ状態を保ちます。 */
	//------------------------------------------------------------------------------
	pub fn redo(&mut self, cols: u64, rows: u64) {
		// やり直せる履歴だけを適用して、新しい入力との境界を保つ。
		if let Some(&edit) = self.history.get(self.applied) {
			self.applied += 1;
			self.update(edit.pos, edit.original, edit.after);
			self.locate(edit.pos + u64::from(edit.complete), cols, rows);
			self.low = !edit.complete;
		}
	}

	//------------------------------------------------------------------------------
	/** 保存成功時だけ編集履歴をリセットします。 */
	//------------------------------------------------------------------------------
	pub fn saved(&mut self) {
		self.changes = Arc::default();
		self.history.clear();
		self.applied = 0;
		self.low = false;
	}

	//------------------------------------------------------------------------------
	/** 取り消せる入力がある場合だけ真を返します。 */
	//------------------------------------------------------------------------------
	pub fn can_undo(&self) -> bool {
		self.applied > 0
	}

	//------------------------------------------------------------------------------
	/** 取り消した入力を再適用できる場合だけ真を返します。 */
	//------------------------------------------------------------------------------
	pub fn can_redo(&self) -> bool {
		self.applied < self.history.len()
	}
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: pairs.rs
 * - 概要: 編集中の文書からカーソルに接する括弧と対応する括弧の位置を求めます。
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

use std::{io, ops::Range, sync::atomic::AtomicBool};

use super::super::model::{Buffer, Point, next, offset, width};
use super::{Document, check_stop};

// 半角の不等号はソース中の比較演算子や矢印と区別できないため含めない。
const PAIRS: &[(char, char)] = &[
	('(', ')'),
	('[', ']'),
	('{', '}'),
	('（', '）'),
	('［', '］'),
	('｛', '｝'),
	('＜', '＞'),
	('「', '」'),
	('『', '』'),
	('【', '】'),
	('〈', '〉'),
	('《', '》'),
	('〔', '〕'),
	('〖', '〗'),
	('〘', '〙'),
	('〚', '〛'),
	('｢', '｣'),
];

//------------------------------------------------------------------------------
/** 括弧 ch の相手と、ch が開き括弧かどうかを返します。対象外の文字は None です。 */
//------------------------------------------------------------------------------
fn bracket(ch: char) -> Option<(char, bool)> {
	// 英数字を含む通常の本文では対の表を調べない。
	if ch.is_alphanumeric() || ch.is_whitespace() {
		return None;
	}
	PAIRS.iter().find_map(|&(open, close)| match ch {
		c if c == open => Some((close, true)),
		c if c == close => Some((open, false)),
		_ => None,
	})
}

//------------------------------------------------------------------------------
/**
 * タブ幅 tab で line の col 桁目を占める括弧を優先し、なければ直前の括弧を調べます。
 * 括弧先頭の UTF-8 バイト位置、表示桁と開き括弧かどうかを返します。離れた括弧は選びません。
 */
//------------------------------------------------------------------------------
fn candidate(line: &str, col: usize, tab: usize) -> Option<(usize, usize, bool)> {
	let at = offset(line, col, tab);
	// 矩形選択では全角文字の後半にもカーソルが来るため、強調は文字の先頭に合わせる。
	if let Some((_, open)) = line[at..].chars().next().and_then(bracket) {
		return Some((at, width(&line[..at], tab), open));
	}
	let (previous, ch) = line[..at].char_indices().next_back()?;
	let (_, open) = bracket(ch)?;
	let start = width(&line[..previous], tab);
	// 行末の外やタブの途中を指しているときは、離れた文字へ戻らない。
	(next(start, ch, tab) == col).then_some((previous, start, open))
}

/// 一区間を文書順に調べた結果です。
enum Outcome {
	/// 対応する括弧の行と行内の UTF-8 バイト位置です。
	Found(usize, usize),
	/// 閉じ括弧に対応する開き括弧が調査区間より前にある可能性があります。
	Earlier,
	/// 字句の対象外、対応の矛盾、または終端までに相手がありません。
	Missing,
}

//------------------------------------------------------------------------------
/**
 * doc の rows を文書順に読み、行とバイト位置で指定した source の相手を返します。
 * current は起点の行の本文です。forward が真なら source の開き括弧から調べます。
 * 読込・領域確保の失敗や stop による中断では途中結果を破棄します。
 */
//------------------------------------------------------------------------------
fn scan(
	doc: &mut Document,
	stop: &AtomicBool,
	rows: Range<usize>,
	source: (usize, usize),
	current: &str,
	forward: bool,
) -> io::Result<Outcome> {
	let mut syntax = doc.syntax_at(rows.start, stop)?;
	let mut pending = Vec::new();
	// 行の本文は次の行へ持ち越さず、未対応の開き括弧だけを入れ子の順に記憶する。
	for row in rows {
		check_stop(stop)?;
		let loaded;
		// 起点の長い行を区間の拡張ごとに複製しない。
		let line = if row == source.0 {
			current
		} else {
			loaded = doc.line(row)?;
			&loaded
		};
		let plain = syntax.is_none().then_some(line);
		let code = syntax
			.iter_mut()
			.flat_map(|state| state.single_tokens(line));
		// 通常の文書では引用符も本文の一部とし、ソースではコード中の記号に限る。
		for (byte, ch) in plain.into_iter().flat_map(str::char_indices).chain(code) {
			let here = (row, byte);
			// 起点の行でも、字句解析後に探索方向と反対側の括弧を除く。
			if forward && here < source {
				continue;
			}
			// 起点がコメントやリテラルに含まれていた場合も別の閉じ括弧を代用しない。
			if !forward && here > source {
				return Ok(Outcome::Missing);
			}
			// 括弧以外の記号で入れ子の状態を変えない。
			let Some((mate, open)) = bracket(ch) else {
				continue;
			};
			// 対応する閉じ括弧の種類も保存し、異なる種類が交差した場合を区別する。
			if open {
				pending.try_reserve(1).map_err(io::Error::other)?;
				pending.push((mate, here));
				continue;
			}
			// 起点を片端に持つ正しい対を見つけた時点で走査を終える。
			match pending.pop() {
				Some((expected, start)) if expected == ch => {
					// 起点が開き括弧なら閉じた位置へ、閉じ括弧なら開いた位置へ移動できる。
					if start == source {
						return Ok(Outcome::Found(row, byte));
					}
					// 内側だけの対は外側の探索を続ける。
					if here == source {
						return Ok(Outcome::Found(start.0, start.1));
					}
				}
				None if here == source => return Ok(Outcome::Earlier),
				_ if forward || here == source => return Ok(Outcome::Missing),
				// 起点より前で対応が崩れた場合も、その後の完結した対は探索できる。
				_ => pending.clear(),
			}
		}
		// コードに現れなかった開き括弧のために後続行を読み進めない。
		if row == source.0 && pending.first().is_none_or(|&(_, start)| start != source) {
			return Ok(Outcome::Missing);
		}
	}
	Ok(Outcome::Missing)
}

//------------------------------------------------------------------------------
/**
 * 編集ワーカーで buffer のカーソル位置または直前の括弧と相手を、この順で行と表示桁にして返します。
 * rows は両端を探す 0 始まりの半開区間です。None では文書全体が対象です。
 * 未検出時は None、読込・領域確保の失敗や stop による中断はエラーです。
 * いずれの場合も本文、選択、カーソルを変更しません。
 */
//------------------------------------------------------------------------------
pub(super) fn find(
	buffer: &mut Buffer,
	stop: &AtomicBool,
	rows: Option<Range<usize>>,
) -> io::Result<Option<(Point, Point)>> {
	check_stop(stop)?;
	let (row, col) = buffer.pos;
	let doc = &mut buffer.doc;
	let visible_only = rows.is_some();
	let rows = rows.unwrap_or(0..doc.len());
	// スクロールでカーソル行が隠れた場合は、その行の読み出しも行わない。
	if !rows.contains(&row) {
		return Ok(None);
	}
	let line = doc.line(row)?;
	// 括弧に接していない場合は、字句状態の復元も他の行の読み出しも不要。
	let Some((byte, start, forward)) = candidate(&line, col, buffer.tab) else {
		return Ok(None);
	};
	// 開き括弧の探索はカーソル行までで十分。閉じ括弧の探索は表示領域または文書の末尾まで。
	let end = if forward {
		rows.end.min(doc.len())
	} else {
		row + 1
	};
	// 表示時は可視範囲の一度の走査で済ませ、文書全体の場合は近い行から探す。
	let mut first = if !forward && visible_only {
		rows.start
	} else {
		row
	};
	// 閉じ括弧から探すときも字句解析は文書順に行い、必要な場合だけ区間を倍に広げる。
	loop {
		// 未確定の区間は移動先に使わず、文書または表示範囲の先頭で打ち切る。
		match scan(doc, stop, first..end, (row, byte), &line, forward)? {
			Outcome::Earlier if first > rows.start => {
				first = first.saturating_sub(end - first).max(rows.start);
			}
			Outcome::Earlier | Outcome::Missing => return Ok(None),
			Outcome::Found(target, index) => {
				// 同じ行の対は手元の本文だけで表示桁に変換する。
				let text = if target == row {
					line
				} else {
					doc.line(target)?
				};
				let column = width(&text[..index], buffer.tab);
				check_stop(stop)?;
				return Ok(Some(((row, start), (target, column))));
			}
		}
	}
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: xml.rs
 * - 概要: XML のタグ、属性、宣言、コメントと CDATA を区別して表示用の範囲を返します。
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

use std::ops::Range;

use super::Tone;

/// 現在の範囲を終了する記号を判別するための状態です。
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Region {
	/// 要素の内容、または宣言同士の間です。
	#[default]
	Text,
	/// 開始タグ・終了タグ・空要素タグです。
	Tag,
	/// XML 宣言と処理命令です。
	Instruction,
	/// 文書型宣言とその内部の宣言です。
	Declaration,
	/// 終了記号を待っているコメントです。
	Comment,
	/// 本文色で表示する CDATA の内容です。
	Cdata,
}

/// 行頭の複製に必要な状態だけを保持します。文書の内容や参照は保持しません。
#[derive(Clone, Default)]
pub(super) struct Scanner {
	/// 引用符を閉じた後に再開する範囲も兼ねます。
	region: Region,
	/// 属性値や宣言内の値を囲んでいる単引用符または二重引用符です。
	quote: Option<char>,
	/// 文書型宣言の内部サブセットでは、中の個別宣言が閉じても右角括弧を待ちます。
	subset: bool,
}

impl Scanner {
	//------------------------------------------------------------------------------
	/** 改行を除く line を順に受け、色を付ける UTF-8 バイト範囲と種類を emit に通知します。 */
	//------------------------------------------------------------------------------
	pub(super) fn scan(&mut self, line: &str, mut emit: impl FnMut(Range<usize>, Tone)) {
		let mut at = 0;
		// 本文を含めて必ず一文字以上進め、行末では未完了の範囲だけを次行に持ち越す。
		while let Some(first) = line[at..].chars().next() {
			let rest = &line[at..];
			// 終端の決まった領域内にある引用符や山括弧で別の領域を開始しない。
			let (len, tone) = match self.region {
				Region::Comment => self.comment(rest, 0),
				Region::Cdata => {
					// 区切り記号を除き、タグと同じ表記でも本文色を保つ。
					let Some(end) = rest.find("]]>") else {
						return;
					};
					at += end;
					self.region = Region::Text;
					(3, Tone::XmlDelimiter)
				}
				Region::Text => {
					// 内部サブセットを閉じた後の空白や改行を越えて文書型宣言の終端を待つ。
					if self.subset && first == ']' {
						self.subset = false;
						self.region = Region::Declaration;
						(1, Tone::XmlDelimiter)
					// タグやコメントなどの開始記号を見つけたら種類ごとの解析に移る。
					} else if first == '<' {
						self.open(rest)
					} else {
						// 通常の本文は次の開始記号まで一括で読み飛ばす。
						at += if self.subset {
							rest.find(['<', ']'])
						} else {
							rest.find('<')
						}
						.unwrap_or(rest.len());
						continue;
					}
				}
				Region::Tag | Region::Instruction | Region::Declaration => {
					// 複数行の値では新しい行の先頭の空白も文字列に含める。
					if self.quote.is_none() && first.is_whitespace() {
						at += rest.len() - rest.trim_start().len();
						continue;
					}
					self.markup(rest, first)
				}
			};
			emit(at..at + len, tone);
			at += len;
		}
	}

	//------------------------------------------------------------------------------
	/** 山括弧から始まる rest の開始記号のバイト数と色を返し、対応する終端を待ちます。 */
	//------------------------------------------------------------------------------
	fn open(&mut self, rest: &str) -> (usize, Tone) {
		// コメントと CDATA は宣言の開始記号と共通する先頭二文字だけで判定しない。
		let (region, len) = match rest {
			s if s.starts_with("<!--") => return self.comment(rest, 4),
			s if s.starts_with("<![CDATA[") => (Region::Cdata, 9),
			s if s.starts_with("<!") => (Region::Declaration, 2),
			s if s.starts_with("<?") => (Region::Instruction, 2),
			s if s.starts_with("</") => (Region::Tag, 2),
			_ => (Region::Tag, 1),
		};
		self.region = region;
		(len, Tone::XmlDelimiter)
	}

	//------------------------------------------------------------------------------
	/** rest の開始記号 prefix バイトを除いて終端を探し、記号を含む長さとコメント色を返します。 */
	//------------------------------------------------------------------------------
	fn comment(&mut self, rest: &str, prefix: usize) -> (usize, Tone) {
		// 行内で閉じれば、同じ行の後続タグを再び解析できる。
		let Some(end) = rest[prefix..].find("-->") else {
			self.region = Region::Comment;
			return (rest.len(), Tone::Comment);
		};
		self.region = Region::Text;
		(prefix + end + 3, Tone::Comment)
	}

	//------------------------------------------------------------------------------
	/** タグまたは宣言内で、先頭が first の rest から次の字句のバイト数と色を返します。 */
	//------------------------------------------------------------------------------
	fn markup(&mut self, rest: &str, first: char) -> (usize, Tone) {
		// XML は開始時と同じ種類の引用符でのみ値を閉じる。改行直後は先頭も終端候補になる。
		if let Some(quote) = self
			.quote
			.or_else(|| matches!(first, '"' | '\'').then_some(first))
		{
			let start = usize::from(self.quote.is_none());
			let end = rest[start..].find(quote).map(|at| start + at + 1);
			// 処理命令の自由文中のアポストロフィで、命令の終端まで文字列に取り込まない。
			if self.region == Region::Instruction
				&& let Some(stop) = rest[..end.unwrap_or(rest.len())].find("?>")
			{
				self.quote = None;
				// 前の行からの継続中に行頭で閉じた場合は、空の文字列を通知しない。
				if stop == 0 {
					self.region = Region::Text;
					return (2, Tone::XmlDelimiter);
				}
				return (stop, Tone::String);
			}
			// 閉じていない値では区切りや名前を別の色にしない。
			let Some(end) = end else {
				self.quote = Some(quote);
				return (rest.len(), Tone::String);
			};
			self.quote = None;
			return (end, Tone::String);
		}
		// 処理命令内の単独の右山括弧と、タグ・宣言の終端を区別する。
		match (self.region, first) {
			(Region::Instruction, '?') if rest.starts_with("?>") => {
				self.region = Region::Text;
				(2, Tone::XmlDelimiter)
			}
			(Region::Tag, '/') if rest.starts_with("/>") => {
				self.region = Region::Text;
				(2, Tone::XmlDelimiter)
			}
			(Region::Tag | Region::Declaration, '>') => {
				self.region = Region::Text;
				(1, Tone::XmlDelimiter)
			}
			(Region::Declaration, '[') => {
				self.subset = true;
				self.region = Region::Text;
				(1, Tone::XmlDelimiter)
			}
			// 編集中の閉じていないタグの後ろに新しいタグがあれば解析を再開する。
			(Region::Tag, '<') => self.open(rest),
			_ if name_char(first) => {
				let len = rest.find(|ch| !name_char(ch)).unwrap_or(rest.len());
				(len, Tone::XmlName)
			}
			_ => (first.len_utf8(), Tone::XmlDelimiter),
		}
	}
}

//------------------------------------------------------------------------------
/** ch が名前空間の接頭辞や日本語を含む要素名・属性名の一部として表示できる場合に真を返します。 */
//------------------------------------------------------------------------------
fn name_char(ch: char) -> bool {
	ch.is_ascii_alphanumeric()
		|| matches!(ch, '_' | ':' | '-' | '.')
		|| !ch.is_ascii() && !ch.is_whitespace()
}

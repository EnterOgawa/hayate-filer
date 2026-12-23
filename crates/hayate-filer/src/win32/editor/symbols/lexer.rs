//------------------------------------------------------------------------------
/*!
 * - ファイル: lexer.rs
 * - 概要: コメント・文字列の表示範囲を識別し、宣言判定に使う語と記号を取り出します。
 * - バージョン: 01.01.00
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

use super::{Language, Tone};
use std::ops::Range;

/// 行末で閉じないコメントと文字列の状態です。
#[derive(Clone, Default)]
enum Region {
	/// 通常のソースです。
	#[default]
	Code,
	/// C 系の行継続で次行へ延びた行末コメントの種類です。
	ContinuedComment(Tone),
	/// ブロックコメントの深さと最外の種類です。Rust だけ入れ子の深さを追います。
	Comment(usize, Tone),
	/// 終端が引用符一つまたは三つの文字列・文字リテラルです。
	Quoted(&'static str),
	/// Rust と C++ の生文字列の終端記号です。
	Raw(String),
}

/// 一文書分の字句状態です。元の行への参照を保持しません。
#[derive(Clone, Default)]
pub(super) struct Lexer {
	/// 次の文字の扱いを決めます。
	region: Region,
	/// C 系の行継続を伴うプリプロセッサ指令です。
	directive: bool,
}

impl Lexer {
	//------------------------------------------------------------------------------
	/** language の規則で line の語と記号を順に借用します。次行の解析前に最後まで列挙します。 */
	//------------------------------------------------------------------------------
	pub(super) fn tokens<'a>(
		&mut self,
		language: Language,
		line: &'a str,
	) -> impl Iterator<Item = &'a str> {
		let mut rest = line;
		let skip = self.directive
			|| (matches!(language, Language::C | Language::Cpp)
				&& matches!(self.region, Region::Code)
				&& line.trim_start().starts_with('#'));
		self.directive = skip && line.ends_with('\\');
		// 指令中に始まったブロックコメントの終端も追跡する。
		std::iter::from_fn(move || self.next(language, &mut rest, line.len(), &mut |_, _| {}))
			.filter(move |_| !skip)
	}

	//------------------------------------------------------------------------------
	/** rest から次の語を借用し、行のバイト数 size を基にコメント・文字列を emit に通知します。行末は None です。 */
	//------------------------------------------------------------------------------
	pub(super) fn next<'a>(
		&mut self,
		language: Language,
		rest: &mut &'a str,
		size: usize,
		emit: &mut impl FnMut(Range<usize>, Tone),
	) -> Option<&'a str> {
		use Language::{C, Cpp, Java, Python, Rust};
		// 前行から続く領域は行頭から、途中で始まった領域は開始記号から色を付ける
		let mut start = 0;
		let mut paint = |start, end, tone| {
			// 複数行コメントや文字列が空行を通っても、空の範囲は作らない
			if start < end {
				emit(start..end, tone);
			}
		};
		// コメントと文字列を越え、コードまたは行末に到達するまで進める。
		loop {
			// 継続中の領域を先に処理し、文字列の中でコメントを開始しない。
			match &mut self.region {
				Region::ContinuedComment(tone) => {
					paint(start, size, *tone);
					// コメント内の引用符や記号は読み取らず、行末の継続だけを確認する。
					if !rest.ends_with('\\') {
						self.region = Region::Code;
					}
					return None;
				}
				Region::Comment(depth, tone) => {
					// Rust では終了記号より先に現れた開始記号も数える。
					let Some(at) = rest.find(['/', '*']) else {
						paint(start, size, *tone);
						return None;
					};
					*rest = &rest[at..];
					// 先頭の ASCII 記号を消費し、内側の開始記号は Rust でのみ有効にする。
					match rest.as_bytes() {
						[b'*', b'/', ..] => {
							*rest = &rest[2..];
							*depth -= 1;
							// 最外のコメントの後ろから宣言を再開する。
							if *depth == 0 {
								paint(start, size - rest.len(), *tone);
								self.region = Region::Code;
							}
						}
						[b'/', b'*', ..] if language == Rust => {
							*depth += 1;
							*rest = &rest[2..];
						}
						_ => *rest = &rest[1..],
					}
					continue;
				}
				Region::Raw(end) => {
					// 生文字列では開始時に決めた区切りが現れるまで引用符も本文に含める
					let Some((_, tail)) = rest.split_once(end.as_str()) else {
						paint(start, size, Tone::String);
						return None;
					};
					*rest = tail;
					paint(start, size - rest.len(), Tone::String);
					self.region = Region::Code;
					continue;
				}
				Region::Quoted(end) => {
					let mut escaped = false;
					// バックスラッシュで保護されていない終端だけを採用する。
					for (offset, ch) in rest.char_indices() {
						// 閉じた後の同じ行に宣言が続く場合も解析する。
						if !escaped && rest[offset..].starts_with(*end) {
							*rest = &rest[offset + end.len()..];
							// 一重引用符の文字や文字列は予約語の照合から外すだけにする
							if end.starts_with('"') {
								paint(start, size - rest.len(), Tone::String);
							}
							self.region = Region::Code;
							break;
						}
						escaped = !escaped && ch == '\\';
					}
					// 編集途中の閉じ忘れで後続の行を誤って消さない。
					if let Region::Quoted(end) = self.region {
						// 閉じる前の行も二重引用符の文字列として扱う
						if end.starts_with('"') {
							paint(start, size, Tone::String);
						}
						// 複数行を許す引用形式と行継続だけを持ち越す。
						if !escaped && end.len() == 1 && !(language == Rust && end == "\"") {
							self.region = Region::Code;
						}
						return None;
					}
					continue;
				}
				Region::Code => {}
			}

			let source = rest.trim_start();
			let first = source.chars().next()?;
			start = size - source.len();
			// 行末コメントと各言語のリテラルを分離してから識別子を切り出す。
			match first {
				'#' if language == Python => {
					paint(start, size, Tone::Comment);
					return None;
				}
				'/' if language != Python && source.starts_with("//") => {
					let tone = comment_tone(source);
					paint(start, size, tone);
					// C と C++ は行末コメントの判定より先に物理行を連結する。
					if matches!(language, C | Cpp) && source.ends_with('\\') {
						self.region = Region::ContinuedComment(tone);
					}
					return None;
				}
				'/' if language != Python && source.starts_with("/*") => {
					self.region = Region::Comment(1, comment_tone(source));
					*rest = &source[2..];
				}
				'\'' if language == Rust && is_lifetime(source) => {
					// ライフタイムの開始を文字リテラルと誤認しない。
					*rest = &source[1..];
				}
				'"' | '\'' => {
					// Python の docstring と Java のテキストブロックをまとめて扱う。
					let end = match first {
						'"' if matches!(language, Python | Java)
							&& source.starts_with("\"\"\"") =>
						{
							"\"\"\""
						}
						'\'' if language == Python && source.starts_with("'''") => "'''",
						'"' => "\"",
						_ => "'",
					};
					self.region = Region::Quoted(end);
					*rest = &source[end.len()..];
				}
				_ => {
					// 生文字列の接頭辞は識別子の一部として消費する前に判定する。
					if let Some((tail, end)) = raw_string(language, source) {
						self.region = Region::Raw(end);
						*rest = tail;
						continue;
					}
					let word = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '$');
					// 修飾名と Rust の raw identifier は分割で意味を変えない。
					let len = match first {
						':' if source.starts_with("::") => 2,
						'-' if source.starts_with("->") => 2,
						'r' if language == Rust && source.starts_with("r#") => source[2..]
							.find(|ch| !word(ch))
							.map_or(source.len(), |n| n + 2),
						ch if word(ch) => {
							let number = matches!(language, C | Cpp) && ch.is_ascii_digit();
							source
								.find(|c| !(word(c) || number && c == '\''))
								.unwrap_or(source.len())
						}
						_ => first.len_utf8(),
					};
					let (token, tail) = source.split_at(len);
					*rest = tail;
					return Some(token);
				}
			}
		}
	}
}

//------------------------------------------------------------------------------
/** 行・ブロックコメントの開始記号からドキュメント用の種類を判定し、他は通常のコメントとします。 */
//------------------------------------------------------------------------------
fn comment_tone(source: &str) -> Tone {
	// 開始記号の直後だけを調べ、コメント本文の記号では分類を変えない
	match source.as_bytes() {
		[b'/', b'/', b'/' | b'!', ..] | [b'/', b'*', b'*' | b'!', ..] => Tone::Documentation,
		_ => Tone::Comment,
	}
}

//------------------------------------------------------------------------------
/** 一重引用符で始まる source が Rust のライフタイムまたはラベルなら true を返します。 */
//------------------------------------------------------------------------------
fn is_lifetime(source: &str) -> bool {
	let mut tail = source[1..].chars();
	tail.next()
		.is_some_and(|ch| ch == '_' || ch.is_alphabetic())
		&& tail.next() != Some('\'')
}

//------------------------------------------------------------------------------
/**
 * language に合う生文字列が source の先頭にあれば、開始記号の後と終端記号を返します。
 * 言語ごとの区切り長を超える場合や通常の識別子なら None を返します。
 */
//------------------------------------------------------------------------------
fn raw_string(language: Language, source: &str) -> Option<(&str, String)> {
	// 生成して保持するのは終端記号だけに限る。
	match language {
		Language::Rust => {
			let tail = source
				.strip_prefix(['b', 'c'])
				.unwrap_or(source)
				.strip_prefix('r')?;
			let hashes = tail.bytes().take(255).take_while(|&ch| ch == b'#').count();
			let body = tail[hashes..].strip_prefix('"')?;
			Some((body, format!("\"{}", &tail[..hashes])))
		}
		Language::Cpp => {
			let tail = source
				.strip_prefix("u8")
				.or_else(|| source.strip_prefix(['u', 'U', 'L']))
				.unwrap_or(source)
				.strip_prefix("R\"")?;
			let len = tail.bytes().take(17).position(|ch| ch == b'(')?;
			let delimiter = &tail[..len];
			Some((&tail[len + 1..], format!("){delimiter}\"")))
		}
		Language::C | Language::Java | Language::Python | Language::Plain => None,
	}
}

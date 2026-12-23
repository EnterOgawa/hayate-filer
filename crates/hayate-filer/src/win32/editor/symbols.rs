//------------------------------------------------------------------------------
/*!
 * - ファイル: symbols.rs
 * - 概要: 文書を一行ずつ解析し、構文の色分け範囲、コード中の記号と宣言一覧の移動先を求めます。
 * - バージョン: 01.04.00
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

mod declaration;
mod lexer;
mod xml;

use std::{ops::Range, path::Path};

use super::keywords::{self, Dialect as Language};
use declaration::{Header, Kind};
use lexer::Lexer;

/// 表示色を選ぶための字句の種類です。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Tone {
	/// 対象言語の予約語です。
	Keyword,
	/// 通常の行コメントまたはブロックコメントです。
	Comment,
	/// ドキュメント用の記号から始まるコメントです。
	Documentation,
	/// 二重引用符の文字列リテラル、または XML の引用符付きの値です。
	String,
	/// XML の要素名・属性名と宣言内の名前です。
	XmlName,
	/// XML のタグ境界や等号などの区切り記号です。
	XmlDelimiter,
}

/// 一文書の色分け状態です。行頭で複製すると、その行から解析を再開できます。
#[derive(Clone)]
pub(super) struct Highlighter {
	/// 宣言一覧と共通の拡張子判定で決めた言語です。
	language: Language,
	/// 複数の行にまたがるコメント・文字列の状態です。
	lexer: Lexer,
	/// XML ではプログラムの宣言を検索せず、表示用の状態だけを持ち越します。
	xml: Option<xml::Scanner>,
}

impl Highlighter {
	//------------------------------------------------------------------------------
	/** path の拡張子から文書先頭の解析状態を作ります。ファイルにはアクセスしません。 */
	//------------------------------------------------------------------------------
	pub fn new(path: &Path) -> Self {
		Self {
			language: Language::from_path(path),
			lexer: Lexer::default(),
			xml: path
				.extension()
				.is_some_and(|ext| ext.eq_ignore_ascii_case("xml"))
				.then(xml::Scanner::default),
		}
	}

	//------------------------------------------------------------------------------
	/** 本文の色分けに対応する言語であれば真を返します。 */
	//------------------------------------------------------------------------------
	pub fn enabled(&self) -> bool {
		self.language != Language::Plain || self.xml.is_some()
	}

	//------------------------------------------------------------------------------
	/** line のコード中の字句と UTF-8 バイト位置を返します。XML は対象外です。次行に進む前に末尾まで列挙します。 */
	//------------------------------------------------------------------------------
	pub fn code_tokens<'a>(
		&'a mut self,
		line: &'a str,
	) -> impl Iterator<Item = (usize, &'a str)> + 'a {
		// XML のタグや本文をプログラムの識別子として検索しない。
		let mut rest = if self.xml.is_some() { "" } else { line };
		std::iter::from_fn(move || {
			// 引用符の種類によっては色を付けないため、表示色によらずコード部分だけを取り出す。
			let token = self
				.lexer
				.next(self.language, &mut rest, line.len(), &mut |_, _| {})?;
			Some((line.len() - rest.len() - token.len(), token))
		})
	}

	//------------------------------------------------------------------------------
	/** line の括弧探索用に一文字の字句と UTF-8 バイト位置を返します。次行に進む前に末尾まで列挙します。 */
	//------------------------------------------------------------------------------
	pub fn single_tokens<'a>(
		&'a mut self,
		line: &'a str,
	) -> impl Iterator<Item = (usize, char)> + 'a {
		// XML の括弧探索には通常のテキストと同じく本文全体を渡す。
		let text = self.xml.is_some().then_some(line);
		let code = self.code_tokens(line).filter_map(|(at, token)| {
			let ch = token.chars().next()?;
			(ch.len_utf8() == token.len()).then_some((at, ch))
		});
		text.into_iter().flat_map(str::char_indices).chain(code)
	}

	//------------------------------------------------------------------------------
	/** 改行を除く line を文書順に受け、UTF-8 のバイト範囲と種類を左から順に emit へ通知します。 */
	//------------------------------------------------------------------------------
	pub fn scan(&mut self, line: &str, mut emit: impl FnMut(Range<usize>, Tone)) {
		// XML の本文にはソース用のコメントや予約語の規則を適用しない。
		if let Some(xml) = &mut self.xml {
			xml.scan(line, emit);
			return;
		}
		// 非対応の文書は本文を走査しない
		if !self.enabled() {
			return;
		}
		let mut rest = line;
		// コメントと文字列の通知は字句解析側で行い、コードに現れる語だけを末尾まで照合する
		while let Some(token) = self
			.lexer
			.next(self.language, &mut rest, line.len(), &mut emit)
		{
			// 語の末尾を未処理部分から逆算し、行頭の日本語や空白も元のバイト数に含める
			if keywords::contains(self.language, token) {
				let end = line.len() - rest.len();
				emit(end - token.len()..end, Tone::Keyword);
			}
		}
	}
}

/// 一つの文書の先頭から順に使う一覧作成用の解析器です。
pub(super) struct Parser {
	/// 開始時のパスから選んだ言語です。
	language: Language,
	/// 行をまたぐコメントなどを管理します。
	lexer: Lexer,
	/// コメントと文字列以外の語から宣言位置を決めます。
	outline: Outline,
}

impl Parser {
	//------------------------------------------------------------------------------
	/** path の拡張子で解析器を作ります。ファイルを開かず、非対応なら一覧を空にします。 */
	//------------------------------------------------------------------------------
	pub fn new(path: &Path) -> Self {
		Self {
			language: Language::from_path(path),
			lexer: Lexer::default(),
			outline: Outline::default(),
		}
	}

	//------------------------------------------------------------------------------
	/** 文書順に 0 始まりの行番号 row と改行を除いた line を受け取り、参照を残さず解析します。 */
	//------------------------------------------------------------------------------
	pub fn push(&mut self, row: usize, line: &str) {
		// 通常のテキストでは字句解析自体を行わない。
		if self.language == Language::Plain {
			return;
		}
		let line = line.trim_start_matches('\u{feff}');
		let tokens = self.lexer.tokens(self.language, line);
		// Python では行頭の空白も構文の一部として渡す。
		if self.language == Language::Python {
			self.outline.python(row, line, tokens);
		} else {
			// 同じ行に並ぶ複数の宣言も出現順を保つ。
			for token in tokens {
				self.outline.braces(self.language, row, token);
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 解析器を消費し、確定した宣言名の 0 始まりの行番号と修飾名を文書順に返します。 */
	//------------------------------------------------------------------------------
	pub fn finish(self) -> Vec<(usize, String)> {
		self.outline.entries
	}
}

/// 入れ子から出るときの復元位置です。親の名前全体の複製は保持しません。
struct Scope {
	/// 開き波かっこの手前の深さ、または Python の宣言開始桁です。
	level: usize,
	/// 親の修飾名が終わる UTF-8 バイト位置です。
	restore: usize,
	/// C 系と Java で直下のメソッド宣言を受理できるかを示します。
	members: bool,
}

/// 構文上の現在位置と確定済みの一覧です。
#[derive(Default)]
struct Outline {
	/// 引数や型引数を省いた未確定の宣言部分です。
	header: Header,
	/// 波かっこの深さ、または Python の論理行の開始桁です。
	level: usize,
	/// 引数など宣言として解釈しないかっこの深さです。
	group: usize,
	/// Python で前の物理行の続きを読み取るときに立てます。
	continued: bool,
	/// 名前のある外側の宣言を浅い順に記録します。
	scopes: Vec<Scope>,
	/// 現在の親の修飾名です。
	prefix: String,
	/// 表示と移動に必要な行番号と修飾名だけを所有します。
	entries: Vec<(usize, String)>,
}

impl Outline {
	//------------------------------------------------------------------------------
	/** Python の行 row の line から字下げを取り、tokens の最外のコロンで宣言を確定します。 */
	//------------------------------------------------------------------------------
	fn python<'a>(&mut self, row: usize, line: &str, tokens: impl Iterator<Item = &'a str>) {
		let mut words = tokens.peekable();
		// 空行とコメント行はインデントを持たない。
		if words.peek().is_none() {
			return;
		}
		// 継続行では、宣言の開始時に決めた字下げを維持する。
		if !self.continued {
			// Python の字下げ規則のタブ幅 8 はエディターの表示設定から独立させる。
			self.level = line
				.chars()
				.take_while(|ch| ch.is_whitespace())
				.fold(0, |column, ch| match ch {
					'\t' => column + (8 - column % 8),
					'\x0c' => 0,
					_ => column + 1,
				});
			self.leave();
		}

		let mut slash = false;
		// 引数の型注釈、辞書、スライス中のコロンは宣言の終端にしない。
		for word in words {
			slash = word == "\\";
			match word {
				"(" | "[" | "{" => {
					// クラスと関数の区別に使う引数リストの位置だけを残す。
					if self.group == 0 && word == "(" {
						self.header.push(row, "()");
					}
					self.group += 1;
				}
				")" | "]" | "}" => self.group = self.group.saturating_sub(1),
				":" if self.group == 0 => self.commit(Language::Python, true),
				_ if self.group == 0 && !slash => self.header.push(row, word),
				_ => {}
			}
		}
		self.continued = self.group > 0 || slash;
		// 未完の宣言が次の独立した行に混ざらないようにする。
		if !self.continued {
			self.header.clear();
		}
	}

	//------------------------------------------------------------------------------
	/** language の行 row にある token を処理し、ブロックを閉じたら親の修飾名を戻します。 */
	//------------------------------------------------------------------------------
	fn braces(&mut self, language: Language, row: usize, token: &str) {
		// 引数や属性内の区切り記号で外側の宣言を分割しない。
		match token {
			"(" | "[" => {
				// 後段へ渡すのは外側のかっこの種類と位置だけにする。
				if self.group == 0 {
					let marker = match token {
						"(" => "()",
						_ => "[]",
					};
					self.header.push(row, marker);
				}
				self.group += 1;
			}
			")" | "]" => self.group = self.group.saturating_sub(1),
			"{" if self.group > 0 => self.group += 1,
			"}" if self.group > 0 => self.group -= 1,
			_ if self.group > 0 => {}
			// C++ のメンバー初期化子の波かっこはコンストラクター本体より前に現れる。
			"{" if language == Language::Cpp && self.header.is_initializer() => {
				self.header.push(row, "()");
				self.group = 1;
			}
			"{" => {
				self.commit(language, true);
				self.level += 1;
			}
			"}" => {
				self.header.clear();
				self.level = self.level.saturating_sub(1);
				self.leave();
			}
			";" => self.commit(language, false),
			_ => self.header.push(row, token),
		}
	}

	//------------------------------------------------------------------------------
	/** language の宣言候補を消費し、識別した名前を記録します。body が真なら親として残します。 */
	//------------------------------------------------------------------------------
	fn commit(&mut self, language: Language, body: bool) {
		let separator = match language {
			Language::Java | Language::Python => ".",
			Language::C | Language::Cpp | Language::Rust | Language::Plain => "::",
		};
		let members = self.level == 0
			|| self
				.scopes
				.last()
				.is_some_and(|scope| scope.members && scope.level + 1 == self.level);
		let parent = self.prefix.rsplit(separator).next().filter(|_| members);
		let declaration = self.header.parse(language, body, parent);
		self.header.clear();
		// 構文が未完成の場合と宣言以外の文では現在の所属を維持する。
		let Some((row, kind, name)) = declaration else {
			return;
		};
		let restore = self.prefix.len();
		// 名前空間のない extern ブロックでは親の修飾名を維持する。
		if !self.prefix.is_empty() && !name.is_empty() {
			self.prefix.push_str(separator);
		}
		self.prefix.push_str(&name);
		// 名前空間や impl は所属を示すためにだけ使い、型名を重複させない。
		if kind != Kind::Container {
			self.entries.push((row, self.prefix.clone()));
		}
		// 前方宣言や抽象メソッドには本体がないので直ちに親を復元する。
		if body {
			self.scopes.push(Scope {
				level: self.level,
				restore,
				members: kind != Kind::Function,
			});
		} else {
			self.prefix.truncate(restore);
		}
	}

	//------------------------------------------------------------------------------
	/** 現在の深さまたは字下げを抜けた宣言を取り除き、外側の修飾名へ戻します。 */
	//------------------------------------------------------------------------------
	fn leave(&mut self) {
		// 一度の字下げ変更で複数の入れ子を抜ける場合がある。
		while let Some(scope) = self.scopes.last()
			&& scope.level >= self.level
		{
			self.prefix.truncate(scope.restore);
			self.scopes.pop();
		}
	}
}

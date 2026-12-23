//------------------------------------------------------------------------------
/*!
 * - ファイル: declaration.rs
 * - 概要: 引数を省いた宣言の語列から移動先の名前と所属を判定します。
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

use super::Language;

// 区切りのない入力でも宣言候補の保持量を一定にする。引数と型引数の中身は含まない。
const HEADER_BYTES: usize = 8192;

/// 一覧に含める名前と所属の扱いです。
#[derive(PartialEq, Eq)]
pub(super) enum Kind {
	/// 関数、コンストラクター、メソッドです。
	Function,
	/// クラス、構造体、インターフェースなどです。
	Type,
	/// 名前空間や実装ブロックです。子の修飾名にだけ使います。
	Container,
}

/// 物理行をまたぐ宣言候補です。語ごとのヒープ確保を避けるため格納領域を再利用します。
#[derive(Default)]
pub(super) struct Header {
	/// 空白で区切った語と記号です。
	text: String,
	/// 各語の元の行番号です。
	rows: Vec<usize>,
	/// 型引数を読み飛ばす深さです。
	angles: usize,
	/// C++ の演算子名では不等号を型引数と解釈しません。
	operator: bool,
}

impl Header {
	//------------------------------------------------------------------------------
	/** 宣言の判定結果にかかわらず前の語列と未完の型引数の状態を破棄します。 */
	//------------------------------------------------------------------------------
	pub(super) fn clear(&mut self) {
		self.text.clear();
		self.rows.clear();
		self.angles = 0;
		self.operator = false;
	}

	//------------------------------------------------------------------------------
	/** C++ のコンストラクターの初期化リストでメンバー名に続く位置なら真を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn is_initializer(&self) -> bool {
		// かっこを伴う属性に続く継承指定と、コンストラクターの初期化リストを区別する。
		let Some((head, tail)) = self.text.split_once(" : ") else {
			return false;
		};
		head.contains("()")
			&& tail
				.split_ascii_whitespace()
				.next_back()
				.is_some_and(identifier)
			&& function_name(&head.split_ascii_whitespace().collect::<Vec<_>>()).is_some()
	}

	//------------------------------------------------------------------------------
	/** 行 row の token を型引数の外で記録します。長すぎる式では先頭の語だけを保持します。 */
	//------------------------------------------------------------------------------
	pub(super) fn push(&mut self, row: usize, token: &str) {
		// 型引数が複数段あっても、外側にある識別子の並びだけを取り出す。
		match token {
			"<" if !self.operator => {
				self.angles += 1;
				return;
			}
			">" if self.angles > 0 => {
				self.angles -= 1;
				return;
			}
			_ if self.angles > 0 => return,
			"operator" => self.operator = true,
			":" if matches!(self.text.as_str(), "public " | "private " | "protected ") => {
				self.clear();
				return;
			}
			_ => {}
		}
		// UTF-8 の語の途中で切らず、先頭部分だけを残す。
		if token.len() < HEADER_BYTES - self.text.len() {
			self.text.push_str(token);
			self.text.push(' ');
			self.rows.push(row);
		}
	}

	//------------------------------------------------------------------------------
	/** language、本文の有無 body、親名 parent から宣言の行・種類・名前か対象外の None を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn parse(
		&self,
		language: Language,
		body: bool,
		parent: Option<&str>,
	) -> Option<(usize, Kind, String)> {
		// 大半の実行文には構文判定用の配列を確保しない。
		let possible = match language {
			Language::C | Language::Cpp | Language::Java => {
				body || parent.is_some() && self.text.contains("()")
			}
			Language::Rust => self.text.split_ascii_whitespace().any(rust_keyword),
			Language::Python => {
				self.text.starts_with("def ")
					|| self.text.starts_with("class ")
					|| self.text.starts_with("async def ")
			}
			Language::Plain => false,
		};
		// コメントだけの行や空ブロックに候補はない。
		if !possible || self.rows.is_empty() {
			return None;
		}
		let words: Vec<_> = self.text.split_ascii_whitespace().collect();
		// 名前の語の位置を元の物理行へ戻す。
		let (index, kind, name) = match language {
			Language::Python => python(&words),
			Language::Rust => rust(&words),
			Language::C | Language::Cpp | Language::Java => {
				c_family(language, &words, body, parent)
			}
			Language::Plain => None,
		}?;
		Some((*self.rows.get(index)?, kind, name))
	}
}

//------------------------------------------------------------------------------
/** 字句分割済みの word が識別子で開始し、数字や記号だけの語でない場合に真を返します。 */
//------------------------------------------------------------------------------
fn identifier(word: &str) -> bool {
	word.chars()
		.next()
		.is_some_and(|ch| ch == '_' || ch == '$' || ch.is_alphabetic())
}

//------------------------------------------------------------------------------
/** words の index が有効な識別子なら、位置・kind・所有する名前を返します。 */
//------------------------------------------------------------------------------
fn named(words: &[&str], index: usize, kind: Kind) -> Option<(usize, Kind, String)> {
	let name = *words.get(index)?;
	identifier(name).then(|| (index, kind, name.to_owned()))
}

//------------------------------------------------------------------------------
/** Python の宣言 words の名前を取り出します。async だけの文や呼び出しは除外します。 */
//------------------------------------------------------------------------------
fn python(words: &[&str]) -> Option<(usize, Kind, String)> {
	// 型引数は読み飛ばしてあるため、名前の直後に引数リストが続く。
	match words {
		["class", _] | ["class", _, "()"] => named(words, 1, Kind::Type),
		["def", _, "()", ..] => named(words, 1, Kind::Function),
		["async", "def", _, "()", ..] => named(words, 2, Kind::Function),
		_ => None,
	}
}

//------------------------------------------------------------------------------
/** Rust の宣言または所属を導くキーワードなら真を返します。 */
//------------------------------------------------------------------------------
fn rust_keyword(word: &str) -> bool {
	matches!(
		word,
		"fn" | "struct" | "trait" | "enum" | "union" | "impl" | "mod"
	)
}

//------------------------------------------------------------------------------
/**
 * Rust の宣言 words から名前を取り出します。impl ではトレイト名より実装先を優先し、
 * 戻り値の impl Trait や関数ポインター型を独立した宣言として扱いません。
 */
//------------------------------------------------------------------------------
fn rust(words: &[&str]) -> Option<(usize, Kind, String)> {
	let key = words.iter().position(|word| rust_keyword(word))?;
	// 宣言の種類に応じ、移動先と修飾だけに使う名前を分ける。
	match words[key] {
		"fn" if words.get(key + 2) == Some(&"()") => named(words, key + 1, Kind::Function),
		"fn" => None,
		"mod" => named(words, key + 1, Kind::Container),
		"impl" => {
			// where 節の型境界は実装対象の一部に含めない。
			let end = words
				.iter()
				.position(|&word| word == "where")
				.unwrap_or(words.len());
			let target = words.get(key + 1..end)?;
			let start = target
				.iter()
				.position(|&word| word == "for")
				.map_or(0, |i| i + 1);
			let index = target[start..].iter().rposition(|word| identifier(word))?;
			named(words, key + 1 + start + index, Kind::Container)
		}
		_ => named(words, key + 1, Kind::Type),
	}
}

//------------------------------------------------------------------------------
/**
 * C・C++ または Java の宣言 words を判定します。body のない型の前方宣言を除外し、
 * parent がない関数内部では局所クラスなどの型定義だけを拾います。
 * 戻り値の先頭は名前を記した語の位置で、対象外は None です。
 */
//------------------------------------------------------------------------------
fn c_family(
	language: Language,
	words: &[&str],
	body: bool,
	parent: Option<&str>,
) -> Option<(usize, Kind, String)> {
	// 名前空間とリンケージ指定では直下の関数も受け付ける。
	if body && language == Language::Cpp {
		// 入れ子を一度に指定する名前空間も親の表示に含める。
		if let Some(index) = words.iter().position(|&word| word == "namespace") {
			return Some((index, Kind::Container, words[index + 1..].concat()));
		}
		// 文字列部分は字句解析で読み飛ばしている。
		if words == ["extern"] {
			return Some((0, Kind::Container, String::new()));
		}
	}
	// Java の無名クラス生成式をコンストラクター宣言として表示しない。
	if body && language == Language::Java && words.contains(&"new") && words.contains(&"()") {
		return Some((0, Kind::Container, String::new()));
	}
	// 型の本体があるときだけ、変数宣言の型や関数の戻り値との区別を行う。
	if body
		&& let Some(index) = words.iter().position(|&word| match language {
			Language::Java => matches!(word, "class" | "enum" | "interface" | "record"),
			_ => matches!(word, "class" | "enum" | "struct" | "union"),
		}) {
		let mut name = index + 1;
		// C++ の enum class と enum struct の二語をまとめる。
		if words[index] == "enum" && matches!(words.get(name), Some(&"class" | &"struct")) {
			name += 1;
		}
		// 名前の前のレイアウト指定や DLL の公開指定を飛ばす。
		loop {
			match words.get(name..)? {
				["[]", ..] => name += 1,
				["alignas" | "__declspec" | "__attribute__", "()", ..] => name += 2,
				_ => break,
			}
		}
		// C の構造体を返す関数や変数の初期化を型本体と区別する。
		if language == Language::Java
			|| matches!(words.get(name + 1..), Some([] | [":" | "final", ..]))
		{
			return named(words, name, Kind::Type);
		}
	}
	let parent = parent?;
	let (index, end) = function_name(words)?;
	let mut start = index;
	// デストラクター名の波形記号も識別に必要となる。
	if start > 0 && words[start - 1] == "~" {
		start -= 1;
	}
	// クラス外で定義された C++ メソッドでは型修飾を残す。
	while start >= 2 && words[start - 1] == "::" && identifier(words[start - 2]) {
		start -= 2;
	}
	// 戻り値の型がないコンストラクターは同名の親またはクラス修飾で識別する。
	if start == 0 && index == 0 && words[index] != parent && words[index] != "operator" {
		return None;
	}
	// フィールドの初期化式、関数型の typedef、Java のラムダ式を除外する。
	if words[..start]
		.iter()
		.any(|word| matches!(*word, "=" | "new" | "return" | "typedef" | "->"))
	{
		return None;
	}
	let mut name = words[start..end].concat();
	// 型変換演算子は型名との間に区切りを残す。
	if words[index] == "operator" && words.get(index + 1).is_some_and(|word| identifier(word)) {
		let offset = words[start..=index].iter().map(|word| word.len()).sum();
		name.insert(offset, ' ');
	}
	Some((index, Kind::Function, name))
}

//------------------------------------------------------------------------------
/**
 * C 系と Java の words から関数名の語の範囲を半開区間で返します。
 * 注釈、制御構文、型指定に続くかっこは引数リストの候補から除外します。
 */
//------------------------------------------------------------------------------
fn function_name(words: &[&str]) -> Option<(usize, usize)> {
	// 初期化リストや noexcept 式が後続するので、最初の有効な引数リストで止める。
	for (index, &word) in words.iter().enumerate() {
		// 演算子名自体に含まれる丸かっこと仮引数の丸かっこを区別する。
		if word == "operator" {
			let offset = index + 2;
			let params = words
				.get(offset..)?
				.iter()
				.position(|&token| token == "()")?;
			return Some((index, offset + params));
		}
		// 注釈に続くかっこや関数ポインターの宣言に並ぶ二組のかっこを除外する。
		if !identifier(word)
			|| words.get(index + 1) != Some(&"()")
			|| words.get(index + 2) == Some(&"()")
			|| (index > 0 && matches!(words[index - 1], "@" | "."))
		{
			continue;
		}
		// 制御文、型名、コンパイラ属性のかっこを関数名と混同しない。
		if matches!(
			word,
			"if" | "for"
				| "while"
				| "switch"
				| "catch"
				| "try"
				| "return"
				| "sizeof"
				| "alignof"
				| "alignas"
				| "decltype"
				| "noexcept"
				| "static_assert"
				| "assert"
				| "__attribute__"
				| "__declspec"
				| "int"
				| "char"
				| "void"
				| "long"
				| "short"
				| "float"
				| "double"
				| "bool"
		) {
			continue;
		}
		return Some((index, index + 1));
	}
	None
}

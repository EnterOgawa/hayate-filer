//------------------------------------------------------------------------------
/*!
 * - ファイル: keywords.rs
 * - 概要: 拡張子と予約語の規則を言語ごとに管理します。
 * - バージョン: 01.00.01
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

use std::path::Path;

/// 宣言一覧と本文表示で共有する対象言語です。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Dialect {
	/// C ソースです。
	C,
	/// C++ ソースと C/C++ 共通ヘッダーです。
	Cpp,
	/// Java です。
	Java,
	/// Python です。
	Python,
	/// Rust です。
	Rust,
	/// 構文による着色を行わない文書です。
	Plain,
}

impl Dialect {
	//------------------------------------------------------------------------------
	/** ファイルを開かずに拡張子を判定します。C と C++ で曖昧なヘッダーは C++ とします。 */
	//------------------------------------------------------------------------------
	pub(super) fn from_path(path: &Path) -> Self {
		let ext = path
			.extension()
			.and_then(|s| s.to_str())
			.unwrap_or_default();
		// 大文字の C は小文字にそろえる前に C++ と判定する。
		if ext == "C" {
			return Self::Cpp;
		}
		match ext.to_ascii_lowercase().as_str() {
			"c" => Self::C,
			"cc" | "cpp" | "cxx" | "c++" | "h" | "hh" | "hpp" | "hxx" | "h++" | "inl" | "ipp"
			| "ixx" => Self::Cpp,
			"java" => Self::Java,
			"py" | "pyi" | "pyw" => Self::Python,
			"rs" => Self::Rust,
			_ => Self::Plain,
		}
	}
}

//------------------------------------------------------------------------------
/** 語全体を大文字小文字も含めて照合します。真偽値や一部の文脈依存語も同じ色にします。 */
//------------------------------------------------------------------------------
pub(super) fn contains(dialect: Dialect, word: &str) -> bool {
	match dialect {
		Dialect::C => matches!(
			word,
			"_Alignas"
				| "_Alignof"
				| "_Atomic"
				| "_BitInt"
				| "_Bool"
				| "_Complex"
				| "_Decimal128"
				| "_Decimal32"
				| "_Decimal64"
				| "_Generic"
				| "_Imaginary"
				| "_Noreturn"
				| "_Static_assert"
				| "_Thread_local"
				| "alignas"
				| "alignof"
				| "auto"
				| "bool"
				| "break"
				| "case"
				| "char"
				| "const"
				| "constexpr"
				| "continue"
				| "default"
				| "do"
				| "double"
				| "else"
				| "enum"
				| "extern"
				| "false"
				| "float"
				| "for"
				| "goto"
				| "if"
				| "inline"
				| "int"
				| "long"
				| "nullptr"
				| "register"
				| "restrict"
				| "return"
				| "short"
				| "signed"
				| "sizeof"
				| "static"
				| "static_assert"
				| "struct"
				| "switch"
				| "thread_local"
				| "true"
				| "typedef"
				| "typeof"
				| "typeof_unqual"
				| "union"
				| "unsigned"
				| "void"
				| "volatile"
				| "while"
		),
		Dialect::Cpp => matches!(
			word,
			"alignas"
				| "alignof"
				| "and"
				| "and_eq"
				| "asm"
				| "auto"
				| "bitand"
				| "bitor"
				| "bool"
				| "break"
				| "case"
				| "catch"
				| "char"
				| "char16_t"
				| "char32_t"
				| "char8_t"
				| "class"
				| "co_await"
				| "co_return"
				| "co_yield"
				| "compl"
				| "concept"
				| "const"
				| "const_cast"
				| "consteval"
				| "constexpr"
				| "constinit"
				| "continue"
				| "decltype"
				| "default"
				| "delete"
				| "do"
				| "double"
				| "dynamic_cast"
				| "else"
				| "enum"
				| "explicit"
				| "export"
				| "extern"
				| "false"
				| "final"
				| "float"
				| "for"
				| "friend"
				| "goto"
				| "if"
				| "import"
				| "inline"
				| "int"
				| "long"
				| "module"
				| "mutable"
				| "namespace"
				| "new"
				| "noexcept"
				| "not"
				| "not_eq"
				| "nullptr"
				| "operator"
				| "or"
				| "or_eq"
				| "override"
				| "private"
				| "protected"
				| "public"
				| "register"
				| "reinterpret_cast"
				| "requires"
				| "return"
				| "short"
				| "signed"
				| "sizeof"
				| "static"
				| "static_assert"
				| "static_cast"
				| "struct"
				| "switch"
				| "template"
				| "this"
				| "thread_local"
				| "throw"
				| "true"
				| "try"
				| "typedef"
				| "typeid"
				| "typename"
				| "union"
				| "unsigned"
				| "using"
				| "virtual"
				| "void"
				| "volatile"
				| "wchar_t"
				| "while"
				| "xor"
				| "xor_eq"
		),
		Dialect::Java => matches!(
			word,
			"_" | "abstract"
				| "assert"
				| "boolean"
				| "break"
				| "byte"
				| "case"
				| "catch"
				| "char"
				| "class"
				| "const"
				| "continue"
				| "default"
				| "do"
				| "double"
				| "else"
				| "enum"
				| "extends"
				| "false"
				| "final"
				| "finally"
				| "float"
				| "for"
				| "goto"
				| "if"
				| "implements"
				| "import"
				| "instanceof"
				| "int"
				| "interface"
				| "long"
				| "native"
				| "new"
				| "null"
				| "package"
				| "permits"
				| "private"
				| "protected"
				| "public"
				| "record"
				| "return"
				| "sealed"
				| "short"
				| "static"
				| "strictfp"
				| "super"
				| "switch"
				| "synchronized"
				| "this"
				| "throw"
				| "throws"
				| "transient"
				| "true"
				| "try"
				| "var"
				| "void"
				| "volatile"
				| "while"
				| "yield"
		),
		Dialect::Python => matches!(
			word,
			"False"
				| "None"
				| "True"
				| "and"
				| "as"
				| "assert"
				| "async"
				| "await"
				| "break"
				| "case"
				| "class"
				| "continue"
				| "def"
				| "del"
				| "elif"
				| "else"
				| "except"
				| "finally"
				| "for"
				| "from"
				| "global"
				| "if"
				| "import"
				| "in"
				| "is"
				| "lambda"
				| "match"
				| "nonlocal"
				| "not"
				| "or"
				| "pass"
				| "raise"
				| "return"
				| "try"
				| "while"
				| "with"
				| "yield"
		),
		Dialect::Rust => matches!(
			word,
			"Self"
				| "abstract"
				| "as"
				| "async"
				| "await"
				| "become"
				| "box"
				| "break"
				| "const"
				| "continue"
				| "crate"
				| "do"
				| "dyn"
				| "else"
				| "enum"
				| "extern"
				| "false"
				| "final"
				| "fn"
				| "for"
				| "gen"
				| "if"
				| "impl"
				| "in"
				| "let"
				| "loop"
				| "macro"
				| "match"
				| "mod"
				| "move"
				| "mut"
				| "override"
				| "priv"
				| "pub"
				| "ref"
				| "return"
				| "self"
				| "static"
				| "struct"
				| "super"
				| "trait"
				| "true"
				| "try"
				| "type"
				| "typeof"
				| "unsafe"
				| "unsized"
				| "use"
				| "virtual"
				| "where"
				| "while"
				| "yield"
		),
		Dialect::Plain => false,
	}
}

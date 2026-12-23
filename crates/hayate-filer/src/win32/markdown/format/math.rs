//------------------------------------------------------------------------------
/*!
 * - ファイル: math.rs
 * - 概要: Markdown の数式から表示可能な LaTeX の部分集合を解析します。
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

// 一つの式の UTF-8 バイト数、再帰の深さと解析する要素数の上限
const MAX_BYTES: usize = 4096;
const MAX_DEPTH: usize = 16;
const MAX_TERMS: usize = 512;

/// 数式の描画に必要な配置と文字だけを保持します。入力の参照を残しません。
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Expr {
	/// 隣接する文字をまとめた表示用文字列です。
	Text(String),
	/// ベースラインをそろえて左から順に並べる式です。
	Row(Vec<Expr>),
	/// 分子、分母の順に保持する分数です。
	Fraction(Box<Expr>, Box<Expr>),
	/// 同じ基底に付ける上下の添字です。
	Script {
		/// 添字を付ける文字または部分式です。
		base: Box<Expr>,
		/// 下付き文字です。未指定なら空き領域を取りません。
		sub: Option<Box<Expr>>,
		/// 上付き文字です。未指定なら空き領域を取りません。
		sup: Option<Box<Expr>>,
	},
	/// 平方根の根号で覆う式です。
	Root(Box<Expr>),
}

/// 直前の要素と現在の要素の間に空白を挿入するための分類です。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
	/// 行頭または明示された空白です。
	Space,
	/// 開き括弧と符号です。
	Prefix,
	/// 閉じ括弧です。
	Close,
	/// 両側に空白を置く演算子です。
	Binary,
	/// 直後に空白を置く読点です。
	Comma,
	/// 関数名や総和記号です。
	Function,
	/// 後続の文字との間隔を取る分数です。
	Fraction,
	/// 通常の変数、数値や部分式です。
	Value,
}

/// 一つの数式の解析中だけ保持する未消費の入力と残りの要素数です。
struct Parser<'a> {
	/// 常に UTF-8 の文字境界から始まる残りの入力です。
	rest: &'a str,
	/// グループ、引数、添字も含めて解析できる残りの要素数です。
	remaining: usize,
}

//------------------------------------------------------------------------------
/**
 * 区切り記号を取り除いた数式を表示用の式に変換します。
 *
 * # Arguments
 *
 * - `source`: Markdown パーサーが取り出した数式です。呼出し中だけ借用します。
 *
 * # Returns
 *
 * 式を最後まで解釈した場合だけ結果を返します。未対応の命令、不正な構文、空の式、
 * 容量・深さ・要素数の上限超過では途中の結果を破棄し、原文表示用に `None` を返します。
 *
 * # Thread Safety
 *
 * 共有状態を持たず、命令の実行や外部ファイルの読み取りは行いません。
 */
//------------------------------------------------------------------------------
pub(super) fn parse(source: &str) -> Option<Expr> {
	// 読み込み済みの本文から式ごとの処理量を制限し、制御文字を描画先へ渡さない
	if source.len() > MAX_BYTES || source.chars().any(|c| c.is_control() && !c.is_whitespace()) {
		return None;
	}
	Parser {
		rest: source,
		remaining: MAX_TERMS,
	}
	.row(0, "")
}

impl<'a> Parser<'a> {
	//------------------------------------------------------------------------------
	/** 空白を読み飛ばし、一文字または一つの命令を借用して返します。末尾では空文字を返します。 */
	//------------------------------------------------------------------------------
	fn token(&mut self) -> &'a str {
		let input = self.rest.trim_start();
		let mut chars = input.chars();
		// 制御綴は英字列全体、エスケープ記号はバックスラッシュに続く一文字を含める
		self.rest = match (chars.next(), chars.as_str()) {
			(Some('\\'), command) if command.starts_with(|c: char| c.is_ascii_alphabetic()) => {
				command.trim_start_matches(|c: char| c.is_ascii_alphabetic())
			}
			(Some('\\'), _) => {
				chars.next();
				chars.as_str()
			}
			_ => chars.as_str(),
		};
		&input[..input.len() - self.rest.len()]
	}

	//------------------------------------------------------------------------------
	/** 対応する終端まで各要素と添字を並べます。空の式や閉じ忘れでは全体を破棄します。 */
	//------------------------------------------------------------------------------
	fn row(&mut self, depth: usize, end: &str) -> Option<Expr> {
		let mut parts = Vec::new();
		let mut previous = Kind::Space;
		// 終端は外側では入力末尾、グループ内では閉じ括弧または右区切り命令
		loop {
			let token = self.token();
			// 異なる終端は通常要素としても受理せず、不完全な式を表示しない
			if token == end {
				break;
			}
			let base = self.atom(depth, token)?;
			let current = classify(&base, previous);
			let part = self.scripts(depth, base)?;
			// 原文の字下げや改行に依存せず、演算子と関数の前後を読みやすくする
			if spaced(previous, current) {
				append(&mut parts, Expr::Text(" ".into()));
			}
			append(&mut parts, part);
			previous = current;
		}
		// 単一要素だけのグループは余分な階層を残さない
		match parts.len() {
			0 => None,
			1 => parts.pop(),
			_ => Some(Expr::Row(parts)),
		}
	}

	//------------------------------------------------------------------------------
	/** 一文字、命令または波括弧で囲まれた式を一つの引数にします。欠落時は失敗します。 */
	//------------------------------------------------------------------------------
	fn argument(&mut self, depth: usize) -> Option<Box<Expr>> {
		let token = self.token();
		self.atom(depth + 1, token).map(Box::new)
	}

	//------------------------------------------------------------------------------
	/** 基底に続く添字を順序によらず取り込みます。同じ位置の重複や空の指定は拒否します。 */
	//------------------------------------------------------------------------------
	fn scripts(&mut self, depth: usize, base: Expr) -> Option<Expr> {
		let mut sub = None;
		let mut sup = None;
		// 上下どちらの記号も続かなくなるまで、対応する引数を一つずつ消費する
		loop {
			self.rest = self.rest.trim_start();
			// 重複した記号を残すと次の基底の読み取りで拒否される
			match self.rest.as_bytes().first() {
				Some(b'_') if sub.is_none() => {
					self.rest = &self.rest[1..];
					sub = Some(self.argument(depth)?);
				}
				Some(b'^') if sup.is_none() => {
					self.rest = &self.rest[1..];
					sup = Some(self.argument(depth)?);
				}
				_ => break,
			}
		}
		// 添字のない通常要素には描画用の追加領域を要求しない
		if sub.is_none() && sup.is_none() {
			return Some(base);
		}
		Some(Expr::Script {
			base: Box::new(base),
			sub,
			sup,
		})
	}

	//------------------------------------------------------------------------------
	/** 一要素を表示形式へ変換します。上限超過、未知の命令や不正な終端では失敗します。 */
	//------------------------------------------------------------------------------
	fn atom(&mut self, depth: usize, token: &str) -> Option<Expr> {
		// 括弧を省略した命令の連鎖でも、引数の読み取りが無制限に再帰しないようにする
		if depth > MAX_DEPTH {
			return None;
		}
		self.remaining = self.remaining.checked_sub(1)?;
		// 対応する引数の個数と配置が確定している命令だけを展開する
		match token {
			"" | "}" | "^" | "_" | "&" | "#" | "%" | "$" | "~" => None,
			"{" => self.row(depth + 1, "}"),
			r"\frac" | r"\dfrac" | r"\tfrac" => {
				Some(Expr::Fraction(self.argument(depth)?, self.argument(depth)?))
			}
			// 平方根以外の次数を黙って被開平数に含めない
			r"\sqrt" if self.rest.trim_start().starts_with('[') => None,
			r"\sqrt" => Some(Expr::Root(self.argument(depth)?)),
			r"\left" => {
				let open = delimiter(self.token(), true)?;
				let content = self.row(depth + 1, r"\right")?;
				let close = delimiter(self.token(), false)?;
				Some(Expr::Row(vec![
					Expr::Text(open.into()),
					content,
					Expr::Text(close.into()),
				]))
			}
			r"\text" | r"\mathrm" | r"\operatorname" => {
				let text = self.rest.trim_start().strip_prefix('{')?;
				let (label, rest) = text.split_once('}')?;
				// 一重の文字列だけ受理し、未知の命令や入れ子を文字として誤表示しない
				if label.trim().is_empty()
					|| label.contains(['{', '\\', '$', '%', '&', '#', '^', '_'])
				{
					return None;
				}
				self.rest = rest;
				Some(Expr::Text(
					label.split_whitespace().collect::<Vec<_>>().join(" "),
				))
			}
			"-" => Some(Expr::Text("−".into())),
			"'" => Some(Expr::Text("′".into())),
			_ => {
				// 通常の一文字と許可した命令の置換結果だけを表示文字にする
				let text = match token.strip_prefix('\\') {
					Some(name) => symbol(name)?,
					None => token,
				};
				Some(Expr::Text(text.into()))
			}
		}
	}
}

//------------------------------------------------------------------------------
/** 左右の区切り命令の直後にある括弧を表示文字へ変換します。未対応の区切りは拒否します。 */
//------------------------------------------------------------------------------
fn delimiter(token: &str, left: bool) -> Option<&str> {
	// 縦棒と非表示の区切りは左右どちらでも使える
	match (left, token) {
		(true, "(" | "[") | (false, ")" | "]") | (_, "|") => Some(token),
		(true, r"\{") => Some("{"),
		(false, r"\}") => Some("}"),
		(true, r"\langle") => Some("⟨"),
		(false, r"\rangle") => Some("⟩"),
		(_, r"\vert") => Some("|"),
		(_, r"\|" | r"\Vert") => Some("‖"),
		(_, ".") => Some(""),
		_ => None,
	}
}

//------------------------------------------------------------------------------
/** 添字を確定した後の文字列を隣の文字列へ連結し、描画時の計測回数を抑えます。 */
//------------------------------------------------------------------------------
fn append(parts: &mut Vec<Expr>, part: Expr) {
	// 分数や添字の境界を保ち、連続した表示文字だけをまとめる
	match (parts.last_mut(), part) {
		(Some(Expr::Text(left)), Expr::Text(right)) => left.push_str(&right),
		(_, part) => parts.push(part),
	}
}

//------------------------------------------------------------------------------
/** 要素と直前の種類を調べ、単項の符号と二項演算子、関数名などを区別します。 */
//------------------------------------------------------------------------------
fn classify(base: &Expr, previous: Kind) -> Kind {
	// 添字を付ける前の文字列を対象にし、負の指数では符号と値の間を空けない
	match base {
		Expr::Fraction(..) => Kind::Fraction,
		Expr::Text(text) => match text.as_str() {
			"(" | "[" | "{" | "⟨" => Kind::Prefix,
			")" | "]" | "}" | "⟩" => Kind::Close,
			"," | ";" => Kind::Comma,
			"+" | "−" | "±" | "∓"
				if !matches!(previous, Kind::Value | Kind::Fraction | Kind::Close) =>
			{
				Kind::Prefix
			}
			"+" | "−" | "=" | ">" | "<" | "≤" | "≥" | "≠" | "≈" | "±" | "∓" | "×" | "÷" | "⋅"
			| "∼" | "≡" | "∝" | "∈" | "∉" | "→" | "←" | "↔" | "⇒" | "⇔" => Kind::Binary,
			"∫" | "∑" | "∏" => Kind::Function,
			name if function(name) => Kind::Function,
			gap if gap.trim().is_empty() => Kind::Space,
			_ => Kind::Value,
		},
		_ => Kind::Value,
	}
}

//------------------------------------------------------------------------------
/** 連続する要素の間に標準の空白を入れる場合に true を返します。 */
//------------------------------------------------------------------------------
fn spaced(left: Kind, right: Kind) -> bool {
	use Kind::{Binary, Close, Comma, Fraction, Function, Prefix, Space, Value};

	// 括弧と明示的な空白を優先し、関数名と開き括弧は離さない
	match (left, right) {
		(Space | Prefix, _) | (_, Space | Comma | Close) | (Function, Prefix) => false,
		(Binary | Comma | Function, _) | (_, Binary | Function) | (Fraction, Value) => true,
		_ => false,
	}
}

//------------------------------------------------------------------------------
/** 書式命令を含まない既知の数学関数名であれば true を返します。 */
//------------------------------------------------------------------------------
fn function(name: &str) -> bool {
	matches!(
		name,
		"min"
			| "max"
			| "sup"
			| "inf"
			| "lim"
			| "log"
			| "ln"
			| "exp"
			| "sin"
			| "cos"
			| "tan"
			| "cot"
			| "sec"
			| "csc"
			| "sinh"
			| "cosh"
			| "tanh"
			| "coth"
			| "arcsin"
			| "arccos"
			| "arctan"
			| "det"
			| "arg"
			| "gcd"
			| "ker"
			| "Pr"
	)
}

//------------------------------------------------------------------------------
/** 登録した数式記号と関数だけを表示文字へ置き換えます。未知の命令では None を返します。 */
//------------------------------------------------------------------------------
fn symbol(name: &str) -> Option<&str> {
	// 命令の先頭部分だけが一致しても置換せず、名前全体を照合する
	Some(match name {
		"alpha" => "α",
		"beta" => "β",
		"gamma" => "γ",
		"delta" => "δ",
		"epsilon" => "ϵ",
		"varepsilon" => "ε",
		"zeta" => "ζ",
		"eta" => "η",
		"theta" => "θ",
		"vartheta" => "ϑ",
		"iota" => "ι",
		"kappa" => "κ",
		"lambda" => "λ",
		"mu" => "μ",
		"nu" => "ν",
		"xi" => "ξ",
		"omicron" => "ο",
		"pi" => "π",
		"varpi" => "ϖ",
		"rho" => "ρ",
		"varrho" => "ϱ",
		"sigma" => "σ",
		"varsigma" => "ς",
		"tau" => "τ",
		"upsilon" => "υ",
		"phi" => "ϕ",
		"varphi" => "φ",
		"chi" => "χ",
		"psi" => "ψ",
		"omega" => "ω",
		"Gamma" => "Γ",
		"Delta" => "Δ",
		"Theta" => "Θ",
		"Lambda" => "Λ",
		"Xi" => "Ξ",
		"Pi" => "Π",
		"Sigma" => "Σ",
		"Upsilon" => "Υ",
		"Phi" => "Φ",
		"Psi" => "Ψ",
		"Omega" => "Ω",
		"times" => "×",
		"cdot" => "⋅",
		"div" => "÷",
		"pm" => "±",
		"mp" => "∓",
		"le" | "leq" => "≤",
		"ge" | "geq" => "≥",
		"ne" | "neq" => "≠",
		"approx" => "≈",
		"sim" => "∼",
		"equiv" => "≡",
		"propto" => "∝",
		"ll" => "≪",
		"gg" => "≫",
		"infty" => "∞",
		"partial" => "∂",
		"nabla" => "∇",
		"sum" => "∑",
		"prod" => "∏",
		"int" => "∫",
		"iint" => "∬",
		"iiint" => "∭",
		"oint" => "∮",
		"to" | "rightarrow" => "→",
		"gets" | "leftarrow" => "←",
		"leftrightarrow" => "↔",
		"Rightarrow" | "implies" => "⇒",
		"Leftarrow" => "⇐",
		"Leftrightarrow" | "iff" => "⇔",
		"mapsto" => "↦",
		"in" => "∈",
		"notin" => "∉",
		"subset" => "⊂",
		"supset" => "⊃",
		"subseteq" => "⊆",
		"supseteq" => "⊇",
		"emptyset" => "∅",
		"cup" => "∪",
		"cap" => "∩",
		"forall" => "∀",
		"exists" => "∃",
		"land" | "wedge" => "∧",
		"lor" | "vee" => "∨",
		"neg" => "¬",
		"oplus" => "⊕",
		"otimes" => "⊗",
		"perp" => "⊥",
		"parallel" => "∥",
		"circ" => "∘",
		"ldots" | "dots" => "…",
		"cdots" => "⋯",
		"ell" => "ℓ",
		"hbar" => "ℏ",
		"prime" => "′",
		"langle" => "⟨",
		"rangle" => "⟩",
		"lfloor" => "⌊",
		"rfloor" => "⌋",
		"lceil" => "⌈",
		"rceil" => "⌉",
		"vert" | "lvert" | "rvert" => "|",
		"|" | "Vert" | "lVert" | "rVert" => "‖",
		"{" | "}" | "_" | "%" | "&" | "#" | "$" => name,
		" " | "," | ";" | ":" => " ",
		"quad" => "  ",
		"qquad" => "    ",
		"!" => "",
		name if function(name) => name,
		_ => return None,
	})
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: batch_rules.rs
 * - 概要: 一括リネームの入力規則を検証し、新しい名前を組み立てます。
 * - バージョン: 01.00.01
 * - 作成日: 2026/12/20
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

use regex::{Regex, RegexBuilder};
use std::path::Path;

// ファイル名の UTF-16 コード単位当たり UTF-8 では最大 3 バイトになる。
const MAX_NAME_BYTES: usize = super::NAME_MAX * 3;
// 正規表現と置換テンプレートの入力を制限し、プレビュー時の処理量を抑える。
const MAX_RULE_BYTES: usize = 4096;
const MAX_REGEX_BYTES: usize = 1024 * 1024;

/// 検証済み入力を所有し、対象ごとに再利用できる変換規則です。
pub(super) struct Rule {
	/// 対象の名前に適用する処理です。
	operation: Operation,
	/// 前置、検索、削除数、拡張子など、方式に対応する第1入力です。
	first: String,
	/// 後置または置換文字列など、方式に対応する第2入力です。
	second: String,
	/// 拡張子を含めてファイル名を変換する指定です。
	include_extension: bool,
}

/// プレビュー時に解析済みの数値や正規表現を再利用する変換方式です。
enum Operation {
	/// 連番で名前を置き換えるか、元の名前の後ろへ連番を加えます。
	Number {
		/// 最初の項目に付ける番号です。
		start: i64,
		/// 符号とゼロ埋めを含む最小表示幅です。
		width: usize,
		/// 項目ごとの増分です。降順には負数を使います。
		step: i64,
		/// 元の名前を連番の前に保持します。
		append: bool,
	},
	/// リテラルまたは正規表現に一致する部分をすべて置き換えます。
	Replace {
		/// 正規表現の設定と検索文字列を確定したパターンです。
		pattern: Regex,
		/// 置換文字列の `$` によるキャプチャ参照を展開します。
		expand: bool,
	},
	/// 元の名前の前後に文字列を加えます。
	Wrap,
	/// 元の名前から先頭と末尾の文字を削除します。
	Remove {
		/// 先頭から除く Unicode スカラー値の数です。
		leading: usize,
		/// 末尾から除く Unicode スカラー値の数です。
		trailing: usize,
	},
	/// 呼び出し元が選んだ日の文字列を先頭へ加えます。
	Date,
	/// Unicode の小文字にします。
	Lowercase,
	/// Unicode の大文字にします。
	Uppercase,
	/// 全角の英数字、記号、空白を半角にします。
	Halfwidth,
	/// 半角の英数字、記号、空白を全角にします。
	Fullwidth,
	/// ファイルの最終拡張子を置き換えます。
	Extension,
}

impl Rule {
	//------------------------------------------------------------------------------
	/**
	 * ダイアログの指定を検証し、複数の名前へ適用できる規則を作ります。
	 *
	 * # Arguments
	 *
	 * - `mode`: ダイアログに並ぶ変換方式の 0 始まりの位置。
	 * - `a`, `b`: 方式に対応する第1、第2入力。削除数の空欄は 0 です。
	 * - `start`, `width`, `step`: 連番の開始値、ゼロ埋め幅、増分の十進表記。
	 * - `case_sensitive`: 文字列置換と正規表現の既定の大小文字区別。
	 * - `include_extension`: 通常の変換にファイルの拡張子を含める場合は `true`。
	 *
	 * # Returns
	 *
	 * 検証済み規則を返します。方式、入力長、数値、検索式が不正なら `None` を返し、
	 * 入力への参照は保持せず、外部状態を変更しません。
	 */
	//------------------------------------------------------------------------------
	#[expect(
		clippy::too_many_arguments,
		reason = "一括リネーム画面の入力契約に合わせる"
	)]
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "契約コメントをタブで字下げします。"
	)]
	pub(super) fn new(
		mode: usize,
		a: &str,
		b: &str,
		start: &str,
		width: &str,
		step: &str,
		case_sensitive: bool,
		include_extension: bool,
	) -> Option<Self> {
		// 過大な検索や置換の入力は変換規則の作成前に拒否する。
		if a.len() > MAX_RULE_BYTES || b.len() > MAX_RULE_BYTES {
			return None;
		}
		let operation = match mode {
			0 | 13 => {
				let width = width.trim().parse().ok()?;
				// 名前に収まらない桁数でゼロ埋め用の領域を確保しない。
				if width > super::NAME_MAX {
					return None;
				}
				Operation::Number {
					start: start.trim().parse().ok()?,
					width,
					step: step.trim().parse().ok()?,
					append: mode == 13,
				}
			}
			1 | 2 if !a.is_empty() || mode == 2 => {
				let expand = mode == 2;
				let literal;
				// 正規表現のときだけ検索パターンを直接解釈する。
				let source = if expand {
					a
				} else {
					literal = regex::escape(a);
					&literal
				};
				let pattern = RegexBuilder::new(source)
					.case_insensitive(!case_sensitive)
					.size_limit(MAX_REGEX_BYTES)
					.build()
					.ok()?;
				Operation::Replace { pattern, expand }
			}
			3 => Operation::Wrap,
			4 => Operation::Remove {
				leading: removal_count(a)?,
				trailing: removal_count(b)?,
			},
			5..=7 => Operation::Date,
			8 => Operation::Lowercase,
			9 => Operation::Uppercase,
			10 => Operation::Halfwidth,
			11 => Operation::Fullwidth,
			12 => Operation::Extension,
			_ => return None,
		};
		Some(Self {
			operation,
			first: a.to_owned(),
			second: b.to_owned(),
			include_extension,
		})
	}

	//------------------------------------------------------------------------------
	/**
	 * ファイルシステムに触れず、対象1件の変換済みの名前を作ります。
	 *
	 * # Arguments
	 *
	 * - `name`: 親のパスを含まない UTF-8 の元の名前。
	 * - `is_dir`: フォルダーを変換する場合は `true`。
	 * - `index`: 表示順で 0 始まりの連番の位置。
	 * - `date`: 日付方式に対応する現地日付の `YYYYMMDD` 表記。取得不可なら空文字列。
	 *
	 * # Returns
	 *
	 * 変換済みの名前を返します。算術、文字数、日付、出力長の制約に違反すれば `None`
	 * を返します。予約名や既存項目との重複は呼び出し元が検査します。
	 */
	//------------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "契約コメントをタブで字下げします。"
	)]
	pub(super) fn apply(
		&self,
		name: &str,
		is_dir: bool,
		index: usize,
		date: &str,
	) -> Option<String> {
		// 元の名前が作業領域の想定を超える場合は変換を試みない。
		if name.len() > MAX_NAME_BYTES {
			return None;
		}
		let is_extension_change = matches!(self.operation, Operation::Extension);
		// フォルダ名と拡張子を含む変換では末尾のドット以降も変換対象にする。
		let (stem, extension) = if is_dir || (self.include_extension && !is_extension_change) {
			(name, "")
		} else {
			split_extension(name)
		};
		let first = &self.first;
		let second = &self.second;
		let mut output = match &self.operation {
			Operation::Number {
				start,
				width,
				step,
				append,
			} => {
				let offset = i128::try_from(index).ok()? * i128::from(*step);
				let number = i64::try_from(i128::from(*start) + offset).ok()?;
				// 追記方式だけは連番の前に元の名前を残す。
				let original = if *append { stem } else { "" };
				format!("{original}{first}{number:0width$}{second}", width = *width)
			}
			Operation::Replace { pattern, expand } => replace(stem, pattern, second, *expand)?,
			Operation::Wrap => format!("{first}{stem}{second}"),
			Operation::Remove { leading, trailing } => {
				remove(stem, *leading, *trailing)?.to_owned()
			}
			Operation::Date => {
				// 取得できない日付や桁のそろわない文字列を接頭辞に使わない。
				if date.len() != 8 || !date.bytes().all(|byte| byte.is_ascii_digit()) {
					return None;
				}
				format!("{first}{date}{second}{stem}")
			}
			Operation::Lowercase => stem.to_lowercase(),
			Operation::Uppercase => stem.to_uppercase(),
			Operation::Halfwidth => stem.chars().map(to_halfwidth).collect(),
			Operation::Fullwidth => stem.chars().map(to_fullwidth).collect(),
			Operation::Extension => {
				let replacement = first.strip_prefix('.').unwrap_or(first);
				// フォルダや拡張子の削除指定では末尾にドットを付けない。
				if is_dir || replacement.is_empty() {
					stem.to_owned()
				} else {
					format!("{stem}.{replacement}")
				}
			}
		};
		// 拡張子の変更以外では先に分離した拡張子を元に戻す。
		if !is_extension_change {
			output.push_str(extension);
		}
		(output.len() <= MAX_NAME_BYTES).then_some(output)
	}
}

//------------------------------------------------------------------------------
/** `name` から最後の拡張子をドットごと分け、借用した本体と拡張子を返します。 */
//------------------------------------------------------------------------------
fn split_extension(name: &str) -> (&str, &str) {
	match Path::new(name).extension().and_then(|part| part.to_str()) {
		Some(extension) => name.split_at(name.len() - extension.len() - 1),
		None => (name, ""),
	}
}

//------------------------------------------------------------------------------
/** 空欄を 0 とし、`input` を非負の削除文字数にします。不正な入力は `None` を返します。 */
//------------------------------------------------------------------------------
fn removal_count(input: &str) -> Option<usize> {
	let input = input.trim();
	// 未指定の側からは文字を取り除かない。
	if input.is_empty() {
		Some(0)
	} else {
		input.parse().ok()
	}
}

//------------------------------------------------------------------------------
/**
 * `name` の両端から `leading` と `trailing` 個の Unicode スカラー値を除きます。
 * 取り除く文字が足りなければ `None`、成功時は残りの範囲を借用して返します。
 */
//------------------------------------------------------------------------------
fn remove(name: &str, leading: usize, trailing: usize) -> Option<&str> {
	let mut chars = name.chars();
	// 先頭から文字単位で消費し、指定数に足りなければ変換を拒否する。
	if leading > 0 {
		chars.nth(leading - 1)?;
	}
	// 先頭を取り除いた残りの範囲で末尾の削除量を検査する。
	if trailing > 0 {
		chars.nth_back(trailing - 1)?;
	}
	Some(chars.as_str())
}

//------------------------------------------------------------------------------
/**
 * `pattern` に一致する `name` の範囲を `replacement` で置き換えます。
 * `expand` が真ならキャプチャ参照を展開します。出力の上限を超えた時点で
 * `None` を返し、部分結果を破棄します。
 */
//------------------------------------------------------------------------------
fn replace(name: &str, pattern: &Regex, replacement: &str, expand: bool) -> Option<String> {
	let mut replaced = String::with_capacity(name.len());
	let mut last_end = 0;
	// 各一致を順に置き換え、一致しない中間部分は元の並びのまま残す。
	for captures in pattern.captures_iter(name) {
		let matched = captures.get(0)?;
		replaced.push_str(&name[last_end..matched.start()]);
		// 正規表現の指定があるときだけ置換語のキャプチャ参照を解釈する。
		if expand {
			captures.expand(replacement, &mut replaced);
		} else {
			replaced.push_str(replacement);
		}
		// 展開で上限を超えた時点で後続の置換を止める。
		if replaced.len() > MAX_NAME_BYTES {
			return None;
		}
		last_end = matched.end();
	}
	replaced.push_str(&name[last_end..]);
	Some(replaced)
}

//------------------------------------------------------------------------------
/** 全角の英数字、記号、空白を対応する ASCII 文字にし、その他はそのまま返します。 */
//------------------------------------------------------------------------------
fn to_halfwidth(character: char) -> char {
	match character {
		'\u{3000}' => ' ',
		'\u{ff01}'..='\u{ff5e}' => {
			char::from_u32(u32::from(character) - 0xfee0).unwrap_or(character)
		}
		_ => character,
	}
}

//------------------------------------------------------------------------------
/** ASCII の英数字、記号、空白を対応する全角文字にし、その他はそのまま返します。 */
//------------------------------------------------------------------------------
fn to_fullwidth(character: char) -> char {
	match character {
		' ' => '\u{3000}',
		'!'..='~' => char::from_u32(u32::from(character) + 0xfee0).unwrap_or(character),
		_ => character,
	}
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: query.rs
 * - 概要: 検索欄の語、ワイルドカード、拡張子、場所、容量と現地更新日を索引の照合条件に変換します。
 * - バージョン: 01.01.00
 * - 作成日: 2026/12/23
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

use std::io;
use std::ptr::null;

use regex::bytes::{Regex, RegexBuilder};
use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::System::{
	SystemInformation::GetLocalTime,
	Time::{FileTimeToSystemTime, SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime},
};

use super::catalog::Entry;
use crate::language::Labels;

/// 一回の検索中に再利用する条件です。語の間はすべて AND として扱います。
#[derive(Default)]
pub(super) struct Query {
	/// 名称の部分一致、またはワイルドカードによる全体一致です。
	names: Vec<Regex>,
	/// 親フォルダーの絶対パスに対する部分一致です。
	folders: Vec<Regex>,
	/// 拡張子の集合です。一つの指定内でセミコロンにより区切った語は OR です。
	extensions: Vec<Regex>,
	/// ファイルにだけ適用するバイト数の条件です。
	sizes: Vec<Size>,
	/// 更新日を UTC の FILETIME に直した半開区間です。
	dates: Vec<std::ops::Range<u64>>,
}

/// 指定された比較演算とバイト数です。
struct Size {
	/// 許可する大小関係です。等号の有無は別に保持します。
	order: std::cmp::Ordering,
	/// 指定値そのものを許可するとき真です。
	inclusive: bool,
	/// 論理サイズの比較値です。
	bytes: u64,
}

impl Query {
	//------------------------------------------------------------------------------
	/** 作業スレッドで `text` を分解します。不正な指定には `labels` でエラーを返し、部分的な条件を採用しません。参照は保持しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn parse(text: &str, labels: &Labels) -> io::Result<Self> {
		let mut query = Self::default();
		let mut word = String::new();
		let mut quoted = false;
		// 引用符内だけ空白を名前に含め、末尾の区切りで最後の語も同じ経路に渡す。
		for ch in text.chars().chain([' ']) {
			// 引用符自体は条件に含めず、空白の扱いだけを変える。
			match ch {
				'"' => quoted = !quoted,
				c if c.is_whitespace() && !quoted => {
					// 連続する空白は検索条件を増やさない。
					if !word.is_empty() {
						query.add(&word, labels)?;
						word.clear();
					}
				}
				_ => word.push(ch),
			}
		}
		// 未確定の引用範囲を無視した広い検索を防ぐ。
		if quoted {
			return Err(io::Error::other(labels.dup_query_quote));
		}
		Ok(query)
	}

	//------------------------------------------------------------------------------
	/** `word` 一語を対応する条件に追加します。無効な単位・日付・拡張子は `labels` の使い方とともに拒否します。 */
	//------------------------------------------------------------------------------
	fn add(&mut self, word: &str, labels: &Labels) -> io::Result<()> {
		// 条件名がない語は項目名に対する検索とする。
		let Some((kind, value)) = word.split_once(':') else {
			// 正規表現の記号はリテラルに戻し、明示した * と ? だけに特別な意味を与える。
			let mut pattern = regex::escape(word);
			// ワイルドカードがなければ名前のどの位置でも一致する。
			if word.contains(['*', '?']) {
				pattern = format!(r"\A{}\z", pattern.replace(r"\*", ".*").replace(r"\?", "."));
			}
			self.names.push(compile(&pattern, labels)?);
			return Ok(());
		};
		// 誤記した条件を名前検索に読み替えない。
		match kind.to_ascii_lowercase().as_str() {
			"folder" if !value.is_empty() => {
				self.folders.push(compile(&regex::escape(value), labels)?)
			}
			"ext" => {
				let mut options = Vec::new();
				// 拡張子の先頭のピリオドは任意とするが、空の選択肢は受け付けない。
				for part in value.split(';') {
					let extension = part.strip_prefix('.').unwrap_or(part);
					// 指定漏れで意図せず末尾のピリオドだけを探すことを防ぐ。
					if extension.is_empty() {
						return Err(io::Error::other(labels.dup_query_ext));
					}
					options.push(regex::escape(extension));
				}
				self.extensions
					.push(compile(&format!(r"\.(?:{})\z", options.join("|")), labels)?);
			}
			"size" => self
				.sizes
				.push(size(value).ok_or_else(|| io::Error::other(labels.dup_query_size))?),
			"date" => self
				.dates
				.push(day(value).ok_or_else(|| io::Error::other(labels.dup_query_date))?),
			_ => {
				return Err(io::Error::other(labels.dup_query_kind));
			}
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 借用した索引行 `entry` のみで判定します。容量や拡張子が指定されたときはファイルだけが対象です。 */
	//------------------------------------------------------------------------------
	pub(super) fn matches(&self, entry: &Entry<'_>) -> bool {
		let name = entry.name.as_encoded_bytes();
		// 低コストの日付・容量検査を先に行い、検索中のファイル照会やパス複製を避ける。
		self.dates
			.iter()
			.all(|range| range.contains(&entry.modified))
			&& self.sizes.iter().all(|s| {
				entry.bytes.is_some_and(|bytes| {
					bytes.cmp(&s.bytes) == s.order || (s.inclusive && bytes == s.bytes)
				})
			})
			&& self
				.extensions
				.iter()
				.all(|ext| entry.bytes.is_some() && ext.is_match(name))
			&& self.names.iter().all(|pattern| pattern.is_match(name))
			&& self
				.folders
				.iter()
				.all(|pattern| pattern.is_match(entry.folder.as_os_str().as_encoded_bytes()))
	}
}

//------------------------------------------------------------------------------
/** 正規表現の `pattern` を大小文字を区別しない条件に変換します。複雑すぎる入力では `labels` でエラーを返します。 */
//------------------------------------------------------------------------------
fn compile(pattern: &str, labels: &Labels) -> io::Result<Regex> {
	RegexBuilder::new(pattern)
		.case_insensitive(true)
		.build()
		.map_err(|_| io::Error::other(labels.dup_query_long))
}

//------------------------------------------------------------------------------
/** 比較式 `value` の KB～TB を十進、KiB～TiB を二進で解釈します。不明な単位、負数、桁あふれは None です。 */
//------------------------------------------------------------------------------
fn size(value: &str) -> Option<Size> {
	use std::cmp::Ordering::{Equal, Greater, Less};
	// 演算子を省略した値は完全一致とする。
	let (order, tail) = match value.as_bytes().first()? {
		b'>' => (Greater, &value[1..]),
		b'<' => (Less, &value[1..]),
		_ => (Equal, value),
	};
	let inclusive = tail.starts_with('=');
	let value = tail.strip_prefix('=').unwrap_or(tail);
	let end = value
		.find(|c: char| !c.is_ascii_digit())
		.unwrap_or(value.len());
	// 単位のない数値を整数バイトとし、十進と二進の単位を区別する。
	let multiplier = match value[end..].to_ascii_lowercase().as_str() {
		"" | "b" => 1,
		"kb" => 1_000,
		"mb" => 1_000_000,
		"gb" => 1_000_000_000,
		"tb" => 1_000_000_000_000,
		"kib" => 1 << 10,
		"mib" => 1 << 20,
		"gib" => 1 << 30,
		"tib" => 1 << 40,
		_ => return None,
	};
	let bytes = value[..end].parse::<u64>().ok()?.checked_mul(multiplier)?;
	Some(Size {
		order,
		inclusive,
		bytes,
	})
}

//------------------------------------------------------------------------------
/** `value` で指定した現地日付の両端を UTC に変換します。年末と夏時間の切り替えを考慮し、不正な日付は None です。 */
//------------------------------------------------------------------------------
fn day(value: &str) -> Option<std::ops::Range<u64>> {
	let mut date = SYSTEMTIME::default();
	// 過去に作った索引も検索を始めた日の現地時刻で比較する。
	if value.eq_ignore_ascii_case("today") {
		let mut now = SYSTEMTIME::default();
		// SAFETY: 呼び出し中だけ有効な SYSTEMTIME 全体に現在の現地時刻を書き込ませる。
		unsafe { GetLocalTime(&mut now) };
		date.wYear = now.wYear;
		date.wMonth = now.wMonth;
		date.wDay = now.wDay;
	} else {
		let mut parts = value.split('-');
		date.wYear = parts.next()?.parse().ok()?;
		date.wMonth = parts.next()?.parse().ok()?;
		date.wDay = parts.next()?.parse().ok()?;
		// 後続の時刻や余分な日付を切り捨てない。
		if parts.next().is_some() {
			return None;
		}
	}
	// 暦上の翌日の午前零時を求めてから両端を個別に変換する。UTC で一日分を足すと夏時間を誤る。
	let tomorrow = ticks(&date)?.checked_add(864_000_000_000)?;
	let stamp = FILETIME {
		dwLowDateTime: tomorrow as u32,
		dwHighDateTime: (tomorrow >> 32) as u32,
	};
	let mut next = SYSTEMTIME::default();
	// SAFETY: 入出力で独立した領域を同期呼び出し中保持する。
	if unsafe { FileTimeToSystemTime(&stamp, &mut next) } == 0 {
		return None;
	}
	let utc = |local: &SYSTEMTIME| {
		let mut converted = SYSTEMTIME::default();
		// SAFETY: NULL は現在のタイムゾーンで、別の出力構造体を呼び出し中だけ貸す。
		let ok = unsafe { TzSpecificLocalTimeToSystemTime(null(), local, &mut converted) };
		(ok != 0).then(|| ticks(&converted)).flatten()
	};
	Some(utc(&date)?..utc(&next)?)
}

//------------------------------------------------------------------------------
/** `time` をタイムゾーン変換せず FILETIME の 100 ナノ秒単位に直します。実在しない日付は None です。 */
//------------------------------------------------------------------------------
fn ticks(time: &SYSTEMTIME) -> Option<u64> {
	let mut file = FILETIME::default();
	// SAFETY: 同期変換中だけ入力と独立した書き込み先を貸す。
	let valid = unsafe { SystemTimeToFileTime(time, &mut file) };
	(valid != 0).then(|| (u64::from(file.dwHighDateTime) << 32) | u64::from(file.dwLowDateTime))
}

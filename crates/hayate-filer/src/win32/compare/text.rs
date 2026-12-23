//------------------------------------------------------------------------------
/*!
 * - ファイル: text.rs
 * - 概要: 比較用の文字列を復号し、挿入・削除を挟む左右の行を対応付けます。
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

use std::{
	collections::HashMap,
	sync::atomic::{AtomicBool, Ordering},
};
use windows_sys::Win32::Globalization::{MB_ERR_INVALID_CHARS, MultiByteToWideChar};

// 左右それぞれの文字コード選択欄に対応する番号。
const AUTO: usize = 0;
const UTF8: usize = 1;
const UTF16_LE: usize = 2;
const UTF16_BE: usize = 3;
const SHIFT_JIS: usize = 4;
const EUC_JP: usize = 5;
const WINDOWS_1252: usize = 6;

// 片側の行数と、左右の同一行を組み合わせて調べる回数に上限を設ける。
const MAX_LINES: usize = 200_000;
const MAX_MATCHES: usize = 1_048_576;

//------------------------------------------------------------------------------
/**
 * 比較ワーカーで片側のファイルを復号し、CRLF、CR、LF を LF に統一します。
 *
 * # Arguments
 *
 * - `bytes`: 呼び出し元で容量制限を確認したファイルの全内容です。
 * - `encoding`: 選択欄の番号です。0 の場合だけ文字コードを推定します。
 *
 * # Returns
 *
 * 最終改行の有無を保った文字列と復号に使った番号を返します。未知の指定、不正な
 * 文字列やバイナリと推定した入力は `None` とし、置換文字で差異を隠しません。
 */
//------------------------------------------------------------------------------
pub(in crate::win32) fn decode(bytes: &[u8], encoding: usize) -> Option<(String, usize)> {
	// BOM がある場合は、後続の破損を他の文字コードで読み直さない。
	let (mut text, selected) = match (encoding, bytes) {
		(AUTO, [0xef, 0xbb, 0xbf, ..]) => (decode_as(bytes, UTF8)?, UTF8),
		(AUTO, [0xff, 0xfe, ..]) => (decode_as(bytes, UTF16_LE)?, UTF16_LE),
		(AUTO, [0xfe, 0xff, ..]) => (decode_as(bytes, UTF16_BE)?, UTF16_BE),
		(AUTO, _) if bytes.contains(&0) => {
			let order = utf16_order(bytes)?;
			(decode_as(bytes, order)?, order)
		}
		(AUTO, _) => {
			// EUC-JP の仮名や漢字が Shift_JIS の半角カナとしても読めるため先に試す。
			[UTF8, EUC_JP, SHIFT_JIS, WINDOWS_1252]
				.into_iter()
				.find_map(|candidate| {
					// ほぼ全バイトを読める欧文コードの自動適用は英字が多い場合に絞る。
					if candidate == WINDOWS_1252
						&& bytes.iter().filter(|b| b.is_ascii_alphabetic()).count()
							<= bytes.iter().filter(|b| !b.is_ascii()).count()
					{
						return None;
					}
					decode_as(bytes, candidate).map(|text| (text, candidate))
				})?
		}
		_ => (decode_as(bytes, encoding)?, encoding),
	};
	// CRLF を先に扱い、二つの改行へ分解しない。
	if text.contains('\r') {
		text = text.replace("\r\n", "\n").replace('\r', "\n");
	}
	Some((text, selected))
}

//------------------------------------------------------------------------------
/**
 * BOM のない `bytes` に含まれる ASCII 文字とゼロの組から UTF-16 の順序を推定します。
 * バイト順ごとの候補数に十分な偏りがない場合は `None` を返します。
 */
//------------------------------------------------------------------------------
fn utf16_order(bytes: &[u8]) -> Option<usize> {
	let mut little = 0_usize;
	let mut big = 0_usize;
	// U+2600 など下位が 0 の記号も混じるので、全体の傾向からバイト順を選ぶ。
	for pair in bytes.as_chunks::<2>().0 {
		let (byte, score) = match *pair {
			[ch, 0] => (ch, &mut little),
			[0, ch] => (ch, &mut big),
			_ => continue,
		};
		// 日本語だけの行でも、改行を手掛かりに復号を試せるようにする。
		*score += match byte {
			b'\r' | b'\n' => 2,
			b'\t' | b' '..=b'~' => 1,
			_ => 0,
		};
	}
	// 改行一つまたは通常の ASCII 文字二つ以上の根拠を求める。
	match (little, big) {
		(l, b) if l >= 2 && l / 2 >= b => Some(UTF16_LE),
		(l, b) if b >= 2 && b / 2 >= l => Some(UTF16_BE),
		_ => None,
	}
}

//------------------------------------------------------------------------------
/**
 * `bytes` を `encoding` だけで復号します。先頭の対応する BOM 一つだけを除き、
 * 奇数長の UTF-16、不正なサロゲート、変換不能な文字、未知の指定は `None` にします。
 */
//------------------------------------------------------------------------------
fn decode_as(bytes: &[u8], encoding: usize) -> Option<String> {
	let bom: &[u8] = match encoding {
		UTF8 => b"\xef\xbb\xbf",
		UTF16_LE => b"\xff\xfe",
		UTF16_BE => b"\xfe\xff",
		_ => &[],
	};
	decode_body(bytes.strip_prefix(bom).unwrap_or(bytes), encoding)
}

//------------------------------------------------------------------------------
/** 比較・編集の作業スレッドで本文を復号します。途中の BOM は残し、不正な入力には None を返します。 */
//------------------------------------------------------------------------------
pub(in crate::win32) fn decode_body(bytes: &[u8], encoding: usize) -> Option<String> {
	// Unicode はコード単位を厳密に検証し、旧来の文字コードには Windows の表を使う。
	let text = match encoding {
		UTF8 => std::str::from_utf8(bytes).ok().map(str::to_owned),
		UTF16_LE | UTF16_BE => {
			// 手動指定では BOM のない文書も指定された順序で読む。
			let unit = match encoding {
				UTF16_LE => u16::from_le_bytes as fn([u8; 2]) -> u16,
				_ => u16::from_be_bytes as fn([u8; 2]) -> u16,
			};
			let (pairs, remainder) = bytes.as_chunks::<2>();
			// コード単位に満たない末尾を比較から除外しない。
			if !remainder.is_empty() {
				return None;
			}
			char::decode_utf16(pairs.iter().copied().map(unit))
				.collect::<Result<String, _>>()
				.ok()
		}
		SHIFT_JIS => code_page(bytes, 932),
		EUC_JP => code_page(&euc_units(bytes)?, 20932),
		WINDOWS_1252 => code_page(bytes, 1252),
		_ => None,
	}?;
	// 埋め込み NUL やテキストで通常使わない制御文字を画面に渡さない。
	if text.chars().any(|ch| {
		(ch.is_control() && !matches!(ch, '\t' | '\r' | '\n' | '\x0c'))
			|| matches!(ch, '\u{fffe}' | '\u{ffff}')
	}) {
		return None;
	}
	Some(text)
}

//------------------------------------------------------------------------------
/**
 * EUC-JP の `bytes` を Windows の CP20932 に渡せる形にします。JIS X 0212 の補助漢字は
 * SS3 を外し、点の上位ビットを落とします。範囲外や途中で切れた列は `None` を返します。
 */
//------------------------------------------------------------------------------
fn euc_units(mut bytes: &[u8]) -> Option<Vec<u8>> {
	let mut units = Vec::with_capacity(bytes.len());
	// 1 文字ずつ先頭から取り出し、CP20932 が独自に認める不正なバイト列を除外する。
	while !bytes.is_empty() {
		match bytes {
			[byte @ 0..=0x7f, rest @ ..] => {
				units.push(*byte);
				bytes = rest;
			}
			[0x8e, 0xa1..=0xdf, rest @ ..] | [0xa1..=0xfe, 0xa1..=0xfe, rest @ ..] => {
				units.extend_from_slice(&bytes[..2]);
				bytes = rest;
			}
			[0x8f, row @ 0xa1..=0xfe, cell @ 0xa1..=0xfe, rest @ ..] => {
				units.extend_from_slice(&[*row, cell & 0x7f]);
				bytes = rest;
			}
			_ => return None,
		}
	}
	Some(units)
}

//------------------------------------------------------------------------------
/**
 * `bytes` を指定した Windows コードページ `page` で復号します。
 * 長さの範囲外、コードページの不在や不正列では途中の出力を破棄し `None` を返します。
 */
//------------------------------------------------------------------------------
fn code_page(bytes: &[u8], page: u32) -> Option<String> {
	// 空ファイルは API の長さ 0 エラーと区別する。
	if bytes.is_empty() {
		return Some(String::new());
	}
	let length = i32::try_from(bytes.len()).ok()?;
	let mut wide = vec![0_u16; bytes.len()];
	// SAFETY: 入力は length バイト、独立の出力領域は length 個の u16 であり、
	// 同期呼び出し中だけ有効なポインターを渡す。終端 NUL に依存しない。
	let written = unsafe {
		MultiByteToWideChar(
			page,
			MB_ERR_INVALID_CHARS,
			bytes.as_ptr(),
			length,
			wide.as_mut_ptr(),
			length,
		)
	};
	// 0 は変換失敗を表し、空のテキストとしては扱わない。
	if written == 0 {
		return None;
	}
	String::from_utf16(wide.get(..usize::try_from(written).ok()?)?).ok()
}

/// 左右の 0 始まり行番号です。挿入または削除で対応する行がない側を `None` とします。
type Row = (Option<usize>, Option<usize>);

//------------------------------------------------------------------------------
/**
 * 改行を統一済みの `left` と `right` を比較ワーカーで対応付けます。
 *
 * # Returns
 *
 * 元の文字列を `split('\n')` した行番号を左右とも順番に一度ずつ返します。
 * `stop` の中止要求または片側の行数の上限超過で部分結果を破棄し、`None` を返します。
 */
//------------------------------------------------------------------------------
pub(super) fn align(left: &str, right: &str, stop: &AtomicBool) -> Option<Vec<Row>> {
	// stop は中止要求だけを伝え、共有データを公開しないので全箇所で Relaxed とする。
	if stop.load(Ordering::Relaxed) {
		return None;
	}
	// 改行だけが続く入力でも上限の判定に必要な行数までしか確保しない。
	let left: Vec<_> = left.split('\n').take(MAX_LINES + 1).collect();
	let right: Vec<_> = right.split('\n').take(MAX_LINES + 1).collect();
	// 省略された行が一致したかのような結果を返さない。
	if left.len() > MAX_LINES || right.len() > MAX_LINES {
		return None;
	}
	// 両端の一致を先に確定し、中央の小さな変更だけで頻出行の探索上限に達するのを防ぐ。
	let (prefix, suffix) = common_edges(&left, &right);
	let matches = matching_lines(
		&left[prefix..left.len() - suffix],
		&right[prefix..right.len() - suffix],
		stop,
	)?;
	let anchors = matches.into_iter().map(|(l, r)| (l + prefix, r + prefix));
	let mut rows = Vec::with_capacity(left.len() + right.len());
	let mut start = (0, 0);
	// 一致行で区切った各区間の先頭を揃え、最後の一致行より後も忘れずに処理する。
	for end in anchors.chain([(left.len(), right.len())]) {
		// 既に閉じた比較画面へ古い結果を返さない。
		if stop.load(Ordering::Relaxed) {
			return None;
		}
		append_gap(&mut rows, &left, &right, start, end);
		// 末尾を示す番兵には対応する実際の行がない。
		if end.0 < left.len() {
			rows.push((Some(end.0), Some(end.1)));
			start = (end.0 + 1, end.1 + 1);
		}
	}
	(!stop.load(Ordering::Relaxed)).then_some(rows)
}

/// 一致する 1 組の行と、その直前までに選んだ一致行へのリンクです。
struct LineMatch {
	/// 左側の行番号。
	left: usize,
	/// 右側の行番号。
	right: usize,
	/// 直前の組の格納位置。最初の一致行では `None`。
	previous: Option<usize>,
}

//------------------------------------------------------------------------------
/**
 * `left` と `right` の共通部分列を Hunt–Szymanski 法で求め、一致行の組を順に返します。
 * 候補数が上限を超える場合は頻出行を探索から除き、区間ごとに再照合します。
 * `stop` で中止した場合は作業領域を解放し `None` を返します。
 */
//------------------------------------------------------------------------------
fn matching_lines(left: &[&str], right: &[&str], stop: &AtomicBool) -> Option<Vec<(usize, usize)>> {
	// 一致行を探す相手がなければ、残りの内容の索引は不要。
	if left.is_empty() || right.is_empty() {
		return Some(Vec::new());
	}
	let mut positions = HashMap::<&str, Vec<usize>>::new();
	// 右の各行を内容で索引化する。ハッシュ値だけで一致とは判定しない。
	for (index, &line) in right.iter().enumerate() {
		// 索引作成中にも終了を受け付ける。
		if stop.load(Ordering::Relaxed) {
			return None;
		}
		positions.entry(line).or_default().push(index);
	}
	// 同一行の組が多すぎる場合は、左の各行に割り当てる候補数を均等に制限する。
	let candidates: Vec<_> = left.iter().map(|line| positions.get(line)).collect();
	// 上限超過の判定だけに使い、32 ビットの usize でも周回させない。
	let count = candidates
		.iter()
		.flatten()
		.map(|entry| entry.len())
		.fold(0, usize::saturating_add);
	// 候補が少なければ頻出行も含めて最長の共通部分列を調べる。
	let limit = if count > MAX_MATCHES {
		MAX_MATCHES / left.len()
	} else {
		MAX_MATCHES
	};
	let mut path = Vec::<LineMatch>::new();
	let mut tails = Vec::<usize>::new();
	// 各長さの部分列について、最も手前の右行で終わるものだけを次の候補に残す。
	for (index, entries) in candidates.into_iter().enumerate() {
		// 同じ内容の繰り返しでも行単位で中止を受け付ける。
		if stop.load(Ordering::Relaxed) {
			return None;
		}
		// 対応がない行と、上限を超える頻出行は区間の処理に任せる。
		let Some(entries) = entries.filter(|entries| entries.len() <= limit) else {
			continue;
		};
		// 右を降順に処理し、一つの左行で同じ部分列を二度延ばすことを防ぐ。
		for &other in entries.iter().rev() {
			let slot = tails.partition_point(|&link| path[link].right < other);
			// 同じ右行に到達済みなら早く見つけた左行を優先する。
			if tails
				.get(slot)
				.is_some_and(|&link| path[link].right == other)
			{
				continue;
			}
			let previous = tails[..slot].last().copied();
			// 最長記録を更新したときだけ管理する長さを一つ増やす。
			if slot == tails.len() {
				tails.push(path.len());
			} else {
				tails[slot] = path.len();
			}
			path.push(LineMatch {
				left: index,
				right: other,
				previous,
			});
		}
	}
	let mut matches = Vec::with_capacity(tails.len());
	let mut current = tails.last().copied();
	// 最長の共通部分列の末尾から最初の一致まで戻り、表示順に並べ直す。
	while let Some(link) = current {
		let entry = &path[link];
		matches.push((entry.left, entry.right));
		current = entry.previous;
	}
	matches.reverse();
	Some(matches)
}

//------------------------------------------------------------------------------
/**
 * `left` と `right` の先頭、末尾からそれぞれ連続して一致する行数を返します。
 * 先頭から数えた行を末尾から重複して数えません。
 */
//------------------------------------------------------------------------------
fn common_edges(left: &[&str], right: &[&str]) -> (usize, usize) {
	let prefix = left.iter().zip(right).take_while(|(a, b)| a == b).count();
	let suffix = left[prefix..]
		.iter()
		.rev()
		.zip(right[prefix..].iter().rev())
		.take_while(|(a, b)| a == b)
		.count();
	(prefix, suffix)
}

//------------------------------------------------------------------------------
/**
 * 一致行に挟まれた `left` と `right` の区間 `start` 以上 `end` 未満を `rows` に追加します。
 * 両端の共通行を確保し、残りを変更行、余った側を挿入または削除として対応付けます。
 */
//------------------------------------------------------------------------------
fn append_gap(
	rows: &mut Vec<Row>,
	left: &[&str],
	right: &[&str],
	start: (usize, usize),
	end: (usize, usize),
) {
	// 連続して一致する行の間には補うべき行がない。
	if start == end {
		return;
	}
	// 探索回数の制限で除外した頻出行も区間の両端で照合する。
	let (prefix, suffix) = common_edges(&left[start.0..end.0], &right[start.1..end.1]);
	rows.extend((0..prefix).map(|i| (Some(start.0 + i), Some(start.1 + i))));
	let mut left_rows = start.0 + prefix..end.0 - suffix;
	let mut right_rows = start.1 + prefix..end.1 - suffix;
	// 片側だけの行が尽きるまで空欄を補い、次の一致行へのずれを防ぐ。
	while !left_rows.is_empty() || !right_rows.is_empty() {
		rows.push((left_rows.next(), right_rows.next()));
	}
	rows.extend((0..suffix).map(|i| (Some(end.0 - suffix + i), Some(end.1 - suffix + i))));
}

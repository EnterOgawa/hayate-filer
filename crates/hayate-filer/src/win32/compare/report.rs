//------------------------------------------------------------------------------
/*!
 * - ファイル: report.rs
 * - 概要: ファイルとフォルダの比較結果を左右対応する行に変換します。
 * - バージョン: 01.02.01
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

mod changes;

use super::{
	Labels,
	data::{self, Status},
	text,
};
use std::{
	io,
	ops::Range,
	path::PathBuf,
	sync::atomic::{AtomicBool, Ordering},
};

/// 一覧用の行。フォルダの再比較先は表示文字列から復元しません。
pub(super) struct Row {
	/// 左位置、左内容、判定、右位置、右内容です。
	pub cells: [String; 5],
	/// 行の背景色と差分移動の基準です。
	pub state: Status,
	/// 両側の通常ファイルのみ再比較できます。
	pub pair: Option<PathBuf>,
	/// テキストの変更行だけに付ける左右の差分範囲です。行頭を 0 とし UTF-16 単位で昇順に並べます。
	/// 挿入と削除で対応する文字がない側は、その位置を示す空範囲です。
	pub highlight: Vec<[Range<usize>; 2]>,
}

/// 一回の比較で確定した表示内容です。
pub(super) struct Report {
	/// フォルダー比較の各行に対応する親の行番号とディレクトリ判定。単独ファイルでは空です。
	pub hierarchy: Vec<(Option<usize>, bool)>,
	/// 全行。絞り込み後も元の順序を維持します。
	pub rows: Vec<Row>,
	/// 方式、検出した文字コードと結果の要約です。
	pub summary: String,
	/// 列幅と見出しを決める表示方式です。
	pub kind: Kind,
}

/// 読み取り専用の表示方式です。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
	/// 対応付けたテキストの各行です。
	Text,
	/// 異なるバイトの区間です。
	Binary,
	/// 相対パスごとの比較です。
	Folder,
}

/// 言語に依存しない選択肢です。添字 0 は自動判定です。
pub(super) const ENCODINGS: [&str; 7] = [
	"",
	"UTF-8",
	"UTF-16 LE",
	"UTF-16 BE",
	"Shift_JIS (CP932)",
	"EUC-JP",
	"Windows-1252",
];

//------------------------------------------------------------------------------
/** 比較結果の区別を選択した言語で返します。 */
//------------------------------------------------------------------------------
fn label(t: &Labels, s: Status) -> &str {
	match s {
		Status::Same => t.compare_same,
		Status::Different => t.compare_changed,
		Status::Left => t.compare_missing_right,
		Status::Right => t.compare_missing_left,
		Status::Error => t.compare_failed,
		Status::Skipped => t.compare_skip,
		Status::Type => t.compare_type,
	}
}

//------------------------------------------------------------------------------
/** 照合済みの行番号を1始まりに直します。空行と相手が存在しない行を区別します。 */
//------------------------------------------------------------------------------
fn line(lines: &[&str], index: Option<usize>) -> (String, String) {
	index.map_or_else(Default::default, |i| {
		((i + 1).to_string(), lines[i].to_owned())
	})
}

//------------------------------------------------------------------------------
/** 差分の先頭バイトを2桁ずつ表示します。 */
//------------------------------------------------------------------------------
fn hex(bytes: &[u8]) -> String {
	bytes
		.iter()
		.map(|b| format!("{b:02X}"))
		.collect::<Vec<_>>()
		.join(" ")
}

//------------------------------------------------------------------------------
/**
 * 比較ワーカーで左右の内容を読み取り、テキストの変更行には文字差分を付けます。
 * 明示的なテキスト指定でのデコード失敗や中止時は、部分結果を破棄してエラーを返します。
 */
//------------------------------------------------------------------------------
fn files(
	paths: &[PathBuf; 2],
	mode: usize,
	enc: [usize; 2],
	stop: &AtomicBool,
	t: &Labels,
) -> io::Result<Report> {
	let mut large = false;
	// バイナリ指定では文字コードの判定を省く。
	if mode != 2 {
		let mut decoded = Vec::new();
		// 左右のファイルを指定された文字コードと組み合わせて読む。
		for (path, encoding) in paths.iter().zip(enc) {
			// 自動判定に限りテキストの容量上限を超えたらバイナリ比較へ進む。
			let bytes = match data::read_text(path, stop) {
				Err(e) if mode == 0 && e.kind() == io::ErrorKind::FileTooLarge => {
					large = true;
					break;
				}
				result => result?,
			};
			// 正しく復号した内容だけを行単位の比較へ渡す。
			if let Some(value) = text::decode(&bytes, encoding) {
				decoded.push(value);
			// テキストや文字コードを指定したときは判定失敗を明示する。
			} else if mode == 1 || encoding != 0 {
				return Err(io::Error::new(
					io::ErrorKind::InvalidData,
					t.compare_bad_text,
				));
			} else {
				break;
			}
		}
		// 両側を復号できたときだけ対応する行を揃える。
		if let [left, right] = decoded.as_slice() {
			let aligned =
				text::align(&left.0, &right.0, stop).ok_or(io::ErrorKind::FileTooLarge)?;
			let a: Vec<_> = left.0.split('\n').collect();
			let b: Vec<_> = right.0.split('\n').collect();
			let mut rows = Vec::with_capacity(aligned.len());
			let mut changes = changes::CharacterDiff::new();
			// 全行の文字差分を同じ作業領域と探索上限で計算する。
			for (i, j) in aligned {
				// 停止要求だけを受け取るため、共有データの同期は不要。
				if stop.load(Ordering::Relaxed) {
					return Err(io::ErrorKind::Interrupted.into());
				}
				// 両側に対応行がある場合にだけ文字列を照合し、行の追加や削除と区別する。
				let state = match (i, j) {
					(Some(x), Some(y)) if a[x] == b[y] => Status::Same,
					(Some(_), Some(_)) => Status::Different,
					(Some(_), None) => Status::Left,
					_ => Status::Right,
				};
				let (n, l) = line(&a, i);
				let (m, r) = line(&b, j);
				// 片側だけにある行は行全体で区別し、両側にある変更行だけに文字差分を付ける。
				let highlight = if state == Status::Different {
					changes.ranges(&l, &r)
				} else {
					Vec::new()
				};
				rows.push(Row {
					highlight,
					cells: [
						n,
						l,
						// 一致した行の判定欄は空にして差分を目立たせる。
						if state == Status::Same {
							String::new()
						} else {
							label(t, state).to_owned()
						},
						m,
						r,
					],
					state,
					pair: None,
				});
			}
			return Ok(Report {
				hierarchy: Vec::new(),
				rows,
				kind: Kind::Text,
				summary: format!(
					"{}    {}  ↔  {}    {}",
					t.compare_text, ENCODINGS[left.1], ENCODINGS[right.1], t.compare_eol
				),
			});
		}
	}
	let spans = data::binary(paths, stop)?;
	let total: u64 = spans.iter().map(|s| s.len).sum();
	let rows = spans
		.into_iter()
		.map(|s| {
			// 一方のデータだけが残る末尾と、双方の内容が異なる範囲を区別する。
			let state = match (s.left.is_empty(), s.right.is_empty()) {
				(true, false) => Status::Right,
				(false, true) => Status::Left,
				_ => Status::Different,
			};
			let addr = format!("{:016X}", s.offset);
			// 省略された範囲にはバイト列の代わりに長さを表示する。
			let cells = if s.left.is_empty() && s.right.is_empty() {
				[
					addr,
					t.compare_more.to_owned(),
					format!("{} B", s.len),
					String::new(),
					String::new(),
				]
			} else {
				[
					// 左側に実データがない範囲には開始位置を付けない。
					if s.left.is_empty() {
						String::new()
					} else {
						addr.clone()
					},
					hex(&s.left),
					format!("{} B", s.len),
					// 右側も実データのある範囲に限って開始位置を表示する。
					if s.right.is_empty() {
						String::new()
					} else {
						addr
					},
					hex(&s.right),
				]
			};
			Row {
				cells,
				highlight: Vec::new(),
				state,
				pair: None,
			}
		})
		.collect();
	Ok(Report {
		hierarchy: Vec::new(),
		rows,
		kind: Kind::Binary,
		summary: format!(
			"{}    {} {}    {}",
			t.compare_binary,
			t.compare_bytes,
			total,
			if large { t.compare_large } else { "" }
		),
	})
}

//------------------------------------------------------------------------------
/** バックグラウンドで開始時の両パスだけを比較します。失敗・中止時は部分結果を公開しません。 */
//------------------------------------------------------------------------------
pub(super) fn build(
	paths: &[PathBuf; 2],
	mode: usize,
	enc: [usize; 2],
	stop: &AtomicBool,
	t: &Labels,
) -> io::Result<Report> {
	let a = std::fs::symlink_metadata(&paths[0])?;
	let b = std::fs::symlink_metadata(&paths[1])?;
	// 通常ファイル同士なら選択された方式で本文を比較する。
	if a.is_file() && b.is_file() {
		return files(paths, mode, enc, stop, t);
	}
	// 種類の組合せが不正な場合は配下の列挙を始めない。
	if !a.is_dir() || !b.is_dir() {
		return Err(io::Error::new(
			io::ErrorKind::InvalidInput,
			t.compare_select,
		));
	}
	let items = data::folders(paths, mode, enc, stop)?;
	let mut rows = Vec::with_capacity(items.len());
	let mut hierarchy = Vec::with_capacity(items.len());
	// 階層順に比較判定と左右の名前を一覧用の行に変換する。
	for item in items {
		// 行の作成中も中断を受け付け、未完成の結果を表示しない。
		if stop.load(Ordering::Relaxed) {
			return Err(io::ErrorKind::Interrupted.into());
		}
		hierarchy.push((item.parent, item.directory));
		let name = item.path.to_string_lossy().into_owned();
		let [l, r] = item
			.sizes
			.map(|s| s.map(|v| format!("{v} B")).unwrap_or_default());
		let state = item.state;
		// 右だけにある項目は左の名前欄を空ける。
		let a = if !item.present[0] {
			String::new()
		} else {
			name.clone()
		};
		// 左だけにある項目は右の名前欄を空ける。
		let b = if !item.present[1] {
			String::new()
		} else {
			name
		};
		rows.push(Row {
			cells: [l, a, label(t, state).to_owned(), r, b],
			highlight: Vec::new(),
			state,
			pair: item.pair.then_some(item.path),
		});
	}
	Ok(Report {
		hierarchy,
		rows,
		kind: Kind::Folder,
		summary: format!(
			"{}    {}    {}",
			t.folder,
			t.compare_hint,
			if mode == 0 { t.compare_large } else { "" }
		),
	})
}

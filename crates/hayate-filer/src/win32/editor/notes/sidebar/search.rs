//------------------------------------------------------------------------------
/*!
 * - ファイル: search.rs
 * - 概要: ノート全体のページ名と本文を検索
 * - バージョン: 01.01.00
 * - 作成日: 2026/12/25
 * - 制作者: Shunji Ogawa
 * - 著作権: Copyright (c) 2026 EnterSystem CO.,LTD.
 *
 * ライセンス:
 * SPDX-License-Identifier: Apache-2.0
 * 本ファイルには Apache License, Version 2.0 が適用されます。
 * <https://www.apache.org/licenses/LICENSE-2.0>
 *
 * 会社名: EnterSystem
 */
//------------------------------------------------------------------------------

use super::*;
use std::{
	fs::File,
	io::{BufRead, BufReader, Read},
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
};

/// 一覧への登録数と画面更新時間に上限を設けます
const LIMIT: usize = 1000;

/// 走査中のページ一覧に対応する検索結果です
#[derive(Default)]
pub(super) struct Results {
	/// ページの添字、先頭をゼロとする行番号、表示文です
	hits: Vec<(usize, usize, String)>,
	/// 読み取りエラーのページ数です
	skipped: usize,
}

/// UI が検索を取り消すと受信口を捨て、次の行で走査を止めます
pub(super) struct Job {
	/// 終了要求です
	stop: Arc<AtomicBool>,
	/// 検索開始時のページに対応する結果です
	pub(super) receiver: Option<Receiver<io::Result<Results>>>,
}

impl Drop for Job {
	//------------------------------------------------------------------------------
	/** 画面側から停止を通知し、同期フォルダの応答を待ちません */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		self.stop.store(true, Ordering::Relaxed);
	}
}

//------------------------------------------------------------------------------
/** UTF-8 の本文を一行ずつ検索します。異常に長い行ではメモリの増大を防ぎ、未完了を通知します */
//------------------------------------------------------------------------------
fn scan(
	file: impl Read,
	query: &str,
	index: usize,
	hits: &mut Vec<(usize, usize, String)>,
	stop: &AtomicBool,
) -> io::Result<()> {
	let mut reader = BufReader::new(file);
	let mut line = String::new();
	let mut row = 0;
	while hits.len() < LIMIT && !stop.load(Ordering::Relaxed) {
		line.clear();
		let n = reader.by_ref().take(8 * 1024 * 1024).read_line(&mut line)?;
		if n == 0 {
			break;
		}
		if n == 8 * 1024 * 1024 && !line.ends_with('\n') {
			return Err(io::ErrorKind::InvalidData.into());
		}
		let contents = super::super::table::Table::parse(line.trim_end_matches(['\r', '\n']))
			.map(|t| t.searchable());
		let line = contents.as_deref().unwrap_or_else(|| line.trim());
		let lower = line.to_lowercase();
		if let Some(pos) = lower.find(query) {
			let start = lower[..pos].chars().count().saturating_sub(10);
			let excerpt: String = line.chars().skip(start).take(64).collect();
			hits.push((
				index,
				row,
				format!("{}行  {}", row + 1, excerpt.replace('\t', " ")),
			));
		}
		row += 1;
	}
	Ok(())
}

impl Sidebar {
	//------------------------------------------------------------------------------
	/** 入力確定時の検索語とページ一覧を固定します。新しい要求では古い受信口を破棄します */
	//------------------------------------------------------------------------------
	pub(super) fn start_search(&mut self, query: String) -> io::Result<()> {
		let pages = self.book.rows.clone();
		let stop = Arc::new(AtomicBool::new(false));
		let cancel = stop.clone();
		let receiver = book::start(move || {
			let mut results = Results::default();
			let query = query.to_lowercase();
			for (index, (path, dir)) in pages.iter().enumerate() {
				if cancel.load(Ordering::Relaxed) || results.hits.len() >= LIMIT {
					break;
				}
				if *dir {
					continue;
				}
				if path
					.file_stem()
					.unwrap_or_default()
					.to_string_lossy()
					.to_lowercase()
					.contains(&query)
				{
					results.hits.push((index, 0, "ページ名".to_owned()));
				}
				let result = File::open(path)
					.and_then(|file| scan(file, &query, index, &mut results.hits, &cancel));
				if result.is_err() {
					results.skipped += 1;
				}
			}
			Ok(results)
		})?;
		self.search = Some(Job {
			stop,
			receiver: Some(receiver),
		});
		set(self.info, "ノート全体を検索中…");
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 現在の検索だけをツリーに表示し、項目と移動先を対応付けます。失敗時も本文は変更しません */
	//------------------------------------------------------------------------------
	pub(super) fn show_results(&mut self, results: Results) -> io::Result<()> {
		self.clear_tree();
		for (index, row, excerpt) in &results.hits {
			let path = &self.book.rows[*index].0;
			let label = path
				.strip_prefix(&self.book.profile.root)
				.unwrap_or(path)
				.with_extension("");
			let id = self.insert(cc::TVI_ROOT, &format!("{}  {excerpt}", label.display()))?;
			self.matches.insert(id, (*index, *row));
		}
		let mut message = format!("検索結果  {} 件", results.hits.len());
		if results.hits.len() == LIMIT {
			message.push_str("（表示上限）");
		}
		if results.skipped > 0 {
			message.push_str(&format!("  読取エラー {} 件", results.skipped));
		}
		set(self.info, &message);
		Ok(())
	}
}

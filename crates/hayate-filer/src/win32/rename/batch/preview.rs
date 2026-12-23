//------------------------------------------------------------------------------
/*!
 * - ファイル: preview.rs
 * - 概要: 一括改名の変換と名前の競合をバックグラウンドで確認します。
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

use super::{
	super::{batch_rules::Rule, valid_name},
	Pair,
};
use std::{
	collections::{HashMap, HashSet},
	ffi::OsString,
	io,
	path::PathBuf,
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
		mpsc::{self, Receiver, Sender},
	},
	time::SystemTime,
};

/// 開始時の表示行に対応する項目です。
#[derive(Clone)]
pub(super) struct Item {
	/// 元名を無損失で保持します。
	pub name: OsString,
	/// フォルダでは拡張子を分けません。
	pub dir: bool,
	/// 列挙済みの更新日時です。
	pub modified: Option<SystemTime>,
}

/// 画面から渡す条件一式です。
#[derive(Clone, PartialEq)]
pub(super) struct Options {
	/// 変更方法の選択番号です。
	pub mode: usize,
	/// 前後の文字列、開始、桁数、増分です。
	pub fields: [String; 5],
	/// 置換時の大小文字区別です。
	pub case: bool,
	/// 拡張子を含めて変換します。
	pub extension: bool,
	/// 各行の対象指定です。
	pub checked: Arc<Vec<bool>>,
}

/// 各行の変換結果です。
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Status {
	/// 変更対象です。
	Ready,
	/// 未選択です。
	Skip,
	/// 同一名です。
	Same,
	/// 使用できない名前です。
	Invalid,
	/// 別項目と重複します。
	Conflict,
}

/// プレビューと実際の変更を同じ計算結果から取り出します。
pub(super) struct Plan {
	/// 表示名と状態です。
	pub rows: Vec<(String, Status)>,
	/// 実行可能な名前の対です。
	pub pairs: Vec<Pair>,
	/// エラーが一つでもあれば実行できません。
	pub errors: usize,
	/// 変換条件そのものが無効です。
	pub bad_rule: bool,
}

/// 画面ごとの通信路です。
pub(super) struct Worker {
	/// 新しい条件が送られると古い計算を中止します。
	pub generation: Arc<AtomicUsize>,
	/// 計算依頼の送信口です。
	pub send: Sender<(usize, Options)>,
	/// 世代と結果の受信口です。
	pub receive: Receiver<(usize, Plan)>,
}

impl Drop for Worker {
	//------------------------------------------------------------------------------
	/** ダイアログ終了後に残りのメタデータ取得を続けません。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		self.generation.fetch_add(1, Ordering::Relaxed);
	}
}

//------------------------------------------------------------------------------
/** 画面を開いた時点の一覧を使い、作成日だけは必要な場合に一度ずつ取得します。開始できないときはエラーを返します。 */
//------------------------------------------------------------------------------
pub(super) fn start(
	folder: PathBuf,
	items: Arc<[Item]>,
	occupied: Vec<OsString>,
) -> io::Result<Worker> {
	let (send, requests) = mpsc::channel::<(usize, Options)>();
	let (results, receive) = mpsc::channel();
	let generation = Arc::new(AtomicUsize::new(0));
	let current = Arc::clone(&generation);
	std::thread::Builder::new().spawn(move || {
		let existing = occupied
			.iter()
			.map(|n| n.to_string_lossy().to_lowercase())
			.collect();
		let mut created = vec![None; items.len()];
		let today = date(Some(SystemTime::now()));
		// 入力側が閉じるまで世代付きの条件を受け取り、候補を計算する。
		while let Ok((id, options)) = requests.recv() {
			let cancelled = || current.load(Ordering::Relaxed) != id;
			// 待機中に条件が変わった要求ではメタデータを調べない。
			if cancelled() {
				continue;
			}
			let get_date = |i: usize| match options.mode {
				5 => today.clone(),
				6 => created[i]
					.get_or_insert_with(|| {
						date(
							std::fs::symlink_metadata(folder.join(&items[i].name))
								.and_then(|m| m.created())
								.ok(),
						)
					})
					.clone(),
				7 => date(items[i].modified),
				_ => String::new(),
			};
			// 計算が完了した世代を通知し、表示先が閉じていればワーカーを終える。
			if let Some(plan) = calculate(&items, &existing, &options, get_date, cancelled)
				&& results.send((id, plan)).is_err()
			{
				break;
			}
		}
	})?;
	Ok(Worker {
		generation,
		send,
		receive,
	})
}

//------------------------------------------------------------------------------
/** ローカル時刻表示から日付だけを取り出します。日時不明は空文字です。 */
//------------------------------------------------------------------------------
fn date(time: Option<SystemTime>) -> String {
	crate::win32::timestamp(time)
		.chars()
		.filter(char::is_ascii_digit)
		.take(8)
		.collect()
}

//------------------------------------------------------------------------------
/** 入力条件を一度だけ解析します。別の行の旧名への変更は上書きや順序依存を避けるため拒否します。新しい入力が来たら結果を破棄します。 */
//------------------------------------------------------------------------------
fn calculate(
	items: &[Item],
	occupied: &HashSet<String>,
	options: &Options,
	mut get_date: impl FnMut(usize) -> String,
	cancelled: impl Fn() -> bool,
) -> Option<Plan> {
	let [a, b, start, width, step] = &options.fields;
	let rule = Rule::new(
		options.mode,
		a,
		b,
		start,
		width,
		step,
		options.case,
		options.extension,
	);
	let mut rows: Vec<(String, Status)> = Vec::with_capacity(items.len());
	let mut names = HashMap::new();
	let mut number = 0;
	// 操作開始時の一覧順に全行を調べ、選択した行だけに連番を割り当てる。
	for (i, item) in items.iter().enumerate() {
		// 新しい条件を受けた場合は途中までの候補を画面へ返さない。
		if cancelled() {
			return None;
		}
		// 対象外の行は一覧の位置を保ち、次の番号を消費しない。
		if !options.checked[i] {
			rows.push((String::new(), Status::Skip));
			continue;
		}
		let new = item
			.name
			.to_str()
			.and_then(|name| rule.as_ref()?.apply(name, item.dir, number, &get_date(i)));
		number += 1;
		// 変換できなかった行も表示に残し、無効な候補として示す。
		let Some(new) = new else {
			rows.push((String::new(), Status::Invalid));
			continue;
		};
		let key = new.to_lowercase();
		// 元と先のどちらかが不正なら OS に改名を依頼しない。
		let state = if !valid_name(&item.name) || !valid_name(new.as_ref()) {
			Status::Invalid
		// 変更が生じない行は競合判定や実行対象から外す。
		} else if item.name == new.as_str() {
			Status::Same
		// 自分自身の大小文字変更を許し、他の既存項目との重複を拒否する。
		} else if occupied.contains(&key) && item.name.to_string_lossy().to_lowercase() != key {
			Status::Conflict
		// 候補同士が重なったときは先に現れた行にも競合を表示する。
		} else if let Some(prev) = names.insert(key, i) {
			rows[prev].1 = Status::Conflict;
			Status::Conflict
		} else {
			Status::Ready
		};
		rows.push((new, state));
	}
	let mut pairs = Vec::new();
	let mut errors = 0;
	// 全行で競合を確定した後に実行可能な組とエラー数を集計する。
	for ((new, state), item) in rows.iter().zip(items) {
		match state {
			Status::Ready => pairs.push((item.name.clone(), new.into(), item.dir)),
			Status::Invalid | Status::Conflict => errors += 1,
			_ => {}
		}
	}
	Some(Plan {
		rows,
		pairs,
		errors,
		bad_rule: rule.is_none(),
	})
}

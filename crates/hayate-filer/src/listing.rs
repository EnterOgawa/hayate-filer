//------------------------------------------------------------------------------
/*!
 * - ファイル: listing.rs
 * - 概要: ペインの表示用にフォルダの直下を非同期で列挙します。
 * - バージョン: 01.06.00
 * - 作成日: 2026/12/17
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

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;

/// 一覧の表示上限の初期値です。
pub(super) const LIMIT: usize = 20_000;
/// 設定で指定できる最大件数です。
pub(super) const MAX_LIMIT: usize = 1_000_000;

// ツリーでも一件の接続待ちと別の枝の展開を並行できるようにする。
const MIN_WORKERS: usize = 2;
// 要求と結果をそれぞれ最大 4 件までキューに保持する
const QUEUE_CAPACITY: usize = 4;

/// 通常は空の優先表示名を添え、貼り付け直後だけ表示上限の外も補います。
type ScanRequest = (Key, PathBuf, usize, Vec<OsString>);

/// 表示要求の発行時に確定した宛先と世代です。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Key {
	/// ペインの並び順に依存しない識別子です。
	pub(super) pane: u64,
	/// ペイン内の対象タブを識別します。
	pub(super) tab: u64,
	/// 同じ場所への再移動を含めて要求を区別します。
	pub(super) generation: u64,
}

/// 列挙時点の名前と属性を所有する一覧の一行です。
#[derive(Clone, Eq, PartialEq)]
pub(super) struct Entry {
	/// 表示用の文字列へ変換する前の項目名です。
	pub(super) name: OsString,
	/// フォルダなら真です。
	pub(super) is_dir: bool,
	/// 通常ファイルのバイト数です。それ以外は `None` です。
	pub(super) size: Option<u64>,
	/// 最終更新日時です。取得できなければ `None` です。
	pub(super) modified: Option<std::time::SystemTime>,
}

/// ウィンドウ単位で UI スレッドが所有する列挙用の通信路です。
pub(super) struct Scanner {
	/// 新規要求に適用する検証済みの件数です。
	pub(super) limit: usize,
	/// 破棄すると待機中のワーカーに要求の終了を伝えます。
	requests: mpsc::SyncSender<ScanRequest>,
	/// 破棄すると未取得の結果を解放し、送信待ちを解除します。
	results: mpsc::Receiver<(Key, io::Result<Vec<Entry>>)>,
}

#[expect(
	clippy::tabs_in_doc_comments,
	reason = "規約第8章のブロック形式の関数契約に rustfmt がタブを挿入するため"
)]
impl Scanner {
	//------------------------------------------------------------------------------
	/** 定期回収用のワーカーを起動します。スレッド作成に失敗した場合は起動済みの通信路も閉じます。 */
	//------------------------------------------------------------------------------
	pub(super) fn new() -> io::Result<Self> {
		Self::with_notification(0, || {})
	}

	//------------------------------------------------------------------------------
	/**
	 * フォルダを読み取るワーカーを起動します。
	 *
	 * # Arguments
	 *
	 * - `pane_count`: 初回の列挙を行う非表示分を含むペイン数です。ツリーの場合は 0 を渡します。
	 * - `notify`: 結果が通信路に入った後、ワーカーから呼ぶ通知です。
	 *   ワーカーごとに複製し、通知先の応答を待つ処理は含めません。
	 *
	 * # Returns
	 *
	 * 要求を受け付けられる通信路を返します。
	 *
	 * # Errors
	 *
	 * スレッドを作成できなければ通信路を閉じ、開始済みのワーカーも終了させます。
	 *
	 * # Thread Safety
	 *
	 * ワーカーは画面を参照せず、ファイルを変更しません。画面の破棄時には
	 * 終了を待たず、進行中の読み取りと結果の解放を各ワーカーに任せます。
	 */
	//------------------------------------------------------------------------------
	pub(super) fn with_notification(
		pane_count: usize,
		notify: impl Fn() + Clone + Send + 'static,
	) -> io::Result<Self> {
		Self::with_reader(pane_count, notify, read_entries)
	}

	//------------------------------------------------------------------------------
	/**
	 * 初回に最大 pane_count 件の読込が滞っても次の操作を処理できる通信路を作ります。
	 * 各ワーカーが read で一覧を取得し、成功・失敗ともに送信後に notify を呼びます。
	 * 生成失敗時は要求を受け付けず通信路を閉じます。
	 */
	//------------------------------------------------------------------------------
	fn with_reader(
		pane_count: usize,
		notify: impl Fn() + Clone + Send + 'static,
		read: impl Fn(&Path, usize) -> io::Result<Vec<Entry>> + Clone + Send + 'static,
	) -> io::Result<Self> {
		let (requests, pending) = mpsc::sync_channel::<ScanRequest>(QUEUE_CAPACITY);
		let pending = Arc::new(Mutex::new(pending));
		let (completed, results) = mpsc::sync_channel(QUEUE_CAPACITY);

		// 全ペイン（最大三面）が接続待ちでも、タブ移動やアドレス入力に一枠を残す。
		// 起動後の操作回数やロックタブの総数によってスレッドを増やさない。
		for _ in 0..(pane_count + 1).max(MIN_WORKERS) {
			let pending = Arc::clone(&pending);
			let completed = completed.clone();
			let notify = notify.clone();
			let read = read.clone();
			thread::Builder::new().spawn(move || {
				// ウィンドウが通信路を閉じるまで、一件ずつ結果を返す
				loop {
					// 排他対象は受信操作だけで、復旧すべき共有データはない。
					// 列挙や結果の送信を始める前にロックを解放する。
					let next = pending
						.lock()
						.unwrap_or_else(PoisonError::into_inner)
						.recv();
					// 要求元の消滅後は待機を続けない
					let Ok((key, path, limit, names)) = next else {
						break;
					};
					// 満杯時はワーカーだけが待ち、宛先の消滅時は結果を解放して終える
					let mut result = read(&path, limit);
					if !names.is_empty()
						&& let Ok(entries) = &mut result
						&& entries.len() == limit
					{
						include_outputs(&path, entries, names);
					}
					if completed.send((key, result)).is_err() {
						break;
					}
					notify();
				}
			})?;
		}
		Ok(Self {
			requests,
			results,
			limit: LIMIT,
		})
	}

	//------------------------------------------------------------------------------
	/**
	 * UI スレッドから空きを待たずに列挙を依頼します。
	 *
	 * # Arguments
	 *
	 * - `key`: 結果と照合する発行時の識別子です。
	 * - `path`: 列挙対象として確定したパスの所有権を引き取ります。
	 *
	 * # Returns
	 *
	 * 受理時は `true`、満杯または切断で未受理なら `false` です。
	 * 満杯時の再試行は UI 側が担当します。
	 */
	//------------------------------------------------------------------------------
	#[must_use]
	pub(super) fn request(&self, key: Key, path: PathBuf) -> bool {
		self.requests
			.try_send((key, path, self.limit, Vec::new()))
			.is_ok()
	}

	//------------------------------------------------------------------------------
	/** 出力名 names を優先する列挙を予約し、混雑中は false を返して呼び出し元の再試行に任せます。 */
	//------------------------------------------------------------------------------
	pub(super) fn request_outputs(
		&self,
		key: Key,
		path: PathBuf,
		names: &std::collections::HashSet<OsString>,
	) -> bool {
		self.requests
			.try_send((
				key,
				path,
				self.limit,
				names.iter().take(self.limit).cloned().collect(),
			))
			.is_ok()
	}

	//------------------------------------------------------------------------------
	/**
	 * UI スレッドから完了を待たずに一件回収します。
	 *
	 * # Returns
	 *
	 * 発行時の識別子と一覧または読み取りエラーを返します。
	 * 未着または回収済みなら `None` です。完了順は発行順と異なる場合があります。
	 */
	//------------------------------------------------------------------------------
	pub(super) fn poll(&self) -> Option<(Key, io::Result<Vec<Entry>>)> {
		self.results.try_recv().ok()
	}
}

//------------------------------------------------------------------------------
/**
 * ワーカーでフォルダ直下の表示項目を取得します。
 *
 * # Arguments
 *
 * - `path`: 読み取り中だけ借用する対象フォルダです。
 *
 * # Returns
 *
 * OS の列挙順で先頭の最大 limit 件を、大文字小文字を区別しないフォルダ優先の名前順で返します。
 * 更新日時だけが取得できない項目は、その値を `None` として残します。
 *
 * # Errors
 *
 * 列挙またはメタデータの取得に失敗すると途中の一覧を破棄し、元のエラーを返します。
 * リンク先をたどって属性を調べたり、ファイルの内容を変更したりしません。
 */
//------------------------------------------------------------------------------
pub(super) fn read_entries(path: &Path, limit: usize) -> io::Result<Vec<Entry>> {
	let mut entries = Vec::new();
	// 一覧の終端か表示上限まで、項目の属性だけを読み取る
	for item in fs::read_dir(path)?.take(limit) {
		let item = item?;
		let metadata = item.metadata()?;
		entries.push(Entry {
			name: item.file_name(),
			is_dir: metadata.is_dir(),
			size: metadata.is_file().then_some(metadata.len()),
			modified: metadata.modified().ok(),
		});
	}
	entries
		.sort_by_cached_key(|entry| (!entry.is_dir, entry.name.to_string_lossy().to_lowercase()));
	Ok(entries)
}

//------------------------------------------------------------------------------
/**
 * 列挙ワーカーで上限に達した entries の通常行を、未掲載の出力名 names で置き換えます。
 * path 直下の実在する名前だけを補い、消失・取得失敗時は他の行を保持します。
 */
//------------------------------------------------------------------------------
fn include_outputs(path: &Path, entries: &mut [Entry], names: Vec<OsString>) {
	let mut missing: std::collections::HashSet<_> = names.into_iter().collect();
	let mut slots = Vec::new();
	for (index, entry) in entries.iter().enumerate().rev() {
		if !missing.remove(&entry.name) && slots.len() < missing.len() {
			slots.push(index);
		}
	}
	let mut slots = slots.into_iter();
	for name in missing {
		if Path::new(&name).file_name() != Some(name.as_os_str()) {
			continue;
		}
		let Ok(metadata) = fs::symlink_metadata(path.join(&name)) else {
			continue;
		};
		let Some(index) = slots.next() else { break };
		entries[index] = Entry {
			name,
			is_dir: metadata.is_dir(),
			size: metadata.is_file().then_some(metadata.len()),
			modified: metadata.modified().ok(),
		};
	}
}

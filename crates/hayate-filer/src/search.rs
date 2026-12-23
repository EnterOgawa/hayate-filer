//------------------------------------------------------------------------------
/*!
 * - ファイル: search.rs
 * - 概要: 現在のフォルダの子孫を非同期で列挙し、名前検索と容量集計に共用します。
 * - バージョン: 01.03.00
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

use std::fs;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

// 途中経過の通知ごとに両一覧を並べ替えるため、短い間隔での再計算を避ける。
const UPDATE_INTERVAL: Duration = Duration::from_millis(250);

/// 結果の一行です。フォルダは子孫の列挙が終わってから追加します。
#[derive(Clone)]
pub(super) struct Entry {
	/// 開始フォルダからの相対パスです。検索用文字列とは別に元の名前を保持します。
	pub(super) relative: PathBuf,
	/// フォルダの場合だけ真です。
	pub(super) is_dir: bool,
	/// 配下の通常ファイル数です。通常ファイル自身の行では 1 です。
	pub(super) files: u64,
	/// ファイルの論理サイズまたは配下の合計バイト数です。
	pub(super) bytes: u64,
	/// 走査時に得た対象自身の作成時刻です。Windows の FILETIME 値を保持します。
	created: u64,
	/// 同名・同サイズの変更も検出するための最終書き込み時刻です。単位は FILETIME です。
	modified: u64,
	/// 親フォルダ名を含めず、検索と並べ替えのために一度だけ小文字にした名前です。
	name: Box<str>,
}

impl Entry {
	//------------------------------------------------------------------------------
	/**
	 * 作業スレッドでコピー・削除の直前に、選択した項目を起点から順に照合します。
	 *
	 * # Arguments
	 *
	 * - `root`: 検索開始時に確定したフォルダの絶対パスです。
	 *
	 * # Returns
	 *
	 * 走査時の種類・時刻と通常ファイルのサイズが一致した項目の絶対パスを返します。
	 *
	 * # Errors
	 *
	 * 不正な経路、再解析ポイント、照会の失敗や属性の相違を検出したら中止します。
	 * ファイルと検索結果は変更しません。
	 *
	 * # Notes
	 *
	 * 同じ属性を持つ別の項目や照合後の変更は識別できません。確認画面を挟む場合は
	 * 確定後にも呼び出します。
	 */
	//------------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "規約第8章のブロック形式の契約を rustfmt がタブで字下げするため"
	)]
	pub(crate) fn validate(&self, root: &Path) -> io::Result<PathBuf> {
		// 起点そのものや現在の作業ディレクトリを操作対象にしない。
		if !root.is_absolute() || self.relative.as_os_str().is_empty() {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let mut path = root.to_owned();
		// 起点から親を一段ずつ検査し、リンクへ変わった階層の下は照会しない。
		for part in self.relative.components() {
			// 絶対パスや親参照で検索範囲の外へ出ることを防ぐ。
			let Component::Normal(name) = part else {
				return Err(io::ErrorKind::InvalidInput.into());
			};
			let bytes = name.as_encoded_bytes();
			// 末尾の除去や別ストリームの解釈でシェルが別の項目を選ばないようにする。
			if bytes.ends_with(b".") || bytes.ends_with(b" ") || bytes.contains(&b':') {
				return Err(io::ErrorKind::InvalidInput.into());
			}
			let parent = path.symlink_metadata()?;
			// 選択した項目の属性が同じでも、ジャンクションなどの転送先は使用しない。
			if !parent.is_dir() || is_reparse_point(parent.file_attributes()) {
				return Err(io::ErrorKind::InvalidData.into());
			}
			path.push(name);
		}
		let current = path.symlink_metadata()?;
		// フォルダの表示容量は子孫の合計なので、対象自身のサイズとは比較しない。
		if is_reparse_point(current.file_attributes())
			|| current.is_dir() != self.is_dir
			|| current.creation_time() != self.created
			|| current.last_write_time() != self.modified
			|| (!self.is_dir && (!current.is_file() || current.len() != self.bytes))
		{
			return Err(io::ErrorKind::InvalidData.into());
		}
		Ok(path)
	}
}

/// 一つの開始フォルダに対する進捗です。親子の行で同じファイルを重複加算しません。
#[derive(Clone, Copy, Default)]
pub(super) struct Progress {
	/// 読み取れた通常ファイルの数です。
	pub(super) files: u64,
	/// 列挙を開始できた子孫フォルダの数です。
	pub(super) folders: u64,
	/// 通常ファイルの論理サイズの合計バイト数です。
	pub(super) bytes: u64,
	/// 読み取り失敗や再解析ポイントなどで除外した件数です。
	pub(super) skipped: u64,
}

/// 行を共有する単位。表示世代をまたいで複製するのは末尾の未充足部分だけです。
const BLOCK: usize = 2048;

/// 読み取り順の行をブロックごとに共有し、容量順だけを別の索引で保持します。
#[derive(Default)]
pub(super) struct Ranked {
	/// 完成したブロックは行の追加後も不変です。
	blocks: Vec<Arc<Vec<Entry>>>,
	/// 容量順の表示行に対応する読み取り番号です。
	order: Vec<usize>,
}

//------------------------------------------------------------------------------
/** blocks の読み取り番号 id に対応する行を借用します。番号は登録済みの索引に限ります。 */
//------------------------------------------------------------------------------
fn stored(blocks: &[Arc<Vec<Entry>>], id: usize) -> &Entry {
	&blocks[id / BLOCK][id % BLOCK]
}

impl Ranked {
	//------------------------------------------------------------------------------
	/** 現在の容量一覧に表示できる件数を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn len(&self) -> usize {
		self.order.len()
	}

	//------------------------------------------------------------------------------
	/** 名前順の索引から得た id の行を返します。範囲外では None を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn named(&self, id: usize) -> Option<&Entry> {
		self.blocks.get(id / BLOCK)?.get(id % BLOCK)
	}

	//------------------------------------------------------------------------------
	/** 容量順の表示位置 row に対応する行を返します。範囲外では None を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn get(&self, row: usize) -> Option<&Entry> {
		self.named(*self.order.get(row)?)
	}

}

//------------------------------------------------------------------------------
/**
 * old の整列済み索引に、total までの新規行を compare 順で併合します。
 * 既存の表示世代を変更せずに新しい全件の索引を返します。
 */
//------------------------------------------------------------------------------
fn merge_order(
	old: &[usize],
	total: usize,
	compare: impl Fn(usize, usize) -> std::cmp::Ordering,
) -> Vec<usize> {
	let mut fresh: Vec<_> = (old.len()..total).collect();
	fresh.sort_unstable_by(|&a, &b| compare(a, b));
	if old.is_empty() {
		return fresh;
	}
	let mut merged = Vec::with_capacity(total);
	let mut rest = old;
	// 旧一覧で今回の行より先に並ぶ部分を一度だけ取り込む。
	for id in fresh {
		while let Some((&first, tail)) = rest.split_first() {
			if compare(id, first).is_lt() {
				break;
			}
			merged.push(first);
			rest = tail;
		}
		merged.push(id);
	}
	merged.extend_from_slice(rest);
	merged
}

/// 両ペインが同じ時点の値を表示するための読み取り専用の結果です。
pub(super) struct Results {
	/// 全行を容量降順で保持します。検索語だけが変わった場合は同じ配列を共有します。
	pub(super) entries: Arc<Ranked>,
	/// 検索語に一致した行の 読み取り番号です。フォルダ優先の名前順です。
	pub(super) matches: Arc<Vec<usize>>,
	/// 絞り込み前の集計値です。
	pub(super) progress: Progress,
	/// 開始フォルダの列挙を終え、以降の検索で行が増えない場合に真です。
	pub(super) complete: bool,
}

/// 同じ検索語に戻しても識別できる要求と応答の組、または検索全体の失敗です。
type Response = io::Result<(Arc<str>, Results)>;

/// ダイアログごとに UI が所有する通信路です。破棄すると作業スレッドに中断を伝えます。
pub(super) struct Search {
	/// 共有先の同一性で世代を識別する、最新の小文字の検索語です。
	query: Arc<str>,
	/// 要求の空き待ちを避け、未受理の最新入力だけ次の回収時に再送します。
	pending: bool,
	/// 切断で列挙中の処理に停止を伝え、列挙後の入力待ちも解除します。
	requests: mpsc::SyncSender<Arc<str>>,
	/// 切断すると送信待ちの作業スレッドが未回収の結果を解放します。
	responses: mpsc::Receiver<Response>,
}

#[expect(
	clippy::tabs_in_doc_comments,
	reason = "規約第8章のブロック形式の契約を rustfmt がタブで字下げするため"
)]
impl Search {
	//------------------------------------------------------------------------------
	/**
	 * 指定したフォルダを起点に、空の検索語で列挙を開始します。
	 *
	 * # Arguments
	 *
	 * - `root`: 開始時に確定した絶対パスです。作業スレッドへ所有権を移します。
	 *
	 * # Returns
	 *
	 * 検索語の変更と結果の回収に使う通信路を返します。
	 *
	 * # Errors
	 *
	 * 作業スレッドを起動できない場合は通信路を閉じてエラーを返します。
	 * 起動後の失敗は [`Self::poll`] で通知します。
	 *
	 * # Thread Safety
	 *
	 * UI は I/O と終了を待ちません。破棄後は進行中の読み取りが戻り次第、
	 * 作業スレッドが列挙を打ち切り、所有する列挙状態と結果を解放します。
	 */
	//------------------------------------------------------------------------------
	pub(super) fn start(root: PathBuf) -> io::Result<Self> {
		let (requests, incoming) = mpsc::sync_channel(1);
		let (outgoing, responses) = mpsc::sync_channel(1);
		let query: Arc<str> = Arc::from("");
		let initial = Arc::clone(&query);
		thread::Builder::new()
			.name("search".into())
			.spawn(move || {
				// 開始位置の読み取りや集計値の異常は、入力世代にかかわらず画面に伝える。
				if let Err(error) = run(&root, initial, incoming, &outgoing) {
					// 切断時には報告先がなく、ファイル変更の後始末もない。
					let _ = outgoing.send(Err(error));
				}
			})?;
		Ok(Self {
			query,
			pending: false,
			requests,
			responses,
		})
	}

	//------------------------------------------------------------------------------
	/** UI の入力を新しい世代として受け付けます。空文字列は全件を対象とします。 */
	//------------------------------------------------------------------------------
	pub(super) fn set_query(&mut self, query: String) {
		self.query = Arc::from(query.to_lowercase());
		self.pending = self.requests.try_send(Arc::clone(&self.query)).is_err();
	}

	//------------------------------------------------------------------------------
	/**
	 * UI から待たずに最新世代の結果を一つ回収します。未着や旧世代なら `None` です。
	 *
	 * # Errors
	 *
	 * 検索全体の失敗または予期しない切断を返した後は、この通信路を破棄します。
	 * 個別の項目の読み取り失敗は [`Progress::skipped`] に含め、検索を続けます。
	 */
	//------------------------------------------------------------------------------
	pub(super) fn poll(&mut self) -> io::Result<Option<Results>> {
		// 入力が重なったときも最新の一件だけ再送し、待たずに受信へ進む。
		if self.pending {
			self.pending = self.requests.try_send(Arc::clone(&self.query)).is_err();
		}
		// 以前の入力に対する完了も、表示中の結果には反映しない。
		match self.responses.try_recv() {
			Ok(Ok((query, results))) => Ok(Arc::ptr_eq(&query, &self.query).then_some(results)),
			Ok(Err(error)) => Err(error),
			Err(mpsc::TryRecvError::Empty) => Ok(None),
			Err(mpsc::TryRecvError::Disconnected) => Err(io::ErrorKind::BrokenPipe.into()),
		}
	}
}

/// 深さ優先で子孫を列挙している間だけ保持する一階層分の状態です。
struct Folder {
	/// 開始フォルダでは空の相対パスです。
	relative: PathBuf,
	/// この階層を開く前の属性です。子孫の列挙が終わるまで保持します。
	metadata: fs::Metadata,
	/// この階層に戻ってきたときの次の読み取り位置です。
	children: fs::ReadDir,
	/// この階層に入る直前の集計です。列挙後との差が子孫全体の件数と容量です。
	before: Progress,
}

/// 作業スレッドだけが更新する列挙状態と二つの表示順です。
#[derive(Default)]
struct Scan {
	/// 末尾のフォルダから読み取り、空になると列挙完了です。
	stack: Vec<Folder>,
	/// 前回までの表示行と容量順です。
	entries: Arc<Ranked>,
	/// 次の通知で追加する確定行です。
	pending: Vec<Entry>,
	/// 同じ世代の名前順です。検索語が空なら画面と共有します。
	by_name: Arc<Vec<usize>>,
	/// 開始位置そのものを除く走査済みの件数と容量です。
	progress: Progress,
}

impl Scan {
	//------------------------------------------------------------------------------
	/** 作業スレッドで起点を開きます。再解析ポイントや読めない場所なら開始せず失敗します。 */
	//------------------------------------------------------------------------------
	fn open(root: &Path) -> io::Result<Self> {
		// 検索開始後に作業ディレクトリへの依存を持ち込まない。
		if !root.is_absolute() {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let metadata = root.symlink_metadata()?;
		// 起点からリンク先へ暗黙に対象を切り替えない。
		if is_reparse_point(metadata.file_attributes()) {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		Ok(Self {
			stack: vec![Folder {
				relative: PathBuf::new(),
				metadata,
				children: fs::read_dir(root)?,
				before: Progress::default(),
			}],
			..Self::default()
		})
	}

	//------------------------------------------------------------------------------
	/** 一項目の処理または一階層の終了を進めます。総計の桁あふれ時は走査を中止します。 */
	//------------------------------------------------------------------------------
	fn advance(&mut self) -> io::Result<()> {
		// 列挙完了後は入力が変わってもディスクを参照しない。
		let Some(folder) = self.stack.last_mut() else {
			return Ok(());
		};
		// 子孫分のファイルだけが加算された時点で、空フォルダも含めて一行を確定する。
		let Some(item) = folder.children.next() else {
			// 開始フォルダの合計は進捗にあり、結果には子孫だけを含める。
			if let Some(done) = self.stack.pop()
				&& !done.relative.as_os_str().is_empty()
			{
				self.record(
					done.relative,
					&done.metadata,
					self.progress.files - done.before.files,
					self.progress.bytes - done.before.bytes,
				);
			}
			return Ok(());
		};
		self.visit(item)
	}

	//------------------------------------------------------------------------------
	/** 起点または走査中の階層に属する item を処理し、集計値があふれた場合はエラーを返します。 */
	//------------------------------------------------------------------------------
	fn visit(&mut self, item: io::Result<fs::DirEntry>) -> io::Result<()> {
		// 一項目の失敗で別の項目まで失わない。列挙で取得したリンク自身の属性を使う。
		let Ok((item, metadata)) = item.and_then(|item| item.metadata().map(|data| (item, data)))
		else {
			return self.skip();
		};
		// ジャンクションなどをたどって起点の外へ出たり、同じ場所を周回したりしない。
		if is_reparse_point(metadata.file_attributes())
			|| !(metadata.is_file() || metadata.is_dir())
		{
			return self.skip();
		}
		let name = item.file_name();
		let relative = match self.stack.last() {
			Some(folder) => folder.relative.join(name),
			None => PathBuf::from(name),
		};
		// フォルダ自体のサイズを加算せず、子孫の列挙を先に済ませる。
		if metadata.is_dir() {
			// 列挙できなかったフォルダを空のフォルダと区別する。
			let path = item.path();
			// 直前に子が増えたフォルダは親の列挙情報に古い時刻が残るため、実行前と同じ方法で照会する。
			let Ok(metadata) = path.symlink_metadata() else {
				return self.skip();
			};
			// リンクの追跡による検索範囲の逸脱を防ぐ
			if !metadata.is_dir() || is_reparse_point(metadata.file_attributes()) {
				return self.skip();
			}
			// 列挙できない枝だけを集計から外す
			let Ok(children) = fs::read_dir(path) else {
				return self.skip();
			};
			self.stack.push(Folder {
				relative,
				metadata,
				children,
				before: self.progress,
			});
			self.progress.folders = add(self.progress.folders, 1)?;
		} else {
			self.progress.files = add(self.progress.files, 1)?;
			self.progress.bytes = add(self.progress.bytes, metadata.len())?;
			self.record(relative, &metadata, 1, metadata.len());
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 除外した一件だけを加算します。上限を超えると不正な件数を返さず走査を中止します。 */
	//------------------------------------------------------------------------------
	fn skip(&mut self) -> io::Result<()> {
		self.progress.skipped = add(self.progress.skipped, 1)?;
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 子孫の相対パスを引き取り、列挙時の属性と確定した件数・合計バイト数を両一覧の行にします。 */
	//------------------------------------------------------------------------------
	fn record(&mut self, relative: PathBuf, metadata: &fs::Metadata, files: u64, bytes: u64) {
		let name = relative
			.file_name()
			.unwrap_or_default()
			.to_string_lossy()
			.to_lowercase()
			.into_boxed_str();
		self.pending.push(Entry {
			relative,
			is_dir: metadata.is_dir(),
			files,
			bytes,
			created: metadata.creation_time(),
			modified: metadata.last_write_time(),
			name,
		});
	}

	//------------------------------------------------------------------------------
	/** 新たに確定した行を共有ブロックへ移し、容量順と名前順を同一世代で更新します。 */
	//------------------------------------------------------------------------------
	fn publish(&mut self) {
		if self.pending.is_empty() {
			return;
		}
		let total = self.entries.len() + self.pending.len();
		let mut blocks = self.entries.blocks.clone();
		let mut rows = std::mem::take(&mut self.pending).into_iter();
		// 前世代の端数だけを複製して満たし、残りのブロックは所有権を移す。
		if let Some(last) = blocks.last_mut()
			&& last.len() < BLOCK
		{
			let space = BLOCK - last.len();
			Arc::make_mut(last).extend(rows.by_ref().take(space));
		}
		while rows.len() != 0 {
			blocks.push(Arc::new(rows.by_ref().take(BLOCK).collect()));
		}
		let sizes = || {
			merge_order(&self.entries.order, total, |a, b| {
				let left = stored(&blocks, a);
				let right = stored(&blocks, b);
				right
					.bytes
					.cmp(&left.bytes)
					.then_with(|| right.is_dir.cmp(&left.is_dir))
					.then_with(|| left.relative.as_os_str().cmp(right.relative.as_os_str()))
			})
		};
		let names = || {
			merge_order(&self.by_name, total, |a, b| {
				let left = stored(&blocks, a);
				let right = stored(&blocks, b);
				right
					.is_dir
					.cmp(&left.is_dir)
					.then_with(|| left.name.cmp(&right.name))
					.then_with(|| left.relative.as_os_str().cmp(right.relative.as_os_str()))
			})
		};
		// 小さな一覧や補助スレッドの起動失敗時は集計スレッドだけで完結する。
		let (order, by_name) = thread::scope(|scope| {
			if total >= 16384
				&& let Ok(job) = thread::Builder::new().spawn_scoped(scope, sizes)
			{
				let by_name = names();
				return (job.join().unwrap_or_else(|_| sizes()), by_name);
			}
			(sizes(), names())
		});
		self.entries = Arc::new(Ranked { blocks, order });
		self.by_name = Arc::new(by_name);
	}

	//------------------------------------------------------------------------------
	/** 小文字にした検索語を名前に部分一致させ、同じ時点の両一覧と進捗を返します。 */
	//------------------------------------------------------------------------------
	fn results(&mut self, query: &str) -> Results {
		self.publish();
		let matches = if query.is_empty() {
			Arc::clone(&self.by_name)
		} else {
			Arc::new(
				self.by_name
					.iter()
					.copied()
					.filter(|&index| stored(&self.entries.blocks, index).name.contains(query))
					.collect(),
			)
		};
		Results {
			entries: Arc::clone(&self.entries),
			matches,
			progress: self.progress,
			complete: self.stack.is_empty(),
		}
	}
}

//------------------------------------------------------------------------------
/** Windows の列挙属性に、リンクやジャンクションを含む再解析ポイントの印があれば真です。 */
//------------------------------------------------------------------------------
fn is_reparse_point(attributes: u32) -> bool {
	attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

//------------------------------------------------------------------------------
/** 累積値に件数かバイト数を加えます。上限を超える場合は誤った集計値を返しません。 */
//------------------------------------------------------------------------------
fn add(total: u64, amount: u64) -> io::Result<u64> {
	total
		.checked_add(amount)
		.ok_or(io::ErrorKind::InvalidData.into())
}

/// 一つのワーカーが前回の送信以降に確定した行と集計の増分です。
type Batch = io::Result<(Vec<Entry>, Progress)>;

//------------------------------------------------------------------------------
/**
 * 起点の列挙位置 root だけを共有し、取り出した項目以下を専用のスタックで処理します。
 * 完成した行と進捗の増分を tx にまとめて渡し、受信終了時には次の送信で中止します。
 * 集計の桁あふれや列挙位置の異常は呼び出し元へ返します。
 */
//------------------------------------------------------------------------------
fn walk(root: &std::sync::Mutex<fs::ReadDir>, tx: &mpsc::SyncSender<Batch>) -> io::Result<()> {
	let mut scan = Scan::default();
	let mut sent = Progress::default();
	let mut last = Instant::now();
	let mut steps = 0;
	loop {
		let mut done = false;
		if scan.stack.is_empty() {
			// 同じ子を別のワーカーへ渡さない。子フォルダを開く前にロックを解放する。
			let item = root.lock().map_err(|_| io::ErrorKind::Interrupted)?.next();
			if let Some(item) = item {
				scan.visit(item)?;
			} else {
				done = true;
			}
		} else {
			scan.advance()?;
		}
		steps += 1;
		if done || steps >= BLOCK || last.elapsed() >= Duration::from_millis(50) {
			let p = scan.progress;
			let delta = Progress {
				files: p.files - sent.files,
				folders: p.folders - sent.folders,
				bytes: p.bytes - sent.bytes,
				skipped: p.skipped - sent.skipped,
			};
			if tx
				.send(Ok((std::mem::take(&mut scan.pending), delta)))
				.is_err()
				|| done
			{
				return Ok(());
			}
			sent = p;
			steps = 0;
			last = Instant::now();
		}
	}
}

//------------------------------------------------------------------------------
/**
 * root 直下の項目を最大四つのワーカーに分配し、集計スレッドだけで結果を統合します。
 * incoming 切断時には受信側を破棄して走査を止めます。起動・集計エラーは呼び出し側へ返します。
 * outgoing への送信中は上限付き通信路で先読み量を制限します。
 */
//------------------------------------------------------------------------------
fn collect(
	root: fs::ReadDir,
	query: &mut Arc<str>,
	incoming: &mpsc::Receiver<Arc<str>>,
	outgoing: &mpsc::SyncSender<Response>,
) -> io::Result<Option<Scan>> {
	let root = std::sync::Mutex::new(root);
	let workers = thread::available_parallelism().map_or(1, |n| n.get().min(4));
	thread::scope(|scope| {
		let (send, receive) = mpsc::sync_channel(workers * 2);
		for _ in 0..workers {
			let tx = send.clone();
			let root = &root;
			thread::Builder::new().spawn_scoped(scope, move || {
				if let Err(error) = walk(root, &tx) {
					let _ = tx.send(Err(error));
				}
			})?;
		}
		drop(send);
		let mut scan = Scan::default();
		let mut last = Instant::now();
		// 初回のみ短くし、以降は実測した整列時間に応じて間隔を広げる。
		let mut interval = Duration::from_millis(100);
		loop {
			match incoming.try_recv() {
				Ok(next) => *query = next,
				Err(mpsc::TryRecvError::Empty) => {}
				Err(mpsc::TryRecvError::Disconnected) => return Ok(None),
			}
			match receive.recv_timeout(Duration::from_millis(50)) {
				Ok(batch) => {
					let (rows, delta) = batch?;
					let p = &mut scan.progress;
					p.files = add(p.files, delta.files)?;
					p.folders = add(p.folders, delta.folders)?;
					p.bytes = add(p.bytes, delta.bytes)?;
					p.skipped = add(p.skipped, delta.skipped)?;
					scan.pending.extend(rows);
				}
				Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(Some(scan)),
				Err(mpsc::RecvTimeoutError::Timeout) => continue,
			}
			if last.elapsed() >= interval && (!scan.pending.is_empty() || scan.progress.skipped > 0)
			{
				let start = Instant::now();
				let mut results = scan.results(query);
				results.complete = false;
				interval = UPDATE_INTERVAL.max(start.elapsed().saturating_mul(4));
				if outgoing.send(Ok((Arc::clone(query), results))).is_err() {
					return Ok(None);
				}
				last = Instant::now();
			}
		}
	})
}

//------------------------------------------------------------------------------
/**
 * 作業スレッドで起点を一度だけ走査し、完了後も検索語の変更を受け付けます。
 *
 * # Arguments
 *
 * - `root`: 画面を開いたときに確定した起点です。
 * - `query`: 最初の検索語とその世代です。
 * - `incoming`: 検索語の更新を受ける専用の通信路です。切断で中断します。
 * - `outgoing`: 進捗または完了を通知する通信路です。満杯時は作業側だけが待ちます。
 *
 * # Errors
 *
 * 起点の列挙や件数・容量の計算に失敗した場合はエラーを返します。
 * 破棄による切断では正常終了し、いずれの場合もファイルは変更しません。
 */
//------------------------------------------------------------------------------
fn run(
	root: &Path,
	mut query: Arc<str>,
	incoming: mpsc::Receiver<Arc<str>>,
	outgoing: &mpsc::SyncSender<Response>,
) -> io::Result<()> {
	let mut initial = Scan::open(root)?;
	let folder = initial.stack.pop().ok_or(io::ErrorKind::InvalidData)?;
	let Some(mut scan) = collect(folder.children, &mut query, &incoming, outgoing)? else {
		return Ok(());
	};
	// 完了後は再列挙せずに同じ表示世代の名前だけを絞り込む。
	loop {
		if outgoing
			.send(Ok((query.clone(), scan.results(&query))))
			.is_err()
		{
			break;
		}
		let Ok(next) = incoming.recv() else {
			break;
		};
		query = next;
	}
	Ok(())
}

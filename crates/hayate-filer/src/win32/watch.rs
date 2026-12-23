//------------------------------------------------------------------------------
/*!
 * - ファイル: watch.rs
 * - 概要: 表示フォルダ直下の変更をワーカーで監視し、まとめて変更名だけを返します。
 * - バージョン: 01.01.00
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

use std::cell::UnsafeCell;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::os::windows::{
	ffi::{OsStrExt, OsStringExt},
	fs::OpenOptionsExt,
	io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{null, null_mut};
use std::sync::{
	Arc, Mutex, RwLock, RwLockReadGuard,
	atomic::{AtomicU8, Ordering},
	mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use windows_sys::Win32::{
	Foundation::{ERROR_IO_PENDING, ERROR_NOTIFY_ENUM_DIR, WAIT_OBJECT_0, WAIT_TIMEOUT},
	Storage::FileSystem as fs_win,
	System::{IO, Threading},
};

// 同時監視は表示中の三面まで。小さな書き込みを集約し、連続時にも定期的に渡す。
const LIMIT: usize = 3;
const QUIET: Duration = Duration::from_millis(225);
const MAX_DELAY: Duration = Duration::from_millis(1500);
// 一つのフォルダの通知用領域と、UI が取り出すまでに保持する異なる名前の上限。
const BUFFER_SIZE: usize = 16 * 1024;
const MAX_NAMES: usize = 1024;
// ファイル参照だけでは変更を発生させない。フォルダ直下だけを監視する。
const FILTER: u32 = fs_win::FILE_NOTIFY_CHANGE_FILE_NAME
	| fs_win::FILE_NOTIFY_CHANGE_DIR_NAME
	| fs_win::FILE_NOTIFY_CHANGE_SIZE
	| fs_win::FILE_NOTIFY_CHANGE_LAST_WRITE
	| fs_win::FILE_NOTIFY_CHANGE_ATTRIBUTES
	| fs_win::FILE_NOTIFY_CHANGE_CREATION;

/// 一世代の集約結果です。名前を取りこぼしたときだけフォルダ全体の照合へ切り替えます。
#[derive(Default)]
struct Batch {
	/// 最初の通知と直近の通知の受信時刻です。
	period: Option<(Instant, Instant)>,
	/// 最初に通知された順の名前です。
	names: Vec<OsString>,
	/// 追記済みの名前です。大小文字だけの改名も区別します。
	seen: HashSet<OsString>,
	/// 通知領域のあふれなどで全件の照合が必要になりました。
	lost: bool,
}

impl Batch {
	//------------------------------------------------------------------------------
	/** 受信時刻 now と完了済みの通知を集約し、空・不正・上限超過なら全件照合を予約します。 */
	//------------------------------------------------------------------------------
	fn record(&mut self, data: &[u8], now: Instant) {
		self.period.get_or_insert((now, now)).1 = now;
		// 全件照合に移行した後は、部分的な名前を集め直さない。
		if !self.lost && self.append(data).is_none() {
			self.names.clear();
			self.seen.clear();
			self.lost = true;
		}
	}

	//------------------------------------------------------------------------------
	/** FILE_NOTIFY_INFORMATION の各名前を格納します。境界や直下名を検証できない場合は None です。 */
	//------------------------------------------------------------------------------
	fn append(&mut self, mut data: &[u8]) -> Option<()> {
		// 末尾のオフセット 0 までたどり、改名前後を含めて OS の順番を維持する。
		loop {
			let header = data.first_chunk::<12>()?.as_chunks::<4>().0;
			let next = u32::from_le_bytes(header[0]) as usize;
			let action = u32::from_le_bytes(header[1]);
			let length = u32::from_le_bytes(header[2]) as usize;
			// 未知の操作や UTF-16 の途中で切れた名前を部分的な更新に使用しない。
			if !matches!(
				action,
				fs_win::FILE_ACTION_ADDED
					| fs_win::FILE_ACTION_REMOVED
					| fs_win::FILE_ACTION_MODIFIED
					| fs_win::FILE_ACTION_RENAMED_OLD_NAME
					| fs_win::FILE_ACTION_RENAMED_NEW_NAME
			) || !(2..=510).contains(&length)
				|| !length.is_multiple_of(2)
			{
				return None;
			}
			let mut wide = [0; 255];
			let units = &mut wide[..length / 2];
			// ファイル名は終端なしのバイト長なので、通知境界の内側だけを復元する。
			for (unit, bytes) in units
				.iter_mut()
				.zip(data.get(12..12 + length)?.as_chunks::<2>().0)
			{
				*unit = u16::from_le_bytes(*bytes);
			}
			// 別階層、別ストリーム、検索用のワイルドカードや末尾省略を名前照会に渡さない。
			if matches!(units.last(), Some(32 | 46))
				|| units
					.iter()
					.any(|u| matches!(u, 0 | 42 | 47 | 58 | 63 | 92))
			{
				return None;
			}
			let name = OsString::from_wide(units);
			// 同じ名前への連続書き込みでは一件分だけを残す。
			if !self.seen.contains(&name) {
				// 画面が長時間受信できないときも保持量を制限する。
				if self.names.len() == MAX_NAMES {
					return None;
				}
				self.seen.insert(name.clone());
				self.names.push(name);
			}
			// 末尾のパディングは読み取らない。
			if next == 0 {
				return Some(());
			}
			// 逆戻りや重なり、不正な境界を拒否する。
			if next < 12 + length || !next.is_multiple_of(4) {
				return None;
			}
			data = data.get(next..)?;
		}
	}

	//------------------------------------------------------------------------------
	/** 静穏期間または待機上限に達した時だけ、変更名または全件照合の指定を一度返します。 */
	//------------------------------------------------------------------------------
	fn take(&mut self, now: Instant) -> Option<Option<Vec<OsString>>> {
		let (first, last) = self.period?;
		// ユーザーが書き込みの途中でも他の完了済みファイルを長く隠さない。
		if now.saturating_duration_since(last) < QUIET
			&& now.saturating_duration_since(first) < MAX_DELAY
		{
			return None;
		}
		let batch = std::mem::take(self);
		Some((!batch.lost).then_some(batch.names))
	}
}

/// 取り外し中のドライブ文字です。専用 STA から一台ずつ操作します。
static PAUSED: AtomicU8 = AtomicU8::new(0);
/// 各監視のファイルを閉じるまで共有し、取り外しの間は新規監視を防ぎます。
static ACTIVE: [RwLock<()>; 26] = [const { RwLock::new(()) }; 26];

/// 失敗時にも UI タイマーによる監視の再開を保証します。
struct Pause;

impl Drop for Pause {
	//------------------------------------------------------------------------------
	/** 取り外し処理の終了時に停止要求を解除します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		PAUSED.store(0, Ordering::Release);
	}
}

//------------------------------------------------------------------------------
/**
 * 専用 STA で letter の監視が閉じた間だけ action を実行します。
 * ロックを確保できないときは取り外しを行わず、成功・失敗を問わず監視を再開します。
 */
//------------------------------------------------------------------------------
pub(super) fn while_detached(
	letter: u8,
	action: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
	if !letter.is_ascii_uppercase() {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	PAUSED
		.compare_exchange(0, letter, Ordering::AcqRel, Ordering::Acquire)
		.map_err(|_| io::ErrorKind::WouldBlock)?;
	let _pause = Pause;
	let deadline = Instant::now() + Duration::from_secs(2);
	// UI 側の次の監視構成更新と、監視ワーカーの非同期 I/O の終了を待つ。
	loop {
		if let Ok(_guard) = ACTIVE[usize::from(letter - b'A')].try_write() {
			return action();
		}
		if Instant::now() >= deadline {
			return Err(io::ErrorKind::TimedOut.into());
		}
		thread::sleep(Duration::from_millis(20));
	}
}

/// 同じ場所に戻っても新しい Arc を発行し、画面から外れた世代の通知は引き継ぎません。
struct Folder {
	/// 画面側の表記を維持した絶対パスです。
	path: PathBuf,
	/// 監視を要求してから監視開始までの変更を検出するための時刻です。
	requested: SystemTime,
	/// ワーカーが追記し、画面は待たずに受け取る変更名です。
	batch: Mutex<Batch>,
}

impl Folder {
	//------------------------------------------------------------------------------
	/** ワーカーだけが呼び、完了分を記録します。画面側の一時的な借用は I/O を含みません。 */
	//------------------------------------------------------------------------------
	fn record(&self, bytes: &[u8]) {
		// 更新用の排他が壊れた場合も不完全な差分は適用しない。
		if let Ok(mut batch) = self.batch.lock() {
			batch.record(bytes, Instant::now());
		}
	}
}

//------------------------------------------------------------------------------
/** ドライブの絶対パスだけからドライブ文字を取り出します。UNC とデバイス名には触れません。 */
//------------------------------------------------------------------------------
fn drive(path: &Path) -> Option<u8> {
	// ドライブ相対のパスでプロセスの作業場所を監視しない。
	if !path.is_absolute() {
		return None;
	}
	// 通常のローカル絶対パスと同じ形式の割当ドライブは、ワーカーで種類を調べる。
	let Component::Prefix(prefix) = path.components().next()? else {
		return None;
	};
	match prefix.kind() {
		Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Some(letter),
		_ => None,
	}
}

//------------------------------------------------------------------------------
/** ワーカーで固定ディスクまたは RAM ディスクだけを選びます。未接続・不明な種類も除外します。 */
//------------------------------------------------------------------------------
fn local(path: &Path) -> bool {
	// UNC ならドライブ照会も開始しない。
	let Some(letter) = drive(path) else {
		return false;
	};
	let root = [u16::from(letter), 58, 92, 0];
	// SAFETY: ドライブ文字と区切り、NUL 終端を持つ配列を同期呼び出し中だけ渡す。
	matches!(unsafe { fs_win::GetDriveTypeW(root.as_ptr()) }, 3 | 6)
}

//------------------------------------------------------------------------------
/** 解決後のパスが属する実際のボリュームを調べ、固定ディスク内にマウントした着脱式も除外します。 */
//------------------------------------------------------------------------------
fn local_volume(path: &Path) -> bool {
	// 解決によって UNC などになったときは、その共有を照会しない。
	if drive(path).is_none() {
		return false;
	}
	let full: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
	// 正規化済みの絶対パスに末尾の区切りが追加される場合に備えて一文字分余らせる。
	let mut root = vec![0; full.len() + 1];
	// SAFETY: 正規化済みの終端付き Windows パスと、実際の UTF-16 文字数分の出力先を渡す。
	let ok =
		unsafe { fs_win::GetVolumePathNameW(full.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
	// 成功時だけ終端付きのマウントポイントを使用する。
	if ok == 0 {
		return false;
	}
	// SAFETY: 成功時に出力されたルートを同期呼び出し中だけ借用する。
	matches!(unsafe { fs_win::GetDriveTypeW(root.as_ptr()) }, 3 | 6)
}

//------------------------------------------------------------------------------
/** 待機用の無名イベントを未通知で作ります。失敗時は無効なハンドルを保持しません。 */
//------------------------------------------------------------------------------
fn event(manual: bool) -> io::Result<OwnedHandle> {
	// SAFETY: 初期状態は未通知で、継承や名前を指定せずに新しいイベントを要求する。
	let handle = unsafe { Threading::CreateEventW(null(), manual.into(), 0, null()) };
	// 失敗時は後続の OS 呼び出し前に原因を保存する。
	if handle.is_null() {
		return Err(io::Error::last_os_error());
	}
	// SAFETY: 取得した所有ハンドルを一度だけ移し、最後の使用者が CloseHandle で解放する。
	Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// ReadDirectoryChangesW に必要な DWORD 境界を保証する通知領域です。
#[repr(C, align(4))]
struct Buffer([u8; BUFFER_SIZE]);

/// 一つのフォルダを監視します。OS に貸した領域は完了確認までワーカー上で固定します。
struct Monitor {
	/// 通知を届ける表示世代です。
	folder: Arc<Folder>,
	/// 監視ワーカーが所有し、子の変更、改名、削除を妨げない共有ハンドルです。
	file: File,
	/// OVERLAPPED 専用の手動リセットイベントです。
	ready: OwnedHandle,
	/// 完了確認まで OS が更新するアドレス固定の要求です。
	request: Box<UnsafeCell<IO::OVERLAPPED>>,
	/// 完了前に Rust の参照から内容を読み書きしない通知バッファです。
	buffer: Box<UnsafeCell<Buffer>>,
	/// OS に通知領域を貸している間だけ真です。
	pending: bool,
	/// file より後で解放し、取り外し要求がファイルを閉じる前に進まないようにします。
	_drive: RwLockReadGuard<'static, ()>,
}

impl Monitor {
	//------------------------------------------------------------------------------
	/** ローカルの直下監視を開始し、開始要求以降の変更時には全件照合を予約します。取り外し処理中のドライブでは監視を開始しません。 */
	//------------------------------------------------------------------------------
	fn start(folder: Arc<Folder>) -> io::Result<Self> {
		// 割当ドライブと、参照先がネットワーク・着脱式の別名を監視しない。
		if !local(&folder.path) {
			return Err(io::ErrorKind::Unsupported.into());
		}
		let letter = drive(&folder.path)
			.filter(u8::is_ascii_uppercase)
			.ok_or(io::ErrorKind::InvalidInput)?;
		let guard = ACTIVE[usize::from(letter - b'A')]
			.try_read()
			.map_err(|_| io::ErrorKind::WouldBlock)?;
		let resolved = fs::canonicalize(&folder.path)?;
		// マウントポイントやフォルダリンクを解決した実際の監視対象を確認する。
		if !local_volume(&resolved) {
			return Err(io::ErrorKind::Unsupported.into());
		}
		let file = File::options()
			.access_mode(fs_win::FILE_LIST_DIRECTORY | fs_win::FILE_READ_ATTRIBUTES)
			.share_mode(
				fs_win::FILE_SHARE_READ | fs_win::FILE_SHARE_WRITE | fs_win::FILE_SHARE_DELETE,
			)
			.custom_flags(fs_win::FILE_FLAG_OVERLAPPED | fs_win::FILE_FLAG_BACKUP_SEMANTICS)
			.open(resolved)?;
		let ready = event(true)?;
		let mut monitor = Self {
			folder,
			file,
			ready,
			request: Box::new(UnsafeCell::new(IO::OVERLAPPED::default())),
			buffer: Box::new(UnsafeCell::new(Buffer([0; BUFFER_SIZE]))),
			pending: false,
			_drive: guard,
		};
		monitor.submit()?;
		// 初回の無条件の列挙を避け、開始要求以降にディレクトリの時刻が進んだときだけ補う。
		let modified = monitor.file.metadata().and_then(|m| m.modified());
		// 監視の登録前に起きた変更を全体照合で補う
		if modified.is_ok_and(|time| time > monitor.folder.requested) {
			monitor.folder.record(&[]);
		}
		Ok(monitor)
	}

	//------------------------------------------------------------------------------
	/** 初回または前の完了取得後にだけ次の変更通知を要求し、失敗時は貸出し状態にしません。 */
	//------------------------------------------------------------------------------
	fn submit(&mut self) -> io::Result<()> {
		debug_assert!(!self.pending);
		// SAFETY: 前回分を回収したこのワーカーだけが、専用の手動リセットイベントを再利用する。
		if unsafe { Threading::ResetEvent(self.ready.as_raw_handle()) } == 0 {
			return Err(io::Error::last_os_error());
		}
		*self.request.get_mut() = IO::OVERLAPPED {
			hEvent: self.ready.as_raw_handle(),
			..Default::default()
		};
		// SAFETY: フォルダと専用イベントを保有し、DWORD 境界の全領域と要求を完了まで固定する。
		// バイト数は完了時に取得し、再入する完了コールバックは指定しない。
		let result = unsafe {
			fs_win::ReadDirectoryChangesW(
				self.file.as_raw_handle(),
				self.buffer.get().cast(),
				BUFFER_SIZE as u32,
				0,
				FILTER,
				null_mut(),
				self.request.get(),
				None,
			)
		};
		// 非同期処理を受け付けた場合だけ、OS からの返却を待つ責任を負う。
		if result == 0 {
			let error = io::Error::last_os_error();
			// I/O の継続を表す戻り値は領域を解放できる失敗と区別する。
			if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
				return Err(error);
			}
		}
		self.pending = true;
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** ワーカーで要求の完了を確定し、実際の通知バイト数を取得します。失敗でも貸出しを終了します。 */
	//------------------------------------------------------------------------------
	fn finish(&mut self) -> io::Result<usize> {
		let mut bytes = 0;
		// SAFETY: 貸出し時と同じハンドルと要求を保ち、専用イベントで完了するまで領域を借用しない。
		let result = unsafe {
			IO::GetOverlappedResult(self.file.as_raw_handle(), self.request.get(), &mut bytes, 1)
		};
		self.pending = false;
		// 中断と通知の取りこぼしも完了後に区別する。
		if result == 0 {
			return Err(io::Error::last_os_error());
		}
		Ok(bytes as usize)
	}

	//------------------------------------------------------------------------------
	/** 完了した名前を集約し、次の通知を登録します。継続できない場合も一度だけ全件照合にします。 */
	//------------------------------------------------------------------------------
	fn receive(&mut self) -> io::Result<()> {
		// バッファ不足の場合、断片から変更名を推測しない。
		let bytes = match self.finish() {
			Ok(n) => n,
			Err(e) if e.raw_os_error() == Some(ERROR_NOTIFY_ENUM_DIR as i32) => 0,
			Err(error) => return Err(error),
		};
		self.folder
			.record(self.buffer.get_mut().0.get(..bytes).unwrap_or_default());
		self.submit()
	}
}

impl Drop for Monitor {
	//------------------------------------------------------------------------------
	/** ワーカーで中止を要求し、完了が確定してからハンドルと貸し出した領域を解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// 既に完了済みの要求や開始失敗には中止を発行しない。
		if self.pending {
			// SAFETY: この所有者だけが使用する要求を指定し、競合で完了しても必ず同じ要求を回収する。
			unsafe { IO::CancelIoEx(self.file.as_raw_handle(), self.request.get()) };
			// 旧世代の変更名は不要。中断成功・処理完了のどちらでも終端の確認だけを行う。
			let _ = self.finish();
		}
	}
}

/// ワーカーへ一度に渡す表示中の世代です。
type Folders = Vec<Arc<Folder>>;

//------------------------------------------------------------------------------
/**
 * UI から受けた最新の監視構成だけを反映し、直下の変化または構成変更まで休止します。
 * 終了要求・待機失敗のいずれでも全監視をワーカー側で解除します。
 */
//------------------------------------------------------------------------------
fn worker(rx: Receiver<Folders>, wake: Arc<OwnedHandle>) {
	let mut monitors: Vec<Monitor> = Vec::with_capacity(LIMIT);
	// 先頭に切り替え通知を置き、書き込みが続いても画面終了を優先して受け取る。
	loop {
		let mut handles = [null_mut(); LIMIT + 1];
		handles[0] = wake.as_raw_handle();
		// 次の待機中は各イベントの所有者を現在のワーカーで保持する。
		for (out, monitor) in handles[1..].iter_mut().zip(&monitors) {
			*out = monitor.ready.as_raw_handle();
		}
		// SAFETY: 有効なイベント数だけを指定し、待機が戻るまでこのスレッドでは解放しない。
		let ready = unsafe {
			Threading::WaitForMultipleObjects(
				(monitors.len() + 1) as u32,
				handles.as_ptr(),
				0,
				30_000,
			)
		};
		// 通常は構成変更の通知で受け取り、万一の通知失敗でも切断を検出する。
		if ready == WAIT_OBJECT_0 || ready == WAIT_TIMEOUT {
			let mut desired = None;
			// 構成通知と終了通知が一つのイベントに合流しても、切断は必ずここで回収する。
			loop {
				match rx.try_recv() {
					Ok(latest) => desired = Some(latest),
					Err(TryRecvError::Disconnected) => return,
					Err(TryRecvError::Empty) => break,
				}
			}
			// 定期確認や既に処理済みの通知では現在の監視を続ける。
			let Some(desired) = desired else {
				continue;
			};
			monitors.retain(|m| desired.iter().any(|f| Arc::ptr_eq(f, &m.folder)));
			// 残った世代を維持し、新規のローカルフォルダだけを追加する。
			for folder in desired {
				// 読取不能な場所や非対応のドライブは通常の手動更新を維持する。
				if !monitors.iter().any(|m| Arc::ptr_eq(&folder, &m.folder))
					&& let Ok(monitor) = Monitor::start(folder)
				{
					monitors.push(monitor);
				}
			}
			continue;
		}
		let index = (ready - WAIT_OBJECT_0 - 1) as usize;
		// 待機失敗や未知の戻り値を添字に使用しない。
		let Some(monitor) = monitors.get_mut(index) else {
			return;
		};
		// 再登録不能なら未配達の通知があり得るため、一度だけ照合を求めて閉じる。
		if monitor.receive().is_err() {
			monitor.folder.record(&[]);
			monitors.swap_remove(index);
		} else {
			// 同時に完了した要求を公平に受け取るため、今回処理したものを待機順の末尾へ送る。
			monitors.rotate_left(index + 1);
		}
	}
}

/// UI が所有する読み取り専用ワーカーへの送信口です。
struct Connection {
	/// 表示構成は一件だけキューに保持します。切断が停止要求になります。
	tx: Option<SyncSender<Folders>>,
	/// 構成の変更および切断を通知する自動リセットイベントです。
	wake: Arc<OwnedHandle>,
	/// 異常終了を待機せず検出します。
	thread: JoinHandle<()>,
}

impl Connection {
	//------------------------------------------------------------------------------
	/** 読み取り専用のワーカーを一つ起動します。失敗時は監視せず通常の一覧操作を維持します。 */
	//------------------------------------------------------------------------------
	fn start() -> io::Result<Self> {
		let (tx, rx) = mpsc::sync_channel(1);
		let wake = Arc::new(event(false)?);
		let signal = wake.clone();
		let thread = thread::Builder::new()
			.name("hayate-watch".into())
			.spawn(move || worker(rx, signal))?;
		Ok(Self {
			tx: Some(tx),
			wake,
			thread,
		})
	}

	//------------------------------------------------------------------------------
	/** 構成の受理または切断を知らせます。通知失敗時もワーカーが定期的に受信を確認します。 */
	//------------------------------------------------------------------------------
	fn signal(&self) {
		// SAFETY: ワーカーと共有する有効なイベントは呼び出し中に解放しない。
		unsafe { Threading::SetEvent(self.wake.as_raw_handle()) };
	}
}

impl Drop for Connection {
	//------------------------------------------------------------------------------
	/** 受信口に切断を伝えます。UI では待機せず、要求回収とハンドル解放はワーカーに委ねます。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		self.tx.take();
		self.signal();
	}
}

/// 画面ごとに表示フォルダと監視ワーカー一つを管理します。
pub(super) struct Watch {
	/// 表示中のパスと、対応する現在の通知世代です。
	folders: Folders,
	/// 初めて監視を要求した時だけ起動します。
	connection: Option<Connection>,
	/// キューが満杯で未送信の構成は次の UI タイマーで再送します。
	changed: bool,
	/// 前回の構成から一時除外したドライブ文字です。
	paused: u8,
}

impl Watch {
	//------------------------------------------------------------------------------
	/** ファイルアクセスを開始せず、空の監視状態を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn new() -> Self {
		Self {
			folders: Vec::new(),
			connection: None,
			changed: false,
			paused: 0,
		}
	}

	//------------------------------------------------------------------------------
	/** 表示中の paths を登録し、直下の変更名だけを待機せず返します。取りこぼし時だけ None です。 */
	//------------------------------------------------------------------------------
	pub(super) fn poll(&mut self, paths: &[&Path]) -> Vec<(PathBuf, Option<Vec<OsString>>)> {
		let paused = PAUSED.load(Ordering::Acquire);
		// 停止と再開の両方で監視構成を送り直す。再開時は開始前の変更を照合する。
		if self.paused != paused {
			self.paused = paused;
			self.changed = true;
		}
		let count = self.folders.len();
		self.folders.retain(|f| paths.contains(&f.path.as_path()));
		self.changed |= count != self.folders.len();
		// 同じフォルダを二面で表示しても一度だけ監視し、戻ったときには別の世代を割り当てる。
		for path in paths {
			// 監視上限までのローカル絶対パスだけをワーカーに送る。
			if self.folders.len() < LIMIT
				&& drive(path).is_some()
				&& !self.folders.iter().any(|f| f.path == *path)
			{
				self.folders.push(Arc::new(Folder {
					path: path.to_path_buf(),
					requested: SystemTime::now(),
					batch: Mutex::default(),
				}));
				self.changed = true;
			}
		}
		// 監視ワーカーが待機失敗などで終了しても UI で終了待ちは行わない。
		if self
			.connection
			.as_ref()
			.is_some_and(|c| c.thread.is_finished())
		{
			self.connection = None;
			self.changed = true;
		}
		// 初回または再起動時に限りワーカーを作成する。
		if self.connection.is_none() && !self.folders.is_empty() {
			self.connection = Connection::start().ok();
		}
		// 更新の滞留中は最新の表示構成だけを手元に残す。
		if self.changed
			&& let Some(connection) = &self.connection
			&& let Some(tx) = &connection.tx
		{
			let mut desired = self.folders.clone();
			// 画面側の世代を保ったまま、対象ドライブだけを監視ワーカーから外す。
			if paused != 0 {
				desired.retain(|f| drive(&f.path) != Some(paused));
			}
			match tx.try_send(desired) {
				Ok(()) => {
					self.changed = false;
					connection.signal();
				}
				Err(TrySendError::Full(_)) => {}
				Err(TrySendError::Disconnected(_)) => self.connection = None,
			}
		}
		let now = Instant::now();
		self.folders
			.iter()
			.filter_map(|folder| {
				let changes = folder.batch.try_lock().ok()?.take(now)?;
				Some((folder.path.clone(), changes))
			})
			.collect()
	}
}

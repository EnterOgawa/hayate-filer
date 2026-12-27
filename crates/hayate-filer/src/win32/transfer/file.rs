//------------------------------------------------------------------------------
/*!
 * - ファイル: file.rs
 * - 概要: 通常ファイルを進捗通知付きでコピーし、同じフォルダで上書きせずに確定します
 * - バージョン: 01.10.00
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

mod work;

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::{
	ffi::OsStrExt,
	fs::{MetadataExt, OpenOptionsExt},
	io::{AsHandle, BorrowedHandle, OwnedHandle},
};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use windows_sys::Win32::Storage::FileSystem as win;

use windows_sys::Win32::Foundation::{
	ERROR_REQUEST_ABORTED, HANDLE, INVALID_HANDLE_VALUE, MAX_PATH,
};
use windows_sys::Win32::Security::Cryptography::{
	BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::Storage::FileSystem::{
	COPY_FILE_FAIL_IF_EXISTS, CopyFileExW, PROGRESS_CANCEL, PROGRESS_CONTINUE,
};

use crate::win32::rename::rename_handle;

//------------------------------------------------------------------------------
/** UNC とネットワークドライブを区別せずに識別します。ドライブ照会はワーカーで行います */
//------------------------------------------------------------------------------
pub(in crate::win32) fn network(path: &Path) -> bool {
	// ドライブや共有の接頭辞がないパスはネットワーク転送の対象にしない
	let Some(Component::Prefix(prefix)) = path.components().next() else {
		return false;
	};
	match prefix.kind() {
		Prefix::UNC(..) | Prefix::VerbatimUNC(..) => true,
		Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => {
			let root = [u16::from(drive), 58, 92, 0];
			// SAFETY: ドライブ文字と区切りを含む終端付きルートを同期呼出し中だけ渡す
			unsafe { win::GetDriveTypeW(root.as_ptr()) == 4 }
		}
		_ => false,
	}
}

/// 同期コピーが戻るまでワーカーが所有する進捗です。通知間で共有する値だけを原子的に扱います
struct Progress<'a> {
	/// ジョブ全体の停止要求。通知を待たずに完了した場合も確定前に検査します
	stop: &'a AtomicBool,
	/// 他のファイルと共有する実転送量（byte）。失敗・中断時はこの試行分を戻します
	bytes: &'a AtomicU64,
	/// このファイルで加算済みの累計（byte）。ストリーム切替時にも維持します
	reported: AtomicU64,
	/// 最初のストリームの作成時に複製した宛先ハンドル、または複製できなかった原因です
	output: OnceLock<io::Result<OwnedHandle>>,
}

impl<'a> Progress<'a> {
	//------------------------------------------------------------------------------
	/** 一件の転送の間、ジョブの stop と bytes を借り、進捗と作業ファイルの所有状態を初期化します */
	//------------------------------------------------------------------------------
	fn new(stop: &'a AtomicBool, bytes: &'a AtomicU64) -> Self {
		Self {
			stop,
			bytes,
			reported: AtomicU64::new(0),
			output: OnceLock::new(),
		}
	}

	//------------------------------------------------------------------------------
	/** 完了通知で示された実転送量の増分だけを加算します。通知が遅れても二重加算しません */
	//------------------------------------------------------------------------------
	fn record(&self, current: u64) {
		let previous = self.reported.fetch_max(current, Ordering::Relaxed);
		// 累計値が増えた分だけ加算し、同じ区間を二重に数えない
		if current > previous {
			self.bytes.fetch_add(current - previous, Ordering::Relaxed);
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 作成直後の destination を一度だけ複製して progress に残します。失敗時は原因を記録して偽を返します。
 * OS が所有する原本を閉じず、複製は転送失敗時または確定・回収後にワーカーが閉じます
 *
 * # Safety
 *
 * 無効値以外の destination は、転送通知中に OS が保持する宛先のハンドルであること
 */
//------------------------------------------------------------------------------
unsafe fn retain_output(progress: &Progress<'_>, destination: HANDLE) -> bool {
	progress
		.output
		.get_or_init(|| {
			// 無効値や疑似ハンドルを複製せず、コピーの続行を拒否する
			if destination.is_null() || destination == INVALID_HANDLE_VALUE {
				return Err(io::ErrorKind::InvalidData.into());
			}
			// SAFETY: OS が通知中に有効な宛先を貸す。借用は複製が終わるまでに限る
			unsafe { BorrowedHandle::borrow_raw(destination) }.try_clone_to_owned()
		})
		.is_ok()
}

/// 転送開始前に選択し、開始後には変更しない方式です
#[derive(Clone, Copy)]
enum Method {
	/// Windows にバッファ管理を任せる通常コピーです
	Regular,
	/// 共有への大容量送信で I/O サイズを指定します
	Large {
		/// 未割り当て領域の維持を要求するかどうかです
		sparse: bool,
	},
}

/// 排他作成とコピーが成功した作業ファイルです。確定または削除の責任を `commit` へ移します
struct Staged {
	/// 回収失敗時の診断専用の作業名です
	path: PathBuf,
	/// 作成時の宛先を複製したハンドル。非同期 I/O 用のため改名と回収のみに使います
	output: OwnedHandle,
	/// 同じ親フォルダ内の終端を除いた UTF-16 完成名です
	target: Vec<u16>,
}

//------------------------------------------------------------------------------
/**
 * ワーカー上で通常ファイル一件をコピーし、転送が完了したファイルだけを確定します
 *
 * # Arguments
 *
 * - `source`: 呼び出し側で通常ファイルと確認した転送元の絶対パス
 * - `destination`: 作成済みのフォルダ内に置く完成ファイルの絶対パス
 * - `stop`: ジョブ内で共有する停止要求。処理中に解除しません
 * - `bytes`: 他のワーカーと合算する実転送量（byte）。確定件数とは独立に更新します
 *
 * - retrying: 通信復旧を待つワーカーの数です
 *
 * # Returns
 *
 * 完成名への変更が成功すれば、以後の停止要求によらず成功を返します
 *
 * # Errors
 *
 * 確定前の停止は `Interrupted`、競合や入出力失敗は対応するエラーを返します。
 * 元ファイルと既存の宛先を維持し、確定できなかった作業ファイルは削除を試みます。
 * 削除にも失敗した場合は作業名と両方のエラーを返します
 */
//------------------------------------------------------------------------------
pub(super) fn copy(
	source: &Path,
	destination: &Path,
	stop: &AtomicBool,
	bytes: &AtomicU64,
	retrying: &AtomicUsize,
) -> io::Result<()> {
	copy_with(source, destination, stop, bytes, Method::Regular, retrying)
}

//------------------------------------------------------------------------------
/**
 * ワーカーで source を destination の隣に method で転送し、上書きせずに確定します。
 * stop を監視して bytes を加算し、中止・競合時は作成した実体だけの回収を試みます
 */
//------------------------------------------------------------------------------
fn copy_with(
	source: &Path,
	destination: &Path,
	stop: &AtomicBool,
	bytes: &AtomicU64,
	method: Method,
	retrying: &AtomicUsize,
) -> io::Result<()> {
	// 既に停止したジョブでは、共有への接続や作業ファイルの作成を開始しない
	if stop.load(Ordering::Relaxed) {
		return Err(io::ErrorKind::Interrupted.into());
	}
	// 明白な自己コピーを転送前に拒否する。別名経由の競合も確定時に OS が拒否する
	if source == destination {
		return Err(io::ErrorKind::AlreadyExists.into());
	}
	let staged = stage_retry(source, destination, stop, bytes, method, retrying)?;
	commit(staged, stop)
}

/// 新規ファイルの改名または後始末で応答を失った際の診断
#[derive(Debug)]
struct UncertainCommit(
	/// 元の操作と回収の診断
	String,
	/// 回収も失敗した作業名。削除を予約できた場合は照合で成功扱いにしない
	Option<PathBuf>,
);

impl std::fmt::Display for UncertainCommit {
	//------------------------------------------------------------------------------
	/** 元の診断を formatter へ出力し、書き込み結果を返します */
	//------------------------------------------------------------------------------
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter.write_str(&self.0)
	}
}

impl std::error::Error for UncertainCommit {}

//------------------------------------------------------------------------------
/** error が共有の一時的な通信障害を示す場合だけ真を返します */
//------------------------------------------------------------------------------
fn transient(error: &io::Error) -> bool {
	use windows_sys::Win32::Foundation::*;
	matches!(
		error.raw_os_error().map(|n| n as u32),
		Some(
			ERROR_NETNAME_DELETED
				| ERROR_BAD_NETPATH
				| ERROR_SEM_TIMEOUT
				| ERROR_TIMEOUT
				| ERROR_UNEXP_NET_ERR
				| ERROR_CONNECTION_ABORTED
				| ERROR_NETWORK_UNREACHABLE
				| ERROR_HOST_UNREACHABLE
				| ERROR_CONNECTION_UNAVAIL
				| ERROR_NOT_CONNECTED
				| ERROR_NET_WRITE_FAULT
		)
	)
}

//------------------------------------------------------------------------------
/** 新規確定時の通信断だけを判定し、通常の引数エラーや上書きの復旧失敗を除外します */
//------------------------------------------------------------------------------
pub(super) fn uncertain(error: &io::Error) -> bool {
	error.get_ref().is_some_and(|e| e.is::<UncertainCommit>())
}

//------------------------------------------------------------------------------
/**
 * 新規改名と回収の応答を失った error について、親の復旧後にワーカー上で読み取り専用の照合をします。
 * 作業名の消失と source・dest の通常ファイルのサイズ・更新日時の完全一致を確認できた場合だけ真を返します
 */
//------------------------------------------------------------------------------
pub(super) fn confirmed(error: &io::Error, source: &Path, dest: &Path) -> bool {
	let Some(UncertainCommit(_, Some(work))) = error.get_ref().and_then(|e| e.downcast_ref())
	else {
		return false;
	};
	if !matches!(work.symlink_metadata(), Err(e) if e.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND as i32))
	{
		return false;
	}
	let (Ok(input), Ok(output)) = (source.symlink_metadata(), dest.symlink_metadata()) else {
		return false;
	};
	input.is_file()
		&& output.is_file()
		&& super::ordinary(&input)
		&& super::ordinary(&output)
		&& input.file_size() == output.file_size()
		&& input.last_write_time() == output.last_write_time()
}

//------------------------------------------------------------------------------
/** 未確定の dest は変更せず親だけを再照会します。progress の停止要求または復旧不能時は失敗を返します */
//------------------------------------------------------------------------------
pub(super) fn reconnect(dest: &Path, progress: &super::Progress) -> io::Result<()> {
	let parent = dest.parent().ok_or(io::ErrorKind::InvalidInput)?;
	retry_io(
		&progress.stop,
		&progress.retrying,
		RETRY_DELAYS,
		transient,
		|| {
			let meta = parent.symlink_metadata()?;
			if meta.is_dir() && super::ordinary(&meta) {
				Ok(())
			} else {
				Err(io::ErrorKind::InvalidInput.into())
			}
		},
	)
}

/// 作業ファイル転送と読み取り専用の復旧確認に使う待ち秒数
const RETRY_DELAYS: &[u64] = &[2, 5, 10, 20, 30, 30, 30];

//------------------------------------------------------------------------------
/** stop を監視して attempt の失敗を retryable で判定し、delays の秒数だけ retrying に待機を計上します。確定、退避、削除には使用しません */
//------------------------------------------------------------------------------
fn retry_io<T>(
	stop: &AtomicBool,
	retrying: &AtomicUsize,
	delays: &[u64],
	retryable: fn(&io::Error) -> bool,
	mut attempt: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
	let mut waits = delays.iter();
	loop {
		if stop.load(Ordering::Relaxed) {
			return Err(io::ErrorKind::Interrupted.into());
		}
		let error = match attempt() {
			Ok(value) => return Ok(value),
			Err(e) => e,
		};
		if !retryable(&error) {
			return Err(error);
		}
		let Some(&seconds) = waits.next() else {
			return Err(error);
		};
		retrying.fetch_add(1, Ordering::Relaxed);
		for _ in 0..seconds * 10 {
			if stop.load(Ordering::Relaxed) {
				break;
			}
			std::thread::sleep(std::time::Duration::from_millis(100));
		}
		retrying.fetch_sub(1, Ordering::Relaxed);
	}
}

//------------------------------------------------------------------------------
/** 新規作業名への転送中だけ、通信断と排他作成の競合を再試行対象とします */
//------------------------------------------------------------------------------
fn retryable_stage(error: &io::Error) -> bool {
	// SMB の作成応答が失われると、再接続後に同じ作業名が既存と報告される場合がある
	transient(error) || error.kind() == io::ErrorKind::AlreadyExists
}

//------------------------------------------------------------------------------
/** 専用コピーの作業名を試行ごとに新規発行し、成功した作業ファイルの所有権だけを返します */
//------------------------------------------------------------------------------
fn stage_retry(
	source: &Path,
	destination: &Path,
	stop: &AtomicBool,
	bytes: &AtomicU64,
	method: Method,
	retrying: &AtomicUsize,
) -> io::Result<Staged> {
	retry_io(stop, retrying, RETRY_DELAYS, retryable_stage, || {
		stage(
			source,
			destination,
			destination.with_file_name(work_name()?),
			stop,
			bytes,
			method,
		)
	})
}

//------------------------------------------------------------------------------
/**
 * `source` を完成先 `destination` と同じ親の作業名 `work` に排他コピーします。
 * `stop` と `bytes` は同期呼び出し中だけ借用し、method で転送できた場合だけ作業ファイルを返します。
 * 作業名の競合時には既存の項目を保持し、進捗通知での中断時は OS が部分出力を削除します
 */
//------------------------------------------------------------------------------
fn stage(
	source: &Path,
	destination: &Path,
	work: PathBuf,
	stop: &AtomicBool,
	bytes: &AtomicU64,
	method: Method,
) -> io::Result<Staged> {
	let mut target = wide_path(destination)?;
	// FileRenameInfo の名前長に終端を含めない
	target.pop();
	let output = transfer(source, &work, stop, bytes, method)?;
	Ok(Staged {
		path: work,
		output,
		target,
	})
}

//------------------------------------------------------------------------------
/**
 * 同期ワーカーで固定済みの通常ファイル source を、指定された作業名 work に排他コピーします。
 * 呼び出し側は両親フォルダと入力を固定し、読取専用でない入力と新規の絶対パスを渡します。
 * 作成時と同一のファイルだけを読み戻し用に排他で開き、所有ハンドルを返します。
 * 成功後の本文照合、停止要求 stop の再確認、確定または作業ファイルの回収は呼び出し側が行います。
 * 中止や転送失敗時は既存の項目を維持し、所有を確認できない作業名を削除しません
 */
//------------------------------------------------------------------------------
pub(in crate::win32) fn stage_sync(
	source: &Path,
	work: &Path,
	stop: &AtomicBool,
) -> io::Result<File> {
	// 他のワーカーによる停止要求も、共有への問い合わせ前に確認する
	if stop.load(Ordering::Relaxed) {
		return Err(io::ErrorKind::Interrupted.into());
	}
	// 同じパスが渡された場合はコピーを開始しない
	if source == work {
		return Err(io::ErrorKind::AlreadyExists.into());
	}
	// 同期の進捗は検証と確定が済んだ件数で通知するため、転送量はこの一件だけで保持する
	let bytes = AtomicU64::new(0);
	// 拡張転送を使える方向に限ってローカルの入力サイズとスパース属性を取得する
	let mut method = Method::Regular;
	// ネットワーク上の入力の再照会を避ける
	if network(work) && !network(source) {
		let meta = source.symlink_metadata()?;
		// 通常コピーと同じ閾値で、大容量送信時の I/O サイズ指定と未割り当て領域の維持を使う
		if meta.len() >= super::LARGE_FILE_BYTES {
			let sparse = meta.file_attributes() & win::FILE_ATTRIBUTE_SPARSE_FILE != 0;
			method = Method::Large { sparse };
		}
	}
	// どちらの方式でも同期側の作業名へ直接転送し、作成した実体の所有権を引き継ぐ
	let output = transfer(source, work, stop, &bytes, method)?;
	work::open_for_sync(output, work)
}

//------------------------------------------------------------------------------
/**
 * source を work に method で排他転送し、作成時のハンドルの複製を返します。
 * ワーカーから借りた stop と bytes を進捗通知で使用します。通知前の引数拒否に限り通常方式を選びます。
 * 作成時の実体を保持できないときは確定・回収のために名前を使わず、作業名を診断に残します
 */
//------------------------------------------------------------------------------
fn transfer(
	source: &Path,
	work: &Path,
	stop: &AtomicBool,
	bytes: &AtomicU64,
	method: Method,
) -> io::Result<OwnedHandle> {
	let from = wide_path(source)?;
	let temporary = wide_path(work)?;
	let progress = Progress::new(stop, bytes);
	// 拡張引数が未対応のときだけ作業名の不在と停止要求を再確認する
	let result = match method {
		Method::Regular => regular_stage(&from, &temporary, &progress),
		Method::Large { sparse } => match large_stage(&from, &temporary, &progress, sparse) {
			Ok(true) => Ok(()),
			Ok(false) => {
				// 生成済みの項目や競合した名前を使って再実行しない
				if work.try_exists()? {
					return Err(io::ErrorKind::AlreadyExists.into());
				}
				// 通常方式に移る直前にも中止できる
				if stop.load(Ordering::Relaxed) {
					return Err(io::ErrorKind::Interrupted.into());
				}
				regular_stage(&from, &temporary, &progress)
			}
			Err(error) => Err(error),
		},
	};
	// 未確定の試行を進捗から引き、次の試行と二重に加算しない
	if result.is_err() {
		bytes.fetch_sub(progress.reported.load(Ordering::Relaxed), Ordering::Relaxed);
	}
	// 複製失敗に伴う OS の取消結果では、原因となったエラーを優先する
	let error = match progress.output.into_inner() {
		Some(Ok(output)) => return result.map(|()| output),
		Some(Err(error)) => error,
		None => {
			result?;
			io::ErrorKind::Unsupported.into()
		}
	};
	Err(io::Error::new(
		error.kind(),
		format!(
			"作業ファイル {} の実体を保持できません。{error}",
			work.display()
		),
	))
}

//------------------------------------------------------------------------------
/**
 * 終端付き UTF-16 の source から temporary に排他コピーし、progress に実体と転送量を記録します。
 * 中断時は OS に部分出力の削除を要求し、競合や転送失敗時は再実行しません
 */
//------------------------------------------------------------------------------
fn regular_stage(source: &[u16], temporary: &[u16], progress: &Progress<'_>) -> io::Result<()> {
	// OS が各スライス内で確実に終端を検出できる場合だけ渡す
	if source.last() != Some(&0) || temporary.last() != Some(&0) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	// SMB の転送方式とバッファ管理は OS に任せる。排他作成に失敗した名前は削除しない
	// SAFETY: NUL 終端した両パスと進捗は同期 API の復帰まで有効。停止は通知経由だけで渡す
	let copied = unsafe {
		CopyFileExW(
			source.as_ptr(),
			temporary.as_ptr(),
			Some(report),
			std::ptr::from_ref(progress).cast(),
			null_mut(),
			COPY_FILE_FAIL_IF_EXISTS,
		)
	};
	// PROGRESS_CANCEL の場合は OS が作業ファイルを削除する。他の失敗を停止で隠さない
	if copied == 0 {
		let error = io::Error::last_os_error();
		// 通信エラーと停止が重なっても、通知で中断した場合に限り取消として扱う
		if error.raw_os_error() == Some(ERROR_REQUEST_ABORTED as i32)
			&& progress.stop.load(Ordering::Relaxed)
		{
			return Err(io::ErrorKind::Interrupted.into());
		}
		return Err(error);
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 同一共有を使う別の PC や別ジョブと重なりにくい作業名を返します。
 * 乱数生成失敗時にはファイルを作成せずに終了します。排他性は OS の新規作成で保証します
 */
//------------------------------------------------------------------------------
pub(in crate::win32) fn work_name() -> io::Result<String> {
	let mut id = [0; 16];
	// SAFETY: システム乱数を選択し、指定バイト数を書き込める配列を呼び出し中だけ貸す
	let status = unsafe {
		BCryptGenRandom(
			null_mut(),
			id.as_mut_ptr(),
			id.len() as u32,
			BCRYPT_USE_SYSTEM_PREFERRED_RNG,
		)
	};
	// 生成に失敗した場合は、固定した名前を代用しない
	if status < 0 {
		return Err(io::Error::other(format!("BCryptGenRandom 0x{status:08X}")));
	}
	Ok(format!(".hayate-{:032x}.tmp", u128::from_le_bytes(id)))
}

//------------------------------------------------------------------------------
/**
 * 通常または拡張形式の絶対パス `path` を NUL 終端した UTF-16 へ変換します。
 * 長いドライブ・UNC パスには拡張形式を用い、相対パス、別ストリーム、埋め込み NUL は拒否します
 */
//------------------------------------------------------------------------------
fn wide_path(path: &Path) -> io::Result<Vec<u16>> {
	// 名前の途中での切り詰めや、通常ファイル以外のストリームへの操作を防ぐ
	if !path.is_absolute()
		|| path
			.file_name()
			.is_none_or(|name| name.as_encoded_bytes().contains(&b':'))
		|| path.as_os_str().as_encoded_bytes().contains(&0)
	{
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
	// 作業名の方が完成名より長い場合も、個別に拡張形式へ切り替える
	if name.len() <= MAX_PATH as usize {
		return Ok(name);
	}
	// 拡張形式では OS が区切りや親参照を解釈しないため、通常の絶対パスだけ先に正規化する
	let (prefix, skip) = match path.components().next() {
		Some(Component::Prefix(p)) => match p.kind() {
			Prefix::Disk(_) => (r"\\?\", 0),
			Prefix::UNC(..) => (r"\\?\UNC\", 2),
			_ => return Ok(name),
		},
		_ => return Err(io::ErrorKind::InvalidInput.into()),
	};
	let absolute = std::path::absolute(path)?;
	Ok(prefix
		.encode_utf16()
		.chain(absolute.as_os_str().encode_wide().skip(skip))
		.chain([0])
		.collect())
}

//------------------------------------------------------------------------------
/**
 * Win32 の進捗通知から、同一ファイルの累計転送量の増加分だけをジョブへ加算します
 *
 * # Arguments
 *
 * `transferred` は全ストリームの累計（byte）、`context` はワーカーから借りた進捗です。
 * stream_number が 1 の開始時に destination を複製し、ハンドルの原本は OS に残します
 *
 * # Returns
 *
 * 停止要求または複製失敗なら部分出力を削除する取消、それ以外は続行を返します
 *
 * # Safety
 *
 * `context` は同期呼び出し中の初期化済み `Progress` を指す必要があります。
 * destination は通知中に OS が保持するハンドルです。失敗は進捗に記録し panic を境界に出しません
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn report(
	_total: i64,
	transferred: i64,
	_stream_size: i64,
	_stream_transferred: i64,
	stream_number: u32,
	reason: u32,
	_source: HANDLE,
	destination: HANDLE,
	context: *const c_void,
) -> u32 {
	// SAFETY: CopyFileExW は呼び出し中に限り、そのまま渡した進捗のアドレスを通知する
	let progress = unsafe { &*context.cast::<Progress<'_>>() };
	// 代替ストリームのハンドルを改名・回収に使わない
	if reason == win::CALLBACK_STREAM_SWITCH && stream_number == 1 {
		// SAFETY: 最初のストリームの作成通知で OS が貸す宛先を通知中に複製する
		if !unsafe { retain_output(progress, destination) } {
			return PROGRESS_CANCEL;
		}
	}
	// 各値は単独で完結し、他のメモリを公開しないので Relaxed で読み書きする
	let current = u64::try_from(transferred).unwrap_or_default();
	progress.record(current);
	// ごく小さいファイルでも最初の通知から中断できるようにする
	if progress.stop.load(Ordering::Relaxed) {
		return PROGRESS_CANCEL;
	}
	PROGRESS_CONTINUE
}

//------------------------------------------------------------------------------
/**
 * 転送に成功した自分の作業ファイル `staged` を、置換を許可せず確定します。
 * `stop` による取消や改名失敗時は作成時のハンドルで回収し、後始末失敗時には作業名を返します
 */
//------------------------------------------------------------------------------
fn commit(staged: Staged, stop: &AtomicBool) -> io::Result<()> {
	// 最終通知以降の停止もここで扱い、改名成功後に届いた停止では完成品を取り消さない
	let error = if stop.load(Ordering::Relaxed) {
		io::ErrorKind::Interrupted.into()
	} else {
		// 成功後は作業名を参照せず、完成したファイルのハンドルを閉じる
		match rename_handle(staged.output.as_handle(), &staged.target) {

			Ok(()) => return Ok(()),
			Err(error) => error,
		}
	};
	let lost = transient(&error);
	let failure = work::cleanup_error(staged.output, &staged.path, error);
	if lost && !uncertain(&failure) {
		return Err(io::Error::new(
			failure.kind(),
			UncertainCommit(failure.to_string(), None),
		));
	}
	Err(failure)
}

//------------------------------------------------------------------------------
/**
 * ワーカーで大容量ファイルを共有へ送ります。source と destination は選択時の絶対パスです。
 * sparse は列挙時のスパース属性で、未割り当て領域の維持に使います。
 * stop を監視し bytes に転送量、retrying に通信復旧待ちの件数を反映します。既存名は置換せず、中止と競合時には確定しません
 */
//------------------------------------------------------------------------------
pub(super) fn copy_large(
	source: &Path,
	destination: &Path,
	sparse: bool,
	stop: &AtomicBool,
	bytes: &AtomicU64,
	retrying: &AtomicUsize,
) -> io::Result<()> {
	copy_with(
		source,
		destination,
		stop,
		bytes,
		Method::Large { sparse },
		retrying,
	)
}

/// 上書きの承認対象です。パスが同じでも実体、内容の更新、属性変更があれば置換しません
#[derive(PartialEq, Eq)]
pub(super) struct Stamp {
	/// ボリュームとファイル番号です
	id: [u32; 3],
	/// 作成日時、更新日時、長さと属性です
	state: (u64, u64, u64, u32),
}

impl Stamp {
	//------------------------------------------------------------------------------
	/** 再開時の省略を許可するため、列挙時の長さと最終更新日時が完全一致するかを返します */
	//------------------------------------------------------------------------------
	pub(super) fn matches(&self, source: &std::fs::Metadata) -> bool {
		self.state.1 == source.last_write_time() && self.state.2 == source.file_size()
	}

	//------------------------------------------------------------------------------
	/** リンクをたどらず path を識別します。確定時だけ変更・削除を排他にして改名権限を要求します */
	//------------------------------------------------------------------------------
	fn open(path: &Path, commit: bool) -> io::Result<(File, Self)> {
		let mut options = File::options();
		options.custom_flags(win::FILE_FLAG_OPEN_REPARSE_POINT);
		if commit {
			options
				.access_mode(win::FILE_READ_ATTRIBUTES | win::DELETE)
				.share_mode(win::FILE_SHARE_READ);
		} else {
			options.access_mode(win::FILE_READ_ATTRIBUTES);
		}
		let file = options.open(path)?;
		let id = work::identity(&file)?;
		let m = file.metadata()?;
		let state = (
			m.creation_time(),
			m.last_write_time(),
			m.file_size(),
			m.file_attributes(),
		);
		Ok((file, Self { id, state }))
	}

	//------------------------------------------------------------------------------
	/** 確認前の宛先を記録し、別名を通した自己コピーは拒否します */
	//------------------------------------------------------------------------------
	pub(super) fn capture(source: &Path, dest: &Path) -> io::Result<Self> {
		let (_, expected) = Self::open(dest, false)?;
		if source.canonicalize()? == dest.canonicalize()? {
			return Err(io::ErrorKind::AlreadyExists.into());
		}
		Ok(expected)
	}

	//------------------------------------------------------------------------------
	/** 新規コピーと同じ方法で転送し、retrying に通信復旧待ちの件数を反映します。承認後に変わった宛先や中止時には作業ファイルだけを回収します */
	//------------------------------------------------------------------------------
	pub(super) fn replace(
		&self,
		source: &Path,
		dest: &Path,
		large: Option<bool>,
		stop: &AtomicBool,
		bytes: &AtomicU64,
		retrying: &AtomicUsize,
	) -> io::Result<()> {
		// 読み取り専用の既存ファイルは変更しない。大きな作業ファイルも作成せず次の項目に進む
		if self.state.3 & win::FILE_ATTRIBUTE_READONLY != 0 {
			return Err(io::Error::from_raw_os_error(
				windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED as i32,
			));
		}
		let method = large.map_or(Method::Regular, |sparse| Method::Large { sparse });
		let staged = stage_retry(source, dest, stop, bytes, method, retrying)?;
		match self.install(&staged, dest, stop) {
			Ok((old, backup)) => Self::discard(old, backup),
			Err(e) => Err(work::cleanup_error(staged.output, &staged.path, e)),
		}
	}

	//------------------------------------------------------------------------------
	/** 退避から確定または復元までは中断しません。第三者の出力は置換せず、復元失敗時は退避先を返します */
	//------------------------------------------------------------------------------
	fn install(
		&self,
		staged: &Staged,
		dest: &Path,
		stop: &AtomicBool,
	) -> io::Result<(File, PathBuf)> {
		let backup = dest.with_file_name(format!("{}.bak", work_name()?));
		let mut name = wide_path(&backup)?;
		name.pop();
		let (old, current) = Self::open(dest, true)?;
		if &current != self {
			return Err(io::Error::from_raw_os_error(
				windows_sys::Win32::Foundation::ERROR_FILE_INVALID as i32,
			));
		}
		if stop.load(Ordering::Relaxed) {
			return Err(io::ErrorKind::Interrupted.into());
		}
		rename_handle(old.as_handle(), &name)?;
		if let Err(e) = rename_handle(staged.output.as_handle(), &staged.target) {
			rename_handle(old.as_handle(), &staged.target).map_err(|restore| {
				io::Error::other(format!("{e}  {restore}  {}", backup.display()))
			})?;
			return Err(e);
		}
		Ok((old, backup))
	}

	//------------------------------------------------------------------------------
	/** 完成品の確定後は退避した old だけを削除し、失敗時は退避名 backup を返します */
	//------------------------------------------------------------------------------
	fn discard(old: File, backup: PathBuf) -> io::Result<()> {
		let info = win::FILE_DISPOSITION_INFO { DeleteFile: true };
		// SAFETY: 照合して退避した旧実体のハンドルに限り、初期化済みの削除要求を同期で渡す
		if unsafe {
			win::SetFileInformationByHandle(
				std::os::windows::io::AsRawHandle::as_raw_handle(&old),
				win::FileDispositionInfo,
				(&raw const info).cast(),
				size_of::<win::FILE_DISPOSITION_INFO>() as u32,
			)
		} == 0
		{
			return Err(io::Error::other(format!(
				"{}  {}",
				backup.display(),
				io::Error::last_os_error()
			)));
		}
		Ok(())
	}
}

/// 拡張引数の拒否と転送開始後の失敗を区別します
struct LargeProgress<'a> {
	/// 同期呼び出し元が保持する進捗です
	progress: &'a Progress<'a>,
	/// OS が最初の通知を返したかどうかです
	started: AtomicBool,
}

//------------------------------------------------------------------------------
/**
 * 終端付きの元パスから作業名へ同期転送し、progress に累計転送量を通知します。
 * sparse が真なら未割り当て領域の維持を要求します。
 * 引数未対応時だけ偽を返し、転送開始後のエラーはそのまま返して再実行しません
 */
//------------------------------------------------------------------------------
fn large_stage(
	source: &[u16],
	temporary: &[u16],
	progress: &Progress<'_>,
	sparse: bool,
) -> io::Result<bool> {
	// 終端のない配列を Win32 のパス引数に渡さない
	if source.last() != Some(&0) || temporary.last() != Some(&0) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let state = LargeProgress {
		progress,
		started: AtomicBool::new(false),
	};
	let options = win::COPYFILE2_EXTENDED_PARAMETERS_V2 {
		dwSize: size_of::<win::COPYFILE2_EXTENDED_PARAMETERS_V2>() as u32,
		dwCopyFlags: COPY_FILE_FAIL_IF_EXISTS
			// スパースファイルを選んだ場合だけ未割り当て領域の維持を要求する
			| if sparse {
				win::COPY_FILE_ENABLE_SPARSE_COPY
			} else {
				0
			},
		pProgressRoutine: Some(report_large),
		pvCallbackContext: std::ptr::from_ref(&state).cast_mut().cast(),
		ioDesiredSize: 16 * 1024 * 1024,
		..Default::default()
	};
	// SAFETY: V2 は dwSize で区別され、パス、進捗と構造体は同期処理終了まで生存する
	let hr = unsafe {
		win::CopyFile2(
			source.as_ptr(),
			temporary.as_ptr(),
			(&raw const options).cast(),
		)
	};
	// 作業名への同期転送に成功したときだけ確定処理へ進める
	if hr >= 0 {
		return Ok(true);
	}
	// 最初の通知を受けた後の失敗は引数の未対応と区別して再試行を防ぐ
	if hr == windows_sys::Win32::Foundation::E_INVALIDARG && !state.started.load(Ordering::Relaxed)
	{
		return Ok(false);
	}
	// Win32 由来の HRESULT から元のエラー番号を取り出す
	if hr as u32 & 0xffff0000 == 0x80070000 {
		let code = hr & 0xffff;
		// OS の取消結果と停止要求がそろった場合だけ利用者の中止として扱う
		if matches!(
			code as u32,
			ERROR_REQUEST_ABORTED | windows_sys::Win32::Foundation::ERROR_CANCELLED
		) && progress.stop.load(Ordering::Relaxed)
		{
			return Err(io::ErrorKind::Interrupted.into());
		}
		return Err(io::Error::from_raw_os_error(code));
	}
	Err(io::Error::other(format!("CopyFile2 HRESULT 0x{hr:08X}")))
}

//------------------------------------------------------------------------------
/**
 * 最初のストリームで宛先を複製し、完了した区間だけを合計して停止要求や複製失敗を Windows に伝えます
 *
 * # Safety
 *
 * message は CopyFile2 の有効な通知、context は呼出し元の LargeProgress を指す必要があります
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn report_large(
	message: *const win::COPYFILE2_MESSAGE,
	context: *const c_void,
) -> win::COPYFILE2_MESSAGE_ACTION {
	// SAFETY: 同期実行中の通知と開始時に渡した進捗だけを参照し、コールバック外へ持ち出さない
	let (notification, state) = unsafe { (&*message, &*context.cast::<LargeProgress<'_>>()) };
	state.started.store(true, Ordering::Relaxed);
	let progress = state.progress;
	// 通知ごとに有効な共用体の部分だけを参照する
	match notification.Type {
		win::COPYFILE2_CALLBACK_STREAM_STARTED => {
			// SAFETY: ストリームの開始通知なので対応する共用体メンバーが有効
			let stream = unsafe { notification.Info.StreamStarted };
			// 代替ストリームを除き、実体を保持できなければ直ちに中止する
			// SAFETY: 開始通知の宛先は OS が呼び出し中に保持する
			if stream.dwStreamNumber == 1
				&& !unsafe { retain_output(progress, stream.hDestinationFile) }
			{
				return win::COPYFILE2_PROGRESS_CANCEL;
			}
		}
		win::COPYFILE2_CALLBACK_CHUNK_FINISHED => {
			// SAFETY: 通知種別が完了した区間なので対応する共用体メンバーが有効
			progress.record(unsafe { notification.Info.ChunkFinished.uliTotalBytesTransferred });
		}
		_ => {}
	}
	// 次の区間へ進む前に停止要求をコピー処理に返す
	if progress.stop.load(Ordering::Relaxed) {
		win::COPYFILE2_PROGRESS_CANCEL
	} else {
		win::COPYFILE2_PROGRESS_CONTINUE
	}
}

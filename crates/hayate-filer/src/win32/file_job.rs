//------------------------------------------------------------------------------
/*!
 * - ファイル: file_job.rs
 * - 概要: 一覧で確定した独立したファイル操作を複数の専用スレッドで実行します
 * - バージョン: 01.45.00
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

use super::{
	Screen, archive, copy_dialog,
	rename::batch_worker::Undo,
	search_dialog::{self, Target},
	shell_menu::{self, Action},
	status, transfer,
};
use crate::shortcuts::{COMMAND_PROMPT, COPY, CUT, PASTE, POWERSHELL, RECYCLE};
use std::{
	io,
	os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
	path::PathBuf,
	ptr::null,
	sync::Arc,
	sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
	time::Instant,
};
use windows_sys::Win32::{
	Foundation::POINT,
	System::{DataExchange, Ole, Threading},
	UI::WindowsAndMessaging as wm,
};

mod archive_progress;
pub(super) mod reservation;
use reservation::Reservation;
/// クリップボード所有元の STA と転送 STA が共有する確定済みパスです
type Cache = Arc<std::sync::Mutex<Option<Arc<CopiedPaths>>>>;
mod deletion;
mod send_to;

pub(super) use deletion::Identity;

/// デスクトップにショートカットを作成します
pub(super) const DESKTOP: usize = 96;
/// Windows のスタートにピン留めを依頼します
pub(super) const PIN_START: usize = 97;

//------------------------------------------------------------------------------
/** パスの拡張子だけで「送る」の対象を判定し、一覧表示中の I/O を避けます */
//------------------------------------------------------------------------------
pub(super) fn can_send(path: &std::path::Path) -> bool {
	send_to::supported(path)
}

/// 貼り付けの着手・完了時に進捗と受信箱の確認を促します。通知自体はデータを保持しません
pub(super) const PASTE_CHANGED: u32 = wm::WM_APP + 6;

//------------------------------------------------------------------------------
/** 作業スレッドから主画面 owner に更新を促します。送信失敗時は定期確認で回収します */
//------------------------------------------------------------------------------
fn notify_paste(owner: usize) {
	// SAFETY: 依頼元の主画面に値だけを送り、画面状態やファイルをメッセージ経由で渡さない
	unsafe { wm::PostMessageW(owner as _, PASTE_CHANGED, 0, 0) };
}

/// 既定アプリで単一のファイルを開きます
pub(super) const OPEN: usize = 67;
/// PDF の分割と結合を専用タスクとして扱うメニュー番号です
pub(super) const PDF_PAGES: usize = 503;
/// ファイルのバイト単位の分割・結合です
pub(super) const PARTS: usize = 504;
/// ローカルに限ってごみ箱確認を省略する Del キー操作です
pub(super) const DELETE_KEY: usize = 65;
/// 確認を終えた共有上の削除の完了表示を識別します
const NETWORK_DELETE: usize = 66;
/// Shift+Delete による確認必須の完全削除です
pub(super) const PERMANENT: usize = 99;

//------------------------------------------------------------------------------
/** 一覧の未割り当てキーが Shift+Delete の場合だけ、完全削除の確認を要求します */
//------------------------------------------------------------------------------
pub(super) fn permanent_key(key: crate::shortcuts::Key) -> Option<usize> {
	(key.code == windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_DELETE
		&& key.shift
		&& !key.ctrl
		&& !key.alt)
		.then_some(PERMANENT)
}

/// ワーカーに渡す新規依頼と確認済みの操作を区別します
enum Task {
	/// 一覧で選択された文書の絶対パスです
	OpenDocument(PathBuf),
	/// 確定した順番の入力 PDF と分割範囲です
	Pages(Vec<PathBuf>, String),
	/// 分割・結合の確定入力と進捗です
	Parts(super::pdf_pages_dialog::Parts, Arc<transfer::Progress>),
	/// PC とドライブは依頼時の言語と配色で専用メニューを開き、PROPERTIES はドライブ照会だけを許します
	Compact(Request, &'static crate::language::Labels, bool),
	/// 貼り付け専用の進捗共有先を持ちます
	Paste(Paste, Arc<transfer::Progress>),
	/// 一覧で確定した操作です
	Start(Request, Option<Target>, Option<archive::Secret>),
	/// 縮小画像に表示された実体を照合してから開始する削除です
	DeleteImage(usize, PathBuf, Identity),
	/// 確認画面で承認された削除対象です
	Approved(deletion::Plan, Option<Target>),
}

/// 貼り付けとして実行するコピー元と宛先です
enum Paste {
	/// 通番で保護されたクリップボードと一件の宛先を使います
	Clipboard(Request),
	/// ドロップで確定した転送元だけを使います
	Drop {
		/// フォルダを直接指定したときだけ移動を検討します
		direct: bool,
		/// 転送するファイルやフォルダの絶対パスです
		sources: Vec<PathBuf>,
		/// ドロップ先のフォルダの絶対パスです
		destination: PathBuf,
	},
}

/// 確認が必要な場合は削除やコピーを保留したまま UI へ返します
enum Outcome {
	/// 宛先と未回答件数を渡し、UI が終了した場合は取り消します
	Overwrite(PathBuf, usize, usize, SyncSender<transfer::Decision>),
	/// 削除中の照会です。画面を閉じるときは承認せずに返信を破棄します
	Blocked(PathBuf, deletion::Issue, SyncSender<deletion::Answer>),
	/// 判定後に UI で開く文書または動画です
	Document(PathBuf, super::activate::Handler),
	/// 未展開の先頭書庫の入力と、誤入力後かどうかを UI に伝えます
	Password(Request, bool),
	/// 生成名と、移動元・移動先で同じ実体を照合できた場合だけ復元情報を返します
	Copied(transfer::Copies, Option<Undo>),
	/// ドロップ移動の完了または中断後に元の一覧も照合します
	DroppedMove(PathBuf, io::Result<transfer::Copies>, Option<Undo>),
	/// シェルの一部完了に備えて宛先の一覧を照合します
	ShellCopyFailed(io::Error),
	/// 全件の削除を確認した元のパスです
	Deleted(Vec<PathBuf>),
	/// 操作が完了したか、実行前の検査に失敗しました
	Done(io::Result<()>),
	/// 保存先と対象を特定した削除の確認待ちです
	Confirm(deletion::Plan),
}

//------------------------------------------------------------------------------
/** 固定ディスクと RAM ディスクだけを移動候補とし、ネットワークや不明な種類は除きます */
//------------------------------------------------------------------------------
fn local_drop_drive(kind: u32) -> bool {
	matches!(kind, 3 | 6)
}

//------------------------------------------------------------------------------
/** ドロップ元の親が一つで、宛先と同じローカルドライブ上ならその親を返します。不明時はコピーに限定します */
//------------------------------------------------------------------------------
fn move_origin<'a>(
	sources: &'a [PathBuf],
	destination: &std::path::Path,
) -> Option<&'a std::path::Path> {
	use std::path::{Component, Prefix};
	use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
	let parent = sources.first()?.parent()?;
	let Some(Component::Prefix(prefix)) = parent.components().next() else {
		return None;
	};
	let Prefix::Disk(letter) = prefix.kind() else {
		return None;
	};
	if destination.components().next() != Some(Component::Prefix(prefix))
		|| sources.iter().any(|p| p.parent() != Some(parent))
	{
		return None;
	}
	let root = [u16::from(letter), 58, 92, 0];
	// SAFETY: 終端付きのドライブルートを同期呼び出し中保持し、割当共有や不明な種類を除く
	if !local_drop_drive(unsafe { GetDriveTypeW(root.as_ptr()) }) {
		return None;
	}
	// 共有へのリンクや別ボリュームのマウント先を移動対象にしない
	let from = parent.canonicalize().ok()?;
	let to = destination.canonicalize().ok()?;
	(from != to && on_drive(&from, letter) && on_drive(&to, letter)).then_some(parent)
}

//------------------------------------------------------------------------------
/** 解決済みの path のボリュームが指定のドライブルートなら真、照会失敗なら偽を返します */
//------------------------------------------------------------------------------
fn on_drive(path: &std::path::Path, letter: u8) -> bool {
	use std::{
		os::windows::ffi::OsStrExt,
		path::{Component, Prefix},
	};
	use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;
	if !matches!(path.components().next(), Some(Component::Prefix(p)) if p.kind() == Prefix::VerbatimDisk(letter))
	{
		return false;
	}
	let full: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
	let mut root = vec![0; full.len() + 1];
	// SAFETY: 終端付きの絶対パスと区切り文字も収まる書き込み用配列を同期呼び出し中保持する
	let ok = unsafe { GetVolumePathNameW(full.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
	let root = root.strip_prefix(&[92, 92, 63, 92]).unwrap_or(&root);
	ok != 0 && root.starts_with(&[u16::from(letter), 58, 92, 0])
}

//------------------------------------------------------------------------------
/** ファイル操作用 STA で自スレッドの保留通知だけを配送し、別の変更依頼は受理しません */
//------------------------------------------------------------------------------
fn pump_shell_messages() {
	let mut message = wm::MSG::default();
	// SAFETY: 現在の STA のキューから取得したメッセージを同じスレッドで同期配送する
	unsafe {
		while wm::PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, wm::PM_REMOVE) != 0 {
			wm::TranslateMessage(&message);
			wm::DispatchMessageW(&message);
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 専用 STA がコピーの完了を待つ間もシェルやクリップボードの要求を配送します。
 * run には固定したパスと同期可能な状態のみを渡し、OLE オブジェクトは渡しません。
 * 起動失敗では書き込まず、実行中の異常終了では再試行せずエラーを返します
 */
//------------------------------------------------------------------------------
fn responsive_copy(
	run: impl FnOnce() -> io::Result<transfer::Copies> + Send,
) -> io::Result<transfer::Copies> {
	std::thread::scope(|scope| {
		// SAFETY: 無名の自動リセットイベントを新規作成し、成功時だけ所有権を引き取る
		let done = unsafe {
			let handle = Threading::CreateEventW(null(), 0, 0, null());
			if handle.is_null() {
				return Err(io::Error::last_os_error());
			}
			OwnedHandle::from_raw_handle(handle)
		};
		let signal = done.try_clone()?;
		let worker = std::thread::Builder::new().spawn_scoped(scope, move || {
			let result = run();
			// SAFETY: 同じイベントの複製を通知完了まで保持する
			unsafe {
				Threading::SetEvent(signal.as_raw_handle());
			}
			result
		})?;
		while !worker.is_finished() {
			// SAFETY: イベントは待機中有効。通知に失敗しても定期的にスレッドの終了を確認する
			let result = unsafe {
				wm::MsgWaitForMultipleObjects(1, &done.as_raw_handle(), 0, 500, wm::QS_ALLINPUT)
			};
			match result {
				1 => pump_shell_messages(),
				windows_sys::Win32::Foundation::WAIT_TIMEOUT => continue,
				_ => break,
			}
		}
		worker
			.join()
			.map_err(|_| io::Error::other("Copy worker stopped"))?
	})
}

//------------------------------------------------------------------------------
/**
 * 専用 STA で貼り付け元を確定し、別スレッドで行う独自コピーの着手を owner に非同期通知します。
 * 同じ通番を所有する間だけ copied の確定済みコピー元を直接使います。
 * 競合時は confirm で確認します。ドロップ元はシェルへの委譲時も確定したパスで渡します。失敗時に再実行しません。
 * 移動ではシェル実行の前後とも対象を確認できたときだけ、取り消し用の情報を返します
 */
//------------------------------------------------------------------------------
fn paste(
	request: Paste,
	progress: &transfer::Progress,
	clipboard: &mut super::archive_dialog::Clipboard,
	owner: usize,
	copied: Option<&CopiedPaths>,
	confirm: &(impl Fn(&std::path::Path, usize, usize) -> transfer::Decision + Sync),
) -> Outcome {
	match request {
		Paste::Clipboard(job) => {
			// 貼り付け先が一意に決まらなければ中止する
			let [destination] = job.paths.as_slice() else {
				return Outcome::Done(Err(io::ErrorKind::InvalidInput.into()));
			};
			let external;
			let sources = if let Some(saved) = copied.filter(|c| c.matches(job.sequence)) {
				&saved.paths
			} else {
				match transfer::paste_sources(job.sequence) {
					Ok(Some((paths, false))) => {
						external = paths;
						&external
					}
					// 切り取りの完了通知と特殊形式は従来どおりシェルに任せる
					Ok(Some((paths, true))) => {
						let _claim = match Reservation::transfer(&paths, destination, true) {
							Ok(value) => value,
							Err(error) => return Outcome::Done(Err(error)),
						};
						let undo = Undo::before_move(&paths, destination);
						return match execute(&job, clipboard) {
							Ok(()) => Outcome::Copied(
								transfer::shell_targets(&paths, destination),
								undo.and_then(Undo::after_move),
							),
							Err(error) => Outcome::Done(Err(error)),
						};
					}
					Ok(None) => return Outcome::Done(execute(&job, clipboard)),
					Err(error) => return Outcome::Done(Err(error)),
				}
			};
			let _claim = match Reservation::transfer(sources, destination, false) {
				Ok(value) => value,
				Err(error) => return Outcome::Done(Err(error)),
			};
			match responsive_copy(|| {
				transfer::copy_fixed(
					sources,
					destination,
					progress,
					|| notify_paste(owner),
					confirm,
				)
			}) {
				Ok(copies @ (transfer::Copies::Shell | transfer::Copies::ShellNames(_))) => {
					// シェル固有の形式だけ元の貼り付け操作を使う
					let result = execute(&job, clipboard);
					match result {
						Ok(()) => Outcome::Copied(copies, None),
						Err(error) => Outcome::ShellCopyFailed(error),
					}
				}
				Ok(copies) => Outcome::Copied(copies, None),
				Err(error) => Outcome::Done(Err(error)),
			}
		}
		Paste::Drop {
			sources,
			destination,
			direct,
		} => {
			let origin = direct
				.then(|| move_origin(&sources, &destination))
				.flatten();
			let _claim = match Reservation::transfer(&sources, &destination, origin.is_some()) {
				Ok(value) => value,
				Err(error) => return Outcome::Done(Err(error)),
			};
			if let Some(parent) = origin {
				let undo = Undo::before_move(&sources, &destination);
				let result = shell_menu::transfer_dropped(&sources, &destination, true);
				let undo = undo.and_then(Undo::after_move);
				return Outcome::DroppedMove(
					parent.to_owned(),
					result.map(|()| transfer::shell_targets(&sources, &destination)),
					undo,
				);
			}
			match responsive_copy(|| {
				transfer::copy_fixed(
					&sources,
					&destination,
					progress,
					|| notify_paste(owner),
					confirm,
				)
			}) {
				Ok(copies @ (transfer::Copies::Shell | transfer::Copies::ShellNames(_))) => {
					match shell_menu::transfer_dropped(&sources, &destination, false) {
						Ok(()) => Outcome::Copied(copies, None),
						Err(error) => Outcome::ShellCopyFailed(error),
					}
				}
				Ok(copies) => Outcome::Copied(copies, None),
				Err(error) => Outcome::Done(Err(error)),
			}
		}
	}
}

//------------------------------------------------------------------------------
/** 専用 STA で準備した plan を受け取り、要確認なら UI に返します。計画が無効なら変更しません */
//------------------------------------------------------------------------------
fn delete(plan: io::Result<deletion::Plan>, id: usize, ask: &deletion::Ask<'_>) -> Outcome {
	match plan {
		Ok(plan) if plan.network() || id != DELETE_KEY => Outcome::Confirm(plan),
		Ok(plan) => match plan.run_with(ask) {
			Ok(paths) => Outcome::Deleted(paths),
			Err(e) => Outcome::Done(Err(e)),
		},
		Err(error) => Outcome::Done(Err(error)),
	}
}

//------------------------------------------------------------------------------
/** 生成結果 result から一覧に追加する名前を取り出します。失敗時はエラーを保持します */
//------------------------------------------------------------------------------
fn created(result: io::Result<Vec<PathBuf>>) -> Outcome {
	match result {
		Ok(outputs) => Outcome::Copied(
			transfer::Copies::Names(
				outputs
					.into_iter()
					.filter_map(|p| p.file_name().map(|name| name.to_owned()))
					.collect(),
			),
			None,
		),
		Err(error) => Outcome::Done(Err(error)),
	}
}

//------------------------------------------------------------------------------
/** 分割・結合の失敗 error に対応する案内を言語 t から借用します */
//------------------------------------------------------------------------------
pub(super) fn parts_error(t: &crate::language::Labels, error: &io::Error) -> &'static str {
	match error.kind() {
		io::ErrorKind::InvalidInput => t.parts_invalid,
		io::ErrorKind::InvalidData => t.parts_incomplete,
		io::ErrorKind::AlreadyExists => t.parts_exists,
		io::ErrorKind::Interrupted => t.ftp_stopped,
		_ => t.parts_failed,
	}
}

/// 専用 STA がコピーに成功したときのパスとクリップボードの通番です
struct CopiedPaths {
	/// 公開した STA の識別子です
	thread: u32,
	/// シェルへの公開直後の通番です
	sequence: u32,
	/// 選択変更後にも維持する絶対パスです
	paths: Vec<PathBuf>,
}

impl CopiedPaths {
	//------------------------------------------------------------------------------
	/** 貼り付け開始時の通番と現在の所有スレッドを確認し、外部からの置換時には再利用しません */
	//------------------------------------------------------------------------------
	fn matches(&self, sequence: u32) -> bool {
		if sequence == 0 || sequence != self.sequence {
			return false;
		}
		// SAFETY: 所有ウィンドウのスレッドと通番だけを照会し、ハンドルを保持しません
		unsafe {
			let owner = DataExchange::GetClipboardOwner();
			!owner.is_null()
				&& wm::GetWindowThreadProcessId(owner, std::ptr::null_mut()) == self.thread
				&& DataExchange::GetClipboardSequenceNumber() == sequence
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 専用 STA で task を実行し、書庫の選択コピーには clipboard を使います。
 * 通常コピーが成功したときだけ copied に対象を引き継ぎます。
 * 通常コピーの着手は owner に非同期通知し、完了時にはコピーと移動を区別して返します。
 * 確認が必要な削除では対象を識別してから UI に返します。失敗した操作を再実行しません
 */
//------------------------------------------------------------------------------
fn dispatch(
	task: Task,
	clipboard: &mut super::archive_dialog::Clipboard,
	owner: usize,
	copied: &Cache,
	ask: &deletion::Ask<'_>,
	confirm: &(impl Fn(&std::path::Path, usize, usize) -> transfer::Decision + Sync),
) -> Outcome {
	let target = match &task {
		Task::OpenDocument(_)
		| Task::Parts(..)
		| Task::Pages(..)
		| Task::Paste(..)
		| Task::Compact(..)
		| Task::DeleteImage(..) => None,
		Task::Approved(_, target) | Task::Start(_, target, _) => target.as_ref(),
	};
	// 実行直前に要求元の対象が有効か再確認する
	if let Some(source) = target
		&& let Err(e) = source.validate()
	{
		return Outcome::Done(Err(e));
	}
	match task {
		Task::OpenDocument(path) => match super::activate::resolve(&path) {
			Ok(super::activate::Handler::Associated) => {
				Outcome::Done(super::activate::associated(&[path]))
			}
			Ok(kind) => Outcome::Document(path, kind),
			Err(err) => Outcome::Done(Err(err)),
		},
		Task::Pages(paths, ranges) => created(super::pdf_pages::run(&paths, &ranges)),
		Task::Parts(request, progress) => {
			progress.start_parts();
			created(super::file_parts::run(
				&request.paths,
				request.count,
				request.restore_bat,
				&progress,
			))
		}
		Task::Compact(job, labels, dark) => {
			let previous = super::theme::dark();
			super::theme::set(dark);
			let result = match job.id {
				PROPERTIES => shell_menu::drive_properties_menu(&job.paths, labels, job.point),
				COMPUTER_MENU => {
					shell_menu::invoke(&job.paths, Action::ComputerCompact(labels), job.point)
				}
				DRIVE_MENU => {
					shell_menu::invoke(&job.paths, Action::DriveCompact(labels), job.point)
				}
				_ => Err(io::ErrorKind::InvalidInput.into()),
			};
			super::theme::set(previous);
			Outcome::Done(result)
		}
		Task::Paste(request, progress) => {
			let snapshot = copied.lock().unwrap_or_else(|e| e.into_inner()).clone();
			paste(
				request,
				&progress,
				clipboard,
				owner,
				snapshot.as_deref(),
				confirm,
			)
		}
		Task::Approved(plan, _) => match plan.run_with(ask) {
			Ok(paths) => Outcome::Deleted(paths),
			Err(e) => Outcome::Done(Err(e)),
		},
		Task::Start(job, _, _) if matches!(job.id, RECYCLE | DELETE_KEY | PERMANENT) => delete(
			deletion::Plan::prepare_with(job.paths, job.id, ask),
			job.id,
			ask,
		),
		Task::DeleteImage(id, path, identity) => delete(
			deletion::Plan::prepare_image(path, id == PERMANENT, identity),
			id,
			ask,
		),
		Task::Start(mut job, _, secret) if job.id == EXTRACT => {
			// 複数書庫を順に展開し再試行の開始位置を記録する
			for (i, path) in job.paths.iter().enumerate() {
				let run = || archive::run(std::slice::from_ref(path), true, job.zip);
				let key = secret.as_ref().filter(|_| i == 0);
				let result = match key {
					Some(key) => archive::with_password(key, run),
					None => run(),
				};
				// 失敗した書庫より先に進まず原因を判別する
				if let Err(error) = result {
					// 再入力で完了済みの書庫を再展開しない
					if archive::needs_password(&error) {
						job.paths.drain(..i);
						return Outcome::Password(job, key.is_some());
					}
					return Outcome::Done(Err(error));
				}
			}
			Outcome::Done(Ok(()))
		}
		Task::Start(job, _, secret) if job.id >= COMPRESS => {
			// 未知の形式番号で作成を始めない
			let Some(format) = archive::WRITABLE.get(job.id - COMPRESS) else {
				return Outcome::Done(Err(io::ErrorKind::InvalidInput.into()));
			};
			let create = || archive::create(&job.paths, format, job.zip);
			let result = match secret {
				Some(key) => archive::with_password(&key, create),
				None => create(),
			};
			match result {
				Ok(name) => Outcome::Copied(transfer::Copies::Archive([name].into()), None),
				Err(error) => Outcome::Done(Err(error)),
			}
		}
		Task::Start(job, _, None) if job.id == COPY && job.members.is_empty() => {
			*copied.lock().unwrap_or_else(|e| e.into_inner()) = None;
			let result = execute(&job, clipboard);
			if result.is_ok() {
				// SAFETY: シェルのコピー完了後、遅延描画を要求せずに通番を取得します
				let sequence = unsafe { DataExchange::GetClipboardSequenceNumber() };
				let saved = CopiedPaths {
					// SAFETY: 現在のスレッド番号だけを取得します
					thread: unsafe { Threading::GetCurrentThreadId() },
					sequence,
					paths: job.paths,
				};
				if saved.matches(sequence) {
					*copied.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(saved));
				}
			}
			Outcome::Done(result)
		}
		Task::Start(job, _, secret) => Outcome::Done(match secret {
			Some(key) => archive::with_password(&key, || execute(&job, clipboard)),
			None => execute(&job, clipboard),
		}),
	}
}

/// 圧縮サブメニューの先頭。形式は archive::WRITABLE の順です
pub(super) const COMPRESS: usize = 100;
/// 対応するアーカイブ形式に共通の解凍操作番号
pub(super) const EXTRACT: usize = 61;
/// Windows のプロパティ画面
pub(super) const PROPERTIES: usize = 62;
/// 選択項目の標準メニュー
pub(super) const NATIVE: usize = 63;
/// PC 自体の専用メニュー。ファイルパスを持ちません
pub(super) const COMPUTER_MENU: usize = 95;
/// ドライブ直下の専用メニュー。現在の一覧は変更しません
pub(super) const DRIVE_MENU: usize = 98;
/// フォルダ背景の標準メニュー
pub(super) const BACKGROUND: usize = 64;

/// メニュー確定時の対象を所有し、後の選択変更から分離します
pub(super) struct Request {
	/// 操作を開始した時点の圧縮設定
	pub zip: crate::zip_settings::ZipSettings,
	/// 書庫からコピーする場合の確定済みメンバー
	pub members: Vec<archive::Member>,
	/// 実行する操作番号
	pub id: usize,
	/// 一覧から得た元のパス。貼り付け時は宛先、端末起動時は作業フォルダ一つです
	pub paths: Vec<PathBuf>,
	/// 標準メニューの表示位置
	pub point: POINT,
	/// 貼り付け開始後のクリップボード差し替えを検出します
	pub sequence: u32,
}

//------------------------------------------------------------------------------
/**
 * STA 上で job の確定済みの選択を扱い、複数フォルダのコピー・切り取りは一つの OLE データで渡します。
 * 貼り付け元の差し替えやクリップボードの更新失敗はエラーを返します
 */
//------------------------------------------------------------------------------
fn execute(job: &Request, clipboard: &mut super::archive_dialog::Clipboard) -> io::Result<()> {
	// 書庫内の項目は展開してからクリップボードに載せる
	if !job.members.is_empty() {
		return clipboard.copy(&job.paths[0], &job.members);
	}
	let action = match job.id {
		DESKTOP | PIN_START => return send_to::send(job),
		OPEN => return super::activate::associated(&job.paths),
		COMMAND_PROMPT | POWERSHELL => return super::console::launch(job.id, &job.paths),
		COPY => Action::Copy,
		CUT => Action::Cut,
		PASTE => {
			// SAFETY: 現在のウィンドウステーションの通番だけを取得する
			if unsafe { DataExchange::GetClipboardSequenceNumber() } != job.sequence {
				return Err(io::Error::other("Clipboard changed"));
			}
			Action::Paste
		}
		PROPERTIES => Action::Properties,
		NATIVE => Action::Native,
		BACKGROUND => Action::Background,
		_ => return Err(io::ErrorKind::InvalidInput.into()),
	};
	// 共通の親を持たない場合だけ、同じシェルフォルダに対する操作を迂回する
	if matches!(job.id, COPY | CUT)
		&& job
			.paths
			.windows(2)
			.any(|pair| pair[0].parent() != pair[1].parent())
	{
		super::drag_source::clipboard(&job.paths, job.id == CUT)?;
	} else {
		shell_menu::invoke(&job.paths, action, job.point)?;
	}
	// シェルはクリップボードへのアクセスが拒否されても成功を返す場合がある
	if matches!(job.id, COPY | CUT)
		// SAFETY: 遅延描画を要求せず、通番とファイル一覧形式の有無だけを照会する
		&& unsafe {
			DataExchange::GetClipboardSequenceNumber() == job.sequence
				|| DataExchange::IsClipboardFormatAvailable(u32::from(Ole::CF_HDROP)) == 0
		} {
		return Err(io::ErrorKind::PermissionDenied.into());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 専用 STA がクリップボードの遅延描画とシェルのメッセージを処理します。送信側の終了時に所有中のデータを確定します */
//------------------------------------------------------------------------------
fn worker(
	requests: Receiver<Task>,
	results: SyncSender<Outcome>,
	wake: Arc<OwnedHandle>,
	owner: usize,
	copied: Cache,
) {
	// SAFETY: 新規スレッドの OLE 初期化。成功時は同じスレッドで一度終了する
	if unsafe { Ole::OleInitialize(null()) } < 0 {
		return;
	}
	let mut clipboard = super::archive_dialog::Clipboard::default();
	let mut published = false;

	// 要求の切断または終了通知まで専用スレッドで処理する
	loop {
		match requests.try_recv() {
			Ok(job) => {
				let paste = matches!(&job, Task::Paste(..));
				published |=
					matches!(&job,Task::Start(request,..) if matches!(request.id,COPY|CUT));
				// 受信側の終了後には新しい依頼を実行しない
				if results
					.send(dispatch(
						job,
						&mut clipboard,
						owner,
						&copied,
						&|path, issue| {
							// UI スレッドでは待たず、回答経路が消えたときは中止する
							let (send, recv) = mpsc::sync_channel(1);
							if results
								.send(Outcome::Blocked(path.to_owned(), issue, send))
								.is_err()
							{
								return deletion::Answer::Cancel;
							}
							recv.recv().unwrap_or(deletion::Answer::Cancel)
						},
						&|path, count, same| {
							let (send, recv) = mpsc::sync_channel(1);
							if results
								.send(Outcome::Overwrite(path.to_owned(), count, same, send))
								.is_err()
							{
								return transfer::Decision::Cancel;
							}
							notify_paste(owner);
							recv.recv().unwrap_or(transfer::Decision::Cancel)
						},
					))
					.is_err()
				{
					break;
				}
				// 完了結果を回収可能にしてから、進捗画面を閉じるための通知を送る
				if paste {
					notify_paste(owner);
				}
			}
			Err(TryRecvError::Disconnected) => break,
			Err(TryRecvError::Empty) => {
				if published {
					clipboard.collect();
					let mut cache = copied.lock().unwrap_or_else(|e| e.into_inner());
					if cache
						.as_ref()
						.is_some_and(|entry| !entry.matches(entry.sequence))
					{
						*cache = None;
					}
				}
			}
		}
		pump_shell_messages();
		// SAFETY: 共有する自動リセットイベントは待機終了後まで有効
		unsafe {
			wm::MsgWaitForMultipleObjects(1, &wake.as_raw_handle(), 0, 50, wm::QS_ALLINPUT);
		}
	}
	clipboard.finish();
	// SAFETY: この STA が設定した OLE データを解放前に実体化する
	unsafe {
		if published {
			Ole::OleFlushClipboard();
		}
		Ole::OleUninitialize();
	}
}

/// 操作ごとに独立した専用 STA を割り当て、列挙の世代とは独立に完了を回収します
#[derive(Default)]
pub(super) struct Jobs {
	/// 親だけが保持する再利用可能な独立 STA です。親 STA はクリップボードの所有に使います
	lanes: Vec<Jobs>,
	/// 最後に受理した操作のスロットです
	last: Option<usize>,
	/// 切り取りまたはドロップで操作履歴に移動を追加する可能性があります
	may_move: bool,
	/// 実行終了まで維持する変更対象です
	reservation: Option<Arc<Reservation>>,
	/// 所有元 STA と通番を確認するための共有情報です
	cache: Cache,
	/// 退避中の確認と進捗を保持し、主画面では閲覧を許可します
	offload: Option<transfer::Offload>,
	/// 所有元の UI へポインタを含まない完了通知を送るための宛先です
	owner: usize,
	/// ワーカーと寿命を共有する自動リセットイベントです
	wake: Option<Arc<OwnedHandle>>,
	/// 初回操作時に起動し、終了要求で送信側を閉じます
	tx: Option<SyncSender<Task>>,
	/// 受理済み操作の応答。切断は終了またはワーカー異常です
	rx: Option<Receiver<Outcome>>,
	/// 未完了の操作番号
	active: Option<usize>,
	/// 操作開始時の対象フォルダ。完了時に現在のペインを照合します
	folder: Option<PathBuf>,
	/// 直近の切り取り元。貼り付けが移動の場合はここも照合します
	cut: Option<PathBuf>,
	/// 検索から起動した場合だけ保持する対象です。確認を挟む場合も変更しません
	search: Option<Target>,
	/// サムネイルを閉じた後に別の一覧へ確認や通知を送らないための発行元です
	pub(super) gallery: Option<super::viewer::gallery::Origin>,
	/// 現在の貼り付けだけが更新できる進捗情報と UI スレッド専用の画面です
	progress: Option<copy_dialog::Display>,
	/// 書庫操作と完全削除で保持し、結果回収時に UI スレッドで破棄します
	archive_progress: Option<archive_progress::Display>,
	/// 現在の貼り付け中に終了を取り消した時刻。次の操作には引き継ぎません
	exit_notice: Option<Instant>,
}

impl Jobs {
	//------------------------------------------------------------------------------
	/** クリップボード以外の操作に空き STA を割り当てます。上限時は実行中の操作を保持します */
	//------------------------------------------------------------------------------
	fn free_lane(&mut self) -> Option<usize> {
		let index = self
			.lanes
			.iter()
			.position(|j| j.active.is_none() && j.offload.is_none())
			.unwrap_or(self.lanes.len());
		if index == self.lanes.len() {
			if index >= 16 {
				return None;
			}
			self.lanes.push(Self {
				owner: self.owner,
				cache: Arc::clone(&self.cache),
				..Self::default()
			});
		}

		Some(index)
	}

	//------------------------------------------------------------------------------
	/** 一覧の source を固定して退避画面を開きます。実行中の変更と競合する場合は既存の画面を保ちます */
	//------------------------------------------------------------------------------
	pub(super) fn offload(&mut self, ui: &mut Screen, source: &std::path::Path) -> io::Result<()> {
		let Some(index) = self.free_lane() else {
			return status::notice(ui, ui.layout.language.labels().context_busy);
		};
		if let Some(window) = transfer::Offload::new(ui, source)? {
			self.lanes[index].offload = Some(window);
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** UI で通常コピー中の作成済み項目を受け取り、未確定の操作では一覧の反映を延期します */
	//------------------------------------------------------------------------------
	pub(super) fn defer_listing(&self, live: &mut super::list::live::Live) -> bool {
		let mut defer = true;
		for lane in &self.lanes {
			if lane.active == Some(PASTE) && !lane.defer_listing(live) {
				defer = false;
			}
		}
		if self.active == Some(PASTE)
			&& let Some(progress) = &self.progress
			&& let Some(folder) = &self.folder
			&& let Some(names) = progress.shared.take_outputs()
		{
			if !names.is_empty() {
				live.push((folder.clone(), Some(names)));
			}
			return false;
		}
		defer && self.busy()
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで主画面に完了を知らせる窓口を作ります。終了時は主画面の破棄前に結果を回収します */
	//------------------------------------------------------------------------------
	pub(super) fn new(owner: windows_sys::Win32::Foundation::HWND) -> Self {
		Self {
			owner: owner as usize,
			..Self::default()
		}
	}

	//------------------------------------------------------------------------------
	/** 一覧の Esc で進行中の通常コピーや分割・結合に停止を要求します。完了は poll で受け取ります */
	//------------------------------------------------------------------------------
	pub(super) fn cancel_copy(&self) -> bool {
		// 複数の転送中は一覧の Esc で別の操作を取り消さない
		let mut copies = self.lanes.iter().filter(|job| job.progress.is_some());
		if let Some(one) = copies.next() {
			return copies.next().is_none() && one.cancel_copy();
		}
		self.progress
			.as_ref()
			.is_some_and(|progress| progress.shared.cancel())
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで msg を退避、コピーまたは書庫の進捗画面が処理したときだけ真を返します */
	//------------------------------------------------------------------------------
	pub(super) fn input(&mut self, msg: &wm::MSG) -> bool {
		if self.lanes.iter_mut().any(|job| job.input(msg))
			|| transfer::Offload::input(&mut self.offload, msg)
		{
			return true;
		}
		self.progress
			.as_ref()
			.is_some_and(|progress| progress.input(msg))
			|| self
				.archive_progress
				.as_mut()
				.is_some_and(|progress| progress.input(msg))
	}

	//------------------------------------------------------------------------------
	/** 退避、貼り付けまたは分割・結合の受理から結果回収まで、Windows への委譲中も含めて真を返します */
	//------------------------------------------------------------------------------
	pub(super) fn transferring(&self) -> bool {
		self.lanes.iter().any(Self::transferring)
			|| matches!(self.active, Some(PASTE | PARTS))
			|| self.offload.as_ref().is_some_and(transfer::Offload::busy)
	}

	//------------------------------------------------------------------------------
	/** 転送・削除・書庫処理・PDF 加工中に変更ジョブを占有せず閲覧できる場合に真を返します */
	//------------------------------------------------------------------------------
	pub(super) fn allows_browsing(&self) -> bool {
		self.lanes.iter().any(Self::busy)
			|| self.transferring()
			|| matches!(
				self.active,
				Some(
					RECYCLE
						| DELETE_KEY
						| PERMANENT
						| NETWORK_DELETE
						| EXTRACT
						| PDF_PAGES
						| COMPRESS..
				)
			)
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで転送中の終了取消を案内します。表示に失敗しても転送と操作受付を維持します */
	//------------------------------------------------------------------------------
	pub(super) fn notify_exit_blocked(&mut self, ui: &mut Screen) {
		self.exit_notice = Some(Instant::now());
		for job in &mut self.lanes {
			job.exit_notice = self.exit_notice;
		}
		let text = ui.layout.language.labels().paste_exit_blocked;
		let _ = status::notice(ui, text);
	}

	//------------------------------------------------------------------------------
	/** 操作結果をまだ回収していない間は、競合する改名を抑止します */
	//------------------------------------------------------------------------------
	pub(super) fn busy(&self) -> bool {
		self.lanes.iter().any(Self::busy)
			|| self.active.is_some()
			|| self.offload.as_ref().is_some_and(transfer::Offload::busy)
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで起動対象を固定します。受付失敗や競合では現在の一覧を保ちます */
	//------------------------------------------------------------------------------
	pub(super) fn open_document(&mut self, ui: &mut Screen, path: PathBuf) -> io::Result<()> {
		let labels = ui.layout.language.labels();
		if !self.enqueue_task(OPEN, None, None, Task::OpenDocument(path), None) {
			return status::notice(ui, labels.open_failed);
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 変更処理中に閲覧用 STA で受け付ける操作だけを判定します */
	//------------------------------------------------------------------------------
	fn separate_properties(&self, id: usize) -> bool {
		matches!(id, PROPERTIES | DRIVE_MENU) && self.allows_browsing()
	}

	//------------------------------------------------------------------------------
	/** UI で受けた request のうち変更処理中の照会だけを drive_jobs に渡します。競合時も既存ジョブと進捗を維持します */
	//------------------------------------------------------------------------------
	pub(super) fn submit_menu(
		&mut self,
		ui: &mut Screen,
		drive_jobs: &mut Jobs,
		mut request: Request,
	) -> io::Result<()> {
		if !self.separate_properties(request.id) {
			return self.submit(ui, request);
		}
		let labels = ui.layout.language.labels();
		// 直前に閉じたメニューの完了をタイマーより先に回収する
		drive_jobs.poll(ui)?;
		// 一覧とツリーで選択済みのプロパティは直接開く
		if request.id == PROPERTIES {
			return if drive_jobs.start(request) {
				Ok(())
			} else {
				status::notice(ui, labels.context_error)
			};
		}
		// 受理後に削除や転送が完了しても取り外しや標準操作には切り替えない
		request.id = PROPERTIES;
		if drive_jobs.enqueue_task(
			PROPERTIES,
			None,
			None,
			Task::Compact(request, labels, super::theme::dark()),
			None,
		) {
			Ok(())
		} else {
			status::notice(ui, labels.context_error)
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドから一件を予約します。満杯・開始失敗時は要求を実行せず表示で通知します */
	//------------------------------------------------------------------------------
	pub(super) fn submit(&mut self, ui: &mut Screen, request: Request) -> io::Result<()> {
		let labels = ui.layout.language.labels();
		// 受付結果に応じて進行中か失敗かを伝える
		let accepted = if matches!(request.id, COMPUTER_MENU | DRIVE_MENU) {
			self.enqueue_task(
				request.id,
				None,
				None,
				Task::Compact(request, labels, super::theme::dark()),
				None,
			)
		} else {
			self.start(request)
		};
		let message = if accepted {
			labels.context_busy
		} else {
			labels.context_error
		};
		status::notice(ui, message)
	}

	//------------------------------------------------------------------------------
	/** UI スレッドでドロップ時の転送元と宛先、フォルダ直接指定 direct を所有し、貼り付けの進捗と一覧照合を予約します。空の選択と相対パスは InvalidInput を返します。処理中や起動失敗時は新しい操作を実行せず、UI に受付状態を通知します。失敗や中断では未処理の元データと確定済みの出力を維持します */
	//------------------------------------------------------------------------------
	pub(super) fn drop_files(
		&mut self,
		ui: &mut Screen,
		sources: Vec<PathBuf>,
		destination: PathBuf,
		direct: bool,
	) -> io::Result<()> {
		// 転送元の欠落と不確かな宛先を投入前に除く
		if sources.is_empty()
			|| !destination.is_absolute()
			|| sources.iter().any(|p| !p.is_absolute())
		{
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let labels = ui.layout.language.labels();
		let display = copy_dialog::Display::default();
		let folder = destination.clone();
		let task = Task::Paste(
			Paste::Drop {
				direct,
				sources,
				destination,
			},
			Arc::clone(&display.shared),
		);
		// コピー処理と表示の受付結果をまとめて通知する
		let message = if self.enqueue_task(PASTE, Some(folder), None, task, Some(display)) {
			labels.context_busy
		} else {
			labels.context_error
		};
		status::notice(ui, message)
	}

	//------------------------------------------------------------------------------
	/** 確定した request を専用スレッドに送ります。出力先の取得や受付に失敗した場合は処理しません */
	//------------------------------------------------------------------------------
	pub(super) fn parts(&mut self, request: super::pdf_pages_dialog::Parts) -> bool {
		let Some(folder) = request
			.paths
			.first()
			.and_then(|p| p.parent())
			.map(PathBuf::from)
		else {
			return false;
		};
		let display = copy_dialog::Display::default();
		let task = Task::Parts(request, Arc::clone(&display.shared));
		self.enqueue_task(PARTS, Some(folder), None, task, Some(display))
	}

	//------------------------------------------------------------------------------
	/** 選択した PDF と範囲を預かります。出力先の未確定時や受付失敗時は何も作らず偽を返します */
	//------------------------------------------------------------------------------
	pub(super) fn pages(&mut self, paths: Vec<PathBuf>, ranges: String) -> bool {
		let Some(folder) = paths.first().and_then(|p| p.parent()).map(PathBuf::from) else {
			return false;
		};
		self.enqueue_task(
			PDF_PAGES,
			Some(folder),
			None,
			Task::Pages(paths, ranges),
			None,
		)
	}

	//------------------------------------------------------------------------------
	/** 専用 STA に一件を送ります。起動失敗、処理中、切断時は受理せず偽を返します */
	//------------------------------------------------------------------------------
	pub(super) fn start(&mut self, request: Request) -> bool {
		self.enqueue(request, None)
	}

	//------------------------------------------------------------------------------
	/** 書庫操作の入力を一件だけ専用 STA へ渡し、受付失敗時にも保存しません */
	//------------------------------------------------------------------------------
	pub(super) fn protected(&mut self, request: Request, secret: Option<archive::Secret>) -> bool {
		let folder = request
			.paths
			.first()
			.and_then(|p| p.parent())
			.map(PathBuf::from);
		self.enqueue_task(
			request.id,
			folder,
			None,
			Task::Start(request, None, secret),
			None,
		)
	}

	//------------------------------------------------------------------------------
	/** 検索元を含む要求を STA へ渡します。受付失敗時は進行中の対象を維持します */
	//------------------------------------------------------------------------------
	pub(super) fn enqueue(&mut self, request: Request, search: Option<Target>) -> bool {
		let id = request.id;
		let folder = match id {
			PASTE => request.paths.first().cloned(),
			CUT | DELETE_KEY | PERMANENT | RECYCLE | EXTRACT | COMPRESS.. => request
				.paths
				.first()
				.and_then(|p| p.parent())
				.map(PathBuf::from),
			_ => None,
		};
		// 貼り付け操作には進捗の受け渡しを用意する
		let (task, progress) = if id == PASTE {
			let display = copy_dialog::Display::default();
			let shared = Arc::clone(&display.shared);
			(
				Task::Paste(Paste::Clipboard(request), shared),
				Some(display),
			)
		} else {
			(Task::Start(request, search.clone(), None), None)
		};
		self.enqueue_task(id, folder, search, task, progress)
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで画像の path と表示時の identity を固定し、照合と削除を依頼します。受付失敗時は偽を返します */
	//------------------------------------------------------------------------------
	pub(super) fn delete_image(&mut self, id: usize, path: PathBuf, identity: Identity) -> bool {
		let folder = path.parent().map(PathBuf::from);
		self.enqueue_task(
			id,
			folder,
			None,
			Task::DeleteImage(id, path, identity),
			None,
		)
	}

	//------------------------------------------------------------------------------
	/** 準備済みの依頼を専用 STA へ送信します。UI 側の表示状態は受理後に確定し、受付失敗時は依頼を破棄して偽を返します */
	//------------------------------------------------------------------------------
	fn enqueue_task(
		&mut self,
		id: usize,
		folder: Option<PathBuf>,
		search: Option<Target>,
		task: Task,
		progress: Option<copy_dialog::Display>,
	) -> bool {
		// クリップボードの発行だけを同じ STA に固定する
		if matches!(id, COPY | CUT) {
			self.last = None;
			return self.active.is_none() && self.send(id, folder, search, task, progress);
		}
		let Some(index) = self.free_lane() else {
			return false;
		};
		let claim = match &task {
			Task::Start(r, ..)
				if !matches!(r.id, OPEN | PROPERTIES | COMMAND_PROMPT | POWERSHELL) =>
			{
				Reservation::change(r.paths.iter().map(PathBuf::as_path))
			}
			Task::DeleteImage(_, path, _) => Reservation::change([path.as_path()]),
			Task::Parts(r, _) => Reservation::change(r.paths.iter().map(PathBuf::as_path)),
			Task::Pages(paths, _) => Reservation::change(paths.iter().map(PathBuf::as_path)),
			_ => Ok(Arc::default()),
		};
		let Ok(claim) = claim else {
			return false;
		};
		let may_move = match &task {
			Task::Paste(Paste::Drop { direct, .. }, _) => *direct,
			Task::Paste(Paste::Clipboard(request), _) => !self
				.cache
				.lock()
				.unwrap_or_else(|e| e.into_inner())
				.as_ref()
				.is_some_and(|saved| saved.matches(request.sequence)),
			_ => false,
		};
		let lane = &mut self.lanes[index];
		if !lane.send(id, folder, search, task, progress) {
			return false;
		}
		lane.may_move = may_move;
		lane.cut = self.cut.clone();
		lane.reservation = Some(claim);
		self.last = Some(index);
		true
	}

	//------------------------------------------------------------------------------
	/** 最後に受理したサムネイル操作だけに通知先を関連付けます */
	//------------------------------------------------------------------------------
	pub(super) fn set_gallery(&mut self, origin: super::viewer::gallery::Origin) {
		if let Some(i) = self.last {
			self.lanes[i].gallery = Some(origin);
		} else {
			self.gallery = Some(origin);
		}
	}

	//------------------------------------------------------------------------------
	/** 移動の確定で操作履歴の末尾が変わる可能性がある間だけ逆操作を抑止します */
	//------------------------------------------------------------------------------
	pub(super) fn history_busy(&self) -> bool {
		self.lanes
			.iter()
			.any(|job| job.active.is_some() && job.may_move)
	}

	//------------------------------------------------------------------------------
	/** 指定パスの変更が先行する転送や削除に干渉する場合だけ真を返します */
	//------------------------------------------------------------------------------
	pub(super) fn occupied(path: &std::path::Path) -> bool {
		Reservation::occupied(path)
	}

	//------------------------------------------------------------------------------
	/** 選択中の項目が他の操作に使われている間は改名を保留します */
	//------------------------------------------------------------------------------
	pub(super) fn selection_busy(ui: &Screen) -> bool {
		let pane = &ui.panes[ui.active];
		super::list::selected_indices(pane)
			.into_iter()
			.any(|i| Self::occupied(&pane.tabs[pane.current].path.join(&pane.entries[i].name)))
	}

	//------------------------------------------------------------------------------
	/** 空き STA に操作と表示先を渡します。起動できなければ対象を変更しません */
	//------------------------------------------------------------------------------
	fn send(
		&mut self,
		id: usize,
		folder: Option<PathBuf>,
		search: Option<Target>,
		task: Task,
		progress: Option<copy_dialog::Display>,
	) -> bool {
		// 最初の要求でのみ専用スレッドを準備する
		if self.tx.is_none() {
			// SAFETY: セキュリティ属性と名前を指定せず、プロセス内専用のイベントを作る
			let handle = unsafe { Threading::CreateEventW(null(), 0, 0, null()) };
			// 通知手段を確保できない場合は受付を止める
			if handle.is_null() {
				return false;
			}
			// SAFETY: 新規作成した有効なハンドルを一度だけ所有型へ移し、両スレッドの解放後に閉じる
			let wake = Arc::new(unsafe { OwnedHandle::from_raw_handle(handle) });
			let worker_wake = Arc::clone(&wake);
			let cache = Arc::clone(&self.cache);
			let owner = self.owner;
			let (tx, requests) = mpsc::sync_channel(1);
			let (results, rx) = mpsc::sync_channel(1);
			// 起動できなければ接続済みとして扱わない
			if std::thread::Builder::new()
				.spawn(move || worker(requests, results, worker_wake, owner, cache))
				.is_err()
			{
				return false;
			}
			self.wake = Some(wake);
			self.tx = Some(tx);
			self.rx = Some(rx);
		}
		// 対象をワーカーへ移す前に表示用の名前または件数だけを保存する
		let archive_progress = archive_progress::Display::prepare(&task);
		// 送信が確定してからワーカーへ通知する
		if self.tx.as_ref().is_some_and(|tx| tx.try_send(task).is_ok()) {
			// 待機中のスレッドを明示的に起こす
			if let Some(wake) = &self.wake {
				// SAFETY: 送信後に有効なイベントを通知する。失敗時も既存の定期確認で回収できる
				unsafe {
					Threading::SetEvent(wake.as_raw_handle());
				}
			}
			self.progress = progress;
			self.archive_progress = archive_progress;
			self.exit_notice = None;
			self.folder = folder;
			self.gallery = None;
			self.search = search;
			self.active = Some(id);
			true
		} else {
			false
		}
	}

	//------------------------------------------------------------------------------
	/** 書庫画面から受理したコピーだけを回収します。未完了なら None、画面を先に閉じた場合は通常の poll が引き継ぎます */
	//------------------------------------------------------------------------------
	fn poll_archive(&mut self) -> Option<io::Result<()>> {
		// 他の操作の結果をコピー完了として消費しない
		if self.active != Some(COPY) {
			return None;
		}
		let result = match self.rx.as_ref()?.try_recv() {
			Ok(Outcome::Done(value)) => value,
			Err(TryRecvError::Empty) => return None,
			Err(TryRecvError::Disconnected) => {
				self.rx = None;
				self.tx = None;
				Err(io::ErrorKind::BrokenPipe.into())
			}
			Ok(_) => Err(io::ErrorKind::InvalidData.into()),
		};
		self.active = None;
		// コピーが確定した場合だけ以前の切り取り状態を破棄する
		if result.is_ok() {
			self.cut = None;
		}
		Some(result)
	}

	//------------------------------------------------------------------------------
	/** 終了時は新規受付を止め、受理済みの処理と OLE の終了通知を待たずに監視します */
	//------------------------------------------------------------------------------
	pub(super) fn closing(&mut self) -> bool {
		self.tx = None;
		let mut waiting = self.rx.is_some();
		for job in &mut self.lanes {
			waiting |= job.closing();
		}
		waiting
	}

	//------------------------------------------------------------------------------
	/** UI で進捗を更新し、確定した変更だけを操作履歴に記録します。コピー・圧縮完了時は開始時の宛先で末尾表示を予約します */
	//------------------------------------------------------------------------------
	pub(super) fn poll(&mut self, ui: &mut Screen) -> io::Result<()> {
		for lane in &mut self.lanes {
			let result = lane.poll_one(ui);
			if lane.active.is_none() {
				lane.reservation = None;
			}
			result?;
		}
		self.poll_one(ui)
	}

	//------------------------------------------------------------------------------
	/** 一つの STA の進捗と結果だけを受け取り、確認応答を元の送信先へ返します */
	//------------------------------------------------------------------------------
	fn poll_one(&mut self, ui: &mut Screen) -> io::Result<()> {
		if let Some(job) = &mut self.offload {
			job.poll(ui)?;
		}
		// 主画面の貼り付け直前にも回収する。閲覧画面が既に閉じていれば通常の完了通知に戻す
		if self.active == Some(COPY)
			&& let Some(dialog) = ui.archive.as_mut()
			&& dialog.copying
		{
			// 書庫側のコピー完了を元の画面に通知する
			if let Some(result) = self.poll_archive() {
				dialog.complete(result, ui.layout.language.labels());
			}
			return Ok(());
		}
		// ワーカーがなければ受信を試さない
		let Some(rx) = &self.rx else {
			return Ok(());
		};
		let outcome = rx.try_recv();
		// 再入力や一覧の照合に移る前に閉じ、ワーカーの切断時にも画面を残さない
		if !matches!(outcome, Err(TryRecvError::Empty) | Ok(Outcome::Blocked(..))) {
			self.archive_progress = None;
		}
		let (result, shell_copy_failed) = match outcome {
			Ok(Outcome::Overwrite(path, count, same, reply)) => {
				if self.tx.is_some()
					&& let Some(display) = &mut self.progress
					&& display.shared.check().is_ok()
				{
					let answer = display.confirm(ui, &path, count, same)?;
					let _ = reply.try_send(answer);
				}
				return Ok(());
			}
			Ok(Outcome::Blocked(path, issue, reply)) => {
				if let Some(progress) = &self.archive_progress {
					progress.visible(false);
				}
				if self.tx.is_some() {
					let owner = match &self.gallery {
						Some(origin) => origin.owner(ui),
						None => Some(ui.frame.handle),
					};
					if let Some(owner) = owner {
						let answer = deletion::prompt(ui, owner, &path, issue)?;
						if let Some(progress) = &self.archive_progress {
							progress.visible(true);
						}
						let _ = reply.try_send(answer);
					}
				}
				return Ok(());
			}
			Ok(Outcome::Document(path, kind)) => {
				if self.tx.is_none() || self.active != Some(OPEN) {
					(Ok(()), false)
				} else {
					let result = match kind {
						super::activate::Handler::Text => super::editor::open(ui, vec![path]),
						super::activate::Handler::Media => super::media::open(ui, &path),
						_ => Err(io::ErrorKind::Unsupported.into()),
					};
					(result, false)
				}
			}
			Ok(Outcome::Password(job, retry)) => {
				self.active = None;
				super::reconcile(ui, self.folder.as_deref(), None)?;
				// 入力を待つ間は状態欄にも解凍中の案内を残さない
				status::clear_notice(ui);
				status::sync(ui, true)?;
				// 終了した受付先へ再試行を送らない
				if self.tx.is_none() {
					return Ok(());
				}
				let name = job.paths[0]
					.file_name()
					.unwrap_or_default()
					.to_string_lossy();
				let labels = ui.layout.language.labels();
				let message = match super::workset_dialog::archive_password(
					ui,
					ui.frame.handle,
					&name,
					None,
					retry,
				) {
					Ok(Some(key)) => {
						// 再入力した鍵での受付状態を知らせる
						if self.protected(job, Some(key)) {
							labels.context_busy
						} else {
							labels.context_error
						}
					}
					Ok(None) => labels.copy_cancelled,
					Err(_) => labels.context_error,
				};
				return status::notice(ui, message);
			}
			Ok(Outcome::Done(value)) => (value, false),
			Ok(Outcome::DroppedMove(source, result, undo)) => {
				self.active = None;
				self.progress = None;
				status::clear_notice(ui);
				if let Some(undo) = undo {
					ui.rename.history.moved(undo);
				}
				super::reconcile(ui, Some(&source), None)?;
				let folder = self.folder.as_deref().ok_or(io::ErrorKind::InvalidData)?;
				return match result {
					Ok(names) => super::copied(&mut ui.panes, folder, names),
					Err(error) => {
						super::reconcile(ui, Some(folder), None)?;
						let labels = ui.layout.language.labels();
						status::notice(
							ui,
							if error.kind() == io::ErrorKind::Interrupted {
								labels.copy_cancelled
							} else {
								labels.context_error
							},
						)
					}
				};
			}
			Ok(Outcome::ShellCopyFailed(error)) => (Err(error), true),
			Ok(Outcome::Copied(copies, moved)) => {
				let action = self.active.take();
				status::clear_notice(ui);
				let snapshot = self.progress.take().and_then(|p| p.shared.snapshot());
				let folder = self.folder.as_deref().ok_or(io::ErrorKind::InvalidData)?;
				// シェルの受付だけでは作成・移動を断定せず、実体または確定名が得られた処理だけを記録する
				if let Some(undo) = moved {
					ui.rename.history.moved(undo);
				} else if let transfer::Copies::Names(names) | transfer::Copies::Archive(names) =
					&copies
					&& let Some(name) = names.iter().next()
				{
					// 同じ完了経路を使う PDF 出力と圧縮を通常のコピーから区別する
					let operation = match action {
						Some(PARTS) => super::operation_history::NotedOperation::Parts,
						Some(PDF_PAGES) => super::operation_history::NotedOperation::PdfOutput,
						Some(PASTE) => super::operation_history::NotedOperation::Copy,
						_ => super::operation_history::NotedOperation::Compress,
					};
					ui.rename
						.history
						.note(operation, &folder.join(name), names.len());
				}
				if matches!(copies, transfer::Copies::ShellNames(_))
					&& let Some(source) = self.cut.take().filter(|s| s != folder)
				{
					super::reconcile(ui, Some(&source), None)?;
				}
				super::copied(&mut ui.panes, folder, copies)?;
				// シェルへ委譲したときは独自の進捗や完了件数を表示しない
				return match snapshot {
					_ if action == Some(PARTS) => {
						status::notice(ui, ui.layout.language.labels().parts_done)
					}
					Some(snapshot) => status::notice(
						ui,
						&snapshot.message(ui.layout.language.labels(), Some(&Ok(()))),
					),
					None => Ok(()),
				};
			}
			Ok(Outcome::Deleted(paths)) => {
				let action = self.active.take();
				// 完全削除とごみ箱への移動は表示だけとし、復元操作には登録しない
				if let Some(path) = paths.first() {
					// 確認済みの完全削除と共有の削除だけをごみ箱の操作から区別する
					let operation = if matches!(action, Some(PERMANENT | NETWORK_DELETE)) {
						super::operation_history::NotedOperation::Delete
					} else {
						super::operation_history::NotedOperation::Recycle
					};
					ui.rename.history.note(operation, path, paths.len());
				}
				status::clear_notice(ui);
				self.search = None;
				self.gallery = None;
				super::viewer::gallery::removed(ui, &paths);
				search_dialog::removed(&paths);
				return super::list::removed(ui, &paths);
			}
			Ok(Outcome::Confirm(plan)) => {
				self.active = None;
				status::clear_notice(ui);
				// 終了要求後に新たな確認画面を開いたり、未承認の依頼を再送したりしない
				let Some(tx) = &self.tx else {
					return Ok(());
				};
				let search = self.search.take();
				let approved = match &search {
					Some(target) => target.confirm(|| plan.confirm(ui, ui.frame.handle))?,
					None => match &self.gallery {
						Some(origin) => match origin.owner(ui) {
							Some(owner) => plan.confirm(ui, owner)?,
							None => false,
						},
						None => plan.confirm(ui, ui.frame.handle)?,
					},
				};
				// 確認取消時はジョブを送らず通常の表示に戻す
				if !approved {
					self.gallery = None;
					return status::sync(ui, true);
				}
				// ネットワーク先は専用の削除結果を通知する
				let id = if plan.network() {
					NETWORK_DELETE
				// ローカルの完全削除をごみ箱への移動と区別する
				} else if plan.permanent() {
					PERMANENT
				} else {
					RECYCLE
				};
				let progress = (id != RECYCLE)
					.then(|| archive_progress::Display::deletion(plan.completed.clone()));
				// 確認した計画を送れないときは実行中にしない
				if tx.try_send(Task::Approved(plan, search.clone())).is_err() {
					// 検索画面からの要求には発生元にもエラーを伝える
					if let Some(target) = search {
						target.notice(ui.layout.language.labels().context_error)
					}
					return status::notice(ui, ui.layout.language.labels().context_error);
				}
				self.archive_progress = progress;
				self.search = search;
				self.active = Some(id);
				return status::notice(ui, ui.layout.language.labels().context_busy);
			}
			Err(TryRecvError::Empty) => {
				// 完了済みの短い処理では画面を点滅させず、未完了の書庫操作と完全削除だけ進捗を示す
				if let Some(progress) = &mut self.archive_progress
					&& let Some(text) = progress.refresh(ui)
				{
					status::notice(ui, &text)?;
				}
				// ペインの移動後も貼り付け開始時に確定したコピー先を表示する
				if let Some(progress) = &mut self.progress
					&& let Some(destination) = self.folder.as_deref()
					&& let Some(text) =
						progress.refresh(ui, destination, self.active == Some(PARTS))
				{
					// 進捗ダイアログは更新し続け、状態欄だけは終了取消の案内を数秒間優先する
					if self
						.exit_notice
						.is_some_and(|at| at.elapsed().as_secs() < 5)
					{
						let notice = ui.layout.language.labels().paste_exit_blocked;
						status::notice(ui, notice)?;
					} else {
						status::notice(ui, &text)?;
					}
				}
				return Ok(());
			}
			Err(TryRecvError::Disconnected) => {
				self.rx = None;
				self.tx = None;
				(Err(io::ErrorKind::BrokenPipe.into()), false)
			}
		};
		// 対応する要求がない通知を適用しない
		let Some(id) = self.active.take() else {
			return Ok(());
		};
		let labels = ui.layout.language.labels();
		status::clear_notice(ui);
		// 進捗画面を先に破棄し、通信路の切断時も回収時点の確定件数と失敗を残す
		if id == PARTS {
			self.progress = None;
			super::reconcile(ui, self.folder.as_deref(), None)?;
			// 回収失敗などでファイルが残ったときは、調査に必要な詳細も表示する
			return match result {
				Err(error) if error.kind() == io::ErrorKind::Other => status::notice(
					ui,
					&format!(
						"{}  {}",
						labels.parts_failed,
						error.to_string().replace('\n', "  ")
					),
				),
				Err(error) => status::notice(ui, parts_error(labels, &error)),
				Ok(()) => status::notice(ui, labels.parts_done),
			};
		}
		if let Some(progress) = self.progress.take()
			&& let Some(snapshot) = progress.shared.snapshot()
		{
			let failures = progress.shared.failures();
			drop(progress);
			super::reconcile(ui, self.folder.as_deref(), None)?;
			let message = snapshot.message(labels, Some(&result));
			status::notice(ui, &message)?;
			if let Err(error) = &result
				&& (error.kind() != io::ErrorKind::Interrupted || !failures.is_empty())
			{
				copy_dialog::failure(ui, &message, &failures)?;
			}
			return Ok(());
		}
		// 失敗時でも既にコピーされた項目は表示する
		if shell_copy_failed {
			// シェルで先に確定した出力が残る場合も宛先を更新する
			super::reconcile(ui, self.folder.as_deref(), None)?;
		}
		// 受け付けた画面が残っている場合だけ操作結果を通知する
		if let Some(origin) = self.gallery.take() {
			let message = match &result {
				Ok(()) => labels.context_copied,
				Err(_) if id == PERMANENT => labels.local_delete_error,
				Err(_) if id == NETWORK_DELETE => labels.network_delete_error,
				Err(_) if id == COPY => labels.context_error,
				Err(_) => labels.recycle_error,
			};
			origin.notice(ui, message);
		}
		// 検索結果から開始した操作の完了を元の画面へ返す
		if let Some(target) = self.search.take() {
			match &result {
				Ok(()) => target.notice(labels.context_copied),
				Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
				Err(_) if id == PERMANENT => target.notice(labels.local_delete_error),
				Err(_) if id == NETWORK_DELETE => target.notice(labels.network_delete_error),
				Err(_) if id == COPY => target.notice(labels.context_error),
				Err(_) => target.notice(labels.recycle_error),
			}
		}
		// 削除の成否にかかわらず残った項目を照合する
		if matches!(id, RECYCLE | DELETE_KEY | PERMANENT | NETWORK_DELETE) {
			// 一部だけ移動・削除した場合も、元の列挙結果を再利用しない
			super::reconcile(ui, self.folder.as_deref(), None)?;
			return match result {
				Ok(()) => Ok(()),
				Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(()),
				Err(_) if id == PERMANENT => status::notice(ui, labels.local_delete_error),
				Err(_) if id == NETWORK_DELETE => status::notice(ui, labels.network_delete_error),
				Err(_) => status::notice(ui, labels.recycle_error),
			};
		}
		match result {
			Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(()),
			Err(error) if id == PDF_PAGES => {
				// 分割途中の書き込み失敗でも確定済みの出力を一覧に反映する
				super::reconcile(ui, self.folder.as_deref(), None)?;
				if ui.layout.language == crate::language::Language::JAPANESE {
					status::notice(ui, &format!("{}  {error}", labels.pdf_pages_failed))
				} else {
					status::notice(ui, labels.pdf_pages_failed)
				}
			}
			Err(_) if id == OPEN => status::notice(ui, labels.open_failed),
			Err(_) if id == COMMAND_PROMPT => status::notice(ui, labels.command_prompt_failed),
			Err(error) if id == PIN_START => {
				// シェル側の拒否だけなら一般の案内を出し、後始末も失敗した場合に限って場所を示す
				if let Some(path) = send_to::cleanup_path(&error) {
					let message = format!("{} {}", labels.context_pin_cleanup, path.display());
					return status::notice(ui, &message);
				}
				status::notice(ui, labels.context_pin_failed)
			}
			Ok(()) if id == PIN_START => status::notice(ui, labels.context_pin_requested),
			Ok(()) if id == DESKTOP => status::notice(ui, labels.context_desktop_done),
			Err(_) if id == POWERSHELL => status::notice(ui, labels.powershell_failed),
			Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
				status::notice(ui, labels.context_exists)
			}
			Err(e)
				if matches!(id, COPY | CUT | PASTE)
					&& e.kind() == io::ErrorKind::PermissionDenied =>
			{
				status::notice(ui, labels.context_denied)
			}
			Err(e) => status::notice(ui, &format!("{} ({e})", labels.context_error)),
			Ok(()) if id == COPY => {
				self.cut = None;
				status::notice(ui, labels.context_copied)
			}
			Ok(()) if id == CUT => {
				self.cut = self.folder.take();
				status::notice(ui, labels.context_cut_ready)
			}
			Ok(()) if id == PASTE => {
				// 切り取りや仮想ファイルも、Windows が出力した実名を照合して表示する
				if let Some(folder) = self.folder.as_deref() {
					super::copied(&mut ui.panes, folder, transfer::Copies::Shell)?;
					if let Some(source) = self.cut.as_deref().filter(|source| *source != folder) {
						super::reconcile(ui, Some(source), None)?;
					}
					Ok(())
				} else {
					super::reconcile(ui, None, None)
				}
			}
			Ok(()) if matches!(id, NATIVE | BACKGROUND) => super::reconcile(ui, None, None),
			Ok(())
				if matches!(
					id,
					OPEN | PROPERTIES | COMPUTER_MENU | DRIVE_MENU | COMMAND_PROMPT | POWERSHELL
				) =>
			{
				Ok(())
			}
			Ok(()) => super::reconcile(ui, self.folder.as_deref(), None),
		}
	}
}

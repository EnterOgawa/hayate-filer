//------------------------------------------------------------------------------
/*!
 * - ファイル: worker.rs
 * - 概要: FTP の接続と一時ファイルを専用スレッドで管理します。
 * - バージョン: 01.17.00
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

mod local;
mod remote;
mod terminal_upload;
pub(super) use terminal_upload::terminal_upload;
use super::super::rename;
use super::sites::{self, LastFtp, Site};
use super::{client::Client, exchange, protocol::Entry, sftp, vault};
use crate::language::Labels;
use std::{
	fs, io,
	os::windows::fs::MetadataExt,
	path::{Path, PathBuf},
	sync::{
		Arc, Mutex,
		atomic::{AtomicBool, Ordering},
		mpsc::{self, Receiver, SyncSender, TryRecvError},
	},
};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

/// 置換が確定し、元の退避ファイルだけが残り得る場合の説明です。
#[derive(Debug)]
struct Published(String);

impl std::fmt::Display for Published {
	//------------------------------------------------------------------------------
	/** 退避先と失敗理由を f に渡し、書式出力の失敗をそのまま返します。 */
	//------------------------------------------------------------------------------
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(&self.0)
	}
}

impl std::error::Error for Published {}

//------------------------------------------------------------------------------
/** 確定後の後始末の失敗を識別し、件数と一覧の更新を維持するためのエラーを作ります。 */
//------------------------------------------------------------------------------
fn published_error(message: String) -> io::Error {
	io::Error::other(Published(message))
}

/// 接続開始時に固定した接続条件と、初回一覧の取得後に保存する内容です。
pub(super) struct Login {
	/// 降格の許可を適用する前の接続条件です。
	pub site: Site,
	/// 保存済みの場合は空欄と区別してワーカーで復号します。
	pub password: Option<zeroize::Zeroizing<String>>,
	/// 変更前の登録一覧と 1 始まりの選択位置です。新規は件数 + 1、登録変更なしは `None` です。
	pub registration: Option<(Vec<Site>, usize)>,
	/// パスワードまたは鍵のパスフレーズの保存設定です。未登録の手動接続では読み書きしません。
	pub remember: Option<bool>,
	/// TLS 非対応の確認後に限り今回だけ平文を許可します。
	pub plain_once: bool,
}

/// 操作開始時に対象と接続内容を固定します。認証情報は画面・ログに転記しません。
pub(super) enum Action {
	/// 認証済み接続に対話端末を追加します。
	Terminal,
	/// 入力済みのホスト、ポート、ユーザー名、パスワードで接続します。
	Connect(Login),
	/// 削除を確認した行を除いた登録一覧です。
	Delete(Vec<Site>),
	/// 重複しない登録を追加します。
	Import(PathBuf),
	/// 保存済みの登録を、指定された設定ファイルへ書き出します。
	Export(PathBuf, Vec<Site>),
	/// 通信路を閉じます。
	Disconnect,
	/// 両側を読み直します。第3引数が真の場合は初期選択も読み込みます。
	Refresh(PathBuf, usize, bool),
	/// 現在の両側を再取得します。
	Reload,
	/// サーバー側の現在地を変更します。
	Enter(String),
	/// ローカル側だけを移動し、サーバーの現在地を維持します。
	Local(PathBuf),
	/// 現在のローカルフォルダ直下に作る名前です。
	CreateLocal(String),
	/// 現在の接続先直下に作る名前です。
	CreateRemote(String),
	/// 選択時の項目と変更後の Unix 権限です。
	Chmod(Entry, u32),
	/// 管理画面の所有者と、本人確認する登録先です。
	Verify(isize, Site),
	/// 両側の場所を固定した転送待ち一覧です。
	Transfer(super::queue::Queue),
	/// バスケットの全項目を送信前に検査し、ローカル側の表示場所を変更しません。
	PrepareBasket(Vec<PathBuf>),
	/// 操作開始時の一覧側と選択項目を順に確認して削除します。
	Remove {
		/// サーバー側の削除なら真。
		remote: bool,
		/// 開始時に選択された通常ファイル。
		files: Vec<Entry>,
	},
}

/// キューが空いたときだけ UI が回収する確定結果です。
pub(super) struct Report {
	/// 一括送信の準備結果です。失敗時は一件も待機列へ渡しません。
	pub basket: Option<io::Result<Vec<(PathBuf, Entry)>>>,
	/// 更新の必要がある場合だけローカル一覧を渡します。
	pub local: Option<(PathBuf, Vec<Entry>)>,
	/// 表示を要求した本人確認の結果だけを一度渡します。
	pub preview: Option<(isize, Site, Option<zeroize::Zeroizing<String>>)>,
	/// 保存済みの登録と保存しない登録を復号せずに通知します。
	pub passwords: Option<(Vec<Site>, Vec<Site>)>,
	/// 受信した公開ホスト鍵の指紋です。認証には流用しません。
	pub presented: Option<String>,
	/// 明示的な TLS 非対応応答を受けた接続先だけを返します。
	pub plain_offer: Option<Site>,
	/// 設定を正常に読み書きしたときだけ UI の登録一覧を更新します。
	pub sites: Option<(Vec<Site>, usize)>,
	/// 手動接続履歴を正常に読み書きしたときだけ UI に渡します。
	pub history: Option<Vec<Site>>,
	/// 初回表示で復元する、最後に接続した相手先です。
	pub last_site: Option<LastFtp>,
	/// 接続中のパスと一覧。未接続・通信異常時は空です。
	pub remote: Option<(String, Vec<Entry>)>,
	/// 同じ一覧取得時に確認できた容量だけを渡します。
	pub space: Option<super::client::Space>,
	/// 成功件数、または失敗した対象を含む説明です。
	pub message: String,
	/// 一部でもファイルを受信した場合は元のフォルダを照合します。
	pub changed: bool,
	/// 全件の転送確定に成功した場合だけ真です。
	pub complete: bool,
}

/// 最新の進捗だけを保持し、転送ブロックごとの通知は蓄積しません。
#[derive(Default)]
struct Progress {
	/// 開始済みの操作を中断します。
	stop: Arc<AtomicBool>,
	/// ファイルの順番と完了率です。
	value: Mutex<(String, u32)>,
	/// 確認中の一件だけを保持し、応答先を使い回しません。
	question: Mutex<Option<Question>>,
}

/// 一件の確認要求です。応答先が破棄された場合は許可しません。
pub(super) struct Question {
	/// 操作する側がサーバーなら真です。
	pub remote: bool,
	/// 削除と上書きでは警告を切り替えます。
	pub deleting: bool,
	/// 実際に変更しようとしている名前です。
	pub name: String,
	/// 生成元のワーカーだけが受け取れる一回分の応答です。
	pub reply: SyncSender<bool>,
}

impl Progress {
	//------------------------------------------------------------------------------
	/** 対象名と操作を UI に渡し、承認・拒否・中止のいずれかまで通信スレッドだけを待機させます。 */
	//------------------------------------------------------------------------------
	fn confirm(&self, remote: bool, deleting: bool, name: &str) -> io::Result<()> {
		check_stop(&self.stop)?;
		let (reply, answer) = mpsc::sync_channel(1);
		*self
			.question
			.lock()
			.map_err(|_| io::ErrorKind::BrokenPipe)? = Some(Question {
			remote,
			deleting,
			name: name.to_owned(),
			reply,
		});
		// UI が応答せずに終了した場合も中止フラグを確認してハンドルを解放する。
		loop {
			check_stop(&self.stop)?;
			match answer.recv_timeout(std::time::Duration::from_millis(100)) {
				Ok(true) => return check_stop(&self.stop),
				Ok(false) if !deleting => return Err(io::ErrorKind::AlreadyExists.into()),
				Ok(false) | Err(mpsc::RecvTimeoutError::Disconnected) => {
					return Err(io::ErrorKind::Interrupted.into());
				}
				Err(mpsc::RecvTimeoutError::Timeout) => {}
			}
		}
	}
}

/// 画面専用の通信路です。同時に受理する要求は一件です。
pub(super) struct Worker {
	/// 画面破棄時に送信側を閉じます。
	tx: SyncSender<Action>,
	/// UI のタイマーからのみ確認します。
	rx: Receiver<Report>,
	/// 進捗と停止要求です。
	state: Arc<Progress>,
}

impl Worker {
	//------------------------------------------------------------------------------
	/** UI スレッドで確認要求を一度だけ取り出します。ロック中なら次の通知まで延期します。 */
	//------------------------------------------------------------------------------
	pub fn question(&self) -> Option<Question> {
		self.state.question.try_lock().ok()?.take()
	}

	//------------------------------------------------------------------------------
	/** 接続先とファイルを扱うスレッドを作成します。失敗時は転送を開始しません。 */
	//------------------------------------------------------------------------------
	pub fn start(folder: PathBuf, limit: usize, t: &'static Labels) -> io::Result<Self> {
		let (tx, requests) = mpsc::sync_channel(1);
		let (answers, rx) = mpsc::sync_channel(1);
		let state = Arc::new(Progress::default());
		let progress = state.clone();
		std::thread::Builder::new()
			.name("hayate-ftp".into())
			.spawn(move || {
				let mut session = Session {
					folder,
					limit,
					t,
					progress,
					client: None,
				};
				// 受信経路が閉じるまで同じ接続で操作を一件ずつ処理する。
				while let Ok(action) = requests.recv() {
					// 登録の変更時は確定した一覧から保存状態を返し、保存できなければ画面の状態を保つ。
					let refresh_passwords = matches!(&action, Action::Connect(login)
						if login.registration.is_none() && login.remember.is_some());
					let mut report = session.run(action);
					// 既存の登録先に接続できたら資格情報の保存状況を再取得する。
					let registered = if refresh_passwords && report.remote.is_some() {
						sites::load().ok()
					} else {
						None
					};
					// 確定した登録一覧を取得できた場合だけ保存情報を画面へ返す。
					if let Some(items) = report.sites.as_ref().map(|v| &v.0).or(registered.as_ref())
					{
						let mut stored = Vec::new();
						let mut disabled = Vec::new();
						// 登録ごとに保存停止と保存済みを区別し、秘密の値は読み出さない。
						for site in items {
							// 保存停止の有無を確認できない登録も自動入力から除く。
							if vault::disabled(site).unwrap_or(true) {
								disabled.push(site.clone());
							// 保存済みであることを確認できた登録だけ伏せ字の対象にする。
							} else if vault::exists(site).unwrap_or(false) {
								stored.push(site.clone());
							}
						}
						report.passwords = Some((stored, disabled));
					}
					// 結果の受信側が終了したら以後の要求を待たずに接続を解放する。
					if answers.send(report).is_err() {
						break;
					}
				}
			})?;
		Ok(Self { tx, rx, state })
	}

	//------------------------------------------------------------------------------
	/** 前の結果を回収済みのときだけ呼びます。切断・満杯なら待機せず偽を返します。 */
	//------------------------------------------------------------------------------
	pub fn submit(&self, action: Action) -> bool {
		// 中止直前に発行された未表示の確認を次の操作に流用しない。
		if let Ok(mut pending) = self.state.question.lock() {
			pending.take();
		}
		self.state.stop.store(false, Ordering::Relaxed);
		// 進捗の初期化で UI がワーカーの更新待ちにならないようにする。
		if let Ok(mut v) = self.state.value.try_lock() {
			*v = Default::default();
		}
		self.tx.try_send(action).is_ok()
	}
	//------------------------------------------------------------------------------
	/** 完了結果を取り出します。ワーカー切断は失敗として通知します。 */
	//------------------------------------------------------------------------------
	pub fn poll(&self) -> Result<Report, TryRecvError> {
		self.rx.try_recv()
	}
	//------------------------------------------------------------------------------
	/** 転送中の最新値を読みます。更新中は次のタイマーまで保留します。 */
	//------------------------------------------------------------------------------
	pub fn progress(&self) -> Option<(String, u32)> {
		self.state.value.try_lock().ok().map(|v| v.clone())
	}
	//------------------------------------------------------------------------------
	/** 現在の要求の停止を依頼します。後始末は完了までワーカーが担当します。 */
	//------------------------------------------------------------------------------
	pub fn cancel(&self) {
		self.state.stop.store(true, Ordering::Relaxed);
	}
}

/// 一つの FTP 画面に対応する接続先です。
struct Session {
	/// 対象に確定したフォルダです。
	folder: PathBuf,
	/// ファイラーの一覧上限です。
	limit: usize,
	/// 起動時の表示言語です。
	t: &'static Labels,
	/// 中断と進捗の共有先です。
	progress: Arc<Progress>,
	/// ワーカーが占有する制御接続です。
	client: Option<Client>,
}

impl Session {
	//------------------------------------------------------------------------------
	/** ワーカーで `action` を処理し、画面に反映する結果を返します。接続時は初回一覧と中止確認の後で登録または手動履歴を保存します。保存失敗時は接続を維持し、通信失敗時は転送済み件数を残して同期を失った接続を破棄します。 */
	//------------------------------------------------------------------------------
	fn run(&mut self, action: Action) -> Report {
		let mut download = false;
		let transfer = matches!(action, Action::Transfer(_));
		let change = match action {
			Action::Terminal => Some(self.t.tool_opened),
			Action::CreateRemote(_) => Some(self.t.ftp_created),
			Action::Chmod(..) => Some(self.t.ftp_permissions_changed),
			_ => None,
		};
		let removing = matches!(action, Action::Remove { .. });
		let refresh = matches!(action, Action::Refresh(..) | Action::Reload);
		let mut count = 0;
		let mut active = String::new();
		let mut report = Report {
			basket: None,
			local: None,
			preview: None,
			passwords: None,
			sites: None,
			history: None,
			last_site: None,
			presented: None,
			plain_offer: None,
			remote: None,
			space: None,
			message: String::new(),
			changed: false,
			complete: false,
		};
		let t = self.t;
		// 読み取りだけの事前検査で接続や表示中のフォルダを変更しない。
		if let Action::PrepareBasket(paths) = action {
			report.basket = Some(basket_files(paths, &self.progress.stop, t));
			return report;
		}
		// 保存内容の表示要求は接続を試みず、本人確認の結果だけを返す。
		if let Action::Verify(owner, site) = action {
			let mut secret = None;
			report.message = t.ftp_unverified.into();
			// 本人確認の前後で停止を確認し、取り消された要求で資格情報を読み出さない。
			if !self.progress.stop.load(Ordering::Relaxed)
				&& super::consent::verify(owner, t.ftp_consent)
				&& !self.progress.stop.load(Ordering::Relaxed)
			{
				report.message = t.ftp_password_error.into();
				// 本人確認に成功しても保存停止中の値は復号しない。
				if matches!(vault::disabled(&site), Ok(false)) {
					secret = vault::load(&site).ok().flatten();
				}
			}
			report.preview = Some((owner, site, secret));
			return report;
		}
		// ローカル側の移動はサーバーの接続状態を変更せずに完結させる。
		if let Action::CreateLocal(name) = action {
			// ローカルだけを更新し、接続先への問い合わせを発生させない。
			match create_local(&self.folder, &name, &self.progress.stop) {
				Ok(()) => {
					report.changed = true;
					report.message = t.ftp_created.into();
					// 作成後の再読込が失敗しても作成済みのフォルダは残す。
					match local_files(&self.folder, self.limit, &self.progress.stop) {
						Ok((items, limited)) => {
							report.local = Some((self.folder.clone(), items));
							// 表示上限を超えた場合は作成結果に注意を添える。
							if limited {
								report.message.push_str(&format!("  {}", t.ftp_limit));
							}
						}
						Err(e) => report.message.push_str(&format!("  {} ({e})", t.ftp_local)),
					}
				}
				Err(e) => {
					report.message = match e.kind() {
						io::ErrorKind::AlreadyExists => t.ftp_conflict.into(),
						io::ErrorKind::Interrupted => t.ftp_stopped.into(),
						_ => format!("{} ({e})", t.ftp_failed),
					}
				}
			}
			return report;
		}
		// フォルダ移動時は読み取りが成功するまで元の場所を維持する。
		if let Action::Local(folder) = action {
			match local_files(&folder, self.limit, &self.progress.stop) {
				Ok((items, limited)) if !self.progress.stop.load(Ordering::Relaxed) => {
					self.folder = folder;
					report.local = Some((self.folder.clone(), items));
					// 一覧が上限で切れた場合は接続状況より優先して知らせる。
					report.message = if limited {
						t.ftp_limit
					// 接続を保持したまま移動できた場合は接続中の案内に戻す。
					} else if self.client.is_some() {
						t.ftp_connected
					} else {
						t.ftp_ready
					}
					.into();
				}
				Err(err) if err.kind() != io::ErrorKind::Interrupted => {
					report.message = format!("{} ({err})", t.ftp_local)
				}
				_ => report.message = t.ftp_stopped.into(),
			}
			return report;
		}
		// 登録の取り込み結果を通常の通信結果と分けて返す。
		if let Action::Import(path) = action {
			match exchange::import(&path) {
				Ok((items, added, skipped)) => {
					report.sites = Some((items, 0));
					report.message =
						format!("{} {added}    {} {skipped}", t.ftp_added, t.ftp_skipped);
				}
				Err(e) => report.message = format!("{} ({e})", t.ftp_store_error),
			}
			return report;
		}
		// 書き出しには操作開始時の登録一覧を使い、現在の接続先は変えない。
		if let Action::Export(path, items) = action {
			report.message = match sites::save_to(&path, &items) {
				Ok(()) => t.ftp_exported.into(),
				Err(e) => format!("{} ({e})", t.ftp_store_error),
			};
			return report;
		}
		// 削除は確認直後に反映し、認証情報は一覧の確定後にだけ消去する。
		if let Action::Delete(items) = action {
			match sites::load().and_then(|previous| save_sites(&previous, &items)) {
				Ok(cleaned) => {
					report.sites = Some((items, 0));
					// 登録削除の成功と、不要になった保存情報の消去失敗を区別する。
					report.message = if cleaned {
						t.ftp_saved
					} else {
						t.ftp_password_error
					}
					.into();
				}
				Err(err) => report.message = format!("{} ({err})", t.ftp_store_error),
			}
			return report;
		}
		let load = matches!(action, Action::Refresh(..));
		let initial = matches!(action, Action::Refresh(_, _, true));
		let load_history = load || matches!(action, Action::Reload);
		// 一時的な平文接続を許可した場合も、登録、履歴、認証情報は元の接続条件に結び付ける。
		let (outcome, login) = match action {
			Action::Connect(login) => (self.login(&login), Some(login)),
			action => (
				self.execute(action, &mut count, &mut active, &mut download),
				None,
			),
		};
		report.changed = download;
		match outcome {
			Ok(remote) => {
				report.complete = transfer;
				// 転送終了時は確定できた件数を画面へ返す。
				report.message = if let Some(label) = change {
					label.into()
				// 削除時は処理済み件数を表示する。
				} else if removing {
					format!("{}  {count}", t.ftp_removed)
				// 転送の件数は削除済みの件数と区別する。
				} else if transfer {
					format!("{}  {count}", t.ftp_done)
				// 転送以外では一覧を取得できたことを接続中の表示に反映する。
				} else if remote.is_some() {
					t.ftp_connected.into()
				} else {
					t.ftp_ready.into()
				};
				// 初回一覧を取得できた接続だけを保存し、保存時のエラーは通信結果と分けて伝える。
				if let Some(login) = login
					&& remote.is_some()
				{
					save_login(login, &mut report, t);
				}
				report.remote = remote;
			}
			Err(err) => {
				// 応答の未回収や途中で移動した現在地を次の操作に使わない。
				if (err.kind() == io::ErrorKind::AlreadyExists
					|| err.get_ref().is_some_and(|inner| inner.is::<Published>())
					|| (removing || change.is_some())
						&& !self.progress.stop.load(Ordering::Relaxed))
					&& self.client.as_ref().is_some_and(Client::synchronized)
				{
					report.remote = self.list_remote().ok().flatten();
				}
				// 失敗後に現在地と一覧を確認できない接続を使い回さない。
				if report.remote.is_none() {
					self.client = None;
				}
				// ホスト鍵の確認に必要な提示値を通常の通信エラーから取り出す。
				if let Some(key) = err
					.get_ref()
					.and_then(|e| e.downcast_ref::<sftp::HostKey>())
				{
					report.presented = Some(key.actual.clone());
				}
				let unavailable = err
					.get_ref()
					.is_some_and(|e| e.is::<super::protocol::TlsUnavailable>());
				// TLS 優先の最初の試行だけを、利用者が平文接続を選べる対象とする。
				if unavailable && !self.progress.stop.load(Ordering::Relaxed) {
					report.plain_offer = login
						.filter(|request| request.site.prefer_tls && !request.plain_once)
						.map(|request| request.site);
				}
				let reason = match err.kind() {
					io::ErrorKind::Interrupted => t.ftp_stopped,
					io::ErrorKind::AlreadyExists => t.ftp_conflict,
					_ if err.to_string().starts_with("SFTP KEY") => t.ftp_key_error,
					_ => t.ftp_failed,
				};
				// TLS を利用できなかった場合は暗号化条件に応じた再接続方法を案内する。
				if unavailable {
					// 平文を再選択できる場合だけ確認を促し、自動では再接続しない。
					report.message = if report.plain_offer.is_some() {
						t.ftp_tls_unavailable.to_owned()
					} else {
						format!("{} {} ({err})", t.ftp_failed, t.ftp_tls_required)
					};
					return report;
				}
				// 転送途中の失敗では先に完了した件数を対象名とともに残す。
				let completed = if let Some(label) = change
					&& count > 0
				{
					format!("{label}  ")
				// 転送または削除済みの件数を残す。
				} else if transfer || removing {
					format!("[{count}]   ")
				} else {
					String::new()
				};
				report.message = format!(
					"{completed}{reason}  {active}  ({err})  {}",
					if report.remote.is_none() && !removing {
						t.ftp_reconnect
					} else {
						""
					}
				);
			}
		}
		// 容量は一覧が確定した場所だけで照会する。非対応のサーバーでは表示しない。
		if report.remote.is_some()
			&& !self.progress.stop.load(Ordering::Relaxed)
			&& let Some(client) = self.client.as_mut()
		{
			match client.space() {
				Ok(space) => report.space = space,
				// 容量の参照権限がない場合や不正な統計値だけで、有効な一覧や接続を破棄しない。
				Err(_) if client.synchronized() => {}
				// 応答を失った接続では次のコマンドと応答を取り違えないよう再接続を促す。
				Err(_) => {
					self.client = None;
					report.remote = None;
					report.complete = false;
					report.message.push_str(&format!("  {}", t.ftp_reconnect));
				}
			}
		}
		// 更新要求や受信後はローカル一覧を取り直すが、中止要求後は列挙しない。
		if (refresh || download) && !self.progress.stop.load(Ordering::Relaxed) {
			match local_files(&self.folder, self.limit, &self.progress.stop) {
				Ok((items, limited)) => {
					report.local = Some((self.folder.clone(), items));
					// 取得した一覧が一部なら転送結果のメッセージに制限を追記する。
					if limited {
						report.message.push_str(&format!("  {}", t.ftp_limit));
					}
				}
				Err(e) => report.message.push_str(&format!("  {} ({e})", t.ftp_local)),
			}
		}
		// 作業フォルダの設定時に登録済みの接続先も読み込む。
		if load {
			match sites::load() {
				Ok(items) => report.sites = Some((items, 0)),
				Err(err) => report
					.message
					.push_str(&format!("  {} ({err})", t.ftp_store_error)),
			}
		}
		// 初回表示と明示的な更新では履歴候補も読み直す。
		if load_history {
			match sites::load_history() {
				Ok(items) => report.history = Some(items),
				Err(err) => report
					.message
					.push_str(&format!("  {} ({err})", t.ftp_history_error)),
			}
		}
		// 新しい転送画面だけに最後の成功条件を渡し、開いている画面の入力は変更しない。
		if initial {
			match sites::load_last_ftp() {
				Ok(last) => report.last_site = last,
				Err(err) => report
					.message
					.push_str(&format!("  {} ({err})", t.ftp_history_error)),
			}
		}
		report
	}

	//------------------------------------------------------------------------------
	/** ワーカーで `login` の条件を借りて認証し、初回の一覧を返します。復号した値はこの呼び出し中だけ保持し、失敗・中止時は登録や認証情報を変更しません。 */
	//------------------------------------------------------------------------------
	fn login(&mut self, login: &Login) -> io::Result<Option<(String, Vec<Entry>)>> {
		// 画面から保存済みの指定を受けたときだけ、保存停止を確認して同じ登録から復号する。
		let stored = if login.password.is_none()
			&& login.remember == Some(true)
			&& !vault::disabled(&login.site)?
		{
			// 初期選択の後で登録が削除された場合も、以前の保存値を送信しない。
			if !sites::load()?.iter().any(|s| s.same_login(&login.site)) {
				return Err(io::Error::other(self.t.ftp_password_error));
			}
			vault::load(&login.site)?
		} else {
			None
		};
		let password = login
			.password
			.as_ref()
			.or(stored.as_ref())
			.ok_or_else(|| io::Error::other(self.t.ftp_password_error))?;
		let mut target = login.site.clone();
		// 今回の通信に限って平文を使い、保存対象の TLS 優先設定は変えない。
		if login.plain_once && target.prefer_tls {
			target.secure = false;
			target.prefer_tls = false;
		}
		check_stop(&self.progress.stop)?;
		self.client = Some(Client::connect(
			&target,
			password,
			self.progress.stop.clone(),
		)?);
		let remote = self.list_remote()?;
		check_stop(&self.progress.stop)?;
		Ok(remote)
	}

	//------------------------------------------------------------------------------
	/** ワーカーで作成・権限変更・削除・転送を一件ずつ確定し、失敗時は後続を実行せず現在の対象名と完了件数を残します。 */
	//------------------------------------------------------------------------------
	fn execute(
		&mut self,
		action: Action,
		count: &mut usize,
		active: &mut String,
		download: &mut bool,
	) -> io::Result<Option<(String, Vec<Entry>)>> {
		let stop = &self.progress.stop;
		let t = self.t;

		match action {
			Action::Verify(..)
			| Action::PrepareBasket(_)
			| Action::Local(_)
			| Action::CreateLocal(_)
			| Action::Import(..)
			| Action::Export(..)
			| Action::Delete(..) => {
				return Err(io::ErrorKind::InvalidInput.into());
			}
			Action::Connect(_) => return Err(io::ErrorKind::InvalidInput.into()),
			Action::Terminal => {
				let Some(Client::Sftp(client)) = &mut self.client else {
					return Err(io::ErrorKind::NotConnected.into());
				};
				client
					.terminal(t)
					.map_err(|_| published_error(t.tool_no_shell.into()))?;
			}
			Action::Disconnect => self.client = None,
			Action::Refresh(folder, limit, _) => {
				self.folder = folder;
				self.limit = limit;
			}
			Action::Reload => {}
			Action::Enter(dir) => self
				.client
				.as_mut()
				.ok_or(io::ErrorKind::NotConnected)?
				.cwd(&dir)?,
			Action::Chmod(entry, mode) => {
				check_stop(stop)?;
				active.clone_from(&entry.name);
				let client = self.client.as_mut().ok_or(io::ErrorKind::NotConnected)?;
				// サーバー上の権限や対象が編集途中で変わっていれば、古い指定を適用しない。
				if entry.link || !(entry.dir || entry.transferable) || mode > 0o7777 {
					return Err(io::ErrorKind::InvalidInput.into());
				}
				let rows = client.conflicts()?;
				let mut matches = rows.iter().filter(|row| row.name == entry.name);
				// 同名が複数ある場合も選択時の一件に特定できない。
				if matches.next() != Some(&entry) || matches.next().is_some() {
					return Err(io::ErrorKind::AlreadyExists.into());
				}
				client.commit(|client| client.chmod(&entry.name, mode))?;
				*count = 1;
			}
			Action::CreateRemote(name) => {
				check_stop(stop)?;
				// 操作中に接続先を切り替えず、一階層の名前だけを送る。
				if !rename::valid_name(name.as_ref()) {
					return Err(io::ErrorKind::InvalidInput.into());
				}
				*active = name;
				self.client
					.as_mut()
					.ok_or(io::ErrorKind::NotConnected)?
					.mkdir(active)?;
				*count = 1;
			}
			Action::Remove { remote, files } => {
				// 各ファイルの直前に確認し、拒否・競合・失敗時に後続を削除しない。
				for entry in files {
					active.clone_from(&entry.name);
					check_stop(stop)?;
					// フォルダやリンク、別の階層を指せる名前は削除しない。
					if entry.dir
						|| entry.link
						|| !entry.transferable
						|| !rename::valid_name(entry.name.as_ref())
					{
						return Err(io::Error::new(io::ErrorKind::InvalidInput, t.ftp_unsafe));
					}
					let confirm = || self.progress.confirm(remote, true, &entry.name);
					// サーバーの操作をローカル側で代行しない。
					if remote {
						let client = self.client.as_mut().ok_or(io::ErrorKind::NotConnected)?;
						remote::delete(client, &entry, stop, t, confirm)?;
					} else {
						local::delete(&self.folder, &entry, stop, t, confirm)?;
						*download = true;
					}
					*count += 1;
				}
				active.clear();
			}
			Action::Transfer(queue) => {
				let client = self.client.as_mut().ok_or(io::ErrorKind::NotConnected)?;
				// 待機列が空になるまで一件ずつ扱い、中止や失敗で後続を止める。
				while let Some((item, number, total)) = queue.take() {
					let entry = item.file;
					let sending = item.sending;
					active.clone_from(&entry.name);
					check_stop(stop)?;
					// ローカルの現在地に安全に連結できる転送可能な名前だけを使う。
					if !entry.transferable || entry.dir || !rename::valid_name(entry.name.as_ref())
					{
						return Err(io::Error::new(io::ErrorKind::InvalidInput, t.ftp_unsafe));
					}
					// 一括送信だけは検査済みの絶対パスを使い、受信先への流用を拒否する。
					let path = match item.source {
						None => self.folder.join(&entry.name),
						Some(source)
							if sending
								&& source.is_absolute()
								&& source.file_name() == Some(entry.name.as_ref()) =>
						{
							source
						}
						Some(_) => return Err(io::ErrorKind::InvalidInput.into()),
					};
					let label = format!("{number}/{total}  {}", entry.name);
					let progress = |bytes: u64| {
						let percent = entry
							.size
							.filter(|s| *s != 0)
							.map_or(0, |s| ((bytes as u128 * 100 / s as u128).min(100)) as u32);
						// 進捗欄に書き込めない場合も転送自体の結果を変えない。
						if let Ok(mut v) = self.progress.value.lock() {
							// 同一ファイルの進捗更新ではラベルを複製し直さない。
							if v.0 != label {
								v.0.clone_from(&label);
							}
							v.1 = percent;
						}
					};
					progress(0);
					// 送信と受信で作業先を分け、受信の確定時だけローカルの変更を記録する。
					let result = if sending {
						remote::upload(client, &entry, &path, stop, t, progress, || {
							self.progress.confirm(true, false, &entry.name)
						})
					} else {
						local::receive(
							&path,
							entry.size,
							stop,
							t,
							|| self.progress.confirm(false, false, &entry.name),
							|file| client.download(&entry, file, progress),
						)
					};
					// 退避先の削除だけが失敗した場合も、完成ファイルは件数と一覧に反映する。
					if result.is_ok()
						|| result.as_ref().is_err_and(|err| {
							err.get_ref().is_some_and(|inner| inner.is::<Published>())
						}) {
						*download |= !sending;
						*count += 1;
					}
					result?;
				}
				active.clear();
			}
		}
		self.list_remote()
	}

	//------------------------------------------------------------------------------
	/** 接続中なら現在地とその一覧を一緒に取得します。失敗時は不完全な一覧を返しません。 */
	//------------------------------------------------------------------------------
	fn list_remote(&mut self) -> io::Result<Option<(String, Vec<Entry>)>> {
		// 明示的な切断後は一覧取得を試みず未接続を返す。
		let Some(client) = &mut self.client else {
			return Ok(None);
		};
		let path = client.pwd()?;
		let mut entries = client.list()?;
		// FTP の一覧で種別が確定しないリンクには追加の問い合わせを行う。
		if let Client::Ftp(ftp) = client {
			ftp.resolve_links(&path, &mut entries)?;
		}
		sort(&mut entries);
		Ok(Some((path, entries)))
	}
}

//------------------------------------------------------------------------------
/**
 * 初回一覧を取得済みの `login` をワーカーで引き取り、保存結果を `report` に加えます。
 * `t` は画面の表示言語です。登録の確定に失敗した場合は認証情報に触れず、接続を維持します。
 * 手動履歴または登録の確定後に最後の接続先を記録します。記録や認証情報の更新失敗は別に通知します。
 */
//------------------------------------------------------------------------------
fn save_login(login: Login, report: &mut Report, t: &Labels) {
	// 手動接続には登録を作らず、認証情報を含まない接続履歴だけを更新する。
	if login.remember.is_none() {
		match sites::remember_history(login.site.clone()).and_then(|items| {
			report.history = Some(items);
			sites::remember_last_ftp(LastFtp::Manual(login.site))
		}) {
			Ok(()) => {}
			Err(err) => report
				.message
				.push_str(&format!("  {} ({err})", t.ftp_history_error)),
		}
		return;
	}

	let mut password_error = false;
	let site = &login.site;
	// 新規登録や編集では、登録一覧を保存できたときだけパスワードの設定を変更する。
	if let Some((previous, index)) = login.registration {
		let result = registration_items(&previous, index, site).and_then(|items| {
			let cleaned = save_sites(&previous, &items)?;
			Ok((items, cleaned))
		});
		// 接続成功は維持し、競合などによる保存失敗だけを追加で通知する。
		match result {
			Ok((items, cleaned)) => {
				report.sites = Some((items, index));
				password_error = !cleaned;
			}
			Err(err) => {
				report
					.message
					.push_str(&format!("  {} ({err})", t.ftp_store_error));
				return;
			}
		}
	}
	// 既存登録を再利用した場合も、ディスクの現在の登録と認証条件が一致するときだけ記録する。
	let registered = match &report.sites {
		Some((items, _)) => Ok(items.iter().find(|s| s.same_login(site)).cloned()),
		None => sites::load().map(|items| items.into_iter().find(|s| s.same_login(site))),
	};
	// 登録の消失や読み取り失敗では、前回の選択と認証情報を維持する。
	let Ok(Some(registered)) = registered else {
		report.message.push_str(&format!("  {}", t.ftp_store_error));
		return;
	};
	// 最終接続先の保存失敗で、既に確定した登録や認証情報の処理を取り消さない。
	if let Err(err) = sites::remember_last_ftp(LastFtp::Registered(registered)) {
		report
			.message
			.push_str(&format!("  {} ({err})", t.ftp_history_error));
	}

	// 入力値だけを更新対象にし、保存値で認証したときは既存の暗号文を保持する。
	if let (Some(remember), Some(password)) = (login.remember, login.password) {
		// 保存を止める場合は、既存の暗号文を消去する前に停止を記録する。
		let result = if remember && !password.is_empty() {
			vault::save(site, &password).and_then(|()| vault::set_disabled(site, false))
		} else {
			vault::set_disabled(site, !remember).and_then(|()| vault::remove(site))
		};
		password_error |= result.is_err();
	}
	// 旧登録の後始末と新しい認証情報の更新で重複する警告をまとめる。
	if password_error {
		report
			.message
			.push_str(&format!("  {}", t.ftp_password_error));
	}
}

//------------------------------------------------------------------------------
/**
 * 編集前の `previous` のうち、1 始まりの `index` に接続済みの `site` を反映した一覧を返します。
 * 末尾の次だけを追加とし、位置が範囲外なら入力を変更せずエラーを返します。
 */
//------------------------------------------------------------------------------
fn registration_items(previous: &[Site], index: usize, site: &Site) -> io::Result<Vec<Site>> {
	let position = index
		.checked_sub(1)
		.filter(|&i| i <= previous.len())
		.ok_or(io::ErrorKind::InvalidInput)?;
	let mut items = previous.to_vec();
	// 他の登録の順番を維持し、新規登録だけを末尾に加える。
	if position == items.len() {
		items.push(site.clone());
	} else {
		items[position].clone_from(site);
	}
	Ok(items)
}

//------------------------------------------------------------------------------
/**
 * ワーカーで編集前の `previous` と設定が一致する場合に `items` を確定します。
 * 競合や保存失敗では既存設定と認証情報を維持してエラーを返します。
 * 確定できた場合は旧登録の認証情報と保存停止の印をすべて回収できたときに真を返します。
 */
//------------------------------------------------------------------------------
fn save_sites(previous: &[Site], items: &[Site]) -> io::Result<bool> {
	sites::save_if_unchanged(previous, items)?;
	let mut cleaned = true;
	// 削除や認証条件の変更で不要になった情報だけを消去し、開始フォルダだけの変更では保持する。
	for old in previous {
		// 一部で回収できなくても、他の不要な登録の後始末は続ける。
		if !items.iter().any(|site| site.same_login(old)) {
			cleaned &= vault::remove(old)
				.and_then(|()| vault::set_disabled(old, false))
				.is_ok();
		}
	}
	Ok(cleaned)
}

//------------------------------------------------------------------------------
/** 中止要求があれば次の I/O や確定へ進みません。 */
//------------------------------------------------------------------------------
fn check_stop(stop: &AtomicBool) -> io::Result<()> {
	// 中止要求を通信障害と区別できるエラーで伝える。
	if stop.load(Ordering::Relaxed) {
		Err(io::ErrorKind::Interrupted.into())
	} else {
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** フォルダ優先、名前は大文字小文字を区別しない順にします。 */
//------------------------------------------------------------------------------
fn sort(items: &mut [Entry]) {
	items.sort_by_cached_key(|item| (!item.dir, item.name.to_lowercase()));
}

//------------------------------------------------------------------------------
/**
 * ワーカーで送信元 paths の絶対位置と通常ファイルの属性を登録順に確定します。
 * 中止、同名の送信先、再解析ポイント、読取失敗は一式を拒否し、案内には t を使います。接続と実ファイルは変更しません。
 */
//------------------------------------------------------------------------------
fn basket_files(
	paths: Vec<PathBuf>,
	stop: &AtomicBool,
	t: &Labels,
) -> io::Result<Vec<(PathBuf, Entry)>> {
	let mut names = std::collections::HashSet::new();
	let mut files = Vec::with_capacity(paths.len());
	// 一件でも送信できない入力があれば、他のファイルだけを送らない。
	for path in paths {
		check_stop(stop)?;
		let name = path
			.file_name()
			.filter(|name| path.is_absolute() && rename::valid_name(name))
			.and_then(|name| name.to_str())
			.ok_or(io::ErrorKind::InvalidInput)?;
		// 上書き確認と同じ大小文字の判定で、送信先が衝突する要求を拒否する。
		if !names.insert(name.to_lowercase()) {
			return Err(io::Error::new(
				io::ErrorKind::AlreadyExists,
				format!("{} {name}", t.tool_duplicate),
			));
		}
		let meta = fs::symlink_metadata(&path)?;
		// 転送先の名前と元の実体を一対一に保ち、フォルダやリンクは送信しない。
		if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
			return Err(io::Error::new(
				io::ErrorKind::InvalidInput,
				format!("{} {name}", t.tool_regular),
			));
		}
		let entry = local_entry(name.to_owned(), &meta);
		files.push((path, entry));
	}
	check_stop(stop)?;
	Ok(files)
}

//------------------------------------------------------------------------------
/** ローカルの名前と列挙済み属性から、送信直前に再照合するサイズと更新情報を作ります。 */
//------------------------------------------------------------------------------
fn local_entry(name: String, meta: &fs::Metadata) -> Entry {
	Entry {
		name,
		dir: meta.is_dir(),
		link: false,
		permissions: None,
		transferable: meta.is_file(),
		revision: meta.is_file().then(|| local::revision(meta)),
		size: meta.is_file().then_some(meta.len()),
	}
}

//------------------------------------------------------------------------------
/** 直下の通常ファイルとフォルダを列挙し、再解析ポイントを除きます。変換不能な名前を別のパスへ変換しません。 */
//------------------------------------------------------------------------------
fn local_files(folder: &Path, limit: usize, stop: &AtomicBool) -> io::Result<(Vec<Entry>, bool)> {
	let mut files = Vec::new();
	let mut limited = false;
	// フォルダ直下を上限まで列挙し、一件ごとに停止を確認する。
	for found in fs::read_dir(folder)? {
		check_stop(stop)?;
		let item = found?;
		// 名前を欠損なく伝送できない項目は転送候補にしない。
		let Ok(name) = item.file_name().into_string() else {
			continue;
		};
		let meta = item.metadata()?;
		// 再解析ポイントや通常のファイルとフォルダ以外の項目を除く。
		if !(meta.is_file() || meta.is_dir())
			|| meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
		{
			continue;
		}
		// 上限を超える候補が見つかった時点で一覧の省略を記録する。
		if files.len() >= limit {
			limited = true;
			break;
		}
		files.push(local_entry(name, &meta));
	}
	sort(&mut files);
	Ok((files, limited))
}

//------------------------------------------------------------------------------
/** ワーカーで folder 直下に name を一度だけ作成します。中止・競合・不正な名前では既存項目を変更しません。 */
//------------------------------------------------------------------------------
fn create_local(folder: &Path, name: &str, stop: &AtomicBool) -> io::Result<()> {
	check_stop(stop)?;
	// 区切り、親参照や予約名が対象フォルダを指し替えることを防ぐ。
	if !rename::valid_name(name.as_ref()) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	fs::create_dir(folder.join(name))
}

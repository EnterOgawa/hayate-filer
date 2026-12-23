//------------------------------------------------------------------------------
/*!
 * - ファイル: transport.rs
 * - 概要: SSH の認証と、対話端末・SFTP のチャネルをワーカー内で管理します。
 * - バージョン: 01.07.00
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
	io::{self, ErrorKind},
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
	time::Duration,
};

use russh::{
	Channel, ChannelMsg, client, kex,
	keys::{Algorithm, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKeyOrCertificate},
};
use russh_sftp::{
	client::{RawSftpSession, error::Error as SftpError, rawsession::SftpResult},
	extensions::STATVFS,
	protocol::{StatusCode, VERSION},
};
use tokio::{
	runtime::{Builder, Runtime},
	time,
};

use super::super::{keys, sites::Site};
use super::{HostKey, error};
use crate::language::Labels;

// 全転送時間は制限せず、名前解決を含む鍵交換と個々の要求に期限を設ける。
const TIMEOUT: Duration = Duration::from_secs(30);
// 別スレッドの中止要求を通信が止まっている間も読み直す間隔。
const POLL: Duration = Duration::from_millis(100);

/// この接続のホストとポートに対して、利用者が照合した指紋だけを保持します。
struct Verifier {
	/// 未照合時は空文字列で、いずれのホスト鍵も拒否します。
	expected: String,
}

impl client::Handler for Verifier {
	/// 鍵の不一致だけは画面から取り出せる HostKey を内包します。
	type Error = russh::Error;

	//------------------------------------------------------------------------------
	/** SSH 署名を検証済みの key の指紋が一致したときだけ真を返し、未登録・不一致時は HostKey で認証を止めます。 */
	//------------------------------------------------------------------------------
	async fn check_server_key(
		&mut self,
		key: &PublicKeyOrCertificate,
	) -> Result<bool, Self::Error> {
		let actual = key.public_key().fingerprint(HashAlg::Sha256).to_string();
		// 接続先の確認と同意は画面に任せ、同じ接続で認証に進ませない。
		if actual != self.expected {
			return Err(io::Error::new(ErrorKind::PermissionDenied, HostKey { actual }).into());
		}
		Ok(true)
	}
}

/// 接続元のワーカーと、送信中の端末ワーカーが共有する認証済みの SSH 接続です。
pub(super) struct Connection {
	/// 端末・サブシステムの利用中は制御接続を保持します。
	ssh: client::Handle<Verifier>,
	/// 対話チャネルの入出力タスクを同じ接続で駆動し、接続破棄時に停止します。
	pub(super) runtime: Runtime,
	/// 端末で接続先を表示するためのホスト名です。資格情報を含みません。
	pub(super) host: String,
	/// 接続元の終了後は新たな転送を禁止し、確定中の退避・復旧だけは完了を待ちます。
	closed: AtomicBool,
}

impl Connection {
	//------------------------------------------------------------------------------
	/** 接続元が存在し、SSH 通信も継続中なら真を返します。終了フラグは他の値を公開しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn active(&self) -> bool {
		!self.closed.load(Ordering::Relaxed) && !self.ssh.is_closed()
	}
}

/// 端末からの送信チャネルだけに紐付く起動元の情報です。
struct UploadContext {
	/// 確定中も保持する元の中止先です。
	stop: Arc<AtomicBool>,
	/// 端末の送信確認と同じ表示言語です。
	t: &'static Labels,
}

/// チャネルごとに一つのワーカーが占有する通信状態です。
pub(super) struct Transport {
	/// 認証済みの SSH 接続です。端末の送信待機中は弱参照だけを渡します。
	pub(super) connection: Arc<Connection>,
	/// 端末からの独立した送信にだけ設定します。接続元では未設定です。
	upload: Option<UploadContext>,
	/// ワーカーが確定と復旧を一単位で行う間だけ、利用者からの中止要求を保留します。
	pub(super) stop: Arc<AtomicBool>,
	/// サーバーが statvfs@openssh.com の版 2 を通知したことを表します。
	pub(super) statvfs: bool,
	/// 応答未確定の要求がある場合は、作業名の削除を含め後続要求を禁止します。
	ready: bool,
}

impl Drop for Transport {
	//------------------------------------------------------------------------------
	/** 接続元を閉じた場合だけ、端末からの後続要求を止めます。個別送信の終了は他のチャネルに影響しません。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// 単独の終了フラグだけを共有し、残っている送信の後始末はそのワーカーに任せる。
		if self.upload.is_none() {
			self.connection.closed.store(true, Ordering::Relaxed);
		}
	}
}

//------------------------------------------------------------------------------
/** stop は単独のフラグなので Relaxed で読み、中止後に stage の処理を開始しません。 */
//------------------------------------------------------------------------------
fn check_stop(stop: &AtomicBool, stage: &'static str) -> io::Result<()> {
	// 送信を始める前なら応答の同期状態は変わらない。
	if stop.load(Ordering::Relaxed) {
		return Err(error(stage, ErrorKind::Interrupted));
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * ワーカーの runtime で stage の処理を一度だけ実行し、完了値を返します。
 * stop がある場合は中止を監視します。期限または中止後に実行中だった要求は再利用しません。
 * 確定処理は stop を渡さず、発行後は応答または期限まで待ちます。
 */
//------------------------------------------------------------------------------
fn wait<T>(
	runtime: &Runtime,
	stage: &'static str,
	stop: Option<&AtomicBool>,
	operation: impl Future<Output = T>,
) -> io::Result<T> {
	runtime.block_on(async {
		let cancelled = async {
			// 確定操作では発行後の中止と完了通知の競合を避ける。
			let Some(stop) = stop else {
				return std::future::pending().await;
			};
			// 応答・期限・中止のいずれかで監視も終わる。
			while !stop.load(Ordering::Relaxed) {
				time::sleep(POLL).await;
			}
		};
		tokio::select! {
			biased;
			result = time::timeout(TIMEOUT, operation) => result.map_err(|_| error(stage, ErrorKind::TimedOut)),
			() = cancelled => Err(error(stage, ErrorKind::Interrupted)),
		}
	})
}

//------------------------------------------------------------------------------
/** SSH の stage と原因を返します。鍵の照合結果と OS エラーを保ち、受信した本文は出力しません。 */
//------------------------------------------------------------------------------
fn ssh_error(stage: &'static str, cause: russh::Error) -> io::Error {
	// サーバーが提示する任意の文字列は資格情報と同じく表示対象外とする。
	let kind = match cause {
		russh::Error::IO(e) => return e,
		russh::Error::NoCommonAlgo { .. } | russh::Error::UnsupportedAuthMethod => {
			ErrorKind::Unsupported
		}
		russh::Error::Disconnect | russh::Error::HUP => ErrorKind::ConnectionAborted,
		russh::Error::NotAuthenticated | russh::Error::RequestDenied => ErrorKind::PermissionDenied,
		_ => ErrorKind::InvalidData,
	};
	error(stage, kind)
}

//------------------------------------------------------------------------------
/**
 * ホスト鍵を検証済みの ssh で user を認証します。チャネルは開きません。
 * key があれば公開鍵認証だけを、なければ password 認証だけを試みます。
 * 認証に失敗した接続は呼び出し元が破棄します。
 */
//------------------------------------------------------------------------------
async fn login(
	ssh: &mut client::Handle<Verifier>,
	user: &str,
	password: &str,
	key: Option<PrivateKey>,
) -> io::Result<()> {
	// 秘密鍵のパスフレーズを SSH パスワードとして送らない。
	let result = if let Some(key) = key {
		// RSA 署名は SHA-2 のみ。拡張情報のない相手には SHA-256 を要求する。
		let hash = if key.algorithm().is_rsa() {
			ssh.best_supported_rsa_hash()
				.await
				.map_err(|e| ssh_error("RSA", e))?
				.flatten()
				.or(Some(HashAlg::Sha256))
		} else {
			None
		};
		ssh.authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
			.await
	} else {
		ssh.authenticate_password(user, password).await
	}
	.map_err(|e| ssh_error("AUTH", e))?;
	// 追加認証が必要な場合も端末・転送どちらのチャネルも開かない。
	if !result.success() {
		return Err(error("AUTH", ErrorKind::PermissionDenied));
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 認証済みの ssh に転送専用のチャネルを開き、サブシステムの拒否時は接続元へ失敗を返します。 */
//------------------------------------------------------------------------------
async fn open_sftp(ssh: &client::Handle<Verifier>) -> io::Result<RawSftpSession> {
	let mut channel = ssh
		.channel_open_session()
		.await
		.map_err(|e| ssh_error("CHANNEL", e))?;
	channel
		.request_subsystem(true, "sftp")
		.await
		.map_err(|e| ssh_error("SUBSYSTEM", e))?;
	// チャネルのウィンドウ調整だけを読み飛ばし、サブシステムの明示的な成功を待つ。
	loop {
		match channel.wait().await {
			Some(ChannelMsg::Success) => break,
			Some(ChannelMsg::WindowAdjusted { .. }) => continue,
			_ => {
				// 拒否されたチャネルだけを閉じる。切断済みなら元の拒否理由を優先する。
				let _ = channel.close().await;
				return Err(error("SUBSYSTEM", ErrorKind::Unsupported));
			}
		}
	}
	let session = RawSftpSession::new(channel.into_stream());
	session.set_timeout(TIMEOUT.as_secs());
	Ok(session)
}

impl Transport {
	//------------------------------------------------------------------------------
	/** 認証済み接続で PTY とシェルの許可を順に待ち、拒否・中止時は端末を開きません。 */
	//------------------------------------------------------------------------------
	pub(super) fn shell(&self) -> io::Result<Channel<client::Msg>> {
		self.check("SHELL")?;
		let channel = wait(&self.connection.runtime, "SHELL", Some(&self.stop), async {
			let mut channel = self
				.connection
				.ssh
				.channel_open_session()
				.await
				.map_err(|e| ssh_error("CHANNEL", e))?;
			// PTY が許可されてから同じチャネルに対話シェルを要求する。
			for stage in ["PTY", "SHELL"] {
				// 初期寸法はコンソール起動後に実際の表示範囲で更新する。
				if stage == "PTY" {
					channel
						.request_pty(true, "xterm-256color", 100, 30, 0, 0, &[])
						.await
				} else {
					channel.request_shell(true).await
				}
				.map_err(|e| ssh_error(stage, e))?;
				// 要求と無関係なウィンドウ調整を除き、許可の明示応答だけを受け入れる。
				loop {
					match channel.wait().await {
						Some(ChannelMsg::Success) => break,
						Some(ChannelMsg::WindowAdjusted { .. }) => continue,
						_ => {
							// 拒否の報告を優先し、転送に共用する接続では端末側だけを閉じる。
							let _ = channel.close().await;
							return Err(error(stage, ErrorKind::PermissionDenied));
						}
					}
				}
			}
			Ok(channel)
		})??;
		// シェル許可と中止が競合した場合にも子プロセスを起動しない。
		check_stop(&self.stop, "SHELL")?;
		Ok(channel)
	}

	//------------------------------------------------------------------------------
	/** ワーカーで site の鍵を照合し、password または鍵と合言葉で SSH 認証します。stop や失敗時は再試行しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn connect(site: &Site, password: &str, stop: Arc<AtomicBool>) -> io::Result<Self> {
		check_stop(&stop, "CONNECT")?;
		let host = site
			.host
			.strip_prefix('[')
			.and_then(|s| s.strip_suffix(']'))
			.unwrap_or(&site.host);
		// 接続先を URL や別のパスとして解釈しない。
		if site.port == 0
			|| host.is_empty()
			|| host.contains(['/', '\\', '@', '[', ']', '\0'])
			|| host.chars().any(char::is_whitespace)
			|| site.user.is_empty()
			|| site.user.chars().any(char::is_control)
		{
			return Err(error("CONNECT", ErrorKind::InvalidInput));
		}
		let mut config = client::Config {
			nodelay: true,
			..Default::default()
		};
		// SHA-1 によるホスト署名を除外し、Curve25519 のほか ECDH にも対応する。
		config
			.preferred
			.key
			.to_mut()
			.retain(|a| !matches!(a, Algorithm::Rsa { hash: None }));
		config.preferred.kex.to_mut().extend([
			kex::ECDH_SHA2_NISTP256,
			kex::ECDH_SHA2_NISTP384,
			kex::ECDH_SHA2_NISTP521,
		]);
		let verifier = Verifier {
			expected: site.fingerprint.clone(),
		};
		let runtime = Builder::new_multi_thread()
			.worker_threads(1)
			.enable_all()
			.build()?;
		let handshake = client::connect(Arc::new(config), (host, site.port), verifier);
		// 名前解決の OS 呼び出しだけが残り得る。接続に進む Future は破棄済み。
		let mut ssh = match wait(&runtime, "CONNECT", Some(&stop), handshake) {
			Ok(result) => result.map_err(|e| ssh_error("CONNECT", e))?,
			Err(e) => {
				runtime.shutdown_background();
				return Err(e);
			}
		};
		check_stop(&stop, "KEY")?;
		// 鍵ファイルの読み取りと復号はホスト照合後にランタイムの外で行う。
		let key = (!site.key.is_empty())
			.then(|| keys::load(&site.key, password))
			.transpose()?;
		check_stop(&stop, "AUTH")?;
		wait(
			&runtime,
			"AUTH",
			Some(&stop),
			login(&mut ssh, &site.user, password, key),
		)??;
		Ok(Self {
			connection: Arc::new(Connection {
				ssh,
				runtime,
				host: site.host.clone(),
				closed: AtomicBool::new(false),
			}),
			upload: None,
			stop,
			statvfs: false,
			ready: true,
		})
	}

	//------------------------------------------------------------------------------
	/** 端末の送信要求一件だけに connection を貸し、表示言語 t、独立した stop と同期状態を保持します。切断後は再接続しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn for_upload(
		connection: Arc<Connection>,
		stop: Arc<AtomicBool>,
		t: &'static Labels,
	) -> io::Result<Self> {
		// 送信のために接続元の資格情報を取得したり、別の接続先へ切り替えたりしない。
		if !connection.active() {
			return Err(error("SUBSYSTEM", ErrorKind::NotConnected));
		}
		Ok(Self {
			connection,
			upload: Some(UploadContext {
				stop: stop.clone(),
				t,
			}),
			stop,
			statvfs: false,
			ready: true,
		})
	}

	//------------------------------------------------------------------------------
	/** 専用チャネルで SFTP v3 を初期化し、容量照会の対応を記録します。中止・失敗時はこのチャネルだけを破棄します。 */
	//------------------------------------------------------------------------------
	pub(super) fn sftp(&mut self) -> io::Result<RawSftpSession> {
		self.check("SUBSYSTEM")?;
		let raw = wait(
			&self.connection.runtime,
			"SUBSYSTEM",
			Some(&self.stop),
			open_sftp(&self.connection.ssh),
		)??;
		let version = self.request("INIT", raw.init())?;
		// v3 の上書き禁止の改名とフラグの意味を前提にする。
		if version.version != VERSION {
			return Err(error("INIT", ErrorKind::Unsupported));
		}
		self.statvfs = version.extensions.get(STATVFS).is_some_and(|v| v == "2");
		Ok(raw)
	}

	//------------------------------------------------------------------------------
	/** 接続が生存し、応答不明の要求が残っていない場合だけ真を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn synchronized(&self) -> bool {
		self.ready && !self.connection.ssh.is_closed()
	}

	//------------------------------------------------------------------------------
	/** stage の開始前に中止要求と接続状態を確認します。失敗時は新しい要求を発行しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn check(&self, stage: &'static str) -> io::Result<()> {
		// 接続元を閉じた場合も通常の中止と同様に、確定・復旧中は元の中止先だけに記録する。
		if let Some(upload) = &self.upload
			&& self.connection.closed.load(Ordering::Relaxed)
		{
			upload.stop.store(true, Ordering::Relaxed);
		}
		check_stop(&self.stop, stage)?;
		// 未確認の確定処理の後で同じ作業名を再利用しない。
		if !self.synchronized() {
			return Err(error(stage, ErrorKind::NotConnected));
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** stage の中止可能な operation を実行し、応答が得られない場合は接続を無効にします。 */
	//------------------------------------------------------------------------------
	pub(super) fn request<T>(
		&mut self,
		stage: &'static str,
		operation: impl Future<Output = SftpResult<T>>,
	) -> io::Result<T> {
		self.check(stage)?;
		self.exchange(stage, true, operation)
	}

	//------------------------------------------------------------------------------
	/** 開始条件を確認済みの確定・解放処理を実行します。発行後は中止せず stage の応答と期限で判定します。 */
	//------------------------------------------------------------------------------
	pub(super) fn finish<T>(
		&mut self,
		stage: &'static str,
		operation: impl Future<Output = SftpResult<T>>,
	) -> io::Result<T> {
		self.exchange(stage, false, operation)
	}

	//------------------------------------------------------------------------------
	/** stage の operation は cancellable の場合だけ中止を監視します。応答不明時は接続を再利用しません。 */
	//------------------------------------------------------------------------------
	fn exchange<T>(
		&mut self,
		stage: &'static str,
		cancellable: bool,
		operation: impl Future<Output = SftpResult<T>>,
	) -> io::Result<T> {
		self.ready = false;
		let stop = cancellable.then_some(self.stop.as_ref());
		let result = wait(&self.connection.runtime, stage, stop, operation)?;
		// 状態コードを受け取った拒否応答は、通信断と区別して後片付けを許可する。
		self.ready = match &result {
			Ok(_) => true,
			Err(SftpError::Status(status)) => !matches!(
				status.status_code,
				StatusCode::NoConnection | StatusCode::ConnectionLost | StatusCode::BadMessage
			),
			Err(_) => false,
		};
		result.map_err(|cause| {
			// 受信したエラーメッセージを UI に流さず、段階と分類だけを渡す。
			let kind = match cause {
				SftpError::Status(status) => match status.status_code {
					StatusCode::Eof => ErrorKind::UnexpectedEof,
					StatusCode::NoSuchFile => ErrorKind::NotFound,
					StatusCode::PermissionDenied => ErrorKind::PermissionDenied,
					StatusCode::OpUnsupported => ErrorKind::Unsupported,
					StatusCode::NoConnection | StatusCode::ConnectionLost => {
						ErrorKind::ConnectionAborted
					}
					StatusCode::Ok | StatusCode::BadMessage => ErrorKind::InvalidData,
					StatusCode::Failure => ErrorKind::Other,
				},
				SftpError::Timeout => ErrorKind::TimedOut,
				SftpError::Limited(_) => ErrorKind::FileTooLarge,
				_ => ErrorKind::ConnectionAborted,
			};
			// 端末の専用チャネルでは OPEN は常に新規作成。読み取り失敗や一律の Failure は権限不足と断定しない。
			if let Some(upload) = &self.upload
				&& kind == ErrorKind::PermissionDenied
			{
				let t = upload.t;
				match stage {
					"OPEN" => {
						return io::Error::new(
							kind,
							super::CreateDenied {
								message: t.ssh_write_denied,
							},
						);
					}
					"WRITE" => {
						return io::Error::new(kind, t.ssh_write_denied);
					}
					"RENAME" => {
						return io::Error::new(kind, t.ssh_rename_denied);
					}
					"REALPATH" | "OPENDIR" | "READDIR" => {
						return io::Error::new(kind, t.ssh_access_denied);
					}
					_ => {}
				}
			}
			error(stage, kind)
		})
	}
}

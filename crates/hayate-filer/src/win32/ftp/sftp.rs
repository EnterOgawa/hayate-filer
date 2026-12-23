//------------------------------------------------------------------------------
/*!
 * - ファイル: sftp.rs
 * - 概要: ホスト鍵を照合した SSH 接続で対話端末と SFTP のファイル操作を提供します。
 * - バージョン: 01.09.00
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

mod transport;

use std::{
	fmt,
	fs::File,
	io::{self, ErrorKind, Read, Write},
	sync::{Arc, atomic::AtomicBool},
};

use russh::{Channel, client};
use russh_sftp::{
	client::RawSftpSession,
	protocol::{FileAttributes, FileMode, OpenFlags, SftpHandle},
};
use tokio::{runtime::Runtime, task::JoinHandle};

use super::{
	protocol::{Entry, MAX_BYTES, MAX_ITEMS, filename, unix_mode},
	sites::Site,
	worker,
};
use crate::{language::Labels, win32::terminal};
use transport::Transport;

// SFTP v3 の一要求ごとに読み書きするデータの最大バイト数。
const BLOCK: u32 = 32 << 10;

/// SSH 端末からの排他作成が拒否され、作業ファイルも作成されていないことを示します。
#[derive(Debug)]
pub(super) struct CreateDenied {
	/// 端末の表示言語での書き込み権限の案内です。
	message: &'static str,
}

impl fmt::Display for CreateDenied {
	//------------------------------------------------------------------------------
	/** サーバーの自由記述を表示せず、送信先の権限を確認するよう伝えます。 */
	//------------------------------------------------------------------------------
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.message)
	}
}

impl std::error::Error for CreateDenied {}

/// 利用者が接続先ごとに照合する SSH ホスト鍵の指紋です。
#[derive(Debug)]
pub(super) struct HostKey {
	/// 相手が示した公開鍵の OpenSSH 形式の SHA256 指紋です。
	pub actual: String,
}

impl fmt::Display for HostKey {
	//------------------------------------------------------------------------------
	/** 表示先 formatter には公開情報の指紋だけを書き、出力先の失敗を返します。 */
	//------------------------------------------------------------------------------
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(formatter, "SSH HOST KEY ({})", self.actual)
	}
}

impl std::error::Error for HostKey {}

/// ワーカーが対話終了または中止まで所有する端末専用の SSH 接続です。
pub(super) struct Terminal {
	/// 端末入出力と子プロセスの終了を監視します。
	task: JoinHandle<()>,
	/// 破棄時に通信と端末タスクをまとめて停止する専用の実行環境です。
	transport: Transport,
}

impl Terminal {
	//------------------------------------------------------------------------------
	/** ワーカーで site と password を用いて表示言語 t の端末を開きます。未照合なら認証前に HostKey を返し、stop や失敗時は切断します。 */
	//------------------------------------------------------------------------------
	pub(super) fn connect(
		site: &Site,
		password: &str,
		stop: Arc<AtomicBool>,
		t: &'static Labels,
	) -> io::Result<Self> {
		Self::connect_with(site, password, stop, t, terminal::start)
	}

	//------------------------------------------------------------------------------
	/** site と password で認証後、対話チャネル、送信窓口、表示言語 t を start に渡します。stop や失敗時は実行環境ごと破棄します。 */
	//------------------------------------------------------------------------------
	fn connect_with(
		site: &Site,
		password: &str,
		stop: Arc<AtomicBool>,
		t: &'static Labels,
		start: impl FnOnce(
			&Runtime,
			Channel<client::Msg>,
			terminal::Uploader,
			&str,
			&'static Labels,
		) -> io::Result<JoinHandle<()>>,
	) -> io::Result<Self> {
		let transport = Transport::connect(site, password, stop)?;
		let task = transport.start_terminal(t, start)?;
		Ok(Self { task, transport })
	}

	//------------------------------------------------------------------------------
	/** SSH 接続と端末の入出力タスクがどちらも継続中なら、終了を待たずに真を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn active(&self) -> bool {
		self.transport.synchronized() && !self.task.is_finished()
	}
}

impl Transport {
	//------------------------------------------------------------------------------
	/** シェル、ホスト名、送信用の弱参照、表示言語 t を start に渡し、端末タスクを返します。失敗時も既存の転送を保ちます。 */
	//------------------------------------------------------------------------------
	fn start_terminal(
		&self,
		t: &'static Labels,
		start: impl FnOnce(
			&Runtime,
			Channel<client::Msg>,
			terminal::Uploader,
			&str,
			&'static Labels,
		) -> io::Result<JoinHandle<()>>,
	) -> io::Result<JoinHandle<()>> {
		let channel = self.shell()?;
		let connection = Arc::downgrade(&self.connection);
		// 端末の送信ワーカーだけが逐次呼び出す。接続元の切断後は新しいチャネルを開かない。
		let upload = Box::new(move |request| {
			worker::terminal_upload(
				request,
				t,
				|| connection.upgrade().is_some_and(|ssh| ssh.active()),
				|stop, directory| {
					let ssh = connection.upgrade().ok_or(ErrorKind::NotConnected)?;
					let transport = Transport::for_upload(ssh, stop, t)?;
					Client::open(transport, directory)
				},
			);
		});
		start(
			&self.connection.runtime,
			channel,
			upload,
			&self.connection.host,
			t,
		)
	}
}

/// 一つの転送ワーカーが所有し、UI とは中止要求だけを共有する SFTP 接続です。
pub(super) struct Client {
	/// SSH チャネル上の SFTP v3 セッションです。接続を閉じるときは先に破棄します。
	raw: RawSftpSession,
	/// SSH と要求の実行状態を保持します。
	transport: Transport,
	/// REALPATH で確認した絶対ディレクトリです。
	directory: String,
}

//------------------------------------------------------------------------------
/** 通信段階 stage と分類 kind を付け、外部からの本文は含めずにエラーを返します。 */
//------------------------------------------------------------------------------
fn error(stage: &'static str, kind: ErrorKind) -> io::Error {
	// 認証や対話端末の失敗は、その後の SFTP 要求と区別して通知する。
	let protocol = match stage {
		"CONNECT" | "KEY" | "RSA" | "AUTH" | "CHANNEL" | "PTY" | "SHELL" => "SSH",
		_ => "SFTP",
	};
	io::Error::new(kind, format!("{protocol} {stage} ({kind})"))
}

//------------------------------------------------------------------------------
/** 現在の絶対パス base と検証済みの相対パス path をサーバー用に連結します。 */
//------------------------------------------------------------------------------
fn join(base: &str, path: &str) -> String {
	format!("{}/{path}", base.trim_end_matches('/'))
}

//------------------------------------------------------------------------------
/** READDIR の mode を種別付きの権限表示に変換します。種別不明時も受信した権限ビットは残します。 */
//------------------------------------------------------------------------------
fn permissions(mode: u32) -> String {
	// 種別を示すビットは互いに重なるため、マスク後の値全体で判定する。
	let kind = match FileMode::from_bits_truncate(mode) {
		FileMode::DIR => 'd',
		FileMode::REG => '-',
		FileMode::LNK => 'l',
		FileMode::FIFO => 'p',
		FileMode::CHR => 'c',
		FileMode::BLK => 'b',
		FileMode::SOCK => 's',
		_ => '?',
	};
	unix_mode(kind, mode)
}

impl Client {
	//------------------------------------------------------------------------------
	/** 認証済みの接続に表示言語 t の対話端末と送信窓口を追加し、失敗時も転送チャネルと現在地を維持します。 */
	//------------------------------------------------------------------------------
	pub(super) fn terminal(&self, t: &'static Labels) -> io::Result<()> {
		// 転送接続が実行環境を所有するため、端末の終了を待たずに次の転送を受け付ける。
		self.transport.start_terminal(t, terminal::start).map(drop)
	}

	//------------------------------------------------------------------------------
	/** ワーカーが確定と復旧を一単位で行う間だけ切り替える中止要求の参照先を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn stop_mut(&mut self) -> &mut Arc<AtomicBool> {
		&mut self.transport.stop
	}

	//------------------------------------------------------------------------------
	/** ワーカーで site と password を使い接続します。鍵未照合時は認証せず HostKey を返し、stop や失敗時は切断します。 */
	//------------------------------------------------------------------------------
	pub(super) fn connect(site: &Site, password: &str, stop: Arc<AtomicBool>) -> io::Result<Self> {
		Self::open(Transport::connect(site, password, stop)?, ".")
	}

	//------------------------------------------------------------------------------
	/** transport の新しい SFTP チャネルを directory に固定します。失敗時は別の場所へ移動せずチャネルを破棄します。 */
	//------------------------------------------------------------------------------
	fn open(mut transport: Transport, directory: &str) -> io::Result<Self> {
		let raw = transport.sftp()?;
		let mut client = Self {
			raw,
			transport,
			directory: ".".to_owned(),
		};
		client.cwd(directory)?;
		Ok(client)
	}

	//------------------------------------------------------------------------------
	/** 直前の要求が未確定でなく、新しい操作や後片付けを行える場合だけ真を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn synchronized(&self) -> bool {
		self.transport.synchronized()
	}

	//------------------------------------------------------------------------------
	/** 接続の確認済みディレクトリを返します。通信異常・中止後は表示を更新しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn pwd(&mut self) -> io::Result<String> {
		self.transport.check("PWD")?;
		Ok(self.directory.clone())
	}

	//------------------------------------------------------------------------------
	/** 現在地のディスク使用量と総容量をバイトで返します。非対応なら値なし、中止・不正値・桁あふれではエラーを返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn space(&mut self) -> io::Result<Option<(u64, u64)>> {
		const STAGE: &str = "STATVFS";
		// 相手が対応版を通知しない場合は要求を送らず、接続状態だけを確認する。
		if !self.transport.statvfs {
			self.transport.check(STAGE)?;
			return Ok(None);
		}
		// 対応を通知した相手からも、明示的な非対応応答は受け入れる。
		let stats = match self
			.transport
			.request(STAGE, self.raw.statvfs(&self.directory))
		{
			Ok(stats) => stats,
			Err(e) if e.kind() == ErrorKind::Unsupported => return Ok(None),
			Err(e) => return Err(e),
		};
		let invalid = || error(STAGE, ErrorKind::InvalidData);
		// ブロック個数をバイトに換算できない応答を拒否する。
		if stats.fragment_size == 0 {
			return Err(invalid());
		}
		let used_blocks = stats
			.blocks
			.checked_sub(stats.blocks_free)
			.ok_or_else(invalid)?;
		let total = stats
			.blocks
			.checked_mul(stats.fragment_size)
			.ok_or_else(invalid)?;
		// 使用済みブロックは検証済みの総ブロック数以下なので、積は総容量以下に収まる。
		Ok(Some((used_blocks * stats.fragment_size, total)))
	}

	//------------------------------------------------------------------------------
	/** 絶対・相対パス path のリンク解決と正規化をサーバーに任せ、開けた場合だけ現在地を更新します。 */
	//------------------------------------------------------------------------------
	pub(super) fn cwd(&mut self, path: &str) -> io::Result<()> {
		// 改行や別種の区切りで表示と操作の対象が異ならないようにする。
		if path.is_empty() || path.contains(['\0', '\r', '\n', '\\']) {
			return Err(error("REALPATH", ErrorKind::InvalidInput));
		}
		// 既定の開始位置はサーバーのログイン先を基準にする。
		let path = if path.starts_with('/') || self.directory == "." {
			path.to_owned()
		} else {
			join(&self.directory, path)
		};
		let result = self
			.transport
			.request("REALPATH", self.raw.realpath(path))?;
		let invalid = || error("REALPATH", ErrorKind::InvalidData);
		let [entry] = result.files.try_into().map_err(|_| invalid())?;
		let directory = entry.filename.into_string().map_err(|_| invalid())?;
		// 相対パスや文字の置換を経たパスで同じ名前の別ファイルを操作しない。
		if !directory.starts_with('/') || directory.contains(['\0', '\r', '\n', '\\']) {
			return Err(invalid());
		}
		let handle = self
			.transport
			.request("OPENDIR", self.raw.opendir(&directory))?
			.handle;
		self.transport.finish("CLOSE", self.raw.close(handle))?;
		self.directory = directory;
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 応答を確認できた handle を閉じ、処理結果 result と解放の失敗をともに返します。 */
	//------------------------------------------------------------------------------
	fn close<T>(&mut self, handle: SftpHandle, result: io::Result<T>) -> io::Result<T> {
		// 転送中断で応答不明の要求に別の操作を重ねない。
		if !self.synchronized() {
			return result.and(Err(error("CLOSE", ErrorKind::ConnectionAborted)));
		}
		// 書き込みの失敗が CLOSE で初めて報告される場合もある。
		match (
			result,
			self.transport.finish("CLOSE", self.raw.close(handle)),
		) {
			(Ok(value), Ok(_)) => Ok(value),
			(Err(e), Ok(_)) | (Ok(_), Err(e)) => Err(e),
			(Err(e), Err(close)) => Err(io::Error::new(e.kind(), format!("{e}  {close}"))),
		}
	}

	//------------------------------------------------------------------------------
	/** 現在地の全項目を返します。中止、読み取り失敗、上限超過なら途中の一覧を破棄します。 */
	//------------------------------------------------------------------------------
	pub(super) fn list(&mut self) -> io::Result<Vec<Entry>> {
		self.read_directory(true)
	}

	//------------------------------------------------------------------------------
	/** 送信先の同名検査用にリンク先の追加照会を省きます。未解決のリンクも競合名として残します。 */
	//------------------------------------------------------------------------------
	pub(super) fn conflicts(&mut self) -> io::Result<Vec<Entry>> {
		self.read_directory(false)
	}

	//------------------------------------------------------------------------------
	/** 表示用の場合だけリンクを解決します。列挙中に失敗した場合もハンドルを閉じます。 */
	//------------------------------------------------------------------------------
	fn read_directory(&mut self, resolve: bool) -> io::Result<Vec<Entry>> {
		let handle = self
			.transport
			.request("OPENDIR", self.raw.opendir(&self.directory))?
			.handle;
		let result = self.entries(&handle, resolve);
		self.close(handle, result)
	}

	//------------------------------------------------------------------------------
	/** 借用した handle からリンクを含む全項目を読み、名前不正、通信異常、中止時は部分結果を破棄します。 */
	//------------------------------------------------------------------------------
	fn entries(&mut self, handle: &SftpHandle, resolve: bool) -> io::Result<Vec<Entry>> {
		let mut entries = Vec::new();
		let mut bytes = 0;
		let mut count = 0;
		let invalid = || error("READDIR", ErrorKind::InvalidData);
		// 各応答に上限と期限を適用し、正規の EOF だけを終端とする。
		loop {
			let page = match self.transport.request("READDIR", self.raw.readdir(handle)) {
				Ok(page) if !page.files.is_empty() => page,
				Ok(_) => return Err(invalid()),
				Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(entries),
				Err(e) => return Err(e),
			};
			// 一応答は SFTP のパケット上限内。省略する項目も受信量に含める。
			for item in page.files {
				count += 1;
				bytes += item.filename.len() + item.longname.len();
				// 不完全な一覧を同名判定に使わせない。
				if count > MAX_ITEMS || bytes > MAX_BYTES {
					return Err(error("READDIR", ErrorKind::FileTooLarge));
				}
				let name = item.filename.into_string().map_err(|_| invalid())?;
				// 親への移動は専用操作から行う。
				if matches!(name.as_str(), "." | "..") {
					continue;
				}
				filename("READDIR", &name).map_err(|_| invalid())?;
				entries.push(self.entry(name, item.attrs, resolve)?);
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 検証済みの単一名 name と READDIR の attrs から、表示属性と操作できる種類を判定します。 リンク先を確認できない項目も競合検出のため一覧に残し、中止・通信異常は呼び出し元へ返します。 */
	//------------------------------------------------------------------------------
	fn entry(&mut self, name: String, attrs: FileAttributes, resolve: bool) -> io::Result<Entry> {
		let link = attrs.is_symlink();
		let revision = attrs.mtime.map(|seconds| seconds.to_string());
		let permissions = attrs.permissions.map(permissions);
		// リンクだけをサーバーで解決し、表示する権限と転送に使うサイズを混同しない。
		let target = if link && resolve {
			let path = join(&self.directory, &name);
			// 循環などを示す汎用の失敗応答も、そのリンクだけを操作対象外にする。
			match self.transport.request("STAT", self.raw.stat(path)) {
				Ok(reply) => reply.attrs,
				Err(e)
					if matches!(
						e.kind(),
						ErrorKind::NotFound
							| ErrorKind::PermissionDenied
							| ErrorKind::Other
							| ErrorKind::Unsupported
					) =>
				{
					FileAttributes::empty()
				}
				Err(e) => return Err(e),
			}
		} else {
			attrs
		};
		let transferable = target.is_regular();
		Ok(Entry {
			name,
			revision,
			dir: target.is_dir(),
			size: target.size.filter(|_| transferable),
			link,
			permissions,
			transferable,
		})
	}

	//------------------------------------------------------------------------------
	/** stage が使う単一名 name の絶対パスを返し、現在地を越える名前は拒否します。 */
	//------------------------------------------------------------------------------
	fn path(&self, stage: &'static str, name: &str) -> io::Result<String> {
		filename(stage, name).map_err(|_| error(stage, ErrorKind::InvalidInput))?;
		Ok(join(&self.directory, name))
	}

	//------------------------------------------------------------------------------
	/** 現在地に単一名 name のフォルダを作成します。発行前の中止や競合時は変更せず、応答途絶時は作成有無が不明なため接続を無効にします。 */
	//------------------------------------------------------------------------------
	pub(super) fn mkdir(&mut self, name: &str) -> io::Result<()> {
		let path = self.path("MKDIR", name)?;
		self.transport.check("MKDIR")?;
		self.transport
			.finish("MKDIR", self.raw.mkdir(path, FileAttributes::empty()))?;
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** ワーカーで通常ファイルかフォルダ name の権限 mode のみを変更します。確認後の同時差し替えは防げず、応答途絶時は接続を無効にします。 */
	//------------------------------------------------------------------------------
	pub(super) fn chmod(&mut self, name: &str, mode: u32) -> io::Result<()> {
		let path = self.path("SETSTAT", name)?;
		// ファイルの種別など、権限外のビットを送信しない。
		if mode > 0o7777 {
			return Err(error("SETSTAT", ErrorKind::InvalidInput));
		}
		let attrs = self
			.transport
			.request("LSTAT", self.raw.lstat(&path))?
			.attrs;
		// リンクをたどる SETSTAT を発行する前に対象の種別を確認する。
		if !attrs.is_regular() && !attrs.is_dir() {
			return Err(error("SETSTAT", ErrorKind::InvalidInput));
		}
		self.transport.check("SETSTAT")?;
		let attrs = FileAttributes {
			permissions: Some(mode),
			..FileAttributes::empty()
		};
		self.transport
			.finish("SETSTAT", self.raw.setstat(path, attrs))?;
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** file を作業名 name へ排他作成し、応答済みバイト数を progress に渡します。中止・失敗時は作業名が残り得ます。 */
	//------------------------------------------------------------------------------
	pub(super) fn upload(
		&mut self,
		name: &str,
		file: &mut File,
		mut progress: impl FnMut(u64),
	) -> io::Result<()> {
		let path = self.path("OPEN", name)?;
		let flags = OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE;
		let handle = self
			.transport
			.request("OPEN", self.raw.open(path, flags, FileAttributes::empty()))?
			.handle;
		let result = (|| {
			let mut block = vec![0; BLOCK as usize];
			let mut offset = 0u64;
			// ローカルの読み取りはランタイムの外で行い、前の応答後に一つだけ書き込む。
			loop {
				self.transport.check("WRITE")?;
				let len = file.read(&mut block)?;
				// 空ファイルでも CLOSE の応答を受け取ってから確定に進む。
				if len == 0 {
					return Ok(());
				}
				let next = offset
					.checked_add(len as u64)
					.ok_or(ErrorKind::FileTooLarge)?;
				// バッファを借用する書き込み要求は、中止確認後に初めて送信する。
				self.transport.request("WRITE", async {
					self.raw.write_nowait(&handle, offset, &block[..len])?.await
				})?;
				offset = next;
				progress(offset);
			}
		})();
		self.close(handle, result)
	}

	//------------------------------------------------------------------------------
	/** 一覧で選択した entry の種類を再確認して通常ファイルを file へ受信し、累積量を progress に渡します。 リンクの有無が変わった場合や通常ファイルと確認できない場合は開きません。 失敗・中止時の作業ファイルの破棄は呼び出し元に任せます。 */
	//------------------------------------------------------------------------------
	pub(super) fn download(
		&mut self,
		entry: &Entry,
		file: &mut File,
		mut progress: impl FnMut(u64),
	) -> io::Result<()> {
		// 移動用のディレクトリや、一覧で解決できなかったリンクは受信しない。
		if !entry.transferable || entry.dir {
			return Err(error("OPEN", ErrorKind::InvalidInput));
		}
		let path = self.path("OPEN", &entry.name)?;
		let attrs = self
			.transport
			.request("LSTAT", self.raw.lstat(&path))?
			.attrs;
		// 選択後に通常ファイルがリンクへ差し替えられても追跡しない。
		if attrs.is_symlink() != entry.link {
			return Err(error("LSTAT", ErrorKind::InvalidInput));
		}
		// リンクを明示的に選んだときだけ、受信直前の宛先の種類と長さを取得する。
		let (stage, attrs) = if entry.link {
			(
				"STAT",
				self.transport.request("STAT", self.raw.stat(&path))?.attrs,
			)
		} else {
			("LSTAT", attrs)
		};
		// 種別不明・特殊ファイルも含め、通常ファイル以外の読み取りを開始しない。
		if !attrs.is_regular() {
			return Err(error(stage, ErrorKind::InvalidInput));
		}
		let handle = self
			.transport
			.request(
				"OPEN",
				self.raw
					.open(path, OpenFlags::READ, FileAttributes::empty()),
			)?
			.handle;
		let result = (|| {
			let mut offset = 0u64;
			// 短い応答も読み続け、明示的な EOF と確認済みの長さで完了を判定する。
			loop {
				let bytes = match self
					.transport
					.request("READ", self.raw.read(&handle, offset, BLOCK))
				{
					Ok(reply) => reply.data,
					Err(e) if e.kind() == ErrorKind::UnexpectedEof => break,
					Err(e) => return Err(e),
				};
				let next = offset
					.checked_add(bytes.len() as u64)
					.ok_or(ErrorKind::FileTooLarge)?;
				// 進展のない応答や要求以上の返答をローカルに書き込まない。
				if bytes.is_empty()
					|| bytes.len() > BLOCK as usize
					|| attrs.size.is_some_and(|size| next > size)
				{
					return Err(error("READ", ErrorKind::InvalidData));
				}
				file.write_all(&bytes)?;
				offset = next;
				progress(offset);
			}
			// 書き込み前の一覧と、直前に取得したサイズの両方を照合する。前者は呼び出し元が担当する。
			if attrs.size.is_some_and(|size| offset != size) {
				return Err(error("READ", ErrorKind::UnexpectedEof));
			}
			Ok(())
		})();
		self.close(handle, result)
	}

	//------------------------------------------------------------------------------
	/** 作業名 from を未使用の宛先 to に上書き禁止で確定し、応答不明時は再送・削除を禁止します。 */
	//------------------------------------------------------------------------------
	pub(super) fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
		let from = self.path("RENAME", from)?;
		let to = self.path("RENAME", to)?;
		// リンク先の有無にかかわらず、リンク自体も競合として扱う。
		match self.transport.request("LSTAT", self.raw.lstat(&to)) {
			Ok(_) => return Err(error("RENAME", ErrorKind::AlreadyExists)),
			Err(e) if e.kind() == ErrorKind::NotFound => {}
			Err(e) => return Err(e),
		}
		self.transport.check("RENAME")?;
		// 既存の宛先があれば拒否する標準 v3 RENAME を使い、POSIX 上書き拡張を使わない。
		self.transport.finish("RENAME", self.raw.rename(from, to))?;
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 呼び出し元が再照合した通常ファイル name を一度削除し、応答がなければ失敗を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn remove(&mut self, name: &str) -> io::Result<()> {
		let path = self.path("REMOVE", name)?;
		self.transport.check("REMOVE")?;
		self.transport.finish("REMOVE", self.raw.remove(path))?;
		Ok(())
	}
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: transport.rs
 * - 概要: 明示的 FTPS の制御・データ接続を Windows の Schannel で保護します。
 * - バージョン: 01.00.00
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

use super::wire::{CONTROL, IDLE, error, wait};
use schannel::{
	cert_context::CertContext,
	schannel_cred::{Direction, Protocol, SchannelCred},
	tls_stream::{Builder, HandshakeError, MidHandshakeTlsStream, TlsStream},
};
use std::{
	io::{self, BufReader, Read, Write},
	net::{Shutdown, SocketAddr, TcpStream},
	sync::atomic::AtomicBool,
	time::Instant,
};

/// 一つの FTP セッション専用です。別のホストや再接続に TLS の状態を引き継ぎません。
pub(super) struct Tls {
	/// Windows のセッション再開に使う資格情報ハンドルを全接続で共有します。
	credentials: SchannelCred,
	/// 制御・データの両方で指定ホストに対して SNI と証明書検証を行います。
	builder: Builder,
	/// 制御接続が確立したときの証明書です。以後は同じ証明書だけを受け付けます。
	certificate: Option<CertContext>,
}

impl Tls {
	//------------------------------------------------------------------------------
	/** TLS 1.2 と 1.3 を許すクライアントを準備します。OS が利用を拒否したら通信を開始しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn new() -> io::Result<Self> {
		let credentials = SchannelCred::builder()
			.enabled_protocols(&[Protocol::Tls12, Protocol::Tls13])
			.acquire(Direction::Outbound)
			.map_err(|e| error("TLS", e.kind()))?;
		Ok(Self {
			credentials,
			builder: Builder::new(),
			certificate: None,
		})
	}


	//------------------------------------------------------------------------------
	/** AUTH TLS 後の control を引き継ぎ host の証明書を検証します。先読みした平文、stop、失敗時は接続を閉じます。 */
	//------------------------------------------------------------------------------
	pub(super) fn upgrade(
		&mut self,
		host: &str,
		control: BufReader<Channel>,
		stop: &AtomicBool,
	) -> io::Result<BufReader<Channel>> {
		// サーバーから TLS 開始前に届いた余分な平文の応答を拒否する。
		if !control.buffer().is_empty() {
			return Err(error("AUTH", io::ErrorKind::InvalidData));
		}
		// 平文の挨拶に続く一度だけ切り替えを許す。
		let Channel::Plain(socket) = control.into_inner() else {
			return Err(error("AUTH", io::ErrorKind::InvalidInput));
		};
		self.builder.domain(host);
		let stream = self.handshake("TLS", socket, stop)?;
		self.certificate = Some(
			stream
				.peer_certificate()
				.map_err(|e| error("TLS", e.kind()))?,
		);
		Ok(BufReader::new(Channel::Protected(Box::new(stream))))
	}

	//------------------------------------------------------------------------------
	/** socket を制御側と同じ条件で保護し、stop、交渉失敗、証明書不一致なら内容を送受信せず閉じます。 */
	//------------------------------------------------------------------------------
	pub(super) fn data(&mut self, socket: TcpStream, stop: &AtomicBool) -> io::Result<Channel> {
		let stream = self.handshake("DATA TLS", socket, stop)?;
		let peer = stream
			.peer_certificate()
			.map_err(|e| error("DATA TLS", e.kind()))?;
		// 同名の別サーバーも受け付けず、制御接続の相手に限定する。
		if self.certificate.as_ref().map(CertContext::to_der) != Some(peer.to_der()) {
			return Err(error("DATA TLS", io::ErrorKind::PermissionDenied));
		}
		Ok(Channel::Protected(Box::new(stream)))
	}

	//------------------------------------------------------------------------------
	/** ワーカーで socket の TLS 交渉を行います。stop・期限超過・検証失敗では stage を添え接続を破棄します。 */
	//------------------------------------------------------------------------------
	fn handshake(
		&mut self,
		stage: &'static str,
		socket: TcpStream,
		stop: &AtomicBool,
	) -> io::Result<TlsStream<Socket>> {
		let mut socket = Some(Socket(socket));
		let mut pending: Option<MidHandshakeTlsStream<Socket>> = None;
		wait(stage, stop, Instant::now() + CONTROL, || {
			// 最初の呼出しだけソケットを渡し、その後は同じ交渉を中断位置から再開する。
			let result = match pending.take() {
				Some(handshake) => handshake.handshake(),
				None => self.builder.connect(
					self.credentials.clone(),
					socket.take().ok_or(io::ErrorKind::NotConnected)?,
				),
			};
			// 読み書き待ちだけを再試行し、証明書検証を含む失敗からの再接続は行わない。
			match result {
				Ok(stream) => Ok(stream),
				Err(HandshakeError::Interrupted(handshake)) => {
					pending = Some(handshake);
					Err(io::ErrorKind::WouldBlock.into())
				}
				Err(HandshakeError::Failure(e)) => Err(e),
			}
		})
	}
}

/// FTP の一つの制御接続またはデータ接続です。所有者の破棄時にソケットを閉じます。
pub(super) enum Channel {
	/// FTP または AUTH TLS までの平文接続です。
	Plain(TcpStream),
	/// 証明書とホスト名の検証が済んだ FTPS 接続です。
	Protected(Box<TlsStream<Socket>>),
}

impl Channel {
	//------------------------------------------------------------------------------
	/** 受動接続を制御接続と同じ IP アドレスに制限するため、実際の接続先を取得します。 */
	//------------------------------------------------------------------------------
	pub(super) fn peer_addr(&self) -> io::Result<SocketAddr> {
		// 暗号化の有無にかかわらず OS の接続状態を使う。
		let socket = match self {
			Self::Plain(socket) => socket,
			Self::Protected(stream) => &stream.get_ref().0,
		};
		socket.peer_addr().map_err(|e| error("CONNECT", e.kind()))
	}

	//------------------------------------------------------------------------------
	/** 送信済みの接続を閉じます。stop や終了通知の失敗時は転送の確定へ進みません。 */
	//------------------------------------------------------------------------------
	pub(super) fn finish_upload(self, stop: &AtomicBool) -> io::Result<()> {
		let end = Instant::now() + IDLE;
		// 平文では TCP の送信終了だけを通知すればよい。
		let mut stream = match self {
			Self::Plain(socket) => {
				return wait("STOR", stop, end, || socket.shutdown(Shutdown::Write));
			}
			Self::Protected(stream) => stream,
		};
		wait("STOR", stop, end, || stream.shutdown())?;
		let socket = &mut stream.get_mut().0;
		wait("STOR", stop, end, || socket.shutdown(Shutdown::Write))?;
		// TLS 1.3 のチケット等が未読のまま閉じると Windows が接続をリセットする場合がある。
		let mut buffer = [0; 4096];
		// TLS 終了後の暗号文は解釈せず、固定期限内に相手の TCP 終了まで読み捨てる。成否は制御側で確認する。
		while wait("STOR", stop, end, || socket.read(&mut buffer))? != 0 {}
		Ok(())
	}
}

impl Read for Channel {
	//------------------------------------------------------------------------------
	/** Read の契約に従い buf に読み取ります。暗号化した受信は TLS 終了通知に応答してから完了します。 */
	//------------------------------------------------------------------------------
	fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		// 平文のまま読めるのは保護前のソケットだけとする。
		match self {
			Self::Plain(socket) => socket.read(buf),
			Self::Protected(stream) => {
				let count = stream.read(buf)?;
				// サーバーが正常終了を待っている場合にも制御接続の完了応答を受け取れるようにする。
				if count == 0 && !buf.is_empty() {
					stream.shutdown()?;
				}
				Ok(count)
			}
		}
	}
}

impl Write for Channel {
	//------------------------------------------------------------------------------
	/** Write の契約に従い buf の送信済みバイト数を返します。保護した接続では必ず暗号化します。 */
	//------------------------------------------------------------------------------
	fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
		// 接続時に確定した方式でだけ送る。
		match self {
			Self::Plain(socket) => socket.write(buf),
			Self::Protected(stream) => stream.write(buf),
		}
	}

	//------------------------------------------------------------------------------
	/** Write の契約に従い、未送信部分を書き出して失敗を伝えます。 */
	//------------------------------------------------------------------------------
	fn flush(&mut self) -> io::Result<()> {
		// TLS で保持する暗号文の送信も対象にする。
		match self {
			Self::Plain(socket) => socket.flush(),
			Self::Protected(stream) => stream.flush(),
		}
	}
}

/// TLS 下の TCP 接続です。切断による途中の EOF を正常な TLS 終了と区別します。
pub(super) struct Socket(TcpStream);

impl Read for Socket {
	//------------------------------------------------------------------------------
	/** buf に暗号文を受信し、close_notify を復号する前の TCP 切断では UnexpectedEof を返します。 */
	//------------------------------------------------------------------------------
	fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		let count = self.0.read(buf)?;
		// Schannel のラッパーが TCP の EOF を一覧やファイルの末尾として返すことを防ぐ。
		if count == 0 && !buf.is_empty() {
			return Err(io::ErrorKind::UnexpectedEof.into());
		}
		Ok(count)
	}
}

impl Write for Socket {
	//------------------------------------------------------------------------------
	/** Write の契約に従い暗号文 buf を送信します。 */
	//------------------------------------------------------------------------------
	fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
		self.0.write(buf)
	}

	//------------------------------------------------------------------------------
	/** Write の契約に従い下位ソケットへの書込みを完了します。 */
	//------------------------------------------------------------------------------
	fn flush(&mut self) -> io::Result<()> {
		self.0.flush()
	}
}

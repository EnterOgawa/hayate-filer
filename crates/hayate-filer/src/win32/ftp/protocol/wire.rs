//------------------------------------------------------------------------------
/*!
 * - ファイル: wire.rs
 * - 概要: FTP の接続、期限付きの入出力と制御応答を扱います。
 * - バージョン: 01.02.00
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
	io::{self, BufRead, BufReader, Read, Write},
	net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs},
	sync::{
		atomic::{AtomicBool, Ordering},
		mpsc,
	},
	thread,
	time::{Duration, Instant},
};

/// 名前解決を含む接続と一つの制御応答に許す待ち時間です。
pub(super) const CONTROL: Duration = Duration::from_secs(15);
/// 転送中はデータのやり取りがない時間だけ制限します。
pub(super) const IDLE: Duration = Duration::from_secs(30);
/// 制御応答全体または一覧一行の上限です。改行も含みます。
const LINE_LIMIT: usize = 64 << 10;

/// 解析用の制御応答です。エラーにはサーバーの本文を含めません。
pub(super) struct Reply {
	/// FTP 応答の三桁の番号です。
	pub code: u16,
	/// 引用されたパスや受動ポートの解析に使います。
	pub line: Vec<u8>,
	/// SITE 成功時の終了行を除く複数行です。ほかの応答では空です。
	pub details: Vec<u8>,
}

//------------------------------------------------------------------------------
/** 通信段階 stage と失敗種別 kind だけを通知し、コマンドの引数や受信本文を含めません。 */
//------------------------------------------------------------------------------
pub(super) fn error(stage: &'static str, kind: io::ErrorKind) -> io::Error {
	io::Error::new(kind, format!("FTP {stage} ({kind})"))
}

//------------------------------------------------------------------------------
/** stage に対する不正な応答を番号 code と共に返します。認証失敗は権限エラーに分類します。 */
//------------------------------------------------------------------------------
pub(super) fn rejected(stage: &'static str, code: u16) -> io::Error {
	// アカウントやファイル名を含むことのある説明文は破棄する。
	let kind = match code {
		530 | 532 | 550 | 553 => io::ErrorKind::PermissionDenied,
		421 | 426 => io::ErrorKind::ConnectionAborted,
		_ => io::ErrorKind::InvalidData,
	};
	io::Error::new(kind, format!("FTP {stage} ({code})"))
}

//------------------------------------------------------------------------------
/** stop による中止を優先し、期限 end までの残り時間か stage の失敗を返します。 */
//------------------------------------------------------------------------------
fn remaining(stage: &'static str, stop: &AtomicBool, end: Instant) -> io::Result<Duration> {
	// 応答待ちや接続先の切替の途中でも中止を受け付ける。
	if stop.load(Ordering::Relaxed) {
		return Err(error(stage, io::ErrorKind::Interrupted));
	}
	end.checked_duration_since(Instant::now())
		.filter(|duration| !duration.is_zero())
		.ok_or_else(|| error(stage, io::ErrorKind::TimedOut))
}

//------------------------------------------------------------------------------
/**
 * ワーカーで host と port を期限 end 内に解決し、候補のいずれかと接続します。
 * stop や名前解決の遅延で失敗した場合、残った照会は接続や認証を実行しません。
 */
//------------------------------------------------------------------------------
pub(super) fn connect(
	host: &str,
	port: u16,
	stop: &AtomicBool,
	end: Instant,
) -> io::Result<TcpStream> {
	let stage = "CONNECT";
	remaining(stage, stop, end)?;
	// 数値アドレスは DNS も追加のスレッドも使わない。
	if let Ok(ip) = host.parse::<IpAddr>() {
		return socket(SocketAddr::new(ip, port), stop, end);
	}
	let name = host.to_owned();
	let (tx, rx) = mpsc::sync_channel(1);
	thread::Builder::new()
		.name("hayate-ftp-dns".into())
		.spawn(move || {
			let resolved = (name.as_str(), port).to_socket_addrs();
			let _ = tx.send(resolved);
		})
		.map_err(|e| error(stage, e.kind()))?;
	// OS の名前解決が遅延しても、期限と中止要求を確認しながら一件の結果だけを受け取る。
	let addresses = loop {
		let wait = remaining(stage, stop, end)?.min(Duration::from_millis(100));
		// 名前解決エラーからホスト文字列を表示用のエラーへ持ち込まない。
		match rx.recv_timeout(wait) {
			Ok(result) => break result.map_err(|e| error(stage, e.kind()))?,
			Err(mpsc::RecvTimeoutError::Timeout) => continue,
			Err(mpsc::RecvTimeoutError::Disconnected) => {
				return Err(error(stage, io::ErrorKind::BrokenPipe));
			}
		}
	};
	let mut last = error(stage, io::ErrorKind::AddrNotAvailable);
	// 認証を始める前に限り、同じホストが返したほかのアドレスを試す。
	for address in addresses {
		remaining(stage, stop, end)?;
		// 一候補の失敗だけで別のアドレス種別への接続を諦めない。
		match socket(address, stop, end) {
			Ok(stream) => return Ok(stream),
			Err(e) => last = e,
		}
	}
	Err(last)
}

//------------------------------------------------------------------------------
/** address に一度だけ接続します。stop、期限 end、設定失敗時はいずれもソケットを返しません。 */
//------------------------------------------------------------------------------
pub(super) fn socket(
	address: SocketAddr,
	stop: &AtomicBool,
	end: Instant,
) -> io::Result<TcpStream> {
	let timeout = remaining("CONNECT", stop, end)?.min(Duration::from_secs(5));
	let stream = TcpStream::connect_timeout(&address, timeout);
	remaining("CONNECT", stop, end)?;
	let stream = stream.map_err(|e| error("CONNECT", e.kind()))?;
	stream
		.set_nonblocking(true)
		.map_err(|e| error("CONNECT", e.kind()))?;
	Ok(stream)
}

//------------------------------------------------------------------------------
/**
 * 非ブロッキング入出力 op が処理可能になるまでワーカーで待ち、結果を一回だけ返します。
 * 期限 end と stop を確認し、失敗時は stage とエラー種別または OS エラー番号だけを残します。
 */
//------------------------------------------------------------------------------
pub(super) fn wait<T>(
	stage: &'static str,
	stop: &AtomicBool,
	end: Instant,
	mut op: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
	let mut pause = Duration::from_millis(1);
	// 読み書きがまだ可能でないときだけ短時間待ち、操作の成功か失敗で抜ける。
	loop {
		let time = remaining(stage, stop, end)?;
		// 進捗を返した操作は再実行せず、処理可能になる前の割り込みだけを再試行する。
		match op() {
			Ok(value) => return Ok(value),
			Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
			Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
				thread::sleep(time.min(pause));
				pause = (pause * 2).min(Duration::from_millis(16));
			}
			Err(e) => {
				// Schannel の証明書エラーなどは種別だけでは区別できないため番号も伝える。
				if let Some(code) = e.raw_os_error() {
					return Err(io::Error::new(
						e.kind(),
						format!("FTP {stage} (0x{code:08X})"),
					));
				}
				return Err(error(stage, e.kind()));
			}
		}
	}
}

//------------------------------------------------------------------------------
/** out へ bytes の未送信分を順番に書きます。stop や timeout 時は stage の失敗を返し、途中から再送しません。 */
//------------------------------------------------------------------------------
pub(super) fn write(
	out: &mut impl Write,
	mut bytes: &[u8],
	stage: &'static str,
	stop: &AtomicBool,
	timeout: Duration,
) -> io::Result<()> {
	// 短い書き込みでも末尾まで進め、無進捗のときは失敗として打ち切る。
	while !bytes.is_empty() {
		let count = wait(stage, stop, Instant::now() + timeout, || out.write(bytes))?;
		// 残りのある状態でのゼロ書き込みは再試行しない。
		if count == 0 {
			return Err(error(stage, io::ErrorKind::WriteZero));
		}
		bytes = &bytes[count..];
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * reader から一行を上限付きで line に読み、改行込みのバイト数を返します。末尾は 0 です。
 * stop、期限 end、過長な行では stage の失敗を返し、不完全な行を使用しません。
 */
//------------------------------------------------------------------------------
pub(super) fn line(
	reader: &mut BufReader<impl Read>,
	line: &mut Vec<u8>,
	stage: &'static str,
	stop: &AtomicBool,
	end: Instant,
) -> io::Result<usize> {
	line.clear();
	wait(stage, stop, end, || {
		// 途中で WouldBlock になった場合も既読の長さを引き継ぎ、上限超過の検出用に一バイト多く読む。
		let left = LINE_LIMIT + 1 - line.len();
		reader.by_ref().take(left as u64).read_until(b'\n', line)
	})?;
	let count = line.len();
	// 制御応答と一覧の切断を正常な末尾と誤認しない。
	if count > LINE_LIMIT || (count > 0 && !line.ends_with(b"\n")) {
		return Err(error(stage, io::ErrorKind::InvalidData));
	}
	// 文字列の先頭や末尾にあるファイル名の空白を保持する。
	if line.last() == Some(&b'\n') {
		line.pop();
		// CRLF と LF の両方を扱い、それぞれの改行だけを取り除く。
		if line.last() == Some(&b'\r') {
			line.pop();
		}
	}
	Ok(count)
}

//------------------------------------------------------------------------------
/**
 * reader の複数行応答を同一番号の終了行まで消費し、SITE の成功時だけ途中の行も返します。
 * stop、期限、形式不正は stage の失敗とし、受信途中の値を返しません。
 */
//------------------------------------------------------------------------------
pub(super) fn reply(
	reader: &mut BufReader<impl Read>,
	stage: &'static str,
	stop: &AtomicBool,
) -> io::Result<Reply> {
	let end = Instant::now() + CONTROL;
	let mut body = Vec::new();
	let mut details = Vec::new();
	let mut size = line(reader, &mut body, stage, stop, end)?;
	// 先頭行の三桁と区切り記号だけを信用し、末尾の文章は解釈しない。
	let [a @ b'1'..=b'5', b @ b'0'..=b'9', c @ b'0'..=b'9', ..] = body.as_slice() else {
		return Err(error(stage, io::ErrorKind::InvalidData));
	};
	let prefix = [*a, *b, *c, b' '];
	let code = u16::from(a - b'0') * 100 + u16::from(b - b'0') * 10 + u16::from(c - b'0');
	// ハイフンに続く説明行と次の命令への応答を区別する。
	match body.get(3) {
		Some(b'-') => {
			// 複数行全体にも上限を適用し、無限に説明が続く応答は打ち切る。
			while !body.starts_with(&prefix) {
				// 容量の照会時だけ、応答全体の上限内で各行の区切りを残す。
				if stage == "SITE" && code == 200 {
					details.extend_from_slice(&body);
					details.push(b'\n');
				}
				let n = line(reader, &mut body, stage, stop, end)?;
				size += n;
				// 終端の応答番号が得られない場合は次のコマンドを許可しない。
				if n == 0 || size > LINE_LIMIT {
					return Err(error(stage, io::ErrorKind::InvalidData));
				}
			}
		}
		Some(b' ') | None => {}
		_ => return Err(error(stage, io::ErrorKind::InvalidData)),
	}
	Ok(Reply {
		code,
		line: body,
		details,
	})
}

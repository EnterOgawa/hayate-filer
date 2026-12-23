//------------------------------------------------------------------------------
/*!
 * - ファイル: protocol.rs
 * - 概要: FTP または明示的 FTPS で一覧取得と受動モードのバイナリ転送を行います。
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

mod listing;
pub(super) use listing::{MAX_BYTES, MAX_ITEMS};
mod transport;
mod wire;

use std::{
	fs::File,
	io::{self, BufReader, Read, Write},
	net::TcpStream,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
	time::Instant,
};
use transport::{Channel, Tls};
use wire::{CONTROL, IDLE, Reply, error, rejected};

/// リモートの現在のディレクトリに属する項目です。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Entry {
	/// UTF-8 で受信した単一の名前です。
	pub name: String,
	/// ディレクトリの場合だけ真です。
	pub dir: bool,
	/// 名前そのものがシンボリックリンクの場合は真です。
	pub link: bool,
	/// リンク先ではなく一覧に含まれる項目自身の権限です。
	pub permissions: Option<String>,
	/// 通常ファイルまたは通常ファイルを指すことを確認できたリンクです。
	pub transferable: bool,
	/// 確認できたファイルのバイト数です。ディレクトリやサイズ不明時は None です。
	pub size: Option<u64>,
	/// 再照合に使う識別子や作成・更新日時です。通知がない場合は None です。
	pub revision: Option<String>,
}

//------------------------------------------------------------------------------
/** 種別文字と UNIX モードの下位 12 ビットから特殊権限を含めて表示文字列を作ります。 */
//------------------------------------------------------------------------------
pub(super) fn unix_mode(kind: char, mode: u32) -> String {
	let mut text = String::with_capacity(10);
	text.push(kind);
	// 所有者、グループ、その他の順に実行権と特殊ビットの組合せを表示する。
	for (shift, flag, special) in [(6, 0o4000, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')] {
		let bits = mode >> shift;
		// 各区分の先頭を読み取り権限の有無に合わせる。
		text.push(if bits & 4 != 0 { 'r' } else { '-' });
		// 書き込み権限がない場合も列位置を保つ。
		text.push(if bits & 2 != 0 { 'w' } else { '-' });
		text.push(match (mode & flag != 0, bits & 1 != 0) {
			(true, true) => special,
			(true, false) => special.to_ascii_uppercase(),
			(false, true) => 'x',
			(false, false) => '-',
		});
	}
	text
}

/// TLS 開始前にサーバーが明示的に返した未対応の応答番号です。
#[derive(Debug)]
pub(super) struct TlsUnavailable(u16);

impl std::fmt::Display for TlsUnavailable {
	//------------------------------------------------------------------------------
	/** 応答の本文や入力値は含めず、段階と番号だけを表示します。 */
	//------------------------------------------------------------------------------
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "FTP AUTH ({})", self.0)
	}
}
impl std::error::Error for TlsUnavailable {}

/// 一つのワーカーが操作する FTP または FTPS セッションです。パスワードはログイン後に保持しません。
pub(super) struct Client {
	/// 先読みした制御応答も次の読み取りまで保持します。
	control: BufReader<Channel>,
	/// FTPS の制御接続と全データ接続で共有する設定です。平文の FTP だけが None です。
	tls: Option<Tls>,
	/// UI から受け取る中止要求です。
	stop: Arc<AtomicBool>,
	/// 現在の制御接続で EPSV を試すかどうかです。
	epsv: bool,
	/// 現在の制御接続で MLSD を試すかどうかです。
	mlsd: bool,
	/// 現在の制御接続で SITE QUOTA を試すかどうかです。
	site_quota: bool,
	/// 新しい独立した命令を送っても前の応答と混同しない状態です。
	ready: bool,
}

//------------------------------------------------------------------------------
/** stage の引数 value にコマンドを追加できる改行や終端があれば送信前に拒否します。 */
//------------------------------------------------------------------------------
fn argument(stage: &'static str, value: &str) -> io::Result<()> {
	// 空のパスワードだけは空文字でも送れるようにする。
	if value.contains(['\0', '\r', '\n']) || (value.is_empty() && stage != "PASS") {
		return Err(error(stage, io::ErrorKind::InvalidInput));
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** ファイル操作でパスをたどらないよう、単一の通常の名前だけを受け付けます。 */
//------------------------------------------------------------------------------
pub(super) fn filename(stage: &'static str, name: &str) -> io::Result<()> {
	argument(stage, name)?;
	// 親・現在ディレクトリや別のパスを作業名として操作しない。
	if matches!(name, "." | "..") || name.contains(['/', '\\']) {
		return Err(error(stage, io::ErrorKind::InvalidInput));
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** reply のうち丸括弧内の受動ポートだけを使用します。形式不正やゼロポートなら失敗します。 */
//------------------------------------------------------------------------------
fn passive_port(reply: &Reply) -> Option<u16> {
	let body = reply.line.splitn(2, |&c| c == b'(').nth(1)?;
	let end = body.iter().position(|&c| c == b')')?;
	let value = std::str::from_utf8(&body[..end]).ok()?;
	// EPSV の区切りは先頭三文字と最後の一文字で同じものを使う。
	let port = if reply.code == 229 {
		// ポート番号を囲む四つの区切りが欠けた応答を拒否する。
		let [a, b, c, digits @ .., d] = value.as_bytes() else {
			return None;
		};
		// 区切りの不一致や符号付き表記を受け付けない。
		if !a.is_ascii_graphic()
			|| a != b
			|| a != c
			|| a != d
			|| !digits.iter().all(u8::is_ascii_digit)
		{
			return None;
		}
		std::str::from_utf8(digits).ok()?.parse().ok()?
	} else {
		let mut fields = value.split(',');
		let mut octets = [0u8; 6];
		// PASV に含まれる四つのアドレス値は形式だけ確認し、接続先として使用しない。
		for octet in &mut octets {
			let field = fields.next()?.trim_ascii();
			// 符号と小数点を含む通知を受け入れない。
			if !field.bytes().all(|b| b.is_ascii_digit()) {
				return None;
			}
			*octet = field.parse().ok()?;
		}
		// 末尾の余分な数値を無視して別のポートへつなぐことを防ぐ。
		if fields.next().is_some() {
			return None;
		}
		u16::from_be_bytes([octets[4], octets[5]])
	};
	(port != 0).then_some(port)
}

//------------------------------------------------------------------------------
/** PWD 応答 line の二重引用符内を取り出します。重ねた引用符は一文字へ戻し、不完全なパスは返しません。 */
//------------------------------------------------------------------------------
fn directory(line: &[u8]) -> Option<String> {
	let bytes = line.strip_prefix(b"257 \"")?;
	let mut bytes = bytes.iter().copied().peekable();
	let mut path = Vec::new();
	// 引用符の外側のサーバー説明文は表示しない。
	while let Some(c) = bytes.next() {
		// 区切り以外は UTF-8 の一部としてそのまま蓄積する。
		if c != b'"' {
			path.push(c);
		// 引用符の二重化はパスの終端とせず一文字に戻す。
		} else if bytes.next_if_eq(&b'"').is_some() {
			path.push(b'"');
		} else {
			let path = String::from_utf8(path).ok()?;
			argument("PWD", &path).ok()?;
			return Some(path);
		}
	}
	None
}

//------------------------------------------------------------------------------
/**
 * ProFTPD の SITE QUOTA 応答 details からユーザー単位の使用量と上限をバイト数で返します。
 * 接続ごとの制限、共有枠、転送量やファイル数の制限、無制限、不明な書式には None を返します。
 */
//------------------------------------------------------------------------------
fn user_quota(details: &[u8]) -> Option<(u64, u64)> {
	let text = std::str::from_utf8(details).ok()?;
	// 中間行にも応答番号を付ける構成に対応し、同じ項目が複数回現れたら採用しない。
	let field = |label: &str| {
		let mut values = text.lines().filter_map(|line| {
			let line = line.strip_prefix("200-").unwrap_or(line).trim_ascii();
			let (key, value) = line.split_once(':')?;
			(key == label).then(|| value.trim_ascii())
		});
		let value = values.next()?;
		values.next().is_none().then_some(value)
	};
	// ユーザーごとに接続をまたいで集計された値だけが表示対象。
	if field("Quota Type")? != "User" || field("Per Session")? != "False" {
		return None;
	}
	let (used, limit) = field("Uploaded bytes")?.split_once('/')?;
	// バイト表示の末尾に付く .00 だけを除き、浮動小数点への変換による丸めを避ける。
	let bytes = |value: &str| {
		let digits = value.strip_suffix(".00").unwrap_or(value);
		// 符号や単位が混ざった値から一部だけを取り出さない。
		if !digits.bytes().all(|b| b.is_ascii_digit()) {
			return None;
		}
		digits.parse::<u64>().ok()
	};
	let limit = bytes(limit)?;
	(limit != 0).then_some((bytes(used)?, limit))
}

//------------------------------------------------------------------------------
/** stage の転送で input を末尾まで output へ移し、書込み済みの累積量を progress に通知します。stop や失敗時は再送しません。 */
//------------------------------------------------------------------------------
fn copy(
	input: &mut impl Read,
	output: &mut impl Write,
	stage: &'static str,
	stop: &AtomicBool,
	mut progress: impl FnMut(u64),
) -> io::Result<()> {
	let mut block = vec![0; 128 << 10];
	let mut total = 0u64;
	// ファイル長によらず同じバッファを使い、読み取りのたびに期限と中止を確認する。
	loop {
		let count = wire::wait(stage, stop, Instant::now() + IDLE, || {
			input.read(&mut block)
		})?;
		// ゼロ長の文書を含め、通常の末尾の後でのみ制御応答を確認できる。
		if count == 0 {
			return Ok(());
		}
		wire::write(output, &block[..count], stage, stop, IDLE)?;
		total = total
			.checked_add(count as u64)
			.ok_or_else(|| error(stage, io::ErrorKind::InvalidData))?;
		progress(total);
	}
}

impl Client {
	//------------------------------------------------------------------------------
	/** ワーカーが改名と復旧を一単位で行う間だけ切り替える中止要求の参照先を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn stop_mut(&mut self) -> &mut Arc<AtomicBool> {
		&mut self.stop
	}

	//------------------------------------------------------------------------------
	/** ワーカーで host と port に user と password で接続します。secure なら TLS を必須とし stop・失敗時は切断します。 */
	//------------------------------------------------------------------------------
	pub(super) fn connect(
		host: &str,
		port: u16,
		user: &str,
		password: &str,
		secure: bool,
		stop: Arc<AtomicBool>,
	) -> io::Result<Self> {
		let tls = secure.then(Tls::new).transpose()?;
		Self::login(host, port, user, password, tls, stop)
	}

	//------------------------------------------------------------------------------
	/** host と port の挨拶と指定の tls を確認後、user と password で認証します。stop・失敗時に平文で再試行しません。 */
	//------------------------------------------------------------------------------
	fn login(
		host: &str,
		port: u16,
		user: &str,
		password: &str,
		tls: Option<Tls>,
		stop: Arc<AtomicBool>,
	) -> io::Result<Self> {
		argument("CONNECT", host)?;
		argument("USER", user)?;
		argument("PASS", password)?;
		let host = host
			.strip_prefix('[')
			.and_then(|v| v.strip_suffix(']'))
			.unwrap_or(host);
		// 予約ポートや誤って入力した URL は名前解決前に拒否する。
		if port == 0 || host.is_empty() || host.contains(['/', '\\', '@', '[', ']']) {
			return Err(error("CONNECT", io::ErrorKind::InvalidInput));
		}
		let stream = wire::connect(host, port, &stop, Instant::now() + CONTROL)?;
		let mut session = Self {
			control: BufReader::new(Channel::Plain(stream)),
			tls: None,
			stop,
			epsv: true,
			mlsd: true,
			site_quota: true,
			ready: true,
		};
		let mut greeting = wire::reply(&mut session.control, "CONNECT", &session.stop)?;
		// サービス準備中の通知に続く実際の挨拶を待つ。
		if greeting.code == 120 {
			greeting = wire::reply(&mut session.control, "CONNECT", &session.stop)?;
		}
		// ログイン可能なサーバーにだけユーザー名を送る。
		if greeting.code != 220 {
			return Err(rejected("CONNECT", greeting.code));
		}
		// AUTH を受理した後に平文で先読みした追加の応答は暗号化後の応答に混ぜない。
		if let Some(mut tls) = tls {
			match session.command("AUTH", Some("TLS"))?.code {
				234 => {}
				code @ (500 | 502 | 504) => {
					return Err(io::Error::new(
						io::ErrorKind::Unsupported,
						TlsUnavailable(code),
					));
				}
				code => return Err(rejected("AUTH", code)),
			}
			session.control = tls.upgrade(host, session.control, &session.stop)?;
			session.tls = Some(tls);
		}
		// パスワードを要求されたときだけ送信する。
		match session.command("USER", Some(user))?.code {
			230 => {}
			331 => session.expect("PASS", password, 230)?,
			code => return Err(rejected("USER", code)),
		}
		// 認証後にだけ PBSZ を許すサーバーにも対応し、保護を拒否されたら一覧取得にも進まない。
		if session.tls.is_some() {
			session.expect("PBSZ", "0", 200)?;
			session.expect("PROT", "P", 200)?;
		}
		let utf8 = session.command("OPTS", Some("UTF8 ON"))?.code;
		// UTF-8 が既定で、OPTS コマンド自体を持たないサーバーも扱う。
		if !matches!(utf8, 200..=299 | 500 | 501 | 502 | 504) {
			return Err(rejected("OPTS", utf8));
		}
		session.expect("TYPE", "I", 200)?;
		Ok(session)
	}

	//------------------------------------------------------------------------------
	/** 直前の命令の最終応答を確認し、独立した操作を送信できる場合だけ真を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn synchronized(&self) -> bool {
		self.ready
	}

	//------------------------------------------------------------------------------
	/** verb と引数 arg を一命令として送り、応答を返します。途中で失敗した接続では独立した命令を禁止します。 */
	//------------------------------------------------------------------------------
	fn command(&mut self, verb: &'static str, arg: Option<&str>) -> io::Result<Reply> {
		// 継続応答を待つ二つのコマンド以外は、応答の同期が取れていなければ送らない。
		if !self.ready && !matches!(verb, "PASS" | "RNTO") {
			return Err(error(verb, io::ErrorKind::NotConnected));
		}
		// 命令を書き込む前に中止された場合は、既存の応答状態を維持する。
		if self.stop.load(Ordering::Relaxed) {
			return Err(error(verb, io::ErrorKind::Interrupted));
		}
		let mut command = Vec::with_capacity(verb.len() + arg.map_or(0, str::len) + 3);
		command.extend_from_slice(verb.as_bytes());
		// 引数を持たないコマンドには末尾の区切り空白を付けない。
		if let Some(value) = arg {
			argument(verb, value)?;
			command.push(b' ');
			command.extend_from_slice(value.as_bytes());
		}
		command.extend_from_slice(b"\r\n");
		self.ready = false;
		let sent = wire::write(self.control.get_mut(), &command, verb, &self.stop, CONTROL);
		command.fill(0);
		sent?;
		let reply = wire::reply(&mut self.control, verb, &self.stop)?;
		self.ready =
			matches!(reply.code, 200..=299 | 400..=599) && !matches!(reply.code, 421 | 426);
		Ok(reply)
	}

	//------------------------------------------------------------------------------
	/** verb と引数 arg に対し expected を確認し、想定外の応答では段階と番号だけを返します。 */
	//------------------------------------------------------------------------------
	fn expect(&mut self, verb: &'static str, arg: &str, expected: u16) -> io::Result<()> {
		let code = self.command(verb, Some(arg))?.code;
		// 成功応答を確認できるまでは操作を確定しない。
		if code != expected {
			return Err(rejected(verb, code));
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 現在のリモートディレクトリを UTF-8 で返します。応答が不正なら説明文を返しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn pwd(&mut self) -> io::Result<String> {
		let reply = self.command("PWD", None)?;
		directory(&reply.line).ok_or_else(|| rejected("PWD", reply.code))
	}

	//------------------------------------------------------------------------------
	/** リモートの path に移動します。失敗時は呼び出し側の表示パスを確定しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn cwd(&mut self, path: &str) -> io::Result<()> {
		self.expect("CWD", path, 250)
	}

	//------------------------------------------------------------------------------
	/** 現在地に単一名 name のフォルダを作成します。応答を確認できなければ再試行せず作成結果は未確定です。 */
	//------------------------------------------------------------------------------
	pub(super) fn mkdir(&mut self, name: &str) -> io::Result<()> {
		filename("MKD", name)?;
		self.expect("MKD", name, 257)
	}

	//------------------------------------------------------------------------------
	/** 現在地の単一名 name に特殊ビットを含む mode を設定します。応答を失った場合は結果未確定のまま再送しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn chmod(&mut self, name: &str, mode: u32) -> io::Result<()> {
		const STAGE: &str = "SITE CHMOD";
		filename(STAGE, name)?;
		// ファイル種別等の上位ビットを黙って切り捨てて別の権限を設定しない。
		if mode > 0o7777 {
			return Err(error(STAGE, io::ErrorKind::InvalidInput));
		}
		self.expect(STAGE, &format!("{mode:03o} {name}"), 200)
	}

	//------------------------------------------------------------------------------
	/** ユーザーの使用量と上限をバイト数で返します。非対応や不明なら None、中止や通信失敗ならエラーです。 */
	//------------------------------------------------------------------------------
	pub(super) fn quota(&mut self) -> io::Result<Option<(u64, u64)>> {
		// 非対応が確定した接続の一覧更新では照会を省く。同期を失った接続は通常どおり拒否する。
		if !self.site_quota && self.ready {
			return Ok(None);
		}
		let reply = self.command("SITE", Some("QUOTA"))?;
		// 拒否と未対応は容量不明として扱い、応答待ちや切断は通常の通信エラーとして扱う。
		match reply.code {
			200 => Ok(user_quota(&reply.details)),
			202 | 500..=502 | 504 => {
				self.site_quota = false;
				Ok(None)
			}
			_ if self.ready => Ok(None),
			code => Err(rejected("SITE", code)),
		}
	}

	//------------------------------------------------------------------------------
	/** 制御接続と同じ相手へ受動データ接続を開きます。未対応の IPv4 サーバーだけ PASV を試します。 */
	//------------------------------------------------------------------------------
	fn passive(&mut self) -> io::Result<TcpStream> {
		let mut address = self.control.get_ref().peer_addr()?;
		let mut reply = None;
		// 一度明示的に未対応と分かった拡張コマンドは同じ接続内では再試行しない。
		if self.epsv {
			let extended = self.command("EPSV", None)?;
			// 拡張形式を拒否した場合だけ従来形式へ切り替える。
			match extended.code {
				229 => reply = Some(extended),
				500 | 501 | 502 | 504 | 522 if address.is_ipv4() => self.epsv = false,
				code => return Err(rejected("EPSV", code)),
			}
		}
		// EPSV が無効になっている場合に限って PASV で受動ポートを取得する。
		let (stage, response) = match reply {
			Some(reply) => ("EPSV", reply),
			None => {
				let reply = self.command("PASV", None)?;
				// 受動ポートの通知以外の返答から接続先を抽出しない。
				if reply.code != 227 {
					return Err(rejected("PASV", reply.code));
				}
				("PASV", reply)
			}
		};
		address.set_port(passive_port(&response).ok_or_else(|| rejected(stage, response.code))?);
		wire::socket(address, &self.stop, Instant::now() + CONTROL)
	}

	//------------------------------------------------------------------------------
	/** stage と name の予備応答後に制御側と同じ保護で接続します。MLSD 未対応だけは None、TLS 失敗時は同期を解除します。 */
	//------------------------------------------------------------------------------
	fn begin(&mut self, stage: &'static str, name: Option<&str>) -> io::Result<Option<Channel>> {
		let data = self.passive()?;
		let code = self.command(stage, name)?.code;
		// 予備応答と正式な未対応応答だけを区別し、権限不足などを別の命令で再試行しない。
		match code {
			125 | 150 => {
				// 平文へ戻す要求は送らず、FTPS の一覧・送信・受信をすべて同じ設定で保護する。
				let channel = match &mut self.tls {
					Some(tls) => tls.data(data, &self.stop)?,
					None => Channel::Plain(data),
				};
				Ok(Some(channel))
			}
			500 | 501 | 502 | 504 if stage == "MLSD" => Ok(None),
			_ => Err(rejected(stage, code)),
		}
	}

	//------------------------------------------------------------------------------
	/** データ接続を閉じた後に stage の完了を確認します。異常終了では後続応答があり得るため同期済みに戻しません。 */
	//------------------------------------------------------------------------------
	fn finish(&mut self, stage: &'static str) -> io::Result<()> {
		let code = wire::reply(&mut self.control, stage, &self.stop)?.code;
		// データの末尾だけで転送を成功扱いしない。
		if !matches!(code, 226 | 250) {
			return Err(rejected(stage, code));
		}
		self.ready = true;
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 現在の一覧を受信順に返します。形式、上限、通信に問題があれば部分的な一覧を破棄します。 */
	//------------------------------------------------------------------------------
	pub(super) fn list(&mut self) -> io::Result<Vec<Entry>> {
		// MLSD と、未対応のときだけ LIST を一度ずつ実行する。
		loop {
			// 同じ接続上ですでに拒否された拡張コマンドを選ばない。
			let stage = if self.mlsd { "MLSD" } else { "LIST" };
			// 再試行には新しい受動ポートを割り当てる。
			let Some(data) = self.begin(stage, None)? else {
				self.mlsd = false;
				continue;
			};
			let entries = listing::receive(data, stage, &self.stop)?;
			self.finish(stage)?;
			return Ok(entries);
		}
	}

	//------------------------------------------------------------------------------
	/** 表示用一覧の未判定リンクだけを調べます。元の絶対パスへ戻れないときは接続を破棄させます。 */
	//------------------------------------------------------------------------------
	pub(super) fn resolve_links(
		&mut self,
		directory: &str,
		entries: &mut [Entry],
	) -> io::Result<()> {
		// 一覧だけでは種別が分からないリンクに限り、移動やサイズ取得で解決を試す。
		for item in entries
			.iter_mut()
			.filter(|e| e.link && !e.dir && !e.transferable)
		{
			filename("CWD", &item.name)?;
			// 一覧に含まれるリンク先文字列はコマンドに使わず、検査済みの単一名だけを指定する。
			if directory.starts_with('/') {
				let reply = self.command("CWD", Some(&item.name))?;
				match reply.code {
					250 => {
						self.cwd(directory)?;
						// リンクを調べた後に現在地を復元できなければ別の場所で検査を続けない。
						if self.pwd()? != directory {
							return Err(error("PWD", io::ErrorKind::InvalidData));
						}
						item.dir = true;
						item.size = None;
						continue;
					}
					450 | 500..=504 | 550 | 553 => {}
					code => return Err(rejected("CWD", code)),
				}
			}
			let reply = self.command("SIZE", Some(&item.name))?;
			match reply.code {
				213 => {
					// サイズ応答を数値として確認できた場合だけ受信可能なファイルにする。
					if let Some(size) = reply
						.line
						.strip_prefix(b"213 ")
						.and_then(|v| std::str::from_utf8(v).ok())
						.and_then(|v| v.trim().parse().ok())
					{
						item.size = Some(size);
						item.transferable = true;
					}
				}
				450 | 500..=504 | 550 | 553 => {}
				code => return Err(rejected("SIZE", code)),
			}
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** file の現在位置から name へ転送し、累積送信量を progress に渡します。失敗時にリモートの途中出力は確定しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn upload(
		&mut self,
		name: &str,
		file: &mut File,
		progress: impl FnMut(u64),
	) -> io::Result<()> {
		filename("STOR", name)?;
		let mut data = self
			.begin("STOR", Some(name))?
			.ok_or_else(|| error("STOR", io::ErrorKind::Unsupported))?;
		copy(file, &mut data, "STOR", &self.stop, progress)?;
		data.finish_upload(&self.stop)?;
		self.finish("STOR")
	}

	//------------------------------------------------------------------------------
	/** name を file の現在位置へ受信し、累積受信量を progress に渡します。失敗時の途中出力の破棄は呼び出し側に任せます。 */
	//------------------------------------------------------------------------------
	pub(super) fn download(
		&mut self,
		name: &str,
		file: &mut File,
		progress: impl FnMut(u64),
	) -> io::Result<()> {
		filename("RETR", name)?;
		let mut data = self
			.begin("RETR", Some(name))?
			.ok_or_else(|| error("RETR", io::ErrorKind::Unsupported))?;
		copy(&mut data, file, "RETR", &self.stop, progress)?;
		drop(data);
		self.finish("RETR")
	}

	//------------------------------------------------------------------------------
	/** 同じディレクトリの from から to への改名を要求します。完了通知を受け取れない場合は確定状態を保証しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
		filename("RNFR", from)?;
		filename("RNTO", to)?;
		self.expect("RNFR", from, 350)?;
		self.expect("RNTO", to, 250)
	}

	//------------------------------------------------------------------------------
	/** 応答が同期しているときだけ、呼び出し側が再照合した通常ファイル name の削除を一度要求します。 */
	//------------------------------------------------------------------------------
	pub(super) fn remove(&mut self, name: &str) -> io::Result<()> {
		filename("DELE", name)?;
		self.expect("DELE", name, 250)
	}
}

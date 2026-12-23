//------------------------------------------------------------------------------
/*!
 * - ファイル: sites.rs
 * - 概要: 接続先の登録、手動接続履歴、最後に接続したホストを検証して保存します。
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

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;

use crate::settings;

const LEGACY_VERSION: &str = "version=1";
const VERSION: &str = "version=2";
const PREFERRED_VERSION: &str = "version=3";
/// FTP 転送と SSH ターミナルが共用する登録一覧です。
pub(super) const SITES_FILE: &str = "ftp-sites.ini";
// 登録順を保持する一覧の最大件数
pub(super) const SITE_LIMIT: usize = 256;
// 新規接続先から順に保持する手動接続履歴の最大件数
const HISTORY_LIMIT: usize = 20;
const HISTORY_FILE: &str = "ftp-history.ini";
const FTP_LAST_FILE: &str = "ftp-last-site.ini";
const SSH_LAST_FILE: &str = "ssh-last-site.ini";
const LAST_REGISTERED: &str = "source=registered";
const LAST_MANUAL: &str = "source=manual";
// 接続先名・ホスト・ユーザー・秘密鍵のパス・開始ディレクトリの各上限（UTF-8 バイト数）
const FIELD_LIMIT: usize = 1024;
// 全項目が上限に達した場合も収まるファイルの上限（バイト数）
const READ_LIMIT: u64 = 2 * 1024 * 1024;

/// パスワードを持たない FTP、FTPS または SFTP の接続条件です。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Site {
	/// 一覧に表示する接続先名です。
	pub name: String,
	/// 接続先のホスト名または IP アドレスです。
	pub host: String,
	/// 1～65535 の接続先ポートです。
	pub port: u16,
	/// 接続時に送信するユーザー名です。
	pub user: String,
	/// 真の場合は明示的 FTPS または SFTP を使用します。
	pub secure: bool,
	/// TLS 非対応の明示応答に限り、平文での再接続を提案できます。
	pub prefer_tls: bool,
	/// 真の場合は SFTP を使用します。このとき `secure` も真です。
	pub sftp: bool,
	/// SFTP の秘密鍵ファイルのパスです。パスワード認証または FTP・FTPS では空です。
	pub key: String,
	/// 確認済み SFTP ホスト鍵の OpenSSH SHA256 指紋です。未確認時または FTP・FTPS では空です。
	pub fingerprint: String,
	/// 接続後のサーバー側の開始ディレクトリです。空の場合は接続直後の位置を使用します。
	pub remote: String,
}

/// 初期表示に使う、FTP 転送の直前の成功接続です。
pub(super) enum LastFtp {
	/// 保存時点の登録条件です。現在も同じ登録がある場合だけ使います。
	Registered(Site),
	/// 手動接続で実際に使用した条件です。資格情報は含みません。
	Manual(Site),
}

impl Site {
	//------------------------------------------------------------------------------
	/** 開始フォルダの変更だけは同じ認証情報を利用できます。 */
	//------------------------------------------------------------------------------
	pub(super) fn same_login(&self, other: &Self) -> bool {
		self.name == other.name
			&& self.host == other.host
			&& self.port == other.port
			&& self.user == other.user
			&& self.secure == other.secure
			&& self.prefer_tls == other.prefer_tls
			&& self.sftp == other.sftp
			&& self.key == other.key
			&& self.fingerprint == other.fingerprint
	}
}

//------------------------------------------------------------------------------
/**
 * UI 以外のスレッドで、登録順に接続先を読み込みます。
 *
 * # Returns
 *
 * ファイルが存在しない場合は空の一覧を返します。版 1 の接続先も読み込みます。
 *
 * # Errors
 *
 * 保存先を確定できない場合、読み取り失敗、不正な内容、未知の版を返します。
 * 設定ファイルは変更しません。
 */
//------------------------------------------------------------------------------
pub(super) fn load() -> io::Result<Vec<Site>> {
	load_from(&path(SITES_FILE)?)
}

//------------------------------------------------------------------------------
/**
 * UI 以外のスレッドで、接続先一覧を一括保存します。同じ一覧の変更を直列に実行します。
 *
 * # Arguments
 *
 * - `sites`: 保存順に並べた接続先です。空の場合は全件削除を記録します。
 *
 * # Returns
 *
 * 版 2 または版 3 のファイルを確定できた場合に成功を返します。
 *
 * # Errors
 *
 * 新旧どちらかの設定が不正な場合、保存先を確定できない場合、書き込みや置換に失敗した場合は
 * 既存ファイルを保持してエラーを返します。一時ファイルの回収失敗も通知します。
 */
//------------------------------------------------------------------------------
pub(super) fn save(sites: &[Site]) -> io::Result<()> {
	let path = path(SITES_FILE)?;
	let _lock = write_lock(&path)?;
	save_to(&path, sites)
}

//------------------------------------------------------------------------------
/** ワーカーで登録一覧を保存します。接続中に別の画面で更新されていた場合は上書きしません。 */
//------------------------------------------------------------------------------
pub(super) fn save_if_unchanged(previous: &[Site], updated: &[Site]) -> io::Result<()> {
	commit_registration(&path(SITES_FILE)?, previous, updated)
}

//------------------------------------------------------------------------------
/** 排他中に読み直した一覧が編集前の内容と一致する場合だけ変更を確定します。 */
//------------------------------------------------------------------------------
fn commit_registration(path: &Path, previous: &[Site], updated: &[Site]) -> io::Result<()> {
	let _lock = write_lock(path)?;
	// 排他取得前に別の変更が確定していたら編集内容で上書きしない。
	if load_from(path)? != previous {
		return Err(io::ErrorKind::AlreadyExists.into());
	}
	save_to(path, updated)
}

//------------------------------------------------------------------------------
/** 保存先ごとの一時ファイルを排他作成します。競合時は待たずに失敗し、所有者が閉じると削除されます。 */
//------------------------------------------------------------------------------
fn write_lock(path: &Path) -> io::Result<File> {
	fs::create_dir_all(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
	File::options()
		.write(true)
		.create_new(true)
		.share_mode(0)
		.custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
		.open(path.with_added_extension("lock"))
}

//------------------------------------------------------------------------------
/**
 * 本体設定と同じフォルダに置く `file_name` の設定パスを返します。
 * `file_name` には固定のファイル名だけを渡します。
 * `LOCALAPPDATA` が絶対パスで指定されていない場合はエラーを返します。
 */
//------------------------------------------------------------------------------
fn path(file_name: &str) -> io::Result<PathBuf> {
	std::env::var_os("LOCALAPPDATA")
		.map(PathBuf::from)
		.filter(|base| base.is_absolute())
		.map(|base| base.join("HayateFiler").join(file_name))
		.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "FTP 接続先の保存先がありません。"))
}

//------------------------------------------------------------------------------
/**
 * ワーカーで手動接続履歴を読み込み、保存順に返します。
 * 履歴がなければ空の一覧を返します。読み込みや検証に失敗した場合は設定を変更せずエラーを返します。
 */
//------------------------------------------------------------------------------
pub(super) fn load_history() -> io::Result<Vec<Site>> {
	load_history_from(&path(HISTORY_FILE)?)
}

//------------------------------------------------------------------------------
/**
 * ワーカーで、接続と最初の一覧取得が成功した `site` を手動接続履歴へ追加し、確定した一覧を返します。
 * `site` の所有権を受け取り、登録名に代えてホストを使います。既存ホストの項目と順番を保持します。
 * 保存先の取得、読み取り、排他取得、書き込みに失敗した場合は既存履歴を保持してエラーを返します。
 */
//------------------------------------------------------------------------------
pub(super) fn remember_history(site: Site) -> io::Result<Vec<Site>> {
	record_history(&path(HISTORY_FILE)?, site)
}

//------------------------------------------------------------------------------
/** ワーカーで FTP 転送の最後の接続先を読みます。未保存時は `None`、読み取りや検証の失敗時はエラーを返します。 */
//------------------------------------------------------------------------------
pub(super) fn load_last_ftp() -> io::Result<Option<LastFtp>> {
	load_last_ftp_from(&path(FTP_LAST_FILE)?)
}

//------------------------------------------------------------------------------
/** ワーカーで認証と初回一覧取得が成功した FTP 転送先を保存します。失敗時は前回の設定を保持します。 */
//------------------------------------------------------------------------------
pub(super) fn remember_last_ftp(last: LastFtp) -> io::Result<()> {
	save_last_ftp_to(&path(FTP_LAST_FILE)?, last)
}

//------------------------------------------------------------------------------
/** FTP 転送の接続元区分と1件の接続条件を検証して返します。ファイルは変更しません。 */
//------------------------------------------------------------------------------
fn load_last_ftp_from(path: &Path) -> io::Result<Option<LastFtp>> {
	// 未保存の環境では初期表示に使う接続先はない。
	let Some(text) = read_sites_text(path)? else {
		return Ok(None);
	};
	let (source, entries) = text.split_once('\n').ok_or_else(invalid_settings)?;
	let site = one_site(parse_sites(entries)?)?;
	// 手動接続は登録名を持たず、ホスト名を保存形式の名前欄に使用する。
	match source {
		LAST_REGISTERED => Ok(Some(LastFtp::Registered(site))),
		LAST_MANUAL if site.name == site.host => Ok(Some(LastFtp::Manual(site))),
		_ => Err(invalid_settings()),
	}
}

//------------------------------------------------------------------------------
/** FTP 転送の接続元区分と条件を同一ファイルで置換します。失敗時は既存ファイルを保持します。 */
//------------------------------------------------------------------------------
fn save_last_ftp_to(path: &Path, last: LastFtp) -> io::Result<()> {
	let (source, site) = match last {
		LastFtp::Registered(site) => (LAST_REGISTERED, site),
		LastFtp::Manual(mut site) => {
			site.name.clone_from(&site.host);
			(LAST_MANUAL, site)
		}
	};
	// 読み戻せない値を既存の成功記録に上書きしない。
	if !valid(&site) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let _lock = write_lock(path)?;
	settings::replace(path, load_last_ftp_from, |file| {
		writeln!(file, "{source}")?;
		write_sites(file, &[site])
	})
}

//------------------------------------------------------------------------------
/** ワーカーで最後に SSH ターミナルに接続した条件を読みます。ファイルがなければ `None` を返します。 */
//------------------------------------------------------------------------------
pub(super) fn load_last_ssh() -> io::Result<Option<Site>> {
	load_last_ssh_from(&path(SSH_LAST_FILE)?)
}

//------------------------------------------------------------------------------
/** ワーカーで SSH ターミナルの接続成功時に非機密の情報を1件保存します。失敗時は既存ファイルを保持します。 */
//------------------------------------------------------------------------------
pub(super) fn remember_last_ssh(site: &Site) -> io::Result<()> {
	// FTP・FTPS 用の条件は SSH 画面の復元に使わない。
	if !site.sftp || !valid(site) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let path = path(SSH_LAST_FILE)?;
	let _lock = write_lock(&path)?;
	settings::replace(&path, load_last_ssh_from, |file| {
		write_sites(file, std::slice::from_ref(site))
	})
}

//------------------------------------------------------------------------------
/** SSH の記録が存在する場合は、検証済みの SSH 接続条件1件を返します。 */
//------------------------------------------------------------------------------
fn load_last_ssh_from(path: &Path) -> io::Result<Option<Site>> {
	// 未保存の環境では初期表示に使う接続先はない。
	let Some(text) = read_sites_text(path)? else {
		return Ok(None);
	};
	let site = one_site(parse_sites(&text)?)?;
	// 他の種類の接続を SSH の最終成功値として引き継がない。
	if !site.sftp {
		return Err(invalid_settings());
	}
	Ok(Some(site))
}

//------------------------------------------------------------------------------
/** 最終接続の記録として読み込んだ一覧から唯一の接続条件を返します。件数が違えば形式エラーを返します。 */
//------------------------------------------------------------------------------
fn one_site(mut sites: Vec<Site>) -> io::Result<Site> {
	// 過不足があれば別用途の設定や不完全な保存結果として扱う。
	if sites.len() != 1 {
		return Err(invalid_settings());
	}
	sites.pop().ok_or_else(invalid_settings)
}

//------------------------------------------------------------------------------
/**
 * `path` から履歴を読み込み、最大件数とホストの一意性を検証します。
 * ファイルがなければ空の一覧を返します。読み込み失敗や形式不正では、ファイルを変更せずエラーを返します。
 */
//------------------------------------------------------------------------------
fn load_history_from(path: &Path) -> io::Result<Vec<Site>> {
	let items = load_from(path)?;
	// 手動接続の履歴には件数上限とホスト名の一意性を要求する。
	if items.len() > HISTORY_LIMIT
		|| items.iter().enumerate().any(|(index, site)| {
			site.name != site.host
				|| items[..index]
					.iter()
					.any(|other| other.host.eq_ignore_ascii_case(&site.host))
		}) {
		return Err(io::Error::new(
			io::ErrorKind::InvalidData,
			"FTP 接続履歴の設定が不正です。",
		));
	}
	Ok(items)
}

//------------------------------------------------------------------------------
/**
 * `path` の履歴に接続先 `site` を追加し、書き込み完了後の一覧を返します。
 * ホストが ASCII の大文字小文字を除いて一致した場合は、保存操作なしで既存履歴を返します。
 *
 * # Errors
 *
 * 読み書きや検証の失敗、別の書き込み処理との競合では既存履歴を保持してエラーを返します。
 * ワーカー間・別プロセス間の排他に使用する作業ファイルは、ハンドルを閉じたときに削除されます。
 */
//------------------------------------------------------------------------------
fn record_history(path: &Path, mut site: Site) -> io::Result<Vec<Site>> {
	let _lock = write_lock(path)?;
	let mut items = load_history_from(path)?;
	// 同じホストには以前の接続条件を残して重複登録を避ける。
	if items
		.iter()
		.any(|previous| previous.host.eq_ignore_ascii_case(&site.host))
	{
		return Ok(items);
	}
	site.name.clone_from(&site.host);
	items.insert(0, site);
	items.truncate(HISTORY_LIMIT);
	save_to(path, &items)?;
	Ok(items)
}

//------------------------------------------------------------------------------
/**
 * `site` の各項目が版 2 または版 3 の形式と接続条件を満たす場合に真を返します。
 * 項目は借用し、検査に伴う状態変更はありません。
 */
//------------------------------------------------------------------------------
pub(super) fn valid(site: &Site) -> bool {
	site.port != 0
		&& !site.name.trim().is_empty()
		&& !site.host.is_empty()
		&& !site.host.contains(['/', '\\', '@'])
		&& !site.host.chars().any(char::is_whitespace)
		&& !site.user.is_empty()
		&& [&site.name, &site.host, &site.user, &site.key, &site.remote]
			.into_iter()
			.all(|value| value.len() <= FIELD_LIMIT && !value.chars().any(char::is_control))
		&& (!site.sftp || site.secure)
		&& (!site.prefer_tls || (site.secure && !site.sftp))
		&& (site.sftp || (site.key.is_empty() && site.fingerprint.is_empty()))
		&& (site.fingerprint.is_empty() || valid_fingerprint(&site.fingerprint))
}

//------------------------------------------------------------------------------
/**
 * `fingerprint` が OpenSSH の SHA256 指紋形式の場合に真を返します。
 * 入力は借用し、検査は接続や状態変更を行いません。
 */
//------------------------------------------------------------------------------
fn valid_fingerprint(fingerprint: &str) -> bool {
	// SHA256 の 32 byte は、パディングを省いた Base64 では 43 文字になる。
	let Some(encoded) = fingerprint
		.strip_prefix("SHA256:")
		.filter(|encoded| encoded.len() == 43)
	else {
		return false;
	};
	// 最後の文字の下位 2 bit はゼロで、他の文字は標準 Base64 の範囲内である。
	encoded.as_bytes().split_last().is_some_and(|(last, rest)| {
		b"AEIMQUYcgkosw048".contains(last)
			&& rest
				.iter()
				.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
	})
}

//------------------------------------------------------------------------------
/**
 * `path` の版 1～3 の設定ファイルを読み込み、件数と全項目を検証して一覧を返します。
 *
 * # Errors
 *
 * ファイルがなければ空の一覧を返し、読み取り失敗や形式不正では途中の一覧を返しません。
 * ファイルは変更しません。
 */
//------------------------------------------------------------------------------
pub(super) fn load_from(path: &Path) -> io::Result<Vec<Site>> {
	read_sites_text(path)?.map_or_else(|| Ok(Vec::new()), |text| parse_sites(&text))
}

//------------------------------------------------------------------------------
/** 設定の UTF-8 テキストを上限付きで読みます。ファイルがなければ `None` を返し、途中で切れた内容は拒否します。 */
//------------------------------------------------------------------------------
fn read_sites_text(path: &Path) -> io::Result<Option<String>> {
	// 初回起動時は読み込みによるファイル作成を行わない。
	let Some(file) = settings::open_settings(path)? else {
		return Ok(None);
	};
	let mut text = String::new();
	file.take(READ_LIMIT + 1).read_to_string(&mut text)?;
	// 上限超過や保存途中で末尾が欠けた設定を採用しない。
	if text.len() as u64 > READ_LIMIT || !text.ends_with('\n') {
		return Err(invalid_settings());
	}
	Ok(Some(text))
}

//------------------------------------------------------------------------------
/** 接続先設定が形式または項目の検証に失敗したことを返します。 */
//------------------------------------------------------------------------------
fn invalid_settings() -> io::Error {
	io::Error::new(io::ErrorKind::InvalidData, "FTP 接続先の設定が不正です。")
}

//------------------------------------------------------------------------------
/** ファイルまたは復号済みの `text` から接続先一覧を検証して返します。上限超過、切断、形式不正では一覧を返しません。 */
//------------------------------------------------------------------------------
pub(super) fn parse_sites(text: &str) -> io::Result<Vec<Site>> {
	// バックアップから直接受け取る場合も、設定ファイルと同じ上限と行末を要求する。
	if text.len() as u64 > READ_LIMIT || !text.ends_with('\n') {
		return Err(invalid_settings());
	}
	let mut lines = text.lines();
	let invalid = invalid_settings;
	// 版に応じた行の項目数を選び、未知の版を旧形式として扱わない。
	let version = lines.next();
	let version_two = match version {
		Some(PREFERRED_VERSION) => true,
		Some(VERSION) => true,
		Some(LEGACY_VERSION) => false,
		_ => return Err(invalid()),
	};
	let count = lines
		.next()
		.and_then(|line| line.strip_prefix("count="))
		.and_then(|count| count.parse::<usize>().ok())
		.filter(|&count| count <= SITE_LIMIT)
		.ok_or_else(invalid)?;
	let mut sites = Vec::with_capacity(count);
	// 件数分の行を順に検査し、項目に不正があれば一覧全体をエラーにする。
	for _ in 0..count {
		let mut fields = lines.next().ok_or_else(invalid)?.split('\t');
		let mut next = || fields.next().ok_or_else(invalid);
		let name = next()?;
		let host = next()?;
		let port = next()?.parse().map_err(|_| invalid())?;
		let user = next()?;
		let mode = next()?;
		let prefer_tls = version == Some(PREFERRED_VERSION) && mode == "prefer";
		let secure = prefer_tls || mode.parse::<bool>().map_err(|_| invalid())?;
		// 版 1 の接続方式を引き継ぎ、追加項目は既定値で復元する。
		let (sftp, key, fingerprint, remote) = if version_two {
			(
				next()?.parse().map_err(|_| invalid())?,
				next()?,
				next()?,
				next()?,
			)
		} else {
			(false, "", "", "")
		};
		let site = Site {
			name: name.to_owned(),
			host: host.to_owned(),
			port,
			user: user.to_owned(),
			secure,
			prefer_tls,
			sftp,
			key: key.to_owned(),
			fingerprint: fingerprint.to_owned(),
			remote: remote.to_owned(),
		};
		// 将来の追加項目を誤って旧形式として扱わない。
		if fields.next().is_some() || !valid(&site) {
			return Err(invalid());
		}
		sites.push(site);
	}
	// 記載件数より行が多い場合も破損として扱う。
	if lines.next().is_some() {
		return Err(invalid());
	}
	Ok(sites)
}

//------------------------------------------------------------------------------
/**
 * TLS 優先を含む場合は版 3、それ以外は版 2 の接続先設定を `path` に保存します。保存先に版 1 があれば新しい版に置き換えます。
 *
 * # Arguments
 *
 * - `path`: 保存先のパスです。
 * - `sites`: 呼び出し中だけ借用する新しい接続先一覧です。
 *
 * # Errors
 *
 * 入力の不正、既存設定の読み取り・検証、書き込み・置換の失敗を返します。
 * 置換完了まで既存の設定を維持します。
 */
//------------------------------------------------------------------------------
pub(super) fn save_to(path: &Path, sites: &[Site]) -> io::Result<()> {
	// 一時ファイルを作る前に、全件が読み戻せることを確認する。
	if sites.len() > SITE_LIMIT || !sites.iter().all(valid) {
		return Err(io::Error::new(
			io::ErrorKind::InvalidInput,
			"FTP 接続先の入力が不正です。",
		));
	}
	settings::replace(path, load_from, |file| write_sites(file, sites))
}

//------------------------------------------------------------------------------
/** 検証済みの `sites` を保存形式で `file` に書きます。書き込み失敗時の部分出力は呼び出し側が破棄します。 */
//------------------------------------------------------------------------------
pub(super) fn write_sites(file: &mut impl Write, sites: &[Site]) -> io::Result<()> {
	// TLS 優先の指定を保持する必要がある場合だけ新しい保存形式を使う。
	let version = if sites.iter().any(|s| s.prefer_tls) {
		PREFERRED_VERSION
	} else {
		VERSION
	};
	writeln!(file, "{version}\ncount={}", sites.len())?;
	// 登録順で一行ずつ書き、書き込みに失敗した場合は確定へ進まない。
	for site in sites {
		writeln!(
			file,
			"{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
			site.name,
			site.host,
			site.port,
			site.user,
			if site.prefer_tls {
				"prefer"
			} else if site.secure {
				"true"
			} else {
				"false"
			},
			site.sftp,
			site.key,
			site.fingerprint,
			site.remote
		)?;
	}
	Ok(())
}

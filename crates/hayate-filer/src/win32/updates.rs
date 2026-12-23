//------------------------------------------------------------------------------
/*!
 * - ファイル: updates.rs
 * - 概要: 起動時の新版照会と承認済みの更新を調停します。
 * - バージョン: 01.00.00
 * - 作成日: 2026/12/20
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

use super::{Screen, console, status, workset_dialog};
use std::{
	fs, io,
	os::windows::process::CommandExt,
	path::PathBuf,
	process::{Command, Stdio},
	sync::mpsc::{self, Receiver, TryRecvError},
	thread,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

/// 公開ビルドでは匿名の正式版に限定し、設定ファイルから変更させません。
pub(super) const PUBLIC: bool = true;
/// 照会と取得の固定スクリプトです。
const API: &str = include_str!("updates/github.ps1");
/// 取得後と実行直前の共通検証です。
const VERIFY: &str = include_str!("updates/verify.ps1");

/// 承認した版と配布ファイルを一組で固定します。
#[derive(Debug)]
struct Release {
	/// タグの v を除いた版番号です。
	version: String,
	/// GitHub の配布ファイル識別子です。
	id: u64,
	/// Releases 記載の SHA-256 です。
	digest: String,
}

//------------------------------------------------------------------------------
/** 版番号 text が正規の十進三要素なら比較用の配列を返し、他の表記を拒否します。 */
//------------------------------------------------------------------------------
fn version(text: &str) -> Option<[u32; 3]> {
	let mut parts = text.split('.');
	let mut values = [0; 3];
	// 接頭辞や先頭のゼロがある表記はファイル名に流用しない。
	for value in &mut values {
		let part = parts.next()?;
		*value = part.parse().ok()?;
		// 数値化で失われる文字があれば無効。
		if value.to_string() != part {
			return None;
		}
	}
	parts.next().is_none().then_some(values)
}

//------------------------------------------------------------------------------
/** 照会結果 line を current と比較します。旧版と同版は対象外、形式不正は失敗です。 */
//------------------------------------------------------------------------------
fn candidate(line: &str, current: &str) -> io::Result<Option<Release>> {
	// 配布物がまだない場合も正常な照会とする。
	if line == "none" {
		return Ok(None);
	}
	let invalid = io::ErrorKind::InvalidData;
	let mut fields = line.split(' ');
	let tag = fields.next().ok_or(invalid)?;
	let id = fields
		.next()
		.and_then(|s| s.parse::<u64>().ok())
		.ok_or(invalid)?;
	let digest = fields.next().ok_or(invalid)?;
	// 余分な行や識別情報の欠落は受け付けない。
	if fields.next().is_some()
		|| id == 0
		|| digest.len() != 64
		|| !digest.bytes().all(|b| b.is_ascii_hexdigit())
	{
		return Err(invalid.into());
	}
	Ok(
		(version(tag).ok_or(invalid)? > version(current).ok_or(invalid)?).then(|| Release {
			version: tag.into(),
			id,
			digest: digest.into(),
		}),
	)
}

//------------------------------------------------------------------------------
/** 固定の script をシステムの PowerShell で実行する準備をします。配置が不明なら失敗します。 */
//------------------------------------------------------------------------------
fn shell(script: &str) -> io::Result<Command> {
	let system = console::system_directory()?;
	let mut command = Command::new(system.join(r"WindowsPowerShell\v1.0\powershell.exe"));
	command
		.env(
			"PSModulePath",
			system.join(r"WindowsPowerShell\v1.0\Modules"),
		)
		.current_dir(system)
		.creation_flags(CREATE_NO_WINDOW)
		.args([
			"-NoLogo",
			"-NoProfile",
			"-NonInteractive",
			"-Command",
			script,
		])
		.stdin(Stdio::null())
		.stderr(Stdio::null())
		.env_remove("HAYATE_DOWNLOAD")
		.env_remove("HAYATE_LAUNCH")
		// 配布先の変更はビルド時だけ許可する。
		.env("HAYATE_CHANNEL", "public");
	Ok(command)
}

//------------------------------------------------------------------------------
/** ワーカーで command の成功時だけ結果を返します。応答本文や認証情報はエラーに残しません。 */
//------------------------------------------------------------------------------
fn run(command: &mut Command) -> io::Result<String> {
	let output = command.output()?;
	// 配布先や署名の確認に失敗した結果は破棄する。
	if !output.status.success() {
		return Err(io::Error::other("更新処理に失敗しました"));
	}
	String::from_utf8(output.stdout).map_err(|_| io::ErrorKind::InvalidData.into())
}

/// 利用者が選んだ配布物の一時領域です。正常終了後だけ後続プロセスに引き渡します。
pub(crate) struct Installer {
	/// 取得時に版と識別子を固定します。
	release: Release,
	/// 新規作成した専用フォルダ内のパスです。
	path: PathBuf,
	/// 後片付けの責任を起動側へ移したか示します。
	handed_off: bool,
}

impl Installer {
	//------------------------------------------------------------------------------
	/** ワーカーで release を新規取得し、検証に失敗したら専用領域だけを破棄します。 */
	//------------------------------------------------------------------------------
	fn download(release: Release) -> io::Result<Self> {
		let folder =
			std::env::temp_dir().join(format!("HayateFiler-{:?}", windows_core::GUID::new()?));
		fs::create_dir(&folder)?;
		let file = Self {
			path: folder.join("setup.exe"),
			release,
			handed_off: false,
		};
		run(&mut file.command(API)?)?;
		run(&mut file.command(VERIFY)?)?;
		Ok(file)
	}

	//------------------------------------------------------------------------------
	/** 配布情報を引数展開せず script に渡します。システムパスの取得失敗を返します。 */
	//------------------------------------------------------------------------------
	fn command(&self, script: &str) -> io::Result<Command> {
		let mut command = shell(script)?;
		command
			.env("HAYATE_DOWNLOAD", &self.path)
			.env("HAYATE_ASSET_ID", self.release.id.to_string())
			.env("HAYATE_VERSION", &self.release.version)
			.env("HAYATE_DIGEST", &self.release.digest);
		Ok(command)
	}

	//------------------------------------------------------------------------------
	/** 設定保存後、再検証と本体終了待ちを別プロセスへ渡します。起動失敗時は配布物を破棄します。 */
	//------------------------------------------------------------------------------
	pub(crate) fn launch(mut self) -> io::Result<()> {
		self.command(VERIFY)?
			.env("HAYATE_LAUNCH", "1")
			.env("HAYATE_PARENT", std::process::id().to_string())
			.stdout(Stdio::null())
			.spawn()?;
		self.handed_off = true;
		Ok(())
	}
}

impl Drop for Installer {
	//------------------------------------------------------------------------------
	/** 引き渡し前の取得失敗・取消時は自分のファイルと空の専用フォルダだけを削除します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// 実行用プロセスに渡した場合はそちらで削除する。
		if !self.handed_off {
			let _ = fs::remove_file(&self.path);
			// 他のファイルがあればフォルダを残す。
			if let Some(folder) = self.path.parent() {
				let _ = fs::remove_dir(folder);
			}
		}
	}
}

/// ワーカーが所有権ごと返す各段階の結果です。
enum Outcome {
	/// 新版の有無です。
	Checked(Option<Release>),
	/// 署名まで確認した配布物です。
	Verified(Installer),
}

/// 主画面ごとに照会と取得の重複を防ぎます。
#[derive(Default)]
pub(super) struct Session {
	/// 実行中の結果だけを受け取ります。
	pending: Option<Receiver<io::Result<Outcome>>>,
	/// 起動時には新版が見つかった場合だけ通知します。
	manual: bool,
	/// 取得中は照会エラーと区別します。
	downloading: bool,
}

impl Session {
	//------------------------------------------------------------------------------
	/** 初回表示後に照会を開始します。隔離試験と起動失敗時には主画面をそのまま使えます。 */
	//------------------------------------------------------------------------------
	pub(super) fn start() -> Self {
		let mut session = Self::default();
		// 画面試験で実際の配布先に接続しない。
		if std::env::var_os("HAYATE_DISABLE_UPDATE").is_none() {
			let _ = session.begin(None);
		}
		session
	}

	//------------------------------------------------------------------------------
	/** release があれば取得し、なければ照会するワーカーを開始します。生成失敗時は待機しません。 */
	//------------------------------------------------------------------------------
	fn begin(&mut self, release: Option<Release>) -> io::Result<()> {
		let (tx, rx) = mpsc::channel();
		self.downloading = release.is_some();
		thread::Builder::new()
			.name("update".into())
			.spawn(move || {
				let result = match release {
					Some(release) => Installer::download(release).map(Outcome::Verified),
					None => shell(API)
						.and_then(|mut cmd| run(&mut cmd))
						.and_then(|line| candidate(line.trim(), env!("CARGO_PKG_VERSION")))
						.map(Outcome::Checked),
				};
				let _ = tx.send(result);
			})?;
		self.pending = Some(rx);
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで手動照会を受け付けます。進行中なら同じ結果を使い、表示失敗だけを返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn check(&mut self, ui: &mut Screen) -> io::Result<()> {
		let labels = ui.layout.language.labels();
		self.manual = true;
		// 取得中に照会を重ねない。
		if self.pending.is_some() && self.downloading {
			return status::notice(ui, labels.update_busy);
		}
		// 自動照会中はその結果に対して手動時の通知を出す。
		if self.pending.is_none() && self.begin(None).is_err() {
			return status::notice(ui, labels.update_failed);
		}
		status::notice(ui, labels.update_checking)
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで完了を確認し、終了承認時だけ配布物を返します。通信失敗時は操作を継続します。 */
	//------------------------------------------------------------------------------
	pub(super) fn poll(&mut self, ui: &mut Screen) -> io::Result<Option<Installer>> {
		// 照会していない通常のタイマー処理では何もしない。
		let Some(rx) = &self.pending else {
			return Ok(None);
		};
		let result = match rx.try_recv() {
			Err(TryRecvError::Empty) => return Ok(None),
			Err(TryRecvError::Disconnected) => Err(io::ErrorKind::BrokenPipe.into()),
			Ok(result) => result,
		};
		self.pending = None;
		let labels = ui.layout.language.labels();
		// 手動時の確認中表示とダウンロードの進捗表示を終了する。
		if self.manual {
			status::clear_notice(ui);
		}
		// 取得と実行の承認を分け、作業中ならいずれでも取り消せる。
		match result {
			Ok(Outcome::Checked(Some(release))) => {
				let message = labels.update_offer.replace("{version}", &release.version);
				// 確認画面を表示できなかった場合も取得しない。
				if workset_dialog::question(ui, labels.update_title, &message).unwrap_or(false) {
					self.manual = true;
					let message = match self.begin(Some(release)) {
						Ok(()) => labels.update_downloading,
						Err(_) => labels.update_failed,
					};
					status::notice(ui, message)?;
				}
			}
			Ok(Outcome::Verified(file)) => {
				// 終了を承認するまで既存の画面や設定に触れない。
				if workset_dialog::question(ui, labels.update_title, labels.update_ready)
					.unwrap_or(false)
				{
					return Ok(Some(file));
				}
			}
			Ok(Outcome::Checked(None)) if self.manual => status::notice(ui, labels.update_current)?,
			Err(_) if self.manual && !PUBLIC && !self.downloading => {
				status::notice(
					ui,
					&format!("{} {}", labels.update_failed, labels.update_gh),
				)?;
			}
			Err(_) if self.manual => status::notice(ui, labels.update_failed)?,
			_ => {}
		}
		Ok(None)
	}
}

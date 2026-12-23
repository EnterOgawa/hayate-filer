//------------------------------------------------------------------------------
/*!
 * - ファイル: terminal_upload.rs
 * - 概要: SSH 端末へドロップした通常ファイルを独立した SFTP チャネルで送信します。
 * - バージョン: 01.03.00
 * - 作成日: 2026/12/23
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
		mpsc::{self, RecvTimeoutError, Sender},
	},
	time::{Duration, Instant},
};

use super::{Client, Published, basket_files, check_stop, remote, sftp};
use crate::{
	language::Labels,
	win32::terminal::{Transfer, Upload},
};

// 確認中の切断・中止の検査間隔と、進捗の中間通知の最短間隔。
const POLL: Duration = Duration::from_millis(100);

//------------------------------------------------------------------------------
/** サーバー上の path が画面で一つの絶対パスとして確認できるか検査し、曖昧な場合は送信前に t の案内を返します。 */
//------------------------------------------------------------------------------
fn check_directory(path: &str, t: &Labels) -> io::Result<()> {
	// シェルの現在地やサーバーの応答が不正でも、ホームなどの別の送信先に置き換えない。
	if !path.starts_with('/')
		|| path.contains("//")
		|| path.contains('\\')
		|| path.chars().any(char::is_control)
		|| path.split('/').any(|part| matches!(part, "." | ".."))
	{
		return Err(io::Error::new(ErrorKind::InvalidInput, t.ssh_invalid_path));
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 端末の events に一回限りの question を渡し、送信ワーカーだけで承認を待ちます。
 * stop が届いた場合、connected が切断を示した場合、応答先を失った場合はいずれも承認しません。
 */
//------------------------------------------------------------------------------
fn confirm(
	events: &Sender<Transfer>,
	question: impl FnOnce(Sender<bool>) -> Transfer,
	stop: &AtomicBool,
	connected: &impl Fn() -> bool,
) -> io::Result<()> {
	check_stop(stop)?;
	let (reply, answer) = mpsc::channel();
	events
		.send(question(reply))
		.map_err(|_| ErrorKind::Interrupted)?;
	// 応答、切断または中止で終わる。応答待ち中も接続元の終了を確認する。
	loop {
		check_stop(stop)?;
		// 先に接続を閉じた場合は、古い確認への応答を使用しない。
		if !connected() {
			return Err(ErrorKind::NotConnected.into());
		}
		// 明示的な承認を受け取った場合にだけ後続の要求を許可する。
		match answer.recv_timeout(POLL) {
			Ok(true) => return check_stop(stop),
			Ok(false) | Err(RecvTimeoutError::Disconnected) => {
				return Err(ErrorKind::Interrupted.into());
			}
			Err(RecvTimeoutError::Timeout) => {}
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 端末の送信ワーカーで request の全対象を検査し、送信直前に open で専用チャネルを開きます。
 * connected は認証済み接続の生存確認です。失敗・中止時は確定済みのファイルを残し、後続を停止します。
 * 表示言語 t で一回だけ完了を通知し、失敗時も処理件数、失敗対象、残った可能性のある作業名を伝えます。
 */
//------------------------------------------------------------------------------
pub(in crate::win32::ftp) fn terminal_upload(
	request: Upload,
	t: &Labels,
	connected: impl Fn() -> bool,
	open: impl FnOnce(Arc<AtomicBool>, &str) -> io::Result<sftp::Client>,
) {
	let Upload {
		directory,
		files,
		stop,
		events,
	} = request;
	let mut completed = 0;
	let mut active = String::new();
	let result = (|| -> io::Result<usize> {
		check_stop(&stop)?;
		// 切断後は送信元の検査にも進まず、再接続を要求しない。
		if !connected() {
			return Err(ErrorKind::NotConnected.into());
		}
		// 空の要求で確認を表示したり送信成功と扱ったりしない。
		if files.is_empty() {
			return Err(ErrorKind::InvalidInput.into());
		}
		let directory = directory.as_deref();
		// ホーム相対の表記でも階層を戻る成分や二重区切りを許さない。
		if let Some(path) = directory {
			check_directory(path.strip_prefix('~').unwrap_or(path), t)?;
		}
		let files = basket_files(files, &stop, t)?;
		// 端末から場所を取得できない場合とホーム相対の場合だけ、ログイン直後の位置を解決する。
		let base = directory
			.filter(|path| path.starts_with('/'))
			.unwrap_or(".");
		let mut client = Client::Sftp(Box::new(open(stop.clone(), base)?));
		// チルダはシェルで展開せず、SFTP が返したログイン先を基準にする。移動失敗時は送らない。
		if let Some(relative) = directory
			.and_then(|d| d.strip_prefix("~/"))
			.filter(|d| !d.is_empty())
		{
			client.cwd(relative)?;
		}
		let path = client.pwd()?;
		check_directory(&path, t)?;
		confirm(
			&events,
			|reply| Transfer::Destination(path, reply),
			&stop,
			&connected,
		)?;

		// ドロップ時の順序で一件ずつ処理し、承認されない場合や確定失敗時は後続を送らない。
		for (source, entry) in files {
			active.clone_from(&entry.name);
			check_stop(&stop)?;
			let number = completed + 1;
			events
				.send(Transfer::Progress(number, 0))
				.map_err(|_| ErrorKind::Interrupted)?;
			let mut last = Instant::now();
			let progress = |bytes| {
				// ブロックごとの通知を抑え、最終バイト数は短い送信でも必ず通知する。
				if Some(bytes) == entry.size || last.elapsed() >= POLL {
					last = Instant::now();
					// 進捗の受け手を失った場合も通常の中止として扱う。共有するのは単独のフラグだけ。
					if events.send(Transfer::Progress(number, bytes)).is_err() {
						stop.store(true, Ordering::Relaxed);
					}
				}
			};
			let result = remote::upload(&mut client, &entry, &source, &stop, t, progress, || {
				confirm(
					&events,
					|reply| Transfer::Overwrite(entry.name.clone(), reply),
					&stop,
					&connected,
				)
			});
			// 確定後に退避ファイルだけ回収できなかった場合も完成件数に含める。
			if result.is_ok()
				|| result
					.as_ref()
					.is_err_and(|err| err.get_ref().is_some_and(|e| e.is::<Published>()))
			{
				completed += 1;
			}
			result?;
		}
		Ok(completed)
	})();
	// 失敗と中止の両方で、確定済みの件数だけを端末の言語で伝える。
	let sent = || t.ssh_sent_count.replace("{count}", &completed.to_string());
	let event = match result {
		Ok(n) => Transfer::Finished(Ok(n)),
		// 作業名などの補足を伴わない確認の取消は、中止と完了件数だけを知らせる。
		Err(err) if err.kind() == ErrorKind::Interrupted && err.get_ref().is_none() => {
			Transfer::Cancelled(format!("{}  {}", t.ftp_stopped, sent()))
		}
		// 送信先の権限拒否を欄の先頭に表示する。ローカル側の拒否も元の理由を維持する。
		Err(err) if err.kind() == ErrorKind::PermissionDenied => {
			Transfer::Finished(Err(format!("{err}  {active}  {}", sent())))
		}
		Err(err) => {
			// 確認の取消と通信・競合の失敗を区別し、作業名や復旧結果を含む元の理由を残す。
			let message = match err.kind() {
				ErrorKind::Interrupted => t.ftp_stopped,
				ErrorKind::AlreadyExists => t.ftp_conflict,
				ErrorKind::NotConnected => t.ssh_disconnected,
				ErrorKind::Unsupported => t.ssh_no_sftp,
				_ => t.ftp_failed,
			};
			Transfer::Finished(Err(format!("{message}  {active}  ({err})  {}", sent())))
		}
	};
	// 受け手が閉じた場合にも送信と後始末はここで完了しているため、再実行はしない。
	let _ = events.send(event);
}

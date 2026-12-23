//------------------------------------------------------------------------------
/*!
 * - ファイル: remote.rs
 * - 概要: サーバーの通常ファイルを再照合し、確認を受けた置換と削除を行います。
 * - バージョン: 01.01.00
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

use std::{
	fs::File,
	io::{self, ErrorKind},
	os::windows::fs::{MetadataExt, OpenOptionsExt},
	path::Path,
	sync::atomic::AtomicBool,
};
use windows_sys::Win32::Storage::FileSystem::{
	FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
};

use super::super::{client::Client, protocol::Entry};
use super::check_stop;
use crate::{language::Labels, win32::transfer};


//------------------------------------------------------------------------------
/**
 * 一覧 entries 内で name に一致する通常ファイルを借用し、不在なら None を返します。
 * 大小文字違い、重複、リンクや種類不明の項目がある場合は競合として拒否します。
 */
//------------------------------------------------------------------------------
fn find<'a>(entries: &'a [Entry], name: &str) -> io::Result<Option<&'a Entry>> {
	let folded = name.to_lowercase();
	let mut matches = entries.iter().filter(|e| e.name.to_lowercase() == folded);
	let found = matches.next();
	// 確認した名前と一意に対応しない項目を変更しない。
	if found.is_some_and(|e| e.name != name || e.dir || e.link || !e.transferable)
		|| matches.next().is_some()
	{
		return Err(ErrorKind::AlreadyExists.into());
	}
	Ok(found)
}

//------------------------------------------------------------------------------
/**
 * 一覧 entries で name が expected と同じ属性を保っている場合だけ成功します。
 * 空き名の再検査には None を指定します。差異があれば変更を始めず競合を返します。
 */
//------------------------------------------------------------------------------
fn verify(entries: &[Entry], name: &str, expected: Option<&Entry>) -> io::Result<()> {
	// 新たに出現した同名ファイルに確認済みの承諾を流用しない。
	if find(entries, name)? != expected {
		return Err(ErrorKind::AlreadyExists.into());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * ワーカーが占有する client で、選択した通常ファイル entry の削除を confirm で確認します。
 * 前後に属性と stop を検査し、取消時はそのエラーを返し、削除要求を送りません。
 * 不正な対象は表示言語 t で通知し、削除応答を失った場合は再試行しません。
 */
//------------------------------------------------------------------------------
pub(super) fn delete(
	client: &mut Client,
	entry: &Entry,
	stop: &AtomicBool,
	t: &Labels,
	confirm: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
	// 転送可能なリンクも削除対象から除き、フォルダの再帰削除は行わない。
	if !entry.transferable || entry.link || entry.dir {
		return Err(io::Error::new(ErrorKind::InvalidInput, t.ftp_unsafe));
	}
	check_stop(stop)?;
	verify(&client.conflicts()?, &entry.name, Some(entry))?;
	check_stop(stop)?;
	confirm()?;
	check_stop(stop)?;
	verify(&client.conflicts()?, &entry.name, Some(entry))?;
	check_stop(stop)?;
	client.commit(|client| client.remove(&entry.name))
}

//------------------------------------------------------------------------------
/**
 * サーバーの LIST が隠しファイルを省略しても再照合できる乱数の作業名を返します。
 * 乱数を取得できなければ固定の名前を代用せず、エラーを返します。
 */
//------------------------------------------------------------------------------
fn work_name() -> io::Result<String> {
	Ok(transfer::work_name()?.trim_start_matches('.').to_owned())
}

//------------------------------------------------------------------------------
/**
 * ワーカーが占有する client の現在地で、照合済みの original を backup へ退避し、
 * 送信済み work を完成名に移します。確定失敗時は完成名が空いていれば復旧を試みます。
 * 応答不明や復旧失敗時は後続の削除を行わず、言語 t で退避名と原因を返します。
 */
//------------------------------------------------------------------------------
fn replace(
	client: &mut Client,
	original: &Entry,
	backup: &Entry,
	work: &Entry,
	t: &Labels,
) -> io::Result<()> {
	let name = &original.name;
	let saved = &backup.name;
	let report =
		|err: io::Error| io::Error::new(err.kind(), format!("{err}  {}  {saved}", t.ftp_backup));
	// 退避の成否が不明なら同じ名前に対して別の要求を送らない。
	if let Err(err) = client.rename(name, saved) {
		return Err(report(err));
	}
	let publish = (|| {
		let entries = client.conflicts()?;
		verify(&entries, saved, Some(backup))?;
		verify(&entries, &work.name, Some(work))?;
		verify(&entries, name, None)?;
		client.rename(&work.name, name)
	})();
	// 通信の同期が取れた失敗に限り、外部から同じ完成名を使われていないか確認して復旧する。
	if let Err(err) = publish {
		// 応答不明時は確定済みの可能性があり、再度の改名を禁止する。
		if !client.synchronized() {
			return Err(report(err));
		}
		let restore = (|| {
			let entries = client.conflicts()?;
			verify(&entries, saved, Some(backup))?;
			verify(&entries, name, None)?;
			client.rename(saved, name)
		})();
		// 復旧にも失敗した場合、確定時の原因を残して両方を伝える。
		if let Err(recovery) = restore {
			return Err(report(io::Error::new(
				err.kind(),
				format!("{err}  ({recovery})"),
			)));
		}
		return Err(err);
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * ワーカーで選択した entry のローカルパス path を読み取り専用で保持し、client に送信します。
 * progress へ累積バイト数を渡し、同名の通常ファイルがある場合だけ confirm を一度呼びます。
 * 取消はそのエラーを返します。stop は確定前まで受け付け、確定中は次の操作まで保留します。
 * 成功時は完成名だけを残し、通信失敗や競合で回収を確認できない名前は t の案内を付けて返します。
 */
//------------------------------------------------------------------------------
pub(super) fn upload(
	client: &mut Client,
	entry: &Entry,
	path: &Path,
	stop: &AtomicBool,
	t: &Labels,
	progress: impl FnMut(u64),
	confirm: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
	check_stop(stop)?;
	let mut file = File::options()
		.read(true)
		.share_mode(FILE_SHARE_READ)
		.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
		.open(path)?;
	let meta = file.metadata()?;
	// 選択後に対象がリンクやフォルダへ変わっていれば送信を始めない。
	if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
		return Err(io::Error::new(ErrorKind::InvalidInput, t.ftp_unsafe));
	}
	// 待機中にサイズや作成・更新時刻が変わったローカルファイルへの差し替えを検出する。
	if entry.size != Some(meta.len())
		|| entry.revision.as_ref() != Some(&super::local::revision(&meta))
	{
		return Err(ErrorKind::AlreadyExists.into());
	}
	let name = &entry.name;
	let temp = work_name()?;
	let entries = client.conflicts()?;
	let original = find(&entries, name)?.cloned();
	verify(&entries, &temp, None)?;
	drop(entries);
	// 既存ファイルの置換を承諾した場合に限り、確認待ちの間の変更を再検査する。
	if let Some(existing) = &original {
		check_stop(stop)?;
		confirm()?;
		check_stop(stop)?;
		let entries = client.conflicts()?;
		verify(&entries, name, Some(existing))?;
		verify(&entries, &temp, None)?;
	}
	check_stop(stop)?;
	let partial =
		|err: io::Error| io::Error::new(err.kind(), format!("{err}  {}  {temp}", t.ftp_partial));
	client.upload(&temp, &mut file, progress).map_err(|err| {
		// 作成自体を拒否された場合に限り、存在しない作業ファイルの警告を省く。
		if err
			.get_ref()
			.is_some_and(|e| e.is::<super::super::sftp::CreateDenied>())
		{
			err
		} else {
			partial(err)
		}
	})?;
	let entries = client.conflicts().map_err(partial)?;
	let work = find(&entries, &temp)
		.map_err(partial)?
		.filter(|e| e.size.is_none_or(|size| size == meta.len()))
		.ok_or_else(|| partial(io::Error::new(ErrorKind::InvalidData, t.ftp_changed)))?;
	let mut published = false;
	let result = (|| {
		verify(&entries, name, original.as_ref())?;
		check_stop(stop)?;
		// 新規送信では既存名を退避しない。
		let Some(original) = &original else {
			return client.commit(|client| client.rename(&temp, name));
		};
		let backup = Entry {
			name: work_name()?,
			..original.clone()
		};
		verify(&entries, &backup.name, None)?;
		client.commit(|client| {
			replace(client, original, &backup, work, t)?;
			published = true;
			// 退避名の再利用や完成直後の消失を検出したら、削除を見送って退避名を知らせる。
			let cleanup = (|| {
				let entries = client.conflicts()?;
				verify(
					&entries,
					name,
					Some(&Entry {
						name: name.clone(),
						..work.clone()
					}),
				)?;
				verify(&entries, &backup.name, Some(&backup))?;
				client.remove(&backup.name)
			})();
			cleanup.map_err(|err| {
				super::published_error(format!(
					"{}  {}  {}  ({err})",
					t.ftp_done, t.ftp_backup, backup.name
				))
			})
		})
	})();
	// 確定済みの名前や通信断後の不明な状態には追加操作を行わない。
	if let Err(err) = result {
		// 完成名に移動済みなら同じ作業名を再利用した別ファイルに触れない。
		if published {
			return Err(err);
		}
		// 作業名と属性を確認できた場合に限り、未確定の送信データだけを回収する。
		if client.synchronized() {
			let cleanup = (|| {
				verify(&client.conflicts()?, &temp, Some(work))?;
				client.remove(&temp)
			})();
			// 回収できなければ確定失敗と回収失敗の両方を残す。
			if let Err(cleanup) = cleanup {
				return Err(partial(io::Error::new(
					err.kind(),
					format!("{err}  ({cleanup})"),
				)));
			}
			return Err(err);
		}
		return Err(partial(err));
	}
	Ok(())
}

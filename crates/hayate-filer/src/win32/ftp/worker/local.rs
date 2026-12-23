//------------------------------------------------------------------------------
/*!
 * - ファイル: local.rs
 * - 概要: FTP 転送画面の受信とローカルファイルの完全削除をワーカーで処理します。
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

use std::{
	fs::{File, Metadata},
	io,
	os::windows::{
		fs::{MetadataExt, OpenOptionsExt},
		io::AsRawHandle,
	},
	path::Path,
	sync::atomic::AtomicBool,
};
use windows_sys::Win32::Storage::FileSystem as win;

use super::{Entry, Labels, check_stop};
use crate::win32::{rename, transfer};

//------------------------------------------------------------------------------
/** ローカル一覧の `metadata` から、削除前に照合する作成時刻と書き込み時刻を返します。 */
//------------------------------------------------------------------------------
pub(super) fn revision(metadata: &Metadata) -> String {
	format!(
		"{:016x}{:016x}",
		metadata.creation_time(),
		metadata.last_write_time()
	)
}

//------------------------------------------------------------------------------
/**
 * ワーカーが `folder` を操作終了まで改名されないように開き、親ハンドルを返します。
 * 再解析ポイントやフォルダ以外の対象は拒否し、子項目に触れません。
 */
//------------------------------------------------------------------------------
fn receive_directory(folder: &Path) -> io::Result<File> {
	let directory = File::options()
		.access_mode(win::FILE_READ_ATTRIBUTES | win::FILE_TRAVERSE)
		.share_mode(win::FILE_SHARE_READ | win::FILE_SHARE_WRITE)
		.custom_flags(win::FILE_FLAG_BACKUP_SEMANTICS | win::FILE_FLAG_OPEN_REPARSE_POINT)
		.open(folder)?;
	let metadata = directory.metadata()?;
	// 親の差し替えで別のフォルダを操作しない。
	if !metadata.is_dir() || metadata.file_attributes() & win::FILE_ATTRIBUTE_REPARSE_POINT != 0 {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	Ok(directory)
}

//------------------------------------------------------------------------------
/**
 * 確認前に `path` の書き込み、改名、削除を排他し、ハンドルと属性を返します。
 * 再解析ポイントなどの通常ファイル以外や読み取り専用の項目は変更せず、`t` の案内か OS エラーを返します。
 */
//------------------------------------------------------------------------------
fn open_existing(path: &Path, t: &Labels) -> io::Result<(File, Metadata)> {
	let file = File::options()
		.access_mode(win::FILE_READ_ATTRIBUTES | win::DELETE)
		.share_mode(win::FILE_SHARE_READ)
		.custom_flags(win::FILE_FLAG_OPEN_REPARSE_POINT)
		.open(path)?;
	let metadata = file.metadata()?;
	// パスを開く前の検査だけでは差し替えを見逃すため、開いた実体で判定する。
	if !metadata.is_file()
		|| metadata.file_attributes()
			& (win::FILE_ATTRIBUTE_REPARSE_POINT | win::FILE_ATTRIBUTE_DEVICE)
			!= 0
	{
		return Err(io::Error::new(io::ErrorKind::InvalidInput, t.ftp_unsafe));
	}
	// 変更のために既存の保護属性を解除しない。
	if metadata.permissions().readonly() {
		return Err(io::ErrorKind::PermissionDenied.into());
	}
	Ok((file, metadata))
}

//------------------------------------------------------------------------------
/**
 * ワーカーが `folder` 直下の選択行 `entry` を照合し、`confirm` で承認された実体だけを完全削除します。
 * `stop` による中止、確認拒否、対象の変化や削除失敗では元の項目を維持し、`t` の案内か原因を返します。
 */
//------------------------------------------------------------------------------
pub(super) fn delete(
	folder: &Path,
	entry: &Entry,
	stop: &AtomicBool,
	t: &Labels,
	confirm: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
	check_stop(stop)?;
	// 親への移動、別ストリームやリンクを含む指定を操作対象にしない。
	if entry.dir || entry.link || !entry.transferable || !rename::valid_name(entry.name.as_ref()) {
		return Err(io::Error::new(io::ErrorKind::InvalidInput, t.ftp_unsafe));
	}
	let _directory = receive_directory(folder)?;
	let (file, metadata) = open_existing(&folder.join(&entry.name), t)?;
	// 一覧表示後にサイズや時刻が変わった場合は、確認前に停止する。
	if entry.size != Some(metadata.len()) || entry.revision.as_ref() != Some(&revision(&metadata)) {
		return Err(io::ErrorKind::AlreadyExists.into());
	}
	check_stop(stop)?;
	confirm()?;
	check_stop(stop)?;
	discard(&file)
}

//------------------------------------------------------------------------------
/**
 * 確認済みの対象または自分の作業ファイル `file` をハンドルで削除予約します。
 * 失敗時は OS エラーを返し、同じパスで削除を再試行しません。
 */
//------------------------------------------------------------------------------
fn discard(file: &File) -> io::Result<()> {
	let info = win::FILE_DISPOSITION_INFO { DeleteFile: true };
	// SAFETY: ワーカーが DELETE 権限で開いたハンドルと初期化済みの削除要求を同期処理中だけ渡す。
	let result = unsafe {
		win::SetFileInformationByHandle(
			file.as_raw_handle(),
			win::FileDispositionInfo,
			(&raw const info).cast(),
			size_of::<win::FILE_DISPOSITION_INFO>() as u32,
		)
	};
	crate::win32::frame::check(result)
}

//------------------------------------------------------------------------------
/**
 * ワーカーで `path` と同じ親に作業ファイルを新規作成し、受信した内容を確定します。
 * 既存の通常ファイルだけ `confirm` で承認を求め、拒否ならそのままエラーを返します。
 * `write` は受信中のみ作業ファイルを借用します。既知の `size` はバイト単位で照合し、
 * 同期後にも `stop` を確認します。成功時は完成名だけを残します。
 * 確定前の失敗・中止時は作成時のハンドルで削除を予約し、後始末に失敗したら `t` の案内に残存先を添えます。
 * 確定後の退避ファイルの削除失敗は、受信済みとして数えられるエラーで返します。
 */
//------------------------------------------------------------------------------
pub(super) fn receive(
	path: &Path,
	size: Option<u64>,
	stop: &AtomicBool,
	t: &Labels,
	confirm: impl FnOnce() -> io::Result<()>,
	write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
	check_stop(stop)?;
	let name = path
		.file_name()
		.filter(|name| rename::valid_name(name))
		.ok_or(io::ErrorKind::InvalidInput)?;
	let directory = receive_directory(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
	// 確認した実体を確定まで保持し、存在しない場合だけ新規受信とする。
	let original = match open_existing(path, t) {
		Ok((file, _)) => {
			check_stop(stop)?;
			confirm()?;
			Some((file, format!("{}.bak", transfer::work_name()?)))
		}
		Err(error) if error.kind() == io::ErrorKind::NotFound => None,
		Err(error) => return Err(error),
	};
	check_stop(stop)?;
	let temp = path.with_file_name(transfer::work_name()?);
	// 作成から改名・削除まで排他ハンドルを閉じず、同名の別ファイルへの差し替えを防ぐ。
	let mut file = File::options()
		.create_new(true)
		.write(true)
		.access_mode(win::FILE_GENERIC_WRITE | win::FILE_READ_ATTRIBUTES | win::DELETE)
		.share_mode(0)
		.open(&temp)?;
	let result = write(&mut file).and_then(|()| {
		// サーバーが示したサイズと異なる受信結果を完成名で公開しない。
		if let Some(expected) = size
			&& file.metadata()?.len() != expected
		{
			return Err(io::Error::new(io::ErrorKind::InvalidData, t.ftp_changed));
		}
		file.sync_all()?;
		check_stop(stop)?;
		// 新規受信では転送中に同名項目が現れても上書きしない。
		let Some((old, saved)) = &original else {
			return rename::rename_open_file(&file, &directory, name);
		};
		// 退避から確定または復元までは中断せず、全ての改名で他の同名項目を保護する。
		rename::rename_open_file(old, &directory, saved.as_ref())?;
		// 確定できなければ元の名前へ戻し、復元時にも競合した場合は退避先と両方の原因を残す。
		if let Err(error) = rename::rename_open_file(&file, &directory, name) {
			// 上書き禁止で戻せない元ファイルを削除しない。
			if let Err(restore) = rename::rename_open_file(old, &directory, name) {
				return Err(io::Error::other(format!(
					"{error}  {} {} ({restore})",
					t.ftp_partial,
					path.with_file_name(saved).display()
				)));
			}
			return Err(error);
		}
		Ok(())
	});
	// 受信や確定に失敗したら未確定の出力を片付ける。
	if let Err(err) = result {
		// 途中のデータを削除できなければ元の失敗と併せて残存先を知らせる。
		if let Err(cleanup) = discard(&file) {
			return Err(io::Error::new(
				err.kind(),
				format!("{err}  {} {} ({cleanup})", t.ftp_partial, temp.display()),
			));
		}
		return Err(err);
	}
	// 確定済みの新しいファイルは、退避した元ファイルの回収に失敗しても取り消さない。
	if let Some((old, saved)) = original {
		discard(&old).map_err(|error| {
			super::published_error(format!(
				"{}  {} {} ({error})",
				t.ftp_done,
				t.ftp_partial,
				path.with_file_name(saved).display()
			))
		})?;
	}
	Ok(())
}

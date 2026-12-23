//------------------------------------------------------------------------------
/*!
 * - ファイル: files.rs
 * - 概要: 同期対象を開いたハンドルで照合し、作業ファイルを検証して確定します。
 * - バージョン: 01.03.01
 * - 作成日: 2026/12/19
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

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use windows_sys::Win32::Storage::FileSystem as win;

use super::{Sha256, at, check};
use crate::win32::{
	rename::rename_open_file,
	transfer::{stage_sync, work_name},
};

/// ボリューム番号とファイル番号の上位・下位です。
pub(super) type Id = [u32; 3];

/// フォルダの変更時刻は自分の操作でも変わるため ID だけで照合します。
#[derive(PartialEq, Eq)]
pub(super) struct Stamp {
	/// 開いた対象自身の識別子です。
	pub(super) id: Id,
	/// 最終書き込み時刻を FILETIME の 100 ナノ秒単位で保持します。フォルダは 0 です。
	pub(super) modified: u64,
	/// ファイルのバイト数です。フォルダだけを None とします。
	pub(super) size: Option<u64>,
}

//------------------------------------------------------------------------------
/**
 * path 自身を開き、期待した種類のハンドルと ID を返します。変更対象だけ DELETE を要求します。
 * 改名と通常ファイルへの書込みを共有せず、リンクやデバイスはたどりません。失敗時は閉じます。
 */
//------------------------------------------------------------------------------
pub(super) fn open(path: &Path, directory: bool, change: bool) -> io::Result<(File, Stamp)> {
	open_with_access(path, directory, change, win::FILE_GENERIC_READ)
}

//------------------------------------------------------------------------------
/** 差分確認用に path の通常ファイルを属性だけで開きます。リンクや取得失敗では印を返しません。 */
//------------------------------------------------------------------------------
pub(super) fn attributes(path: &Path) -> io::Result<Stamp> {
	open_with_access(path, false, false, win::FILE_READ_ATTRIBUTES).map(|(_, stamp)| stamp)
}

//------------------------------------------------------------------------------
/** path の種類を directory と照合し、通常ファイルには access、変更時は追加で削除権限を要求します。失敗時はハンドルを閉じます。 */
//------------------------------------------------------------------------------
fn open_with_access(
	path: &Path,
	directory: bool,
	change: bool,
	access: u32,
) -> io::Result<(File, Stamp)> {
	// 祖先を固定するだけのハンドルには、ファイル内容の読み取り権限を要求しない。
	let mut access = if directory {
		win::FILE_READ_ATTRIBUTES | win::FILE_TRAVERSE
	} else {
		access
	};
	// 削除、退避を確定するハンドルは最初から対象の改名権限を確保する。
	if change {
		access |= win::DELETE;
	}
	// 親フォルダの子の改名に必要な書き込みだけを許し、親自体の改名は共有しない。
	let share = if directory {
		win::FILE_SHARE_READ | win::FILE_SHARE_WRITE
	} else {
		win::FILE_SHARE_READ
	};
	let file = File::options()
		.access_mode(access)
		.share_mode(share)
		.custom_flags(win::FILE_FLAG_OPEN_REPARSE_POINT | win::FILE_FLAG_BACKUP_SEMANTICS)
		.open(path)
		.map_err(|e| at(path, e))?;
	let mut info = win::BY_HANDLE_FILE_INFORMATION::default();
	// SAFETY: File が所有する有効なハンドルと、呼び出し中に書き込める出力全体を貸す。
	if unsafe { win::GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
		return Err(at(path, io::Error::last_os_error()));
	}
	let attributes = info.dwFileAttributes;
	// 途中の差し替え、ジャンクション、実体を識別できない共有を拒否する。
	if attributes & (win::FILE_ATTRIBUTE_DEVICE | win::FILE_ATTRIBUTE_REPARSE_POINT) != 0
		|| (attributes & win::FILE_ATTRIBUTE_DIRECTORY != 0) != directory
		|| (info.nFileIndexHigh == 0 && info.nFileIndexLow == 0)
	{
		return Err(at(path, io::ErrorKind::InvalidInput.into()));
	}
	// 読取専用ファイルを退避して書き換えたり、保護属性を解除したりしない。
	if change && !directory && attributes & win::FILE_ATTRIBUTE_READONLY != 0 {
		return Err(at(path, io::ErrorKind::PermissionDenied.into()));
	}
	// 子の追加・削除で変動するフォルダの時刻を比較から除外する。
	let modified = if directory {
		0
	} else {
		(u64::from(info.ftLastWriteTime.dwHighDateTime) << 32)
			| u64::from(info.ftLastWriteTime.dwLowDateTime)
	};
	let id = [
		info.dwVolumeSerialNumber,
		info.nFileIndexHigh,
		info.nFileIndexLow,
	];
	Ok((
		file,
		Stamp {
			id,
			modified,
			size: (!directory)
				.then_some((u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow)),
		},
	))
}

impl Stamp {
	//------------------------------------------------------------------------------
	/** 同期元と同期先で ID を比較せず、通常ファイルのサイズと最終書き込み時刻だけを照合します。 */
	//------------------------------------------------------------------------------
	pub(super) fn matches(&self, other: &Self) -> bool {
		self.size == other.size && self.modified == other.modified
	}

	//------------------------------------------------------------------------------
	/** 操作直前の実体と expected の ID、サイズ、更新時刻が異なる場合は変更を拒否します。 */
	//------------------------------------------------------------------------------
	pub(super) fn verify(&self, expected: &Self) -> io::Result<()> {
		// 同じ内容でもファイル自体の差し替えを認めない。
		if self != expected {
			return Err(io::ErrorKind::AlreadyExists.into());
		}
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** DELETE 権限で取得した file 自体を削除予約し、失敗時はハンドルを呼び出し側に残します。 */
//------------------------------------------------------------------------------
pub(super) fn discard(file: &File) -> io::Result<()> {
	let info = win::FILE_DISPOSITION_INFO { DeleteFile: true };
	// SAFETY: 所有者が生存するハンドルと初期化済みの要求全体を同期呼び出し中だけ渡す。
	let result = unsafe {
		win::SetFileInformationByHandle(
			file.as_raw_handle(),
			win::FileDispositionInfo,
			(&raw const info).cast(),
			size_of::<win::FILE_DISPOSITION_INFO>() as u32,
		)
	};
	// 空でないフォルダなどの削除失敗は、再帰削除へ切り替えず通知する。
	if result == 0 {
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

/// 一件のコピー中にワーカーから借りて使う資源です。
pub(super) struct Copy<'a> {
	/// 転送元と作業ファイルを再確認する計算器です。
	pub(super) sha: &'a mut Sha256,
	/// 転送途中または確定直前まで受け付ける停止要求です。
	pub(super) cancel: &'a AtomicBool,
	/// 改名先を同じフォルダに固定するハンドルです。
	pub(super) parent: &'a File,
	/// 全組で共有する確定件数です。退避先の削除に失敗した更新も含みます。
	pub(super) progress: &'a AtomicUsize,
}

impl Copy<'_> {
	//------------------------------------------------------------------------------
	/** 固定した source と input を転送・照合し、previous を確認して target に確定します。退避先の回収失敗でも件数を残します。 */
	//------------------------------------------------------------------------------
	pub(super) fn install(
		&mut self,
		source: &Path,
		mut input: File,
		target: &Path,
		previous: Option<&Stamp>,
	) -> io::Result<()> {
		let name = target.file_name().ok_or(io::ErrorKind::InvalidInput)?;
		let work = target.with_file_name(work_name()?);
		// 読み取り専用属性まで複製すると次回の同期で更新・削除できないため、従来の内容転送を使う。
		let readonly = input.metadata()?.permissions().readonly();
		check(self.cancel)?;
		// 読取専用の入力では新規作成した実体を、通常転送では作成時と照合済みの実体を専有する。
		let mut output = if readonly {
			File::options()
				.access_mode(win::FILE_GENERIC_READ | win::FILE_GENERIC_WRITE | win::DELETE)
				.share_mode(0)
				.write(true)
				.create_new(true)
				.custom_flags(win::FILE_FLAG_OPEN_REPARSE_POINT)
				.open(&work)
				.map_err(|e| at(&work, e))?
		} else {
			stage_sync(source, &work, self.cancel)?
		};
		// 作業ファイルが確定するまでの全失敗を、一つの回収経路で処理する。
		let result = (|| {
			// 読み取り専用の入力では、次回更新可能な新規ファイルへ内容だけを転送する。
			if readonly {
				let mut buffer = vec![0; 256 * 1024];
				// 入出力の間に停止を確認し、末尾まで読み取れた場合だけ時刻を設定する。
				loop {
					check(self.cancel)?;
					let n = input.read(&mut buffer)?;
					// 末尾に達したら書き込みを終えて時刻の反映と検証へ進む。
					if n == 0 {
						break;
					}
					output.write_all(&buffer[..n])?;
				}
			}
			check(self.cancel)?;
			output.sync_all()?;
			output.rewind()?;
			input.rewind()?;
			// 実際に転送したものだけ、固定した入力と作業ファイルの本文を照合する。
			if self.sha.digest(&input, self.cancel)? != self.sha.digest(&output, self.cancel)? {
				return Err(io::ErrorKind::InvalidData.into());
			}
			output.set_modified(input.metadata()?.modified()?)?;
			self.commit(&output, name, target, previous)
		})();
		// 完成品に改名できなかった場合だけ、作成したハンドル自身を削除する。
		let backup = match result {
			Ok(backup) => backup,
			Err(error) => {
				// 後始末に失敗した場合には作業名と両方の原因を通知する。
				if let Err(cleanup) = discard(&output) {
					return Err(io::Error::other(format!(
						"{error}  {}  {cleanup}",
						work.display()
					)));
				}
				return Err(error);
			}
		};
		// 他のメモリを公開しない確定件数は、退避先の回収結果にかかわらず一度だけ加算する。
		self.progress.fetch_add(1, Ordering::Relaxed);
		// 確定済みの出力に対して失敗時の作業ファイル回収処理を適用しない。
		if let Some((old, saved)) = backup {
			discard(&old).map_err(|e| {
				io::Error::other(format!(
					"更新済み。退避先 {}  {e}",
					target.with_file_name(saved).display()
				))
			})?;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** output を name に改名して退避物を返します。確定失敗なら復元し、復元時の競合では両方を保持します。 */
	//------------------------------------------------------------------------------
	fn commit(
		&mut self,
		output: &File,
		name: &OsStr,
		target: &Path,
		previous: Option<&Stamp>,
	) -> io::Result<Option<(File, String)>> {
		// 追加時は上書きを禁止した改名で、検査後に出現した他者の項目も守る。
		let Some(expected) = previous else {
			check(self.cancel)?;
			rename_open_file(output, self.parent, name)?;
			return Ok(None);
		};
		let (old, stamp) = open(target, false, true)?;
		stamp.verify(expected)?;
		let saved = format!("{}.bak", work_name()?);
		check(self.cancel)?;
		// この退避から確定・復元までは中止せず、どちらかの完成品を元の名前に置く。
		rename_open_file(&old, self.parent, OsStr::new(&saved))?;
		// 確定が競合した場合も、他者が作成した同名ファイルを上書きしない。
		if let Err(error) = rename_open_file(output, self.parent, name) {
			// 復元失敗では元の内容が残った退避先を必ず知らせる。
			if let Err(restore) = rename_open_file(&old, self.parent, name) {
				return Err(io::Error::other(format!(
					"{error}  復元失敗 {restore}  退避先 {}",
					target.with_file_name(saved).display()
				)));
			}
			return Err(error);
		}
		Ok(Some((old, saved)))
	}
}

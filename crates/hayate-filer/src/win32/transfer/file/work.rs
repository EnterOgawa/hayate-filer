//------------------------------------------------------------------------------
/*!
 * - ファイル: work.rs
 * - 概要: 転送時に所有した作業ファイルの回収と、同期の読み戻し用ハンドルの照合を行います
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

use std::fs::File;
use std::io;
use std::os::windows::{
	fs::OpenOptionsExt,
	io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::path::Path;

use windows_sys::Win32::{Foundation::INVALID_HANDLE_VALUE, Storage::FileSystem as win};

//------------------------------------------------------------------------------
/**
 * 作成時の output を削除予約して閉じ、元の cause を返します。path は診断にだけ使います。
 * 読取専用属性を引き継いだ場合もハンドルで回収を試み、失敗時は作業名と両方の原因を返します
 */
//------------------------------------------------------------------------------
pub(super) fn cleanup_error(output: OwnedHandle, path: &Path, cause: io::Error) -> io::Error {
	let info = win::FILE_DISPOSITION_INFO { DeleteFile: true };
	// SAFETY: 転送が戻った後の所有ハンドルと初期化済みの削除要求を同期呼び出し中だけ貸す
	let deleted = unsafe {
		win::SetFileInformationByHandle(
			output.as_raw_handle(),
			win::FileDispositionInfo,
			(&raw const info).cast(),
			size_of::<win::FILE_DISPOSITION_INFO>() as u32,
		)
	};
	// 通常の削除予約で回収できれば、元の中止・失敗理由を維持する
	if deleted != 0 {
		return cause;
	}
	let cleanup = io::Error::last_os_error();
	// 読取専用の場合も、属性を変更せずに作成時の同じハンドルだけで削除を要求する
	if cleanup.kind() == io::ErrorKind::PermissionDenied {
		let extended = win::FILE_DISPOSITION_INFO_EX {
			Flags: win::FILE_DISPOSITION_FLAG_DELETE
				| win::FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
		};
		// SAFETY: 所有ハンドルを維持し、拡張要求の初期化済みの全体を指定する
		let removed = unsafe {
			win::SetFileInformationByHandle(
				output.as_raw_handle(),
				win::FileDispositionInfoEx,
				(&raw const extended).cast(),
				size_of::<win::FILE_DISPOSITION_INFO_EX>() as u32,
			)
		};
		// 拡張要求に対応しない共有では、通常の削除が拒否された原因を優先する
		if removed != 0 {
			return cause;
		}
	}
	combined_error(path, cause, cleanup)
}

//------------------------------------------------------------------------------
/** path の操作と回収の失敗を併記し、通信断では照合用の作業名も返します */
//------------------------------------------------------------------------------
pub(super) fn combined_error(path: &Path, cause: io::Error, cleanup: io::Error) -> io::Error {
	let detail = format!(
		"{cause}（作業ファイル {} の削除失敗: {cleanup}）",
		path.display()
	);
	if super::transient(&cause)
		|| (cause.raw_os_error()
			== Some(windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER as i32)
			&& super::transient(&cleanup))
	{
		io::Error::new(
			cleanup.kind(),
			super::UncertainCommit(detail, Some(path.to_owned())),
		)
	} else {
		io::Error::new(cleanup.kind(), detail)
	}
}

//------------------------------------------------------------------------------
/**
 * 非同期 I/O 用の output から同期ワーカー用の読み書き・改名ハンドルに持ち替えます。
 * 作成した実体を離さずに path を開き、照合できない場合は他者の項目を変更せず作業名を返します
 */
//------------------------------------------------------------------------------
pub(super) fn open_for_sync(output: OwnedHandle, path: &Path) -> io::Result<File> {
	// SAFETY: 所有する作成時のハンドルから、実体だけを保持する独立した同期ハンドルを取得する
	let handle = unsafe {
		win::ReOpenFile(
			output.as_raw_handle(),
			win::FILE_READ_ATTRIBUTES,
			win::FILE_SHARE_READ | win::FILE_SHARE_WRITE | win::FILE_SHARE_DELETE,
			win::FILE_FLAG_OPEN_REPARSE_POINT,
		)
	};
	// 属性用ハンドルが得られないときは、作成時の所有権があるうちに回収する
	if handle == INVALID_HANDLE_VALUE {
		return Err(cleanup_error(output, path, io::Error::last_os_error()));
	}
	// SAFETY: 成功した ReOpenFile が返した同期ハンドルの解放責任を一度だけ File へ移す
	let owner = unsafe { File::from_raw_handle(handle) };
	// 作成時の排他を解いた後も owner により ID の再利用を防ぎ、検証後にワーカーで閉じる
	drop(output);
	open_matching(&owner, path)
		.map_err(|e| io::Error::new(e.kind(), format!("作業ファイル {}  {e}", path.display())))
}

//------------------------------------------------------------------------------
/**
 * path 自体を排他で開き、保持中の owner と実体が一致する単独リンクの通常ファイルだけを返します。
 * 取得不能・再解析ポイント・差し替え時には開いたハンドルを閉じるだけで、削除も確定もしません
 */
//------------------------------------------------------------------------------
fn open_matching(owner: &File, path: &Path) -> io::Result<File> {
	let output = File::options()
		.access_mode(win::FILE_GENERIC_READ | win::FILE_GENERIC_WRITE | win::DELETE)
		.share_mode(0)
		.custom_flags(win::FILE_FLAG_OPEN_REPARSE_POINT)
		.open(path)?;
	// 同名・同内容の別ファイルも競合として扱う
	if identity(owner)? != identity(&output)? {
		return Err(io::ErrorKind::AlreadyExists.into());
	}
	Ok(output)
}

//------------------------------------------------------------------------------
/**
 * 借用した file が単独の通常ファイルであれば、同期の差分確認と同じボリューム番号・ファイル番号を返します。
 * 共有が FileIdInfo に未対応でもこの照合を使い、無効な番号や取得失敗では確定も回収もしません
 */
//------------------------------------------------------------------------------
pub(super) fn identity(file: &File) -> io::Result<[u32; 3]> {
	let mut info = win::BY_HANDLE_FILE_INFORMATION::default();
	// SAFETY: File が保持する有効なハンドルと書き込める構造体全体を同期呼び出し中だけ貸す
	if unsafe { win::GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
		return Err(io::Error::last_os_error());
	}
	// 別名やリンクを通した書き換えと、無効な番号同士の一致を認めない
	if info.dwFileAttributes
		& (win::FILE_ATTRIBUTE_DEVICE
			| win::FILE_ATTRIBUTE_DIRECTORY
			| win::FILE_ATTRIBUTE_REPARSE_POINT)
		!= 0
		|| info.nNumberOfLinks > 1
		|| (info.nFileIndexLow == 0 && info.nFileIndexHigh == 0)
	{
		return Err(io::ErrorKind::AlreadyExists.into());
	}
	Ok([
		info.dwVolumeSerialNumber,
		info.nFileIndexHigh,
		info.nFileIndexLow,
	])
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: picker.rs
 * - 概要: サイト設定または秘密鍵の参照先を標準ダイアログで選びます。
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

use super::{Dialog, controls::*, wide};
use std::{ffi::OsString, io, os::windows::ffi::OsStringExt, path::PathBuf};
use windows_sys::Win32::UI::Controls::Dialogs as dlg;

//------------------------------------------------------------------------------
/** UI スレッドでパスだけを受け取ります。取消は未選択、作成失敗はエラーとし既存の入力を保持します。 */
//------------------------------------------------------------------------------
pub(super) fn choose(dialog: &Dialog, id: usize) -> io::Result<Option<PathBuf>> {
	select(
		dialog.active_window(),
		id,
		if id == EXPORT {
			dialog.t.ftp_export_title
		} else {
			dialog.t.ftp_choose
		},
	)
}

//------------------------------------------------------------------------------
/** UI スレッドで owner の用途 id に対応するファイルを選び、取消時は None を返します。ファイルは変更しません。 */
//------------------------------------------------------------------------------
pub(super) fn select(
	owner: windows_sys::Win32::Foundation::HWND,
	id: usize,
	caption: &str,
) -> io::Result<Option<PathBuf>> {
	let mut path = vec![0u16; 32768];
	let save = id == EXPORT;
	let title = wide(&format!("{} — {}", caption, crate::TITLE));
	let filter = wide(match id {
		IMPORT => "FileZilla / HayateFiler (*.xml;*.ini)\0*.xml;*.ini\0",
		EXPORT => "HayateFiler (*.ini)\0*.ini\0",
		_ => "PuTTY / OpenSSH (*.ppk;*.key)\0*.ppk;*.key\0*.*\0*.*\0",
	});
	let extension = wide("ini");
	let mut file = dlg::OPENFILENAMEW {
		lStructSize: size_of::<dlg::OPENFILENAMEW>() as u32,
		hwndOwner: owner,
		lpstrTitle: title.as_ptr(),
		lpstrFilter: filter.as_ptr(),
		lpstrFile: path.as_mut_ptr(),
		nMaxFile: path.len() as u32,
		// エクスポート時に限り省略された拡張子を ini で補う。
		lpstrDefExt: if save {
			extension.as_ptr()
		} else {
			std::ptr::null()
		},
		Flags: dlg::OFN_EXPLORER
			| dlg::OFN_NOCHANGEDIR
			| dlg::OFN_PATHMUSTEXIST
			| dlg::OFN_HIDEREADONLY
			| dlg::OFN_DONTADDTORECENT
			// 保存には上書き確認を求め、読み込みには存在するファイルを指定させる。
			| if save {
				dlg::OFN_OVERWRITEPROMPT
			} else {
				dlg::OFN_FILEMUSTEXIST
			},
		..Default::default()
	};
	// SAFETY: ダイアログに渡す終端付き配列と出力領域は同期呼び出し中に保持します。
	unsafe {
		// 選択するファイルの用途に合わせて保存用と参照用のダイアログを使い分ける。
		let result = if save {
			dlg::GetSaveFileNameW(&mut file)
		} else {
			dlg::GetOpenFileNameW(&mut file)
		};
		// 未確定の出力バッファをパスに使う前に終了理由を調べる。
		if result == 0 {
			// 拡張エラーがなければ利用者の取消として入力を維持する。
			return if dlg::CommDlgExtendedError() == 0 {
				Ok(None)
			} else {
				Err(io::ErrorKind::Other.into())
			};
		}
	}
	let n = path
		.iter()
		.position(|&u| u == 0)
		.ok_or(io::ErrorKind::InvalidData)?;
	let path = PathBuf::from(OsString::from_wide(&path[..n]));
	// 登録情報を鍵ファイルや XML の名前で書き出さない。
	if save
		&& !path
			.extension()
			.is_some_and(|v| v.eq_ignore_ascii_case("ini"))
	{
		return Err(io::ErrorKind::InvalidInput.into());
	}
	Ok(Some(path))
}

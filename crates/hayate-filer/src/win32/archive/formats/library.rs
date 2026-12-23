//------------------------------------------------------------------------------
/*!
 * - ファイル: library.rs
 * - 概要: Windows の書庫ライブラリを System32 から読み込みます。
 * - バージョン: 01.00.00
 * - 作成日: 2026/12/17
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

use std::{ffi::CStr, io, ptr};

use windows_sys::Win32::{
	Foundation::{FreeLibrary, HMODULE},
	System::{
		LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
		SystemInformation::GetSystemDirectoryW,
	},
};

/// 書庫操作を開始したワーカーで所有し、すべての関数呼び出しを終えてから解放する DLL です。
pub(in super::super) struct Library {
	/// LoadLibraryExW で取得した NULL 以外のモジュールハンドルです。
	handle: HMODULE,
}

// 呼び出し側の unsafe ブロックで libarchive 3 の関数名と C ABI の対応を保証する。
macro_rules! symbol {
	($library:expr, $name:expr, $signature:ty $(,)?) => {
		std::mem::transmute::<unsafe extern "system" fn() -> isize, $signature>(
			$library.get($name)?,
		)
	};
}

pub(in super::super) use symbol;

impl Library {
	//------------------------------------------------------------------------------
	/** System32 の絶対パスで DLL を読み込み、対応する ABI のときだけ所有権を返します。 */
	//------------------------------------------------------------------------------
	pub(in super::super) fn load() -> io::Result<Self> {
		// 同名のモジュールが既に読み込まれていても、OS が返すシステムフォルダを指定する。
		const CAPACITY: u32 = 32768;
		let mut path = vec![0u16; CAPACITY as usize];
		// SAFETY: 呼び出しの間、CAPACITY 個の UTF-16 コード単位を書き込める。
		let length = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), CAPACITY) };
		// 取得失敗時に相対パスへ切り替えない。
		if length == 0 {
			return Err(io::Error::last_os_error());
		}
		// バッファ不足では終端を含む必要長が返り、有効なパスは得られない。
		if length >= CAPACITY {
			return Err(io::ErrorKind::InvalidData.into());
		}
		path.truncate(length as usize);
		path.extend(r"\archiveint.dll".encode_utf16().chain([0]));

		// SAFETY: 終端付き絶対パスは呼び出し中有効。依存 DLL の検索も System32 に限る。
		let handle =
			unsafe { LoadLibraryExW(path.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
		// DLL がない OS では、他のディレクトリの同名 DLL を探さず操作を中止する。
		if handle.is_null() {
			let error = io::Error::last_os_error();
			return Err(io::Error::new(
				io::ErrorKind::Unsupported,
				format!("Windows の archiveint.dll が利用できません。{error}"),
			));
		}

		let library = Self { handle };
		// SAFETY: archive_version_number は引数なしで int を返す。呼び出し中は DLL を保持する。
		let number = unsafe {
			symbol!(
				library,
				c"archive_version_number",
				unsafe extern "C" fn() -> i32
			)()
		};
		// ファイル種別の戻り値など libarchive 3 専用の型を別の ABI へ適用しない。
		if number / 1_000_000 != 3 {
			return Err(io::ErrorKind::Unsupported.into());
		}
		Ok(library)
	}

	//------------------------------------------------------------------------------
	/** 指定の関数のアドレスを DLL の存続中に限り利用できる形で返し、未提供ならエラーにします。 */
	//------------------------------------------------------------------------------
	pub(in super::super) fn get(
		&self,
		name: &CStr,
	) -> io::Result<unsafe extern "system" fn() -> isize> {
		// SAFETY: 所有中の DLL と、この呼び出し中有効な NUL 終端のシンボル名を渡す。
		unsafe { GetProcAddress(self.handle, name.as_ptr().cast()) }.ok_or_else(|| {
			let error = io::Error::last_os_error();
			io::Error::new(
				io::ErrorKind::Unsupported,
				format!("archiveint.dll の関数 {name:?} を利用できません。{error}"),
			)
		})
	}
}

impl Drop for Library {
	//------------------------------------------------------------------------------
	/** 失敗経路を含め、取得したモジュールの参照を所有ワーカーで一度だけ解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 解放済み・借用のハンドルは格納せず、DLL を使用する処理は既に終了している。
		unsafe { FreeLibrary(self.handle) };
	}
}

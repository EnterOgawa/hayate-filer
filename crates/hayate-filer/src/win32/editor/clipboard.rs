//------------------------------------------------------------------------------
/*!
 * - ファイル: clipboard.rs
 * - 概要: 編集画面の Unicode クリップボードを読み書きし、矩形選択の有無を伝えます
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

use std::{io, mem, ptr, slice};

use windows_sys::Win32::{
	Foundation::{GlobalFree, HGLOBAL, HWND},
	System::{
		DataExchange::{
			CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable,
			OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
		},
		Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
		Ole::CF_UNICODETEXT,
	},
};
use windows_sys::core::w;

// 終端を含む UTF-16 の転送上限（バイト）
const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_UNITS: usize = MAX_BYTES / size_of::<u16>();
const UNICODE_TEXT: u32 = CF_UNICODETEXT as u32;
const CR: u16 = b'\r' as u16;
const LF: u16 = b'\n' as u16;

/// 開いたスレッドで閉じるまで、クリップボードの使用権を保持します
struct Clipboard;

impl Drop for Clipboard {
	//------------------------------------------------------------------------------
	/** 開くことに成功したクリップボードを同じスレッドで閉じます */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: open に成功した場合だけ同じ UI スレッドで一度だけ実行する
		unsafe { CloseClipboard() };
	}
}

/// OS の移動可能メモリを、クリップボードに移譲するまで所有します
struct Block(
	/// 移譲後はヌルとし、所有者による解放の対象から外します
	HGLOBAL,
);

impl Drop for Block {
	//------------------------------------------------------------------------------
	/** 移譲していない、解錠済みの割り当てを解放します */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// 失敗経路で未転送のメモリだけを解放する
		if !self.0.is_null() {
			// SAFETY: 自分で取得し、OS へ移譲していない解錠済みの領域を一度だけ解放する
			unsafe { GlobalFree(self.0) };
		}
	}
}

/// 移動可能な領域の位置を一時的に固定します
struct Lock(
	/// ロックに成功した領域のハンドルです。領域自体は所有しません
	HGLOBAL,
);

impl Drop for Lock {
	//------------------------------------------------------------------------------
	/** 成功したロック一件を、領域の解放やクリップボードを閉じる前に解除します */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 対応する GlobalLock が成功した有効なハンドルを渡す
		unsafe { GlobalUnlock(self.0) };
	}
}

//------------------------------------------------------------------------------
/** owner を所有する UI スレッドで開き、使用中などの場合は待機せずエラーを返します */
//------------------------------------------------------------------------------
fn open(owner: HWND) -> io::Result<Clipboard> {
	// SAFETY: 有効な編集画面を所有する UI スレッドから呼ぶ
	if unsafe { OpenClipboard(owner) } == 0 {
		return Err(io::Error::other(format!(
			"OpenClipboard: {}",
			io::Error::last_os_error()
		)));
	}
	Ok(Clipboard)
}

//------------------------------------------------------------------------------
/** 他のエディターと共通の矩形選択形式の識別子を取得し、登録できない場合はエラーを返します */
//------------------------------------------------------------------------------
fn column_format() -> io::Result<u32> {
	// SAFETY: コンパイル時に作成された NUL 終端済みの形式名を渡す
	let format = unsafe { RegisterClipboardFormatW(w!("MSDEVColumnSelect")) };
	// 有効な形式番号だけを使用する
	if format == 0 {
		return Err(io::Error::other(format!(
			"RegisterClipboardFormat: {}",
			io::Error::last_os_error()
		)));
	}
	Ok(format)
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで owner に対して読み取りを開始し、Unicode 本文と矩形選択の有無を返します。
 * 改行は受け取った形式を維持します。使用中、形式不正、上限超過の場合はエラーを返します。
 * 成否にかかわらず OS 所有のクリップボードの内容は変更しません
 */
//------------------------------------------------------------------------------
pub(super) fn read(owner: HWND) -> io::Result<(String, bool)> {
	let marker = column_format()?;
	let _clipboard = open(owner)?;
	// SAFETY: 開いている間にテキストとして取得可能な形式があるか照会する
	if unsafe { IsClipboardFormatAvailable(UNICODE_TEXT) } == 0 {
		return Err(io::Error::new(
			io::ErrorKind::NotFound,
			"クリップボードにテキストがありません。",
		));
	}
	// SAFETY: このスレッドで開いている間だけハンドルを借りる
	let data = unsafe { GetClipboardData(UNICODE_TEXT) };
	// テキストが取得できなかった場合は領域を参照しない
	if data.is_null() {
		return Err(io::Error::last_os_error());
	}
	// SAFETY: CF_UNICODETEXT のデータハンドルで、クリップボードを閉じていない
	let size = unsafe { GlobalSize(data) };
	// 不正なサイズと、処理の上限を超える内容をロック前に除外する
	if !(size_of::<u16>()..=MAX_BYTES).contains(&size) {
		return Err(io::Error::new(
			io::ErrorKind::InvalidData,
			"クリップボードのテキストサイズが範囲外です。",
		));
	}
	// SAFETY: 有効な UTF-16 用のグローバルメモリを借りてロックする
	let source = unsafe { GlobalLock(data) };
	// ロックに失敗したポインターを参照しない
	if source.is_null() {
		return Err(io::Error::last_os_error());
	}
	let _lock = Lock(data);
	// SAFETY: GlobalLock は整列済みの領域を返す。上限内の実サイズを単位幅で切り捨て、
	// ロックとクリップボードを維持したまま UTF-16 の範囲だけを共有借用する
	let units = unsafe { slice::from_raw_parts(source.cast::<u16>(), size / size_of::<u16>()) };
	// 確保範囲内で終端が見つからない形式は受け付けない
	let Some(end) = units.iter().position(|&unit| unit == 0) else {
		return Err(io::Error::new(
			io::ErrorKind::InvalidData,
			"クリップボードのテキストに終端がありません。",
		));
	};
	let text = String::from_utf16(&units[..end])
		.map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
	// SAFETY: 形式番号のみを OS に渡し、マーカー本体は取得しない
	let rect = unsafe { IsClipboardFormatAvailable(marker) } != 0;
	Ok((text, rect))
}

//------------------------------------------------------------------------------
/** text を CRLF と終端を含む UTF-16 へ変換します。埋込み NUL と上限超過はエラーです */
//------------------------------------------------------------------------------
fn encode(text: &str) -> io::Result<Vec<u16>> {
	let mut input = text.encode_utf16().peekable();
	let mut result = Vec::new();
	// 既存の CRLF は一組と数え、すべての行区切りを Windows のテキスト形式へそろえる
	while let Some(unit) = input.next() {
		match unit {
			0 => {
				return Err(io::Error::new(
					io::ErrorKind::InvalidInput,
					"クリップボードのテキストに NUL を含められません。",
				));
			}
			CR | LF => {
				// CR の直後の LF が同じ行区切りなら、重複して出力しない
				if unit == CR {
					input.next_if_eq(&LF);
				}
				result.extend_from_slice(&[CR, LF]);
			}
			_ => result.push(unit),
		}
		// 終端を格納する一単位を残す
		if result.len() >= MAX_UNITS {
			return Err(io::Error::new(
				io::ErrorKind::InvalidInput,
				"クリップボードへ送るテキストが大きすぎます。",
			));
		}
	}
	result.push(0);
	Ok(result)
}

//------------------------------------------------------------------------------
/** units を OS が受領できる移動可能メモリへ複製し、失敗時は確保した領域を解放します */
//------------------------------------------------------------------------------
fn allocate(units: &[u16]) -> io::Result<Block> {
	// SAFETY: クリップボードが所有できる形式で、渡されたスライスと同じバイト数を確保する
	let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, mem::size_of_val(units)) };
	// メモリの確保に失敗した場合はポインターを取得しない
	if handle.is_null() {
		return Err(io::Error::last_os_error());
	}
	let block = Block(handle);
	// SAFETY: 直前に確保した領域を自スレッドでロックする
	let destination = unsafe { GlobalLock(handle) };
	// ロックに失敗した場合は領域の所有者が解放する
	if destination.is_null() {
		return Err(io::Error::last_os_error());
	}
	let _lock = Lock(handle);
	// SAFETY: ロック中の書き込み可能な領域と借用元は別個で、コピー要素数は確保済みの範囲内
	unsafe { ptr::copy_nonoverlapping(units.as_ptr(), destination.cast(), units.len()) };
	Ok(block)
}

#[expect(
	clippy::tabs_in_doc_comments,
	reason = "規約第8章のブロック形式の関数契約に rustfmt がタブを挿入するため"
)]
impl Clipboard {
	//------------------------------------------------------------------------------
	/**
	 * 開いて空にしたクリップボードに形式と領域を渡します。
	 * 転送に成功すると所有権を OS へ移します。失敗時は block の所有領域を解放します
	 */
	//------------------------------------------------------------------------------
	fn transfer(&self, format: u32, mut block: Block) -> io::Result<()> {
		// SAFETY: 同じスレッドで開いて空にした状態で、解錠済みの移動可能メモリを渡す
		if unsafe { SetClipboardData(format, block.0) }.is_null() {
			return Err(io::Error::other(format!(
				"SetClipboardData: {}",
				io::Error::last_os_error()
			)));
		}
		block.0 = ptr::null_mut();
		Ok(())
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで owner のクリップボードに text を設定し、rect が真なら矩形形式も伝えます。
 * 本文とマーカーの確保に失敗した場合は既存のクリップボードを保持します。
 * 内容の消去後は転送済みの形式が残ります。呼び出し側は成功を確認してから切り取りを確定します
 */
//------------------------------------------------------------------------------
pub(super) fn write(owner: HWND, text: &str, rect: bool) -> io::Result<()> {
	let text = allocate(&encode(text)?)?;
	// 遅延描画を使わずに、形式の存在を示すメモリも消去前に用意する
	let marker = if rect {
		Some((column_format()?, allocate(&[0])?))
	} else {
		None
	};
	let clipboard = open(owner)?;
	// SAFETY: 有効な owner を指定して開き、設定する領域をすべて確保済み
	if unsafe { EmptyClipboard() } == 0 {
		return Err(io::Error::other(format!(
			"EmptyClipboard: {}",
			io::Error::last_os_error()
		)));
	}
	clipboard.transfer(UNICODE_TEXT, text)?;
	// 通常テキストが有効になってから他のエディターへ矩形形式も伝える
	if let Some((format, block)) = marker {
		clipboard.transfer(format, block)?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** コピー元がシェルで提供した実ファイルのパスだけを複製します。切り取りでも原本は削除しません */
//------------------------------------------------------------------------------
pub(super) fn files(owner: HWND) -> io::Result<Vec<std::path::PathBuf>> {
	use std::{ffi::OsString, os::windows::ffi::OsStringExt};
	use windows_sys::Win32::{System::Ole::CF_HDROP, UI::Shell::DragQueryFileW};
	let _guard = open(owner)?;
	// SAFETY: 開いている期間内だけ HDROP を借用し、各パスは終端分を含めて確保する
	unsafe {
		if IsClipboardFormatAvailable(CF_HDROP as u32) == 0 {
			return Ok(Vec::new());
		}
		let h = GetClipboardData(CF_HDROP as u32);
		if h.is_null() {
			return Err(io::Error::last_os_error());
		}
		let count = DragQueryFileW(h, u32::MAX, ptr::null_mut(), 0);
		if !(1..=256).contains(&count) {
			return Err(io::Error::other("添付は一度に256件までです。"));
		}
		let mut paths = Vec::new();
		for i in 0..count {
			let n = DragQueryFileW(h, i, ptr::null_mut(), 0);
			if !(1..=32767).contains(&n) {
				return Err(io::ErrorKind::InvalidData.into());
			}
			let mut buf = vec![0; n as usize + 1];
			if DragQueryFileW(h, i, buf.as_mut_ptr(), n + 1) != n {
				return Err(io::ErrorKind::InvalidData.into());
			}
			paths.push(OsString::from_wide(&buf[..n as usize]).into());
		}
		Ok(paths)
	}
}

//------------------------------------------------------------------------------
/** owner の貼り付け操作で画像形式があれば複製します。形式がなければ None、失敗時はロックを解除して返します */
//------------------------------------------------------------------------------
pub(super) fn dib(owner: HWND) -> io::Result<Option<Vec<u8>>> {
	let _clipboard = open(owner)?;
	let mut format = windows_sys::Win32::System::Ole::CF_DIB as u32;
	// SAFETY: クリップボードを開いた状態で有効な確保範囲をロックし、解除前にコピーを終える
	unsafe {
		if IsClipboardFormatAvailable(format) == 0 {
			format = RegisterClipboardFormatW(w!("PNG"));
			if format == 0 || IsClipboardFormatAvailable(format) == 0 {
				return Ok(None);
			}
		}
		let data = GetClipboardData(format);
		if data.is_null() {
			return Err(io::Error::last_os_error());
		}
		let size = GlobalSize(data);
		if !(40..=MAX_BYTES).contains(&size) {
			return Err(io::Error::other("画像のサイズが範囲外です。"));
		}
		let source = GlobalLock(data);
		if source.is_null() {
			return Err(io::Error::last_os_error());
		}
		let _lock = Lock(data);
		Ok(Some(
			slice::from_raw_parts(source.cast::<u8>(), size).to_vec(),
		))
	}
}

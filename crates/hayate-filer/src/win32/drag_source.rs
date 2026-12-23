//------------------------------------------------------------------------------
/*!
 * - ファイル: drag_source.rs
 * - 概要: 確定したパスを OLE のドラッグまたはクリップボードで渡します。
 * - バージョン: 01.01.00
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

use std::{
	ffi::c_void,
	io,
	mem::offset_of,
	os::windows::ffi::OsStrExt,
	path::PathBuf,
	ptr::{null, null_mut},
};
use windows_sys::{
	Win32::{
		Foundation::{DRAGDROP_S_CANCEL, HGLOBAL, HWND},
		System::{
			Com::{DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL},
			DataExchange::RegisterClipboardFormatW,
			Memory::{GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock},
			Ole::{
				CF_HDROP, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE, OleSetClipboard,
				ReleaseStgMedium,
			},
		},
		UI::Shell::{CFSTR_PREFERREDDROPEFFECT, DROPFILES, SHCreateDataObject, SHDoDragDrop},
	},
	core::{BOOL, GUID, HRESULT, IUnknown_Vtbl},
};

use super::shell_menu::{Interface, check, interface};

/// Windows SDK の IDataObject のインターフェイス識別子です。
const IID_DATA_OBJECT: GUID = GUID::from_u128(0x0000010e_0000_0000_c000_000000000046);

/// SDK の IDataObject の先頭から SetData までの関数表です。
#[repr(C)]
struct DataTable {
	/// 同じ STA 内で参照を解放するための共通部分です。
	unknown: IUnknown_Vtbl,
	/// 渡したデータを受信側の形式で取得します。
	get: unsafe extern "system" fn(*mut c_void, *mut FORMATETC, *mut STGMEDIUM) -> HRESULT,
	/// GetDataHere、QueryGetData、GetCanonicalFormatEtc は呼び出しません。
	unused: [*const c_void; 3],
	/// 指定した形式のデータと解放責任を引き渡します。
	set: unsafe extern "system" fn(*mut c_void, *mut FORMATETC, *mut STGMEDIUM, BOOL) -> HRESULT,
}

const _: () = {
	assert!(offset_of!(DataTable, get) == 3 * size_of::<*const c_void>());
	assert!(offset_of!(DataTable, set) == 7 * size_of::<*const c_void>());
};

/// 受け渡し前の媒体を所有し、途中失敗でもメモリを回収します。
struct Medium(
	/// TYMED_HGLOBAL の媒体です。
	STGMEDIUM,
);

impl Drop for Medium {
	//--------------------------------------------------------------------------
	/** 所有権を移していない媒体だけを同じ STA 上で解放します。 */
	//--------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: ロックを解除した自分の媒体で、他の所有者は存在しない。
		unsafe { ReleaseStgMedium(&mut self.0) };
	}
}

/// 書き込み中だけ保持する媒体のロックです。
struct Lock(
	/// 媒体が所有し、GlobalLock に成功したハンドルです。
	HGLOBAL,
);

impl Drop for Lock {
	//--------------------------------------------------------------------------
	/** ロック取得に対応する一回分を、媒体の解放や譲渡より先に戻します。 */
	//--------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 対応する GlobalLock に成功し、書き込み先の使用を終了している。
		unsafe { GlobalUnlock(self.0) };
	}
}

//------------------------------------------------------------------------------
/**
 * OLE 初期化済みの UI スレッドで、コピーだけを許可した左ボタンドラッグを開始します。
 *
 * # Arguments
 *
 * - `list` はドラッグ元の生存中の一覧です。OLE のメッセージ配送が再入する間も保持します。
 * - `paths` は開始時に選択を確定した絶対パスです。受け渡し用の媒体へ複製します。
 *
 * # Returns
 *
 * コピーとしてドロップが受理されたときだけ true を返します。コピーの完了は受信側が管理します。
 * 取り消しや対象外の場所での解放は false です。
 *
 * # Errors
 *
 * 入力、媒体の準備、OLE の失敗を返します。送信側は元のファイルやクリップボードを変更しません。
 */
//------------------------------------------------------------------------------
pub(super) fn start(list: HWND, paths: &[PathBuf]) -> io::Result<bool> {
	let data = data_object(paths, DROPEFFECT_COPY)?;
	let mut effect = DROPEFFECT_NONE;
	// SAFETY: 同一 STA の所有参照を同期呼び出し中保持する。NULL はシェル標準の IDropSource を選ぶ。
	// OLE のメッセージ配送中に一覧データを再び借用せず、渡すのは独立した媒体だけとする。
	let status =
		unsafe { SHDoDragDrop(list, data.raw(), null_mut(), DROPEFFECT_COPY, &mut effect) };
	// Esc とボタン解放時の取り消しはエラー表示の対象にしない。
	match check(status) {
		Ok(()) => Ok(status != DRAGDROP_S_CANCEL && effect == DROPEFFECT_COPY),
		Err(err) if err.kind() == io::ErrorKind::Interrupted => Ok(false),
		Err(err) => Err(err),
	}
}

//------------------------------------------------------------------------------
/** paths の全件を含む Unicode DROPFILES のバイト数を返します。空、相対パス、途中の NUL、桁あふれは拒否します。 */
//------------------------------------------------------------------------------
fn file_bytes(paths: &[PathBuf]) -> io::Result<usize> {
	// 空の選択からドラッグを開始しない。
	if paths.is_empty() {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	// 各パスの終端とは別に一覧全体の終端を一つ用意する。
	let mut size = size_of::<DROPFILES>() + size_of::<u16>();
	// 一件でも無効なら部分的なファイル一覧を作らずに終了する。
	for path in paths {
		// ファイルシステムを参照せず、文字列の境界とパスの形式だけを確認する。
		if !path.is_absolute() || path.as_os_str().as_encoded_bytes().contains(&0) {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		size = path
			.as_os_str()
			.encode_wide()
			.count()
			.checked_add(1)
			.and_then(|units| units.checked_mul(size_of::<u16>()))
			.and_then(|bytes| size.checked_add(bytes))
			.filter(|&total| total <= isize::MAX as usize)
			.ok_or(io::ErrorKind::InvalidInput)?;
	}
	Ok(size)
}

//------------------------------------------------------------------------------
/**
 * 専用 STA から複数の親を持つ paths を一括でクリップボードに渡します。
 * cut のときだけ移動を指定し、元のファイルは貼り付け先が処理するまで変えません。
 * 取得失敗時は一部だけを公開せず、成功時は同じ STA の終了処理で遅延描画を確定します。
 */
//------------------------------------------------------------------------------
pub(super) fn clipboard(paths: &[PathBuf], cut: bool) -> io::Result<()> {
	// 通常コピーで元を削除しないよう、切り取りのときだけ移動を指定する。
	let effect = if cut {
		DROPEFFECT_MOVE
	} else {
		DROPEFFECT_COPY
	};
	let data = data_object(paths, effect)?;
	// SAFETY: OLE 初期化済みの同じ STA が有効な IDataObject を貸し、成功時は OLE が別の参照を持つ。
	check(unsafe { OleSetClipboard(data.raw()) })
}

//------------------------------------------------------------------------------
/** paths を CF_HDROP と推奨効果 effect で供給します。失敗時には初期化中の参照と媒体を解放します。 */
//------------------------------------------------------------------------------
fn data_object(paths: &[PathBuf], effect: u32) -> io::Result<Interface<DataTable>> {
	let size = file_bytes(paths)?;
	let mut raw = null_mut();
	// SAFETY: PIDL を一件も渡さず、空の IDataObject の一参照をこの STA で受け取る。
	let status =
		unsafe { SHCreateDataObject(null(), 0, null(), null_mut(), &IID_DATA_OBJECT, &mut raw) };
	// SAFETY: IID_DATA_OBJECT の宣言と DataTable のスロットを一致させている。
	let data = unsafe { interface::<DataTable>(status, raw) }?;
	// SAFETY: SDK 定義の終端付き静的文字列を渡す。形式の登録だけでクリップボードには書き込まない。
	let preferred = unsafe { RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT) };
	// 推奨効果の登録ができないときは不完全なデータを送らない。
	if preferred == 0 {
		return Err(io::Error::last_os_error());
	}
	set_data(&data, CF_HDROP, size, |bytes| {
		// ゼロ初期化されたヘッダーには名前の開始位置と Unicode 指定だけを書き込む。
		let header = size_of::<DROPFILES>();
		let wide = offset_of!(DROPFILES, fWide);
		bytes[..4].copy_from_slice(&(header as u32).to_le_bytes());
		bytes[wide..wide + 4].copy_from_slice(&1i32.to_le_bytes());
		let names = paths
			.iter()
			.flat_map(|path| path.as_os_str().encode_wide().chain([0]));
		// 終端付きパスを順に入れ、最後のゼロ一文字分は一覧全体の終端として残す。
		for (slot, unit) in bytes[header..].as_chunks_mut::<2>().0.iter_mut().zip(names) {
			slot.copy_from_slice(&unit.to_le_bytes());
		}
	})?;
	let format = u16::try_from(preferred).map_err(|_| io::ErrorKind::InvalidData)?;
	set_data(&data, format, size_of::<u32>(), |bytes| {
		bytes.copy_from_slice(&effect.to_le_bytes());
	})?;
	Ok(data)
}

//------------------------------------------------------------------------------
/** format の可動グローバルメモリを要求する情報です。画像機器の指定や部分取得を行いません。 */
//------------------------------------------------------------------------------
fn request(format: u16) -> FORMATETC {
	FORMATETC {
		cfFormat: format,
		ptd: null_mut(),
		dwAspect: DVASPECT_CONTENT,
		lindex: -1,
		tymed: TYMED_HGLOBAL as u32,
	}
}

//------------------------------------------------------------------------------
/** data の format 用に size バイトをゼロ初期化し、fill の書き込み後に媒体を譲渡します。失敗時は自分で解放します。 */
//------------------------------------------------------------------------------
fn set_data(
	data: &Interface<DataTable>,
	format: u16,
	size: usize,
	fill: impl FnOnce(&mut [u8]),
) -> io::Result<()> {
	// SAFETY: 呼び出し側が検査したバイト数を指定して可動媒体を確保する。
	let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, size) };
	// 確保できなければデータオブジェクトを変更しない。
	if handle.is_null() {
		return Err(io::Error::last_os_error());
	}
	let mut medium = Medium(STGMEDIUM {
		tymed: TYMED_HGLOBAL as u32,
		u: STGMEDIUM_0 { hGlobal: handle },
		pUnkForRelease: null_mut(),
	});
	{
		// SAFETY: 媒体が所有する未譲渡のハンドルを固定する。
		let pointer = unsafe { GlobalLock(handle) };
		// ロック失敗時は未使用の媒体を回収する。
		if pointer.is_null() {
			return Err(io::Error::last_os_error());
		}
		let _lock = Lock(handle);
		// SAFETY: ゼロ初期化済みで排他所有中の size バイトだけをロック中に貸す。
		fill(unsafe { std::slice::from_raw_parts_mut(pointer.cast::<u8>(), size) });
	}
	// SAFETY: 同じ STA が所有するオブジェクトに、形式に一致した解錠済みの媒体を渡す。
	let status = unsafe { (data.table().set)(data.raw(), &mut request(format), &mut medium.0, 1) };
	check(status)?;
	// SetData の成功で解放責任が IDataObject に移ったため呼び出し元では解放しない。
	std::mem::forget(medium);
	Ok(())
}

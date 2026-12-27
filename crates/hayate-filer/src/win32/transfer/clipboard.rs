//------------------------------------------------------------------------------
/*!
 * - ファイル: clipboard.rs
 * - 概要: 貼り付け開始時のクリップボードから、明示的なコピーの元パスを取得します
 * - バージョン: 01.03.00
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
 *
 * 備考: OLE 初期化済みの専用 STA 内で使用します。ファイルやクリップボードに書き込みません。
 */
//------------------------------------------------------------------------------

use std::{
	ffi::{OsString, c_void},
	io,
	mem::offset_of,
	os::windows::ffi::OsStringExt,
	path::PathBuf,
	ptr::null_mut,
	slice,
};

use windows_sys::Win32::{
	Foundation::{DV_E_FORMATETC, DV_E_TYMED, HGLOBAL},
	System::{
		Com::{DVASPECT_CONTENT, FORMATETC, STGMEDIUM, TYMED_HGLOBAL},
		DataExchange::{
			GetClipboardOwner, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
			RegisterClipboardFormatW,
		},
		Memory::{GlobalLock, GlobalSize, GlobalUnlock},
		Ole::{CF_HDROP, DROPEFFECT_COPY, DROPEFFECT_LINK, OleGetClipboard, ReleaseStgMedium},
	},
	UI::Shell::{
		CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORA, CFSTR_FILEDESCRIPTORW, CFSTR_FILENAMEMAPA,
		CFSTR_FILENAMEMAPW, CFSTR_PREFERREDDROPEFFECT, CFSTR_UNTRUSTEDDRAGDROP, DROPFILES,
	},
};
use windows_sys::core::{HRESULT, IUnknown_Vtbl, PCWSTR};

use super::super::shell_menu::{Interface, check, interface};

/// Windows SDK の `IDataObject` の先頭から `GetData` までの仮想関数表です
#[repr(C)]
struct DataObjectTable {
	/// 解放に使用する IUnknown の共通部分
	unknown: IUnknown_Vtbl,
	/// 指定の形式を呼び出し側が解放する媒体として取得します
	get_data: unsafe extern "system" fn(*mut c_void, *mut FORMATETC, *mut STGMEDIUM) -> HRESULT,
}

const _: () = assert!(offset_of!(DataObjectTable, get_data) == 3 * size_of::<*const c_void>());

/// `IDataObject::GetData` が返した媒体を同じ STA 上で所有します
struct Medium(
	/// COM が解放方法を管理する媒体と解放用の参照
	STGMEDIUM,
);

impl Drop for Medium {
	//------------------------------------------------------------------------------
	/** ロックが終了した媒体を COM が指定した解放手順で返します */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: GetData の成功時にだけ所有し、データの読み取りは終了している
		unsafe { ReleaseStgMedium(&mut self.0) };
	}
}

/// 媒体を読み取る間だけ、グローバルメモリのロックを一つ保持します
struct GlobalLockGuard(
	/// 借用のため、ロックの解除だけを担当するハンドル
	HGLOBAL,
);

impl Drop for GlobalLockGuard {
	//------------------------------------------------------------------------------
	/** 取得したロックを一つ解除し、メモリの解放は媒体の所有者に任せます */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: GlobalLock の成功時にだけ作成し、媒体の解放より先に破棄する
		unsafe { GlobalUnlock(self.0) };
	}
}

//------------------------------------------------------------------------------
/**
 * 明示的なコピーと移動の元パスを専用 STA で読み取ります
 *
 * # Arguments
 *
 * - `sequence`: 貼り付け要求を受理した時点のクリップボード通番
 *
 * # Returns
 *
 * `Some` は元の UTF-16 を保持する絶対パスの一覧と、移動指定の有無です。`None` はシェルの貼り付けを使う形式です
 *
 * # Errors
 *
 * クリップボードの差し替え、通番へのアクセス拒否、OLE の取得失敗を返します。
 * 途中のパスを返さず、クリップボードとファイルを変更しません
 */
//------------------------------------------------------------------------------
pub(super) fn sources(sequence: u32) -> io::Result<Option<(Vec<PathBuf>, bool)>> {
	check_sequence(sequence)?;
	let paths = read_sources();
	// 外部のデータ提供元の応答待ちにクリップボードが交代した場合は、委譲も行わない
	check_sequence(sequence)?;
	paths
}

//------------------------------------------------------------------------------
/**
 * `expected` を現在のクリップボード通番と照合します
 *
 * # Errors
 *
 * 通番を取得できない場合、または通番が変化した場合に失敗します
 */
//------------------------------------------------------------------------------
fn check_sequence(expected: u32) -> io::Result<()> {
	// SAFETY: 現在のウィンドウステーションの通番だけを取得する
	let current = unsafe { GetClipboardSequenceNumber() };
	// 通番を取得できない場合は、開始時の元データと照合できない
	if current == 0 {
		return Err(io::ErrorKind::PermissionDenied.into());
	}
	// 別の内容に差し替わった場合は、元データを読み替えない
	if current != expected {
		return Err(io::Error::other("Clipboard changed"));
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 所有元 pid が同じデスクトップに本体画面を持つか調べます。照会できない場合は外部扱いにします */
//------------------------------------------------------------------------------
fn filer_owner(pid: u32) -> bool {
	use windows_sys::Win32::UI::WindowsAndMessaging as wm;
	if pid == std::process::id() {
		return true;
	}
	let mut after = null_mut();
	// SAFETY: クラス名は静的な終端付き文字列。列挙する画面は借用し、所有元の番号だけを取得する
	unsafe {
		loop {
			after = wm::FindWindowExW(
				null_mut(),
				after,
				windows_sys::core::w!("HayateFiler.Main"),
				std::ptr::null(),
			);
			if after.is_null() {
				return false;
			}
			let mut candidate = 0;
			if wm::GetWindowThreadProcessId(after, &mut candidate) != 0 && candidate == pid {
				return true;
			}
		}
	}
}

//------------------------------------------------------------------------------
/**
 * OLE データから、コピーと移動が明示されたファイル一覧だけを取得します
 *
 * # Returns
 *
 * 本体間の実パス付きコピーは仮想形式が併記されても受け付けます。
 * 外部の仮想形式、シェル固有の指定付き項目、形式不明の項目は `None` を返します
 *
 * # Errors
 *
 * 形式の登録または媒体へのアクセスに失敗した場合にエラーを返します。
 * COM 参照と媒体は成功時と失敗時のどちらでも呼び出し元へ渡さず解放します
 */
//------------------------------------------------------------------------------
fn read_sources() -> io::Result<Option<(Vec<PathBuf>, bool)>> {
	// SAFETY: 形式の有無だけを取得し、クリップボードの遅延描画を要求しない
	let file_list = unsafe { IsClipboardFormatAvailable(u32::from(CF_HDROP)) } != 0;
	// ファイル一覧がない場合は既存のシェル操作へ渡す
	if !file_list {
		return Ok(None);
	}
	// 別の本体からの実ファイルのシェルコピーにも FileContents 等が併記される
	// 外部提供の仮想ファイルには手を付けず、名前変更と制限付き形式は所有者にかかわらず委譲する
	let mut owner_pid = 0;
	// SAFETY: 所有ウィンドウは借用し、同時に破棄された場合は所有者不明として扱う
	let owned = unsafe {
		let owner = GetClipboardOwner();
		!owner.is_null()
			&& windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
				owner,
				&mut owner_pid,
			) != 0
			&& filer_owner(owner_pid)
	};
	let virtual_formats = [
		CFSTR_FILEDESCRIPTORW,
		CFSTR_FILEDESCRIPTORA,
		CFSTR_FILECONTENTS,
	];
	// 付加された特殊形式を順に確認し、独自に扱えない形式があれば委譲する
	for name in [
		CFSTR_FILENAMEMAPW,
		CFSTR_FILENAMEMAPA,
		CFSTR_UNTRUSTEDDRAGDROP,
	]
	.into_iter()
	.chain(virtual_formats.into_iter().filter(|_| !owned))
	{
		// SAFETY: 配列の各定数は SDK が定義した静的な NUL 終端文字列
		let format = unsafe { register(name) }?;
		// SAFETY: この時点では Windows が公開した形式番号の有無だけを確認する
		let available = unsafe { IsClipboardFormatAvailable(u32::from(format)) } != 0;
		// 特殊形式を併記する提供元は、ファイル一覧があってもシェルに任せる
		if available {
			return Ok(None);
		}
	}

	// SAFETY: SDK が定義した静的な NUL 終端文字列を渡す
	let preferred = unsafe { register(CFSTR_PREFERREDDROPEFFECT) }?;
	// SAFETY: 変更や遅延描画を要求せず、形式の有無だけを取得する
	let has_effect = unsafe { IsClipboardFormatAvailable(u32::from(preferred)) } != 0;
	// 効果が未指定の場合はシェル側の既定動作を使う
	if !has_effect {
		return Ok(None);
	}
	let mut raw = null_mut();
	// SAFETY: 専用 STA で初期化済みの OLE に書き込み可能な出力先を渡す
	let status = unsafe { OleGetClipboard(&mut raw) };
	// SAFETY: OleGetClipboard が成功時に返す IDataObject の参照を所有型へ渡す
	let clipboard = unsafe { interface::<DataObjectTable>(status, raw) }?;
	// 移動指定のパスは表示先の照合だけに使い、実際の移動はシェルに委ねる
	let Some(moving) = read_format(&clipboard, preferred, |bytes| {
		if copy_effect(bytes).is_some() {
			return Some(false);
		}
		let effect = u32::from_le_bytes(bytes.first_chunk::<4>().copied()?);
		let movement = windows_sys::Win32::System::Ole::DROPEFFECT_MOVE;
		(effect == movement || effect == (movement | DROPEFFECT_LINK)).then_some(true)
	})?
	else {
		return Ok(None);
	};
	Ok(read_format(&clipboard, CF_HDROP, file_paths)?.map(|paths| (paths, moving)))
}

//------------------------------------------------------------------------------
/**
 * 既知のシェル形式名を登録し、`FORMATETC` 用の形式番号を返します
 *
 * # Arguments
 *
 * - `name`: SDK にある形式名のポインター
 *
 * # Errors
 *
 * 形式番号が得られない場合は Win32 エラーを返します
 *
 * # Safety
 *
 * `name` は終端まで読み取れる NUL 終端 UTF-16 文字列を指している必要があります
 */
//------------------------------------------------------------------------------
unsafe fn register(name: PCWSTR) -> io::Result<u16> {
	// SAFETY: 呼び出し元が有効な NUL 終端文字列を保証する
	let format = unsafe { RegisterClipboardFormatW(name) };
	// 0 は失敗時の戻り値であり、形式番号として扱わない
	if format == 0 {
		return Err(io::Error::last_os_error());
	}
	u16::try_from(format).map_err(|_| io::ErrorKind::InvalidData.into())
}

//------------------------------------------------------------------------------
/**
 * 指定形式の媒体を取得し、ロック中だけ解析処理に内容を貸し出します
 *
 * # Arguments
 *
 * - `clipboard`: 専用 STA が所有するクリップボードの COM 参照
 * - `format`: `TYMED_HGLOBAL` として要求する形式番号
 * - `parse`: 読み取った形式から所有する結果を返す解析処理
 *
 * # Returns
 *
 * 形式や正常なメモリが取得できない場合、または解析対象外の場合は `None` を返します
 *
 * # Errors
 *
 * データ取得時の OLE エラーを返します。取得済みのロックと媒体は同じ STA で解放します
 */
//------------------------------------------------------------------------------
fn read_format<T>(
	clipboard: &Interface<DataObjectTable>,
	format: u16,
	parse: impl FnOnce(&[u8]) -> Option<T>,
) -> io::Result<Option<T>> {
	let mut request = FORMATETC {
		cfFormat: format,
		ptd: null_mut(),
		dwAspect: DVASPECT_CONTENT,
		lindex: -1,
		tymed: TYMED_HGLOBAL as u32,
	};
	let mut output = STGMEDIUM::default();
	// SAFETY: 同じ STA の所有参照に、有効な要求と書き込み可能な出力を渡す
	let status =
		unsafe { (clipboard.table().get_data)(clipboard.raw(), &mut request, &mut output) };
	// 明示形式が提供されない場合はシェルの処理へ渡す
	if matches!(status, DV_E_FORMATETC | DV_E_TYMED) {
		return Ok(None);
	}
	check(status)?;
	let medium = Medium(output);
	// 要求と異なる媒体は解析せず、COM の解放処理に任せる
	if medium.0.tymed != TYMED_HGLOBAL as u32 {
		return Ok(None);
	}
	// SAFETY: 取得時の TYMED_HGLOBAL を確認したため、共用体の hGlobal が有効
	let handle = unsafe { medium.0.u.hGlobal };
	// 不完全な媒体は使用しない
	if handle.is_null() {
		return Ok(None);
	}
	// SAFETY: 媒体を所有している間、その HGLOBAL の割り当てサイズを参照できる
	let size = unsafe { GlobalSize(handle) };
	// 空データと Rust のスライスで表せないサイズは使用しない
	if size == 0 || size > isize::MAX as usize {
		return Ok(None);
	}
	// SAFETY: 媒体が所有するメモリを借用し、読み取り終了までロックする
	let pointer = unsafe { GlobalLock(handle) };
	// ロックを取得できなかった媒体を参照しない
	if pointer.is_null() {
		return Ok(None);
	}
	let _lock = GlobalLockGuard(handle);
	// SAFETY: GetData は有効な形式データを返す。ロック中だけ GlobalSize の範囲を読み、
	// 解析では COM を呼び出さず、参照を返すこともない
	let bytes = unsafe { slice::from_raw_parts(pointer.cast::<u8>(), size) };
	Ok(parse(bytes))
}

//------------------------------------------------------------------------------
/** `bytes` の先頭の DWORD が COPY または Explorer の COPY | LINK の場合に受理します */
//------------------------------------------------------------------------------
fn copy_effect(bytes: &[u8]) -> Option<()> {
	let effect = u32::from_le_bytes(bytes.first_chunk::<4>().copied()?);
	(effect == DROPEFFECT_COPY || effect == (DROPEFFECT_COPY | DROPEFFECT_LINK)).then_some(())
}

//------------------------------------------------------------------------------
/**
 * `bytes` に含まれる Unicode の `DROPFILES` から絶対パスを取得します
 *
 * # Returns
 *
 * 元の UTF-16 をそのまま所有するパスを並び順どおりに返します。
 * ANSI、相対パス、不完全な構造は `None` となり、一部のパスだけを返しません
 */
//------------------------------------------------------------------------------
fn file_paths(bytes: &[u8]) -> Option<Vec<PathBuf>> {
	let offset = u32::from_le_bytes(bytes.first_chunk::<4>().copied()?) as usize;
	let wide = *bytes
		.get(offset_of!(DROPFILES, fWide)..)?
		.first_chunk::<4>()?;
	// ヘッダーを参照するオフセットや ANSI 形式を UTF-16 のパスとして読まない
	if offset < size_of::<DROPFILES>() || !offset.is_multiple_of(2) || wide == [0; 4] {
		return None;
	}

	let mut paths = Vec::new();
	let mut name = Vec::new();
	// UTF-16 のコード単位を NUL 終端まで集め、空の区切りで一覧全体を確定する
	for pair in bytes.get(offset..)?.as_chunks::<2>().0 {
		let unit = u16::from_le_bytes(*pair);
		// パスの途中にある UTF-16 は、未対のサロゲートも含めて元のまま保持する
		if unit != 0 {
			name.push(unit);
			continue;
		}
		// 最終の空区切りを検出した場合だけ、そろった一覧を返す
		if name.is_empty() {
			return (!paths.is_empty()).then_some(paths);
		}
		let path = PathBuf::from(OsString::from_wide(&name));
		// パスが基準ディレクトリに依存する一覧は、全体をシェルへ渡す
		if !path.is_absolute() {
			return None;
		}
		paths.push(path);
		name.clear();
	}
	None
}

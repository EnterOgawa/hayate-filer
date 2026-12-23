//------------------------------------------------------------------------------
/*!
 * - ファイル: rich.rs
 * - 概要: Windows の RichEdit へ整形済みの文書を渡します。
 * - バージョン: 01.02.01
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

use windows::Win32::{
	Foundation::{E_ACCESSDENIED, E_NOTIMPL, HGLOBAL},
	System::{
		Com::{self, StructuredStorage as storage},
		Ole, SystemServices as services,
	},
	UI::WindowsAndMessaging::HMENU,
};
use windows_core::{BOOL, GUID, Interface, OutRef, Ref, Result as ComResult};

use super::{check, frame, theme};
use std::{io, ptr};
use windows::Win32::UI::Controls::RichEdit as re;
use windows_sys::{
	Win32::{
		Foundation::{FreeLibrary, HMODULE, HWND, POINT},
		System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
		UI::WindowsAndMessaging as wm,
	},
	core::w,
};

/// RichEdit の子ウィンドウを破棄した後で解放するシステム DLL の参照です。
pub(super) struct Library(HMODULE);
impl Library {
	//------------------------------------------------------------------------------
	/** UI スレッドでシステムの Msftedit.dll だけを読み込みます。未対応時はエラーを返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn load() -> io::Result<Self> {
		// SAFETY: 固定の終端付き DLL 名を渡し、作業フォルダや PATH は探索しない。
		let handle = unsafe {
			LoadLibraryExW(
				w!("Msftedit.dll"),
				ptr::null_mut(),
				LOAD_LIBRARY_SEARCH_SYSTEM32,
			)
		};
		// Rich Edit のクラスを登録できなければ本文欄の生成を中止する。
		if handle.is_null() {
			return Err(io::Error::last_os_error());
		}
		Ok(Self(handle))
	}
}
impl Drop for Library {
	//------------------------------------------------------------------------------
	/** 読込時に得た DLL 参照一件だけを返します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 所有元で子ウィンドウを先に破棄し、ロード成功ごとに一度だけ解放する。
		unsafe {
			FreeLibrary(self.0);
		}
	}
}

//------------------------------------------------------------------------------
/** DLL を保持する UI スレッドで読み取り専用の本文を作成し、所有権は親に残します。 */
//------------------------------------------------------------------------------
pub(super) fn create(frame: &frame::Frame, id: usize) -> io::Result<HWND> {
	let style = wm::WS_VSCROLL
		| wm::WS_TABSTOP
		| (wm::ES_MULTILINE | wm::ES_READONLY | wm::ES_AUTOVSCROLL | wm::ES_NOHIDESEL) as u32;
	let body = frame::child(frame, w!("RICHEDIT50W"), "", style, id)?;
	configure(body, theme::dark())?;
	Ok(body)
}

//------------------------------------------------------------------------------
/** 同じスレッドが所有する本文欄に画像保存と配色を設定します。失敗時の破棄は所有者が行います。 */
//------------------------------------------------------------------------------
pub(super) fn configure(body: HWND, dark: bool) -> io::Result<()> {
	let callback: re::IRichEditOleCallback = Pictures.into();
	check(
		// SAFETY: 同期送信中は callback を保持し、登録後の参照は RichEdit が管理する。
		unsafe { wm::SendMessageW(body, re::EM_SETOLECALLBACK, 0, callback.as_raw() as isize) }
			as i32,
	)?;
	// SAFETY: 作成した RichEdit に数値だけを渡す。外部リンクは検出せず、編集履歴も保持しない。
	unsafe {
		wm::SendMessageW(body, re::EM_SETUNDOLIMIT, 0, 0);
		wm::SendMessageW(body, re::EM_AUTOURLDETECT, 0, 0);
		wm::SendMessageW(body, re::EM_EXLIMITTEXT, 0, 16 * 1024 * 1024);
		wm::SendMessageW(body, re::EM_SETBKGNDCOLOR, 0, background(dark));
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 現在の配色に合う背景色を COLORREF 値として返します。 */
//------------------------------------------------------------------------------
fn background(dark: bool) -> isize {
	// 暗色では共通テーマの背景に、明色と PDF 印刷では白地に合わせる。
	if dark { theme::BASE as isize } else { 0xffffff }
}

/// 同期読み込みの間だけ貸し出す未転送のバイト列です。
struct Source<'a>(&'a [u8]);

//------------------------------------------------------------------------------
/**
 * RTF を要求された範囲内で転送します。終端では転送数をゼロにします。
 *
 * # Safety
 *
 * cookie は display が登録した有効な Source の専用ポインターです。
 * OS は一回の同期呼出しに対し capacity バイト分の出力先と転送数の書込先を貸します。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn stream(
	cookie: usize,
	buffer: *mut u8,
	capacity: i32,
	written: *mut i32,
) -> u32 {
	// コールバック引数を参照やスライスに変換する前にポインターと長さを確認する。
	if cookie == 0 || buffer.is_null() || capacity < 0 || written.is_null() {
		return 1;
	}
	// SAFETY: 同期呼出し中、コールバックだけが Source を操作する。出力先と入力は重ならない。
	unsafe {
		let input = &mut *(cookie as *mut Source<'_>);
		let n = input.0.len().min(capacity as usize);
		ptr::copy_nonoverlapping(input.0.as_ptr(), buffer, n);
		input.0 = &input.0[n..];
		*written = n as i32;
	}
	0
}

//------------------------------------------------------------------------------
/** 整形済みの rtf だけを同期転送します。配色変更や再読込で選択と位置を復元し、失敗時も再描画を再開します。 */
//------------------------------------------------------------------------------
pub(super) fn display(body: HWND, rtf: &[u8], dark: bool) -> io::Result<()> {
	let mut source = Source(rtf);
	let mut input = re::EDITSTREAM {
		dwCookie: &raw mut source as usize,
		dwError: 0,
		pfnCallback: Some(stream),
	};
	let mut selection = re::CHARRANGE::default();
	let mut scroll = POINT::default();
	// SAFETY: 呼出スレッド所有の RichEdit に対応する構造体を貸す。ポインターはすべて同期処理内で失効する。
	unsafe {
		wm::SendMessageW(body, re::EM_EXGETSEL, 0, &raw mut selection as isize);
		wm::SendMessageW(body, re::EM_GETSCROLLPOS, 0, &raw mut scroll as isize);
		let visible = wm::IsWindowVisible(body) != 0;
		// 画面に出ている本文欄だけ、選択とスクロール位置を復元するまで描画を保留する。
		if visible {
			wm::SendMessageW(body, wm::WM_SETREDRAW, 0, 0);
		}
		wm::SendMessageW(body, re::EM_SETBKGNDCOLOR, 0, background(dark));
		wm::SendMessageW(
			body,
			re::EM_STREAMIN,
			re::SF_RTF as usize,
			&raw mut input as isize,
		);
		wm::SendMessageW(body, re::EM_EXSETSEL, 0, &raw const selection as isize);
		wm::SendMessageW(body, re::EM_SETSCROLLPOS, 0, &raw const scroll as isize);
		// 非表示の印刷欄には再描画を送らず、表示状態を変えない。
		if visible {
			wm::SendMessageW(body, wm::WM_SETREDRAW, 1, 0);
			windows_sys::Win32::Graphics::Gdi::InvalidateRect(body, ptr::null(), 1);
		}
	}
	check(i32::from(input.dwError == 0))
}

/// 自前の RTF に含めた静止画像をメモリだけで保持するためのコールバックです。
#[windows_core::implement(re::IRichEditOleCallback)]
struct Pictures;

#[allow(non_snake_case)]
impl re::IRichEditOleCallback_Impl for Pictures_Impl {
	//------------------------------------------------------------------------------
	/** UI スレッドの RichEdit に画像ごとの記憶域を渡します。生成失敗時は確保済みの領域を解放します。 */
	//------------------------------------------------------------------------------
	fn GetNewStorage(&self) -> ComResult<storage::IStorage> {
		// SAFETY: OLE 初期化済みのスレッドでメモリの所有権をストリームへ渡し、参照終了時に自動解放する。
		unsafe {
			let bytes = storage::CreateILockBytesOnHGlobal(None, true)?;
			storage::StgCreateDocfileOnILockBytes(
				&bytes,
				Com::STGM_CREATE | Com::STGM_READWRITE | Com::STGM_SHARE_EXCLUSIVE,
				0,
			)
		}
	}

	//------------------------------------------------------------------------------
	/** 埋め込みオブジェクトを起動する編集環境は提供しません。 */
	//------------------------------------------------------------------------------
	fn GetInPlaceContext(
		&self,
		_: OutRef<Ole::IOleInPlaceFrame>,
		_: OutRef<Ole::IOleInPlaceUIWindow>,
		_: *mut Ole::OLEINPLACEFRAMEINFO,
	) -> ComResult<()> {
		Err(E_NOTIMPL.into())
	}
	//------------------------------------------------------------------------------
	/** 編集用の画面切り替え要求を拒否します。 */
	//------------------------------------------------------------------------------
	fn ShowContainerUI(&self, _: BOOL) -> ComResult<()> {
		Err(E_NOTIMPL.into())
	}
	//------------------------------------------------------------------------------
	/** 生成した RTF の静止画像の読み込みを許可します。外部データは QueryAcceptData で拒否します。 */
	//------------------------------------------------------------------------------
	fn QueryInsertObject(&self, _: *mut GUID, _: Ref<storage::IStorage>, _: i32) -> ComResult<()> {
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** 再読み込みや終了時に RichEdit が行う画像の解放を妨げません。 */
	//------------------------------------------------------------------------------
	fn DeleteObject(&self, _: Ref<Ole::IOleObject>) -> ComResult<()> {
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** 貼り付け、ドロップなど外部からのデータ入力を拒否します。 */
	//------------------------------------------------------------------------------
	fn QueryAcceptData(
		&self,
		_: Ref<Com::IDataObject>,
		_: *mut u16,
		_: services::RECO_FLAGS,
		_: BOOL,
		_: HGLOBAL,
	) -> ComResult<()> {
		Err(E_ACCESSDENIED.into())
	}
	//------------------------------------------------------------------------------
	/** 専用ヘルプは提供しません。 */
	//------------------------------------------------------------------------------
	fn ContextSensitiveHelp(&self, _: BOOL) -> ComResult<()> {
		Err(E_NOTIMPL.into())
	}
	//------------------------------------------------------------------------------
	/** 選択範囲のコピーは標準処理に任せます。 */
	//------------------------------------------------------------------------------
	fn GetClipboardData(
		&self,
		_: *mut re::CHARRANGE,
		_: u32,
		_: OutRef<Com::IDataObject>,
	) -> ComResult<()> {
		Err(E_NOTIMPL.into())
	}
	//------------------------------------------------------------------------------
	/** 独自のドラッグ操作は提供しません。 */
	//------------------------------------------------------------------------------
	fn GetDragDropEffect(
		&self,
		_: BOOL,
		_: services::MODIFIERKEYS_FLAGS,
		_: *mut Ole::DROPEFFECT,
	) -> ComResult<()> {
		Err(E_NOTIMPL.into())
	}
	//------------------------------------------------------------------------------
	/** 画像用の追加メニューは作成しません。 */
	//------------------------------------------------------------------------------
	fn GetContextMenu(
		&self,
		_: re::RICH_EDIT_GET_CONTEXT_MENU_SEL_TYPE,
		_: Ref<Ole::IOleObject>,
		_: *mut re::CHARRANGE,
		_: *mut HMENU,
	) -> ComResult<()> {
		Err(E_NOTIMPL.into())
	}
}

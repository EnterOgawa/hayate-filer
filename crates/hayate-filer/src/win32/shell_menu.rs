//------------------------------------------------------------------------------
/*!
 * - ファイル: shell_menu.rs
 * - 概要: PC、ドライブ、一覧の選択項目とフォルダ背景の操作を Windows シェルへ渡します
 * - バージョン: 01.09.00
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
 * 備考: OLE 初期化済みの専用 STA 内で使用します。標準メニューとダイアログの描画は OS に委ねます。
 */
//------------------------------------------------------------------------------

mod compact;
mod usb;

use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{NonNull, null, null_mut};

use windows_sys::Win32::Foundation::{
	E_ABORT, E_NOINTERFACE, ERROR_CANCELLED, ERROR_MEDIA_CHANGED, HWND, LPARAM, LRESULT, POINT,
	S_OK, WPARAM,
};
use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{self as shell, Common::ITEMIDLIST};
use windows_sys::Win32::UI::WindowsAndMessaging::{self as wm, HMENU};
use windows_sys::core::{GUID, HRESULT, IUnknown_Vtbl, PCSTR, PCWSTR, s, w};

use crate::language::Labels;

/// 右クリック時点で確定した対象に一度だけ適用する操作です
#[derive(Clone, Copy)]
pub(super) enum Action {
	/// 選択項目をクリップボードへコピーします
	Copy,
	/// 選択項目をクリップボードへ移動元として登録します
	Cut,
	/// 指定フォルダに貼り付けます
	Paste,
	/// 選択項目のプロパティを表示します
	Properties,
	/// スタートへのピン留めだけを実行し、解除は行いません
	PinStart,
	/// 選択項目に共通するシェルメニュー、または単一ドライブのメニューを開きます
	Native,
	/// 右クリックしたドライブの簡易メニューを操作開始時の言語で開きます
	DriveCompact(&'static Labels),
	/// ツリーの PC 自体の簡易メニューを操作開始時の言語で開きます
	ComputerCompact(&'static Labels),
	/// 指定フォルダの背景メニューを開きます
	Background,
}

// windows-sys が提供しない COM 宣言は Windows SDK の ShObjIdl_core.h に従う
const IID_FOLDER: GUID = GUID::from_u128(0x000214e6_0000_0000_c000_000000000046);
const IID_MENU: GUID = GUID::from_u128(0x000214e4_0000_0000_c000_000000000046);
const IID_MENU2: GUID = GUID::from_u128(0x000214f4_0000_0000_c000_000000000046);
const IID_MENU3: GUID = GUID::from_u128(0xbcfce0a0_ec17_11d0_8d10_00a0c90f2719);

// 取消を示す 0 とシステムコマンドを避け、16 bit の相対番号に収める
const FIRST_COMMAND: u32 = 1;
const LAST_COMMAND: u32 = 0x7fff;
// HRESULT_FROM_WIN32 で生成された失敗値の上位ワード
const WIN32_FAILURE: u32 = 0x8007_0000;

/// IShellFolder の先頭から GetUIObjectOf までの仮想関数表です
#[repr(C)]
struct FolderTable {
	/// IUnknown の共通部分
	unknown: IUnknown_Vtbl,
	/// ParseDisplayName から CompareIDs までの未使用スロット
	unused: [*const c_void; 5],
	/// フォルダ背景の操作を取得します
	create_view_object:
		unsafe extern "system" fn(*mut c_void, HWND, *const GUID, *mut *mut c_void) -> HRESULT,
	/// GetAttributesOf の未使用スロット
	attributes: *const c_void,
	/// 同じ親に属する相対識別子を一括で渡します
	get_ui_object_of: unsafe extern "system" fn(
		*mut c_void,
		HWND,
		u32,
		*const *const ITEMIDLIST,
		*const GUID,
		*mut u32,
		*mut *mut c_void,
	) -> HRESULT,
}

/// IContextMenu の仮想関数表です
#[repr(C)]
struct MenuTable {
	/// 拡張メニューの照会と参照解放に用います
	unknown: IUnknown_Vtbl,
	/// 指定範囲のコマンド番号でメニューを構築します
	query: unsafe extern "system" fn(*mut c_void, HMENU, u32, u32, u32, u32) -> HRESULT,
	/// コマンドの相対番号または正規名を実行します
	invoke: unsafe extern "system" fn(*mut c_void, *const shell::CMINVOKECOMMANDINFO) -> HRESULT,
	/// メニュー項目の表示言語に依存しない動詞を取得します
	command_string:
		unsafe extern "system" fn(*mut c_void, usize, u32, *mut u32, *mut u8, u32) -> HRESULT,
}

/// IContextMenu2 の仮想関数表です
#[repr(C)]
struct MenuTable2 {
	/// 継承元の IContextMenu
	menu: MenuTable,
	/// 動的なサブメニューと描画を処理します
	handle: unsafe extern "system" fn(*mut c_void, u32, WPARAM, LPARAM) -> HRESULT,
}

/// IContextMenu3 の仮想関数表です
#[repr(C)]
struct MenuTable3 {
	/// 継承元の IContextMenu2
	menu: MenuTable2,
	/// キー操作を含むメニュー通知を処理し、ウィンドウへ結果を返します
	handle: unsafe extern "system" fn(*mut c_void, u32, WPARAM, LPARAM, *mut LRESULT) -> HRESULT,
}

// SDK の COM 宣言に対し、呼び出すスロットの位置を対象 CPU のポインター幅で確認する
const _: () = {
	const SLOT: usize = size_of::<*const c_void>();
	assert!(std::mem::offset_of!(FolderTable, create_view_object) == 8 * SLOT);
	assert!(std::mem::offset_of!(FolderTable, get_ui_object_of) == 10 * SLOT);
	assert!(std::mem::offset_of!(MenuTable, query) == 3 * SLOT);
	assert!(std::mem::offset_of!(MenuTable, invoke) == 4 * SLOT);
	assert!(std::mem::offset_of!(MenuTable2, handle) == 6 * SLOT);
	assert!(std::mem::offset_of!(MenuTable3, handle) == 7 * SLOT);
};

/// 同じ STA 内でだけ使う COM インターフェイスの所有参照です
pub(super) struct Interface<T>(
	/// 成功した COM 呼び出しが返した、先頭に関数表ポインターを持つ非 NULL 値
	NonNull<*const T>,
);

impl<T> Interface<T> {
	//------------------------------------------------------------------------------
	/** 所有参照の存続中だけ COM の this ポインターを貸し出します */
	//------------------------------------------------------------------------------
	pub(super) fn raw(&self) -> *mut c_void {
		self.0.as_ptr().cast()
	}

	//------------------------------------------------------------------------------
	/** 所有参照の型と一致する仮想関数表を借用します */
	//------------------------------------------------------------------------------
	pub(super) fn table(&self) -> &T {
		// SAFETY: interface で受領した型の関数表は最後の Release まで不変かつ有効
		unsafe { &**self.0.as_ptr() }
	}
}

impl<T> Drop for Interface<T> {
	//------------------------------------------------------------------------------
	/** 取得した一参照だけを同じ STA で返します */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: どの表も先頭は IUnknown で、所有参照の最後の使用箇所
		unsafe { release(self.raw()) };
	}
}

//------------------------------------------------------------------------------
/**
 * 同じ STA で取得した COM 参照を一つ返します
 *
 * # Safety
 *
 * `raw` は IUnknown から派生した有効な所有参照で、返却後には使用しません
 */
//------------------------------------------------------------------------------
unsafe fn release(raw: *mut c_void) {
	// SAFETY: すべての COM 関数表の先頭に共通の Release がある
	unsafe { ((**raw.cast::<*const IUnknown_Vtbl>()).Release)(raw) };
}

//------------------------------------------------------------------------------
/**
 * COM の出力を一つの所有参照にします。失敗時と NULL 出力時は参照を作りません
 *
 * # Safety
 *
 * `status` は `raw` を出力した呼び出しの結果です。成功時の非 NULL 値には
 * IUnknown から派生した関数表 `T` と一致する IID の一参照を渡します
 */
//------------------------------------------------------------------------------
pub(super) unsafe fn interface<T>(status: HRESULT, raw: *mut c_void) -> io::Result<Interface<T>> {
	check(status)?;
	NonNull::new(raw.cast())
		.map(Interface)
		.ok_or_else(|| io::Error::other("シェルの操作を取得できません。"))
}

//------------------------------------------------------------------------------
/**
 * HRESULT の成功値を受理し、取消と失敗を分けます。失敗時は元のエラー番号を保持します
 */
//------------------------------------------------------------------------------
pub(super) fn check(status: HRESULT) -> io::Result<()> {
	// QueryContextMenu は成功時に使用したコマンド番号の幅を下位ワードに入れる
	if status >= 0 {
		return Ok(());
	}
	let bits = status as u32;
	// HRESULT_FROM_WIN32(ERROR_CANCELLED) とシェル側の中断は一覧を更新しない
	if matches!(status, E_ABORT | shell::COPYENGINE_E_USER_CANCELLED)
		|| bits == WIN32_FAILURE | ERROR_CANCELLED
	{
		return Err(io::ErrorKind::Interrupted.into());
	}
	// Win32 由来なら元の番号を復元して OS のエラー分類・表示文言を利用する
	if bits & 0xffff_0000 == WIN32_FAILURE {
		return Err(io::Error::from_raw_os_error(status & 0xffff));
	}
	Err(io::Error::from_raw_os_error(status))
}

/// SHParseDisplayName が確保した絶対識別子を所有します
struct ItemId(
	/// 相対識別子を借用している間は解放しない非 NULL の PIDL
	NonNull<ITEMIDLIST>,
);

impl Drop for ItemId {
	//------------------------------------------------------------------------------
	/** シェルから受け取った絶対識別子を同じ STA で一度だけ返します */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: タスクアロケーターで確保された先頭だけを解放する
		unsafe { CoTaskMemFree(self.0.as_ptr().cast()) };
	}
}

//------------------------------------------------------------------------------
/**
 * `path` の通常のドライブ・UNC パスだけ区切りを統一し、終端付き UTF-16 を返します。
 * 拡張パスの表記は維持します。相対パスや NUL を含む入力は拒否します
 */
//------------------------------------------------------------------------------
pub(super) fn shell_path(path: &Path) -> io::Result<Vec<u16>> {
	let mut name: Vec<_> = path.as_os_str().encode_wide().collect();
	// 作業ディレクトリへの依存と、埋め込み NUL による別項目の参照を防ぐ
	if !path.is_absolute() || name.contains(&0) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	// シェルで解決できない混在区切りを補正する。拡張パスでは / の解釈を変えない
	if let Some(Component::Prefix(prefix)) = path.components().next()
		&& matches!(prefix.kind(), Prefix::Disk(_) | Prefix::UNC(..))
	{
		// UTF-16 の区切り文字だけを置き換え、名前のコード単位をそのまま残す
		for unit in &mut name {
			// 通常の Windows パスだけで等価な区切り文字として扱う
			if *unit == u16::from(b'/') {
				*unit = u16::from(b'\\');
			}
		}
	}
	name.push(0);
	Ok(name)
}

//------------------------------------------------------------------------------
/**
 * 絶対パス `path` に対応するシェル識別子を取得します。
 * 不正なパスや解決に失敗した項目からは識別子を作りません
 */
//------------------------------------------------------------------------------
fn parse(path: &Path) -> io::Result<ItemId> {
	let name = shell_path(path)?;
	let mut raw = null_mut();
	// SAFETY: 終端済み UTF-16 を呼び出し中保持し、属性を要求せず出力先を一つ渡す
	check(unsafe {
		shell::SHParseDisplayName(name.as_ptr(), null_mut(), &mut raw, 0, null_mut())
	})?;
	NonNull::new(raw)
		.map(ItemId)
		.ok_or_else(|| io::Error::other("シェルの項目を取得できません。"))
}

//------------------------------------------------------------------------------
/**
 * `paths` からシェル操作を提供するフォルダを借用します。
 * `background` ならフォルダ一件、選択操作なら同じ親の項目だけを許可します。
 * 対象が曖昧な場合はシェルを呼び出す前に拒否します
 */
//------------------------------------------------------------------------------
pub(super) fn directory(paths: &[PathBuf], background: bool) -> io::Result<&Path> {
	// 背景操作では指定先をそのまま使い、選択操作では全件に共通する親を求める
	match (paths, background) {
		([folder], true) => Ok(folder),
		([first, ..], false) => {
			let parent = first.parent().ok_or(io::ErrorKind::InvalidInput)?;
			// 別の親や親ディレクトリへの移動成分を含む選択は、一件もシェルへ渡さない
			if paths
				.iter()
				.any(|path| path.parent() != Some(parent) || path.file_name().is_none())
			{
				return Err(io::ErrorKind::InvalidInput.into());
			}
			Ok(parent)
		}
		_ => Err(io::ErrorKind::InvalidInput.into()),
	}
}

//------------------------------------------------------------------------------
/**
 * `action` が項目の標準メニューかドライブの簡易メニューで、`paths` がドライブ直下一件なら
 * パスと英大文字を返します。
 * 背景操作や通常の選択、相対パス、UNC 共有のルートはドライブとして扱いません
 */
//------------------------------------------------------------------------------
fn native_drive_root(paths: &[PathBuf], action: Action) -> Option<(&Path, u8)> {
	// 貼り付け先などのルートと、ドライブ自体を区別する
	let (Action::Native | Action::DriveCompact(_), [root]) = (action, paths) else {
		return None;
	};
	// ASCII のドライブ文字、コロン、区切り一文字だけを許し、余分な成分を読み飛ばさない
	let [letter, b':', b'\\' | b'/'] = root.as_os_str().as_encoded_bytes() else {
		return None;
	};
	letter
		.is_ascii_alphabetic()
		.then(|| (root.as_path(), letter.to_ascii_uppercase()))
}

//------------------------------------------------------------------------------
/**
 * `letter` の現在の割り当て先を UTF-16 で返します。専用 STA でメニュー表示前と実行前に照合します。
 * ロックされたドライブの内容にはアクセスしません。照会失敗時や空の結果では操作を中止します
 */
//------------------------------------------------------------------------------
fn drive_mapping(letter: u8) -> io::Result<Vec<u16>> {
	// デバイス名には末尾の区切りを付けない。長い割り当て先も収まるように確保する
	let device = [u16::from(letter), u16::from(b':'), 0];
	let mut target = vec![0u16; 32_768];
	// SAFETY: 終端付きの名前と、出力先の長さを UTF-16 の要素数で渡す
	let count =
		unsafe { QueryDosDeviceW(device.as_ptr(), target.as_mut_ptr(), target.len() as u32) };
	// 割り当てが消えた場合はドライブ文字だけで処理を続けない
	if count == 0 {
		return Err(io::Error::last_os_error());
	}
	// 二つ目以降は過去の割り当てなので、現在の対象を示す先頭の文字列だけを残す
	let length = target[..count as usize]
		.iter()
		.position(|&unit| unit == 0)
		.filter(|&length| length != 0)
		.ok_or(io::ErrorKind::InvalidData)?;
	target.truncate(length);
	Ok(target)
}

//------------------------------------------------------------------------------
/**
 * 専用 STA 上の `owner` に対して、`item` の PC、ドライブ、共有ルート自体を対象とするメニューを取得します。
 * ファイルシステム上の親がないため、シェルの絶対識別子から親とその子を対で取得します。
 * 解決に失敗した場合は識別子と取得済みの参照を返し、背景メニューへの切り替えは行いません
 */
//------------------------------------------------------------------------------
fn root_context(item: ItemId, owner: &Owner) -> io::Result<Interface<MenuTable>> {
	let mut raw = null_mut();
	let mut child = null_mut();
	// SAFETY: 絶対 PIDL を保持し、親の IShellFolder と元の PIDL 内を指す子の出力先を渡す
	let status =
		unsafe { shell::SHBindToParent(item.0.as_ptr(), &IID_FOLDER, &mut raw, &mut child) };
	// SAFETY: IID_FOLDER の成功時に返された所有参照だけを FolderTable として扱う
	let folder = unsafe { interface::<FolderTable>(status, raw) }?;
	// 子の識別子を取得できない場合は対象を特定できない
	if child.is_null() {
		return Err(io::ErrorKind::InvalidData.into());
	}
	let children = [child.cast_const()];
	let mut menu = null_mut();
	// SAFETY: 親と item は呼び出し中有効。子は item の末尾を一件だけ借用し、個別に解放しない
	let status = unsafe {
		(folder.table().get_ui_object_of)(
			folder.raw(),
			owner.0,
			1,
			children.as_ptr(),
			&IID_MENU,
			null_mut(),
			&mut menu,
		)
	};
	// SAFETY: IID_MENU に対応する IContextMenu の一参照を要求した
	unsafe { interface(status, menu) }
}

//------------------------------------------------------------------------------
/**
 * 開始時の `paths` を全件解決し、`owner` を所有ウィンドウとするメニューを返します
 *
 * # Errors
 *
 * `background` では単一フォルダ、それ以外では同じ親の直下の項目だけを許可します。
 * 一件でも解決できなければ全件を中止し、取得済みの識別子と COM 参照を解放します
 */
//------------------------------------------------------------------------------
fn context(paths: &[PathBuf], background: bool, owner: &Owner) -> io::Result<Interface<MenuTable>> {
	let parent = parse(directory(paths, background)?)?;
	let mut raw = null_mut();
	// SAFETY: 絶対 PIDL を保持し、デスクトップを起点に IShellFolder を要求する
	let status = unsafe {
		shell::SHBindToObject(
			null_mut(),
			parent.0.as_ptr(),
			null_mut(),
			&IID_FOLDER,
			&mut raw,
		)
	};
	// SAFETY: 要求した IID_FOLDER と FolderTable が一致する
	let folder = unsafe { interface::<FolderTable>(status, raw) }?;
	let mut menu = null_mut();
	// 背景ではフォルダ自体を子として渡さず、その中で使う操作を要求する
	let status = if background {
		// SAFETY: 所有中のフォルダと同じ STA のウィンドウから一参照を取得する
		unsafe { (folder.table().create_view_object)(folder.raw(), owner.0, &IID_MENU, &mut menu) }
	} else {
		let count = u32::try_from(paths.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
		let mut items = Vec::with_capacity(paths.len());
		let mut children = Vec::with_capacity(paths.len());
		// 全項目の絶対 PIDL を保持して、その末尾だけを同じ親の相対識別子として渡す
		for path in paths {
			let item = parse(path)?;
			// 異なる親の識別子を同名の子に読み替えない
			// SAFETY: 両 PIDL を所有中で、直下の項目に限定して判定する
			if unsafe { shell::ILIsParent(parent.0.as_ptr(), item.0.as_ptr(), 1) } == 0 {
				return Err(io::ErrorKind::InvalidInput.into());
			}
			// SAFETY: 直下の項目なので最後に一要素あり、items で元の領域を保持する
			let child = unsafe { shell::ILFindLastID(item.0.as_ptr()) };
			children.push(child.cast_const());
			items.push(item);
		}
		// SAFETY: count 件の子 PIDL とポインター配列は呼び出し中有効。予約引数は NULL
		unsafe {
			(folder.table().get_ui_object_of)(
				folder.raw(),
				owner.0,
				count,
				children.as_ptr(),
				&IID_MENU,
				null_mut(),
				&mut menu,
			)
		}
	};
	// SAFETY: 背景・選択のどちらも IID_MENU の一参照を要求した
	unsafe { interface(status, menu) }
}

/// 一回の操作に対応する STA 上の非表示ウィンドウです
struct Owner(
	/// CreateWindowExW で作成した有効な所有ハンドル
	HWND,
);

//------------------------------------------------------------------------------
/** 専用 STA で point に非表示の所有者を作ります。失敗時はシェルを呼ばず、成功時は同じ STA で破棄します */
//------------------------------------------------------------------------------
fn dialog_owner(point: POINT) -> io::Result<Owner> {
	// SAFETY: 組み込みクラスの非表示ウィンドウをこの STA で所有し、UI スレッドから独立させる
	let window = unsafe {
		wm::CreateWindowExW(
			wm::WS_EX_TOOLWINDOW,
			w!("STATIC"),
			null(),
			wm::WS_POPUP,
			point.x,
			point.y,
			0,
			0,
			null_mut(),
			null_mut(),
			null_mut(),
			null(),
		)
	};
	// 所有者を作れなければシェルの処理を開始しない
	if window.is_null() {
		return Err(io::Error::last_os_error());
	}
	Ok(Owner(window))
}

//------------------------------------------------------------------------------
/**
 * 専用 STA でドロップ元 sources を destination に moving が真なら移動し、偽ならコピーします。標準画面が主画面を無効化しないよう、
 * 操作終了まで同じ STA に所有者を保持します。作成失敗時は未実行、転送失敗時は確定済みの出力を保持します
 */
//------------------------------------------------------------------------------
pub(super) fn transfer_dropped(
	sources: &[PathBuf],
	destination: &std::path::Path,
	moving: bool,
) -> io::Result<()> {
	let owner = dialog_owner(POINT::default())?;
	super::transfer::shell_transfer(sources, destination, owner.0, moving)
}

impl Drop for Owner {
	//------------------------------------------------------------------------------
	/** シェルの利用後、作成スレッドで通知先を破棄します */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 作成スレッドで所有する専用ウィンドウ。破棄通知で拡張メニュー参照も返す
		unsafe { wm::DestroyWindow(self.0) };
	}
}

/// 同じ STA で表示から破棄まで所有するポップアップメニューです
struct Popup(
	/// CreatePopupMenu が返した非 NULL の所有ハンドル
	HMENU,
);

impl Popup {
	//------------------------------------------------------------------------------
	/** 空のメニューを作成します。失敗時は未取得のハンドルを保持せず OS エラーを返します */
	//------------------------------------------------------------------------------
	fn new() -> io::Result<Self> {
		// SAFETY: 新規のメニューをこの STA で所有し、成功時だけ Drop で解放する
		let handle = unsafe { wm::CreatePopupMenu() };
		// メニューを作成できなければコマンドを実行しない
		if handle.is_null() {
			return Err(io::Error::last_os_error());
		}
		Ok(Self(handle))
	}
}

impl Drop for Popup {
	//------------------------------------------------------------------------------
	/** 他のウィンドウに組み込まないメニューをサブメニューごと解放します */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: シェルの借用後に所有するメニューを一度だけ破棄する
		unsafe { wm::DestroyMenu(self.0) };
	}
}

//------------------------------------------------------------------------------
/**
 * `menu` の拡張インターフェイスがあれば、`owner` の破棄まで通知先に登録します。
 * 非対応なら通常のメニューを使い、登録に失敗した場合は取得した一参照を返します
 */
//------------------------------------------------------------------------------
fn install_handler(menu: &Interface<MenuTable>, owner: &Owner) -> io::Result<()> {
	// キー操作も転送できる IContextMenu3 を先に試し、未対応の場合だけ 2 を照会する
	for (version, iid) in [(3, &IID_MENU3), (2, &IID_MENU2)] {
		let mut handler = null_mut();
		// SAFETY: 所有するメニューの IUnknown に正しい IID と出力先を渡す
		let status =
			unsafe { (menu.table().unknown.QueryInterface)(menu.raw(), iid, &mut handler) };
		// この版を提供しないメニューでも、残る版または通常の操作を利用できる
		if status == E_NOINTERFACE {
			continue;
		}
		check(status)?;
		let handler =
			NonNull::new(handler).ok_or_else(|| io::Error::other("通知先が無効です。"))?;
		// 成功時は所有権をサブクラスへ渡し、WM_NCDESTROY で返す
		// SAFETY: 専用 HWND と同じ STA。版番号と参照の型は上記の対応を保持する
		if unsafe {
			shell::SetWindowSubclass(owner.0, Some(menu_proc), version, handler.as_ptr() as usize)
		} == 0
		{
			// SAFETY: 登録に失敗したため、取得した一参照をここで返す
			unsafe { release(handler.as_ptr()) };
			return Err(io::Error::other("シェルのメニュー通知を登録できません。"));
		}
		return Ok(());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 動的なサブメニュー、独自描画、文字キーの通知をシェルへ転送します。
 * 処理されない通知は既定処理へ渡します。確保や添字操作を行わず再入を許容します
 *
 * # Safety
 *
 * `window` の所有 STA で OS が有効なメッセージ引数と共に呼び出します。
 * `data` は `version` が示す IContextMenu2 または 3 の一参照を破棄通知まで所有します
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn menu_proc(
	window: HWND,
	message: u32,
	word: WPARAM,
	param: LPARAM,
	version: usize,
	data: usize,
) -> LRESULT {
	let raw = data as *mut c_void;
	// 最終通知で先に登録を外し、Release による再入時の二重解放を防ぐ
	if message == wm::WM_NCDESTROY {
		// SAFETY: 登録時の関数と版番号を使い、登録に伴う一参照をここだけで返す
		unsafe {
			shell::RemoveWindowSubclass(window, Some(menu_proc), version);
			release(raw);
		}
	// 所有者描画とサブメニューをシェルに任せる
	} else if matches!(
		message,
		wm::WM_INITMENUPOPUP | wm::WM_DRAWITEM | wm::WM_MEASUREITEM | wm::WM_MENUCHAR
	) {
		let mut result = 0;
		// 取得した版の契約に合わせ、文字キーを扱わない 2 では既定処理を残す
		let status = match version {
			// SAFETY: IID_MENU3 の関数表と呼び出し中有効な結果領域を使う
			3 => unsafe {
				((**raw.cast::<*const MenuTable3>()).handle)(raw, message, word, param, &mut result)
			},
			// SAFETY: IID_MENU2 の関数表へ OS の引数を変更せず渡す
			2 if message != wm::WM_MENUCHAR => unsafe {
				((**raw.cast::<*const MenuTable2>()).handle)(raw, message, word, param)
			},
			_ => E_NOINTERFACE,
		};
		// 未処理を示す S_FALSE を処理済みとして扱わない
		if status == S_OK {
			return result;
		}
	}
	// SAFETY: シェルが未処理の通知を同じ引数で次の手続きへ渡す
	unsafe { shell::DefSubclassProc(window, message, word, param) }
}

//------------------------------------------------------------------------------
/**
 * `owner` の STA で `popup` を画面座標 `point` に表示し、選択番号を返します。取消時は 0 です。
 * 描画通知の準備と操作番号の検証は各メニューの呼び出し元が担当します
 */
//------------------------------------------------------------------------------
fn track(owner: &Owner, popup: &Popup, point: POINT) -> i32 {
	// SAFETY: メニューの通知は同じ STA で受ける。再入中に UI 状態の借用は持たない
	let (previous, selected) = unsafe {
		let previous = wm::GetForegroundWindow();
		wm::SetForegroundWindow(owner.0);
		let selected = wm::TrackPopupMenuEx(
			popup.0,
			wm::TPM_RETURNCMD | wm::TPM_RIGHTBUTTON,
			point.x,
			point.y,
			owner.0,
			null(),
		);
		(previous, selected)
	};
	// 他のアプリへ切り替えた場合にはフォーカスを奪い返さない
	// SAFETY: 前面 HWND は借用であり、復帰できなくても所有メニューの選択結果は有効
	if !previous.is_null() && unsafe { wm::GetForegroundWindow() } == owner.0 {
		// SAFETY: 直前の前面ウィンドウを値で渡し、無効なら OS が復帰を拒否する
		unsafe { wm::SetForegroundWindow(previous) };
	}
	selected
}

//------------------------------------------------------------------------------
/**
 * 閲覧用 STA で paths のドライブ一件に対し point に labels のプロパティだけを提示します。
 * 取消では何も実行せず、割り当て変更や表示失敗は呼び出し側へ返します
 */
//------------------------------------------------------------------------------
pub(super) fn drive_properties_menu(
	paths: &[PathBuf],
	labels: &Labels,
	point: POINT,
) -> io::Result<()> {
	let (_, letter) =
		native_drive_root(paths, Action::Native).ok_or(io::ErrorKind::InvalidInput)?;
	let mapping = drive_mapping(letter)?;
	let owner = dialog_owner(point)?;
	let popup = Popup::new()?;
	let text = super::wide(labels.context_properties);
	// SAFETY: この STA が所有するメニューへ、呼び出し中有効な終端付き表示名を複製させる
	super::frame::check(unsafe { wm::AppendMenuW(popup.0, wm::MF_STRING, 1, text.as_ptr()) })?;
	let selected = super::theme::menu::track(owner.0, popup.0, || track(&owner, &popup, point));
	if selected != 1 {
		return Err(io::ErrorKind::Interrupted.into());
	}
	if drive_mapping(letter)? != mapping {
		return Err(io::Error::from_raw_os_error(ERROR_MEDIA_CHANGED as i32));
	}
	invoke(paths, Action::Properties, point)
}

//------------------------------------------------------------------------------
/**
 * `owner` の STA で標準メニュー `popup` を画面座標 `point` に表示し、`menu` の相対番号を返します。
 * 取消は Interrupted とし、範囲外の番号を受け取った場合も操作を実行しません
 */
//------------------------------------------------------------------------------
fn choose(
	menu: &Interface<MenuTable>,
	owner: &Owner,
	popup: &Popup,
	point: POINT,
) -> io::Result<(PCSTR, PCWSTR)> {
	install_handler(menu, owner)?;
	let selected = track(owner, popup, point);
	// 0 は利用者がメニューを閉じた場合で、先頭の操作とは区別する
	if selected == 0 {
		return Err(io::ErrorKind::Interrupted.into());
	}
	let id = u32::try_from(selected).map_err(|_| io::ErrorKind::InvalidData)?;
	// シェルに割り当てた番号以外を整数リソースに変換しない
	if !(FIRST_COMMAND..=LAST_COMMAND).contains(&id) {
		return Err(io::ErrorKind::InvalidData.into());
	}
	// MAKEINTRESOURCE と同じ表現で相対番号を渡す。ポインターとして逆参照しない
	let offset = (id - FIRST_COMMAND) as usize;
	Ok((offset as PCSTR, offset as PCWSTR))
}

//------------------------------------------------------------------------------
/**
 * 操作開始時に確定した対象を Windows シェルへ渡します
 *
 * # Arguments
 *
 * - `paths` は同じ一覧の選択項目、貼り付け・背景操作では表示フォルダ、
 *   ドライブの簡易・標準メニューとプロパティではドライブ直下一件、PC では空です
 * - `action` はシェルへ依頼する操作です
 * - `point` はメニューの起点となる画面座標（ピクセル）です
 *
 * # Returns
 *
 * シェルまたは USB 機器の取り外しを管理する Windows が操作を受理した場合に成功します。外部拡張が
 * 別途開始したプロセスやファイル操作の完了までは保証しません
 *
 * # Errors
 *
 * 取消は Interrupted、準備や実行の失敗は対応するエラーを返します。
 * PC はパスを使わず、共有ルートは絶対識別子からメニューを取得します。
 * ドライブメニューの表示中に割り当て先が変わった場合は、選ばれた操作を実行しません。
 * USB の監視終了待ちや取り外しの拒否でもエラーを返し、強制取り外しを行いません。
 * シェルが変更済みの内容を巻き戻したり、別の対象で再実行したりしません
 *
 * # Thread Safety
 *
 * OLE 初期化済みの専用 STA から呼び出します。簡易メニューでは呼び出し前に配色を設定します。
 * 呼び出し元がクリップボードの遅延描画に必要なメッセージ処理と終了時の後始末を担当します
 */
//------------------------------------------------------------------------------
pub(super) fn invoke(paths: &[PathBuf], action: Action, point: POINT) -> io::Result<()> {
	// ドライブ直下には選択項目の親がないため、パスから直接プロパティを表示する
	if matches!(action, Action::Properties)
		&& let [root] = paths
		&& root.is_absolute()
		&& root.parent().is_none()
	{
		let name = shell_path(root)?;
		// SAFETY: OLE 初期化済みの STA で終端付きの絶対パスを呼び出し中保持し、所有者と初期ページは既定にする
		let shown = unsafe {
			shell::SHObjectProperties(
				null_mut(),
				shell::SHOP_FILEPATH as u32,
				name.as_ptr(),
				null(),
			)
		};
		return (shown != 0)
			.then_some(())
			.ok_or_else(io::Error::last_os_error);
	}
	let owner = dialog_owner(point)?;
	// ドライブ自体の操作だけは、シェルが解決する前に割り当て先を控える
	let (menu, drive) = if let Some((root, letter)) = native_drive_root(paths, action) {
		let target = drive_mapping(letter)?;
		(root_context(parse(root)?, &owner)?, Some((letter, target)))
	// ドライブ直下以外では割り当ての照合を保証できない。PC へのパス指定も拒否する
	} else if matches!(action, Action::DriveCompact(_))
		|| (matches!(action, Action::ComputerCompact(_)) && !paths.is_empty())
	{
		return Err(io::ErrorKind::InvalidInput.into());
	} else if matches!(action, Action::ComputerCompact(_)) {
		let mut raw = null_mut();
		// SAFETY: 専用 STA の所有者と出力先を渡し、取得した PIDL は ItemId で一度だけ解放する
		check(unsafe {
			shell::SHGetSpecialFolderLocation(owner.0, shell::CSIDL_DRIVES as i32, &mut raw)
		})?;
		let item = ItemId(NonNull::new(raw).ok_or(io::ErrorKind::InvalidData)?);
		(root_context(item, &owner)?, None)
	} else if let (Action::Native, [root]) = (action, paths)
		&& root.is_absolute()
		&& root.parent().is_none()
		&& matches!(root.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..)))
	{
		(root_context(parse(root)?, &owner)?, None)
	} else {
		let background = matches!(action, Action::Paste | Action::Background);
		(context(paths, background, &owner)?, None)
	};
	let popup = Popup::new()?;
	// SAFETY: 空の所有メニューに対し、0 を避けた一意の番号を貸し出す
	check(unsafe {
		(menu.table().query)(
			menu.raw(),
			popup.0,
			0,
			FIRST_COMMAND,
			LAST_COMMAND,
			shell::CMF_NORMAL,
		)
	})?;
	// 個別の操作は表示言語によらない正規名を、標準メニューは表示時の相対番号を渡す
	let (verb, verb_wide) = match action {
		Action::Copy => (s!("copy"), w!("copy")),
		Action::Cut => (s!("cut"), w!("cut")),
		Action::Paste => (s!("paste"), w!("paste")),
		Action::Properties => (s!("properties"), w!("properties")),
		Action::PinStart => pin_command(&menu, &popup)?,
		Action::ComputerCompact(labels) | Action::DriveCompact(labels) => {
			match compact::choose(
				&menu,
				&owner,
				&popup,
				point,
				labels,
				drive.as_ref().map(|d| d.0),
			)? {
				compact::Selection::Shell(a, w) => (a, w),
				compact::Selection::Usb(device) => {
					let (letter, target) = drive.ok_or(io::ErrorKind::InvalidInput)?;
					// シェル拡張が保持する参照を先に解放し、監視の終了を専用 STA で待つ
					drop(popup);
					drop(menu);
					drop(owner);
					return super::watch::while_detached(letter, || {
						if drive_mapping(letter)? != target {
							return Err(io::Error::from_raw_os_error(ERROR_MEDIA_CHANGED as i32));
						}
						device.eject()
					})
					.map_err(|e| {
						io::Error::other(format!("{} ({e})", labels.context_eject_failed))
					});
				}
			}
		}
		Action::Native | Action::Background => choose(&menu, &owner, &popup, point)?,
	};
	let info = shell::CMINVOKECOMMANDINFOEX {
		cbSize: size_of::<shell::CMINVOKECOMMANDINFOEX>() as u32,
		fMask: shell::SEE_MASK_UNICODE | shell::SEE_MASK_NOASYNC | shell::CMIC_MASK_PTINVOKE,
		hwnd: owner.0,
		lpVerb: verb,
		lpVerbW: verb_wide,
		nShow: wm::SW_SHOWNORMAL,
		ptInvoke: point,
		..Default::default()
	};
	// メニュー表示中に同じ文字が別のドライブへ割り当てられた場合、選択した操作を渡さない
	if let Some((letter, target)) = drive
		&& drive_mapping(letter)? != target
	{
		return Err(io::Error::from_raw_os_error(ERROR_MEDIA_CHANGED as i32));
	}
	// SAFETY: cbSize が拡張版を示す。両形式の動詞、メニュー、所有者は実行終了まで有効
	check(unsafe { (menu.table().invoke)(menu.raw(), (&raw const info).cast()) })
}

//------------------------------------------------------------------------------
/**
 * 専用 STA の `menu` で `offset` に対応する言語非依存の動詞を取得します。
 * 未対応の拡張、失敗、未終端、不正な UTF-16 では項目名から操作を推定せず None を返します
 */
//------------------------------------------------------------------------------
fn command_name(menu: &Interface<MenuTable>, offset: usize) -> Option<String> {
	let mut verb = [0u16; 128];
	// SAFETY: GCS_VERBW は UTF-16 のバッファと要素数を受け取る。予約引数は NULL
	let status = unsafe {
		(menu.table().command_string)(
			menu.raw(),
			offset,
			shell::GCS_VERBW,
			null_mut(),
			verb.as_mut_ptr().cast(),
			verb.len() as u32,
		)
	};
	// S_FALSE などが返した不完全な値は操作の識別に使わない
	if status != S_OK {
		return None;
	}
	let end = verb.iter().position(|&unit| unit == 0)?;
	String::from_utf16(&verb[..end]).ok()
}

//------------------------------------------------------------------------------
/**
 * STA 上の構築済みメニューからピン留めの相対番号だけを返します。
 * 解除しかない場合や OS が提供しない場合は他の項目を実行せず失敗します
 */
//------------------------------------------------------------------------------
fn pin_command(menu: &Interface<MenuTable>, popup: &Popup) -> io::Result<(PCSTR, PCWSTR)> {
	// SAFETY: 呼び出し元が同じ STA 上でメニューと COM 参照を保持する
	let count = unsafe { wm::GetMenuItemCount(popup.0) };
	// シェルが追加した各項目を表示順に確認する
	for pos in 0..count {
		// SAFETY: メニューの直下に存在する位置だけを照会する
		let id = unsafe { wm::GetMenuItemID(popup.0, pos) };
		// 予約した範囲外の識別子は実行候補にしない
		if !(FIRST_COMMAND..=LAST_COMMAND).contains(&id) {
			continue;
		}
		let offset = (id - FIRST_COMMAND) as usize;
		// 取得した正式な動詞が目的の操作と一致するときだけ使う
		if command_name(menu, offset).as_deref() == Some("PinToStartScreen") {
			return Ok((offset as PCSTR, offset as PCWSTR));
		}
	}
	Err(io::ErrorKind::Unsupported.into())
}

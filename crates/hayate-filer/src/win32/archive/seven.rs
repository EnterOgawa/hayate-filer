//------------------------------------------------------------------------------
/*!
 * - ファイル: seven.rs
 * - 概要: 7z.dll の生成関数と入出力ストリームを管理します。
 * - バージョン: 01.01.01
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

use std::{
	ffi::c_void,
	fs::File,
	io,
	marker::PhantomData,
	mem,
	mem::ManuallyDrop,
	os::windows::{ffi::OsStrExt, io::AsRawHandle},
	path::Path,
	ptr,
	sync::Arc,
};
use windows_sys::{
	Win32::{
		Foundation::{E_FAIL, E_INVALIDARG, E_NOINTERFACE, E_POINTER, FreeLibrary, HMODULE, S_OK},
		Storage::FileSystem::{ReadFile, SetFilePointerEx, WriteFile},
		System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
	},
	core::{GUID, IID_IUnknown},
};

/// 先頭に仮想関数表へのポインターを持つインターフェイスです。
pub(super) type Raw = *mut c_void;
/// 7-Zip の CreateObject が指定した形式の読み手または書き手を返します。
type Create = unsafe extern "system" fn(*const GUID, *const GUID, *mut Raw) -> i32;

/// 操作中に取得した DLL の参照を一つ所有します。
pub(super) struct Library {
	/// 絶対パスで読み込んだ有効なモジュールです。
	handle: HMODULE,
}

impl Library {
	//------------------------------------------------------------------------------
	/** 実行ファイルに隣接した DLL を開きます。試験時だけ配布元の原本を使用します。 */
	//------------------------------------------------------------------------------
	pub(super) fn load() -> io::Result<Self> {
		let path = std::env::current_exe()?.with_file_name("7z.dll");
		Self::open(&path)
	}

	//------------------------------------------------------------------------------
	/** 絶対パス以外は拒否し、失敗時も作業フォルダや PATH から再検索しません。 */
	//------------------------------------------------------------------------------
	fn open(path: &Path) -> io::Result<Self> {
		// 作業ディレクトリに依存した DLL 探索を防ぐ
		if !path.is_absolute() {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
		// SAFETY: 終端付きの絶対パスは呼び出し中有効。依存 DLL の検索先も System32 に限定する。
		let handle =
			unsafe { LoadLibraryExW(wide.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
		// 読込失敗の原因を次の OS 呼び出し前に確保する
		if handle.is_null() {
			let error = io::Error::last_os_error();
			return Err(io::Error::new(
				io::ErrorKind::Unsupported,
				format!("7z.dll ({}) {error}", path.display()),
			));
		}
		Ok(Self { handle })
	}

	//------------------------------------------------------------------------------
	/** 形式番号と書き込み指定からハンドラーを取得し、DLL の解放前に破棄できる所有値を返します。未対応なら失敗します。 */
	//------------------------------------------------------------------------------
	pub(super) fn create(&self, format: u8, write: bool) -> io::Result<Object<'_>> {
		// SAFETY: self の生存中はモジュールと取得した関数が有効。
		let address = unsafe { GetProcAddress(self.handle, c"CreateObject".as_ptr().cast()) }
			.ok_or_else(io::Error::last_os_error)?;
		// SAFETY: 7-Zip の ArchiveExports.cpp が定義する CreateObject と同じ引数、戻り値、呼出規約。
		let create =
			unsafe { mem::transmute::<unsafe extern "system" fn() -> isize, Create>(address) };
		let class = GUID {
			data4: [0x10, 0, 0, 1, 0x10, format, 0, 0],
			..guid(0, 0)
		};
		// 作成用と展開用で要求する COM 契約を分ける
		let interface = guid(6, if write { 0xa0 } else { 0x60 });
		let mut raw = ptr::null_mut();
		// SAFETY: GUID と出力スロットは呼び出し中有効。成功時に一参照を引き取る。
		check(unsafe { create(&class, &interface, &mut raw) })?;
		// 成功応答でも実体のないインターフェースは使わない
		if raw.is_null() {
			return Err(io::ErrorKind::InvalidData.into());
		}
		Ok(Object {
			raw,
			owner: PhantomData,
		})
	}
}
impl Drop for Library {
	//------------------------------------------------------------------------------
	/** このモジュールを借用したハンドラーが全て破棄された後に参照を返します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: LoadLibraryExW 成功に対応する一回限りの解放。
		unsafe {
			FreeLibrary(self.handle);
		}
	}
}

/// IUnknown に共通する関数表の先頭三要素です。
#[repr(C)]
pub(super) struct Unknown {
	/// 指定されたインターフェイスの参照を取得します。
	pub query: unsafe extern "system" fn(Raw, *const GUID, *mut Raw) -> i32,
	/// 呼出側が所有する参照を増やします。
	pub add_ref: unsafe extern "system" fn(Raw) -> u32,
	/// 一参照を返し、最終参照なら所有物を破棄します。
	pub release: unsafe extern "system" fn(Raw) -> u32,
}

/// DLL または静的な関数表に対応する一つの所有参照です。
pub(super) struct Object<'a> {
	/// 解放されていないインターフェイスです。
	raw: Raw,
	/// ハンドラーよりも DLL を長生きさせます。
	owner: PhantomData<&'a Library>,
}
impl Object<'_> {
	//------------------------------------------------------------------------------
	/** 同じ実体から iid に対応する一参照を取得し、未対応なら元の所有参照だけを残します。 */
	//------------------------------------------------------------------------------
	pub(super) fn query(&self, iid: &GUID) -> io::Result<Object<'_>> {
		let mut raw = ptr::null_mut();
		// SAFETY: self の生存中は IUnknown の関数表が有効。独立した一参照分の出力先を渡す。
		check(unsafe { ((**self.raw.cast::<*const Unknown>()).query)(self.raw, iid, &mut raw) })?;
		// 未設定の出力を所有ハンドルとして扱わない
		if raw.is_null() {
			return Err(io::ErrorKind::InvalidData.into());
		}
		Ok(Object {
			raw,
			owner: PhantomData,
		})
	}

	//------------------------------------------------------------------------------
	/** 生存中だけ借用できるアドレスを返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn raw(&self) -> Raw {
		self.raw
	}
}
impl Object<'static> {
	//------------------------------------------------------------------------------
	/** DLL から独立したストリームの一参照を受け手へ移します。受け手が Release を呼びます。 */
	//------------------------------------------------------------------------------
	pub(super) fn into_raw(self) -> Raw {
		let raw = self.raw;
		mem::forget(self);
		raw
	}
}
impl Drop for Object<'_> {
	//------------------------------------------------------------------------------
	/** 自身が所有する一参照だけを解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 生成時に確保した一参照と関数表が有効で、移譲時には Drop は走らない。
		unsafe {
			((**self.raw.cast::<*const Unknown>()).release)(self.raw);
		}
	}
}

//------------------------------------------------------------------------------
/** 7-Zip の IDecl.h に従いグループと項目番号から IID を作成します。 */
//------------------------------------------------------------------------------
pub(super) const fn guid(group: u8, id: u8) -> GUID {
	GUID {
		data1: 0x23170f69,
		data2: 0x40c1,
		data3: 0x278a,
		data4: [0, 0, 0, group, 0, id, 0, 0],
	}
}

//------------------------------------------------------------------------------
/** 予約部分も含め GUID 全体が一致した場合だけ真を返します。 */
//------------------------------------------------------------------------------
pub(super) fn same(a: &GUID, b: &GUID) -> bool {
	a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

//------------------------------------------------------------------------------
/** S_FALSE も書庫の不一致を表すため、S_OK 以外をすべて失敗として扱います。 */
//------------------------------------------------------------------------------
pub(super) fn check(result: i32) -> io::Result<()> {
	// 完了が明示された場合だけ次の処理へ進む
	if result == S_OK {
		Ok(())
	} else {
		Err(io::Error::new(
			io::ErrorKind::InvalidData,
			format!("7z.dll HRESULT 0x{result:08X}"),
		))
	}
}

/// IInStream は seek まで、IOutStream は set_size まで使用します。
#[repr(C)]
struct Methods {
	/// 共通の参照管理です。
	base: Unknown,
	/// Read または Write。バッファーの方向は生成時に固定します。
	transfer: unsafe extern "system" fn(Raw, Raw, u32, *mut u32) -> i32,
	/// 64 bit のファイル位置を変更します。
	seek: unsafe extern "system" fn(Raw, i64, u32, *mut u64) -> i32,
	/// 出力ファイルの長さを変更します。
	set_size: unsafe extern "system" fn(Raw, u64) -> i32,
}

/// 同期ファイルの複製と静的な関数表をまとめて所有します。
#[repr(C)]
struct Stream {
	/// 先頭フィールドは COM の関数表へのポインターです。
	methods: &'static Methods,
	/// 入出力方向と公開できる IID を固定します。
	write: bool,
	/// 呼び出し元とファイル位置を共有します。
	file: File,
}

const _: () = {
	assert!(size_of::<Unknown>() == 3 * size_of::<Raw>());
	assert!(size_of::<Methods>() == 6 * size_of::<Raw>());
};

static METHODS: Methods = Methods {
	base: Unknown {
		query,
		add_ref: add_ref::<Stream>,
		release: release::<Stream>,
	},
	transfer,
	seek,
	set_size,
};

//------------------------------------------------------------------------------
/** ファイルを複製して DLL 向けに保持します。複製に失敗した場合は元のファイルに触れません。 */
//------------------------------------------------------------------------------
fn stream(file: &File, write: bool) -> io::Result<Object<'static>> {
	let value = Arc::new(Stream {
		methods: &METHODS,
		write,
		file: file.try_clone()?,
	});
	Ok(Object {
		raw: Arc::into_raw(value).cast_mut().cast(),
		owner: PhantomData,
	})
}

//------------------------------------------------------------------------------
/** 読み取り用の一参照を作ります。処理終了まで同じファイル位置の並行操作を避けます。 */
//------------------------------------------------------------------------------
pub(super) fn input(file: &File) -> io::Result<Object<'static>> {
	stream(file, false)
}

//------------------------------------------------------------------------------
/** 書き込み用の一参照を作ります。処理終了まで同じファイル位置の並行操作を避けます。 */
//------------------------------------------------------------------------------
pub(super) fn output(file: &File) -> io::Result<Object<'static>> {
	stream(file, true)
}

//------------------------------------------------------------------------------
/**
 * 同じ方向の逐次・位置指定付きインターフェイスに限って参照を渡します。
 * # Safety
 * this は有効な Stream、iid と out はそれぞれ読み書き可能な独立した領域です。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn query(this: Raw, iid: *const GUID, out: *mut Raw) -> i32 {
	// 識別子と返却領域を参照前に確認する
	if out.is_null() || iid.is_null() {
		return E_POINTER;
	}
	// SAFETY: 生存中の Stream と呼び出し元の IID を一時的に借用する。
	let (value, id) = unsafe { (&*this.cast::<Stream>(), &*iid) };
	// ストリームの方向に合わせて要求を検証する
	let kind = if value.write { 2 } else { 1 };
	// SAFETY: 出力一個分の容量があり、失敗時に参照を残さない。
	unsafe {
		*out = ptr::null_mut();
	}
	// 逆方向の操作を持つインターフェースを公開しない
	if !same(id, &IID_IUnknown) && !same(id, &guid(3, kind)) && !same(id, &guid(3, kind + 2)) {
		return E_NOINTERFACE;
	}
	// SAFETY: 呼び出し元が保持する参照があり、新たな一参照を返す。
	unsafe {
		add_ref::<Stream>(this);
		*out = this;
	}
	S_OK
}

//------------------------------------------------------------------------------
/**
 * DLL が追加する一参照を Arc に反映します。戻り値はその時点の参照数です。
 *
 * # Safety
 *
 * this は Arc::into_raw で渡した T で、呼び出しが終わるまで元の所有参照が有効です。
 */
//------------------------------------------------------------------------------
pub(super) unsafe extern "system" fn add_ref<T>(this: Raw) -> u32 {
	// SAFETY: 生存中の T に参照を追加し、対応する Release まで増加分を維持する。
	let shared = unsafe {
		Arc::increment_strong_count(this.cast::<T>());
		ManuallyDrop::new(Arc::from_raw(this.cast::<T>()))
	};
	u32::try_from(Arc::strong_count(&shared)).unwrap_or(u32::MAX)
}

//------------------------------------------------------------------------------
/**
 * DLL の参照を一つ返し、残る参照数の目安を返します。
 *
 * # Safety
 *
 * this は Arc::into_raw または AddRef で取得した T の未解放参照一つです。
 */
//------------------------------------------------------------------------------
pub(super) unsafe extern "system" fn release<T>(this: Raw) -> u32 {
	// SAFETY: 渡した一参照を同じ T の Arc に戻し、関数の末尾で一度だけ解放する。
	let shared = unsafe { Arc::from_raw(this.cast::<T>()) };
	u32::try_from(Arc::strong_count(&shared).saturating_sub(1)).unwrap_or(u32::MAX)
}

//------------------------------------------------------------------------------
/**
 * 同期 I/O を行い、短い読み書きも実際のバイト数で報告します。
 * # Safety
 * this は生存中の Stream。data は size バイトの方向に合った領域、done は NULL または独立した出力です。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn transfer(this: Raw, data: Raw, size: u32, done: *mut u32) -> i32 {
	// SAFETY: 同期呼び出し中に限って Stream を借用する。
	let value = unsafe { &*this.cast::<Stream>() };
	let mut bytes = 0;
	let handle = value.file.as_raw_handle();
	// SAFETY: 方向は生成時に固定し、同期 I/O なので data と bytes は完了まで有効。
	let ok = unsafe {
		// 長さゼロの要求ではバッファに触れず完了する
		if size == 0 {
			1
		// 転送先のない非ゼロ長の要求を拒否する
		} else if data.is_null() {
			return E_POINTER;
		// 出力ストリームの場合だけファイルに書き込む
		} else if value.write {
			WriteFile(handle, data.cast(), size, &mut bytes, ptr::null_mut())
		} else {
			ReadFile(handle, data.cast(), size, &mut bytes, ptr::null_mut())
		}
	};
	// 転送量を要求されたときだけ実績を返す
	if !done.is_null() {
		// SAFETY: 非 NULL なら一個分の書き込みが許可されている。
		unsafe {
			*done = bytes;
		}
	}
	// 進捗のない書き込みを成功扱いして再試行を繰り返さない
	if ok == 0 || (value.write && size != 0 && bytes == 0) {
		E_FAIL
	} else {
		S_OK
	}
}

//------------------------------------------------------------------------------
/**
 * 先頭・現在・末尾を基準にバイト位置を設定します。
 * # Safety
 * this は生存中の Stream。position は NULL または書き込み可能な一要素です。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn seek(this: Raw, offset: i64, origin: u32, position: *mut u64) -> i32 {
	// 先頭・現在地・末尾以外を基準にしない
	if origin > 2 {
		return E_INVALIDARG;
	}
	// SAFETY: 同期ハンドルが有効。新しい位置はローカル変数に受ける。
	let handle = unsafe { (*this.cast::<Stream>()).file.as_raw_handle() };
	let mut next = 0;
	// SAFETY: 位置の基準を検査済みで next は呼び出し終了まで有効。
	if unsafe { SetFilePointerEx(handle, offset, &mut next, origin) } == 0 {
		return E_FAIL;
	}
	// 位置の取得を省略した呼び出しも受け付ける
	if !position.is_null() {
		// SAFETY: 非 NULL なら一個分の書き込みが許可されている。
		unsafe {
			*position = next as u64;
		}
	}
	S_OK
}

//------------------------------------------------------------------------------
/**
 * 出力サイズをバイト単位で設定します。
 * # Safety
 * this は有効な出力ストリームであり、他の位置操作と直列化されています。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn set_size(this: Raw, size: u64) -> i32 {
	// SAFETY: 呼び出し元が Stream への参照を保持する。
	let value = unsafe { &*this.cast::<Stream>() };
	// 入力用の原本は長さを変更しない
	if value.write && value.file.set_len(size).is_ok() {
		S_OK
	} else {
		E_FAIL
	}
}

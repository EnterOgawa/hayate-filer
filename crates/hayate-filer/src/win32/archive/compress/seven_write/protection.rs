//------------------------------------------------------------------------------
/*!
 * - ファイル: protection.rs
 * - 概要: 7z.dll で書庫を作成するときに暗号化設定と今回のパスワードを渡します。
 * - バージョン: 01.00.01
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
	io,
	mem::offset_of,
	ptr,
	sync::atomic::{AtomicBool, Ordering},
};

use windows_sys::{
	Win32::{
		Foundation::{
			E_INVALIDARG, E_OUTOFMEMORY, E_POINTER, S_OK, SysAllocString, SysAllocStringLen,
			SysFreeString, VARIANT_TRUE,
		},
		System::{
			Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0},
			Variant::{VT_BOOL, VT_BSTR, VT_UI4},
		},
	},
	core::{BSTR, GUID, PCWSTR, w},
};

use super::super::super::seven::Object;
use super::{Raw, Secret, Unknown, Update, add_ref, check, guid, invalid, query, release};

/// IUnknown を継承する ICryptoGetTextPassword2 の関数表です。
#[repr(C)]
struct PasswordTable {
	/// 圧縮コールバックと参照数を共有します。
	unknown: Unknown,
	/// パスワードの有無と、DLL が解放する BSTR を返します。
	get: unsafe extern "system" fn(Raw, *mut i32, *mut BSTR) -> i32,
}

/// 同じ書庫の圧縮中に限り、DLL の作業スレッドにも読み取りを許可します。
#[repr(C)]
pub(super) struct Password {
	/// 関数表の位置を固定して DLL に渡します。
	table: &'static PasswordTable,
	/// 終端を含まない UTF-16 を所有し、最後の参照の解放時に消去します。
	text: Option<Secret>,
	/// 指定したパスワードを DLL が取得したかを記録します。
	supplied: AtomicBool,
}

impl Password {
	//------------------------------------------------------------------------------
	/** 入力を引き取り、空や NUL、ZIP で印字可能な ASCII 99 文字を超える指定を拒否します。 */
	//------------------------------------------------------------------------------
	pub(super) fn new(text: Option<Secret>, zip: bool) -> io::Result<Self> {
		// 指定されたパスワードだけを検証する
		if let Some(value) = &text {
			// 空の値や終端文字で保護が失われるのを防ぐ
			if value.is_empty() || value.contains(&0) {
				return Err(invalid());
			}
			// ZIP は 7-Zip の WzAes.h と ZipHandlerOut.cpp の範囲内で文字変換を避ける。
			if zip && (value.len() > 99 || value.iter().any(|c| !(0x20..=0x7e).contains(c))) {
				return Err(io::Error::new(
					io::ErrorKind::InvalidInput,
					"ZIP のパスワードには半角英数字・記号と空白を 99 文字以内で指定してください。",
				));
			}
		// 暗号化 ZIP の作成に必要な値がなければ中止する
		} else if zip {
			return Err(invalid());
		}
		Ok(Self {
			table: &PASSWORD,
			text,
			supplied: AtomicBool::new(false),
		})
	}

	//------------------------------------------------------------------------------
	/** 指定したパスワードが受け取られなかった場合は、作業ファイルの確定を拒否します。 */
	//------------------------------------------------------------------------------
	pub(super) fn check_supplied(&self) -> io::Result<()> {
		// ライブラリが認証情報を取得していなければ成功扱いしない
		if self.text.is_some() && !self.supplied.load(Ordering::Acquire) {
			return Err(io::Error::new(
				io::ErrorKind::Unsupported,
				"7z.dll が暗号化用のパスワードを取得しませんでした。",
			));
		}
		Ok(())
	}
}

//------------------------------------------------------------------------------
/**
 * パスワード用の関数表から、所有元の圧縮コールバックに対して照会します。
 *
 * # Safety
 *
 * this は生存中の Update 内の Password です。iid は GUID 一つ、out は独立したポインター出力領域です。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn password_query(this: Raw, iid: *const GUID, out: *mut Raw) -> i32 {
	// SAFETY: query が返したフィールド位置から同じ Update の先頭を求め、出力の契約を引き継ぐ。
	unsafe { query(this.byte_sub(offset_of!(Update, password)), iid, out) }
}

//------------------------------------------------------------------------------
/**
 * 所有元の参照を一つ増やします。
 *
 * # Safety
 *
 * this は呼び出し中有効な Arc 管理下の Update 内の Password です。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn password_add_ref(this: Raw) -> u32 {
	// SAFETY: 同じ割り当て内の Update の先頭だけを Arc の参照管理に渡す。
	unsafe { add_ref::<Update>(this.byte_sub(offset_of!(Update, password))) }
}

//------------------------------------------------------------------------------
/**
 * 所有元の参照を一つ返し、最後ならパスワードを含む本体を破棄します。
 *
 * # Safety
 *
 * this は取得済みで未解放の Update 一参照に対応する Password です。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn password_release(this: Raw) -> u32 {
	// SAFETY: 取得した一参照に対応する Update の先頭へ戻し、解放した後は触れない。
	unsafe { release::<Update>(this.byte_sub(offset_of!(Update, password))) }
}

//------------------------------------------------------------------------------
/**
 * DLL が作業スレッドから要求したパスワードを複製します。未指定なら未定義、複製失敗ならエラーを返します。
 *
 * # Safety
 *
 * this は有効な Password、defined と output は互いに独立した Int32 と空の BSTR の出力先です。
 * DLL は成功時に受け取った文字列を解放します。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn get(this: Raw, defined: *mut i32, output: *mut BSTR) -> i32 {
	// 出力先が欠けた呼び出しではどちらにも書き込まない
	if defined.is_null() || output.is_null() {
		return E_POINTER;
	}
	// SAFETY: 有効な二つの出力先を未定義に初期化し、参照保持中の入力を共有で借用する。
	let password = unsafe {
		defined.write(0);
		output.write(ptr::null());
		&*this.cast::<Password>()
	};
	// 未設定なら未定義のまま呼び出し元に戻す
	let Some(text) = &password.text else {
		return S_OK;
	};
	// BSTR の文字数を表現できる範囲に限る
	let Ok(length) = u32::try_from(text.len()) else {
		return E_INVALIDARG;
	};
	// SAFETY: 入力の UTF-16 コード単位数を渡し、DLL に引き渡すための BSTR を一つ複製する。
	let copy = unsafe { SysAllocStringLen(text.as_ptr(), length) };
	// 確保失敗時は文字列の所有権を渡さない
	if copy.is_null() {
		return E_OUTOFMEMORY;
	}
	// SAFETY: 初期化済みの独立した出力先に所有権と定義済みフラグを渡す。
	unsafe {
		output.write(copy);
		defined.write(1);
	}
	password.supplied.store(true, Ordering::Release);
	S_OK
}

static PASSWORD: PasswordTable = PasswordTable {
	unknown: Unknown {
		query: password_query,
		add_ref: password_add_ref,
		release: password_release,
	},
	get,
};

/// 書庫ハンドラーが公開する ISetProperties の関数表です。
#[repr(C)]
struct PropertiesTable {
	/// DLL が管理する一参照です。
	unknown: Unknown,
	/// 形式に応じたプロパティ名と値を要素数と共に渡します。
	set: unsafe extern "system" fn(Raw, *const PCWSTR, *const PROPVARIANT, u32) -> i32,
}

const _: () = {
	assert!(size_of::<PasswordTable>() == 4 * size_of::<Raw>());
	assert!(size_of::<PropertiesTable>() == 4 * size_of::<Raw>());
};

//------------------------------------------------------------------------------
/**
 * 7z.dll の新規 ZIP に AES-256、UTF-8 の項目名と既存の圧縮レベルを設定します。
 * 設定が一つでも受け付けられなければ作成を開始しません。
 */
//------------------------------------------------------------------------------
pub(super) fn configure_zip(archive: &Object<'_>, level: u8) -> io::Result<()> {
	let level = *[0_u32, 1, 6, 9].get(level as usize).ok_or_else(invalid)?;
	let properties = archive.query(&guid(6, 3))?;
	let raw = properties.raw();
	// SAFETY: ISetProperties の照会成功後で、所有参照の生存中だけ関数表を借用する。
	let table = unsafe { &**raw.cast::<*const PropertiesTable>() };
	let names = [w!("em"), w!("cu"), w!("x")];
	// SAFETY: 終端付きの静的な文字列を一度だけ複製し、設定後に解放する。
	let method = unsafe { SysAllocString(w!("AES256")) };
	// 方式名を確保できない場合は保護を省略せず中断する
	if method.is_null() {
		return Err(io::ErrorKind::OutOfMemory.into());
	}
	let mut values = [PROPVARIANT_0_0::default(); 3];
	values[0].vt = VT_BSTR;
	values[0].Anonymous.bstrVal = method;
	values[1].vt = VT_BOOL;
	values[1].Anonymous.boolVal = VARIANT_TRUE;
	values[2].vt = VT_UI4;
	values[2].Anonymous.ulVal = level;
	let values = values.map(|value| PROPVARIANT {
		Anonymous: PROPVARIANT_0 { Anonymous: value },
	});
	// SAFETY: 呼び出し中、同数の名前と型付きの値を保持する。BSTR は DLL に借用させた後に解放する。
	let status = unsafe {
		let status = (table.set)(raw, names.as_ptr(), values.as_ptr(), names.len() as u32);
		SysFreeString(method);
		status
	};
	check(status)
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: password.rs
 * - 概要: 7z.dll の書庫オープン時と本文展開時に、今回入力されたパスワードを提供します。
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

use super::{Raw, Unknown, add_ref, guid, release, same};
use std::{
	mem::offset_of,
	ptr,
	sync::atomic::{AtomicBool, Ordering},
};
use windows_sys::{
	Win32::Foundation::{
		E_ABORT, E_NOINTERFACE, E_OUTOFMEMORY, E_POINTER, S_OK, SysAllocStringLen,
	},
	core::{BSTR, GUID, IID_IUnknown},
};
use zeroize::Zeroizing;

/// IPassword.h の ICryptoGetTextPassword です。BSTR の所有権を取得側に渡します。
#[repr(C)]
struct PasswordMethods {
	/// 元の通知先と同じ参照カウントを共有します。
	base: Unknown,
	/// 入力済みパスワードの一時的な複製を取得します。
	get: unsafe extern "system" fn(Raw, *mut BSTR) -> i32,
}

/// IArchive.h の IArchiveOpenCallback です。分割ファイルの取得機能は提供しません。
#[repr(C)]
pub(super) struct OpenMethods {
	/// 参照管理とパスワードの問い合わせです。
	base: Unknown,
	/// 項目数とバイト数の予告です。
	total: extern "system" fn(Raw, *const u64, *const u64) -> i32,
	/// 途中の項目数とバイト数の通知です。
	completed: extern "system" fn(Raw, *const u64, *const u64) -> i32,
}

/// ヘッダー用と本文用で共通の、二つのインターフェイスを持つ通知先です。
#[repr(C)]
pub(super) struct Callback<M: 'static, T, const OPEN: bool> {
	/// オープンまたは展開の関数表で、IUnknown の識別にも使います。
	methods: &'static M,
	/// 別の関数表からも同じ Arc に参照を追加します。
	password_methods: &'static PasswordMethods,
	/// 操作元ワーカーから複製し、DLL 内の別スレッドでも同じ値を参照します。
	value: Option<Zeroizing<Vec<u16>>>,
	/// 初回の問い合わせを記録し、ヘッダーの読み取り失敗と通常の破損を区別します。
	asked: AtomicBool,
	/// 本文の展開時だけ進捗と出力先を保持します。
	pub(super) state: T,
}

/// 書庫を開く段階の通知先です。
pub(super) type Open = Callback<OpenMethods, (), true>;

static OPEN_METHODS: OpenMethods = OpenMethods {
	base: Open::UNKNOWN,
	total: progress,
	completed: progress,
};

//------------------------------------------------------------------------------
/** オープン中の進捗は記録せず、件数とバイト数のポインターが NULL でも成功を返します。 */
//------------------------------------------------------------------------------
extern "system" fn progress(_: Raw, _: *const u64, _: *const u64) -> i32 {
	S_OK
}

//------------------------------------------------------------------------------
/** 操作元のワーカーでパスワードを取得し、書庫を開くための通知先を作成します。 */
//------------------------------------------------------------------------------
pub(super) fn opening() -> Open {
	Open::new(&OPEN_METHODS, ())
}

impl<M, T, const OPEN: bool> Callback<M, T, OPEN> {
	/// 通知先の先頭から操作する IUnknown です。
	pub(super) const UNKNOWN: Unknown = Unknown {
		query: Self::query,
		add_ref: add_ref::<Self>,
		release: release::<Self>,
	};

	/// ICryptoGetTextPassword のアドレスを渡されたときだけ先頭に戻して操作します。
	const PASSWORD: PasswordMethods = PasswordMethods {
		base: Unknown {
			query: Self::query_password,
			add_ref: Self::retain_password,
			release: Self::release_password,
		},
		get: Self::provide,
	};

	//--------------------------------------------------------------------------
	/** 静的な通知表 methods と操作状態 state を受け取り、入力がある場合だけ一時複製を所有します。 */
	//--------------------------------------------------------------------------
	pub(super) fn new(methods: &'static M, state: T) -> Self {
		Self {
			methods,
			password_methods: &Self::PASSWORD,
			value: super::super::super::password().map(Zeroizing::new),
			asked: AtomicBool::new(false),
			state,
		}
	}

	//--------------------------------------------------------------------------
	/** 未入力のまま暗号化された本文を処理しないため、入力済みかを返します。 */
	//--------------------------------------------------------------------------
	pub(super) fn supplied(&self) -> bool {
		self.value.is_some()
	}

	//--------------------------------------------------------------------------
	/** DLL が実際に復号用のパスワードを要求した場合だけ真を返します。 */
	//--------------------------------------------------------------------------
	pub(super) fn asked(&self) -> bool {
		self.asked.load(Ordering::Acquire)
	}

	//--------------------------------------------------------------------------
	/**
	 * 要求されたインターフェイスの一参照を返し、未対応の拡張を拒否します。
	 *
	 * # Safety
	 *
	 * this は生存中の Arc の先頭です。iid と out は読み書き可能な独立した一要素です。
	 */
	//--------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "契約コメントをタブで字下げします。"
	)]
	unsafe extern "system" fn query(this: Raw, iid: *const GUID, out: *mut Raw) -> i32 {
		// 不正な照会で出力先に触れない。
		if iid.is_null() || out.is_null() {
			return E_POINTER;
		}
		// SAFETY: DLL がこの通知中に貸す IID と独立した出力先を一要素だけ参照する。
		let id = unsafe {
			*out = ptr::null_mut();
			&*iid
		};
		// オープンと展開で先頭にある関数表の ABI は異なる。
		let primary = if OPEN {
			same(id, &guid(6, 0x10))
		} else {
			same(id, &guid(6, 0x20)) || same(id, &guid(0, 5))
		};
		// IUnknown の問い合わせには常に共通の先頭アドレスを返す。
		let value = if primary || same(id, &IID_IUnknown) {
			this
		// 認証用インターフェースには専用テーブルの位置を返す
		} else if same(id, &guid(5, 0x10)) {
			this.wrapping_byte_add(offset_of!(Self, password_methods))
		} else {
			return E_NOINTERFACE;
		};
		// SAFETY: this は Arc の先頭で、複製した一参照は該当する Release によって解放される。
		unsafe {
			add_ref::<Self>(this);
			*out = value;
		}
		S_OK
	}

	//--------------------------------------------------------------------------
	/** ICryptoGetTextPassword の this から同じ割り当ての先頭を復元します。値を参照しません。 */
	//--------------------------------------------------------------------------
	fn owner(this: Raw) -> Raw {
		this.wrapping_byte_sub(offset_of!(Self, password_methods))
	}

	//--------------------------------------------------------------------------
	/**
	 * パスワード参照から問い合わせても同じ IUnknown で応答します。
	 *
	 * # Safety
	 *
	 * this は有効なパスワード参照、iid と out は読み書き可能な独立した一要素です。
	 */
	//--------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "契約コメントをタブで字下げします。"
	)]
	unsafe extern "system" fn query_password(this: Raw, iid: *const GUID, out: *mut Raw) -> i32 {
		// SAFETY: query が返した同じ割り当ての内側から、本来の通知先へ戻す。
		unsafe { Self::query(Self::owner(this), iid, out) }
	}

	//--------------------------------------------------------------------------
	/**
	 * パスワード参照を追加し、参照数の目安を返します。
	 *
	 * # Safety
	 *
	 * this は query で取得した有効な ICryptoGetTextPassword の参照です。
	 */
	//--------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "契約コメントをタブで字下げします。"
	)]
	unsafe extern "system" fn retain_password(this: Raw) -> u32 {
		// SAFETY: 問い合わせ時に貸した内側のアドレスから元の Arc を特定する。
		unsafe { add_ref::<Self>(Self::owner(this)) }
	}

	//--------------------------------------------------------------------------
	/**
	 * パスワード参照を一つ返却し、残る参照数の目安を返します。
	 *
	 * # Safety
	 *
	 * this は query または AddRef で取得した未解放のパスワード参照一つです。
	 */
	//--------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "契約コメントをタブで字下げします。"
	)]
	unsafe extern "system" fn release_password(this: Raw) -> u32 {
		// SAFETY: 元の Arc に対する未解放の一参照だけを返す。
		unsafe { release::<Self>(Self::owner(this)) }
	}

	//--------------------------------------------------------------------------
	/**
	 * 入力の複製を DLL に渡し、未入力時は中断します。
	 *
	 * # Safety
	 *
	 * this は生存中のパスワード参照です。out は DLL が解放する空の BSTR 一つ分の書き込み先です。
	 */
	//--------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "契約コメントをタブで字下げします。"
	)]
	unsafe extern "system" fn provide(this: Raw, out: *mut BSTR) -> i32 {
		// 出力のない要求では一時文字列を作らない。
		if out.is_null() {
			return E_POINTER;
		}
		// SAFETY: DLL の所有参照が有効な間に限り、元の Arc を共有借用する。
		let owner = unsafe {
			*out = ptr::null();
			&*Self::owner(this).cast::<Self>()
		};
		owner.asked.store(true, Ordering::Release);
		// 未入力と明示された空文字を区別し、未入力時は呼び出し元に入力を委ねる。
		let Some(value) = &owner.value else {
			return E_ABORT;
		};
		// BSTR のバイト数欄に収まらない入力は切り詰めない。
		if value.len() > (u32::MAX / 2) as usize {
			return E_OUTOFMEMORY;
		}
		// SAFETY: 終端を含まない UTF-16 の長さを指定して複製し、成功時は DLL に所有権を渡す。
		let copy = unsafe { SysAllocStringLen(value.as_ptr(), value.len() as u32) };
		// 確保失敗を空パスワードとして処理しない。
		if copy.is_null() {
			return E_OUTOFMEMORY;
		}
		// SAFETY: 呼び出し元が一つの BSTR の出力領域を保証している。
		unsafe { *out = copy };
		S_OK
	}
}

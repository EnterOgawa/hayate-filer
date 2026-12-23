//------------------------------------------------------------------------------
/*!
 * - ファイル: seven_write.rs
 * - 概要: 7z.dll の IOutArchive に検査済みの項目を渡し、7z または暗号化 ZIP を作成します。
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

mod protection;

use std::{
	fs::{File, Metadata},
	io::{self, Seek},
	mem::offset_of,
	os::windows::fs::MetadataExt,
	panic::{AssertUnwindSafe, catch_unwind},
	ptr,
	sync::{Arc, OnceLock},
};

use windows_sys::{
	Win32::{
		Foundation::{
			E_FAIL, E_INVALIDARG, E_NOINTERFACE, E_OUTOFMEMORY, E_POINTER, FILETIME, S_OK,
			SysAllocStringLen, VARIANT_FALSE, VARIANT_TRUE,
		},
		System::{
			Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0},
			Variant::{VT_BOOL, VT_BSTR, VT_FILETIME, VT_UI8},
		},
	},
	core::{GUID, IID_IUnknown},
};

use super::super::Secret;
use super::super::seven::{
	Library, Raw, Unknown, add_ref, check, guid, input, output, release, same,
};
use super::{ItemWriter, invalid, payload_size};
use protection::Password;

// 7-Zip の形式番号と、新規書庫で設定する項目プロパティの識別子。
const FORMAT_ZIP: u8 = 1;
const FORMAT_7Z: u8 = 7;
const PATH: u32 = 3;
const IS_DIR: u32 = 6;
const SIZE: u32 = 7;
const MODIFIED: u32 = 12;

/// 7z.dll が所有する IOutArchive のメソッド表です。
#[repr(C)]
struct OutArchiveTable {
	/// 参照の取得と解放です。
	unknown: Unknown,
	/// 出力ストリーム、項目数、コールバックを渡して書庫を作成します。
	update_items: unsafe extern "system" fn(Raw, Raw, u32, Raw) -> i32,
	/// 新規作成では使用しない時刻形式の照会です。
	get_file_time_type: unsafe extern "system" fn(Raw, *mut u32) -> i32,
}

/// IProgress を継承する IArchiveUpdateCallback のメソッド表です。
#[repr(C)]
struct UpdateTable {
	/// 同じ実体のインターフェースを返し、参照数を管理します。
	unknown: Unknown,
	/// 処理予定の総量を受け取ります。
	set_total: unsafe extern "system" fn(Raw, u64) -> i32,
	/// 完了した処理量を受け取ります。
	set_completed: unsafe extern "system" fn(Raw, *const u64) -> i32,
	/// 新規入力であることを返します。
	get_update_item_info: unsafe extern "system" fn(Raw, u32, *mut i32, *mut i32, *mut u32) -> i32,
	/// 指定された項目の属性を返します。
	get_property: unsafe extern "system" fn(Raw, u32, u32, *mut PROPVARIANT) -> i32,
	/// 本文の読み取り用ストリームを渡します。
	get_stream: unsafe extern "system" fn(Raw, u32, *mut Raw) -> i32,
	/// 個々の処理結果を受け取ります。
	set_operation_result: unsafe extern "system" fn(Raw, i32) -> i32,
}

// Windows の COM メソッド表は各スロットがポインター一つで、先頭三つは IUnknown。
const _: () = {
	assert!(size_of::<OutArchiveTable>() == 5 * size_of::<Raw>());
	assert!(size_of::<UpdateTable>() == 9 * size_of::<Raw>());
};

/// 検査時の名前、属性と読み取り対象を 7z.dll からの要求に備えて保持します。
struct Item {
	/// 書庫内の相対パスです。終端を含まない UTF-16 で保持します。
	name: Vec<u16>,
	/// 通常ファイルの読み取り専用ハンドルです。フォルダは本文を持ちません。
	source: Option<File>,
	/// 本文の長さ（byte）です。
	size: u64,
	/// 1601 年からの 100 ns 単位の最終更新時刻です。
	modified: u64,
}

/// 先頭に COM メソッド表を配置し、圧縮開始後は DLL の内部スレッドからも共有します。
#[repr(C)]
struct Update {
	/// DLL に渡す IArchiveUpdateCallback の関数表です。
	table: &'static UpdateTable,
	/// 同じ参照数で共有する ICryptoGetTextPassword2 と、この圧縮だけに使う入力です。
	password: Password,
	/// 共通の上限検査後に登録した順序を維持し、圧縮開始後は追加しません。
	items: Vec<Item>,
	/// DLL が返す汎用エラーで失われないよう、最初の入力エラーを保持します。
	error: OnceLock<io::Error>,
}

impl ItemWriter for Update {
	//------------------------------------------------------------------------------
	/** 検査時の入力を複製して登録します。複製に失敗した場合は書庫を作成せず全入力を解放します。 */
	//------------------------------------------------------------------------------
	fn add(&mut self, name: &str, source: &File, metadata: &Metadata) -> io::Result<()> {
		// フォルダは列挙後に開き直さず、通常ファイルだけを圧縮完了まで読み取り専用で保持する。
		let source = metadata.is_file().then(|| source.try_clone()).transpose()?;
		self.items.push(Item {
			name: name.encode_utf16().collect(),
			source,
			size: payload_size(metadata),
			modified: metadata.last_write_time(),
		});
		Ok(())
	}
}

//------------------------------------------------------------------------------
/**
 * 対応するインターフェースなら本体の参照を一つ増やし、要求された関数表の位置を返します。
 *
 * # Safety
 *
 * this は Arc から渡した有効な Update、iid は照会する GUID、result は独立した
 * ポインター一つ分の書き込み領域を指します。呼び出し中は本体の参照を保持します。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn query(this: Raw, iid: *const GUID, result: *mut Raw) -> i32 {
	// 出力領域がなければ参照を追加しない。
	if result.is_null() || iid.is_null() {
		return E_POINTER;
	}
	// SAFETY: 呼び出し側の GUID を照会中だけ借用する。
	let iid = unsafe { &*iid };
	// パスワード照会には専用の関数表を返す
	let interface = if same(iid, &guid(5, 0x11)) {
		// SAFETY: repr(C) の Update 内にある Password の先頭にも COM 関数表を置いている。
		unsafe { this.byte_add(offset_of!(Update, password)) }
	// 基底インターフェースの識別子も同じ所有元へ戻す
	} else if same(iid, &IID_IUnknown) || same(iid, &guid(0, 5)) || same(iid, &guid(6, 0x80)) {
		// IUnknown と IProgress は IArchiveUpdateCallback の先頭部分を共有する。
		this
	} else {
		// SAFETY: 未対応の照会では呼び出し側の出力一つだけを NULL にする。
		unsafe { result.write(ptr::null_mut()) };
		return E_NOINTERFACE;
	};
	// SAFETY: 本体は生存しており、呼び出し元へ Release 一回分を渡す。
	unsafe {
		add_ref::<Update>(this);
		result.write(interface);
	}
	S_OK
}

//------------------------------------------------------------------------------
/** 進捗通知を表示しないため、処理総量の通知だけを受理します。 */
//------------------------------------------------------------------------------
extern "system" fn set_total(_this: Raw, _total: u64) -> i32 {
	S_OK
}

//------------------------------------------------------------------------------
/** 完了量の通知を受理します。省略可能な値を参照せず、処理を継続します。 */
//------------------------------------------------------------------------------
extern "system" fn set_completed(_this: Raw, _completed: *const u64) -> i32 {
	S_OK
}

//------------------------------------------------------------------------------
/**
 * 項目ごとに属性と本文を新規に取り込み、既存書庫からの流用を行わないよう指定します。
 *
 * # Safety
 *
 * this は生存中の Update です。NULL でない出力引数は、それぞれ独立した
 * 32 bit 整数一つ分の書き込み領域を指します。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn get_update_item_info(
	this: Raw,
	index: u32,
	data: *mut i32,
	properties: *mut i32,
	original: *mut u32,
) -> i32 {
	// SAFETY: UpdateItems の開始後は登録済みの一覧を共有参照するだけである。
	let callback = unsafe { &*this.cast::<Update>() };
	// 未登録の番号では出力を開始させない。
	if index as usize >= callback.items.len() {
		return E_INVALIDARG;
	}
	// 二つの出力は別々に省略できる。要求された場合にだけ新規取得を指定する。
	for flag in [data, properties] {
		// NULL はそのフラグの問い合わせがないことを表す。
		if !flag.is_null() {
			// SAFETY: 有効な出力領域に Int32 一つを書き込む。
			unsafe { flag.write(1) };
		}
	}
	// 既存書庫の番号を問い合わせられた場合は未割り当てを示す。
	if !original.is_null() {
		// SAFETY: SDK が指定する未割り当て番号を UInt32 一つ分に書き込む。
		unsafe { original.write(u32::MAX) };
	}
	S_OK
}

//------------------------------------------------------------------------------
/**
 * 登録した項目の属性を返します。名前の BSTR は成功時に DLL へ所有権を渡します。
 *
 * # Safety
 *
 * this は生存中の Update、result は VT_EMPTY に初期化した独立の PROPVARIANT
 * 一つを指します。DLL は取得後に値を解放する必要があります。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn get_property(
	this: Raw,
	index: u32,
	property: u32,
	result: *mut PROPVARIANT,
) -> i32 {
	// SAFETY: 登録済みの属性は呼び出し中不変で、DLL 側で書き換えない。
	let callback = unsafe { &*this.cast::<Update>() };
	// 不正な番号や出力先では BSTR を確保しない。
	let Some(item) = callback.items.get(index as usize) else {
		return E_INVALIDARG;
	};
	// 書き込み先がない場合は領域を参照しない。
	if result.is_null() {
		return E_POINTER;
	}
	let mut value = PROPVARIANT_0_0::default();
	// 7-Zip の型に従い、指定しない属性は既定値の VT_EMPTY のまま返す。
	match property {
		PATH => {
			// UTF-16 のコード単位数を OLE の長さに収める。
			let Ok(length) = u32::try_from(item.name.len()) else {
				return E_INVALIDARG;
			};
			// SAFETY: length 個の UTF-16 文字を同期的に複製し、成功後は DLL が解放する。
			let path = unsafe { SysAllocStringLen(item.name.as_ptr(), length) };
			// 名前の欠落した書庫を作らせない。
			if path.is_null() {
				return E_OUTOFMEMORY;
			}
			value.vt = VT_BSTR;
			value.Anonymous.bstrVal = path;
		}
		IS_DIR => {
			value.vt = VT_BOOL;
			// 空ファイルもハンドルがあるため、フォルダと明確に区別できる。
			value.Anonymous.boolVal = if item.source.is_none() {
				VARIANT_TRUE
			} else {
				VARIANT_FALSE
			};
		}
		SIZE => {
			value.vt = VT_UI8;
			value.Anonymous.uhVal = item.size;
		}
		MODIFIED => {
			value.vt = VT_FILETIME;
			// 64 bit の時刻を FILETIME の下位・上位 32 bit に分けて保持する。
			value.Anonymous.filetime = FILETIME {
				dwLowDateTime: item.modified as u32,
				dwHighDateTime: (item.modified >> 32) as u32,
			};
		}
		_ => {}
	}
	// SAFETY: 呼び出し側で空に初期化された領域へ、種別と共用体の値をまとめて渡す。
	unsafe {
		result.write(PROPVARIANT {
			Anonymous: PROPVARIANT_0 { Anonymous: value },
		})
	};
	S_OK
}

//------------------------------------------------------------------------------
/**
 * 検査時と同じファイルを読むための参照を一つ DLL へ渡します。
 * フォルダは NULL、ファイルの取得失敗時は項目を飛ばさず書庫全体を中止します。
 *
 * # Safety
 *
 * this は生存中の Update、result は独立したストリームポインター一つ分の
 * 出力領域です。DLL は受け取ったストリームを読み取り後に Release します。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn get_stream(this: Raw, index: u32, result: *mut Raw) -> i32 {
	// 欠落した出力先には所有権を渡せない。
	if result.is_null() {
		return E_POINTER;
	}
	// SAFETY: 呼び出し元の独立した出力先を、フォルダまたは失敗時の値にする。
	unsafe { result.write(ptr::null_mut()) };
	// SAFETY: 呼び出し中は Update の参照を保持し、属性とハンドルは共有参照に限定する。
	let callback = unsafe { &*this.cast::<Update>() };
	// 要求された番号と異なるファイルは返さない。
	let Some(item) = callback.items.get(index as usize) else {
		return E_INVALIDARG;
	};
	// フォルダには本文がないため、成功と NULL を同時に返す。
	let Some(source) = &item.source else {
		return S_OK;
	};
	// 作成中に panic が起きても DLL へ伝播させず、この書庫全体を破棄する。
	match catch_unwind(AssertUnwindSafe(|| input(source))) {
		Ok(Ok(stream)) => {
			// SAFETY: 出力先へ ISequentialInStream の所有参照を一つ移譲する。
			unsafe { result.write(stream.into_raw()) };
			S_OK
		}
		Ok(Err(error)) => {
			// 同時失敗でも最初の OS エラーを優先する。
			callback.error.get_or_init(|| error);
			E_FAIL
		}
		Err(_) => E_FAIL,
	}
}

//------------------------------------------------------------------------------
/** 一項目でも圧縮に失敗した場合は書庫全体の作成を中止させます。 */
//------------------------------------------------------------------------------
extern "system" fn set_operation_result(_this: Raw, result: i32) -> i32 {
	// 7-Zip の処理結果で kOK だけを成功とする。
	if result == 0 { S_OK } else { E_FAIL }
}

// DLL が作業スレッドから参照できるよう、メソッド表はプロセス終了まで不変とする。
static UPDATE: UpdateTable = UpdateTable {
	unknown: Unknown {
		query,
		add_ref: add_ref::<Update>,
		release: release::<Update>,
	},
	set_total,
	set_completed,
	get_update_item_info,
	get_property,
	get_stream,
	set_operation_result,
};

//------------------------------------------------------------------------------
/**
 * ワーカーで検査済みの項目を収集し、7z.dll に新しい書庫の作成を依頼します。
 *
 * # Arguments
 *
 * - `file`: 呼び出し元が排他作成した空の作業ファイル。確定は呼び出し元に委ねます。
 * - `zip_level`: 暗号化 ZIP の圧縮設定です。省略時は 7z を作成します。
 * - `password`: 今回だけ使う終端なしの UTF-16。未指定を許すのは 7z の場合だけです。
 * - `visit`: 入力を検査し、読み取り位置が先頭の各項目を一度ずつ登録する処理です。
 *
 * # Errors
 *
 * 暗号化対象がない場合、列挙の中断、DLL の失敗、読み取り不足では入力を変更せず、未確定の出力は
 * 呼び出し元が作業領域と共に破棄します。入力の本文をメモリに一括保持しません。
 */
//------------------------------------------------------------------------------
pub(super) fn write(
	file: &File,
	zip_level: Option<u8>,
	password: Option<Secret>,
	visit: impl FnOnce(&mut dyn ItemWriter) -> io::Result<()>,
) -> io::Result<()> {
	let protected = password.is_some();
	let password = Password::new(password, zip_level.is_some())?;
	let library = Library::load()?;
	// ZIP 固有の圧縮設定がある場合は ZIP の書き手を作る
	let archive = if let Some(level) = zip_level {
		let archive = library.create(FORMAT_ZIP, true)?;
		protection::configure_zip(&archive, level)?;
		archive
	} else {
		library.create(FORMAT_7Z, true)?
	};
	let mut callback = Update {
		table: &UPDATE,
		password,
		items: Vec::new(),
		error: OnceLock::new(),
	};
	visit(&mut callback)?;
	// フォルダ名は暗号化されず、7z では空ファイルにも暗号化対象のストリームがない。
	if protected
		&& !callback
			.items
			.iter()
			.any(|item| item.source.is_some() && (zip_level.is_some() || item.size != 0))
	{
		return Err(io::Error::new(
			io::ErrorKind::InvalidInput,
			"暗号化するファイルの内容がありません。",
		));
	}
	let count = u32::try_from(callback.items.len()).map_err(|_| invalid())?;
	let stream = output(file)?;
	let raw = archive.raw();
	// SAFETY: 生成時に IOutArchive を指定。DLL とインターフェースは呼び出し完了まで保持する。
	let table = unsafe { &**raw.cast::<*const OutArchiveTable>() };
	let context = Arc::into_raw(Arc::new(callback));
	// SAFETY: 出力と登録済みの全項目を同期呼び出し中保持し、DLL の内部スレッドにも
	// 不変の一覧と参照管理付きのストリームだけを公開する。
	let status =
		unsafe { (table.update_items)(raw, stream.raw(), count, context.cast_mut().cast()) };
	// SAFETY: 呼び出し側が所有した Arc 一つを復元する。DLL が保持した分は Release で返却される。
	let callback = unsafe { Arc::from_raw(context) };
	drop(archive);
	drop(stream);
	let callback = Arc::try_unwrap(callback)
		.map_err(|_| io::Error::other("7z.dll が入力を解放しませんでした。"))?;
	// ハンドルの複製で失敗した場合は元の OS エラーを優先する。
	if let Some(error) = callback.error.into_inner() {
		return Err(error);
	}
	check(status)?;
	// 互換 DLL がパスワードを要求しないまま出力した書庫は確定しない。
	callback.password.check_supplied()?;
	// ストリームは try_clone で位置を共有する。全通常ファイルで宣言長まで読んだことを検査する。
	for item in callback.items {
		// 短い入力を正常な項目として扱わず、書庫全体の確定を拒否する。
		if let Some(mut file) = item.source
			&& file.stream_position()? != item.size
		{
			return Err(io::Error::new(
				io::ErrorKind::InvalidData,
				"圧縮元の読み取り量が宣言したサイズと一致しません。",
			));
		}
	}
	Ok(())
}

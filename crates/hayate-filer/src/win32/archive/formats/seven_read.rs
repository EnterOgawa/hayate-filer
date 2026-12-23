//------------------------------------------------------------------------------
/*!
 * - ファイル: seven_read.rs
 * - 概要: 7z.dll から書庫内の項目と本文を受け取り、安全な相対名だけを展開します。
 * - バージョン: 01.02.01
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

mod password;

use std::{
	fs::File,
	io::{self, Read, Seek, Write},
	panic::{AssertUnwindSafe, catch_unwind},
	ptr, slice,
	sync::{Arc, Mutex},
};

use flate2::Crc;
use windows_sys::{
	Win32::{
		Foundation::{E_FAIL, E_NOINTERFACE, E_POINTER, S_OK, SysStringByteLen},
		Storage::FileSystem::{FILE_ATTRIBUTE_DEVICE, FILE_ATTRIBUTE_REPARSE_POINT},
		System::{
			Com::StructuredStorage::{PROPVARIANT, PropVariantClear},
			Variant::{VT_BOOL, VT_BSTR, VT_EMPTY, VT_UI4, VT_UI8},
		},
	},
	core::{GUID, IID_IUnknown},
};

use super::super::password_required;
use super::super::seven::{Library, Raw, Unknown, add_ref, check, guid, input, release, same};
use super::{ITEM_LIMIT, Target, invalid, tgz, zip};

// 7-Zip の PropID.h にある項目・書庫のプロパティ番号。
const PATH: u32 = 3;
const IS_DIR: u32 = 6;
const SIZE: u32 = 7;
const ATTRIB: u32 = 9;
const ENCRYPTED: u32 = 15;
const SPLIT_BEFORE: u32 = 16;
const SPLIT_AFTER: u32 = 17;
const IS_ANTI: u32 = 21;
const IS_VOLUME: u32 = 35;
const PHYSICAL_SIZE: u32 = 44;
const POSIX_ATTRIB: u32 = 53;
const SYMLINK: u32 = 54;
const ERROR: u32 = 55;
const ALT_STREAM: u32 = 63;
const DELETED: u32 = 65;
const ERROR_FLAGS: u32 = 71;
const WARNING_FLAGS: u32 = 72;
const NT_REPARSE: u32 = 89;
const HARD_LINK: u32 = 90;
const COPY_LINK: u32 = 95;

// 属性の上位 16 ビットに記録された POSIX 種別。リンクと特殊ファイルは許可しない。
const POSIX_TYPE: u32 = 0o170000;
const DIRECTORY: u32 = 0o040000;
const FILE: u32 = 0o100000;

/// IArchive.h の IInArchive のうち GetArchiveProperty までの関数表です。
#[repr(C)]
struct InArchive {
	/// DLL が所有する参照管理です。
	base: Unknown,
	/// 先頭の探索範囲を指定して入力を開きます。
	open: unsafe extern "system" fn(Raw, Raw, *const u64, Raw) -> i32,
	/// 入力を閉じ、読み取り資源を返します。
	close: unsafe extern "system" fn(Raw) -> i32,
	/// 明示された項目数を取得します。
	count: unsafe extern "system" fn(Raw, *mut u32) -> i32,
	/// 項目番号とプロパティ番号から値を取得します。
	property: unsafe extern "system" fn(Raw, u32, u32, *mut PROPVARIANT) -> i32,
	/// 昇順の番号列で取り出す項目を指定します。
	extract: unsafe extern "system" fn(Raw, *const u32, u32, i32, Raw) -> i32,
	/// 書庫全体のプロパティを取得します。
	archive_property: unsafe extern "system" fn(Raw, u32, *mut PROPVARIANT) -> i32,
}

/// DLL が書き込む値を、途中で処理を中止した場合も一度だけ解放します。
#[derive(Default)]
struct Property(PROPVARIANT);

impl Drop for Property {
	//------------------------------------------------------------------------------
	/** VT_EMPTY から初期化された値を返します。解放失敗時も同じ領域の解放を繰り返しません。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: DLL から所有権を受け取った値、または空の PROPVARIANT で、借用は終了している。
		unsafe { PropVariantClear(&mut self.0) };
	}
}

impl Property {
	//------------------------------------------------------------------------------
	/** PROPVARIANT の先頭にある型識別子を返します。 */
	//------------------------------------------------------------------------------
	fn kind(&self) -> u16 {
		// SAFETY: 全ての値で先頭の VARTYPE は初期化済み。
		unsafe { self.0.Anonymous.Anonymous.vt }
	}

	//------------------------------------------------------------------------------
	/** 未定義なら偽、定義済みなら VT_BOOL の真偽を返し、異なる型は拒否します。 */
	//------------------------------------------------------------------------------
	fn flag(&self) -> io::Result<bool> {
		// 不明な型の値を「属性なし」と扱わない。
		match self.kind() {
			VT_EMPTY => Ok(false),
			// SAFETY: VT_BOOL を確認し、対応する共用体のメンバーだけを読む。
			VT_BOOL => Ok(unsafe { self.0.Anonymous.Anonymous.Anonymous.boolVal } != 0),
			_ => Err(invalid()),
		}
	}

	//------------------------------------------------------------------------------
	/** 未定義と 0 を区別して符号なし整数を返し、その他の型は拒否します。 */
	//------------------------------------------------------------------------------
	fn number(&self) -> io::Result<Option<u64>> {
		// CAB の 32 ビット値と 7z 等の 64 ビット値を同じ単位で扱う。
		match self.kind() {
			VT_EMPTY => Ok(None),
			// SAFETY: VT_UI4 に対応する初期化済みの 32 ビットだけを読む。
			VT_UI4 => Ok(Some(u64::from(unsafe {
				self.0.Anonymous.Anonymous.Anonymous.ulVal
			}))),
			// SAFETY: VT_UI8 に対応する初期化済みの 64 ビットだけを読む。
			VT_UI8 => Ok(Some(unsafe { self.0.Anonymous.Anonymous.Anonymous.uhVal })),
			_ => Err(invalid()),
		}
	}

	//------------------------------------------------------------------------------
	/** 属性値を 32 ビットで取得し、未定義なら 0、範囲外ならエラーを返します。 */
	//------------------------------------------------------------------------------
	fn attributes(&self) -> io::Result<u32> {
		u32::try_from(self.number()?.unwrap_or_default()).map_err(|_| invalid())
	}

	//------------------------------------------------------------------------------
	/** BSTR の長さで UTF-16 名を取り出し、埋め込み NUL を含めて相対パスの検査を行います。 */
	//------------------------------------------------------------------------------
	fn name(&self, directory: bool, zip: bool) -> io::Result<String> {
		// パスを取得できない場合は入力名などから補わない。
		if self.kind() != VT_BSTR {
			return Err(invalid());
		}
		// SAFETY: VT_BSTR であることを確認済み。SysStringByteLen は NULL に対して 0 を返す。
		let name = unsafe { self.0.Anonymous.Anonymous.Anonymous.bstrVal };
		// SAFETY: self の生存中に DLL から受け取った BSTR のバイト数だけを取得する。
		let bytes = unsafe { SysStringByteLen(name) };
		// 空の名前、不完全なコード単位、共通上限を超える名前をコピーしない。
		if bytes == 0 || bytes % 2 != 0 || bytes > 32_767 * 2 {
			return Err(invalid());
		}
		// SAFETY: BSTR の長さは偶数で非ゼロ。終端を含めず self の借用中だけ読む。
		let units = unsafe { slice::from_raw_parts(name, bytes as usize / 2) };
		let text = String::from_utf16(units).map_err(|_| invalid())?;
		// ZIP は空の階層や "." を正規化せず、通常の ZIP と同じ Listing の検査へ渡す。
		if zip {
			let mut name = text.replace('\\', "/");
			// 明示フォルダの末尾に限って区切り一文字を許可する。
			if directory && name.ends_with('/') {
				name.pop();
			}
			return Ok(name);
		}
		let path = tgz::relative(text.as_bytes(), directory)?;
		Ok(path.to_str().ok_or_else(invalid)?.replace('\\', "/"))
	}
}

/// 入力と DLL が有効なワーカー内でのみ使う、オープン済みの書庫です。
struct Reader<'a> {
	/// IInArchive の借用ポインターです。所有参照は entries が保持します。
	raw: Raw,
	/// 借用先の DLL が提供する関数表です。
	methods: &'a InArchive,
	/// DLL が返した明示項目数です。
	count: u32,
}

/// 展開を開始する前に検証した項目です。持ち出す情報を名前、種類、サイズに限定します。
struct Entry {
	/// 共通検査を通過した相対名です。
	name: String,
	/// 通常のフォルダなら真です。
	directory: bool,
	/// 展開後のバイト数です。
	size: u64,
	/// 本文の復号エラーと平文の破損を区別します。
	encrypted: bool,
	/// 認証コードで検証する AE-2 を除き、ZIP 本文は中央の CRC とも照合します。
	crc: Option<u32>,
}

impl Reader<'_> {
	//------------------------------------------------------------------------------
	/** 番号を指定した項目または書庫全体の属性値を返します。取得失敗時にも出力領域を解放します。 */
	//------------------------------------------------------------------------------
	fn get(&self, index: Option<u32>, id: u32) -> io::Result<Property> {
		let mut value = Property::default();
		// 番号の範囲を確認し、書庫全体のプロパティは別の関数から取得する。
		match index {
			Some(index) if index < self.count => {
				// SAFETY: 開いた書庫と検証済みの項目番号、空の出力領域一つを渡す。
				check(unsafe { (self.methods.property)(self.raw, index, id, &mut value.0) })?;
			}
			Some(_) => return Err(invalid()),
			None => {
				// SAFETY: 書庫はこのワーカーが排他的に使用し、出力は VT_EMPTY で初期化済み。
				check(unsafe { (self.methods.archive_property)(self.raw, id, &mut value.0) })?;
			}
		}
		Ok(value)
	}

	//------------------------------------------------------------------------------
	/** 分割、リンク、特殊項目を拒否し、ZIP の場合は事前検査した record とも照合します。 */
	//------------------------------------------------------------------------------
	fn entry(&self, index: u32, record: Option<&zip::Entry>) -> io::Result<Entry> {
		let get = |id| self.get(Some(index), id);
		// 削除指示や別ストリームも通常ファイルへの書き換えを認めない。
		for id in [SPLIT_BEFORE, SPLIT_AFTER, IS_ANTI, ALT_STREAM, DELETED] {
			// 属性の有無を問わず、明示的に禁止する指定があれば中止する。
			if get(id)?.flag()? {
				return Err(invalid());
			}
		}
		// リンク先を解釈したり開いたりせず、属性が存在する段階で拒否する。
		for id in [SYMLINK, HARD_LINK, COPY_LINK, NT_REPARSE] {
			// 不正な空のリンク先も受け付けない。
			if get(id)?.kind() != VT_EMPTY {
				return Err(invalid());
			}
		}
		let directory = get(IS_DIR)?.flag()?;
		let attrs = get(ATTRIB)?.attributes()?;
		let posix = get(POSIX_ATTRIB)?.attributes()?;
		// Windows の再解析属性のほか、Unix 系書庫のファイル種別も個別に検査する。
		let expected = if directory { DIRECTORY } else { FILE };
		// リンクやデバイスを通常の展開先に混在させない
		if attrs & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DEVICE) != 0
			|| [attrs >> 16, posix].iter().any(|&mode| {
				let kind = mode & POSIX_TYPE;
				kind != 0 && kind != expected
			}) {
			return Err(invalid());
		}
		// ISO のフォルダには本文サイズが定義されない。通常ファイルでは必ず記録値を要求する。
		let size = match get(SIZE)?.number()? {
			Some(size) => size,
			None if directory => 0,
			None => return Err(invalid()),
		};
		let encrypted = get(ENCRYPTED)?.flag()?;
		// ZIP の中央ディレクトリで検査した属性やサイズと矛盾する結果は採用しない。
		if let Some(record) = record
			&& (record.size != size
				|| record.encrypted != encrypted
				|| (record.directory && !directory))
		{
			return Err(invalid());
		}
		Ok(Entry {
			name: get(PATH)?.name(directory, record.is_some())?,
			directory,
			size,
			encrypted,
			crc: record.filter(|r| !r.authenticated).map(|r| r.crc),
		})
	}

	//------------------------------------------------------------------------------
	/** 書庫全体のエラー、分割、暗号化、物理サイズの不足を確認し、破損を示す警告でも中止します。 */
	//------------------------------------------------------------------------------
	fn validate(&self, length: u64, extension: &str, supplied: bool) -> io::Result<()> {
		let get = |id| self.get(None, id);
		// 7z の復元されたヘッダーや途中で切れた CAB も、正常な書庫として処理しない。
		if self.count as usize > ITEM_LIMIT
			|| get(ERROR_FLAGS)?.attributes()? != 0
			|| get(WARNING_FLAGS)?.attributes()? != 0
			|| get(ERROR)?.kind() != VT_EMPTY
			|| get(IS_VOLUME)?.flag()?
			|| get(PHYSICAL_SIZE)?
				.number()?
				.is_some_and(|size| size > length || (extension == "7z" && size != length))
		{
			return Err(invalid());
		}
		// 暗号化を宣言した書庫を未入力のまま開かない。
		if get(ENCRYPTED)?.flag()? && !supplied {
			return Err(password_required());
		}
		Ok(())
	}
}

/// IArchiveExtractCallback の関数表です。進捗の通知は展開先の状態に触れません。
#[repr(C)]
struct ExtractMethods {
	/// IUnknown の参照管理です。
	base: Unknown,
	/// 展開量の予告を受け取ります。
	total: unsafe extern "system" fn(Raw, u64) -> i32,
	/// 途中の進捗を受け取ります。
	completed: unsafe extern "system" fn(Raw, *const u64) -> i32,
	/// 項目単位で書き込み先を決めます。
	stream: unsafe extern "system" fn(Raw, u32, *mut Raw, i32) -> i32,
	/// 展開方法を確認します。
	prepare: unsafe extern "system" fn(Raw, i32) -> i32,
	/// CRC などの項目単位の結果を受け取ります。
	result: unsafe extern "system" fn(Raw, i32) -> i32,
}

/// ISequentialOutStream の関数表です。位置やファイル長の変更は公開しません。
#[repr(C)]
struct WriteMethods {
	/// IUnknown の参照管理です。
	base: Unknown,
	/// 宣言されたサイズ以内の本文を受け取ります。
	write: unsafe extern "system" fn(Raw, *const u8, u32, *mut u32) -> i32,
}

/// DLL と Arc で所有権を共有します。処理スレッドが変わっても状態は排他的に更新します。
#[repr(C)]
struct Sink {
	/// COM インターフェイスの先頭に置く静的な関数表です。
	methods: &'static WriteMethods,
	/// 失敗後は作業を続けず、最初のエラーを呼び出し元に返します。
	state: Mutex<io::Result<Body>>,
}

/// 全項目の選択・作成・完了を記録します。
struct Extraction {
	/// DLL のインデックスに対応する検証済みの項目。取得されたら None にします。
	items: Vec<Option<Entry>>,
	/// 一覧時は None です。選択時は開始時点の項目名を保持します。
	output: Option<tgz::Output>,
	/// SetOperationResult の通知を待っている本文です。
	current: Option<Arc<Sink>>,
}

/// 一項目の本文受け取り状態です。
struct Body {
	/// 選択した通常ファイルだけに書き込み、未選択時も実際のサイズを検査します。
	file: Option<File>,
	/// 検査済みの展開サイズに対して、まだ受け取っていないバイト数です。
	remaining: u64,
	/// パスワードの再入力が必要な項目かどうかです。
	encrypted: bool,
	/// ZIP の中央ディレクトリにある CRC と本文から計算した CRC の組です。
	crc: Option<(u32, Crc)>,
}

/// 展開通知の受け取り先です。
type Callback = password::Callback<ExtractMethods, Mutex<io::Result<Extraction>>, false>;

static EXTRACT: ExtractMethods = ExtractMethods {
	base: Callback::UNKNOWN,
	total,
	completed,
	stream,
	prepare,
	result,
};

static WRITE: WriteMethods = WriteMethods {
	base: Unknown {
		query,
		add_ref: add_ref::<Sink>,
		release: release::<Sink>,
	},
	write,
};

//------------------------------------------------------------------------------
/**
 * 当該関数表で扱えるインターフェイスにだけ一参照を渡します。
 *
 * # Safety
 *
 * this は Sink の Arc から渡した有効な参照です。iid と out は読み書き可能な独立した一要素です。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn query(this: Raw, iid: *const GUID, out: *mut Raw) -> i32 {
	// 不正な照会で出力領域へアクセスしない。
	if iid.is_null() || out.is_null() {
		return E_POINTER;
	}
	// SAFETY: 呼び出し中に一つの IID を借用し、失敗時の出力を NULL にする。
	let id = unsafe {
		*out = ptr::null_mut();
		&*iid
	};
	// 出力には IUnknown と ISequentialOutStream だけを公開する。
	if !same(id, &IID_IUnknown) && !same(id, &guid(3, 2)) {
		return E_NOINTERFACE;
	}
	// SAFETY: 生存中の this に対して参照を追加し、解放責任を受け手に渡す。
	unsafe {
		add_ref::<Sink>(this);
		*out = this;
	}
	S_OK
}

//------------------------------------------------------------------------------
/** 通知中の I/O エラーを記録して中断します。panic で破損したロックも DLL へ失敗を返します。 */
//------------------------------------------------------------------------------
fn notify<T>(state: &Mutex<io::Result<T>>, action: impl FnOnce(&mut T) -> io::Result<()>) -> i32 {
	catch_unwind(AssertUnwindSafe(|| {
		// 先行する通知の失敗や panic の後は状態を再利用しない。
		let Ok(mut status) = state.lock() else {
			return E_FAIL;
		};
		// エラーを上書きしない。
		let Ok(value) = &mut *status else {
			return E_FAIL;
		};
		// 元のファイルエラーを呼び出し元に返せるように保持する。
		if let Err(error) = action(value) {
			*status = Err(error);
			return E_FAIL;
		}
		S_OK
	}))
	.unwrap_or(E_FAIL)
}

//------------------------------------------------------------------------------
/** 展開量の予告には他のスレッドからも応答します。上限は全項目のサイズと実測で検査します。 */
//------------------------------------------------------------------------------
extern "system" fn total(_: Raw, _: u64) -> i32 {
	S_OK
}

//------------------------------------------------------------------------------
/** 進捗値は参照せず、別スレッドの通知でも状態を変更しません。 */
//------------------------------------------------------------------------------
extern "system" fn completed(_: Raw, _: *const u64) -> i32 {
	S_OK
}

//------------------------------------------------------------------------------
/** 全項目を展開して検査するため、スキップやテストへの切り替えを許可しません。 */
//------------------------------------------------------------------------------
extern "system" fn prepare(_: Raw, mode: i32) -> i32 {
	// NExtract::NAskMode::kExtract だけを受け取る。
	if mode == 0 { S_OK } else { E_FAIL }
}

//------------------------------------------------------------------------------
/**
 * 全ての項目を一度だけ照合し、通常ファイルには上限付きの逐次出力の一参照を渡します。
 *
 * # Safety
 *
 * this は有効な Callback、out は独立したポインター一つ分の書き込み先です。
 * DLL は取得した逐次出力に対し、使用後に Release を呼びます。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn stream(this: Raw, index: u32, out: *mut Raw, mode: i32) -> i32 {
	// 書き込み先がなければ参照を渡せない。
	if out.is_null() {
		return E_POINTER;
	}
	// SAFETY: 失敗時とフォルダの出力を NULL にし、呼び出し中だけ Callback を共有借用する。
	let callback = unsafe {
		*out = ptr::null_mut();
		&*this.cast::<Callback>()
	};
	notify(&callback.state, |state| {
		// 前の項目の結果がないまま作業を進めない。
		if mode != 0 || state.current.is_some() {
			return Err(invalid());
		}
		let entry = state
			.items
			.get_mut(index as usize)
			.and_then(Option::take)
			.ok_or_else(invalid)?;
		// 一覧ではファイルを作らない。出力は共通の選択・衝突検査に従う。
		let file = match &mut state.output {
			Some(output) => output.open(&entry.name, entry.directory, entry.size)?,
			None => None,
		};
		let sink = Arc::new(Sink {
			methods: &WRITE,
			state: Mutex::new(Ok(Body {
				file,
				remaining: entry.size,
				encrypted: entry.encrypted,
				crc: entry.crc.map(|expected| (expected, Crc::new())),
			})),
		});
		// フォルダは本文がなく、DLL に書き込み先を渡さない。
		if !entry.directory {
			// SAFETY: 出力一要素を借用中であり、複製した一参照は DLL が Release する。
			unsafe { *out = Arc::into_raw(Arc::clone(&sink)).cast_mut().cast() };
		}
		state.current = Some(sink);
		Ok(())
	})
}

//------------------------------------------------------------------------------
/**
 * 本文の実測サイズを検査して選択済みファイルへ書き込み、処理したバイト数を通知します。
 *
 * # Safety
 *
 * this は有効な Sink です。data は size バイトを読み取れる領域で、
 * done は NULL または独立した u32 一つの出力先です。入力領域を保持しません。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn write(this: Raw, data: *const u8, size: u32, done: *mut u32) -> i32 {
	// 書き込み前に失敗時の処理量を設定する。
	if !done.is_null() {
		// SAFETY: 呼び出し元の非 NULL 出力領域は一個分が有効。
		unsafe { *done = 0 };
	}
	// 空の通知は入力へアクセスしない。
	if size == 0 {
		return S_OK;
	}
	// スライスの長さが isize を超える入力も拒否する。
	if data.is_null() || size as usize > isize::MAX as usize {
		return E_POINTER;
	}
	// SAFETY: DLL が借用する一参照はこの通知中有効。
	let sink = unsafe { &*this.cast::<Sink>() };
	notify(&sink.state, |body| {
		body.remaining = body
			.remaining
			.checked_sub(u64::from(size))
			.ok_or_else(invalid)?;
		// SAFETY: 長さと NULL を確認済みであり、この書き込みが終わるまで読み取れる。
		let bytes = unsafe { slice::from_raw_parts(data, size as usize) };
		// ZIP 本文は一覧と未選択の項目も中央ディレクトリと照合する。
		if let Some((_, crc)) = &mut body.crc {
			crc.update(bytes);
		}
		// 選択済みの通常ファイルだけへ検査した量のデータを書き込む。
		if let Some(file) = &mut body.file {
			file.write_all(bytes)?;
		}
		// 全量を受理した場合だけ DLL の読み取り位置を進める。
		if !done.is_null() {
			// SAFETY: 先に初期化した出力先は呼び出し中有効。
			unsafe { *done = size };
		}
		Ok(())
	})
}

//------------------------------------------------------------------------------
/** 受領した本文の書き込みエラー、宣言量の不足、未解放の DLL 参照を検査し、ファイルを閉じます。 */
//------------------------------------------------------------------------------
fn finish_body(sink: Arc<Sink>, code: i32) -> io::Result<()> {
	let body = Arc::try_unwrap(sink)
		.map_err(|_| invalid())?
		.state
		.into_inner()
		.map_err(|_| invalid())??;
	// 7z.dll は誤入力を kWrongPassword のほか kDataError、kCRCError として通知することがある。
	if code == 9 || (body.encrypted && matches!(code, 2 | 3)) {
		return Err(password_required());
	}
	// デコーダの成功通知だけで短い本文や不一致の CRC を確定しない。
	if code != 0
		|| body.remaining != 0
		|| body
			.crc
			.is_some_and(|(expected, crc)| crc.sum() != expected)
	{
		return Err(invalid());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 項目ごとの CRC・デコーダの結果と本文サイズを検査し、異常があれば後続の処理を止めます。
 *
 * # Safety
 *
 * this は呼び出し中有効な Callback です。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn result(this: Raw, code: i32) -> i32 {
	// SAFETY: DLL が参照を保持している間だけ借用し、状態変更はロック内に限定する。
	let callback = unsafe { &*this.cast::<Callback>() };
	notify(&callback.state, |state| {
		finish_body(state.current.take().ok_or_else(invalid)?, code)
	})
}

impl Reader<'_> {
	//------------------------------------------------------------------------------
	/** ヘッダーを先に検査し、一つの連続した展開処理で未選択の項目も末尾まで検証します。 */
	//------------------------------------------------------------------------------
	fn extract(&self, target: Target<'_>, records: Option<&[zip::Entry]>) -> io::Result<()> {
		let mut scratch = tgz::Listing::default();
		// 出力を開く前にも暗黙の親、衝突、累計サイズを検査する。一覧のときは検査結果を再利用する。
		let (listing, output) = match target {
			Target::List(listing) => (listing, None),
			Target::Export(output) => (&mut scratch, Some(output)),
		};
		// ZIP では DLL が中央ディレクトリ以外の項目を追加、省略した場合も中断する。
		if records.is_some_and(|entries| entries.len() != self.count as usize) {
			return Err(invalid());
		}
		let mut items = Vec::with_capacity(self.count as usize);
		// 全項目の合計を上限内に収め、先に読み取った項目情報だけを通知スレッドに渡す。
		for index in 0..self.count {
			let entry = self.entry(index, records.map(|entries| &entries[index as usize]))?;
			listing.add(&entry.name, entry.directory, entry.size)?;
			items.push(Some(entry));
		}
		drop(scratch);
		// ISO のブート項目を含め、取得した全番号を明示する。
		let indices: Vec<_> = (0..self.count).collect();
		let encrypted = items.iter().flatten().any(|entry| entry.encrypted);
		let callback = Callback::new(
			&EXTRACT,
			Mutex::new(Ok(Extraction {
				items,
				output,
				current: None,
			})),
		);
		// 出力を一つも作らずにパスワードの入力を依頼する。
		if encrypted && !callback.supplied() {
			return Err(password_required());
		}
		let callback = Arc::into_raw(Arc::new(callback));
		// SAFETY: 昇順の番号列と Callback の一参照を、同期展開の完了まで保持する。
		// DLL は追加の参照を IUnknown 経由で管理し、受け取る値にワーカーの借用は含まれない。
		let status = unsafe {
			(self.methods.extract)(
				self.raw,
				indices.as_ptr(),
				self.count,
				0,
				callback.cast_mut().cast(),
			)
		};
		// SAFETY: 呼び出し元が保持していた最初の一参照を一度だけ引き取る。
		let shared = unsafe { Arc::from_raw(callback) };
		// 誤入力でもストリーム終端や CRC の異常で終わる形式がある。対象はパスワードを要求した
		// 本文の処理だけとし、事前のパス検査やファイルの書き込み失敗とは区別する。
		let asked = shared.asked();
		let missing = asked && !shared.supplied();
		let decode_error = |error: io::Error| {
			// 暗号化項目で認証を求められた場合だけ再入力を促す
			if asked && encrypted && error.kind() == io::ErrorKind::InvalidData {
				password_required()
			} else {
				error
			}
		};
		let state = Arc::try_unwrap(shared)
			.map_err(|_| invalid())?
			.state
			.into_inner()
			.map_err(|_| invalid())?
			.map_err(decode_error)?;
		// 属性に暗号化指定がなくても DLL がパスワードを必要とした場合は再試行を委ねる。
		if missing {
			return Err(password_required());
		}
		// 結果通知より前の I/O 失敗も、DLL の汎用エラーで隠さない。
		if let Some(sink) = state.current {
			finish_body(sink, 0).map_err(decode_error)?;
			return Err(decode_error(invalid()));
		}
		check(status).map_err(decode_error)?;
		// 項目を飛ばしたまま成功と報告された場合も部分結果を採用しない。
		if state.items.iter().any(Option::is_some) {
			return Err(invalid());
		}
		// 存在しない選択対象を含む書庫はコピーを完了させない。
		if let Some(output) = state.output {
			output.finish()?;
		}
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** 7-Zip の形式番号を選びます。RAR の世代だけは先頭で判別してから同じファイルを巻き戻します。 */
//------------------------------------------------------------------------------
fn format(file: &mut File, extension: &str) -> io::Result<u8> {
	// 拡張子に対応するハンドラーだけを開き、自動探索や別形式への切り替えは行わない。
	match extension {
		"7z" => Ok(7),
		"lzh" | "lha" => Ok(6),
		"cab" => Ok(8),
		"iso" => Ok(0xe7),
		"rar" => {
			let mut marker = [0; 8];
			file.read_exact(&mut marker)?;
			file.rewind()?;
			// RAR 5 以前は 7 バイト、RAR 5 は 8 バイトの識別子を使う。
			match &marker {
				b"Rar!\x1a\x07\x01\0" => Ok(0xcc),
				_ if marker.starts_with(b"Rar!\x1a\x07\0") => Ok(3),
				_ => Err(invalid()),
			}
		}
		_ => Err(invalid()),
	}
}

//------------------------------------------------------------------------------
/**
 * 読み取り専用の書庫をワーカー上で開き、指定形式の全項目と本文を検査します。
 *
 * # Arguments
 *
 * - `file`: 先頭位置にある、書き込みと削除を共有しない元の書庫です。
 * - `extension`: 対応する小文字の拡張子です。
 * - `target`: 一覧の借用または今回の出力先です。出力時のみ選択した通常ファイルを作成します。
 *
 * # Errors
 *
 * 書庫の破損、リンク、分割、復号失敗、上限超過、I/O 失敗時には中断します。
 * 元の書庫を変更せず、途中の一覧や作業フォルダは呼び出し元が破棄します。
 */
//------------------------------------------------------------------------------
pub(super) fn entries(file: &mut File, extension: &str, target: Target<'_>) -> io::Result<()> {
	let format = format(file, extension)?;
	read(file, extension, format, target, None)
}

//------------------------------------------------------------------------------
/** 検査済み ZIP の全項目 records を 7z.dll の結果と照合し、復号できた場合だけ target に反映します。 */
//------------------------------------------------------------------------------
pub(super) fn encrypted_zip(
	file: &mut File,
	target: Target<'_>,
	records: &[zip::Entry],
) -> io::Result<()> {
	read(file, "zip", 1, target, Some(records))
}

//------------------------------------------------------------------------------
/** 形式番号 format の書庫を開き、ヘッダーと本文を検査します。パスワード未入力や誤入力は再入力要求にします。 */
//------------------------------------------------------------------------------
fn read(
	file: &mut File,
	extension: &str,
	format: u8,
	target: Target<'_>,
	records: Option<&[zip::Entry]>,
) -> io::Result<()> {
	let length = file.metadata()?.len();
	let library = Library::load()?;
	let source = input(file)?;
	let object = library.create(format, false)?;
	let raw = object.raw();
	// SAFETY: 読み取り用に作成した IInArchive と DLL はこの操作の終了まで生存する。
	let methods = unsafe { &**raw.cast::<*const InArchive>() };
	let opening = Arc::into_raw(Arc::new(password::opening()));
	// SAFETY: 生存中の IInStream、先頭だけを許可する探索幅と IArchiveOpenCallback の一参照を渡す。
	let status = unsafe { (methods.open)(raw, source.raw(), &0, opening.cast_mut().cast()) };
	// SAFETY: 最初の一参照はこのワーカーが確保し、DLL が取得した追加参照とは独立している。
	let opening = unsafe { Arc::from_raw(opening) };
	// ヘッダーが暗号化されていると、パスワード不一致は Open の失敗として返る。
	if opening.asked() && status != S_OK {
		return Err(password_required());
	}
	check(status)?;
	let result = (|| {
		let mut count = 0;
		// SAFETY: 正常に開いた IInArchive に、項目数一つを書き込める出力先を渡す。
		check(unsafe { (methods.count)(raw, &mut count) })?;
		let reader = Reader {
			raw,
			methods,
			count,
		};
		reader.validate(length, extension, opening.supplied())?;
		reader.extract(target, records)
	})();
	// SAFETY: 展開中の失敗を含め、開いた書庫を入力・オブジェクト・DLL の解放より前に一度だけ閉じる。
	let closed = check(unsafe { (methods.close)(raw) });
	result.and(closed)
}

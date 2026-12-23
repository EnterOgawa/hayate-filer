//------------------------------------------------------------------------------
/*!
 * - ファイル: recycle.rs
 * - 概要: ごみ箱へ移動できる項目だけを Windows シェルに処理させます。
 * - バージョン: 01.00.03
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

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::mem::ManuallyDrop;
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::null_mut;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{
	E_ABORT, E_NOINTERFACE, E_POINTER, E_UNEXPECTED, ERROR_INVALID_DATA, MAX_PATH, S_OK,
};
use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
use windows_sys::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows_sys::Win32::UI::Shell as shell;
use windows_sys::core::{BOOL, GUID, HRESULT, IID_IUnknown, IUnknown_Vtbl, PCWSTR};

use super::file_job::Identity;
use super::shell_menu::{Interface, check, directory, interface, shell_path};

// windows-sys に含まれない COM 宣言は Windows SDK の ShObjIdl_core.h に従う。
const IID_OPERATION: GUID = GUID::from_u128(0x947aab5f_0a5c_4c13_b4d6_4bf7836fc9f8);
const IID_ITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);
const IID_SINK: GUID = GUID::from_u128(0x04b0f1a7_9490_44bc_96e1_4296a31252e2);
// GetDriveTypeW がローカルの固定ディスクを示す値。
const DRIVE_FIXED: u32 = 3;
// 選択外の関連ファイルを含めず、最初の失敗で停止する。完全削除の確認には自動応答しない。
const FLAGS: u32 = shell::FOFX_RECYCLEONDELETE
	| shell::FOFX_ADDUNDORECORD
	| shell::FOF_NO_CONNECTED_ELEMENTS
	| shell::FOF_NOERRORUI
	| shell::FOFX_EARLYFAILURE
	| shell::FOF_SILENT
	| shell::FOF_WANTNUKEWARNING;

/// COM 呼び出しの間だけ借用するインターフェイスのポインターです。
type Raw = *mut c_void;

/// IFileOperation で使用するメソッドと、その間の未使用スロットです。
#[repr(C)]
struct OperationTable {
	/// 参照を解放する共通部分。
	unknown: IUnknown_Vtbl,
	/// Advise と Unadvise。通知先は各 DeleteItem に直接渡します。
	advise: [*const c_void; 2],
	/// 操作全体の方針を設定します。
	set_flags: unsafe extern "system" fn(Raw, u32) -> HRESULT,
	/// SetProgressMessage から CopyItems まで。
	unused: [*const c_void; 12],
	/// 一項目と専用の通知先を予約します。
	delete_item: unsafe extern "system" fn(Raw, Raw, Raw) -> HRESULT,
	/// DeleteItems と NewItem。
	other: [*const c_void; 2],
	/// 全件の予約後に一度だけ実行します。
	perform: unsafe extern "system" fn(Raw) -> HRESULT,
	/// 実行結果に現れない中断も照会します。
	aborted: unsafe extern "system" fn(Raw, *mut BOOL) -> HRESULT,
}

/// IFileOperationProgressSink の全メソッドを SDK と同じ ABI・順番で保持します。
#[repr(C)]
struct SinkTable {
	/// 通知先の識別と寿命管理。
	unknown: IUnknown_Vtbl,
	/// 操作開始。
	start: extern "system" fn(Raw) -> HRESULT,
	/// 操作終了。
	finish: extern "system" fn(Raw, HRESULT) -> HRESULT,
	/// 名前変更前。
	pre_rename: extern "system" fn(Raw, u32, Raw, PCWSTR) -> HRESULT,
	/// 名前変更後。
	post_rename: extern "system" fn(Raw, u32, Raw, PCWSTR, HRESULT, Raw) -> HRESULT,
	/// 移動前。
	pre_move: extern "system" fn(Raw, u32, Raw, Raw, PCWSTR) -> HRESULT,
	/// 移動後。
	post_move: extern "system" fn(Raw, u32, Raw, Raw, PCWSTR, HRESULT, Raw) -> HRESULT,
	/// コピー前。
	pre_copy: extern "system" fn(Raw, u32, Raw, Raw, PCWSTR) -> HRESULT,
	/// コピー後。
	post_copy: extern "system" fn(Raw, u32, Raw, Raw, PCWSTR, HRESULT, Raw) -> HRESULT,
	/// ごみ箱への移動可否を検査します。
	pre_delete: unsafe extern "system" fn(Raw, u32, Raw) -> HRESULT,
	/// ごみ箱内に作成された項目を確認します。
	post_delete: unsafe extern "system" fn(Raw, u32, Raw, HRESULT, Raw) -> HRESULT,
	/// 新規作成前。
	pre_new: extern "system" fn(Raw, u32, Raw, PCWSTR) -> HRESULT,
	/// 新規作成後。
	post_new: extern "system" fn(Raw, u32, Raw, PCWSTR, PCWSTR, u32, HRESULT, Raw) -> HRESULT,
	/// 進捗の更新。
	progress: extern "system" fn(Raw, u32, u32) -> HRESULT,
	/// 時間計測の初期化。
	reset: extern "system" fn(Raw) -> HRESULT,
	/// 時間計測の中断。
	pause: extern "system" fn(Raw) -> HRESULT,
	/// 時間計測の再開。
	resume: extern "system" fn(Raw) -> HRESULT,
}

// 呼び出し先と実装側のスロット位置を対象 CPU のポインター幅で照合する。
const _: () = {
	const SLOT: usize = size_of::<Raw>();
	assert!(std::mem::offset_of!(OperationTable, set_flags) == 5 * SLOT);
	assert!(std::mem::offset_of!(OperationTable, delete_item) == 18 * SLOT);
	assert!(std::mem::offset_of!(OperationTable, perform) == 21 * SLOT);
	assert!(std::mem::offset_of!(OperationTable, aborted) == 22 * SLOT);
	assert!(std::mem::offset_of!(SinkTable, pre_delete) == 11 * SLOT);
	assert!(std::mem::offset_of!(SinkTable, post_delete) == 12 * SLOT);
	assert!(size_of::<SinkTable>() == 19 * SLOT);
};

/// 一件ごとの通知先です。COM の一参照に Arc の一参照を対応させます。
#[repr(C)]
struct Sink {
	/// COM が先頭から参照する不変の関数表。
	table: &'static SinkTable,
	/// 操作全体の中止理由と件数を項目間で共有します。
	progress: Arc<Progress>,
	/// この DeleteItem に指定した項目の元パスです。
	path: PathBuf,
	/// 操作を承認した項目の実体と種類です。
	identity: Identity,
	/// 同じ操作を二度許可しないため、最初の事前通知だけを受け付けます。
	pending: AtomicBool,
}

/// 一回のシェル操作で予約した全件に共通の結果です。
struct Progress {
	/// 最初の失敗。シェルが中断を成功として返しても理由を失いません。
	error: AtomicI32,
	/// 確認済みの選択数。シェルが追加の変更を要求しても受け付けません。
	expected: usize,
	/// 事前通知でごみ箱への移動を許可した件数。
	approved: AtomicUsize,
	/// ごみ箱内の項目まで確認できた件数。
	recycled: AtomicUsize,
}

impl Sink {
	//------------------------------------------------------------------------------
	/** path と照合済みの identity を記録し、progress を共有する一件専用の通知先を返します。 */
	//------------------------------------------------------------------------------
	fn create(
		progress: &Arc<Progress>,
		path: &Path,
		identity: Identity,
	) -> io::Result<Interface<SinkTable>> {
		let sink = Arc::new(Self {
			table: &SINK_TABLE,
			progress: Arc::clone(progress),
			path: path.to_owned(),
			identity,
			pending: AtomicBool::new(true),
		});
		let raw = Arc::into_raw(sink).cast_mut().cast();
		// SAFETY: repr(C) の先頭は SinkTable のポインター。Release が Arc 一参照を返す。
		unsafe { interface(S_OK, raw) }
	}
}

impl Progress {
	//------------------------------------------------------------------------------
	/** 確定した選択数 expected を固定し、完了とエラーの集計先を返します。 */
	//------------------------------------------------------------------------------
	fn new(expected: usize) -> Arc<Self> {
		Arc::new(Self {
			error: AtomicI32::new(S_OK),
			expected,
			approved: AtomicUsize::new(0),
			recycled: AtomicUsize::new(0),
		})
	}

	//------------------------------------------------------------------------------
	/** 項目の失敗を一度だけ記録し、保留中の残りの操作を中止させます。 */
	//------------------------------------------------------------------------------
	fn stop(&self, cause: HRESULT) -> HRESULT {
		// 各値は独立し、同期実行が戻った後に結果を読むため他のメモリの順序付けは不要。
		// 再通知の際は最初の失敗を残す。
		let _ = self
			.error
			.compare_exchange(S_OK, cause, Ordering::Relaxed, Ordering::Relaxed);
		E_ABORT
	}

	//------------------------------------------------------------------------------
	/** 全件の移動を確認した場合だけ成功し、個別の失敗を中断通知より優先して返します。 */
	//------------------------------------------------------------------------------
	fn result(&self, performed: HRESULT, queried: HRESULT, aborted: BOOL) -> io::Result<()> {
		// 自分で拒否した処理を利用者による取消と誤認しない。
		for status in [self.error.load(Ordering::Relaxed), performed, queried] {
			// ごみ箱を使えない理由とシェルによる取消を区別する。
			match status {
				shell::COPYENGINE_E_RECYCLE_BIN_NOT_FOUND
				| shell::COPYENGINE_E_RECYCLE_FORCE_NUKE
				| shell::COPYENGINE_E_RECYCLE_PATH_TOO_LONG
				| shell::COPYENGINE_E_RECYCLE_SIZE_TOO_BIG
				| shell::COPYENGINE_E_RECYCLE_UNKNOWN_ERROR => {
					return Err(io::ErrorKind::Unsupported.into());
				}
				shell::COPYENGINE_E_CANCELLED | shell::COPYENGINE_S_USER_IGNORED => {
					return Err(io::ErrorKind::Interrupted.into());
				}
				_ => check(status)?,
			}
		}
		// PerformOperations が成功しても中断や未処理項目が残り得る。
		if aborted != 0 {
			return Err(io::ErrorKind::Interrupted.into());
		}
		// 通知なしや重複した完了も成功に含めない。
		if self.approved.load(Ordering::Relaxed) != self.expected
			|| self.recycled.load(Ordering::Relaxed) != self.expected
		{
			return Err(io::ErrorKind::InvalidData.into());
		}
		Ok(())
	}
}

//------------------------------------------------------------------------------
/**
 * IUnknown と通知先のどちらにも同じオブジェクトの一参照を返します。
 *
 * # Safety
 *
 * COM から有効な Sink の参照、読み取り可能な IID、一件の出力先を受け取ります。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn query(this: Raw, iid: *const GUID, out: *mut Raw) -> HRESULT {
	// 出力先がない場合は参照を増やさない。
	if out.is_null() {
		return E_POINTER;
	}
	// SAFETY: 呼び出し元が貸し出した出力一件を失敗時の値で初期化する。
	unsafe { out.write(null_mut()) };
	// 不正な IID は参照せず返す。
	// SAFETY: 非 NULL の場合は COM が呼び出し中保持する GUID。
	let Some(id) = (unsafe { iid.as_ref() }) else {
		return E_POINTER;
	};
	let fields = |g: &GUID| (g.data1, g.data2, g.data3, g.data4);
	// 非対応のインターフェイスに対して異なる型の関数表を返さない。
	if fields(id) != fields(&IID_IUnknown) && fields(id) != fields(&IID_SINK) {
		return E_NOINTERFACE;
	}
	// SAFETY: 呼び出し元の参照が有効な間に新しい一参照を渡す。
	unsafe {
		add_ref(this);
		out.write(this);
	}
	S_OK
}

//------------------------------------------------------------------------------
/**
 * シェルが通知先を保持する期間に対応した一参照を追加します。
 *
 * # Safety
 *
 * this は Arc::into_raw 由来の有効な Sink で、呼び出し元が一参照を保持します。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn add_ref(this: Raw) -> u32 {
	// SAFETY: 追加した参照は Release まで COM が所有するためここでは破棄しない。
	let sink = unsafe {
		Arc::<Sink>::increment_strong_count(this.cast());
		ManuallyDrop::new(Arc::<Sink>::from_raw(this.cast()))
	};
	u32::try_from(Arc::strong_count(&sink)).unwrap_or(u32::MAX)
}

//------------------------------------------------------------------------------
/**
 * COM から返された一参照を解放し、残りの参照数の目安を返します。
 *
 * # Safety
 *
 * this は Sink::create または AddRef が渡した未解放の一参照です。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn release(this: Raw) -> u32 {
	// SAFETY: 返却された Arc 一参照だけを復元し、関数終了時に破棄する。
	let sink = unsafe { Arc::<Sink>::from_raw(this.cast()) };
	u32::try_from(Arc::strong_count(&sink).saturating_sub(1)).unwrap_or(u32::MAX)
}

//------------------------------------------------------------------------------
/**
 * 今回の DeleteItem の予約後にも実体を照合し、別項目への差し替えや完全削除を拒否します。
 *
 * # Safety
 *
 * シェルが保持中の Sink を this として受け取ります。項目の参照は保持しません。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn pre_delete(this: Raw, flags: u32, item: Raw) -> HRESULT {
	// SAFETY: シェルの一参照が有効なコールバック内だけ共有借用する。
	let sink = unsafe { &*this.cast::<Sink>() };
	let progress = &sink.progress;
	// スキップなど正のステータスで中止済みの場合も再試行を許さない。
	if progress.error.load(Ordering::Relaxed) != S_OK {
		return E_ABORT;
	}
	// 完全削除への切り替えを承認しない。
	if item.is_null() || flags & shell::TSF_DELETE_RECYCLE_IF_POSSIBLE as u32 == 0 {
		return progress.stop(shell::COPYENGINE_E_RECYCLE_BIN_NOT_FOUND);
	}
	// 通知の重複や再入で同じ項目を二度許可しない。他のデータの公開には使わない。
	if !sink.pending.swap(false, Ordering::Relaxed) {
		return progress.stop(E_UNEXPECTED);
	}
	// ロックを持たずに照合し、I/O のエラーや想定外の異常を COM 境界から伝播させない。
	match std::panic::catch_unwind(|| sink.identity.verify(&sink.path, false)) {
		Ok(Ok(_)) => {}
		Ok(Err(error)) => {
			let code = error
				.raw_os_error()
				.map_or(ERROR_INVALID_DATA, |value| value as u32);
			return progress.stop(windows_core::HRESULT::from_win32(code).0);
		}
		Err(_) => return progress.stop(E_UNEXPECTED),
	}
	// 単独のカウンターで選択数を超える操作を拒否する。別の状態は公開しない。
	if progress.approved.fetch_add(1, Ordering::Relaxed) >= progress.expected {
		return progress.stop(E_UNEXPECTED);
	}
	S_OK
}

//------------------------------------------------------------------------------
/**
 * 項目ごとの結果とごみ箱内の参照を検査し、失敗時は残りを中止します。
 *
 * # Safety
 *
 * this はシェルが保持中の Sink です。項目は借用し、参照の解放はシェルに任せます。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn post_delete(
	this: Raw,
	_: u32,
	_: Raw,
	status: HRESULT,
	new_item: Raw,
) -> HRESULT {
	// SAFETY: 通知中だけ Sink を共有借用し、UI 状態やロックには触れない。
	let progress = unsafe { &(*this.cast::<Sink>()).progress };
	// 実際の失敗理由を後続の E_ABORT より優先する。
	if status < 0 || status == shell::COPYENGINE_S_USER_IGNORED {
		return progress.stop(status);
	}
	// シェルが移動先を返さない場合にはごみ箱への移動を確認できない。
	if new_item.is_null() {
		return progress.stop(E_UNEXPECTED);
	}
	// 同期実行後に単独で比較する件数で、別の状態を公開しない。
	progress.recycled.fetch_add(1, Ordering::Relaxed);
	S_OK
}

//------------------------------------------------------------------------------
/** 操作開始と計時の通知を受理します。引数を参照せず状態を変更しません。 */
//------------------------------------------------------------------------------
extern "system" fn acknowledge(_: Raw) -> HRESULT {
	S_OK
}

//------------------------------------------------------------------------------
/** 終了通知を受理します。実行結果は項目別通知と PerformOperations から回収します。 */
//------------------------------------------------------------------------------
extern "system" fn finish(_: Raw, _: HRESULT) -> HRESULT {
	S_OK
}

//------------------------------------------------------------------------------
/** 進捗通知を受理します。件数の確認にはごみ箱内の項目を使います。 */
//------------------------------------------------------------------------------
extern "system" fn progress(_: Raw, _: u32, _: u32) -> HRESULT {
	S_OK
}

//------------------------------------------------------------------------------
/** 予約していない名前変更・新規作成を拒否します。 */
//------------------------------------------------------------------------------
extern "system" fn pre_name(_: Raw, _: u32, _: Raw, _: PCWSTR) -> HRESULT {
	E_UNEXPECTED
}

//------------------------------------------------------------------------------
/** 予定外の名前変更通知では後続処理を中止します。 */
//------------------------------------------------------------------------------
extern "system" fn post_rename(_: Raw, _: u32, _: Raw, _: PCWSTR, _: HRESULT, _: Raw) -> HRESULT {
	E_UNEXPECTED
}

//------------------------------------------------------------------------------
/** 予約していない移動・コピーを拒否します。 */
//------------------------------------------------------------------------------
extern "system" fn pre_transfer(_: Raw, _: u32, _: Raw, _: Raw, _: PCWSTR) -> HRESULT {
	E_UNEXPECTED
}

//------------------------------------------------------------------------------
/** 予定外の移動・コピー通知では後続処理を中止します。 */
//------------------------------------------------------------------------------
extern "system" fn post_transfer(
	_: Raw,
	_: u32,
	_: Raw,
	_: Raw,
	_: PCWSTR,
	_: HRESULT,
	_: Raw,
) -> HRESULT {
	E_UNEXPECTED
}

//------------------------------------------------------------------------------
/** 予定外の新規作成通知では後続処理を中止します。 */
//------------------------------------------------------------------------------
extern "system" fn post_new(
	_: Raw,
	_: u32,
	_: Raw,
	_: PCWSTR,
	_: PCWSTR,
	_: u32,
	_: HRESULT,
	_: Raw,
) -> HRESULT {
	E_UNEXPECTED
}

// 全ジョブで不変の関数表だけを共有する。結果は通知先ごとに分ける。
static SINK_TABLE: SinkTable = SinkTable {
	unknown: IUnknown_Vtbl {
		QueryInterface: query,
		AddRef: add_ref,
		Release: release,
	},
	start: acknowledge,
	finish,
	pre_rename: pre_name,
	post_rename,
	pre_move: pre_transfer,
	post_move: post_transfer,
	pre_copy: pre_transfer,
	post_copy: post_transfer,
	pre_delete,
	post_delete,
	pre_new: pre_name,
	post_new,
	progress,
	reset: acknowledge,
	pause: acknowledge,
	resume: acknowledge,
};

//------------------------------------------------------------------------------
/**
 * 親フォルダのドライブ文字を取得します。共有・デバイス・ごみ箱内は対象外です。
 * 実体の照合には canonicalize が返す拡張ドライブパスも使用できます。
 */
//------------------------------------------------------------------------------
fn drive(path: &Path) -> io::Result<u8> {
	// ごみ箱自体とその配下の削除は復元可能な移動にならない。
	if path
		.iter()
		.any(|part| part.eq_ignore_ascii_case("$Recycle.Bin"))
	{
		return Err(io::ErrorKind::Unsupported.into());
	}
	// ローカルのドライブ文字を検証できないパスはシェルへ渡さない。
	let Some(Component::Prefix(prefix)) = path.components().next() else {
		return Err(io::ErrorKind::InvalidInput.into());
	};
	// UNC の共有名やデバイス名をドライブ文字として解釈しない。
	match prefix.kind() {
		Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Ok(letter),
		_ => Err(io::ErrorKind::Unsupported.into()),
	}
}

//------------------------------------------------------------------------------
/** 確定した親のドライブが固定ディスクでない場合は何も予約せず拒否します。 */
//------------------------------------------------------------------------------
fn require_fixed(path: &Path) -> io::Result<()> {
	let root = [u16::from(drive(path)?), b':' as u16, b'\\' as u16, 0];
	// 割り当て済み共有や未接続のドライブも対象から外す。
	// SAFETY: 終端付きのドライブルートを呼び出し中保持する。
	if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED {
		return Err(io::ErrorKind::Unsupported.into());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * シェルが通常のドライブ上で同じ名前として扱える絶対パスを終端付き UTF-16 で返します。
 * 名前が短縮・正規化され別の対象を指し得る入力は変更前に拒否します。
 */
//------------------------------------------------------------------------------
fn item_name(path: &Path) -> io::Result<Vec<u16>> {
	let name = shell_path(path)?;
	// 拡張パスを通常のパスへ読み替えない。終端を含むシェルの長さ上限も検査する。
	if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
		|| name.len() > MAX_PATH as usize
		|| path
			.file_name()
			.is_none_or(|part| part.eq_ignore_ascii_case("$Recycle.Bin"))
	{
		return Err(io::ErrorKind::Unsupported.into());
	}
	// shell_path は空でない終端付き文字列を返す。ドライブ以降の各成分を検査する。
	for part in name[..name.len() - 1]
		.split(|&unit| unit == b'\\' as u16)
		.skip(1)
	{
		// 末尾のドット・空白や代替データストリームの解釈による取り違えを防ぐ。
		if part.is_empty()
			|| part.ends_with(&[b'.' as u16])
			|| part.ends_with(&[b' ' as u16])
			|| part.contains(&(b':' as u16))
		{
			return Err(io::ErrorKind::InvalidInput.into());
		}
	}
	Ok(name)
}

//------------------------------------------------------------------------------
/**
 * 一覧で確定した選択を Windows のごみ箱へ移します。
 *
 * # Arguments
 *
 * - `paths` は同じ親を持つ一件以上の絶対パス。呼び出し中だけ借用します。
 * - `guards` は同じ順で改名と削除を防ぐハンドルと識別情報。予約後、実行の直前に全件閉じます。
 *
 * # Returns
 *
 * 全件について移動後のシェル項目を確認すると成功します。
 *
 * # Errors
 *
 * 準備中の失敗では操作を開始しません。実行中の取消は Interrupted、ごみ箱を
 * 使用できない場合は Unsupported を返します。完了済みの項目はごみ箱に残り、
 * 失敗した操作を別の手段で再実行しません。
 *
 * # Thread Safety
 *
 * OLE 初期化済みの専用 STA が全参照を取得し、同じスレッドで解放します。
 */
//------------------------------------------------------------------------------
pub(super) fn run(paths: &[PathBuf], guards: Vec<(File, Identity)>) -> io::Result<()> {
	let parent = directory(paths, false)?;
	// 全件を固定できない依頼を受け付けない。
	if paths.len() != guards.len() {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	require_fixed(parent)?;
	// ジャンクションやシンボリックリンクを経由した共有先も除外する。
	// 実体は検査だけに使い、操作対象のパスは差し替えない。
	require_fixed(&parent.canonicalize()?)?;
	let progress = Progress::new(paths.len());
	let mut sinks = Vec::with_capacity(paths.len());
	let mut raw = null_mut();
	// SAFETY: 現在の STA に集約なしの IFileOperation を一つ取得する。
	let status = unsafe {
		CoCreateInstance(
			&shell::FileOperation,
			null_mut(),
			CLSCTX_INPROC_SERVER,
			&IID_OPERATION,
			&mut raw,
		)
	};
	// SAFETY: 要求した IID と OperationTable が一致し、成功時の一参照を譲渡する。
	let operation = unsafe { interface::<OperationTable>(status, raw) }?;
	let table = operation.table();
	// SAFETY: 所有中の操作に対して予約前にごみ箱の使用を指定する。
	check(unsafe { (table.set_flags)(operation.raw(), FLAGS) })?;

	// 全件を予約できるまでは PerformOperations を呼ばず、途中失敗では予約ごと破棄する。
	for (path, (_, identity)) in paths.iter().zip(&guards) {
		let name = item_name(path)?;
		let mut item = null_mut();
		// SAFETY: 終端付き UTF-16 と出力先一つを保持し、IShellItem を要求する。
		let status = unsafe {
			shell::SHCreateItemFromParsingName(name.as_ptr(), null_mut(), &IID_ITEM, &mut item)
		};
		// SAFETY: 取得した IShellItem では先頭の IUnknown による参照解放だけを使う。
		let item = unsafe { interface::<IUnknown_Vtbl>(status, item) }?;
		let sink = Sink::create(&progress, path, *identity)?;
		// SAFETY: 予約先は必要な参照を保持し、通知先は操作全体の破棄まで所有する。
		check(unsafe { (table.delete_item)(operation.raw(), item.raw(), sink.raw()) })?;
		sinks.push(sink);
	}
	let mut aborted = 0;
	// シェルは PreDeleteItem より先に削除可能か調べる。全件予約後に制限を解き、各事前通知でも照合する。
	drop(guards);
	// SAFETY: 同じ STA の操作を一回実行し、成否にかかわらず中断の有無を照会する。
	let (performed, queried) = unsafe {
		let performed = (table.perform)(operation.raw());
		(performed, (table.aborted)(operation.raw(), &mut aborted))
	};
	progress.result(performed, queried, aborted)
}

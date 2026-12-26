//------------------------------------------------------------------------------
/*!
 * - ファイル: shell_copy.rs
 * - 概要: 確定済みのパスを専用 STA で Windows の転送に引き継ぎます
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
	path::{Component, Path, PathBuf, Prefix},
	ptr::{null, null_mut},
};
use windows_sys::Win32::{
	Foundation::HWND,
	System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
	UI::Shell as shell,
};
use windows_sys::core::{BOOL, GUID, HRESULT, IUnknown_Vtbl, PCWSTR};

use super::super::shell_menu::{Interface, check, interface, shell_path};

// windows-sys に含まれない COM 宣言は Windows SDK の ShObjIdl_core.h に従う
const IID_OPERATION: GUID = GUID::from_u128(0x947aab5f_0a5c_4c13_b4d6_4bf7836fc9f8);
const IID_ITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);

/// COM 呼び出し中だけ借用するインターフェイスのポインターです
type Raw = *mut c_void;

/// IFileOperation の使用部分を SDK と同じ ABI と順番で保持します
#[repr(C)]
struct OperationTable {
	/// 参照を解放する共通部分です
	unknown: IUnknown_Vtbl,
	/// Advise と Unadvise
	advise: [*const c_void; 2],
	/// 転送全体の方針を設定します
	set_flags: unsafe extern "system" fn(Raw, u32) -> HRESULT,
	/// SetProgressMessage から SetProperties まで
	progress: [*const c_void; 3],
	/// Windows の確認画面と進捗の所有者を指定します
	set_owner: unsafe extern "system" fn(Raw, HWND) -> HRESULT,
	/// ApplyPropertiesToItem から RenameItems まで
	other_operations: [*const c_void; 4],
	/// 同じローカルドライブ内で一項目の移動を予約します
	move_item: unsafe extern "system" fn(Raw, Raw, Raw, PCWSTR, Raw) -> HRESULT,
	/// MoveItems は使用しません
	move_items: *const c_void,
	/// 元の一項目を指定のフォルダへコピーするよう予約します
	copy_item: unsafe extern "system" fn(Raw, Raw, Raw, PCWSTR, Raw) -> HRESULT,
	/// CopyItems から NewItem まで
	other_items: [*const c_void; 4],
	/// 予約済みの操作を一度に実行します
	perform: unsafe extern "system" fn(Raw) -> HRESULT,
	/// 処理の一部または全件が中断されたかを照会します
	aborted: unsafe extern "system" fn(Raw, *mut BOOL) -> HRESULT,
}

//------------------------------------------------------------------------------
/** 通常のドライブまたは UNC の絶対パスだけをシェル用の UTF-16 へ変換します */
//------------------------------------------------------------------------------
fn parsing_name(path: &Path) -> io::Result<Vec<u16>> {
	// シェルの解釈で対象が変わる名前空間や親参照を除く
	if !matches!(path.components().next(), Some(Component::Prefix(p))
		if matches!(p.kind(), Prefix::Disk(_) | Prefix::UNC(..)))
		|| path.components().any(|component| match component {
			Component::ParentDir => true,
			Component::Normal(name) => !super::supported_name(name),
			_ => false,
		}) {
		return Err(io::ErrorKind::Unsupported.into());
	}
	let name = shell_path(path)?;
	// ワイルドカードで選択外のファイルを含めない
	if name.iter().any(|&unit| matches!(unit, 0x2a | 0x3f)) {
		return Err(io::ErrorKind::Unsupported.into());
	}
	Ok(name)
}

//------------------------------------------------------------------------------
/** 同じ STA 上で確定済みの絶対パスからシェル項目の一参照を取得します */
//------------------------------------------------------------------------------
fn item(path: &Path) -> io::Result<Interface<IUnknown_Vtbl>> {
	let name = parsing_name(path)?;
	let mut raw = null_mut();
	// SAFETY: parsing_name が検査した終端付き UTF-16 を呼び出し中保持する
	let status = unsafe {
		shell::SHCreateItemFromParsingName(name.as_ptr(), null_mut(), &IID_ITEM, &mut raw)
	};
	// SAFETY: IShellItem を IUnknown として所有し、先頭の参照解放だけを使う
	unsafe { interface::<IUnknown_Vtbl>(status, raw) }
}

//------------------------------------------------------------------------------
/**
 * OLE 初期化済みの専用 STA で、sources の全項目を固定した destination へ moving が真なら移動し、偽ならコピーします。
 * owner はシェルの確認・進捗画面の所有者です。全項目の予約が成功してから一度だけ実行し、
 * 予約前の不正パスや宛先への再帰を拒否します。実行中の失敗や中止では完了済みの出力が残り、
 * 未処理の項目は元に残ります。操作と各シェル項目の参照は同じ STA で解放します
 */
//------------------------------------------------------------------------------
pub(in crate::win32) fn shell_transfer(
	sources: &[PathBuf],
	destination: &Path,
	owner: HWND,
	moving: bool,
) -> io::Result<()> {
	// 対象のない操作をシェルに予約しない
	if sources.is_empty() {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let target = item(destination)?;
	// 確定先がフォルダ以外に変わっていればコピーを開始しない
	if !destination.metadata()?.is_dir() {
		return Err(io::ErrorKind::NotADirectory.into());
	}
	let resolved = destination.canonicalize()?;
	let mut raw = null_mut();
	// SAFETY: 専用 STA 上で集約なしの IFileOperation を取得する
	let status = unsafe {
		CoCreateInstance(
			&shell::FileOperation,
			null_mut(),
			CLSCTX_INPROC_SERVER,
			&IID_OPERATION,
			&mut raw,
		)
	};
	// SAFETY: IID_OPERATION と OperationTable が一致し、成功時の一参照を譲渡する
	let operation = unsafe { interface::<OperationTable>(status, raw) }?;
	let table = operation.table();
	let mut flags =
		shell::FOF_NO_CONNECTED_ELEMENTS | shell::FOF_NOERRORUI | shell::FOFX_EARLYFAILURE;
	// 全件が同じ場所への複製である場合だけ自動採番を許す
	if !moving
		&& sources
			.iter()
			.all(|source| source.parent() == Some(destination))
	{
		// 同じフォルダへの複製だけに連番を許し、別フォルダで競合したら標準の確認に従う
		flags |= shell::FOF_RENAMEONCOLLISION;
	}
	// SAFETY: 予約前に所有中の操作へフラグと、呼び出し中有効な専用 STA の所有者を指定する
	unsafe {
		check((table.set_flags)(operation.raw(), flags))?;
		check((table.set_owner)(operation.raw(), owner))?;
	}
	// 開始時のパスを順に検査し、一件でも予約できなければ全体を実行しない
	let schedule = if moving {
		table.move_item
	} else {
		table.copy_item
	};
	for path in sources {
		let source = item(path)?;
		// 出力名のない項目とコピー元配下への再帰的な複製を拒否する
		if (moving && path.parent() == Some(destination))
			|| path.file_name().is_none()
			|| (path.metadata()?.is_dir() && resolved.starts_with(path.canonicalize()?))
		{
			return Err(io::ErrorKind::InvalidInput.into());
		}
		// SAFETY: 同じ STA で取得した元と宛先を借用する。変更名や通知先は指定しない
		check(unsafe {
			schedule(
				operation.raw(),
				source.raw(),
				target.raw(),
				null(),
				null_mut(),
			)
		})?;
	}
	let mut aborted = 0;
	// SAFETY: 操作を一度実行し、成否に関係なく有効な出力先へ中断結果を取得する
	let (performed, queried) = unsafe {
		let performed = (table.perform)(operation.raw());
		(performed, (table.aborted)(operation.raw(), &mut aborted))
	};
	check(performed)?;
	check(queried)?;
	// API の呼び出し成功後も一部の取消を完了扱いしない
	if aborted != 0 {
		return Err(io::ErrorKind::Interrupted.into());
	}
	Ok(())
}

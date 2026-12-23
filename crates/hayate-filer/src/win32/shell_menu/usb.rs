//------------------------------------------------------------------------------
/*!
 * - ファイル: usb.rs
 * - 概要: ドライブ文字と USB 記憶装置の対応を確認し、Windows に安全な取り外しを要求します。
 * - バージョン: 01.00.00
 * - 作成日: 2026/12/21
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

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::mem::size_of_val;
use std::os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle};
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::{
	Devices::{DeviceAndDriverInstallation as cm, Properties as prop},
	Foundation::{ERROR_DEVICE_IN_USE, ERROR_GEN_FAILURE, ERROR_MEDIA_CHANGED, MAX_PATH},
	Storage::FileSystem as fs,
	System::{IO::DeviceIoControl, Ioctl as ctl, SystemInformation::GetSystemWindowsDirectoryW},
};

/// メニューを開いた時点の割り当てと接続です。検査に使ったファイルハンドルは保持しません。
#[derive(PartialEq, Eq)]
pub(super) struct Device {
	/// 操作対象のドライブ文字です。
	letter: u8,
	/// 現在の DOS デバイス名が指すボリュームです。
	mapping: Vec<u16>,
	/// ボリューム全体が属する一つのディスク番号です。
	number: u32,
	/// ディスクのインスタンス ID です。ディスク番号の再利用を検出します。
	instance: Vec<u16>,
	/// Windows が管理する着脱可能な USB 記憶装置の DEVINST です。解放は不要です。
	parent: u32,
	/// 同じ機器を抜き差しした場合も検出するための最終接続時刻です。
	arrival: u64,
}

impl Device {
	//------------------------------------------------------------------------------
	/** 専用 STA で英大文字 letter の USB 記憶装置を照会します。非対応、曖昧な割り当て、照会失敗は None です。 */
	//------------------------------------------------------------------------------
	pub(super) fn find(letter: u8) -> Option<Self> {
		// ルート以外やネットワーク、SUBST の別名をデバイスとして開かない。
		if !letter.is_ascii_uppercase() {
			return None;
		}
		let mapping = super::drive_mapping(letter).ok()?;
		let target = String::from_utf16(&mapping).ok()?;
		let suffix = target.strip_prefix(r"\Device\HarddiskVolume")?;
		// 正規のボリューム直下だけを検査する。
		if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
			return None;
		}
		let volume = open_volume(letter)?;
		// 固定ディスクとして見える USB も含め、バスを検査した後にだけ機器を列挙する。
		if !uses_usb(&volume) {
			return None;
		}
		let number = single_disk(&volume)?;
		// Windows が動作するディスク上の別パーティションも除外する。
		if number == single_disk(&open_volume(windows_drive()?)?)? {
			return None;
		}
		let (disk, instance) = disk_node(number)?;
		let parent = removable_parent(disk)?;
		let arrival = arrival_time(parent)?;
		// 列挙中に取り外された機器を候補にしない。
		if super::drive_mapping(letter).ok()? != mapping {
			return None;
		}
		Some(Self {
			letter,
			mapping,
			number,
			instance,
			parent,
			arrival,
		})
	}

	//------------------------------------------------------------------------------
	/** 専用 STA で同一接続を再確認し、Windows に取り外しを一度だけ要求します。割り当て変更時と拒否時は失敗を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn eject(self) -> io::Result<()> {
		// 照合用のボリュームとディスクを閉じた後、同じ USB 親にだけ要求する。
		if Self::find(self.letter).as_ref() != Some(&self) {
			return Err(io::Error::from_raw_os_error(ERROR_MEDIA_CHANGED as i32));
		}
		let mut veto = cm::PNP_VetoTypeUnknown;
		// SAFETY: 直前に照合したローカル DEVINST を使用し、理由の表示は名前領域を渡さず PnP に委ねる。
		let status =
			unsafe { cm::CM_Request_Device_EjectW(self.parent, &mut veto, null_mut(), 0, 0) };
		eject_result(status, veto)
	}
}

//------------------------------------------------------------------------------
/** PnP の status と拒否理由 veto を OS エラーへ変換します。失敗時に別の方法で機器を切断しません。 */
//------------------------------------------------------------------------------
fn eject_result(status: cm::CONFIGRET, veto: cm::PNP_VETO_TYPE) -> io::Result<()> {
	// 処理が受理された場合だけ成功とする。
	if status == cm::CR_SUCCESS {
		return Ok(());
	}
	// 開いているファイルやアプリが取り外しを拒否した場合は使用中と伝える。
	let code = if status == cm::CR_REMOVE_VETOED
		&& matches!(
			veto,
			cm::PNP_VetoOutstandingOpen
				| cm::PNP_VetoPendingClose
				| cm::PNP_VetoWindowsApp
				| cm::PNP_VetoWindowsService
		) {
		ERROR_DEVICE_IN_USE
	} else {
		// SAFETY: CONFIGRET は Win32 のエラー番号と異なるため、値だけを渡して変換する。
		unsafe { cm::CM_MapCrToWin32Err(status, ERROR_GEN_FAILURE) }
	};
	Err(io::Error::from_raw_os_error(code as i32))
}

//------------------------------------------------------------------------------
/** デバイス path を属性照会専用で開きます。失敗時は None、成功時は返した File がハンドルを所有します。 */
//------------------------------------------------------------------------------
fn open_device(path: impl AsRef<Path>) -> Option<File> {
	File::options()
		.access_mode(0)
		.share_mode(fs::FILE_SHARE_READ | fs::FILE_SHARE_WRITE | fs::FILE_SHARE_DELETE)
		.open(path)
		.ok()
}

//------------------------------------------------------------------------------
/** 検査済みのドライブ文字 letter からボリュームを開きます。未接続や照会拒否は None です。 */
//------------------------------------------------------------------------------
fn open_volume(letter: u8) -> Option<File> {
	open_device(format!(r"\\.\{}:", char::from(letter)))
}

//------------------------------------------------------------------------------
/** Windows のシステムディレクトリがあるドライブ文字を取得します。特定できない場合は None です。 */
//------------------------------------------------------------------------------
fn windows_drive() -> Option<u8> {
	let mut path = [0u16; MAX_PATH as usize];
	// SAFETY: 出力先とその UTF-16 の要素数を同期呼び出し中だけ渡す。
	let length = unsafe { GetSystemWindowsDirectoryW(path.as_mut_ptr(), path.len() as u32) };
	// 不完全なパスではシステム側のディスクを除外できない。
	if length < 3 || length as usize >= path.len() || path[1..3] != [58, 92] {
		return None;
	}
	u8::try_from(path[0]).ok().filter(u8::is_ascii_alphabetic)
}

//------------------------------------------------------------------------------
/** volume の記憶装置のバスが USB と確認できた場合だけ真を返します。媒体の着脱区分には依存しません。 */
//------------------------------------------------------------------------------
fn uses_usb(volume: &File) -> bool {
	let query = ctl::STORAGE_PROPERTY_QUERY {
		PropertyId: ctl::StorageDeviceProperty,
		QueryType: ctl::PropertyStandardQuery,
		..Default::default()
	};
	// 可変長の末尾文字列を含む出力のうち、BusType の範囲だけを復元する。
	let mut output = [0u8; 1024];
	let mut returned = 0;
	// SAFETY: 借用した同期ハンドルと、構造体と出力領域のバイト数を渡す。完了まで全領域が有効。
	let ok = unsafe {
		DeviceIoControl(
			volume.as_raw_handle(),
			ctl::IOCTL_STORAGE_QUERY_PROPERTY,
			(&raw const query).cast(),
			size_of_val(&query) as u32,
			output.as_mut_ptr().cast(),
			output.len() as u32,
			&mut returned,
			null_mut(),
		)
	};
	const BUS: usize = std::mem::offset_of!(ctl::STORAGE_DEVICE_DESCRIPTOR, BusType);
	let bus = fs::BusTypeUsb.to_ne_bytes();
	ok != 0 && returned as usize >= BUS + bus.len() && output[BUS..BUS + bus.len()] == bus
}

//------------------------------------------------------------------------------
/** volume が一つの連続領域に収まるときだけディスク番号を返します。複数ディスクや照会失敗は除外します。 */
//------------------------------------------------------------------------------
fn single_disk(volume: &File) -> Option<u32> {
	let mut extents = ctl::VOLUME_DISK_EXTENTS::default();
	let mut returned = 0;
	// SAFETY: 同期ハンドルと一領域分の有効な構造体を渡し、サイズ不足の部分出力を採用しない。
	let ok = unsafe {
		DeviceIoControl(
			volume.as_raw_handle(),
			fs::IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
			null(),
			0,
			(&raw mut extents).cast(),
			size_of_val(&extents) as u32,
			&mut returned,
			null_mut(),
		)
	};
	(ok != 0 && returned as usize == size_of_val(&extents) && extents.NumberOfDiskExtents == 1)
		.then_some(extents.Extents[0].DiskNumber)
}

//------------------------------------------------------------------------------
/** 終端を除く機器パス path に対応するディスク番号を返します。照会拒否やディスク以外は None です。 */
//------------------------------------------------------------------------------
fn disk_number(path: &[u16]) -> Option<u32> {
	let file = open_device(OsString::from_wide(path))?;
	let mut number = ctl::STORAGE_DEVICE_NUMBER::default();
	let mut returned = 0;
	// SAFETY: File を同期呼び出し中保持し、固定サイズの出力先とそのバイト数を渡す。
	let ok = unsafe {
		DeviceIoControl(
			file.as_raw_handle(),
			ctl::IOCTL_STORAGE_GET_DEVICE_NUMBER,
			null(),
			0,
			(&raw mut number).cast(),
			size_of_val(&number) as u32,
			&mut returned,
			null_mut(),
		)
	};
	(ok != 0
		&& returned as usize == size_of_val(&number)
		&& number.DeviceType == fs::FILE_DEVICE_DISK)
		.then_some(number.DeviceNumber)
}

//------------------------------------------------------------------------------
/**
 * 現在有効なディスクインターフェイスから number に対応する DEVINST とインスタンス ID を返します。
 * 列挙中の増減、該当なし、複数一致、ID 取得失敗は未確定とします。
 */
//------------------------------------------------------------------------------
fn disk_node(number: u32) -> Option<(u32, Vec<u16>)> {
	let class = ctl::GUID_DEVINTERFACE_DISK;
	let flags = cm::CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
	let mut length = 0;
	// 照会に失敗した場合や、一覧の終端しかない場合には処理を始めない。
	// SAFETY: 有効なディスク用 GUID と文字数の出力先を渡し、全インスタンスを対象とする。
	if unsafe { cm::CM_Get_Device_Interface_List_SizeW(&mut length, &class, null(), flags) }
		!= cm::CR_SUCCESS
		|| length < 2
	{
		return None;
	}
	let mut paths = vec![0u16; length as usize];
	// 機器の追加により必要な長さが変化した場合も部分的な結果は使用しない。
	// SAFETY: 直前に照会した UTF-16 の要素数分の出力領域を同じクラスと条件で渡す。
	if unsafe {
		cm::CM_Get_Device_Interface_ListW(&class, null(), paths.as_mut_ptr(), length, flags)
	} != cm::CR_SUCCESS
	{
		return None;
	}
	let mut matches = paths
		.split_inclusive(|&unit| unit == 0)
		.take_while(|path| path.len() > 1)
		.filter(|path| path.strip_suffix(&[0]).and_then(disk_number) == Some(number));
	let path = matches.next()?;
	// 対象を一意に決められない場合は取り外し先を選ばない。
	if matches.next().is_some() {
		return None;
	}
	let mut instance = vec![0u16; cm::MAX_DEVICE_ID_LEN as usize];
	let mut size = size_of_val(instance.as_slice()) as u32;
	let mut kind = 0;
	// SAFETY: 終端を検査済みのパスと、UTF-16 整列の出力先、領域のバイト数を渡す。
	let status = unsafe {
		cm::CM_Get_Device_Interface_PropertyW(
			path.as_ptr(),
			&prop::DEVPKEY_Device_InstanceId,
			&mut kind,
			instance.as_mut_ptr().cast(),
			&mut size,
			0,
		)
	};
	// 空の ID でルートの DEVINST を取得しないよう、文字列全体を検査する。
	if status != cm::CR_SUCCESS || kind != prop::DEVPROP_TYPE_STRING || !size.is_multiple_of(2) {
		return None;
	}
	instance.truncate(size as usize / 2);
	let id = instance.strip_suffix(&[0])?;
	// 項目の一部を別の機器名として解決しない。
	if id.is_empty() || id.contains(&0) {
		return None;
	}
	let mut node = 0;
	// SAFETY: 終端付きのインスタンス ID と出力先を保持し、現在接続中の機器だけを要求する。
	let status = unsafe {
		cm::CM_Locate_DevNodeW(&mut node, instance.as_ptr(), cm::CM_LOCATE_DEVNODE_NORMAL)
	};
	(status == cm::CR_SUCCESS).then_some((node, instance))
}

//------------------------------------------------------------------------------
/** node の動作状態を調べ、必要なフラグ required を満たす正常な機器だけに真を返します。 */
//------------------------------------------------------------------------------
fn ready(node: u32, required: u32) -> bool {
	let mut status = 0;
	let mut problem = 0;
	// SAFETY: ローカルの DEVINST を値で渡し、状態と問題番号には別々の出力先を指定する。
	let result = unsafe { cm::CM_Get_DevNode_Status(&mut status, &mut problem, node, 0) };
	let required = required | cm::DN_STARTED | cm::DN_DISABLEABLE;
	result == cm::CR_SUCCESS
		&& status & required == required
		&& status & (cm::DN_HAS_PROBLEM | cm::DN_QUERY_REMOVE_PENDING) == 0
}

//------------------------------------------------------------------------------
/** disk 一台だけを直接管理する取り外し可能な USB 記憶装置を返します。ハブなどの上位機器へは遡りません。 */
//------------------------------------------------------------------------------
fn removable_parent(disk: u32) -> Option<u32> {
	let mut parent = 0;
	let mut child = 0;
	let mut sibling = 0;
	// 同じ装置の別ディスクや他機能まで停止させないよう、直下の子が対象一件だけか確かめる。
	// SAFETY: ローカルの機器番号と出力先を渡し、成功した呼び出しの番号だけを次に渡す。
	if !ready(disk, 0)
		|| unsafe { cm::CM_Get_Parent(&mut parent, disk, 0) } != cm::CR_SUCCESS
		|| !ready(parent, cm::DN_REMOVABLE)
		|| unsafe { cm::CM_Get_Child(&mut child, parent, 0) } != cm::CR_SUCCESS
		|| child != disk
		|| unsafe { cm::CM_Get_Sibling(&mut sibling, child, 0) } != cm::CR_NO_SUCH_DEVNODE
	{
		return None;
	}
	let mut service = [0u16; 32];
	let mut size = size_of_val(&service) as u32;
	let mut kind = 0;
	// SAFETY: 確認済みの親からサービス名を取得し、出力先の容量はバイト単位で渡す。
	let status = unsafe {
		cm::CM_Get_DevNode_PropertyW(
			parent,
			&prop::DEVPKEY_Device_Service,
			&mut kind,
			service.as_mut_ptr().cast(),
			&mut size,
			0,
		)
	};
	// 取得不能な親やハブを USB ストレージとして扱わない。
	if status != cm::CR_SUCCESS || kind != prop::DEVPROP_TYPE_STRING || !size.is_multiple_of(2) {
		return None;
	}
	let name = String::from_utf16(service.get(..size as usize / 2)?.strip_suffix(&[0])?).ok()?;
	(name.eq_ignore_ascii_case("USBSTOR") || name.eq_ignore_ascii_case("UASPStor"))
		.then_some(parent)
}

//------------------------------------------------------------------------------
/** parent の最終接続時刻を FILETIME 単位で返します。未提供や不完全な値なら同一接続を保証できません。 */
//------------------------------------------------------------------------------
fn arrival_time(parent: u32) -> Option<u64> {
	let mut time = 0u64;
	let mut size = size_of_val(&time) as u32;
	let mut kind = 0;
	// SAFETY: FILETIME と同じ幅の領域をバイト数と共に渡し、型と長さの一致後だけ使用する。
	let status = unsafe {
		cm::CM_Get_DevNode_PropertyW(
			parent,
			&prop::DEVPKEY_Device_LastArrivalDate,
			&mut kind,
			(&raw mut time).cast(),
			&mut size,
			0,
		)
	};
	(status == cm::CR_SUCCESS && kind == prop::DEVPROP_TYPE_FILETIME && size == 8 && time != 0)
		.then_some(time)
}

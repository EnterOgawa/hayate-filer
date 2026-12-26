//------------------------------------------------------------------------------
/*!
 * - ファイル: one_bridge.rs
 * - 概要: 通常権限で取得した OneNote の表示ページを呼び出し元に返す
 * - バージョン: 01.01.00
 * - 作成日: 2026/12/25
 * - 制作者: Shunji Ogawa
 * - 著作権: Copyright (c) 2026 EnterSystem CO.,LTD.
 *
 * ライセンス:
 * SPDX-License-Identifier: Apache-2.0
 * 本ファイルには Apache License, Version 2.0 が適用されます。
 * <https://www.apache.org/licenses/LICENSE-2.0>
 *
 * 会社名: EnterSystem
 */
//------------------------------------------------------------------------------
use std::{
	fs::{File, OpenOptions},
	io::{self, Read, Write},
	os::windows::{
		fs::OpenOptionsExt,
		io::{AsRawHandle, FromRawHandle},
	},
	time::{Duration, Instant},
};
use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, CoCreateInstance};
use windows_core::{BSTR, GUID, HRESULT, IUnknown, Interface};
use windows_sys::Win32::{
	Foundation::*,
	Storage::FileSystem::*,
	System::{Pipes::*, Threading::*},
	UI::WindowsAndMessaging as wm,
};
mod section;
/// 操作開始位置です。通常のページ指定は None です
pub(super) type Origin = Option<(i32, i32)>;
type Object = *mut std::ffi::c_void;
type GetObject = unsafe extern "system" fn(Object, *mut Option<IUnknown>) -> HRESULT;

// OneNote 15.0 タイプライブラリの IApplication。継承した IDispatch を含むスロット番号を使用する
windows_core::imp::define_interface!(
	Application,
	AppTable,
	0x452ac71a_b655_4967_a208_a4cc39dd7949
);
/// 使用する最終メソッドまでの IApplication 関数表です
#[repr(C)]
pub struct AppTable {
	/// IDispatch と参照しないメソッドです
	before: [usize; 7],
	/// GetHierarchy です
	hierarchy: unsafe extern "system" fn(Object, *const u16, i32, *mut BSTR, i32) -> HRESULT,
	/// GetPageContent の前までの未使用項目です
	skip: [usize; 6],
	/// GetPageContent です
	content: unsafe extern "system" fn(Object, *const u16, *mut BSTR, i32, i32) -> HRESULT,
	/// 編集用メソッドは呼び出しません
	unused: [usize; 15],
	/// Windows プロパティです
	windows: GetObject,
}
windows_core::imp::define_interface!(
	Collection,
	CollectionTable,
	0x6d4b9c3e_cc05_493f_85e2_43d1006df96a
);
/// Windows コレクションの関数表です
#[repr(C)]
pub struct CollectionTable {
	/// IDispatch、Item、Count、列挙子です
	before: [usize; 10],
	/// CurrentWindow プロパティです
	current: GetObject,
}
windows_core::imp::define_interface!(
	PageWindow,
	WindowTable,
	0x8e8304b8_cbd1_44f8_b0e8_89c625b2002e
);
/// OneNote.Window の関数表です
#[repr(C)]
pub struct WindowTable {
	/// IDispatch です
	before: [usize; 7],
	/// WindowHandle プロパティです
	handle: unsafe extern "system" fn(Object, *mut u64) -> HRESULT,
	/// CurrentPageId プロパティです
	page: unsafe extern "system" fn(Object, *mut BSTR) -> HRESULT,
	/// CurrentSectionId です
	section: unsafe extern "system" fn(Object, *mut BSTR) -> HRESULT,
	/// CurrentSectionGroupId は参照しません
	group: usize,
	/// CurrentNotebookId です
	notebook: unsafe extern "system" fn(Object, *mut BSTR) -> HRESULT,
}

//------------------------------------------------------------------------------
/** 作業 STA で指定の OneNote ウィンドウと一致する表示ページだけを読みます。失敗時は空のページを作りません */
//------------------------------------------------------------------------------
pub(super) fn read_page(source: usize, origin: Origin) -> io::Result<String> {
	let _sta = crate::win32::drag_copy::Apartment::open()?;
	let missing = || io::Error::other("OneNote で取り込むページを開いてください。");
	// SAFETY: 型ライブラリに従う IID と関数表を指定し、出力参照と BSTR は STA 解放前に破棄する
	unsafe {
		let app: Application = CoCreateInstance(
			&GUID::from_u128(0xdc67e480_c3cb_49f8_8232_60b0c2056c8e),
			None,
			CLSCTX_LOCAL_SERVER,
		)?;
		let mut collection = None;
		(app.vtable().windows)(app.as_raw(), &mut collection).ok()?;
		let collection = collection.ok_or_else(missing)?.cast::<Collection>()?;
		let mut window = None;
		(collection.vtable().current)(collection.as_raw(), &mut window).ok()?;
		let window = window.ok_or_else(missing)?.cast::<PageWindow>()?;
		let mut handle = 0;
		(window.vtable().handle)(window.as_raw(), &mut handle).ok()?;
		// WindowHandle は通常、最上位フレーム内の OneNote::CWorkspace を指す
		if source != 0 && source != wm::GetAncestor(handle as HWND, wm::GA_ROOT) as usize {
			return Err(missing());
		}
		if let Some(point) = origin
			&& let Some(item) = section::identify(source, point)?
		{
			return section::collect(&app, &window, item);
		}
		let mut id = BSTR::new();
		(window.vtable().page)(window.as_raw(), &mut id).ok()?;
		if id.is_empty() {
			return Err(missing());
		}
		content(&app, &id)
	}
}

//------------------------------------------------------------------------------
/** 同じ STA のページ ID で埋め込み画像を含む XML を取得し、上限を検査します */
//------------------------------------------------------------------------------
fn content(app: &Application, id: &BSTR) -> io::Result<String> {
	// SAFETY: 取得元のアプリと ID は呼び出し中有効であり、結果は所有する BSTR で受け取る
	unsafe {
		let mut xml = BSTR::new();
		// piBinaryData と xs2013 で本文と埋め込み画像を同じ版から得る
		(app.vtable().content)(app.as_raw(), id.as_ptr(), &mut xml, 1, 2).ok()?;
		if xml.len() > 64 * 1024 * 1024 {
			return Err(io::Error::other("取り込むページが大きすぎます。"));
		}
		String::from_utf16(&xml).map_err(io::Error::other)
	}
}

const LIMIT: usize = 192 * 1024 * 1024;

//------------------------------------------------------------------------------
/** 呼び出しごとに生成した番号だけからローカルのパイプ名を組み立てます */
//------------------------------------------------------------------------------
fn name(id: u128) -> String {
	format!(r"\\.\pipe\HayateNotes-{id:032x}")
}

//------------------------------------------------------------------------------
/** 接続相手の実行ファイルを照合します。照会不能の場合も内容を渡しません */
//------------------------------------------------------------------------------
fn verify(pid: u32) -> io::Result<()> {
	use std::os::windows::ffi::OsStrExt;
	let mut path = vec![0u16; 32768];
	let mut len = path.len() as u32;
	// SAFETY: 照会専用ハンドルはこの呼び出しで閉じ、確保済みの文字数を渡す
	unsafe {
		let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
		if process.is_null() {
			return Err(io::Error::last_os_error());
		}
		let ok = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len);
		CloseHandle(process);
		if ok != 0
			&& path[..len as usize]
				.iter()
				.copied()
				.eq(std::env::current_exe()?.as_os_str().encode_wide())
		{
			return Ok(());
		}
	}
	Err(io::ErrorKind::PermissionDenied.into())
}

//------------------------------------------------------------------------------
/** 作業スレッドだけで通信を待ち、期限を過ぎた場合は受信途中のデータを破棄します */
//------------------------------------------------------------------------------
fn pause(until: Instant) -> io::Result<()> {
	if Instant::now() >= until {
		return Err(io::ErrorKind::TimedOut.into());
	}
	std::thread::sleep(Duration::from_millis(5));
	Ok(())
}

//------------------------------------------------------------------------------
/** 内部引数を検査し、通常権限の専用プロセスで指定元の表示ページだけを読みます */
//------------------------------------------------------------------------------
pub(crate) fn serve(mut args: impl Iterator<Item = std::ffi::OsString>) -> io::Result<()> {
	let mut next = || {
		args.next()
			.and_then(|v| v.into_string().ok())
			.ok_or(io::ErrorKind::InvalidInput)
	};
	let id = next()?.parse().map_err(io::Error::other)?;
	let pid = next()?.parse().map_err(io::Error::other)?;
	let source = next()?.parse().map_err(io::Error::other)?;
	if args.next().is_some() || super::view::elevated() {
		return Err(io::ErrorKind::PermissionDenied.into());
	}
	send(id, pid, |point| read_page(source, point))
}

//------------------------------------------------------------------------------
/** 単一のローカル接続で依頼元を確認後、長さ付きの結果を返します。切断時は再送しません */
//------------------------------------------------------------------------------
pub(super) fn send(
	id: u128,
	parent: u32,
	read: impl FnOnce(Origin) -> io::Result<String>,
) -> io::Result<()> {
	let path: Vec<_> = name(id).encode_utf16().chain([0]).collect();
	let until = Instant::now() + Duration::from_secs(15);
	// SAFETY: 終端付き名と既定のアクセス制御を使い、成功したハンドルは File に一度だけ移管する
	let mut file = unsafe {
		let handle = CreateNamedPipeW(
			path.as_ptr(),
			PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
			PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
			1,
			512 * 1024,
			0,
			0,
			std::ptr::null(),
		);
		if handle == INVALID_HANDLE_VALUE {
			return Err(io::Error::last_os_error());
		}
		let file = File::from_raw_handle(handle);
		loop {
			if ConnectNamedPipe(handle, std::ptr::null_mut()) != 0 {
				break;
			}
			let e = io::Error::last_os_error();
			match e.raw_os_error().map(|n| n as u32) {
				Some(ERROR_PIPE_CONNECTED) => break,
				Some(ERROR_PIPE_LISTENING) => pause(until)?,
				_ => return Err(e),
			}
		}
		let mut pid = 0;
		if GetNamedPipeClientProcessId(handle, &mut pid) == 0 || pid != parent {
			return Err(io::ErrorKind::PermissionDenied.into());
		}
		verify(pid)?;
		file
	};
	let mut bytes = [0u8; 8];
	read_request(&file, &mut bytes, until)?;
	let [a, b, c, d, e, f, g, h] = bytes;
	let x = i32::from_le_bytes([a, b, c, d]);
	let y = i32::from_le_bytes([e, f, g, h]);
	let (status, data) = match read((x != i32::MIN).then_some((x, y))) {
		Ok(s) => (0u8, s),
		Err(e) => (1, e.to_string()),
	};
	if data.len() > LIMIT {
		return Err(io::ErrorKind::InvalidData.into());
	}
	let size = (data.len() as u32).to_le_bytes();
	let end = Instant::now() + Duration::from_secs(30);
	for mut part in [&[status][..], &size, data.as_bytes()] {
		while !part.is_empty() {
			let n = file.write(&part[..part.len().min(65536)])?;
			if n == 0 {
				pause(end)?
			} else {
				part = &part[n..]
			}
		}
	}
	// 短い応答でも、受信側が相手の照合と受信を済ませるまでプロセスを維持する
	let mut ack = [0];
	read_request(&file, &mut ack, end)?;
	if ack[0] == 1 {
		Ok(())
	} else {
		Err(io::ErrorKind::InvalidData.into())
	}
}

//------------------------------------------------------------------------------
/** 非ブロッキングパイプから開始位置または完了通知を期限内に読みます */
//------------------------------------------------------------------------------
fn read_request(file: &File, mut buf: &mut [u8], end: Instant) -> io::Result<()> {
	while !buf.is_empty() {
		let mut n = 0;
		// SAFETY: 同期読み取りで残りのバッファ長だけを指定し、成功時だけ読み取り位置を進める
		if unsafe {
			ReadFile(
				file.as_raw_handle(),
				buf.as_mut_ptr(),
				buf.len() as u32,
				&mut n,
				std::ptr::null_mut(),
			)
		} != 0
		{
			if n == 0 {
				return Err(io::ErrorKind::UnexpectedEof.into());
			}
			buf = &mut buf[n as usize..];
		} else {
			let err = io::Error::last_os_error();
			if err.raw_os_error() != Some(ERROR_NO_DATA as i32) {
				return Err(err);
			}
			pause(end)?;
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 通常権限の読み取り処理を起動し、相手と長さを確認した完全な結果だけを返します */
//------------------------------------------------------------------------------
pub(super) fn fetch(
	source: usize,
	origin: Origin,
	launch: impl FnOnce(&str) -> io::Result<()>,
) -> io::Result<String> {
	let id = GUID::new()?.to_u128();
	launch(&format!(
		"--read-onenote {id} {} {source}",
		std::process::id()
	))?;
	receive(id, origin)
}

//------------------------------------------------------------------------------
/** 匿名セキュリティレベルで接続し、相手に呼び出し元の権限を渡しません */
//------------------------------------------------------------------------------
fn receive(id: u128, origin: Origin) -> io::Result<String> {
	let until = Instant::now() + Duration::from_secs(15);
	let path = name(id);
	let mut file = loop {
		match OpenOptions::new()
			.read(true)
			.write(true)
			.security_qos_flags(SECURITY_ANONYMOUS | SECURITY_SQOS_PRESENT)
			.open(&path)
		{
			Ok(f) => break f,
			Err(e) if e.kind() == io::ErrorKind::NotFound => pause(until)?,
			Err(e) => return Err(e),
		}
	};
	let mut pid = 0;
	// SAFETY: file の所有中に照会し、成功時だけ出力された識別子を使う
	if unsafe { GetNamedPipeServerProcessId(file.as_raw_handle(), &mut pid) } == 0 {
		return Err(io::Error::last_os_error());
	}
	verify(pid)?;
	let (x, y) = origin.unwrap_or((i32::MIN, 0));
	file.write_all(&[x.to_le_bytes(), y.to_le_bytes()].concat())?;
	let end = Instant::now() + Duration::from_secs(if origin.is_some() { 180 } else { 45 });
	let mut fill = |mut buf: &mut [u8]| -> io::Result<()> {
		while !buf.is_empty() {
			let mut ready = 0;
			// SAFETY: 単一の読み手が所有し、残量だけを有効な出力先に取得する
			if unsafe {
				PeekNamedPipe(
					file.as_raw_handle(),
					std::ptr::null_mut(),
					0,
					std::ptr::null_mut(),
					&mut ready,
					std::ptr::null_mut(),
				)
			} == 0
			{
				return Err(io::Error::last_os_error());
			}
			if ready == 0 {
				pause(end)?;
				continue;
			}
			let (chunk, rest) = buf.split_at_mut(buf.len().min(ready as usize));
			file.read_exact(chunk)?;
			buf = rest;
		}
		Ok(())
	};
	let mut header = [0; 5];
	fill(&mut header)?;
	let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
	if len > LIMIT || header[0] > 1 {
		return Err(io::ErrorKind::InvalidData.into());
	}
	let mut bytes = vec![0; len];
	fill(&mut bytes)?;
	file.write_all(&[1])?;
	let text = String::from_utf8(bytes).map_err(io::Error::other)?;
	if header[0] == 0 {
		Ok(text)
	} else {
		Err(io::Error::other(text))
	}
}

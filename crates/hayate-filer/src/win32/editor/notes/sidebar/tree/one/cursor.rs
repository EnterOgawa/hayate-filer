//------------------------------------------------------------------------------
/*!
 * - ファイル: cursor.rs
 * - 概要: OneNote 独自ドラッグのマウス捕捉中だけ表示を切り替える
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

use super::*;
use std::{
	sync::mpsc,
	time::{Duration, Instant},
};
use windows_sys::Win32::{Foundation::CloseHandle, System::Threading as th};

//------------------------------------------------------------------------------
/** 画面を所有しない作業スレッドに限り、マウスを捕捉したスレッドと表示状態を共有します。
接続失敗時は何も変更せず、終了時は必ず解除します */
//------------------------------------------------------------------------------
fn with_capture(handle: HWND, thread: u32, mut show: impl FnMut()) -> io::Result<()> {
	/// 接続したスレッド内だけで有効な解除処理です
	struct Link(u32);
	impl Drop for Link {
		//------------------------------------------------------------------------------
		/** 作業スレッドで接続に成功した組だけを解除します */
		//------------------------------------------------------------------------------
		fn drop(&mut self) {
			// SAFETY: 同じ作業スレッドから同一の組に対して一度だけ解除する
			unsafe {
				th::AttachThreadInput(th::GetCurrentThreadId(), self.0, 0);
			}
		}
	}
	// SAFETY: 専用スレッドのキューを初期化し、他のウィンドウの入力は読み出さず、配送もしない
	unsafe {
		let mut msg = wm::MSG::default();
		wm::PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, wm::PM_NOREMOVE);
		if th::AttachThreadInput(th::GetCurrentThreadId(), thread, 1) == 0 {
			return Err(io::Error::last_os_error());
		}
		let _link = Link(thread);
		if kb::GetCapture() != handle {
			return Err(io::ErrorKind::Interrupted.into());
		}
		show();
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** フレームの実行ファイルを照合し、別のアプリや照会できないプロセスは対象外とします */
//------------------------------------------------------------------------------
fn onenote(pid: u32) -> bool {
	let mut buf = [0u16; 1024];
	let mut n = buf.len() as u32;
	// SAFETY: 実行ファイル名の照会だけを行い、開いたハンドルはこの呼び出し内で閉じる
	unsafe {
		let process = th::OpenProcess(th::PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
		if process.is_null() {
			return false;
		}
		let ok = th::QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut n);
		CloseHandle(process);
		ok != 0
			&& String::from_utf16_lossy(&buf[..n as usize])
				.rsplit('\\')
				.next()
				.is_some_and(|file| file.eq_ignore_ascii_case("ONENOTE.EXE"))
	}
}

//------------------------------------------------------------------------------
/** 表示中のツリーで左ボタンを押し続けている間だけ真です */
//------------------------------------------------------------------------------
fn hovering(tree: HWND) -> bool {
	let mut pt = POINT::default();
	// SAFETY: 座標取得時だけ画面上の最前面の子を照合し、マウス捕捉先は変更しない
	unsafe {
		kb::GetAsyncKeyState(kb::VK_LBUTTON as i32) < 0
			&& kb::GetAsyncKeyState(kb::VK_ESCAPE as i32) >= 0
			&& wm::GetCursorPos(&mut pt) != 0
			&& wm::WindowFromPoint(pt) == tree
	}
}

//------------------------------------------------------------------------------
/** OneNote の捕捉中に限り手形を維持します。ツリーを離れるか、呼び出し元が送信端を破棄すると終了します */
//------------------------------------------------------------------------------
pub(super) fn start(tree: HWND, source: usize) -> Option<mpsc::Sender<()>> {
	let (tx, rx) = mpsc::channel();
	let tree = tree as usize;
	std::thread::Builder::new()
		.name("notes-cursor".into())
		.spawn(move || {
			let mut info = wm::GUITHREADINFO {
				cbSize: size_of::<wm::GUITHREADINFO>() as u32,
				..Default::default()
			};
			let mut pid = 0;
			let mut owner = 0;
			// SAFETY: 前面の捕捉先と操作開始元の所有者を照合し、外部ハンドルの所有権は取得しない
			let thread = unsafe {
				if wm::GetGUIThreadInfo(0, &mut info) == 0 || info.hwndCapture.is_null() {
					return;
				}
				wm::GetWindowThreadProcessId(source as HWND, &mut pid);
				wm::GetWindowThreadProcessId(info.hwndCapture, &mut owner)
			};
			if thread == 0 || pid != owner || !onenote(pid) || !hovering(tree as HWND) {
				return;
			}
			let _ = with_capture(info.hwndCapture, thread, || {
				let end = Instant::now() + Duration::from_secs(30);
				// SAFETY: 現在の捕捉先が変わった時点で表示を止める。OS 所有のカーソルは解放しない
				unsafe {
					let hand = wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_HAND);
					if hand.is_null() {
						return;
					}
					while kb::GetCapture() == info.hwndCapture
						&& hovering(tree as HWND)
						&& Instant::now() < end
					{
						if wm::GetCursor() != hand {
							wm::SetCursor(hand);
						}
						if rx.recv_timeout(Duration::from_millis(6))
							!= Err(mpsc::RecvTimeoutError::Timeout)
						{
							break;
						}
					}
				}
			});
		})
		.ok()?;
	Some(tx)
}

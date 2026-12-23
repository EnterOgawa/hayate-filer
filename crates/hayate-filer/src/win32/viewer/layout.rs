//------------------------------------------------------------------------------
/*!
 * - ファイル: layout.rs
 * - 概要: 画像ビューアーの表示枠と操作部を配置します。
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
use super::{CANVAS, CLOSE, LEFT, PRINT, STATUS, check};
use crate::win32::view::place;
use std::io;
use windows_sys::Win32::{
	Foundation::{HWND, RECT},
	UI::{Shell, WindowsAndMessaging as wm},
};

//------------------------------------------------------------------------------
/** 枠とタイトルを含めた外寸を計算します。UI スレッドで生存中のビューアーに使用します。 */
//------------------------------------------------------------------------------
fn outer(owner: HWND, width: i32, height: i32) -> io::Result<(i32, i32)> {
	let mut rect = RECT {
		right: width,
		bottom: height,
		..Default::default()
	};
	// SAFETY: 同じスレッドのウィンドウからスタイルを取得し、書込先は同期呼び出し中有効。
	unsafe {
		check(wm::AdjustWindowRectEx(
			&mut rect,
			wm::GetWindowLongW(owner, wm::GWL_STYLE) as u32,
			0,
			wm::GetWindowLongW(owner, wm::GWL_EXSTYLE) as u32,
		))?;
	}
	Ok((rect.right - rect.left, rect.bottom - rect.top))
}

//------------------------------------------------------------------------------
/** 未表示の画面に可変枠を付け、既存の本文寸法を保ちます。失敗時の破棄は呼び出し元が行います。 */
//------------------------------------------------------------------------------
pub(super) fn install(owner: HWND, unit: i32) -> io::Result<()> {
	let mut rect = RECT::default();
	// SAFETY: UI が所有する画面の表示前に一度だけ変更し、コールバックには数値だけを渡す。
	unsafe {
		check(wm::GetClientRect(owner, &mut rect))?;
		let style = wm::GetWindowLongW(owner, wm::GWL_STYLE) as u32
			| wm::WS_THICKFRAME
			| wm::WS_MAXIMIZEBOX
			| wm::WS_CLIPCHILDREN;
		check(wm::SetWindowLongW(owner, wm::GWL_STYLE, style as i32))?;
		let (w, h) = outer(owner, rect.right, rect.bottom)?;
		check(Shell::SetWindowSubclass(
			owner,
			Some(resize),
			1,
			unit as usize,
		))?;
		check(wm::SetWindowPos(
			owner,
			std::ptr::null_mut(),
			0,
			0,
			w,
			h,
			wm::SWP_NOMOVE | wm::SWP_NOACTIVATE | wm::SWP_NOZORDER | wm::SWP_FRAMECHANGED,
		))?;
	}
	arrange(owner, unit)
}

//------------------------------------------------------------------------------
/** 現在の本文に合わせて上下の操作領域と画像枠を配置し、失敗時は次のサイズ通知で再試行します。 */
//------------------------------------------------------------------------------
fn arrange(owner: HWND, unit: i32) -> io::Result<()> {
	let mut rect = RECT::default();
	// SAFETY: 子の作成後にのみ呼び出し、各 ID のハンドルは同じ UI スレッドが管理する。
	check(unsafe { wm::GetClientRect(owner, &mut rect) })?;
	// SAFETY: 同期配置中にだけ親の所有する各子を参照する。
	let child = |id: usize| unsafe { wm::GetDlgItem(owner, id as i32) };
	let px = |n| n * unit / 12;
	let width = rect.right - px(20);
	let button = ((width - 7 * px(5)) / 8).min(px(90));
	let mut x = px(10);
	// 回転から印刷までの操作を順番に横へ配置する
	for id in LEFT..=PRINT {
		place(child(id), x, px(8), button, px(26))?;
		x += button + px(5);
	}
	place(
		child(CLOSE),
		rect.right - px(10) - button,
		px(8),
		button,
		px(26),
	)?;
	place(child(CANVAS), px(10), px(42), width, rect.bottom - px(72))?;
	place(child(STATUS), px(10), rect.bottom - px(23), width, px(20))
}

//------------------------------------------------------------------------------
/**
 * 枠のドラッグ中に子を追従させます。画像の描画要求は通常のサイズ通知先でまとめます。
 *
 * # Safety
 *
 * 作成元スレッドで OS が通知し、WM_GETMINMAXINFO の param は同期中のみ書き込み可能です。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn resize(
	owner: HWND,
	msg: u32,
	word: usize,
	param: isize,
	id: usize,
	data: usize,
) -> isize {
	let unit = data as i32;
	match msg {
		wm::WM_GETMINMAXINFO if param != 0 => {
			// 枠を含む最小寸法が得られた場合だけ制限を更新する
			if let Ok((x, y)) = outer(owner, 584 * unit / 12, 240 * unit / 12) {
				// SAFETY: OS がこのメッセージ用に貸し出した有効な構造体の追跡下限だけを更新する。
				let min = unsafe { &mut (*(param as *mut wm::MINMAXINFO)).ptMinTrackSize };
				min.x = x;
				min.y = y;
				return 0;
			}
		}
		wm::WM_SIZE if word != wm::SIZE_MINIMIZED as usize => {
			let _ = arrange(owner, unit);
		}
		wm::WM_NCDESTROY => {
			// SAFETY: 登録した同じ画面と識別子で一度だけ解除する。
			unsafe {
				Shell::RemoveWindowSubclass(owner, Some(resize), id);
			}
		}
		_ => {}
	}
	// SAFETY: 通知引数を変更せず次の手続きへ渡す。
	unsafe { Shell::DefSubclassProc(owner, msg, word, param) }
}

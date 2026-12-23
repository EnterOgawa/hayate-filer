//------------------------------------------------------------------------------
/*!
 * - ファイル: size.rs
 * - 概要: テキスト編集画面の初期外寸を主画面のモニター内に収めます。
 * - バージョン: 01.01.01
 * - 作成日: 2026/12/18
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

use std::{io, ptr::null_mut};
use windows_sys::Win32::{Foundation::RECT, Graphics::Gdi as gdi, UI::WindowsAndMessaging as wm};

use super::frame;
use crate::settings::WindowSize;

//------------------------------------------------------------------------------
/**
 * 一軸の表示位置 position と外寸 length を作業範囲 start 以上 end 未満に収めて返します。
 * 座標と寸法の単位はピクセルです。範囲が空か表現できない場合、外寸が正でない場合は失敗します。
 */
//------------------------------------------------------------------------------
fn fit_axis(position: i32, length: i32, start: i32, end: i32) -> io::Result<(i32, i32)> {
	let available = end.checked_sub(start).ok_or(io::ErrorKind::InvalidData)?;
	let length = length.min(available);
	// 表示できない領域や不正な外寸を Win32 に渡さない。
	if length <= 0 {
		return Err(io::ErrorKind::InvalidData.into());
	}
	// 外寸は作業範囲以下なので end - length は start を下回らない。
	Ok((position.clamp(start, end - length), length))
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで未表示の editor を owner のモニターに収め、初回の ShowWindow に渡す値を返します。
 *
 * # Arguments
 *
 * owner と editor は同一スレッドが所有する主画面と編集画面です。saved は通常時の外寸と
 * 最大化状態で、未指定なら作成直後の外寸を使います。depth は既存の編集画面数です。
 *
 * # Errors
 *
 * 作業領域、ウィンドウ外寸の取得や配置に失敗した場合は未表示のまま呼び出し元に破棄を任せます。
 */
//------------------------------------------------------------------------------
pub(super) fn restore(
	owner: &frame::Frame,
	editor: &frame::Frame,
	saved: Option<WindowSize>,
	depth: usize,
) -> io::Result<wm::SHOW_WINDOW_CMD> {
	let mut bounds = RECT::default();
	let mut monitor = gdi::MONITORINFO {
		cbSize: size_of::<gdi::MONITORINFO>() as u32,
		..Default::default()
	};
	// SAFETY: 所有中の二画面とシステム所有のモニターを照会し、同期呼び出し中だけ出力先を貸す。
	unsafe {
		frame::check(wm::GetWindowRect(editor.handle, &mut bounds))?;
		let display = gdi::MonitorFromWindow(owner.handle, gdi::MONITOR_DEFAULTTONEAREST);
		frame::check(gdi::GetMonitorInfoW(display, &mut monitor))?;
	}
	// 新しいモニターが小さい場合も、最大化を解除した際に通常の枠全体が見えるようにする。
	let area = monitor.rcWork;
	let width = saved.map_or(bounds.right - bounds.left, |size| size.width);
	let height = saved.map_or(bounds.bottom - bounds.top, |size| size.height);
	let step = (depth % 8) as i32 * 24;
	let shift = |p: i32, start: i32| {
		// 既存画面との重なりを避け、作業領域の端ではずらす方向を変える。
		if p - start >= step {
			p - step
		} else {
			p + step
		}
	};
	let (x, width) = fit_axis(shift(bounds.left, area.left), width, area.left, area.right)?;
	let (y, height) = fit_axis(shift(bounds.top, area.top), height, area.top, area.bottom)?;
	// SAFETY: 未表示の編集画面だけに検証済みの位置と外寸を設定し、所有者の順序とフォーカスを保つ。
	frame::check(unsafe {
		wm::SetWindowPos(
			editor.handle,
			null_mut(),
			x,
			y,
			width,
			height,
			wm::SWP_NOZORDER | wm::SWP_NOACTIVATE | wm::SWP_NOOWNERZORDER,
		)
	})?;
	// 最小化は記録せず、前回最大化して終了したときだけ最大化で開く。
	Ok(if saved.is_some_and(|size| size.maximized) {
		wm::SW_SHOWMAXIMIZED
	} else {
		wm::SW_SHOW
	})
}

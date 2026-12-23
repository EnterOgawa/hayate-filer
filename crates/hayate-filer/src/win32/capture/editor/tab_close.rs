//------------------------------------------------------------------------------
/*!
 * - ファイル: tab_close.rs
 * - 概要: スクリーンショット編集の標準タブに閉じるボタンを重ねます。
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

use std::{cell::Cell, io, ptr, rc::Rc};

use windows_sys::{
	Win32::{
		Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
		Graphics::Gdi as gdi,
		UI::{Controls as cc, Input::KeyboardAndMouse as kb, Shell, WindowsAndMessaging as wm},
	},
	core::w,
};

use crate::win32::{frame, theme};

/// 編集画面へ対象のタブ位置を通知する閉じるコマンドです。
pub(super) const CLOSE_TAB: usize = 8497;

/// 押下と解放を同じボタンで照合します。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Button {
	/// タブ右端の × が対象です。
	Left,
	/// タブ全体が対象です。
	Middle,
}

/// タブの所有スレッドでだけ使用するポインター操作の状態です。
#[derive(Default)]
struct State {
	/// × にポインターが重なっているタブの表示位置です。
	hover: Cell<Option<usize>>,
	/// 同じ位置でボタンを離すまで保持する押下位置とボタンです。
	pressed: Cell<Option<(usize, Button)>>,
	/// OS にポインター離脱の通知を要求済みです。
	tracking: Cell<bool>,
}

//------------------------------------------------------------------------------
/**
 * 生成直後の標準タブ tabs に、UI スレッドで閉じる操作を登録します。
 * 登録済みの場合はそのまま成功します。
 *
 * # Errors
 *
 * 登録できない場合は状態を解放してエラーを返します。成功時はタブの最終破棄時に解放します。
 */
//------------------------------------------------------------------------------
pub(super) fn attach(tabs: HWND) -> io::Result<()> {
	let mut data = 0;
	// SAFETY: tabs は同じスレッドで生成した標準タブで、出力先は呼出中有効です。
	if unsafe { Shell::GetWindowSubclass(tabs, Some(procedure), CLOSE_TAB, &mut data) } != 0 {
		return Ok(());
	}
	let state = Rc::into_raw(Rc::new(State::default()));
	// SAFETY: 一所有分をサブクラスに渡し、登録失敗時だけこの呼び出しで回収します。
	if unsafe { Shell::SetWindowSubclass(tabs, Some(procedure), CLOSE_TAB, state as usize) } == 0 {
		let error = io::Error::last_os_error();
		// SAFETY: 登録に失敗して移譲されなかった一所有分を回収します。
		unsafe { drop(Rc::from_raw(state)) };
		return Err(error);
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 所有 UI スレッドで、フォーカスや選択を変えずにサブクラスへ直接配送する押下かを判定します。 */
//------------------------------------------------------------------------------
pub(super) fn handles(tabs: HWND, msg: &wm::MSG) -> bool {
	// 編集画面のほかの子に届いた操作は、その子の入力処理に委ねます。
	if msg.hwnd != tabs {
		return false;
	}
	let button = match msg.message {
		wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK => Button::Left,
		wm::WM_MBUTTONDOWN | wm::WM_MBUTTONDBLCLK => Button::Middle,
		_ => return false,
	};
	target(tabs, msg.lParam, button).is_some()
}

//------------------------------------------------------------------------------
/** tabs のクライアント座標で、スクロールボタンが覆っていない描画範囲を返します。 */
//------------------------------------------------------------------------------
fn visible(tabs: HWND) -> Option<RECT> {
	let mut client = RECT::default();
	// SAFETY: UI スレッドのタブとその標準のスクロール子から、呼出し中だけ位置を取得します。
	unsafe {
		// 矩形を取得できなければ、入力や描画を始めません。
		if wm::GetClientRect(tabs, &mut client) == 0 {
			return None;
		}
		let scroller = wm::FindWindowExW(tabs, ptr::null_mut(), w!("msctls_updown32"), ptr::null());
		let mut rect = RECT::default();
		// 多数のタブをスクロールする標準ボタンを描画と入力の両方から除外します。
		if !scroller.is_null()
			&& wm::IsWindowVisible(scroller) != 0
			&& wm::GetWindowRect(scroller, &mut rect) != 0
		{
			gdi::MapWindowPoints(ptr::null_mut(), tabs, (&raw mut rect).cast(), 2);
			client.right = client.right.min(rect.left);
		}
	}
	Some(client)
}

//------------------------------------------------------------------------------
/** UI スレッドで tabs の index 番目に現在割り当てられている矩形を取得します。 */
//------------------------------------------------------------------------------
fn item_rect(tabs: HWND, index: usize) -> Option<RECT> {
	let mut rect = RECT::default();
	// SAFETY: UI 所有のタブに、同期通知中だけ出力構造体一件を渡します。
	let valid =
		unsafe { wm::SendMessageW(tabs, cc::TCM_GETITEMRECT, index, &raw mut rect as isize) };
	(valid != 0).then_some(rect)
}

//------------------------------------------------------------------------------
/** タブの右端と縦中央を基準に × の矩形を求めます。見切れる場合はタブのスクロール後まで表示を待ちます。 */
//------------------------------------------------------------------------------
fn button_rect(tab: RECT, client: RECT) -> Option<RECT> {
	let size = (tab.bottom - tab.top - 2).min(16);
	let right = tab.right - 2;
	let top = tab.top + (tab.bottom - tab.top - size) / 2;
	let rect = RECT {
		left: right - size,
		top,
		right,
		bottom: top + size,
	};
	(size >= 8
		&& rect.left >= tab.left + 2
		&& rect.left >= client.left
		&& rect.right <= client.right
		&& rect.top >= client.top
		&& rect.bottom <= client.bottom)
		.then_some(rect)
}

//------------------------------------------------------------------------------
/** 部品の座標で、右端と下端を含まない矩形の内部かを判定します。 */
//------------------------------------------------------------------------------
fn contains(rect: RECT, point: POINT) -> bool {
	(rect.left..rect.right).contains(&point.x) && (rect.top..rect.bottom).contains(&point.y)
}

//------------------------------------------------------------------------------
/** UI スレッドで押下または解放座標にあるタブを探します。左ボタンの場合は × の範囲だけが対象です。 */
//------------------------------------------------------------------------------
fn target(tabs: HWND, param: LPARAM, button: Button) -> Option<usize> {
	let point = POINT {
		x: i32::from(param as i16),
		y: i32::from((param >> 16) as i16),
	};
	let client = visible(tabs)?;
	// スクロールボタンやクライアント領域外はタブへ結び付けません。
	if !contains(client, point) {
		return None;
	}
	let mut hit = cc::TCHITTESTINFO {
		pt: point,
		flags: 0,
	};
	// SAFETY: 標準タブへクライアント座標を同期照会し、構造体は復帰まで保持します。
	let index = unsafe { wm::SendMessageW(tabs, cc::TCM_HITTEST, 0, &raw mut hit as isize) };
	let index = usize::try_from(index).ok()?;
	let tab = item_rect(tabs, index)?;
	let area = match button {
		Button::Left => button_rect(tab, client)?,
		Button::Middle => tab,
	};
	contains(area, point).then_some(index)
}

//------------------------------------------------------------------------------
/** UI スレッドで tabs の描画先を借用し、標準描画の上に閉じるボタンを描きます。DC の設定は呼出し前に戻します。 */
//------------------------------------------------------------------------------
fn paint(tabs: HWND, dc: gdi::HDC, hover: Option<usize>) {
	// 印刷や画面描画で DC を取得できない場合は標準描画を残します。
	if dc.is_null() {
		return;
	}
	// タブの表示範囲が分かる場合だけ重ね描画します。
	let Some(client) = visible(tabs) else { return };
	let dark = theme::dark();
	// SAFETY: DC は現在の描画通知の間だけ有効です。矩形と共有フォントは同期処理中だけ借ります。
	unsafe {
		let saved = gdi::SaveDC(dc);
		// 元の描画設定へ戻せない場合は何も変更しません。
		if saved == 0 {
			return;
		}
		let font = wm::SendMessageW(tabs, wm::WM_GETFONT, 0, 0);
		// タブに用意された共通のフォントで記号を描きます。
		if font != 0 {
			gdi::SelectObject(dc, font as _);
		}
		gdi::SetBkMode(dc, gdi::TRANSPARENT as i32);
		let selected = wm::SendMessageW(tabs, cc::TCM_GETCURSEL, 0, 0);
		let count = wm::SendMessageW(tabs, cc::TCM_GETITEMCOUNT, 0, 0);
		// 現在表示できる各項目に、選択を変えずにボタンを重ねます。
		for index in 0..count {
			// 見切れた項目は描画せず、標準タブ領域を保ちます。
			let Some(mut rect) =
				item_rect(tabs, index as usize).and_then(|tab| button_rect(tab, client))
			else {
				continue;
			};
			// ポインター下の × だけ強調し、暗色の選択中タブにも背景差をつけます。
			if hover == Some(index as usize) {
				let color = match (dark, selected == index) {
					(true, true) => theme::BASE,
					(true, false) => theme::SELECT,
					(false, _) => gdi::GetSysColor(gdi::COLOR_HIGHLIGHT),
				};
				gdi::SetBkColor(dc, color);
				gdi::ExtTextOutW(
					dc,
					0,
					0,
					gdi::ETO_OPAQUE,
					&rect,
					ptr::null(),
					0,
					ptr::null(),
				);
			}
			let foreground = match (dark, hover == Some(index as usize)) {
				(true, _) => theme::TEXT,
				(false, true) => gdi::GetSysColor(gdi::COLOR_HIGHLIGHTTEXT),
				(false, false) => gdi::GetSysColor(gdi::COLOR_BTNTEXT),
			};
			gdi::SetTextColor(dc, foreground);
			gdi::DrawTextW(
				dc,
				w!("×"),
				1,
				&mut rect,
				gdi::DT_SINGLELINE | gdi::DT_CENTER | gdi::DT_VCENTER | gdi::DT_NOPREFIX,
			);
		}
		gdi::RestoreDC(dc, saved);
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで hover の変化を記録し、標準タブと閉じるボタンをまとめて再描画させます。 */
//------------------------------------------------------------------------------
fn set_hover(tabs: HWND, state: &State, hover: Option<usize>) {
	// 同じボタン内での移動では描画し直しません。
	if state.hover.replace(hover) != hover {
		// SAFETY: UI 所有の子の再描画だけを予約し、同期描画は開始しません。
		unsafe { gdi::InvalidateRect(tabs, ptr::null(), 0) };
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで現在の押下を捨て、タブ自身が保持する捕捉だけを解放します。 */
//------------------------------------------------------------------------------
fn cancel_press(tabs: HWND, state: &State) -> Option<(usize, Button)> {
	let pressed = state.pressed.take();
	// SAFETY: 他の部品がマウスを捕捉している場合は干渉しません。状態を先に確定して再入に備えます。
	unsafe {
		// サブクラスが開始した閉じる操作に限り捕捉を終えます。
		if pressed.is_some() && kb::GetCapture() == tabs {
			kb::ReleaseCapture();
		}
	}
	pressed
}

//------------------------------------------------------------------------------
/**
 * 標準タブの描画に × を加え、同じタブで押下と解放を行ったときだけ親に閉じる通知を送ります。
 * 通知を送れない場合はタブの内容と選択を保ちます。
 *
 * # Safety
 * 登録元の UI スレッドから OS が呼び出し、data は登録時に移譲した有効な Rc の生ポインターです。
 * 印刷用の DC は呼出し中だけ有効です。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn procedure(
	tabs: HWND,
	msg: u32,
	word: WPARAM,
	param: LPARAM,
	id: usize,
	data: usize,
) -> LRESULT {
	let pointer = data as *const State;
	// SAFETY: 登録時の一所有分を最終破棄まで保持し、処理中の再入と破棄に備えて別の所有分を借ります。
	let state = unsafe {
		Rc::increment_strong_count(pointer);
		Rc::from_raw(pointer)
	};
	// SAFETY: OS が渡した同一スレッドのサブクラス通知だけを使います。借用したハンドルは保存しません。
	unsafe {
		match msg {
			wm::WM_PAINT | wm::WM_PRINTCLIENT => {
				let result = Shell::DefSubclassProc(tabs, msg, word, param);
				// 通常描画は標準／共通テーマで完了した後にクライアント DC を得ます。
				if msg == wm::WM_PAINT && wm::IsWindowVisible(tabs) != 0 {
					let dc = gdi::GetDC(tabs);
					// 描画先が得られた場合だけ閉じる印を重ね、取得した DC を返す。
					if !dc.is_null() {
						paint(tabs, dc, state.hover.get());
						gdi::ReleaseDC(tabs, dc);
					}
				// 画面外への描画では呼び出し元が指定した DC にも閉じる印を含める。
				} else if msg == wm::WM_PRINTCLIENT {
					paint(tabs, word as _, state.hover.get());
				}
				return result;
			}
			wm::WM_MOUSEMOVE => {
				// × の強調をタブ領域から出たときに解除できるよう、離脱通知を登録します。
				if !state.tracking.get() {
					let mut track = kb::TRACKMOUSEEVENT {
						cbSize: size_of::<kb::TRACKMOUSEEVENT>() as u32,
						dwFlags: kb::TME_LEAVE,
						hwndTrack: tabs,
						dwHoverTime: 0,
					};
					state.tracking.set(kb::TrackMouseEvent(&mut track) != 0);
				}
				set_hover(tabs, &state, target(tabs, param, Button::Left));
			}
			cc::WM_MOUSELEAVE => {
				state.tracking.set(false);
				set_hover(tabs, &state, None);
			}
			wm::WM_LBUTTONDOWN
			| wm::WM_LBUTTONDBLCLK
			| wm::WM_MBUTTONDOWN
			| wm::WM_MBUTTONDBLCLK => {
				let button = match msg {
					wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK => Button::Left,
					_ => Button::Middle,
				};
				// 閉じる対象に当たった場合は標準タブへ押下を渡さず、選択を維持します。
				if let Some(index) = target(tabs, param, button) {
					state.pressed.set(Some((index, button)));
					kb::SetCapture(tabs);
					// 捕捉できなければ外側での解放を追えないので、閉じる操作を中止します。
					if kb::GetCapture() != tabs {
						state.pressed.set(None);
					}
					return 0;
				}
			}
			wm::WM_LBUTTONUP | wm::WM_MBUTTONUP => {
				// 左ボタンと中ボタンで異なる有効範囲を解放時にも適用する。
				let button = if msg == wm::WM_LBUTTONUP {
					Button::Left
				} else {
					Button::Middle
				};
				// 同じボタンで解放したときだけ候補を取り出し、別のタブで離した場合は取り消します。
				if let Some((index, pressed)) = state.pressed.get()
					&& pressed == button
				{
					let release = target(tabs, param, button);
					cancel_press(tabs, &state);
					// 押下したタブから外へ移動して離した場合は閉じない。
					if release == Some(index) {
						wm::PostMessageW(
							wm::GetParent(tabs),
							frame::COMMAND,
							CLOSE_TAB,
							index as isize,
						);
					}
					return 0;
				}
			}
			wm::WM_CAPTURECHANGED => state.pressed.set(None),
			wm::WM_CANCELMODE
			| wm::WM_SIZE
			| wm::WM_HSCROLL
			| cc::TCM_DELETEITEM
			| cc::TCM_DELETEALLITEMS
			| cc::TCM_INSERTITEMW
			| cc::TCM_INSERTITEMA => {
				// 項目位置が変わる場合は、押下時の番号を別の項目に使い回さないようにします。
				cancel_press(tabs, &state);
				set_hover(tabs, &state, None);
			}
			wm::WM_NCDESTROY => {
				Shell::RemoveWindowSubclass(tabs, Some(procedure), id);
				drop(Rc::from_raw(pointer));
			}
			_ => {}
		}
		Shell::DefSubclassProc(tabs, msg, word, param)
	}
}

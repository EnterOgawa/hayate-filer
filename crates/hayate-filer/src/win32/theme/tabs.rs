//------------------------------------------------------------------------------
/*!
 * - ファイル: tabs.rs
 * - 概要: 標準タブの項目と配置を取得し、ダークモードでタブ列を描画します。
 * - バージョン: 01.00.01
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

use std::ptr::{null, null_mut};
use windows_sys::{
	Win32::{
		Foundation::{HWND, RECT, SIZE},
		Graphics::Gdi as gdi,
		UI::{Controls as cc, Input::KeyboardAndMouse::GetFocus, WindowsAndMessaging as wm},
	},
	core::w,
};

use super::{BASE, PANEL, SELECT, TEXT};

// 長いファイル名で & を二重化した場合や末尾の余白も含む、UTF-16 単位の受取容量
const LABEL_CAPACITY: usize = 1024;

//------------------------------------------------------------------------------
/**
 * UI スレッドのタブ列を描画します。
 *
 * # Arguments
 * - `hwnd`: 描画メッセージを受けた標準タブです。
 * - `dc`: 印刷時に呼び出し元から借用する DC です。画面描画時は null です。
 *
 * # Returns
 * 描画したときに true を返します。非表示や DC を取得できない場合は false を返します。
 *
 * # Notes
 * 同期描画中だけハンドルを使用し、タブの状態は変更しません。DC の設定を復元して戻ります。
 */
//------------------------------------------------------------------------------
pub(super) fn paint(hwnd: HWND, dc: gdi::HDC) -> bool {
	let mut client = RECT::default();
	// SAFETY: サブクラスの所有スレッドで有効なタブと描画 DC を借り、出力先は呼び出し中保持する。
	unsafe {
		// 非表示のタブや有効な範囲を取得できない画面は標準処理に委ねる。
		if wm::IsWindowVisible(hwnd) == 0 || wm::GetClientRect(hwnd, &mut client) == 0 {
			return false;
		}
		// 印刷時は借用した DC を変更前の状態に戻して返す。
		if !dc.is_null() {
			return draw(hwnd, dc, client);
		}
		let mut details = gdi::PAINTSTRUCT::default();
		let dc = gdi::BeginPaint(hwnd, &mut details);
		// 描画 DC が得られなかった場合は標準処理に戻す。
		if dc.is_null() {
			return false;
		}
		let drawn = draw(hwnd, dc, client);
		gdi::EndPaint(hwnd, &details);
		drawn
	}
}

//------------------------------------------------------------------------------
/**
 * 有効範囲にあるタブを登録順に描画し、フォント、クリップ範囲、色を復元します。
 *
 * # Arguments
 * - `hwnd`: タブ項目の問い合わせ先です。
 * - `dc`: 描画中だけ借用する DC です。
 * - `client`: タブのクライアント領域です。
 *
 * # Returns
 * 描画したときは true、DC の設定を保存できず描画を始めなかったときは false を返します。
 *
 * # Safety
 * UI スレッドで呼び出し、借用するハンドルと画像リストが描画の終了まで有効であること。
 */
//------------------------------------------------------------------------------
unsafe fn draw(hwnd: HWND, dc: gdi::HDC, client: RECT) -> bool {
	// SAFETY: 同一スレッドのタブを同期照会し、描画に使う借用 DC と画像リストは関数外に保存しない。
	unsafe {
		let saved = gdi::SaveDC(dc);
		// 復元できない DC への描画を避ける。
		if saved == 0 {
			return false;
		}
		gdi::IntersectClipRect(dc, client.left, client.top, client.right, client.bottom);
		let scroller = wm::FindWindowExW(hwnd, null_mut(), w!("msctls_updown32"), null());
		let mut scroller_rect = RECT::default();
		// タブ列のスクロールボタンには子ウィンドウ自身の描画を残す。
		if !scroller.is_null()
			&& wm::IsWindowVisible(scroller) != 0
			&& wm::GetWindowRect(scroller, &mut scroller_rect) != 0
		{
			gdi::MapWindowPoints(null_mut(), hwnd, (&raw mut scroller_rect).cast(), 2);
			gdi::ExcludeClipRect(
				dc,
				scroller_rect.left,
				scroller_rect.top,
				scroller_rect.right,
				scroller_rect.bottom,
			);
		}
		fill(dc, &client, BASE);
		gdi::SetBkMode(dc, gdi::TRANSPARENT as i32);
		gdi::SetTextColor(dc, TEXT);
		let font = wm::SendMessageW(hwnd, wm::WM_GETFONT, 0, 0);
		// 標準タブに登録された共通の UI フォントを選ぶ。
		if font != 0 {
			gdi::SelectObject(dc, font as _);
		}
		let images = wm::SendMessageW(hwnd, cc::TCM_GETIMAGELIST, 0, 0);
		let mut icon = SIZE::default();
		// 画像リストの登録がない場合は文字欄を左から描く。
		if images != 0 && cc::ImageList_GetIconSize(images, &mut icon.cx, &mut icon.cy) == 0 {
			icon = SIZE::default();
		}
		let selected = wm::SendMessageW(hwnd, cc::TCM_GETCURSEL, 0, 0);
		let count = wm::SendMessageW(hwnd, cc::TCM_GETITEMCOUNT, 0, 0);
		// キーボード操作中に OS が表示を求めた場合だけフォーカス枠を重ねる。
		let focused = if GetFocus() == hwnd
			&& wm::SendMessageW(hwnd, wm::WM_QUERYUISTATE, 0, 0) & wm::UISF_HIDEFOCUS as isize == 0
		{
			wm::SendMessageW(hwnd, cc::TCM_GETCURFOCUS, 0, 0)
		} else {
			-1
		};
		// クライアント領域と描画範囲に重なるタブだけ見出しと画像を取得する。
		for index in 0..count {
			let mut rect = RECT::default();
			// 非表示か取得に失敗した項目の矩形を使わない。
			if wm::SendMessageW(
				hwnd,
				cc::TCM_GETITEMRECT,
				index as usize,
				&raw mut rect as isize,
			) == 0
				|| gdi::RectVisible(dc, &rect) == 0
			{
				continue;
			}
			// 項目の右端を一画素空け、隣接するタブとの境界にする。
			rect.right -= 1;
			// 現在のタブを周囲のタブから区別する
			let background = if index == selected { SELECT } else { PANEL };
			fill(dc, &rect, background);
			content(hwnd, dc, index as usize, rect, images, icon);
			// フォーカス対象には選択色に加えて、キーボード操作の目印を描く。
			if index == focused && rect.right - rect.left > 4 && rect.bottom - rect.top > 4 {
				gdi::InflateRect(&mut rect, -2, -2);
				gdi::DrawFocusRect(dc, &rect);
			}
		}
		gdi::RestoreDC(dc, saved);
		true
	}
}

//------------------------------------------------------------------------------
/**
 * 描画範囲を指定色で塗りつぶします。DC の背景色は呼び出し元がまとめて復元します。
 *
 * # Safety
 * `dc` は現在のスレッドで有効な描画 DC です。`rect` は同じ DC の座標の描画範囲です。
 */
//------------------------------------------------------------------------------
unsafe fn fill(dc: gdi::HDC, rect: &RECT, color: u32) {
	// SAFETY: 同期呼び出し中は矩形が有効で、文字列と文字幅の配列は使わない。
	unsafe {
		gdi::SetBkColor(dc, color);
		gdi::ExtTextOutW(dc, 0, 0, gdi::ETO_OPAQUE, rect, null(), 0, null());
	}
}

//------------------------------------------------------------------------------
/**
 * タブに登録済みのラベルと画像を描きます。取得失敗時は塗りつぶされた背景を残します。
 *
 * # Arguments
 * - `hwnd`: タブ項目の問い合わせ先です。
 * - `dc`: 文字色とフォントを設定済みの描画 DC です。
 * - `index`: 対象タブの位置です。
 * - `rect`: 対象タブの描画範囲です。
 * - `images`: タブに登録された画像リストを借用します。未登録は 0 です。
 * - `icon`: 画像寸法です。幅 0 の場合は画像を描きません。
 *
 * # Safety
 * タブと DC は同一 UI スレッドで有効で、描画中の `images` を解放しないこと。
 */
//------------------------------------------------------------------------------
unsafe fn content(
	hwnd: HWND,
	dc: gdi::HDC,
	index: usize,
	rect: RECT,
	images: cc::HIMAGELIST,
	icon: SIZE,
) {
	let mut label = [0u16; LABEL_CAPACITY];
	let mut item = cc::TCITEMW {
		mask: cc::TCIF_TEXT | cc::TCIF_IMAGE,
		pszText: label.as_mut_ptr(),
		cchTextMax: LABEL_CAPACITY as i32,
		..Default::default()
	};
	// SAFETY: 項目と文字配列は同期照会中有効。返された終端付きの文字列はタブの状態を変えずに描画する。
	unsafe {
		// 項目を取得できない場合は文字と画像を描かない。
		if wm::SendMessageW(hwnd, cc::TCM_GETITEMW, index, &raw mut item as isize) == 0 {
			return;
		}
		let inset = (rect.bottom - rect.top).max(0) / 4;
		let mut area = RECT {
			left: rect.left + inset,
			right: rect.right - inset,
			..rect
		};
		let has_image = item.iImage >= 0 && icon.cx > 0 && area.right - area.left >= icon.cx;
		let icon_left = area.left;
		// 有効な画像を描ける幅がある場合だけ文字の開始位置を進める。
		if has_image {
			area.left += icon.cx + inset / 2;
		}
		// 照会で内部文字列に差し替えられた場合も、通知中だけ使う。二重の & は一字として描く。
		if !item.pszText.is_null() && area.right > area.left {
			gdi::DrawTextW(
				dc,
				item.pszText,
				-1,
				&mut area,
				gdi::DT_SINGLELINE | gdi::DT_VCENTER | gdi::DT_END_ELLIPSIS,
			);
		}
		// 標準タブに登録されたフォルダまたはロック画像を文字の左に重ねる。
		if has_image {
			let y = rect.top + (rect.bottom - rect.top - icon.cy) / 2;
			cc::ImageList_Draw(images, item.iImage, dc, icon_left, y, cc::ILD_TRANSPARENT);
		}
	}
}

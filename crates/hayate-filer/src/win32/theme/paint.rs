//------------------------------------------------------------------------------
/*!
 * - ファイル: paint.rs
 * - 概要: 暗色のボタンと一覧の見出しを標準通知から描きます。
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

use super::{BASE, MUTED, PANEL, SELECT, TEXT, class};
use windows_sys::Win32::{
	Foundation::{HWND, RECT},
	Graphics::Gdi as gdi,
	UI::{Controls as cc, WindowsAndMessaging as wm},
};

/// ボタンや見出しに使う背景色です。
const FACE: u32 = 0x433b36;
/// マウス位置の背景色です。
const HOT: u32 = 0x584c42;

//------------------------------------------------------------------------------
/** 呼出元が借用する描画先を共有ブラシで塗り、元の色を復元します。 */
//------------------------------------------------------------------------------
pub(super) fn fill(dc: gdi::HDC, r: &RECT, color: u32) {
	// SAFETY: 有効な描画先と OS 所有のブラシをこの呼出し中だけ使います。
	unsafe {
		let old = gdi::SetDCBrushColor(dc, color);
		gdi::FillRect(dc, r, gdi::GetStockObject(gdi::DC_BRUSH));
		gdi::SetDCBrushColor(dc, old);
	}
}

//------------------------------------------------------------------------------
/** 標準フォントでラベルを描き、描画先の設定を復元します。 */
//------------------------------------------------------------------------------
fn label(h: HWND, dc: gdi::HDC, mut r: RECT, text: &[u16], align: u32, color: u32) {
	// 空のスライスは描画 API が参照可能な先頭要素を持たない。
	if text.is_empty() {
		return;
	}
	// SAFETY: 元の部品のフォントを同期描画中だけ選択し、前の設定を戻します。
	unsafe {
		let saved = gdi::SaveDC(dc);
		// 描画状態を戻せない場合は文字装飾を省く
		if saved == 0 {
			return;
		}
		let font = wm::SendMessageW(h, wm::WM_GETFONT, 0, 0);
		// 部品が使用中のフォントを描画にも使う
		if font != 0 {
			gdi::SelectObject(dc, font as _);
		}
		gdi::SetBkMode(dc, gdi::TRANSPARENT as i32);
		gdi::SetTextColor(dc, color);
		gdi::DrawTextW(
			dc,
			text.as_ptr(),
			text.len() as i32,
			&mut r,
			align | gdi::DT_SINGLELINE | gdi::DT_VCENTER | gdi::DT_END_ELLIPSIS,
		);
		gdi::RestoreDC(dc, saved);
	}
}

//------------------------------------------------------------------------------
/** 設定枠の見出しと外周だけを描き、内側に配置された別のコントロールを保持します。 */
//------------------------------------------------------------------------------
pub(super) fn group(h: HWND, output: gdi::HDC) -> bool {
	let mut rect = RECT::default();
	let mut text = [0u16; 256];
	let mut ps = gdi::PAINTSTRUCT::default();
	// SAFETY: 画面自身の同期描画で取得した DC だけを終了し、借用した出力先は呼出側へ戻します。
	unsafe {
		// 範囲が確定しない場合は標準の枠描画に戻す
		if wm::GetClientRect(h, &mut rect) == 0 {
			return false;
		}
		let n = wm::GetWindowTextW(h, text.as_mut_ptr(), text.len() as i32);
		// 外部から描画先が指定されなければ更新領域を取得する
		let dc = if output.is_null() {
			gdi::BeginPaint(h, &mut ps)
		} else {
			output
		};
		// 有効な描画先がなければ呼び出し元に任せる
		if dc.is_null() {
			return false;
		}
		let saved = gdi::SaveDC(dc);
		// 状態を退避できた場合だけ描画設定を一時変更する
		if saved != 0 {
			let font = wm::SendMessageW(h, wm::WM_GETFONT, 0, 0);
			// 見出しにコントロールの指定書体を使う
			if font != 0 {
				gdi::SelectObject(dc, font as _);
			}
			let mut size = windows_sys::Win32::Foundation::SIZE::default();
			gdi::GetTextExtentPoint32W(dc, text.as_ptr(), n, &mut size);
			rect.top = size.cy / 2;
			gdi::SetDCBrushColor(dc, HOT);
			gdi::FrameRect(dc, &rect, gdi::GetStockObject(gdi::DC_BRUSH));
			rect = RECT {
				left: 6,
				top: 0,
				right: 14 + size.cx,
				bottom: size.cy,
			};
			fill(dc, &rect, PANEL);
			label(h, dc, rect, &text[..n as usize], gdi::DT_CENTER, TEXT);
			gdi::RestoreDC(dc, saved);
		}
		// 自分で開始した描画だけを完了する
		if output.is_null() {
			gdi::EndPaint(h, &ps);
		}
		saved != 0
	}
}

//------------------------------------------------------------------------------
/** 押下状態とアイコンを標準ボタンから取得し、操作や通知はボタン自身に任せます。 */
//------------------------------------------------------------------------------
fn button(h: HWND, d: &cc::NMCUSTOMDRAW) -> Option<isize> {
	let mut r = d.rc;
	let mut text = [0u16; 512];
	// SAFETY: 同一スレッドで通知元のボタンと借用中のアイコンを同期描画します。
	unsafe {
		let style = wm::GetWindowLongW(h, wm::GWL_STYLE);
		let kind = style & wm::BS_TYPEMASK;
		let checkbox =
			style & wm::BS_PUSHLIKE == 0 && matches!(kind, wm::BS_AUTOCHECKBOX | wm::BS_CHECKBOX);
		// 標準の特殊ボタンを一律に塗り替えない
		if !checkbox && kind > wm::BS_DEFPUSHBUTTON && style & wm::BS_PUSHLIKE == 0 {
			return None;
		}
		let checked = wm::SendMessageW(h, wm::BM_GETCHECK, 0, 0) != 0;
		// チェック欄では印とラベルを分けて描く
		if checkbox {
			fill(d.hdc, &r, PANEL);
			let count = wm::GetWindowTextW(h, text.as_mut_ptr(), text.len() as i32) as usize;
			let top = (r.bottom + r.top - 14) / 2;
			let mut mark = RECT {
				left: r.left + 1,
				top,
				right: r.left + 15,
				bottom: top + 14,
			};
			fill(d.hdc, &mark, MUTED);
			gdi::InflateRect(&mut mark, -1, -1);
			// 選択時は背景から印を浮き立たせる
			fill(d.hdc, &mark, if checked { SELECT } else { BASE });
			// 選択済みの枠にチェックを描く
			if checked {
				label(h, d.hdc, mark, &[0x2713], gdi::DT_CENTER, TEXT);
			}
			r.left += 20;
			label(
				h,
				d.hdc,
				r,
				&text[..count],
				gdi::DT_LEFT,
				// 操作できないラベルには抑えた文字色を使う
				if d.uItemState & cc::CDIS_DISABLED != 0 {
					MUTED
				} else {
					TEXT
				},
			);
			// キーボードの移動先を枠で示す
			if d.uItemState & cc::CDIS_FOCUS != 0 {
				gdi::DrawFocusRect(d.hdc, &r);
			}
			return Some(cc::CDRF_SKIPDEFAULT as isize);
		}
		// 押下中と切替中のボタンを同じ色で示す
		let bg = if checked || d.uItemState & cc::CDIS_SELECTED != 0 {
			SELECT
		// ポインター位置を押下状態と区別する
		} else if d.uItemState & cc::CDIS_HOT != 0 {
			HOT
		} else {
			FACE
		};
		fill(d.hdc, &r, PANEL);
		gdi::InflateRect(&mut r, -1, -1);
		fill(d.hdc, &r, bg);
		// アイコン専用ボタンでは説明用の文字列を描かない
		let count = if style & wm::BS_ICON != 0 {
			0
		} else {
			wm::GetWindowTextW(h, text.as_mut_ptr(), text.len() as i32) as usize
		};
		let icon = wm::SendMessageW(h, wm::BM_GETIMAGE, wm::IMAGE_ICON as usize, 0) as wm::HICON;
		// 図柄を取得できたときだけ描画位置を確保する
		if !icon.is_null() {
			// 文字を伴わない図柄は中央に配置する
			let x = if count == 0 {
				(r.left + r.right - 16) / 2
			} else {
				r.left + 3
			};
			wm::DrawIconEx(
				d.hdc,
				x,
				(r.top + r.bottom - 16) / 2,
				icon,
				16,
				16,
				0,
				std::ptr::null_mut(),
				wm::DI_NORMAL,
			);
			r.left = x + 16;
		}
		// ラベルを持つボタンだけ文字領域を描画する
		if count > 0 {
			label(
				h,
				d.hdc,
				r,
				&text[..count],
				gdi::DT_CENTER,
				// 無効な操作は文字の明度を下げる
				if d.uItemState & cc::CDIS_DISABLED != 0 {
					MUTED
				} else {
					TEXT
				},
			);
		}
		// フォーカスを持つ操作だけ枠を重ねる
		if d.uItemState & cc::CDIS_FOCUS != 0 {
			gdi::DrawFocusRect(d.hdc, &d.rc);
		}
	}
	Some(cc::CDRF_SKIPDEFAULT as isize)
}

//------------------------------------------------------------------------------
/** 見出しの位置・幅・整列・ソート方向を読み取り、ドラッグ中も現在の幅に収めます。 */
//------------------------------------------------------------------------------
fn header(h: HWND, d: &cc::NMCUSTOMDRAW) -> Option<isize> {
	// 見出しの描画前に余白の背景を統一する
	if d.dwDrawStage == cc::CDDS_PREPAINT {
		fill(d.hdc, &d.rc, PANEL);
		return Some((cc::CDRF_NOTIFYITEMDRAW | cc::CDRF_NOTIFYPOSTPAINT) as isize);
	}
	// 文字の描画後に列の境界を補う
	if d.dwDrawStage == cc::CDDS_POSTPAINT {
		let mut edge = RECT::default();
		let mut area = RECT::default();
		// SAFETY: 末尾列の右側だけを塗ります。座標はいずれも見出し内です。
		unsafe {
			wm::GetClientRect(h, &mut area);
			let count = wm::SendMessageW(h, cc::HDM_GETITEMCOUNT, 0, 0);
			// 現在の列順に沿って区切り位置を調べる
			for i in 0..count {
				// 有効な列の右端だけに境界線を引く
				if wm::SendMessageW(h, cc::HDM_GETITEMRECT, i as usize, &raw mut edge as isize) != 0
				{
					area.left = area.left.max(edge.right);
				}
			}
		}
		// 最終列より右に余白がある場合だけ塗り直す
		if area.left < area.right {
			fill(d.hdc, &area, FACE);
		}
		return Some(0);
	}
	// 列ごとの描画段階以外は既定処理に任せる
	if d.dwDrawStage != cc::CDDS_ITEMPREPAINT {
		return None;
	}
	let mut buf = [0u16; 256];
	let mut item = cc::HDITEMW {
		mask: cc::HDI_TEXT | cc::HDI_FORMAT,
		pszText: buf.as_mut_ptr(),
		cchTextMax: buf.len() as i32,
		..Default::default()
	};
	// SAFETY: 同期通知中の有効な見出しから指定列をローカル配列へ複製します。
	if unsafe { wm::SendMessageW(h, cc::HDM_GETITEMW, d.dwItemSpec, &raw mut item as isize) } == 0 {
		return None;
	}
	let mut r = d.rc;
	fill(d.hdc, &r, BASE);
	r.right -= 1;
	r.bottom -= 1;
	fill(
		d.hdc,
		&r,
		// ポインター直下の列を識別できるようにする
		if d.uItemState & cc::CDIS_HOT != 0 {
			HOT
		} else {
			FACE
		},
	);
	r.left += 5;
	r.right -= 5;
	let align = match item.fmt as u32 & 3 {
		1 => gdi::DT_RIGHT,
		2 => gdi::DT_CENTER,
		_ => gdi::DT_LEFT,
	};
	let mut text =
		String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]);
	// 昇順の列に上向きの印を添える
	if item.fmt & cc::HDF_SORTUP != 0 {
		text.push_str(" ▲");
	}
	// 降順では下向きの印に切り替える
	if item.fmt & cc::HDF_SORTDOWN != 0 {
		text.push_str(" ▼");
	}
	label(
		h,
		d.hdc,
		r,
		&text.encode_utf16().collect::<Vec<_>>(),
		align | gdi::DT_NOPREFIX,
		TEXT,
	);
	Some(cc::CDRF_SKIPDEFAULT as isize)
}

//------------------------------------------------------------------------------
/** 同期描画通知のうち標準の見出しとボタンだけを引き受けます。 */
//------------------------------------------------------------------------------
pub(super) fn draw(d: &cc::NMCUSTOMDRAW, list: bool) -> Option<isize> {
	let h = d.hdr.hwndFrom;
	// 一覧内のヘッダー通知を列描画に渡す
	if list && class(h) == "SysHeader32" {
		return header(h, d);
	}
	// ボタンの標準描画が始まる前に外観を決める
	if d.dwDrawStage == cc::CDDS_PREPAINT && class(h) == "Button" {
		return button(h, d);
	}
	None
}

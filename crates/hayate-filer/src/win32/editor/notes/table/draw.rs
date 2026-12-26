//------------------------------------------------------------------------------
/*!
 * - ファイル: draw.rs
 * - 概要: 本文と表編集画面で共通のセル描画
 * - バージョン: 01.00.00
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
use crate::win32::theme;
use windows_sys::Win32::{Foundation::RECT, Graphics::Gdi as g};

impl Table {
	//------------------------------------------------------------------------------
	/** UI スレッドの描画先に可視セルだけを描き、クリップと色を元に戻します */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn draw(
		&self,
		dc: g::HDC,
		geo: &Geometry,
		(x, y): (i32, i32),
		(dy, dx): (i32, i32),
		clip: RECT,
	) {
		let dark = theme::dark();
		let base = if dark { theme::BASE } else { 0xffffff };
		let edge = if self.border {
			if dark { 0x969696 } else { 0x777777 }
		} else {
			base
		};
		// SAFETY: 呼び出し側が保持する DC とローカルの矩形・文字列だけを同期描画中に借用します
		unsafe {
			let saved = g::SaveDC(dc);
			if saved == 0 {
				return;
			}
			g::IntersectClipRect(dc, clip.left, clip.top, clip.right, clip.bottom);
			g::SetBkMode(dc, g::TRANSPARENT as i32);
			let fill = |r: &RECT, color| {
				g::SetBkColor(dc, color);
				g::ExtTextOutW(
					dc,
					0,
					0,
					g::ETO_OPAQUE,
					r,
					std::ptr::null(),
					0,
					std::ptr::null(),
				);
			};
			for (i, ys) in geo.y.windows(2).enumerate() {
				let top = y + ys[0];
				let bottom = y + ys[1];
				if bottom <= clip.top {
					continue;
				}
				if top >= clip.bottom {
					break;
				}
				for (j, xs) in geo.x.windows(2).enumerate() {
					let left = x + xs[0];
					let right = x + xs[1];
					if right <= clip.left || left >= clip.right {
						continue;
					}
					let c = &self.cells[i * self.widths.len() + j];
					let bg = c.color.map_or(base, |v| v.swap_bytes() >> 8);
					let light =
						(bg & 255) * 299 + ((bg >> 8) & 255) * 587 + (bg >> 16) * 114 > 135000;
					fill(
						&RECT {
							left,
							top,
							right,
							bottom,
						},
						edge,
					);
					let r = RECT {
						left: left + 1,
						top: top + 1,
						right: right - 1,
						bottom: bottom - 1,
					};
					fill(&r, bg);
					g::SetTextColor(dc, if light { 0x151515 } else { 0xffffff });
					let w = right - left - 10;
					let mut yy = top + 5;
					wrap(&c.text, w / dx.max(1), |s| {
						if yy + dy > clip.top && yy < clip.bottom {
							let buf: Vec<_> = s.replace('\t', "    ").encode_utf16().collect();
							g::ExtTextOutW(
								dc,
								left + 5,
								yy,
								g::ETO_CLIPPED,
								&r,
								buf.as_ptr(),
								buf.len() as u32,
								std::ptr::null(),
							);
						}
						yy += dy;
					});
					for a in &c.images {
						if let Some(p) = &a.preview {
							p.draw(dc, 0, left + 5, yy, dy, w);
							yy += p.extent(w, dy).1 + 4
						} else {
							let b = wide("[画像]");
							g::ExtTextOutW(
								dc,
								left + 5,
								yy,
								g::ETO_CLIPPED,
								&r,
								b.as_ptr(),
								4,
								std::ptr::null(),
							);
							yy += dy + 4;
						}
					}
				}
			}
			g::RestoreDC(dc, saved);
		}
	}
}

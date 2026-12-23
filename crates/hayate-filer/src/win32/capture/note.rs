//------------------------------------------------------------------------------
/*!
 * - ファイル: note.rs
 * - 概要: 取得画像に日本語を含む文字を描画します。
 * - バージョン: 01.05.01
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

use super::super::{frame, wide};
use super::Shot;
use std::{io, ptr::null_mut};
use windows_sys::Win32::{Foundation::RECT, Graphics::Gdi as gdi};

// 測定時と出力時で改行とアンパサンドの扱いを統一する。
const FLAGS: u32 = gdi::DT_NOPREFIX | gdi::DT_WORDBREAK;

/// 文字の描画だけに使う DC と所有するフォント、ビットマップです。
struct Surface {
	/// 画像編集画面と独立したメモリー DC です。
	dc: gdi::HDC,
	/// 固定の画素数で作った注釈用フォントです。
	font: gdi::HFONT,
	/// 描画した文字を画像に転写するための DIB です。
	bitmap: gdi::HBITMAP,
	/// 測定と描画に使う終端付きの文字列です。
	string: Vec<u16>,
	/// 改行と折り返しを含む、余白追加前の測定結果です。
	rect: RECT,
}

impl Drop for Surface {
	//------------------------------------------------------------------------------
	/** DC への選択を解除してから、作成済みの所有オブジェクトを破棄します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: このスレッドが作った DC と GDI オブジェクトだけを一度解放する。
		unsafe {
			// DC を先に破棄し、フォントと DIB の選択を解除する。
			if !self.dc.is_null() {
				gdi::DeleteDC(self.dc);
			}
			// 測定だけで抜けた場合は DIB を取得していない。
			if !self.bitmap.is_null() {
				gdi::DeleteObject(self.bitmap);
			}
			gdi::DeleteObject(self.font);
		}
	}
}

//------------------------------------------------------------------------------
/** 起点から通常書体の value を指定色とポイント数で描き、画像内の描画矩形を返します。GDI 失敗時は元画像を保ちます。 */
//------------------------------------------------------------------------------
pub(super) fn draw(
	shot: &mut Shot,
	(x, y): (i32, i32),
	value: &str,
	color: [u8; 4],
	points: u8,
) -> io::Result<RECT> {
	draw_wrapped(shot, (x, y), value, color, points, None, false)
}

//------------------------------------------------------------------------------
/**
 * 本文 value を指定のポイント数と太字設定で、確定描画と同じく wrap 画素で折り返して測ります。
 * 外周一画素を含む幅と高さを返し、GDI 失敗時は呼び出し元の状態を保ちます。
 */
//------------------------------------------------------------------------------
pub(super) fn measure(value: &str, points: u8, wrap: i32, bold: bool) -> io::Result<(i32, i32)> {
	let r = Surface::measure(value, points, wrap, bold)?.rect;
	Ok((r.right + 2, r.bottom + 2))
}

//------------------------------------------------------------------------------
/**
 * 画像上の起点から文字 value を指定色、ポイント数、太字設定で描き、描画矩形を返します。
 * wrap の画素幅で折り返し、省略時は画像の右端まで使います。起点が不正か GDI が失敗した場合は画像を保ちます。
 */
//------------------------------------------------------------------------------
pub(super) fn draw_wrapped(
	shot: &mut Shot,
	(x, y): (i32, i32),
	value: &str,
	color: [u8; 4],
	points: u8,
	wrap: Option<i32>,
	bold: bool,
) -> io::Result<RECT> {
	// 通常の文字注釈の起点は必ず取得画像内にある。
	if !(0..shot.width).contains(&x) || !(0..shot.height).contains(&y) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let surface = Surface::measure(
		value,
		points,
		wrap.unwrap_or(shot.width - x).min(shot.width - x),
		bold,
	)?;
	surface.paint(shot, (x, y), color, true)
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで本文 value を wrap 画素で折り返し、分割できない単語には幅の上限まで使います。
 * color、background、points、bold は文字色、背景色、ポイント数、太字設定です。原寸の幅と高さの上限に収めた
 * 本文画像を返します。空の本文、不正な寸法、測定・描画の失敗時は作業画像を残しません。
 */
//------------------------------------------------------------------------------
pub(super) fn wrapped_label(
	value: &str,
	color: [u8; 4],
	background: [u8; 4],
	points: u8,
	(width, height): (i32, i32),
	wrap: i32,
	bold: bool,
) -> io::Result<Shot> {
	// 画像を用意できない寸法は測定前に退ける。
	if width <= 0 || height <= 0 || wrap <= 0 || value.trim().is_empty() {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	// DT_CALCRECT が長い一語のために広げた幅は、折り返し幅で切り落とさない。
	let surface = Surface::measure(value, points, wrap.min(width), bold)?;
	let width = (surface.rect.right + 2).min(width);
	let height = (surface.rect.bottom + 2).min(height);
	let mut text = Shot {
		width,
		height,
		pixels: background.repeat(width as usize * height as usize),
	};
	surface.paint(&mut text, (0, 0), color, false)?;
	Ok(text)
}

impl Surface {
	//------------------------------------------------------------------------------
	/** points と bold、最大幅 width で value を測り、フォントと DC を所有する描画面を返します。失敗時は両方を同じスレッドで解放します。 */
	//------------------------------------------------------------------------------
	fn measure(value: &str, points: u8, width: i32, bold: bool) -> io::Result<Self> {
		let string = wide(value);
		let (font, _) = frame::make_font_weight(points, bold)?;
		// SAFETY: DC とフォントは Surface が所有し、終端付きの文字列は同期使用だけに限る。
		unsafe {
			let mut surface = Self {
				dc: gdi::CreateCompatibleDC(null_mut()),
				font,
				bitmap: null_mut(),
				string,
				rect: RECT {
					right: (width - 2).max(1),
					..Default::default()
				},
			};
			let dc = surface.dc;
			// フォントを選択できなければ標準書体の寸法で処理を続けない。
			if dc.is_null() || gdi::SelectObject(dc, font).is_null() {
				return Err(io::Error::last_os_error());
			}
			frame::check(gdi::DrawTextW(
				dc,
				surface.string.as_ptr(),
				-1,
				&mut surface.rect,
				FLAGS | gdi::DT_CALCRECT,
			))?;
			Ok(surface)
		}
	}

	//------------------------------------------------------------------------------
	/** 測定済みの本文を画像内の指定座標へ描きます。縁の有無を選び、描画が完了したときだけ画素を転記します。 */
	//------------------------------------------------------------------------------
	fn paint(
		mut self,
		shot: &mut Shot,
		(x, y): (i32, i32),
		color: [u8; 4],
		outlined: bool,
	) -> io::Result<RECT> {
		let dc = self.dc;
		let rect = self.rect;
		let [b, g, r, _] = color;
		let ink = u32::from_le_bytes([r, g, b, 0]);
		// 通常の文字注釈には指定色の明るさに合わせた縁取りを使う。
		let outline = if u16::from(r) + u16::from(g) * 2 + u16::from(b) > 740 {
			0x303030
		} else {
			0xffffff
		};
		// SAFETY: 測定時と同じ DC とフォントを所有したまま、描画完了まで DIB と文字列を保持する。
		unsafe {
			let width = (rect.right + 2).min(shot.width - x);
			let height = (rect.bottom + 2).min(shot.height - y);
			let info = gdi::BITMAPINFO {
				bmiHeader: gdi::BITMAPINFOHEADER {
					biSize: size_of::<gdi::BITMAPINFOHEADER>() as u32,
					biWidth: width,
					biHeight: -height,
					biPlanes: 1,
					biBitCount: 32,
					..Default::default()
				},
				..Default::default()
			};
			let mut bits = null_mut();
			self.bitmap =
				gdi::CreateDIBSection(dc, &info, gdi::DIB_RGB_COLORS, &mut bits, null_mut(), 0);
			// DIB の確保と選択を両方確認してから画素にアクセスする。
			if self.bitmap.is_null()
				|| bits.is_null()
				|| gdi::SelectObject(dc, self.bitmap).is_null()
			{
				return Err(io::Error::last_os_error());
			}
			// SAFETY: DIB の上から順に同じ寸法の部分画像を転記し、参照を残さずに描画を開始する。
			let count = width as usize * height as usize * 4;
			let rows = || {
				(y..y + height).map(|line| (line as usize * shot.width as usize + x as usize) * 4)
			};
			// 文字の描画範囲に当たる元画像の各行を描画面に転写する。
			for (start, row) in rows().zip(
				std::slice::from_raw_parts_mut(bits.cast::<u8>(), count)
					.chunks_exact_mut(width as usize * 4),
			) {
				row.copy_from_slice(&shot.pixels[start..start + row.len()]);
			}
			frame::check(gdi::SetBkMode(dc, gdi::TRANSPARENT as i32))?;
			// 吹き出しは塗りつぶした背景があるため、中央の文字だけを描く。
			let offsets = [(0, 1), (2, 1), (1, 0), (1, 2), (1, 1)];
			// 縁取りを省くときは中央に本文を描く一回だけを残す。
			let start = if outlined { 0 } else { 4 };
			// 縁取りが必要な場合は本文の先に上下左右を描く。
			for &(dx, dy) in &offsets[start..] {
				// 一番最後に置く本文だけ指定色を使う。
				let color = if dx == 1 && dy == 1 { ink } else { outline };
				// 色を設定できなければ前回の色で描画しない。
				if gdi::SetTextColor(dc, color) == gdi::CLR_INVALID {
					return Err(io::Error::last_os_error());
				}
				let mut area = RECT {
					left: dx,
					top: dy,
					right: rect.right + dx,
					bottom: rect.bottom + dy,
				};
				frame::check(gdi::DrawTextW(
					dc,
					self.string.as_ptr(),
					-1,
					&mut area,
					FLAGS,
				))?;
			}
			frame::check(gdi::GdiFlush())?;
			// SAFETY: 同期完了後の DIB を所有者の存続中だけ読み、未使用のアルファ値を不透明に戻す。
			for (start, row) in rows().zip(
				std::slice::from_raw_parts(bits.cast::<u8>(), count)
					.chunks_exact(width as usize * 4),
			) {
				let target = &mut shot.pixels[start..start + row.len()];
				target.copy_from_slice(row);
				// GDI が描いた文字の画素も不透明な BGRA に戻す。
				for pixel in target.as_chunks_mut::<4>().0 {
					pixel[3] = 255;
				}
			}
			Ok(RECT {
				left: x,
				top: y,
				right: x + width,
				bottom: y + height,
			})
		}
	}
}

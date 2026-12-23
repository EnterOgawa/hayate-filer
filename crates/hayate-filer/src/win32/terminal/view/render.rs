//------------------------------------------------------------------------------
/*!
 * - ファイル: render.rs
 * - 概要: 端末の文字と ANSI 色、選択範囲、カーソルを GDI で描画します。
 * - バージョン: 01.01.00
 * - 作成日: 2026/12/23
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

use super::View;
use std::{
	io,
	ptr::{null, null_mut},
};
use vt100::{Cell, Color, CursorStyle};
use windows_sys::{
	Win32::{
		Foundation::{HWND, RECT, SIZE},
		Graphics::Gdi as gdi,
		UI::{Controls as controls, HiDpi},
	},
	core::w,
};

/// UI スレッドが独占し、描画後に選択を解除する本文用の書体です。
struct Font(gdi::HFONT);

impl Drop for Font {
	//------------------------------------------------------------------------------
	/** このスレッドで作成したフォントだけを、すべての描画終了後に一度解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 有効な所有フォントだけが格納され、描画先の DC には残っていない。
		unsafe { gdi::DeleteObject(self.0) };
	}
}

impl Font {
	//------------------------------------------------------------------------------
	/** 文字高 pixels の等幅書体を指定の太さ weight と傾き italic で作り、失敗時は所有権を作りません。 */
	//------------------------------------------------------------------------------
	fn new(pixels: i32, weight: u32, italic: bool) -> io::Result<Self> {
		// SAFETY: 静的な終端付き書体名と GDI で定義されたウェイト値を渡す。
		let font = unsafe {
			gdi::CreateFontW(
				-pixels,
				0,
				0,
				0,
				weight as i32,
				u32::from(italic),
				0,
				0,
				u32::from(gdi::DEFAULT_CHARSET),
				0,
				0,
				0,
				u32::from(gdi::FIXED_PITCH | gdi::FF_MODERN),
				w!("MS Gothic"),
			)
		};
		// 作成できなかったフォントを選択・解放しない。
		if font.is_null() {
			return Err(io::Error::other("CreateFontW"));
		}
		Ok(Self(font))
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで半角 0 の幅と行高を実測し、計測不能時も一時 DC を返します。 */
	//------------------------------------------------------------------------------
	fn measure(&self) -> io::Result<SIZE> {
		let mut extent = SIZE::default();
		// SAFETY: 一時 DC を独占し、終端を除く UTF-16 一文字と出力領域は同期呼び出し中有効。
		let measured = unsafe {
			let dc = gdi::CreateCompatibleDC(null_mut());
			// 無効な DC ではフォントを差し替えない。
			if dc.is_null() {
				return Err(io::Error::other("CreateCompatibleDC"));
			}
			let old = gdi::SelectObject(dc, self.0);
			let ok = !old.is_null() && gdi::GetTextExtentPoint32W(dc, w!("0"), 1, &mut extent) != 0;
			// 途中失敗でも選択を解除してから所有 DC を破棄する。
			if !old.is_null() {
				gdi::SelectObject(dc, old);
			}
			gdi::DeleteDC(dc);
			ok
		};
		// 座標の除算と、上限付きの行列数からの画素換算を安全に行える寸法に限る。
		if !measured || !(1..=1024).contains(&extent.cx) || !(1..=1024).contains(&extent.cy) {
			return Err(io::Error::other("GetTextExtentPoint32W"));
		}
		Ok(extent)
	}
}

/// 等幅の文字と裏画面用のリソースです。生成から破棄まで一つの UI スレッドだけが扱います。
pub(super) struct Display {
	/// 通常、太字、斜体、太字斜体の順に所有します。
	fonts: [Font; 4],
	/// 文字幅と、上下の行間を含む行高（画素）です。
	pub(super) cell: SIZE,
	/// 現在のスレッドでバッファ描画を初期化した場合だけ終了処理を行います。
	buffered: bool,
}

impl Display {
	//------------------------------------------------------------------------------
	/** window の DPI で 12pt の本文書体を作ります。生成途中の失敗は取得済みの資源を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn new(window: HWND) -> io::Result<Self> {
		// SAFETY: 生成した端末を所有する UI スレッドで同期的に DPI の値だけを取得する。
		let dpi = unsafe { HiDpi::GetDpiForWindow(window) }.clamp(96, 768);
		let pixels = ((dpi * 12 + 36) / 72) as i32;
		let fonts = [
			Font::new(pixels, gdi::FW_NORMAL, false)?,
			Font::new(pixels, gdi::FW_BOLD, false)?,
			Font::new(pixels, gdi::FW_NORMAL, true)?,
			Font::new(pixels, gdi::FW_BOLD, true)?,
		];
		let mut cell = fonts[0].measure()?;
		cell.cy += 2;
		// SAFETY: 成功時だけ同じ UI スレッドの Drop で初期化を一回分解除する。
		let buffered = unsafe { controls::BufferedPaintInit() } >= 0;
		Ok(Self {
			fonts,
			cell,
			buffered,
		})
	}
}

impl Drop for Display {
	//------------------------------------------------------------------------------
	/** 所有する端末の描画がすべて終了した時点で裏画面の初期化を解除します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// 初期化に失敗した場合は他の利用者の初期化回数を減らさない。
		if self.buffered {
			// SAFETY: 初期化に成功した UI スレッドで一度だけ呼び、描画先はすべて解放済み。
			unsafe { controls::BufferedPaintUnInit() };
		}
	}
}

// Windows Terminal の Campbell を ANSI の色番号順に並べる。値は RGB で保持する。
// https://learn.microsoft.com/windows/terminal/customize-settings/color-schemes
const CAMPBELL: [u32; 16] = [
	0x0c0c0c, 0xc50f1f, 0x13a10e, 0xc19c00, 0x0037da, 0x881798, 0x3a96dd, 0xcccccc, 0x767676,
	0xe74856, 0x16c60c, 0xf9f1a5, 0x3b78ff, 0xb4009e, 0x61d6d6, 0xf2f2f2,
];

/// 操作部のテーマにかかわらず、端末本文では同じ配色を維持します。
struct Palette {
	/// 本文の基準色です。
	foreground: u32,
	/// 未使用セルと余白の色です。
	background: u32,
	/// 選択された本文の色です。
	selected_text: u32,
	/// 選択範囲の背景色です。
	selection: u32,
	/// ANSI 基本色と高輝度色です。
	ansi: &'static [u32; 16],
}

impl Palette {
	//------------------------------------------------------------------------------
	/** 端末本文と選択範囲に使う Campbell の配色を返します。 */
	//------------------------------------------------------------------------------
	fn current() -> Self {
		Self {
			foreground: 0xcccccc,
			background: 0x0c0c0c,
			selected_text: 0x0c0c0c,
			selection: 0xffffff,
			ansi: &CAMPBELL,
		}
	}

	//------------------------------------------------------------------------------
	/** VT の色指定から GDI の COLORREF を作り、指定なしでは default を返します。 */
	//------------------------------------------------------------------------------
	fn color(&self, color: Color, default: u32) -> u32 {
		// xterm の 256 色を基本 16 色、6 段階の RGB 立方体、24 段階の灰色に分ける。
		match color {
			Color::Default => default,
			Color::Rgb(red, green, blue) => u32::from_le_bytes([red, green, blue, 0]),
			Color::Idx(index @ 0..=15) => self.ansi[usize::from(index)].swap_bytes() >> 8,
			Color::Idx(index @ 16..=231) => {
				const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
				let value = usize::from(index - 16);
				u32::from_le_bytes([
					LEVELS[value / 36],
					LEVELS[value / 6 % 6],
					LEVELS[value % 6],
					0,
				])
			}
			Color::Idx(index) => u32::from(8 + (index - 232) * 10) * 0x010101,
		}
	}

	//------------------------------------------------------------------------------
	/** cell の明度、反転を適用し、選択中は端末の色指定に優先して選択色を使います。 */
	//------------------------------------------------------------------------------
	fn style(&self, cell: &Cell, selected: bool) -> Style {
		// 太字の基本色は高輝度にする。明示された拡張色と背景色は変更しない。
		let color = match cell.fgcolor() {
			Color::Idx(index @ 0..=7) if cell.bold() => Color::Idx(index + 8),
			color => color,
		};
		let mut foreground = self.color(color, self.foreground);
		let mut background = self.color(cell.bgcolor(), self.background);
		// 淡色はチャンネル間の繰り上がりを防いで背景との中間色にする。
		if cell.dim() {
			foreground = (foreground & background) + (((foreground ^ background) & 0xfefefe) >> 1);
		}
		// 選択時は反転済みのプロンプトでも他の選択と同じ配色にする。
		if selected {
			foreground = self.selected_text;
			background = self.selection;
		} else if cell.inverse() {
			std::mem::swap(&mut foreground, &mut background);
		}
		Style {
			foreground,
			background,
			font: usize::from(cell.bold()) + usize::from(cell.italic()) * 2,
			underline: cell.underline(),
		}
	}
}

/// 連続して一度に描けるセルの書式です。
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Style {
	/// 反転・選択まで反映した文字と下線の色です。
	foreground: u32,
	/// 行間にも適用する背景色です。
	background: u32,
	/// 太字と斜体の組み合わせを表す 0～3 の添字です。
	font: usize,
	/// 書体によらずセル下端に下線を引く指定です。
	underline: bool,
}

//------------------------------------------------------------------------------
/** 借用した dc の rect に背景色 color を描画します。ブラシを作成せず描画側で DC を復元します。 */
//------------------------------------------------------------------------------
fn fill(dc: gdi::HDC, rect: &RECT, color: u32) {
	// SAFETY: 描画中の DC と矩形を同期的に貸し、文字数 0 のため文字列を参照させない。
	unsafe {
		gdi::SetBkColor(dc, color);
		gdi::ExtTextOutW(dc, 0, 0, gdi::ETO_OPAQUE, rect, null(), 0, null());
	}
}

/// 同じ書式のセルをまとめる描画中だけの作業領域です。
#[derive(Default)]
struct Run {
	/// 行内の文字列を UTF-16 で並べます。
	text: Vec<u16>,
	/// UTF-16 の各要素に対応する送り幅（画素）です。
	advances: Vec<i32>,
	/// 連続区間の書式です。
	style: Style,
	/// 連続区間のクライアント座標です。
	rect: RECT,
}

impl Run {
	//------------------------------------------------------------------------------
	/** セルの文字を追加し、結合文字とサロゲートを含む場合もセルの幅 width を一度だけ進めます。 */
	//------------------------------------------------------------------------------
	fn push(&mut self, cell: &Cell, width: i32) {
		// 空セルも一文字分の背景と下線を持てるよう空白で位置を保つ。
		if cell.has_contents() {
			self.text.extend(cell.contents().encode_utf16());
		} else {
			self.text.push(u16::from(b' '));
		}
		self.advances.resize(self.text.len() - 1, 0);
		self.advances.push(width);
		self.rect.right += width;
	}

	//------------------------------------------------------------------------------
	/** 指定された dc へ同じ書式の区間を流し込み、次の区間で領域を再利用します。 */
	//------------------------------------------------------------------------------
	fn flush(&mut self, dc: gdi::HDC, display: &Display) {
		// 行頭と、実体のない行では GDI へ空の文字列を渡さない。
		if self.text.is_empty() {
			return;
		}
		let rect = self.rect;
		let style = self.style;
		// SAFETY: 書体は描画中有効で、文字数は GDI の 8192 単位以内。文字列と送り幅は同数用意する。
		unsafe {
			gdi::SelectObject(dc, display.fonts[style.font].0);
			gdi::SetTextColor(dc, style.foreground);
			gdi::SetBkColor(dc, style.background);
			gdi::ExtTextOutW(
				dc,
				rect.left,
				rect.top + 1,
				gdi::ETO_CLIPPED | gdi::ETO_OPAQUE,
				&rect,
				self.text.as_ptr(),
				self.text.len() as u32,
				self.advances.as_ptr(),
			);
		}
		// 下線は末尾の空白や全角文字の後半まで同じ位置で引く。
		if style.underline {
			fill(
				dc,
				&RECT {
					top: rect.bottom - 1,
					..rect
				},
				style.foreground,
			);
		}
		self.text.clear();
		self.advances.clear();
		self.rect.left = rect.right;
	}
}

impl View {
	//------------------------------------------------------------------------------
	/** UI スレッドで window の WM_PAINT を処理し、裏画面を取得できなければ直接描画します。 */
	//------------------------------------------------------------------------------
	pub(in crate::win32::terminal) fn paint(&self, window: HWND, focused: bool) {
		let mut paint = gdi::PAINTSTRUCT::default();
		// SAFETY: WM_PAINT の処理中だけ一件の出力領域を貸し、対応する EndPaint で返却する。
		let target = unsafe { gdi::BeginPaint(window, &mut paint) };
		// 有効な描画先がない場合、DC やバッファの操作は行わない。
		if target.is_null() {
			return;
		}
		let mut buffer_dc = null_mut();
		// 同一スレッドで初期化済みの場合だけ、更新対象の矩形に裏画面を作る。
		let buffer = if self.display.buffered {
			// SAFETY: target の借用中だけ使う。初期化済みの矩形と DC 一つの出力領域を渡す。
			unsafe {
				controls::BeginBufferedPaint(
					target,
					&paint.rcPaint,
					controls::BPBF_COMPATIBLEBITMAP,
					null(),
					&mut buffer_dc,
				)
			}
		} else {
			0
		};
		// 裏画面の取得に失敗した場合も直接描画で現在の画面を保つ。
		let dc = if buffer == 0 { target } else { buffer_dc };
		// SAFETY: 描画先は EndBufferedPaint または EndPaint まで UI スレッドが独占する。
		let saved = unsafe { gdi::SaveDC(dc) };
		// 書体の選択を元に戻せる場合だけ書式を変更する。
		if saved != 0 {
			self.draw(dc, &paint.rcPaint, focused);
			// SAFETY: 同じ DC について保存した書式を、書体の所有者が生存する間に復元する。
			unsafe { gdi::RestoreDC(dc, saved) };
		}
		// 取得できた裏画面だけを返し、描画できなかった場合は内容を転送しない。
		if buffer != 0 {
			// SAFETY: 同じ UI スレッドの EndPaint よりも先に、裏画面を一度だけ返す。
			unsafe { controls::EndBufferedPaint(buffer, i32::from(saved != 0)) };
		}
		// SAFETY: BeginPaint に渡した構造体を保持し、借用した DC は以後参照しない。
		unsafe { gdi::EndPaint(window, &paint) };
	}

	//------------------------------------------------------------------------------
	/** 借用中の dc の更新範囲を配色に合わせて塗り、表示行とフォーカスのあるカーソルを描きます。 */
	//------------------------------------------------------------------------------
	fn draw(&self, dc: gdi::HDC, rect: &RECT, focused: bool) {
		let palette = Palette::current();
		fill(dc, rect, palette.background);
		let cell = self.display.cell;
		let screen = self.parser.screen();
		let (rows, cols) = screen.size();
		let selection = self.range();
		let mut run = Run::default();
		// 更新範囲と交差する行に限り、左から右へ同書式のセルをまとめる。
		for row in 0..rows.get() {
			let top = i32::from(row) * cell.cy;
			// 対象外の行は文字の変換と書式の計算を省く。
			if top >= rect.bottom || top + cell.cy <= rect.top {
				continue;
			}
			run.rect = RECT {
				left: 0,
				top,
				right: 0,
				bottom: top + cell.cy,
			};
			// 履歴の表示位置は解析器の cell 取得に反映され、入力位置を変更しない。
			for col in 0..cols.get() {
				// 行末の余白は既定背景を残す。
				let Some(value) = screen.cell(row, col) else {
					break;
				};
				// 全角セルの二列目は先頭セルと一緒に描く。
				if value.is_wide_continuation() {
					continue;
				}
				let selected = selection
					.as_ref()
					.is_some_and(|range| range.contains(&(row, col)));
				let style = palette.style(value, selected);
				// 1 セル分を追加しても ExtTextOutW の上限を超えないよう途中でも区切る。
				if style != run.style || run.text.len() >= 4096 {
					run.flush(dc, &self.display);
					run.style = style;
				}
				run.push(value, cell.cx * (1 + i32::from(value.is_wide())));
			}
			run.flush(dc, &self.display);
		}
		// 過去の出力、カーソル非表示中、非アクティブ時は入力位置の印を出さない。
		if !focused || screen.hide_cursor() || screen.scrollback() != 0 {
			return;
		}
		let point = self.cursor_point();
		let mut cursor = RECT {
			left: point.x,
			top: point.y,
			right: point.x + cell.cx,
			bottom: point.y + cell.cy,
		};
		// ウィンドウの再描画頻度によらず入力位置を保持し、端末が指定した形状を反映する。
		match screen.cursor_style() {
			CursorStyle::BlinkUnderline | CursorStyle::SteadyUnderline => {
				cursor.top = cursor.bottom - 2
			}
			CursorStyle::BlinkVerticalBar | CursorStyle::SteadyVerticalBar => {
				cursor.right = cursor.left + 2
			}
			CursorStyle::Default | CursorStyle::BlinkBlock | CursorStyle::SteadyBlock => {}
		}
		// 空の標準背景では白いカーソルを描く。文字や背景色があれば反転で読みやすさを保つ。
		let (row, col) = screen.cursor_position();
		if screen
			.cell(row, col)
			.is_some_and(|c| !c.has_contents() && c.bgcolor() == Color::Default && !c.inverse())
			&& selection.is_none()
		{
			fill(dc, &cursor, 0xffffff);
			return;
		}
		// SAFETY: 描画中の DC でセル内の有効な矩形だけを反転し、選択した色に依存させない。
		unsafe { gdi::InvertRect(dc, &cursor) };
	}
}

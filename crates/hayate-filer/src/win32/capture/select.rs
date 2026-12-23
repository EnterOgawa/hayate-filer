//------------------------------------------------------------------------------
/*!
 * - ファイル: select.rs
 * - 概要: 仮想画面を固定し、矩形またはウィンドウ・部品の画素を切り出します。
 * - バージョン: 01.01.01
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

use std::{
	io,
	ptr::{null, null_mut},
};

use windows_sys::{
	Win32::{
		Foundation::{ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
		Graphics::{Dwm, Gdi as gdi},
		System::LibraryLoader::GetModuleHandleW,
		UI::{HiDpi as dpi, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
	},
	core::w,
};

use super::Shot;
use crate::win32::{frame, theme, wide};

// 選択画像を既存の画像ビューアーと同じ画素数以内に抑える。
const MAX_PIXELS: usize = 67_108_864;
// ウィンドウの同期通知を選択ループ側の取消に変換する。
const CANCEL: u32 = wm::WM_APP + 1;
// 赤の二重線と明暗の縁を合わせた幅です。
const BORDER: i32 = 4;
// 照準を中心に左右と上下へ読み取る画素数です。転送元と表示枠を同じ寸法から計算します。
const LOUPE_RADIUS: Pixel = (15, 10);

/// 画面左上を原点とする物理画素の位置です。右端・下端の画素も指定できます。
type Pixel = (i32, i32);

/// キーで補正した照準とマウスの通知位置を分けて保持します。
struct Selection {
	/// 拡大表示の中心であり、選択時に使用する画素です。
	cursor: Pixel,
	/// 同じ位置でのボタン解放で照準を戻さないための直近の通知位置です。
	mouse: Pixel,
	/// クリック、ドラッグ、キー操作で確定した始点です。
	start: Option<Pixel>,
	/// 始点と同じ画素で離したときだけ、二度目のクリックを待ちます。
	first_press: bool,
}

impl Selection {
	//------------------------------------------------------------------------------
	/** 初期位置 cursor で、まだ始点を指定していない選択を作ります。 */
	//------------------------------------------------------------------------------
	fn new(cursor: Pixel) -> Self {
		Self {
			cursor,
			mouse: cursor,
			start: None,
			first_press: false,
		}
	}

	//------------------------------------------------------------------------------
	/** マウスが前回の通知位置から移ったときだけ照準を画面内の position へ合わせます。 */
	//------------------------------------------------------------------------------
	fn point(&mut self, position: Pixel) {
		// 矢印キーによる補正は同じ位置のマウス通知よりも優先する。
		if self.mouse != position {
			self.mouse = position;
			self.cursor = position;
		}
	}

	//------------------------------------------------------------------------------
	/** 矢印キー key で照準を 1 画素動かします。size は仮想画面の幅と高さです。 */
	//------------------------------------------------------------------------------
	fn nudge(&mut self, key: u16, size: Pixel) {
		// 画面端では始点も照準も動かさず、矢印以外は無視する。
		match key {
			kb::VK_LEFT => self.cursor.0 = (self.cursor.0 - 1).max(0),
			kb::VK_RIGHT => self.cursor.0 = (self.cursor.0 + 1).min(size.0 - 1),
			kb::VK_UP => self.cursor.1 = (self.cursor.1 - 1).max(0),
			kb::VK_DOWN => self.cursor.1 = (self.cursor.1 + 1).min(size.1 - 1),
			_ => {}
		}
	}

	//------------------------------------------------------------------------------
	/** 始点がなければ None、指定済みなら両端の画素を含む半開矩形を返します。 */
	//------------------------------------------------------------------------------
	fn region(&self) -> Option<RECT> {
		let (x, y) = self.start?;
		Some(RECT {
			left: x.min(self.cursor.0),
			top: y.min(self.cursor.1),
			right: x.max(self.cursor.0) + 1,
			bottom: y.max(self.cursor.1) + 1,
		})
	}

	//------------------------------------------------------------------------------
	/** 左ボタンの押下・解放または確認キーの通知を受け、終点を確定した場合だけ矩形を返します。 */
	//------------------------------------------------------------------------------
	fn confirm(&mut self, message: u32) -> Option<RECT> {
		// 初回の押下で始点を記録し、ドラッグと二点指定を同じ矩形計算で扱う。
		match message {
			wm::WM_LBUTTONDOWN => {
				self.first_press = self.start.is_none();
				self.start.get_or_insert(self.cursor);
				None
			}
			wm::WM_LBUTTONUP if self.first_press && self.start == Some(self.cursor) => {
				self.first_press = false;
				None
			}
			wm::WM_KEYDOWN if self.start.is_none() => {
				self.start = Some(self.cursor);
				None
			}
			_ => self.region(),
		}
	}
}

/// 取得した上から下へ並ぶ 32 ビット DIB と、それを選択した専用 DC を所有します。
struct Frozen {
	/// 選択スレッドだけで使うメモリー DC です。
	dc: gdi::HDC,
	/// DC の元の選択を復元した後に削除するビットマップです。
	bitmap: gdi::HBITMAP,
	/// DC に戻す借用オブジェクトです。
	previous: gdi::HGDIOBJ,
	/// ビットマップの存続中だけ有効な BGRA 画素の先頭です。
	bits: *mut u8,
	/// 検証済みの画素数を幅、高さの順に保持します。
	size: Pixel,
}

impl Drop for Frozen {
	//------------------------------------------------------------------------------
	/** 作成スレッドで元の選択を復元し、所有する DC とビットマップだけを破棄します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 取得済みのハンドルは本構造体が専有し、復元に失敗しても DC を先に破棄する。
		unsafe {
			gdi::SelectObject(self.dc, self.previous);
			gdi::DeleteDC(self.dc);
			gdi::DeleteObject(self.bitmap);
		}
	}
}

impl Frozen {
	//------------------------------------------------------------------------------
	/** size 画素の空の画像を確保します。寸法不正や生成失敗時は途中の資源を残しません。 */
	//------------------------------------------------------------------------------
	fn new(size: Pixel) -> io::Result<Self> {
		let (width, height) = size;
		// 行のバイト数と面積を検証し、以降のオフセットが確保範囲に収まるようにする。
		if width <= 0 || height <= 0 || width as usize > MAX_PIXELS / height as usize {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let info = gdi::BITMAPINFO {
			bmiHeader: gdi::BITMAPINFOHEADER {
				biSize: size_of::<gdi::BITMAPINFOHEADER>() as u32,
				biWidth: width,
				biHeight: -height,
				biPlanes: 1,
				biBitCount: 32,
				biCompression: gdi::BI_RGB,
				..Default::default()
			},
			..Default::default()
		};
		// SAFETY: 新規 DC は同じスレッドでのみ使用し、外部へ渡さない。
		let dc = unsafe { gdi::CreateCompatibleDC(null_mut()) };
		// DC がないときは無効な描画先を使わない。
		if dc.is_null() {
			return Err(io::Error::other("CreateCompatibleDC"));
		}
		let mut raw = null_mut();
		// SAFETY: 検証済みの寸法と書き込み可能なポインター出力先を渡す。
		let bitmap = unsafe {
			gdi::CreateDIBSection(dc, &info, gdi::DIB_RGB_COLORS, &mut raw, null_mut(), 0)
		};
		// 生成に失敗した場合は DC だけを返す。
		if bitmap.is_null() {
			let error = io::Error::last_os_error();
			// SAFETY: 直前に作成し、何も選択していない DC だけを破棄する。
			unsafe { gdi::DeleteDC(dc) };
			return Err(error);
		}
		// SAFETY: 作成済みのビットマップを一つの DC にだけ選択する。
		let previous = unsafe { gdi::SelectObject(dc, bitmap) };
		let image = Self {
			dc,
			bitmap,
			previous,
			bits: raw.cast(),
			size,
		};
		// 不完全な状態は外へ返さず、所有型の破棄で後始末する。
		if previous.is_null() || raw.is_null() {
			return Err(io::Error::other("SelectObject"));
		}
		// SAFETY: 32 ビット DIB は行パディングがなく、描画前に全バイトを初期化できる。
		unsafe {
			image
				.bits
				.write_bytes(0, width as usize * height as usize * 4)
		};
		Ok(image)
	}

	//------------------------------------------------------------------------------
	/** 仮想画面の原点 origin から一度だけ転送し、失敗時は画面 DC を返してエラーを伝えます。 */
	//------------------------------------------------------------------------------
	fn capture(&mut self, origin: Pixel) -> io::Result<()> {
		// SAFETY: 画面からの転送中だけデスクトップ DC を借り、同じスレッドで返す。
		let screen = unsafe { gdi::GetDC(null_mut()) };
		// 画面 DC が取得できなければ空の画像を返さない。
		if screen.is_null() {
			return Err(io::Error::other("GetDC"));
		}
		// SAFETY: 取得済みの DC と同じ寸法の DIB にのみ転送し、画素への Rust 参照は保持しない。
		let result = frame::check(unsafe {
			gdi::BitBlt(
				self.dc,
				0,
				0,
				self.size.0,
				self.size.1,
				screen,
				origin.0,
				origin.1,
				gdi::SRCCOPY | gdi::CAPTUREBLT,
			)
		});
		// SAFETY: GetDC と同じ対象を指定し、転送の成否に関わらず一度だけ返す。
		unsafe { gdi::ReleaseDC(null_mut(), screen) };
		result
	}

	//------------------------------------------------------------------------------
	/** 画面内の半開矩形 area を不透明な BGRA 順で返します。不正・確保失敗時は部分画像を返しません。 */
	//------------------------------------------------------------------------------
	fn crop(&self, area: RECT) -> io::Result<Shot> {
		// 通知や他プロセス由来の座標が画像の外を指していないことを確認する。
		if area.left < 0
			|| area.top < 0
			|| area.right > self.size.0
			|| area.bottom > self.size.1
			|| area.left >= area.right
			|| area.top >= area.bottom
		{
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let width = area.right - area.left;
		let height = area.bottom - area.top;
		let mut pixels = Vec::new();
		pixels
			.try_reserve_exact(width as usize * height as usize * 4)
			.map_err(io::Error::other)?;
		// SAFETY: DIB に対して発行済みの転送を同一スレッドで完了させてから読み取る。
		frame::check(unsafe { gdi::GdiFlush() })?;
		let stride = self.size.0 as usize * 4;
		// SAFETY: 初期化済みの DIB はこの間生存し、他スレッドや GDI による書き込みはない。
		let source =
			unsafe { std::slice::from_raw_parts(self.bits, stride * self.size.1 as usize) };
		// 入力の行間を飛ばし、選択した行だけを上から詰める。
		for y in area.top..area.bottom {
			let offset = y as usize * stride + area.left as usize * 4;
			pixels.extend_from_slice(&source[offset..offset + width as usize * 4]);
		}
		// BI_RGB の予約バイトに依存せず、出力の全画素を不透明にする。
		for alpha in pixels.iter_mut().skip(3).step_by(4) {
			*alpha = 255;
		}
		Ok(Shot {
			width,
			height,
			pixels,
		})
	}
}

//------------------------------------------------------------------------------
/** 二つの半開矩形を同じ座標系で重ね、画素を共有する範囲があれば返します。 */
//------------------------------------------------------------------------------
fn overlap(a: RECT, b: RECT) -> Option<RECT> {
	let area = RECT {
		left: a.left.max(b.left),
		top: a.top.max(b.top),
		right: a.right.min(b.right),
		bottom: a.bottom.min(b.bottom),
	};
	(area.left < area.right && area.top < area.bottom).then_some(area)
}

//------------------------------------------------------------------------------
/** 全画面でも枠が見えるよう表示位置だけを内側に寄せます。切り出し寸法は変更しません。 */
//------------------------------------------------------------------------------
fn frame_area(area: RECT, size: Pixel) -> RECT {
	let inner = RECT {
		left: BORDER,
		top: BORDER,
		right: size.0 - BORDER,
		bottom: size.1 - BORDER,
	};
	// 画面端の数画素だけを選んだ場合は反対側の枠を本来の位置に残す。
	overlap(area, inner).unwrap_or(area)
}

//------------------------------------------------------------------------------
/** デスクトップ座標の矩形を、仮想画面の左上 origin からの相対座標に変換します。 */
//------------------------------------------------------------------------------
fn relative(area: RECT, origin: Pixel) -> RECT {
	RECT {
		left: area.left - origin.0,
		top: area.top - origin.1,
		right: area.right - origin.0,
		bottom: area.bottom - origin.1,
	}
}

//------------------------------------------------------------------------------
/** 外枠のある通常窓の半開矩形 area から最外周だけを除きます。内側が空になる場合は元の範囲を保ちます。 */
//------------------------------------------------------------------------------
fn inside_frame(area: RECT) -> RECT {
	if area.right.saturating_sub(area.left) <= 2 || area.bottom.saturating_sub(area.top) <= 2 {
		return area;
	}
	RECT {
		left: area.left + 1,
		top: area.top + 1,
		right: area.right - 1,
		bottom: area.bottom - 1,
	}
}

//------------------------------------------------------------------------------
/** 最上位窓の選択範囲を取得します。非表示なら除外し、DWM で枠を確認できない場合は寸法を保ちます。 */
//------------------------------------------------------------------------------
fn visible_frame(window: HWND, info: &wm::WINDOWINFO) -> Option<RECT> {
	let mut cloaked = 0u32;
	let mut area = RECT::default();
	// SAFETY: 可視性と影を除く外枠の出力領域は指定型のサイズを持ち、同期取得中だけ有効。
	unsafe {
		// 他の仮想デスクトップでのみ表示される窓を候補から外す。
		if Dwm::DwmGetWindowAttribute(
			window,
			Dwm::DWMWA_CLOAKED as u32,
			(&raw mut cloaked).cast(),
			size_of::<u32>() as u32,
		) >= 0
			&& cloaked != 0
		{
			return None;
		}
		// コンポジションを使わない表示環境でも通常の矩形で選択できるようにする。
		if Dwm::DwmGetWindowAttribute(
			window,
			Dwm::DWMWA_EXTENDED_FRAME_BOUNDS as u32,
			(&raw mut area).cast(),
			size_of::<RECT>() as u32,
		) < 0
			|| area.right <= area.left
			|| area.bottom <= area.top
		{
			return Some(info.rcWindow);
		}
		// 画面端で切り詰める前に補正し、最大化時や枠なしの窓では内容を削らない。
		let mut border = 0u32;
		if info.dwStyle & wm::WS_MAXIMIZE == 0
			&& info.dwStyle & wm::WS_CAPTION == wm::WS_CAPTION
			&& Dwm::DwmGetWindowAttribute(
				window,
				Dwm::DWMWA_VISIBLE_FRAME_BORDER_THICKNESS as u32,
				(&raw mut border).cast(),
				size_of::<u32>() as u32,
			) >= 0
			&& border > 0
		{
			return Some(inside_frame(area));
		}
	}
	Some(area)
}

//------------------------------------------------------------------------------
/**
 * 選択画面の生成前に parent 直下の窓を前面から順に調べ、部品を親より先に候補へ追加します。
 * clip は親の見える範囲、origin は仮想画面の原点です。どちらも物理画素のデスクトップ座標です。
 * 他プロセスが列挙中に閉じた窓は飛ばし、残りの探索数 remaining と階層数 depth で循環を防ぎます。
 */
//------------------------------------------------------------------------------
fn objects(
	parent: HWND,
	clip: RECT,
	origin: Pixel,
	depth: u8,
	remaining: &mut usize,
	items: &mut Vec<RECT>,
) {
	// 入れ子が深過ぎる場合も確認できた親は選択できるようにする。
	if depth == 0 {
		return;
	}
	// SAFETY: NULL は最上位を表す。取得した他プロセスのハンドルは参照も保存もせず照会にだけ使う。
	let mut next = unsafe { wm::GetTopWindow(parent) };
	// 最前面の兄弟から末尾へたどり、重なった位置では先頭の候補を優先する。
	while !next.is_null() && *remaining != 0 {
		*remaining -= 1;
		let window = next;
		let mut info = wm::WINDOWINFO {
			cbSize: size_of::<wm::WINDOWINFO>() as u32,
			..Default::default()
		};
		// SAFETY: 借用した HWND と初期化済みの出力領域だけを使い、取得失敗時は情報を参照しない。
		unsafe {
			next = wm::GetWindow(window, wm::GW_HWNDNEXT);
			// 非表示の親以下や最小化されたウィンドウは画面画像に含まれない。
			if wm::GetWindowInfo(window, &mut info) == 0
				|| info.dwStyle & wm::WS_VISIBLE == 0
				|| info.dwStyle & wm::WS_MINIMIZE != 0
			{
				continue;
			}
		}
		// DWM の枠補正は最上位だけに適用し、子の座標はそのまま使う。
		let bounds = if parent.is_null() {
			visible_frame(window, &info)
		} else {
			Some(info.rcWindow)
		};
		// 親の外やディスプレイの外にはみ出す部分は取り込まない。
		let Some(area) = bounds.and_then(|bounds| overlap(bounds, clip)) else {
			continue;
		};
		// 子は親のクライアント領域内でさらに絞り込む。
		if let Some(client) = overlap(area, info.rcClient) {
			objects(window, client, origin, depth - 1, remaining, items);
		}
		items.push(relative(area, origin));
	}
}

//------------------------------------------------------------------------------
/** 仮想画面座標 cursor を含む候補から、最前面の最も内側の部品を返します。空き領域は None です。 */
//------------------------------------------------------------------------------
fn hit(items: &[RECT], cursor: Pixel) -> Option<RECT> {
	items
		.iter()
		.copied()
		.find(|r| (r.left..r.right).contains(&cursor.0) && (r.top..r.bottom).contains(&cursor.1))
}

/// 選択中だけ有効な画面と共通書体を生成元の UI スレッドで所有します。
struct Overlay {
	/// 外部へ状態ポインターを渡さない枠なしウィンドウです。
	window: HWND,
	/// 描画ごとに一時的に選択する MS UI Gothic です。
	font: gdi::HFONT,
	/// 書体に合わせた一行の高さです。
	line: i32,
}

impl Drop for Overlay {
	//------------------------------------------------------------------------------
	/** UI スレッドで入力の捕捉と画面を破棄し、描画先から外したフォントを返します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 作成スレッドが所有する資源だけを一度返す。選択状態はウィンドウへ貸していない。
		unsafe {
			// 別の窓が取得した入力の捕捉を解除しない。
			if kb::GetCapture() == self.window {
				kb::ReleaseCapture();
			}
			wm::DestroyWindow(self.window);
			gdi::DeleteObject(self.font);
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 再入し得る同期の中止通知だけを専用ループへ転送し、選択状態への借用を持ちません。
 *
 * # Safety
 *
 * Windows が選択画面のスレッドで送った有効なウィンドウと通知引数を渡します。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn procedure(
	window: HWND,
	message: u32,
	word: WPARAM,
	param: LPARAM,
) -> LRESULT {
	// SAFETY: コールバックの引数をそのまま転送し、Rust の状態へアクセスしない。
	unsafe {
		// 画面変更やフォーカス喪失後の誤った座標で確定しない。
		match message {
			wm::WM_CLOSE
			| wm::WM_CANCELMODE
			| wm::WM_DISPLAYCHANGE
			| wm::WM_CAPTURECHANGED
			| wm::WM_KILLFOCUS => {
				// キューが一杯でもトップモストの画面を残さない。
				if wm::PostMessageW(window, CANCEL, 0, 0) == 0 {
					wm::PostQuitMessage(1);
				}
				0
			}
			wm::WM_SETCURSOR => {
				// キーで補正した照準だけを描画し、実カーソル位置は変更しない。
				wm::SetCursor(null_mut());
				1
			}
			wm::WM_ERASEBKGND => 1,
			_ => wm::DefWindowProcW(window, message, word, param),
		}
	}
}

impl Overlay {
	//------------------------------------------------------------------------------
	/** 原点 origin と寸法 size に合わせて仮想画面を覆います。生成失敗時は所有資源を残しません。 */
	//------------------------------------------------------------------------------
	fn show(origin: Pixel, size: Pixel) -> io::Result<Self> {
		// SAFETY: 実行モジュールと静的なクラス名は登録後も有効で、解放は OS が担当する。
		let instance = unsafe { GetModuleHandleW(null()) };
		frame::check(i32::from(!instance.is_null()))?;
		let class = wm::WNDCLASSW {
			lpfnWndProc: Some(procedure),
			hInstance: instance,
			lpszClassName: w!("HayateFiler.CaptureSelect"),
			..Default::default()
		};
		// SAFETY: 静的なウィンドウ手続きとクラス名を登録し、二回目以降は同じ登録を使う。
		if unsafe { wm::RegisterClassW(&class) } == 0 {
			let error = io::Error::last_os_error();
			// 既存登録以外の失敗では表示しない。
			if error.raw_os_error() != Some(ERROR_CLASS_ALREADY_EXISTS as i32) {
				return Err(error);
			}
		}
		// SAFETY: タイトル文字列は生成中有効で、所有状態をコールバックへ渡さない。
		let window = unsafe {
			wm::CreateWindowExW(
				wm::WS_EX_TOPMOST | wm::WS_EX_TOOLWINDOW,
				class.lpszClassName,
				wide(crate::TITLE).as_ptr(),
				wm::WS_POPUP,
				origin.0,
				origin.1,
				size.0,
				size.1,
				null_mut(),
				null_mut(),
				instance,
				null(),
			)
		};
		frame::check(i32::from(!window.is_null()))?;
		// SAFETY: 作成直後のウィンドウを同一スレッドで照会する。
		let scale = unsafe { dpi::GetDpiForWindow(window) }.max(96);
		let points = (u32::from(crate::settings::DEFAULT_FONT) * scale + 48) / 96;
		// フォントが生成できなければ未表示のウィンドウだけを破棄する。
		let (font, px) = frame::make_font(points.min(255) as u8).inspect_err(|_| {
			// SAFETY: 本スレッドが所有し、まだ他の資源を借用していない窓を返す。
			unsafe { wm::DestroyWindow(window) };
		})?;
		let overlay = Self {
			window,
			font,
			line: px + 10,
		};
		theme::attach(window);
		// SAFETY: 自スレッドの画面へ入力を集め、他の UI 状態を借用しない。
		unsafe {
			wm::ShowWindow(window, wm::SW_SHOW);
			wm::SetForegroundWindow(window);
			kb::SetFocus(window);
			kb::SetCapture(window);
			wm::SetCursor(null_mut());
			frame::check(gdi::InvalidateRect(window, null(), 0))?;
		}
		Ok(overlay)
	}
}

//------------------------------------------------------------------------------
/** 照準 cursor があるモニターの表示範囲を仮想画面基準で返し、取得できなければ全体に戻します。 */
//------------------------------------------------------------------------------
fn monitor(cursor: Pixel, origin: Pixel, size: Pixel) -> RECT {
	let point = POINT {
		x: cursor.0 + origin.0,
		y: cursor.1 + origin.1,
	};
	let mut info = gdi::MONITORINFO {
		cbSize: size_of::<gdi::MONITORINFO>() as u32,
		..Default::default()
	};
	// SAFETY: 値だけの画面位置とサイズ設定済みの出力領域で照会し、モニターは OS から借りる。
	let found = unsafe {
		gdi::GetMonitorInfoW(
			gdi::MonitorFromPoint(point, gdi::MONITOR_DEFAULTTONEAREST),
			&mut info,
		)
	};
	// 画面情報が取れない場合も案内を仮想画面内に置く。
	if found == 0 {
		return RECT {
			right: size.0,
			bottom: size.1,
			..Default::default()
		};
	}
	relative(info.rcMonitor, origin)
}

//------------------------------------------------------------------------------
/** 借用中の DC に選択枠を描きます。任意の背景で輪郭を判別できるように二色を重ねます。 */
//------------------------------------------------------------------------------
fn outline(dc: gdi::HDC, mut area: RECT, accent: u32) {
	// SAFETY: 描画中の DC で共有ブラシを借り、元の DC とブラシは破棄しない。
	unsafe {
		let brush = gdi::GetStockObject(gdi::DC_BRUSH);
		// 画像の外側へ縁を広げ、小さい矩形でも中央の画素を隠さない。
		for color in [accent, accent, 0x00ff_ffff, 0] {
			gdi::InflateRect(&mut area, 1, 1);
			gdi::SetDCBrushColor(dc, color);
			gdi::FrameRect(dc, &area, brush);
		}
	}
}

//------------------------------------------------------------------------------
/** 照準中心 (x, y) の画素を空け、radius 画素の十字を借用 DC 上だけに反転描画します。 */
//------------------------------------------------------------------------------
fn crosshair(dc: gdi::HDC, (x, y): Pixel, radius: i32, gap: i32) {
	// SAFETY: 有効な描画先はクリップ済みで、外部の画素バッファにアクセスしない。
	unsafe {
		let length = radius - gap;
		gdi::PatBlt(dc, x - radius, y, length, 1, gdi::DSTINVERT);
		gdi::PatBlt(dc, x + gap + 1, y, length, 1, gdi::DSTINVERT);
		gdi::PatBlt(dc, x, y - radius, 1, length, gdi::DSTINVERT);
		gdi::PatBlt(dc, x, y + gap + 1, 1, length, gdi::DSTINVERT);
	}
}

/// 画面端でも照準中心を固定する拡大鏡の配置です。
#[derive(Clone, Copy)]
struct Loupe {
	/// 拡大する画素の中心です。
	cursor: Pixel,
	/// 元画像の 1 画素を表示する正方形の一辺です。中心が一意になる奇数を使います。
	zoom: i32,
	/// 拡大表示する領域です。寸法表示と枠は含めません。
	area: RECT,
	/// 寸法表示と枠を含む全域です。
	panel: RECT,
}

impl Loupe {
	//------------------------------------------------------------------------------
	/** モニター display の右下に文字高 line に応じた拡大鏡を置き、照準を避けて左へ退避できる倍率に収めます。 */
	//------------------------------------------------------------------------------
	fn new(display: RECT, cursor: Pixel, line: i32) -> Self {
		let columns = LOUPE_RADIUS.0 * 2 + 1;
		let rows = LOUPE_RADIUS.1 * 2 + 1;
		let margin = line / 2;
		// 標準の文字高 22 では 9 倍。狭い画面でも左右に退避できる奇数の倍率を選ぶ。
		let preferred = (line * 5 / 12) | 1;
		let fit = (((display.right - display.left) / 2 - 2 * margin) / columns)
			.min((display.bottom - display.top - 3 * line) / rows);
		let zoom = preferred.min((fit - 1) | 1).max(1);
		let width = columns * zoom;
		let height = rows * zoom;
		let mut x = display.right - width - margin;
		let y = display.bottom - height - line - margin;
		// 端の画素も拡大鏡に隠れず指定できるようにする。
		if cursor.0 >= x - margin && cursor.1 >= y - margin {
			x = display.left + margin;
		}
		let area = RECT {
			left: x,
			top: y,
			right: x + width,
			bottom: y + height,
		};
		let panel = RECT {
			left: x - 3,
			top: y - 3,
			right: x + width + 3,
			bottom: y + height + line + 3,
		};
		Self {
			cursor,
			zoom,
			area,
			panel,
		}
	}

	//------------------------------------------------------------------------------
	/** 借用 DC に image の照準周辺を整数倍で転送し、中央の画素を隠さず十字と枠を描きます。 */
	//------------------------------------------------------------------------------
	fn draw(self, dc: gdi::HDC, image: &Frozen, accent: u32) {
		let Self {
			cursor, zoom, area, ..
		} = self;
		let sample = RECT {
			left: cursor.0 - LOUPE_RADIUS.0,
			top: cursor.1 - LOUPE_RADIUS.1,
			right: cursor.0 + LOUPE_RADIUS.0 + 1,
			bottom: cursor.1 + LOUPE_RADIUS.1 + 1,
		};
		let bounds = RECT {
			right: image.size.0,
			bottom: image.size.1,
			..Default::default()
		};
		// 端の画素は中央からずらさず、画面外をパネル色の余白にする。
		if let Some(source) = overlap(sample, bounds) {
			let columns = source.right - source.left;
			let rows = source.bottom - source.top;
			// SAFETY: 元 DC は画像の範囲内だけを読み、別の描画先に整数倍で転送する。
			unsafe {
				gdi::SetStretchBltMode(dc, gdi::COLORONCOLOR);
				gdi::StretchBlt(
					dc,
					area.left + (source.left - sample.left) * zoom,
					area.top + (source.top - sample.top) * zoom,
					columns * zoom,
					rows * zoom,
					image.dc,
					source.left,
					source.top,
					columns,
					rows,
					gdi::SRCCOPY,
				);
			}
		}
		let center = ((area.left + area.right) / 2, (area.top + area.bottom) / 2);
		crosshair(dc, center, (area.bottom - area.top) / 2, zoom / 2);
		outline(
			dc,
			RECT {
				left: center.0 - zoom / 2,
				top: center.1 - zoom / 2,
				right: center.0 + zoom / 2 + 1,
				bottom: center.1 + zoom / 2 + 1,
			},
			accent,
		);
	}
}

/// 一回の描画に使用する仮想画面上の位置と案内です。
struct Guide<'a> {
	/// 物理画素での仮想画面の左上です。
	origin: Pixel,
	/// 選択対象を表示しているモニターの範囲です。
	display: RECT,
	/// キーの補正を反映した照準中心と拡大鏡の配置です。
	loupe: Loupe,
	/// 画面内で選択中の矩形です。
	area: Option<RECT>,
	/// 切り出す範囲とは別に、画面端で補正した枠の表示位置を保持します。
	frame: Option<RECT>,
	/// 親が選択開始時に確定した表示言語の操作案内です。
	hint: &'a [u16],
}

impl Overlay {
	//------------------------------------------------------------------------------
	/** 旧・新それぞれの案内と照準の周囲だけを再描画し、転送失敗時は選択操作を中止します。 */
	//------------------------------------------------------------------------------
	fn invalidate(&self, guide: &Guide<'_>) -> io::Result<()> {
		let (x, y) = guide.loupe.cursor;
		// SAFETY: 同じ UI スレッドで作成した窓と、同期呼び出し中のみ有効な矩形を渡す。
		let update =
			|area: RECT| frame::check(unsafe { gdi::InvalidateRect(self.window, &area, 0) });
		update(RECT {
			left: x - 22,
			top: y - 22,
			right: x + 23,
			bottom: y + 23,
		})?;
		update(guide.loupe.panel)?;
		update(RECT {
			bottom: guide.display.top + 2 * self.line,
			..guide.display
		})?;
		// 選択済みの内部を再転送せず、四辺の外側へ描いた枠だけを更新する。
		if let Some(RECT {
			left,
			top,
			right,
			bottom,
		}) = guide.frame
		{
			update(RECT {
				left: left - BORDER,
				top: top - BORDER,
				right: right + BORDER,
				bottom: top,
			})?;
			update(RECT {
				left: left - BORDER,
				top: bottom,
				right: right + BORDER,
				bottom: bottom + BORDER,
			})?;
			update(RECT {
				left: left - BORDER,
				top,
				right: left,
				bottom,
			})?;
			update(RECT {
				left: right,
				top,
				right: right + BORDER,
				bottom,
			})?;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 借用 DC に操作案内、右下の拡大鏡と寸法を重ねます。元画像 image の内容は変えません。 */
	//------------------------------------------------------------------------------
	fn draw(&self, dc: gdi::HDC, image: &Frozen, guide: &Guide<'_>) {
		let cursor = guide.loupe.cursor;
		let display = guide.display;
		// 選択枠と案内の配色だけをテーマに合わせる。
		let (panel, text, accent) = if theme::dark() {
			(theme::PANEL, theme::TEXT, 0x005858ff)
		} else {
			// SAFETY: OS の通常背景と文字の色を値で取得する。
			unsafe {
				(
					gdi::GetSysColor(gdi::COLOR_WINDOW),
					gdi::GetSysColor(gdi::COLOR_WINDOWTEXT),
					0x001414e8,
				)
			}
		};
		let margin = self.line / 2;
		let panel_area = guide.loupe.panel;
		let mut status = RECT {
			top: guide.loupe.area.bottom,
			bottom: guide.loupe.area.bottom + self.line,
			..guide.loupe.area
		};
		let mut hint = RECT::default();
		let flags = gdi::DT_SINGLELINE | gdi::DT_NOPREFIX | gdi::DT_CENTER | gdi::DT_VCENTER;
		// SAFETY: 有効な DC と終端付きの案内を一時的に使用し、共通書体は描画後に選択解除する。
		let previous = unsafe {
			let previous = gdi::SelectObject(dc, self.font);
			gdi::SetBkMode(dc, gdi::TRANSPARENT as i32);
			gdi::SetTextColor(dc, text);
			gdi::DrawTextW(
				dc,
				guide.hint.as_ptr(),
				-1,
				&mut hint,
				flags | gdi::DT_CALCRECT,
			);
			previous
		};
		let hint_width = (hint.right + self.line).min(display.right - display.left);
		hint.left = (display.left + display.right - hint_width) / 2;
		hint.right = hint.left + hint_width;
		hint.top = display.top + margin;
		hint.bottom = hint.top + self.line;
		// 案内の上で選択する場合もキー操作と拡大鏡は有効なままにする。
		let show_hint = hit(&[hint], cursor).is_none();
		let dimensions = guide.area.map_or_else(
			|| {
				format!(
					"X {}   Y {}",
					cursor.0 + guide.origin.0,
					cursor.1 + guide.origin.1
				)
			},
			|area| format!("{} × {} px", area.right - area.left, area.bottom - area.top),
		);
		// 確定対象を示す枠は拡大鏡と案内の下にだけ描く。
		if let Some(area) = guide.frame {
			outline(dc, area, accent);
		}
		crosshair(dc, cursor, 22, 0);
		// SAFETY: DC の共有ブラシを借り、書き込み可能な RECT と終端文字列は描画中だけ渡す。
		unsafe {
			let brush = gdi::GetStockObject(gdi::DC_BRUSH);
			gdi::SetDCBrushColor(dc, panel);
			gdi::FillRect(dc, &panel_area, brush);
			// 案内が隠れている間は静止画上の画素をそのまま残す。
			if show_hint {
				gdi::FillRect(dc, &hint, brush);
				gdi::DrawTextW(dc, guide.hint.as_ptr(), -1, &mut hint, flags);
				gdi::SetDCBrushColor(dc, text);
				gdi::FrameRect(dc, &hint, brush);
			}
			gdi::DrawTextW(dc, wide(&dimensions).as_ptr(), -1, &mut status, flags);
			gdi::SetDCBrushColor(dc, text);
			gdi::FrameRect(dc, &panel_area, brush);
			gdi::SelectObject(dc, previous);
		}
		guide.loupe.draw(dc, image, accent);
	}

	//------------------------------------------------------------------------------
	/** 更新領域を固定画像で復元してから照準を重ねます。転送に失敗しても描画 DC を返します。 */
	//------------------------------------------------------------------------------
	fn paint(&self, image: &Frozen, guide: &Guide<'_>) -> io::Result<()> {
		let mut paint = gdi::PAINTSTRUCT::default();
		// SAFETY: 有効なウィンドウの描画中だけ初期化済みの構造体を保持する。
		let dc = unsafe { gdi::BeginPaint(self.window, &mut paint) };
		// 描画先が得られないときは選択を確定せずエラーを返す。
		if dc.is_null() {
			return Err(io::Error::other("BeginPaint"));
		}
		// SAFETY: 既存の描画範囲へ固定画像を原寸で転送し、更新領域の外は DC のクリップに任せる。
		let result = frame::check(unsafe {
			gdi::BitBlt(
				dc,
				0,
				0,
				image.size.0,
				image.size.1,
				image.dc,
				0,
				0,
				gdi::SRCCOPY,
			)
		});
		// 転送失敗時に空の背景へ案内だけを描かない。
		if result.is_ok() {
			self.draw(dc, image, guide);
		}
		// SAFETY: 同じウィンドウと開始時の構造体で描画を一度だけ終える。
		unsafe { gdi::EndPaint(self.window, &paint) };
		result
	}
}

//------------------------------------------------------------------------------
/** マウス通知の符号付き座標を展開し、キー操作と同じ画素範囲に制限します。 */
//------------------------------------------------------------------------------
fn mouse_position(param: LPARAM, size: Pixel) -> Pixel {
	(
		i32::from(param as i16).clamp(0, size.0 - 1),
		i32::from((param >> 16) as i16).clamp(0, size.1 - 1),
	)
}

//------------------------------------------------------------------------------
/**
 * 自分の画面の通知だけで選択を進め、確定した矩形または取消を返します。
 * items がある場合は各窓の固定範囲を使い、取得失敗や中断時は選択画像を返しません。
 */
//------------------------------------------------------------------------------
fn choose(
	overlay: &Overlay,
	image: &Frozen,
	origin: Pixel,
	items: Option<&[RECT]>,
	hint: &[u16],
) -> io::Result<Option<RECT>> {
	let mut point = POINT::default();
	// SAFETY: 取得できたデスクトップ座標だけを同期的に参照する。
	let cursor = if unsafe { wm::GetCursorPos(&mut point) } != 0 {
		(
			(point.x - origin.0).clamp(0, image.size.0 - 1),
			(point.y - origin.1).clamp(0, image.size.1 - 1),
		)
	} else {
		(image.size.0 / 2, image.size.1 / 2)
	};
	let mut selection = Selection::new(cursor);
	let preview = |selection: &Selection| {
		let display = monitor(selection.cursor, origin, image.size);
		let area = items.map_or_else(|| selection.region(), |items| hit(items, selection.cursor));
		Guide {
			origin,
			display,
			loupe: Loupe::new(display, selection.cursor, overlay.line),
			area,
			frame: area.map(|area| frame_area(area, image.size)),
			hint,
		}
	};
	let mut guide = preview(&selection);
	let mut msg = wm::MSG::default();
	// 確定、取消、取得失敗または終了通知まで対象ウィンドウのメッセージを待つ。
	loop {
		// SAFETY: UI スレッドが所有する画面を指定し、初期化済み MSG 一件を貸す。
		match unsafe { wm::GetMessageW(&mut msg, overlay.window, 0, 0) } {
			-1 => return Err(io::Error::last_os_error()),
			0 => {
				// SAFETY: 終了コードを変更せず、外側のループへ再通知する。
				unsafe { wm::PostQuitMessage(msg.wParam as i32) };
				return Ok(None);
			}
			_ => {}
		}
		// 描画は選択状態を借用できるループ上で処理し、同期通知の再入から分離する。
		let confirm = match msg.message {
			CANCEL
			| wm::WM_CLOSE
			| wm::WM_RBUTTONDOWN
			| wm::WM_CANCELMODE
			| wm::WM_DISPLAYCHANGE => return Ok(None),
			wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN => match msg.wParam as u16 {
				kb::VK_ESCAPE => return Ok(None),
				kb::VK_F4 if msg.message == wm::WM_SYSKEYDOWN => return Ok(None),
				// 長押しで始点と終点が連続確定するのを防ぐ。
				kb::VK_RETURN | kb::VK_SPACE => msg.lParam & (1 << 30) == 0,
				key => {
					selection.nudge(key, image.size);
					false
				}
			},
			wm::WM_MOUSEMOVE | wm::WM_LBUTTONDOWN | wm::WM_LBUTTONUP => {
				selection.point(mouse_position(msg.lParam, image.size));
				msg.message != wm::WM_MOUSEMOVE
			}
			wm::WM_PAINT => {
				overlay.paint(image, &guide)?;
				continue;
			}
			_ => {
				// SAFETY: 対象画面に対する未処理の通知だけを標準手順へ渡す。
				unsafe { wm::DispatchMessageW(&msg) };
				continue;
			}
		};
		// マウスはボタン解放で確定し、同じキーを使ってもオブジェクトは一回で決める。
		if confirm {
			let area = match items {
				Some(_) if msg.message == wm::WM_LBUTTONDOWN => None,
				Some(items) => hit(items, selection.cursor),
				None => selection.confirm(msg.message),
			};
			// まだ始点だけのときと候補のないときは選択を続ける。
			if area.is_some() {
				return Ok(area);
			}
		}
		overlay.invalidate(&guide)?;
		guide = preview(&selection);
		overlay.invalidate(&guide)?;
	}
}

/// 選択スレッドの元の DPI 設定です。画面を閉じた後で元に戻します。
struct DpiScope(dpi::DPI_AWARENESS_CONTEXT);

impl Drop for DpiScope {
	//------------------------------------------------------------------------------
	/** 同じスレッドから取得した有効なコンテキストへ復元します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 実行中に同じスレッドで退避した値を一度だけ設定する。
		unsafe { dpi::SetThreadDpiAwarenessContext(self.0) };
	}
}

//------------------------------------------------------------------------------
/**
 * 選択専用の UI スレッドで一度だけ仮想画面を取得し、指定範囲を切り出します。
 *
 * # Arguments
 *
 * - `object`: 真なら表示中のウィンドウ・子部品、偽なら両端の画素を含む矩形を選びます。
 * - `hint`: 呼び出し中だけ借用する現在の表示言語の操作案内です。
 *
 * # Returns
 *
 * 確定時だけ上から下へ並ぶ不透明な BGRA 画像を返します。取消時は画像を残しません。
 *
 * # Errors
 *
 * 資源取得、入力、転送の失敗時は所有資源と画面を破棄してエラーを返します。
 */
//------------------------------------------------------------------------------
pub(super) fn run(object: bool, hint: &str) -> io::Result<Option<Shot>> {
	// SAFETY: 本スレッドだけを物理画素座標へ切り替え、親の画面や他スレッドには影響させない。
	let previous = unsafe {
		dpi::SetThreadDpiAwarenessContext(dpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
	};
	frame::check(i32::from(!previous.is_null()))?;
	let _dpi = DpiScope(previous);
	// SAFETY: 同じ DPI コンテキストで原点と寸法を取得し、選択終了まで固定する。
	let (origin, size) = unsafe {
		(
			(
				wm::GetSystemMetrics(wm::SM_XVIRTUALSCREEN),
				wm::GetSystemMetrics(wm::SM_YVIRTUALSCREEN),
			),
			(
				wm::GetSystemMetrics(wm::SM_CXVIRTUALSCREEN),
				wm::GetSystemMetrics(wm::SM_CYVIRTUALSCREEN),
			),
		)
	};
	let mut image = Frozen::new(size)?;
	image.capture(origin)?;
	let items = object.then(|| {
		let bounds = RECT {
			left: origin.0,
			top: origin.1,
			right: origin.0 + size.0,
			bottom: origin.1 + size.1,
		};
		let mut items = Vec::new();
		let mut remaining = 65_536;
		objects(null_mut(), bounds, origin, 64, &mut remaining, &mut items);
		items
	});
	let overlay = Overlay::show(origin, size)?;
	let area = choose(&overlay, &image, origin, items.as_deref(), &wide(hint))?;
	drop(overlay);
	area.map(|area| image.crop(area)).transpose()
}

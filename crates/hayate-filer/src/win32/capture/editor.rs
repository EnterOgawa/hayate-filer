//------------------------------------------------------------------------------
/*!
 * - ファイル: editor.rs
 * - 概要: 画面から取得した画像を原寸で編集し、コピーと画像保存へ渡します。
 * - バージョン: 01.23.00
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
	cell::{Cell, Ref, RefCell, RefMut},
	io, ptr,
	rc::Rc,
};

use windows_sys::{
	Win32::{
		Foundation::{HWND, RECT},
		Graphics::Gdi as gdi,
		System::SystemServices::{SS_CENTERIMAGE, SS_NOPREFIX, SS_NOTIFY},
		UI::{Controls as cc, Input::KeyboardAndMouse as kb, Shell, WindowsAndMessaging as wm},
	},
	core::w,
};

use super::Shot;
use crate::{
	language::Labels,
	win32::{
		Screen,
		frame::{self, check},
		keys, theme, viewer, wide,
	},
};

// 共通の閉じる通知は 2。ほかはキャプチャ画面内で使う子の番号。
const CLOSE: usize = 2;
const CANVAS: usize = 8400;
const STATUS: usize = 8401;
const UNDO: usize = 8405;
const COPY: usize = 8406;
const SAVE: usize = 8407;
const PDF: usize = 8501;
const THUMBNAILS: usize = 8502;
const DISCARD: usize = 8498;
const EDIT: usize = 8411;
const TABS: usize = 8412;
const CLOSE_ALL: usize = 8413;
const NEXT: usize = 8414;
const PREVIOUS: usize = 8415;
mod bubble;
mod glyph;
mod inline;
mod model;
mod pages;
mod resample;
mod shadow;
mod tab_close;
mod thumbnails;
mod toolbar;
mod viewport;
use viewport::Viewport;
mod palette;
mod render;
use model::Document;

const REDO: usize = 8426;
const WIDTH: usize = 8428;
const DELETE: usize = 8429;
const CHANGE_TEXT: usize = 8430;
const LEFT: usize = 8431;
const RIGHT: usize = 8432;
const UP: usize = 8433;
const DOWN: usize = 8434;
const NUMBER_FIELD: usize = 8473;
/// 文字と吹き出しの太字切替です。
const BOLD: usize = 8479;
/// 始点にも矢尻を描く切替です。
const DOUBLE_ARROW: usize = 8480;
/// 矢尻形状の選択です。
const ARROW_HEAD: usize = 8481;
/// 線幅の右に置く線種メニューです。
const STROKE: usize = 8483;
/// 画像の原寸で選択できる最大の線幅です。
const MAX_STROKE_WIDTH: i32 = 12;
const NUMBER_LABEL: usize = 8474;
const ADD_TIP: usize = 8476;
const REMOVE_TIP: usize = 8477;

const YELLOW: [u8; 4] = [0, 250, 255, 255];

/// 始点と終点で共用する矢尻の形状です。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ArrowHead {
	/// 二本の線です。
	Open,
	/// 内側を塗りつぶした三角形です。
	Filled,
	/// 内側を透過する三角形です。
	Outline,
}

impl ArrowHead {
	//------------------------------------------------------------------------------
	/** 表示言語に対応する矢尻名を返します。 */
	//------------------------------------------------------------------------------
	fn label(self, labels: &Labels) -> &'static str {
		match self {
			Self::Open => labels.capture_arrow_open,
			Self::Filled => labels.capture_arrow_filled,
			Self::Outline => labels.capture_arrow_outline,
		}
	}
}

/// 囲みの輪郭、直線、矢印の軸、ペンの線種です。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stroke {
	/// 途切れない線です。
	Solid,
	/// 長い線を等間隔に並べます。
	Dash,
	/// 点を等間隔に並べます。
	Dot,
	/// 長い線と点を交互に並べます。
	DashDot,
}

impl Stroke {
	//------------------------------------------------------------------------------
	/** 選択ボタンとメニューで共通の線種名を labels から取得します。 */
	//------------------------------------------------------------------------------
	fn label(self, labels: &Labels) -> &'static str {
		match self {
			Self::Solid => labels.capture_stroke_solid,
			Self::Dash => labels.capture_stroke_dash,
			Self::Dot => labels.capture_stroke_dot,
			Self::DashDot => labels.capture_stroke_dash_dot,
		}
	}
}

/// 注釈に保持する原寸の描画設定です。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Style {
	/// 図形とペンの線種です。
	stroke: Stroke,
	/// 矢尻を始点にも付けます。
	double_arrow: bool,
	/// 矢尻の描画方法です。
	head: ArrowHead,
	/// 文字と吹き出しの本文全体を太字にします。
	bold: bool,
	/// 青、緑、赤、不透明の順です。
	color: [u8; 4],
	/// 連番の数字の色です。
	text_color: [u8; 4],
	/// 連番の円内の背景色です。
	fill_color: [u8; 4],
	/// 道具別の幅です。文字は負値で任意のポイント数、連番は半径から10を引いた値も扱います。
	width: i32,
}

impl Default for Style {
	//------------------------------------------------------------------------------
	/** 初期設定は赤の3画素です。 */
	//------------------------------------------------------------------------------
	fn default() -> Self {
		Self {
			stroke: Stroke::Solid,
			double_arrow: false,
			head: ArrowHead::Open,
			bold: false,
			color: RED,
			text_color: RED,
			fill_color: [255; 4],
			width: 3,
		}
	}
}

//------------------------------------------------------------------------------
/** 標準の線幅と区別するため、文字固有のポイント指定だけを負の値で保持します。 */
//------------------------------------------------------------------------------
fn text_width(pt: u8) -> i32 {
	match pt {
		12 => 1,
		16 => 3,
		22 => 5,
		32 => 9,
		_ => -i32::from(pt.clamp(6, 128)),
	}
}

//------------------------------------------------------------------------------
/** 線幅の段階または文字専用の指定をポイント数に変換します。 */
//------------------------------------------------------------------------------
fn points(width: i32) -> u8 {
	match width {
		-128..=-6 => (-width) as u8,
		1 => 12,
		5 => 22,
		9 => 32,
		_ => 16,
	}
}

//------------------------------------------------------------------------------
/** 指定色と折り返し幅で注釈を描き、再選択に使う領域を返します。失敗時は元画像を保持します。 */
//------------------------------------------------------------------------------
fn draw_text(
	shot: &mut Shot,
	at: Point,
	value: &str,
	style: Style,
	wrap: Option<i32>,
) -> io::Result<RECT> {
	super::note::draw_wrapped(
		shot,
		at,
		value,
		style.color,
		points(style.width),
		wrap,
		style.bold,
	)
}

// 編集画像に書き込む不透明な赤の BGRA 値。表示配色の変更では変えない。
const RED: [u8; 4] = [44, 44, 235, 255];
// 小さな画像では回数、大きな画像では合計容量で古い履歴から解放する。
const MAX_UNDO: usize = 16;
const UNDO_BYTES: usize = 96 * 1024 * 1024;

/// 選択した道具です。値は標準ボタンの通知番号を兼ねます。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tool {
	/// 既存の注釈を指定して移動します。
	Select = 8420,
	/// 始点と終点を結びます。
	Line = 8421,
	/// 矩形に収まる楕円です。
	Ellipse = 8422,
	/// 指定領域を不透明な色で覆います。
	Fill = 8423,
	/// 手順を示す連番です。
	Number = 8424,
	/// 本文に複数の先端を付けられる注釈です。
	Bubble = 8475,
	/// 指定範囲の色を小区画ごとに平均します。
	Mosaic = 8425,
	/// 内側を残す枠です。
	Rectangle = 8402,
	/// 四隅を円弧で結んだ枠です。
	RoundedRectangle = 8482,
	/// 自由線です。
	Pen = 8403,
	/// 始点と終点の両方を含む切り抜きです。
	Crop = 8404,
	/// 片端または両端の矢印です。
	Arrow = 8408,
	/// 下の文字を残す半透明の矩形です。
	Highlight = 8409,
	/// 画像上の一点を左上とする文字です。
	Text = 8410,
}

impl Tool {
	//------------------------------------------------------------------------------
	/** 線幅と線種の両方を指定できる道具かどうかを返します。 */
	//------------------------------------------------------------------------------
	fn has_stroke(self) -> bool {
		matches!(
			self,
			Self::Rectangle
				| Self::RoundedRectangle
				| Self::Ellipse
				| Self::Line
				| Self::Arrow
				| Self::Pen
		)
	}
}

// ボタンの表示順。描画と切り抜きを出力操作の左にまとめる。
const TOOLS: [Tool; 14] = [
	Tool::Select,
	Tool::Rectangle,
	Tool::RoundedRectangle,
	Tool::Ellipse,
	Tool::Line,
	Tool::Arrow,
	Tool::Pen,
	Tool::Highlight,
	Tool::Text,
	Tool::Bubble,
	Tool::Number,
	Tool::Fill,
	Tool::Mosaic,
	Tool::Crop,
];

/// 画像の左上を原点とする画素位置です。
type Point = (i32, i32);

//------------------------------------------------------------------------------
/** 編集中だけ表示するボタンを配置順に列挙します。 */
//------------------------------------------------------------------------------
fn edit_buttons() -> impl Iterator<Item = usize> {
	TOOLS
		.map(|tool| tool as usize)
		.into_iter()
		.chain([DISCARD, UNDO, REDO, DELETE, WIDTH])
		.chain(palette::COLORS.map(|(id, _)| id))
}

//------------------------------------------------------------------------------
/** 両端の画素を含む範囲を、右端と下端を含まない矩形へ変換します。逆向きも受け付けます。 */
//------------------------------------------------------------------------------
fn bounds((x, y): Point, (u, v): Point) -> RECT {
	RECT {
		left: x.min(u),
		top: y.min(v),
		right: x.max(u) + 1,
		bottom: y.max(v) + 1,
	}
}

//------------------------------------------------------------------------------
/** 画像内に収まる矩形を原寸で切り抜きます。元画像を変更せず、行末の余白は含めません。 */
//------------------------------------------------------------------------------
fn crop(shot: &Shot, rect: RECT) -> Shot {
	let width = rect.right - rect.left;
	let height = rect.bottom - rect.top;
	// 切り抜きは検証済みの元画像以下のバイト数に収まる。
	let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
	// 上の行から順に、左右の選択外の画素を除いて連結する。
	for y in rect.top..rect.bottom {
		let start = (y as usize * shot.width as usize + rect.left as usize) * 4;
		pixels.extend_from_slice(&shot.pixels[start..start + width as usize * 4]);
	}
	Shot {
		width,
		height,
		pixels,
	}
}

//------------------------------------------------------------------------------
/** 有効な画像を表示枠の中央に原寸以下で収めます。極端に細長い場合も短辺に一画素を確保します。 */
//------------------------------------------------------------------------------
fn fit(image: &Shot, area: RECT) -> RECT {
	let scale = (f64::from(area.right) / f64::from(image.width))
		.min(f64::from(area.bottom) / f64::from(image.height))
		.min(1.0);
	let width = (f64::from(image.width) * scale).round().max(1.0) as i32;
	let height = (f64::from(image.height) * scale).round().max(1.0) as i32;
	let left = (area.right - width) / 2;
	let top = (area.bottom - height) / 2;
	RECT {
		left,
		top,
		right: left + width,
		bottom: top + height,
	}
}

//------------------------------------------------------------------------------
/** 原寸のハンドル位置を表示画素の中央に写します。画像外へ切れた角は画像の縁に寄せます。 */
//------------------------------------------------------------------------------
fn grip_positions(image: &Shot, view: RECT, mut grips: Vec<Point>) -> Vec<Point> {
	let axis = |v: i32, length: i32, start: i32, end: i32| {
		let span = i64::from((end - start).max(1));
		let pos = i64::from(v.clamp(0, length - 1));
		let length = i64::from(length);
		start
			// 拡大時は画素の中央、縮小時は両端が一致する位置に合わせる。
			+ if span >= length {
				((2 * pos + 1) * span / (2 * length)) as i32
			} else {
				((pos * (span - 1) + (length - 1) / 2) / (length - 1).max(1)) as i32
			}
	};
	// 各ハンドルの中心を表示中の画像に重ねられる座標に変換する。
	for (x, y) in &mut grips {
		*x = axis(*x, image.width, view.left, view.right);
		*y = axis(*y, image.height, view.top, view.bottom);
	}
	grips
}

/// 表示倍率によらず一辺9画素のハンドルにします。
const GRIP_RADIUS: i32 = 4;

//------------------------------------------------------------------------------
/** 画面上の押下位置と重なるハンドルのうち、最も近い中心の番号を返します。 */
//------------------------------------------------------------------------------
fn grip_at(
	doc: &Document,
	area: RECT,
	(x, y): Point,
	draft: Option<&inline::Draft>,
) -> Option<usize> {
	let grips = draft.map_or_else(|| doc.grips(), inline::Draft::grips);
	grip_positions(&doc.image, doc.viewport.area(&doc.image, area), grips)
		.into_iter()
		.enumerate()
		.filter(|(_, (a, b))| (x - a).abs() <= GRIP_RADIUS && (y - b).abs() <= GRIP_RADIUS)
		.min_by_key(|(_, (a, b))| (x - a).pow(2) + (y - b).pow(2))
		.map(|(index, _)| index)
}

//------------------------------------------------------------------------------
/**
 * 本体画像を変えずに、画面にだけハンドルを重ねます。
 *
 * # Safety
 *
 * dc はキャンバスの描画中に呼び出し元が借用した有効な描画先に限ります。
 */
//------------------------------------------------------------------------------
unsafe fn paint_grips(dc: gdi::HDC, positions: &[Point]) {
	// 操作できる点がなければ描画先の状態を変えない。
	if positions.is_empty() {
		return;
	}
	// SAFETY: 描画中だけ共有ブラシを使い、呼び出し前のブラシ色を復元します。
	unsafe {
		let brush = gdi::GetStockObject(gdi::DC_BRUSH);
		let old = gdi::SetDCBrushColor(
			dc,
			// 暗い背景ではハンドルの枠を明るくして見分けやすくする。
			if theme::dark() {
				0x00ffae58
			} else {
				0x00cc6600
			},
		);
		// 全ての操作点を中心に、同じ大きさのハンドルを描く。
		for &(x, y) in positions {
			let mut rect = RECT {
				left: x - GRIP_RADIUS,
				top: y - GRIP_RADIUS,
				right: x + GRIP_RADIUS + 1,
				bottom: y + GRIP_RADIUS + 1,
			};
			gdi::FrameRect(dc, &rect, gdi::GetStockObject(gdi::WHITE_BRUSH));
			gdi::InflateRect(&mut rect, -1, -1);
			gdi::FillRect(dc, &rect, brush);
		}
		gdi::SetDCBrushColor(dc, old);
	}
}

//------------------------------------------------------------------------------
/** 表示上の点を画像上に写します。余白での開始は拒否し、ドラッグ中は最も近い端に合わせます。 */
//------------------------------------------------------------------------------
fn map_point(image: &Shot, r: RECT, (x, y): Point, dragging: bool) -> Option<Point> {
	// 余白から画像の端に意図しない点を描かない。
	if !dragging && (!(r.left..r.right).contains(&x) || !(r.top..r.bottom).contains(&y)) {
		return None;
	}
	let axis = |p: i32, start: i32, end: i32, length: i32| {
		// 等倍以上では拡大した画素のどこを押しても元の同じ画素を選ぶ。
		if end - start >= length {
			return ((i64::from(p.clamp(start, end - 1) - start) * i64::from(length))
				/ i64::from(end - start)) as i32;
		}
		let span = i64::from(end - start - 1).max(1);
		let offset = i64::from(p.clamp(start, end - 1) - start);
		((offset * i64::from(length - 1) + span / 2) / span) as i32
	};
	Some((
		axis(x, r.left, r.right, image.width),
		axis(y, r.top, r.bottom, image.height),
	))
}

//------------------------------------------------------------------------------
/** UI スレッドが所有する子の現在の表示枠を取得します。取得失敗時は空の領域を返します。 */
//------------------------------------------------------------------------------
fn client(window: HWND) -> RECT {
	let mut area = RECT::default();
	// SAFETY: 所有する子と書き込み用の構造体を同期呼び出しの間だけ渡す。
	unsafe { wm::GetClientRect(window, &mut area) };
	area
}

//------------------------------------------------------------------------------
/**
 * 一時的に借用した描画先へ画像と範囲指定・選択の一時枠を描き、余白だけに現在の配色を適用します。
 * 描画の失敗時も画素とクリップボードは変更しません。
 */
//------------------------------------------------------------------------------
fn paint(dc: gdi::HDC, area: RECT, image: &Shot, selection: Option<RECT>, view: Viewport) {
	let r = view.area(image, area);
	let width = r.right - r.left;
	let height = r.bottom - r.top;
	let info = gdi::BITMAPINFO {
		bmiHeader: gdi::BITMAPINFOHEADER {
			biSize: size_of::<gdi::BITMAPINFOHEADER>() as u32,
			biWidth: image.width,
			biHeight: -image.height,
			biPlanes: 1,
			biBitCount: 32,
			..Default::default()
		},
		..Default::default()
	};
	// SAFETY: 描画先はこの呼び出し中有効。検証済みの 32 ビット画素列を GDI に同期的に貸す。
	let saved = unsafe { gdi::SaveDC(dc) };
	// 借用した描画先の設定を復元できない場合は変更しない。
	if saved == 0 {
		return;
	}
	// SAFETY: 行幅は常に 4 の倍数で、負の高さにより上から並ぶ画像として転送する。
	unsafe {
		gdi::SetStretchBltMode(
			dc,
			// 等倍以上は画素の境界を保ち、縮小時は中間色で粗さを抑える。
			if width >= image.width {
				gdi::COLORONCOLOR
			} else {
				gdi::HALFTONE
			},
		);
		gdi::SetBrushOrgEx(dc, 0, 0, ptr::null_mut());
		gdi::StretchDIBits(
			dc,
			r.left,
			r.top,
			width,
			height,
			0,
			0,
			image.width,
			image.height,
			image.pixels.as_ptr().cast(),
			&info,
			gdi::DIB_RGB_COLORS,
			gdi::SRCCOPY,
		);
	}
	// 範囲指定中の一時枠は明暗が混在した画像上でも見えるよう白黒で重ねる。
	if let Some(rect) = selection {
		let mut outline = RECT {
			left: r.left
				+ (i64::from(rect.left) * i64::from(width) / i64::from(image.width)) as i32,
			top: r.top + (i64::from(rect.top) * i64::from(height) / i64::from(image.height)) as i32,
			right: r.left
				+ (i64::from(rect.right) * i64::from(width) / i64::from(image.width)) as i32,
			bottom: r.top
				+ (i64::from(rect.bottom) * i64::from(height) / i64::from(image.height)) as i32,
		};
		// 縮小表示で両辺が同じ座標に丸められても最低一画素は残します。
		outline.right = outline.right.max(outline.left + 1);
		outline.bottom = outline.bottom.max(outline.top + 1);
		// SAFETY: どちらのブラシも OS 所有。選択中の一時枠だけを同期描画する。
		unsafe {
			gdi::FrameRect(dc, &outline, gdi::GetStockObject(gdi::BLACK_BRUSH));
			// 細い領域では白枠を外側へ置き、黒枠をつぶさないようにします。
			let inset = if outline.right - outline.left <= 2 || outline.bottom - outline.top <= 2 {
				1
			} else {
				-1
			};
			gdi::InflateRect(&mut outline, inset, inset);
			gdi::FrameRect(dc, &outline, gdi::GetStockObject(gdi::WHITE_BRUSH));
		}
	}
	// SAFETY: 画像内を塗り直さず、余白だけに共有ブラシを使って設定を戻す。
	unsafe {
		gdi::ExcludeClipRect(dc, r.left, r.top, r.right, r.bottom);
		let brush = gdi::GetStockObject(gdi::DC_BRUSH);
		gdi::SetDCBrushColor(
			dc,
			// 画像の余白は暗色なら共通の背景色、通常色なら OS の作業領域色を使う。
			if theme::dark() {
				theme::BASE
			} else {
				gdi::GetSysColor(gdi::COLOR_APPWORKSPACE)
			},
		);
		gdi::FillRect(dc, &area, brush);
		gdi::RestoreDC(dc, saved);
	}
}

//------------------------------------------------------------------------------
/**
 * キャンバスの表示と捕捉の喪失を処理します。描画中は確定時点の画像だけを参照します。
 *
 * # Safety
 *
 * UI スレッドで登録した子からだけ呼びます。data は登録時に渡した Rc の一所有分で、
 * 最後の WM_NCDESTROY まで有効です。WM_PRINTCLIENT の DC は送信元が所有します。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn canvas_proc(
	hwnd: HWND,
	msg: u32,
	word: usize,
	param: isize,
	id: usize,
	data: usize,
) -> isize {
	let pointer = data as *const RefCell<Album>;
	// ウィンドウの同期通知から主ループの可変状態を借用しない。
	match msg {
		wm::WM_PAINT | wm::WM_PRINTCLIENT => {
			// SAFETY: 登録時の所有分から画像の共有所有権だけを複製し、OS 呼び出し前に借用を終える。
			let snapshot = unsafe { &*pointer }.try_borrow().ok().and_then(|album| {
				let doc = album.pages.get(album.current)?;
				// 入力中は下書きの画像と枠を使い、確定済みの注釈を選択表示しない。
				if let Some(draft) = &album.draft {
					return Some((
						draft.image.clone(),
						draft.outline(),
						doc.viewport,
						draft.grips(),
					));
				}
				let selection = doc.outline();
				Some((doc.image.clone(), selection, doc.viewport, doc.grips()))
			});
			let mut ps = gdi::PAINTSTRUCT::default();
			// 通常の更新には BeginPaint、外部の描画要求には借用先を使う。
			let dc = if msg == wm::WM_PAINT {
				// SAFETY: 今回の描画通知に対応する DC を同じ手続きで返す。
				unsafe { gdi::BeginPaint(hwnd, &mut ps) }
			} else {
				word as gdi::HDC
			};
			// 再入で画像を取得できない間は次の描画通知に任せる。
			if !dc.is_null()
				&& let Some((image, selection, view, grips)) = snapshot
			{
				let area = client(hwnd);
				paint(dc, area, &image, selection, view);
				let positions = grip_positions(&image, view.area(&image, area), grips);
				// SAFETY: 描画通知中だけ借りている DC に補助表示を重ねます。
				unsafe { paint_grips(dc, &positions) };
			}
			// 借用 DC は送信元へ返し、自前の描画だけを終える。
			if msg == wm::WM_PAINT {
				// SAFETY: 同じ通知で BeginPaint に渡した構造体を使う。
				unsafe { gdi::EndPaint(hwnd, &ps) };
			}
			return 0;
		}
		wm::WM_COMMAND if word & 0xffff == inline::FIELD => {
			// 文字列が変化した場合だけ入力枠の更新を親へ依頼する。
			if word >> 16 == wm::EN_CHANGE as usize {
				// SAFETY: 同じスレッドの所有者へ識別番号だけを非同期送信します。
				unsafe {
					wm::PostMessageW(wm::GetParent(hwnd), frame::COMMAND, inline::FIELD, 0);
				}
			}
			return 0;
		}
		wm::WM_CTLCOLOREDIT if param as HWND == child(hwnd, inline::FIELD) => {
			// SAFETY: 登録中の状態から配色だけを取り出し、標準入力欄が貸す描画先に設定します。
			if let Some(style) = unsafe { &*pointer }
				.try_borrow()
				.ok()
				.and_then(|a| a.draft.as_ref().map(|d| d.style))
			{
				// SAFETY: 同期通知中に限り OS から借りた DC を使用します。
				return unsafe { inline::color(word as gdi::HDC, style) };
			}
		}
		wm::WM_ERASEBKGND => return 1,
		wm::WM_SETCURSOR => {
			// SAFETY: システムの照準カーソルを借用し、自前では解放しない。
			let mut pos = windows_sys::Win32::Foundation::POINT::default();
			// SAFETY: 対象ウィンドウが有効な通知中に、カーソルをクライアント座標に変換します。
			let valid = unsafe {
				wm::GetCursorPos(&mut pos) != 0 && gdi::ScreenToClient(hwnd, &mut pos) != 0
			};
			let area = client(hwnd);
			// SAFETY: サブクラス登録時に保持した状態を通知中だけ借ります。
			let cursor = unsafe { &*pointer }
				.try_borrow()
				.ok()
				.and_then(|album| {
					let doc = album.pages.get(album.current)?;
					// 閲覧中は注釈を操作するカーソルに変えない。
					if !doc.editing {
						return None;
					}
					// ハンドルの上では移動よりサイズ変更の方向を優先する。
					if valid
						&& let Some(index) =
							grip_at(doc, area, (pos.x, pos.y), album.draft.as_ref())
					{
						return Some(match doc.target_tool() {
							Tool::Line | Tool::Arrow => wm::IDC_SIZEALL,
							_ if index == 0 || index == 3 => wm::IDC_SIZENWSE,
							_ => wm::IDC_SIZENESW,
						});
					}
					Some(wm::IDC_CROSS)
				})
				.unwrap_or(wm::IDC_ARROW);
			// SAFETY: システムの共有カーソルだけを選択する。
			unsafe { wm::SetCursor(wm::LoadCursorW(ptr::null_mut(), cursor)) };
			return 1;
		}
		wm::WM_CAPTURECHANGED | wm::WM_CANCELMODE => {
			// SAFETY: 登録中の状態をこの式だけで更新し、再描画の要求前に借用を終了する。
			let cancelled = unsafe { &*pointer }
				.try_borrow_mut()
				.is_ok_and(|mut album| {
					// 入力枠のサイズ変更を取り消した場合は、確定済みの注釈に触れない。
					if album
						.draft
						.as_mut()
						.is_some_and(inline::Draft::cancel_resize)
					{
						return true;
					}
					let current = album.current;
					album.pages.get_mut(current).is_some_and(|doc| {
						doc.viewport.pan = None;
						doc.cancel()
					})
				});
			// 別の画面に捕捉を奪われたらプレビューを破棄し状態欄を戻す。
			if cancelled {
				// SAFETY: 同一スレッドの親へ値だけを送り、破棄中なら次の表示は不要。
				unsafe { wm::PostMessageW(wm::GetParent(hwnd), frame::RESIZE, 0, 0) };
			}
		}
		wm::WM_NCDESTROY => {
			// SAFETY: この子の登録を外してから、登録時に渡した一所有分だけを一度戻す。
			unsafe {
				Shell::RemoveWindowSubclass(hwnd, Some(canvas_proc), id);
				drop(Rc::from_raw(pointer));
			}
		}
		_ => {}
	}
	// SAFETY: OS から来た元の引数をそのまま次の手続きに渡す。
	unsafe { Shell::DefSubclassProc(hwnd, msg, word, param) }
}

//------------------------------------------------------------------------------
/** 同じ UI スレッドが所有する親から子を借ります。未作成の番号では NULL を返します。 */
//------------------------------------------------------------------------------
fn child(owner: HWND, id: usize) -> HWND {
	// SAFETY: この画面で定義した小さな識別番号だけを指定する。
	unsafe { wm::GetDlgItem(owner, id as i32) }
}

//------------------------------------------------------------------------------
/** UI スレッドでタブ、操作欄、表示枠を一括配置します。予約失敗時は配置前の状態を保ち、次のサイズ変更で再試行します。 */
//------------------------------------------------------------------------------
fn arrange(owner: HWND, unit: i32) -> io::Result<()> {
	let area = client(owner);
	// 右寄せのボタンが移動中の隣のボタンと重なっても、古い画素を転送しない。
	// SAFETY: 同一の親に属する子だけを予約する。個数は初期容量であり、必要なら OS が拡張する。
	let mut batch = unsafe { wm::BeginDeferWindowPos(48) };
	check(i32::from(!batch.is_null()))?;
	let mut place = |control: HWND, x: i32, y: i32, width: i32, height: i32| {
		// SAFETY: 成功ごとに新しい予約ハンドルを引き継ぎ、失敗時は OS が破棄した予約を再利用しない。
		batch = unsafe {
			wm::DeferWindowPos(
				batch,
				control,
				ptr::null_mut(),
				x,
				y,
				width.max(0),
				height.max(0),
				wm::SWP_NOACTIVATE | wm::SWP_NOZORDER | wm::SWP_NOCOPYBITS | wm::SWP_NOREDRAW,
			)
		};
		check(i32::from(!batch.is_null()))
	};
	let gap = unit / 3;
	let height = unit * 2 + 4;
	let available = area.right - 2 * unit;
	let bar = height + unit / 2;
	place(child(owner, THUMBNAILS), unit, unit / 3, height, height)?;
	place(
		child(owner, TABS),
		unit + height + gap,
		unit / 3,
		available - height - gap,
		height,
	)?;
	let swatch = height;
	let button = height + gap;
	let mut left = unit;
	// 上段には操作と色見本、出力を並べる。右側の出力操作は閲覧中も位置を維持する。
	for id in [EDIT, DISCARD, UNDO, REDO, DELETE] {
		place(child(owner, id), left, bar, button, height)?;
		left += button + gap;
	}
	left += gap;
	// 選べる色をパレットの順に並べ、各色に同じ幅を割り当てる。
	for (id, _) in palette::COLORS {
		place(child(owner, id), left, bar, swatch, height)?;
		left += swatch;
	}
	left += gap;
	place(child(owner, WIDTH), left, bar, 6 * unit, height)?;
	left += 6 * unit + 2 * gap;
	// 線種の選択は、連番や吹き出しだけで使う色の適用先と同じ場所に置く。
	place(child(owner, STROKE), left, bar, 8 * unit, height)?;
	// 色を適用する部分の選択ボタンを線幅欄の隣にまとめる。
	for part in palette::PARTS {
		place(child(owner, part as usize), left, bar, button, height)?;
		left += button + gap;
	}
	let mut right = area.right - unit;
	// 右端から閉じる、PDF、保存、コピーの順に置き、編集用の幅を確保する。
	for id in [CLOSE, PDF, SAVE, COPY] {
		right -= button;
		place(child(owner, id), right, bar, button, height)?;
		right -= gap;
	}
	let mut top = bar + height + unit / 2;
	// 所有者がまだ非表示の初期化中も、子自身の表示スタイルだけを調べる。
	// SAFETY: 同じウィンドウが所有する先頭ボタンのスタイルを読み取る。
	if unsafe { wm::GetWindowLongW(child(owner, UNDO), wm::GWL_STYLE) } as u32 & wm::WS_VISIBLE != 0
	{
		let step = ((available + gap) / TOOLS.len() as i32).min(button + gap);
		// 道具が一列に収まるよう、使用可能な幅に応じて間隔を詰める。
		for (index, tool) in TOOLS.iter().enumerate() {
			place(
				child(owner, *tool as usize),
				unit + index as i32 * step,
				top,
				step - gap,
				height,
			)?;
		}
		// 道具の右側は連番の入力欄と吹き出し操作で共用します。
		let extra = unit + TOOLS.len() as i32 * step + gap;
		place(child(owner, NUMBER_LABEL), extra, top, 6 * unit, height)?;
		place(
			child(owner, NUMBER_FIELD),
			extra + 6 * unit,
			top + gap,
			8 * unit,
			height - 2 * gap,
		)?;
		place(child(owner, DOUBLE_ARROW), extra, top, 6 * unit, height)?;
		place(
			child(owner, ARROW_HEAD),
			extra + 6 * unit + gap,
			top,
			9 * unit,
			height,
		)?;
		place(child(owner, BOLD), extra, top, button, height)?;
		place(child(owner, ADD_TIP), extra + step, top, button, height)?;
		place(
			child(owner, REMOVE_TIP),
			extra + 2 * step,
			top,
			button,
			height,
		)?;
		top += height + unit / 2;
	}
	let bottom = area.bottom - unit * 2 - gap;
	let width = area.right - 2 * unit;
	let mut right = area.right - unit;
	// 下段の右端から倍率操作ごとに必要な幅を割り当てる。
	for (id, units) in [
		(viewport::FIT, 6),
		(viewport::ACTUAL, 5),
		(viewport::IN, 3),
		(viewport::OUT, 3),
	] {
		right -= unit * units;
		place(
			child(owner, id),
			right,
			bottom + gap,
			unit * units,
			2 * unit - gap,
		)?;
		right -= gap;
	}
	place(child(owner, STATUS), unit, bottom, right - unit, unit * 2)?;
	place(child(owner, CANVAS), unit, top, width, bottom - top)?;
	// SAFETY: 有効な最後の予約を一度だけ確定する。途中で一部だけ移動した場合も親子を再描画する。
	let result = check(unsafe { wm::EndDeferWindowPos(batch) });
	// ドラッグ中も次のサイズ通知の前に、親の背景で移動跡を消してから子を新しい位置で描く。
	// SAFETY: 同じ UI スレッドが所有する親子だけを同期更新する。画像の借用は保持していない。
	let repaint = check(unsafe {
		gdi::RedrawWindow(
			owner,
			ptr::null(),
			ptr::null_mut(),
			gdi::RDW_INVALIDATE
				| gdi::RDW_ERASE
				| gdi::RDW_FRAME
				| gdi::RDW_ALLCHILDREN
				| gdi::RDW_UPDATENOW,
		)
	});
	result.and(repaint)
}

//------------------------------------------------------------------------------
/**
 * ドラッグでのウィンドウ拡縮中も表示枠を更新します。画像は表示枠自身が再描画します。
 *
 * # Safety
 *
 * OS が登録元スレッドで呼び、最小寸法の通知に限り param に有効な出力先を渡します。
 * unit は登録時の正の文字高です。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn resize(
	owner: HWND,
	msg: u32,
	word: usize,
	param: isize,
	id: usize,
	unit: usize,
) -> isize {
	let unit = unit as i32;
	// 縮小時もタブと編集用の二段のボタンと編集領域を残す。
	match msg {
		wm::WM_DRAWITEM
			if param != 0
				&& let Some((_, color)) = palette::COLORS.iter().find(|(id, _)| *id == word) =>
		{
			// SAFETY: 標準ボタンが同期描画中に限って貸す描画情報だけを参照する。
			palette::draw(unsafe { &*(param as *const cc::DRAWITEMSTRUCT) }, *color);
			return 1;
		}
		wm::WM_CLOSE => {
			// SAFETY: タイトルバーの閉じるはタブ単体の操作と区別して主ループに送る。
			unsafe {
				wm::PostMessageW(owner, frame::COMMAND, CLOSE_ALL, 0);
			}
			return 0;
		}
		wm::WM_NOTIFY if param != 0 && word != TABS => {
			// SAFETY: 同期通知で OS が貸し出すヘッダーを確認してからツールチップの欄を埋める。
			unsafe {
				// ツールチップの表示要求には対象ボタンの操作名を渡す。
				if (*(param as *const cc::NMHDR)).code == cc::TTN_GETDISPINFOW {
					let tip = &mut *(param as *mut cc::NMTTDISPINFOW);
					wm::GetWindowTextW(
						tip.hdr.idFrom as HWND,
						tip.szText.as_mut_ptr(),
						tip.szText.len() as i32,
					);
					return 0;
				}
			}
		}
		wm::WM_NOTIFY if word == TABS && param != 0 => {
			// SAFETY: 同期通知の間だけ標準タブが貸したヘッダーを読み、値だけを転送する。
			unsafe {
				// タブの選択が確定してから親に画像の切り替えを依頼する。
				if (*(param as *const cc::NMHDR)).code == cc::TCN_SELCHANGE {
					wm::PostMessageW(owner, frame::COMMAND, TABS, 0);
				}
			}
		}
		wm::WM_GETMINMAXINFO if param != 0 => {
			// SAFETY: OS が貸し出した構造体の最小追跡寸法だけを設定する。
			let min = unsafe { &mut (*(param as *mut wm::MINMAXINFO)).ptMinTrackSize };
			min.x = unit * 66 + 32;
			min.y = unit * 16 + 56;
			return 0;
		}
		wm::WM_SIZE if word != wm::SIZE_MINIMIZED as usize => {
			// 再配置の失敗は画像に影響しない。次のサイズ通知でもう一度試す。
			let _ = arrange(owner, unit);
		}
		wm::WM_NCDESTROY => {
			// SAFETY: この所有者への登録だけを解除する。
			unsafe { Shell::RemoveWindowSubclass(owner, Some(resize), id) };
		}
		_ => {}
	}
	// SAFETY: 既定の通知手順に引数をそのまま渡す。
	unsafe { Shell::DefSubclassProc(owner, msg, word, param) }
}

/// 標準タブと同じ順番の画像、選択位置、次の表示番号を保持します。
#[derive(Default)]
struct Album {
	/// 吹き出しの入力中だけ確定前の本文と画像を保持します。
	draft: Option<inline::Draft>,
	/// それぞれが独立した画像と履歴を所有します。
	pages: Vec<Document>,
	/// 画面に表示する画像の位置です。
	current: usize,
	/// 閉じたタブの番号を再利用しない連番です。
	serial: usize,
}

/// 主画面と同じ UI スレッドで動く、全画像に共通の編集画面です。
pub(super) struct Editor {
	/// キャンバスを含む子と専用フォントを所有し、画像より先に破棄します。
	frame: frame::Frame,
	/// 標準ボタンの破棄後に画像を解放します。
	icons: toolbar::Icons,
	/// 吹き出しの先端を続けて追加する間だけ有効にします。
	adding_tips: Cell<bool>,
	/// 画像の描画とマウス捕捉の対象です。親が所有します。
	canvas: HWND,
	/// キャンバスの描画時だけ共有する画像です。
	album: Rc<RefCell<Album>>,
	/// 作成時に確定した表示言語です。
	labels: &'static Labels,
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで画像を閲覧タブとして追加します。追加が失敗した場合、既存の画像は保持します。
 */
//------------------------------------------------------------------------------
pub(super) fn open(slot: &mut Option<Editor>, ui: &Screen, shot: Shot) -> io::Result<()> {
	let doc = Document::new(shot)?;
	// 取得済みの画像を残し、開いている画面へタブを追加する。
	if let Some(editor) = slot {
		return editor.append(doc);
	}
	let editor = create(ui)?;
	editor.append(doc)?;
	*slot = Some(editor);
	Ok(())
}

//------------------------------------------------------------------------------
/** UI スレッドでタブ、操作欄、描画先を一度だけ生成し、失敗時には子も解放します。 */
//------------------------------------------------------------------------------
fn create(ui: &Screen) -> io::Result<Editor> {
	let album = Rc::new(RefCell::new(Album::default()));
	let labels = ui.layout.language.labels();
	let title = format!("{} — {}", labels.capture_title, crate::TITLE);
	let (width, height) = viewer::dialog_size(ui);
	let unit = ui.frame.px.max(12);
	let mut icons = toolbar::Icons::default();
	let frame = frame::popup(
		&ui.frame,
		"HayateFiler.CaptureEditor",
		&title,
		width.max(792) * unit / 12,
		height * unit / 12,
	)?;
	let owner = frame.handle;
	let tabs = frame::child(&frame, cc::WC_TABCONTROLW, "", wm::WS_TABSTOP, TABS)?;
	tab_close::attach(tabs)?;
	// 道具だけは押下状態を保持し、選択はキーボードとマウスで共通にする。
	for (tool, label) in TOOLS.into_iter().zip([
		labels.capture_select,
		labels.capture_rect,
		labels.capture_rounded_rect,
		labels.capture_ellipse,
		labels.capture_line,
		labels.capture_arrow,
		labels.capture_pen,
		labels.capture_highlight,
		labels.capture_text,
		labels.capture_bubble,
		labels.capture_number,
		labels.capture_fill,
		labels.capture_mosaic,
		labels.capture_crop,
	]) {
		frame::child(
			&frame,
			w!("BUTTON"),
			label,
			wm::WS_TABSTOP | (wm::BS_CHECKBOX | wm::BS_PUSHLIKE | wm::BS_ICON) as u32,
			tool as usize,
		)?;
	}
	// 入力操作の確定と出力を通常のボタンで扱う。
	for (id, label) in [
		(EDIT, labels.capture_edit),
		(DISCARD, labels.capture_discard),
		(UNDO, labels.capture_undo),
		(REDO, labels.capture_redo),
		(DELETE, labels.capture_delete),
		(WIDTH, ""),
		(COPY, labels.capture_copy),
		(SAVE, labels.capture_save),
		(PDF, labels.capture_pdf_tabs),
		(THUMBNAILS, labels.gallery_title),
		(CLOSE, labels.close_tab),
		(viewport::FIT, labels.viewer_fit),
		(viewport::ACTUAL, "100%"),
		(viewport::IN, labels.viewer_in),
		(viewport::OUT, labels.viewer_out),
	] {
		// 線幅と実寸のボタンは数値を読めるよう文字で表示する。
		let image = if matches!(id, WIDTH | viewport::ACTUAL) {
			0
		} else {
			wm::BS_ICON as u32
		};
		frame::child(&frame, w!("BUTTON"), label, wm::WS_TABSTOP | image, id)?;
	}
	palette::create(&frame, labels)?;
	frame::child(
		&frame,
		w!("STATIC"),
		labels.capture_next_number,
		SS_CENTERIMAGE | SS_NOPREFIX,
		NUMBER_LABEL,
	)?;
	let number = frame::child(
		&frame,
		w!("EDIT"),
		"1",
		wm::WS_TABSTOP
			| wm::WS_BORDER
			| (wm::ES_NUMBER | wm::ES_AUTOHSCROLL | wm::ES_CENTER) as u32,
		NUMBER_FIELD,
	)?;
	// SAFETY: 同一 UI スレッドで生成した標準入力欄に文字数上限を渡します。
	unsafe {
		wm::SendMessageW(number, cc::EM_SETLIMITTEXT, 21, 0);
	}
	frame::child(
		&frame,
		w!("BUTTON"),
		labels.capture_add_tip,
		wm::WS_TABSTOP | (wm::BS_CHECKBOX | wm::BS_PUSHLIKE | wm::BS_ICON) as u32,
		ADD_TIP,
	)?;
	frame::child(
		&frame,
		w!("BUTTON"),
		labels.capture_remove_tip,
		wm::WS_TABSTOP | wm::BS_ICON as u32,
		REMOVE_TIP,
	)?;
	frame::child(
		&frame,
		w!("BUTTON"),
		"B",
		wm::WS_TABSTOP | (wm::BS_CHECKBOX | wm::BS_PUSHLIKE) as u32,
		BOLD,
	)?;
	frame::child(
		&frame,
		w!("BUTTON"),
		labels.capture_arrow_both,
		wm::WS_TABSTOP | (wm::BS_CHECKBOX | wm::BS_PUSHLIKE) as u32,
		DOUBLE_ARROW,
	)?;
	frame::child(&frame, w!("BUTTON"), "", wm::WS_TABSTOP, ARROW_HEAD)?;
	frame::child(&frame, w!("BUTTON"), "", wm::WS_TABSTOP, STROKE)?;
	let canvas = frame::child(
		&frame,
		w!("STATIC"),
		"",
		SS_NOTIFY | wm::WS_CLIPCHILDREN,
		CANVAS,
	)?;
	inline::create(&frame, canvas)?;
	frame::child(
		&frame,
		w!("STATIC"),
		"",
		SS_CENTERIMAGE | SS_NOPREFIX,
		STATUS,
	)?;
	let pointer = Rc::into_raw(album.clone());
	// SAFETY: 一所有分を登録成功から WM_NCDESTROY まで同じ UI スレッドの子に預ける。
	if unsafe { Shell::SetWindowSubclass(canvas, Some(canvas_proc), CANVAS, pointer as usize) } == 0
	{
		let error = io::Error::last_os_error();
		// SAFETY: 登録に失敗したので未移譲の一所有分をここで戻す。
		unsafe { drop(Rc::from_raw(pointer)) };
		return Err(error);
	}
	// SAFETY: 同一スレッドで所有する未表示の画面に可変枠を設定し、文字高を値で登録する。
	unsafe {
		let style = wm::GetWindowLongW(owner, wm::GWL_STYLE) as u32
			| wm::WS_THICKFRAME
			| wm::WS_MAXIMIZEBOX
			| wm::WS_CLIPCHILDREN;
		check(wm::SetWindowLongW(owner, wm::GWL_STYLE, style as i32))?;
		check(Shell::SetWindowSubclass(
			owner,
			Some(resize),
			CANVAS,
			unit as usize,
		))?;
		check(wm::SetWindowPos(
			owner,
			ptr::null_mut(),
			0,
			0,
			0,
			0,
			wm::SWP_NOMOVE
				| wm::SWP_NOSIZE
				| wm::SWP_NOZORDER
				| wm::SWP_NOACTIVATE
				| wm::SWP_FRAMECHANGED,
		))?;
	}
	icons.attach(owner, unit)?;
	arrange(owner, unit)?;
	Ok(Editor {
		adding_tips: Cell::new(false),
		icons,
		frame,
		canvas,
		album,
		labels,
	})
}

impl Editor {
	//------------------------------------------------------------------------------
	/** 選択中のタブを借ります。初回追加後の入力処理に限って使います。 */
	//------------------------------------------------------------------------------
	fn active(&self) -> Ref<'_, Document> {
		Ref::map(self.album.borrow(), |a| &a.pages[a.current])
	}

	//------------------------------------------------------------------------------
	/** 選択中のタブだけを変更します。同期通知の前に借用を終えます。 */
	//------------------------------------------------------------------------------
	fn active_mut(&self) -> RefMut<'_, Document> {
		RefMut::map(self.album.borrow_mut(), |a| &mut a.pages[a.current])
	}

	//------------------------------------------------------------------------------
	/** タブ追加成功後、初回は保存した外寸と最大化状態を復元し、追加撮影では現在の寸法を保ちます。 */
	//------------------------------------------------------------------------------
	fn append(&self, doc: Document) -> io::Result<()> {
		self.finish_inline(true)?;
		let owner = self.frame.handle;
		let tabs = child(owner, TABS);
		let (index, serial) = {
			let a = self.album.borrow();
			(a.pages.len(), a.serial + 1)
		};
		let mut name = wide(&format!("{} {}    ", self.labels.capture_tab, serial));
		let item = cc::TCITEMW {
			mask: cc::TCIF_TEXT,
			pszText: name.as_mut_ptr(),
			..Default::default()
		};
		// SAFETY: 自分のタブに項目を同期挿入し文字列と構造体を復帰まで保持する。
		if unsafe { wm::SendMessageW(tabs, cc::TCM_INSERTITEMW, index, &raw const item as isize) }
			< 0
		{
			return Err(io::Error::other("TCM_INSERTITEMW"));
		}
		{
			let mut album = self.album.borrow_mut();
			album.serial = serial;
			album.pages.push(doc);
		}
		self.activate(index);
		// SAFETY: 初期表示または最小化の復元後にこの所有ウィンドウへ入力を戻す。
		unsafe {
			wm::ShowWindow(
				owner,
				// 最初の画像の登録後に一度だけ寸法の復元と終了時の記録を設定する。
				if index == 0 {
					crate::win32::viewer_size::Kind::Capture.prepare(owner)
				// 最小化中は元の寸法に戻してから新しい画像を見せる。
				} else if wm::IsIconic(owner) != 0 {
					wm::SW_RESTORE
				} else {
					wm::SW_SHOW
				},
			);
			wm::SetForegroundWindow(owner);
			kb::SetFocus(child(owner, EDIT));
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** UI タイマーで現在の画像の変換だけを確定します。タブを切り替えた場合は再選択時に回収します。 */
	//------------------------------------------------------------------------------
	pub(super) fn poll_resize(&self) {
		let result = self.active_mut().finish_resize();
		match result {
			Ok(true) => self.update_mode(),
			Ok(false) => {}
			Err(e) => self.refresh(&format!("{} ({e})", self.labels.capture_error)),
		}
	}

	//------------------------------------------------------------------------------
	/** 未確定の操作だけを取り消し、選択位置と表示中の道具を画像に合わせます。 */
	//------------------------------------------------------------------------------
	fn activate(&self, index: usize) {
		{
			let mut album = self.album.borrow_mut();
			// 選択解除の通知などで有効な位置が得られなければ表示中の画像を保つ。
			if index >= album.pages.len() {
				return;
			}
			let old = album.current;
			// 切り替え前のタブに未確定のドラッグを残さない。
			if let Some(page) = album.pages.get_mut(old) {
				page.cancel();
			}
			album.current = index;
		}
		self.release();
		// SAFETY: 登録済みの有効な位置を標準タブへ同期指定する。
		unsafe {
			wm::SendMessageW(child(self.frame.handle, TABS), cc::TCM_SETCURSEL, index, 0);
		}
		self.update_mode();
	}

	//------------------------------------------------------------------------------
	/** 指定タブだけを閉じます。非選択時は編集中の画像を維持し、最後の一枚なら親の破棄を依頼します。 */
	//------------------------------------------------------------------------------
	fn close_tab(&self, index: usize) -> bool {
		let (current, len) = {
			let a = self.album.borrow();
			(a.current, a.pages.len())
		};
		// 受信時にタブの範囲を外れた位置で閉じる処理を続けない。
		if index >= len {
			return false;
		}
		// 最後の一枚なら呼び出し元に編集画面全体の終了を任せる。
		if len == 1 {
			return true;
		}
		// SAFETY: 有効な現在位置だけを同期削除し、成功したときだけ画像列を縮める。
		if unsafe { wm::SendMessageW(child(self.frame.handle, TABS), cc::TCM_DELETEITEM, index, 0) }
			!= 0
		{
			// 表示中のタブを閉じたら右隣を選び、末尾では左隣に戻る。
			let next = if current == index {
				index.min(len - 2)
			} else {
				current - usize::from(index < current)
			};
			{
				let mut album = self.album.borrow_mut();
				album.pages.remove(index);
				album.current = next;
			}
			// 表示対象が変わる場合だけ、次の画像に合わせて編集状態を復元する。
			if index == current {
				self.activate(next);
			} else {
				// SAFETY: 残った選択タブの新しい位置だけを同期指定し、入力中の注釈には触れません。
				unsafe {
					wm::SendMessageW(child(self.frame.handle, TABS), cc::TCM_SETCURSEL, next, 0);
				}
			}
		}
		false
	}

	//------------------------------------------------------------------------------
	/** 閲覧時は編集用のボタンを隠し、コピーと保存、タブ操作を残します。 */
	//------------------------------------------------------------------------------
	fn update_mode(&self) {
		self.adding_tips.set(false);
		self.reset_number();
		let owner = self.frame.handle;
		let (editing, tool) = {
			let doc = self.active();
			(doc.editing, doc.tool)
		};
		let t = self.labels;
		// SAFETY: 同じ親の子だけを表示切替し、同期呼び出し中だけラベルを借用する。
		unsafe {
			wm::SetWindowTextW(
				child(owner, EDIT),
				// ボタンには次の操作を示し、編集中は完了に切り替える。
				wide(if editing {
					t.capture_done
				} else {
					t.capture_edit
				})
				.as_ptr(),
			);
			self.icons.edit(owner, editing);
			// 編集用の道具と色の適用先の表示をまとめて切り替える。
			for id in edit_buttons().chain(palette::PARTS.map(|p| p as usize)) {
				wm::ShowWindow(
					child(owner, id),
					// 編集開始時はフォーカスを奪わずにボタンを表示する。
					if editing { wm::SW_SHOWNA } else { wm::SW_HIDE },
				);
			}
		}
		let _ = arrange(owner, self.frame.px.max(12));
		// 編集中のタブに戻るときは選択していた道具を復元する。
		if editing {
			self.select(tool);
		}
		self.refresh("");
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで道具を選び、対応するボタン一つだけを押下状態にします。 */
	//------------------------------------------------------------------------------
	fn select(&self, selected: Tool) {
		self.adding_tips.set(false);
		// 同じ道具を選び直しても入力中の連番を初期化しない。
		if self.active().tool != selected {
			self.active_mut().choose(selected);
			self.reset_number();
		}
		// 自動チェックに依存せず現在の道具をもう一度押した場合も選択を維持する。
		for tool in TOOLS {
			let button = child(self.frame.handle, tool as usize);
			// SAFETY: 親が所有するボタンへ選択値だけを同期送信する。
			unsafe { wm::SendMessageW(button, wm::BM_SETCHECK, usize::from(tool == selected), 0) };
		}
	}

	//------------------------------------------------------------------------------
	/** 原寸と表示倍率に加え、選択寸法か処理結果を表示します。再表示で画像は変更しません。 */
	//------------------------------------------------------------------------------
	fn refresh(&self, notice: &str) {
		let area = client(self.canvas);
		let doc = self.active();
		let image = &doc.image;
		let r = doc.viewport.area(image, area);
		let percent = 100.0 * f64::from(r.right - r.left) / f64::from(image.width);
		let t = self.labels;
		// 失敗メッセージ、切り抜き中の寸法、操作の案内の順に優先する。
		let suffix = if !notice.is_empty() {
			notice.to_owned()
		// 画像の変換中は操作案内を待機表示に切り替える。
		} else if doc.resizing() {
			t.loading.to_owned()
		// 表示寸法で編集を始めるときに確定する画素数を示す。
		} else if doc.viewport.resize_pending {
			format!(
				"{} → {} × {} px",
				t.capture_edit,
				r.right - r.left,
				r.bottom - r.top
			)
		// 閲覧中も使えるコピーと保存のキーを案内する。
		} else if !doc.editing {
			format!("{}  Ctrl+C      {}  Ctrl+S", t.capture_copy, t.capture_save)
		// 注釈の入力中は道具の説明より確定や取消の案内を優先する。
		} else if let Some(draft) = self.album.borrow().draft.as_ref() {
			// 単独の文字には吹き出しの操作を案内しない。
			if draft.plain {
				t.capture_text_input.to_owned()
			} else {
				t.capture_inline_hint.to_owned()
			}
		// 選択中の吹き出しでは、先端を増減する目安として本数を示す。
		} else if let Some(count) = doc.tip_count() {
			// 先端の追加待ちと通常の選択中で次の操作を区別する。
			let hint = if self.adding_tips.get() {
				t.capture_tip_hint
			} else {
				t.capture_bubble_select
			};
			format!("{} ({count})   {hint}", t.capture_bubble)
		// 吹き出しを置く前には作成方法を案内する。
		} else if doc.tool == Tool::Bubble {
			t.capture_bubble_hint.to_owned()
		// 選択用の道具では配置済みの注釈を操作する方法を示す。
		} else if doc.tool == Tool::Select {
			t.capture_select_hint.to_owned()
		// 連番はドラッグせずクリックで置けることを示す。
		} else if doc.tool == Tool::Number {
			t.capture_number_hint.to_owned()
		// 画像に直接文字を入力する操作を案内する。
		} else if doc.tool == Tool::Text {
			t.capture_text_hint.to_owned()
		// 蛍光ペンの色を付ける範囲の指定方法を示す。
		} else if doc.tool == Tool::Highlight {
			t.capture_highlight_hint.to_owned()
		// モザイクの範囲指定と、完全に隠すための塗りつぶしを案内する。
		} else if doc.tool == Tool::Mosaic {
			t.capture_mosaic_hint.to_owned()
		// 切り抜きの確定前に、選択した範囲の画素数を確認できるようにする。
		} else if let Some(drag) = doc.drag.as_ref().filter(|_| doc.tool == Tool::Crop) {
			let selection = bounds(drag.start, drag.end);
			format!(
				"{}   {} × {} px",
				t.capture_crop,
				selection.right - selection.left,
				selection.bottom - selection.top
			)
		} else {
			format!("{}  Ctrl+C      {}  Ctrl+S", t.capture_copy, t.capture_save)
		};
		// 取り消しとやり直しの案内で処理結果が隠れないようにする。
		let suffix = if doc.editing && notice.is_empty() {
			format!(
				"{suffix}    {} Ctrl+Z    {} Ctrl+Y",
				t.capture_undo, t.capture_redo
			)
		} else {
			suffix
		};
		let text = format!(
			"{} × {} px   ({percent:.0}%)        {suffix}",
			image.width, image.height
		);
		let can_undo = !doc.undo.is_empty();
		let can_redo = !doc.redo.is_empty();
		let selected = doc.selection().is_some();
		let editing = doc.editing;
		let resizing = doc.resizing();
		let tool = doc.target_tool();
		let style = doc.style();
		let part = doc.part;
		let count = doc.tip_count().filter(|_| editing);
		let bold = self
			.album
			.borrow()
			.draft
			.as_ref()
			.map_or(style.bold, |d| d.style.bold);
		let numbering = editing && doc.tool == Tool::Number;
		// 対象の吹き出しが選択から外れたら先端の追加待ちを解除する。
		if count.is_none() {
			self.adding_tips.set(false);
		}
		drop(doc);
		let owner = self.frame.handle;
		// SAFETY: 同じスレッドの子へ数値と同期呼び出し中だけ有効な文字列を渡す。
		unsafe {
			// 現在の道具や選択中の注釈で使える設定だけを表示対象にする。
			for (id, visible) in [
				(STROKE, editing && tool.has_stroke()),
				(DOUBLE_ARROW, editing && tool == Tool::Arrow),
				(ARROW_HEAD, editing && tool == Tool::Arrow),
				(BOLD, editing && matches!(tool, Tool::Text | Tool::Bubble)),
				(NUMBER_LABEL, numbering),
				(NUMBER_FIELD, numbering),
				(ADD_TIP, count.is_some()),
				(REMOVE_TIP, count.is_some()),
			] {
				let button = child(owner, id);
				// 描画のたびに表示状態を設定し直す処理を避ける。
				if (wm::GetWindowLongW(button, wm::GWL_STYLE) as u32 & wm::WS_VISIBLE != 0)
					!= visible
				{
					// 新たなボタンを表示しても入力先を変えない。
					wm::ShowWindow(button, if visible { wm::SW_SHOWNA } else { wm::SW_HIDE });
				}
			}
			// 配置済みの線を選んだ場合はその線種を表示する。
			if editing && tool.has_stroke() {
				wm::SetWindowTextW(
					child(owner, STROKE),
					wide(&format!("{}  ▾", style.stroke.label(t))).as_ptr(),
				);
			}
			// 選択した矢印に合わせて両端の有無と先端の種類を復元する。
			if editing && tool == Tool::Arrow {
				wm::SendMessageW(
					child(owner, DOUBLE_ARROW),
					wm::BM_SETCHECK,
					usize::from(style.double_arrow),
					0,
				);
				wm::SetWindowTextW(
					child(owner, ARROW_HEAD),
					wide(&format!("{}  ▾", style.head.label(t))).as_ptr(),
				);
			}
			wm::SendMessageW(child(owner, BOLD), wm::BM_SETCHECK, usize::from(bold), 0);
			wm::SendMessageW(
				child(owner, ADD_TIP),
				wm::BM_SETCHECK,
				usize::from(self.adding_tips.get()),
				0,
			);
			// 画像寸法の確定まで編集、出力、倍率操作をまとめて無効にする。
			for id in [
				EDIT,
				COPY,
				SAVE,
				viewport::OUT,
				viewport::IN,
				viewport::FIT,
				viewport::ACTUAL,
			] {
				kb::EnableWindow(child(owner, id), i32::from(!resizing));
			}
			kb::EnableWindow(
				child(owner, PDF),
				i32::from(self.album.borrow().pages.len() >= 2 && !resizing),
			);
			kb::EnableWindow(child(owner, REMOVE_TIP), i32::from(count.unwrap_or(0) > 0));
			kb::EnableWindow(child(owner, UNDO), i32::from(can_undo));
			kb::EnableWindow(child(owner, REDO), i32::from(can_redo));
			kb::EnableWindow(child(owner, DELETE), i32::from(selected));
			// 閲覧中は隠れているパレットの設定を変更しない。
			if editing {
				palette::sync(owner, tool, style, part);
			}
			wm::SetWindowTextW(child(owner, STATUS), wide(&text).as_ptr());
			gdi::InvalidateRect(self.canvas, ptr::null(), 0);
		}
	}

	//------------------------------------------------------------------------------
	/** この画面が開始したマウス捕捉だけを解除します。ほかの画面の操作を変更しません。 */
	//------------------------------------------------------------------------------
	fn release(&self) {
		// SAFETY: 現在のスレッドで捕捉先の一致を確認し、同期通知中に画像を借用しない。
		unsafe {
			// 正常終了時は既に確定済みで、解除通知によって元には戻らない。
			if kb::GetCapture() == self.canvas {
				kb::ReleaseCapture();
			}
		}
	}

	//------------------------------------------------------------------------------
	/** タブ変更・確定・操作の取り消し後に、次に置く番号を入力欄へ反映します。 */
	//------------------------------------------------------------------------------
	fn reset_number(&self) {
		let value = self.active().next_number().to_string();
		// SAFETY: UI スレッドの標準入力欄が同期呼び出し中に表示文字列を複製します。
		unsafe {
			wm::SetWindowTextW(
				child(self.frame.handle, NUMBER_FIELD),
				wide(&value).as_ptr(),
			);
		}
	}

	//------------------------------------------------------------------------------
	/** 正の番号を読み取り、入力中の不完全な値では直前の設定を維持します。 */
	//------------------------------------------------------------------------------
	fn read_number(&self) -> bool {
		let field = child(self.frame.handle, NUMBER_FIELD);
		let mut buf = [0u16; 22];
		// SAFETY: 同じスレッドの入力欄から終端込みでバッファ長までを取得します。
		let len = unsafe { wm::GetWindowTextW(field, buf.as_mut_ptr(), buf.len() as i32) } as usize;
		self.active_mut()
			.set_number(&String::from_utf16_lossy(&buf[..len]))
	}

	//------------------------------------------------------------------------------
	/** 入力した番号を次の配置に使います。無効な値では番号を進めず、訂正用に入力欄を選択します。 */
	//------------------------------------------------------------------------------
	fn commit_number(&self) -> bool {
		let field = child(self.frame.handle, NUMBER_FIELD);
		let accepted = self.read_number();
		// SAFETY: 同じ親の標準コントロールだけを操作し、取り込み済みのキーを再送しません。
		unsafe {
			// 正しい番号なら配置に戻り、誤りがあれば入力欄で訂正できるようにする。
			if accepted {
				kb::SetFocus(self.canvas);
			} else {
				kb::SetFocus(field);
				wm::SendMessageW(field, cc::EM_SETSEL, 0, -1);
			}
		}
		// 配置が始まらなかった理由を状態欄で知らせる。
		if !accepted {
			self.refresh(self.labels.capture_invalid_number);
		}
		accepted
	}

	//------------------------------------------------------------------------------
	/** 新しい位置 at への文字追加か、選択中の文字を再編集します。取消時は元の注釈を保ちます。 */
	//------------------------------------------------------------------------------
	fn text(&self, at: Option<Point>) -> io::Result<()> {
		// 新規配置では選択中の文字を引き継がない。
		let value = if at.is_some() {
			String::new()
		// 再編集の初期値には選択した注釈の本文を使う。
		} else if let Some(value) = self.active().selected_text() {
			value
		} else {
			return Ok(());
		};
		self.begin_inline(at, &value, None)
	}

	//------------------------------------------------------------------------------
	/** 新規の文字と吹き出しはドラッグで寸法を指定します。既存の吹き出しの縁からは先端を伸ばし、中央からは本文を移動します。枠外の始点と捕捉を失った移動は無視します。 */
	//------------------------------------------------------------------------------
	fn mouse(&self, msg: &wm::MSG) -> io::Result<()> {
		// 閲覧操作で注釈や画像を変更しない。
		if !self.active().editing {
			return Ok(());
		}
		// ダブルクリックを再編集として扱い、新しいドラッグを始めない。
		if msg.message == wm::WM_LBUTTONDBLCLK {
			// 再編集の対象は選択用の道具で指定する。
			if self.active().tool == Tool::Select {
				let pos = (
					i32::from(msg.lParam as i16),
					i32::from((msg.lParam >> 16) as i16),
				);
				let hit = {
					let doc = self.active();
					map_point(
						&doc.image,
						doc.viewport.area(&doc.image, client(self.canvas)),
						pos,
						false,
					)
				};
				// 画像内を押したときだけ選択を更新し、移動の開始は取り消す。
				if let Some(point) = hit {
					{
						let mut doc = self.active_mut();
						doc.begin(point);
						doc.cancel();
					}
					// 本文がある注釈だけを直接入力に戻す。
					if matches!(self.active().target_tool(), Tool::Bubble | Tool::Text) {
						self.text(None)?;
					}
					self.refresh("");
				}
			}
			return Ok(());
		}
		let dragging = self.active().drag.is_some();
		// 作業中に限り右クリックで中止する。
		if msg.message == wm::WM_RBUTTONDOWN {
			self.adding_tips.set(false);
			self.active_mut().cancel();
			self.release();
			self.refresh("");
			return Ok(());
		}
		// 捕捉前の単なる移動と、既に開始しているときの再度の押下は無視する。
		if dragging == (msg.message == wm::WM_LBUTTONDOWN) {
			return Ok(());
		}
		let client_point = (
			i32::from(msg.lParam as i16),
			i32::from((msg.lParam >> 16) as i16),
		);
		let area = client(self.canvas);
		// 押下時のハンドルを固定し、移動に伴う操作対象の切り替わりを防ぐ。
		let grip = if msg.message == wm::WM_LBUTTONDOWN {
			grip_at(&self.active(), area, client_point, None)
		} else {
			None
		};
		let mapped = {
			let doc = self.active();
			// 表示位置を移動中の入力を描画にも使わない。
			if doc.viewport.pan.is_some() {
				return Ok(());
			}
			map_point(
				&doc.image,
				doc.viewport.area(&doc.image, area),
				client_point,
				dragging || grip.is_some(),
			)
		};
		// 枠外で画像を更新しない。
		let Some(point) = mapped else { return Ok(()) };
		// マウスの移動中は原寸画像で更新し、ボタン解放で一操作だけを確定する。
		match msg.message {
			wm::WM_LBUTTONDOWN => {
				// 既存の注釈を押したときは、先端を追加する場合を除き選択を優先する。
				if !self.adding_tips.get() && self.active().prefer_selection(point) {
					self.select(Tool::Select);
				}
				// 無効な連番を画像に置かず、番号の訂正を待つ。
				if self.active().tool == Tool::Number && !self.commit_number() {
					return Ok(());
				}
				// SAFETY: 自分の子だけを一時捕捉する。別画面への切替時は同期通知で中止する。
				unsafe { kb::SetCapture(self.canvas) };
				// SAFETY: 現在のスレッドの捕捉先を比較し、捕捉失敗時に開始しない。
				if unsafe { kb::GetCapture() } == self.canvas {
					let mut doc = self.active_mut();
					// ハンドルの押下では先端追加を解除し、注釈の大きさを変える。
					if let Some(index) = grip {
						self.adding_tips.set(false);
						doc.begin_resize(point, index);
					// 追加待ちの間は吹き出しの外側からでも先端を指定できるようにする。
					} else if self.adding_tips.get() {
						doc.begin_tip(point);
					} else {
						doc.begin(point);
						// 枠をつかんだ場合は本文を動かさず、その位置から先端を伸ばす。
						if doc.on_bubble_border(point) {
							doc.cancel();
							doc.begin_tip(point);
						}
					}
				}
			}
			wm::WM_MOUSEMOVE => {
				self.active_mut().preview(point);
				// 切り抜き中だけ表示寸法も更新し、線の移動では描画要求をまとめる。
				if self.active().tool != Tool::Crop {
					// SAFETY: UI スレッドの子の更新を予約するだけで、画像への参照は渡さない。
					unsafe { gdi::InvalidateRect(self.canvas, ptr::null(), 0) };
					return Ok(());
				}
			}
			wm::WM_LBUTTONUP if matches!(self.active().tool, Tool::Text | Tool::Bubble) => {
				let body = {
					let doc = self.active();
					doc.drag
						.as_ref()
						.and_then(|drag| model::placement(drag.start, point))
				};
				self.active_mut().cancel();
				self.release();
				// ドラッグで指定した寸法を保ち、クリックの場合のみ自動調整する。
				if let Some(rect) = body {
					self.begin_inline(
						Some((rect.left, rect.top)),
						"",
						Some((rect.right - rect.left, rect.bottom - rect.top)),
					)?;
				} else {
					self.text(Some(point))?;
				}
			}
			wm::WM_LBUTTONUP => {
				self.active_mut().finish(point);
				// 配置確定後の次の番号を入力欄にも反映する。
				if self.active().tool == Tool::Number {
					self.reset_number();
				}
				self.release();
			}
			_ => {}
		}
		self.refresh("");
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで操作番号を処理し、複数ページの保存には ui の画面設定を使います。出力失敗時も画像と履歴を保ちます。 */
	//------------------------------------------------------------------------------
	fn command(&self, id: usize, ui: &Screen) -> io::Result<()> {
		// 変換中の画像を変更せず、別のタブへの移動だけを受け付ける。
		if self.active().resizing() && !matches!(id, TABS | NEXT | PREVIOUS | THUMBNAILS) {
			return Ok(());
		}
		// 別の道具やタブへ移る場合も有効な指定を残し、未入力の場合は元の番号を維持します。
		if (matches!(id, EDIT | TABS | NEXT | PREVIOUS | THUMBNAILS)
			|| TOOLS.iter().any(|tool| *tool as usize == id))
			&& self.active().editing
			&& self.active().tool == Tool::Number
			&& self.active().drag.is_none()
		{
			self.read_number();
		}
		match id {
			THUMBNAILS => return thumbnails::choose(self, ui),
			TABS | NEXT | PREVIOUS => {
				let (index, len) = {
					let a = self.album.borrow();
					(a.current, a.pages.len())
				};
				let next = match id {
					NEXT => (index + 1) % len,
					PREVIOUS => (index + len - 1) % len,
					_ => {
						// SAFETY: 同一画面に属する標準タブの現在位置だけを照会する。
						(unsafe {
							wm::SendMessageW(
								child(self.frame.handle, TABS),
								cc::TCM_GETCURSEL,
								0,
								0,
							)
						}) as usize
					}
				};
				self.activate(next);
				return Ok(());
			}
			EDIT | DISCARD => {
				{
					let mut doc = self.active_mut();
					// 完了と破棄を区別し、破棄時にだけ編集開始前の状態へ戻す。
					if doc.editing {
						doc.end_edit(id == DISCARD);
					// 閲覧中の破棄操作で新たに編集を始めない。
					} else if id == EDIT {
						doc.start_edit(client(self.canvas))?;
					}
				}
				self.release();
				self.update_mode();
				return Ok(());
			}
			viewport::FIT | viewport::ACTUAL | viewport::IN | viewport::OUT => {
				self.zoom(id, None);
				return Ok(());
			}
			COPY | SAVE | PDF => (),
			_ if !self.active().editing => return Ok(()),
			_ => (),
		}
		// 処理中の線を出力したり、途中で道具を変えたりしない。
		if self.active().drag.is_some() && id != UNDO {
			return Ok(());
		}
		// キーボードとボタンに同じ画像を渡す。ダイアログ中は状態の借用を残さない。
		match id {
			STROKE if self.active().target_tool().has_stroke() => {
				let mut style = self.active().style();
				// メニューを取り消した場合は描画や履歴を変更しない。
				if let Some(stroke) =
					palette::choose_stroke(self.frame.handle, self.labels, style.stroke)?
				{
					style.stroke = stroke;
					self.active_mut().set_style(style);
				}
			}
			DOUBLE_ARROW | ARROW_HEAD if self.active().target_tool() == Tool::Arrow => {
				let mut style = self.active().style();
				// 両端の切り替えでは先端の形を維持する。
				if id == DOUBLE_ARROW {
					style.double_arrow = !style.double_arrow;
				// メニューで確定した形だけを反映し、取消時は元の矢印を残す。
				} else if let Some(head) =
					palette::choose_head(self.frame.handle, self.labels, style.head)?
				{
					style.head = head;
				}
				self.active_mut().set_style(style);
			}
			BOLD if matches!(self.active().target_tool(), Tool::Text | Tool::Bubble) => {
				let mut style = self.active().style();
				style.bold = !style.bold;
				self.active_mut().set_style(style);
			}
			ADD_TIP if self.active().tip_count().is_some() => {
				self.adding_tips.set(!self.adding_tips.get())
			}
			REMOVE_TIP => self.active_mut().remove_tip()?,
			REDO => {
				self.active_mut().redo();
				self.reset_number();
			}
			DELETE => self.active_mut().delete(),
			CHANGE_TEXT => self.text(None)?,
			LEFT | RIGHT | UP | DOWN => {
				let delta = match id {
					LEFT => (-1, 0),
					RIGHT => (1, 0),
					UP => (0, -1),
					_ => (0, 1),
				};
				self.active_mut().nudge(delta);
			}
			WIDTH => {
				let (tool, mut style) = {
					let doc = self.active();
					(doc.target_tool(), doc.style())
				};
				// 線幅の選択を取り消した場合は変更履歴を増やさない。
				if let Some(width) = palette::choose_width(self.frame.handle, tool, style.width)? {
					style.width = width;
					self.active_mut().set_style(style);
				}
			}
			_ if let Some(part) = palette::PARTS.into_iter().find(|p| *p as usize == id) => {
				self.active_mut().part = part;
			}
			_ if let Some((_, color)) =
				palette::COLORS.iter().find(|(button, _)| *button == id) =>
			{
				let mut doc = self.active_mut();
				let mut style = doc.style();
				*doc.part.channel(doc.target_tool(), &mut style) = *color;
				doc.set_style(style);
			}
			UNDO => {
				self.active_mut().undo();
				self.reset_number();
				self.release();
			}
			PDF => {
				self.finish_inline(true)?;
				pages::save(self, ui)?;
			}
			COPY | SAVE => {
				let image = self.active().image.clone();
				// コピーのみその場で完了する。画像の保存結果は主画面が通知する。
				if id == COPY {
					super::copy(self.frame.handle, &image)?;
					self.refresh(self.labels.capture_copied);
					return Ok(());
				}
				super::save(self.frame.handle, &image, self.labels.capture_save)?;
			}
			_ => {
				// 標準部品の無関係な通知を道具の選択に転用しない。
				let Some(tool) = TOOLS.into_iter().find(|&tool| tool as usize == id) else {
					return Ok(());
				};
				self.select(tool);
			}
		}
		self.refresh("");
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** 操作ボタンまたはキーを共通の通知番号にします。割り当てのない入力は標準操作へ渡します。 */
//------------------------------------------------------------------------------
fn command(msg: &wm::MSG) -> Option<usize> {
	// 同期クリックからの再通知と、キュー上にある操作要求を後続のマウス入力より先に処理する。
	if matches!(msg.message, frame::COMMAND | wm::WM_COMMAND) {
		return Some(msg.wParam);
	}
	// 文字通知だけを送る入力経路でも、標準の Ctrl+Z と Ctrl+Y を同じ操作へ対応付けます。
	// 通常のキー押下は消費して TranslateMessage を通さないので二重には処理されません。
	if msg.message == wm::WM_CHAR {
		return match msg.wParam {
			26 => Some(UNDO),
			25 => Some(REDO),
			_ => None,
		};
	}
	// 押下通知だけを解釈する。
	if msg.message != wm::WM_KEYDOWN {
		return None;
	}
	key_command(keys::pressed(msg.wParam))
}

//------------------------------------------------------------------------------
/** 修飾キーと仮想キーから編集操作を返します。割り当てのない組み合わせは消費しません。 */
//------------------------------------------------------------------------------
fn key_command(key: crate::shortcuts::Key) -> Option<usize> {
	// Ctrl の有無を区別し、主画面のファイル操作には渡さない。
	match key.code {
		kb::VK_ESCAPE => Some(CLOSE),
		kb::VK_0 if key.ctrl && !key.alt => Some(viewport::FIT),
		kb::VK_1 if key.ctrl && !key.alt => Some(viewport::ACTUAL),
		kb::VK_OEM_PLUS | kb::VK_ADD if key.ctrl && !key.alt => Some(viewport::IN),
		kb::VK_OEM_MINUS | kb::VK_SUBTRACT if key.ctrl && !key.alt => Some(viewport::OUT),
		kb::VK_B if key.ctrl && !key.alt && !key.shift => Some(BOLD),
		kb::VK_W if key.ctrl && !key.alt && !key.shift => Some(CLOSE),
		// Ctrl+Tab は Shift を併用した場合だけ逆順に移動する。
		kb::VK_TAB if key.ctrl && !key.alt => Some(if key.shift { PREVIOUS } else { NEXT }),
		kb::VK_Y if key.ctrl && !key.shift && !key.alt => Some(REDO),
		kb::VK_Z if key.ctrl && key.shift && !key.alt => Some(REDO),
		kb::VK_DELETE if !key.ctrl && !key.alt => Some(DELETE),
		kb::VK_F2 if !key.ctrl && !key.alt => Some(CHANGE_TEXT),
		kb::VK_Z if key.ctrl && !key.alt && !key.shift => Some(UNDO),
		kb::VK_C if key.ctrl && !key.alt && !key.shift => Some(COPY),
		kb::VK_S if key.ctrl && !key.alt && !key.shift => Some(SAVE),
		_ => None,
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドでこの編集画面と子に属する通知だけを処理した場合に真を返します。
 * 最後のタブまたはタイトルバーの閉じる操作で画面ごと解放します。編集や出力の失敗は画面内で報告して再試行を許可します。
 */
//------------------------------------------------------------------------------
pub(super) fn input(slot: &mut Option<Editor>, msg: &wm::MSG, ui: &Screen) -> bool {
	// 既に閉じた画面は処理対象から外す。
	let Some(editor) = slot.as_ref() else {
		return false;
	};
	let owner = editor.frame.handle;
	// SAFETY: 現在のスレッドの所有者と宛先の親子関係だけを調べる。
	if msg.hwnd != owner && unsafe { wm::IsChild(owner, msg.hwnd) } == 0 {
		return false;
	}
	// タブから届いた閉じる操作では通知時に指定された位置を使う。
	if msg.hwnd == owner && msg.message == frame::COMMAND && msg.wParam == tab_close::CLOSE_TAB {
		let index = msg.lParam as usize;
		let current = editor.album.borrow().current;
		// 表示中のタブを閉じる場合だけ入力を取り消し、他のタブの下書きを保つ。
		if current == index
			&& let Err(error) = editor.finish_inline(false)
		{
			editor.refresh(&format!("{} ({error})", editor.labels.capture_error));
			return true;
		}
		// 最後のタブを閉じたときだけ画面も破棄する。
		if editor.close_tab(index) {
			*slot = None;
		}
		return true;
	}
	// タブの閉じるボタンと中クリックを通常の選択処理から分ける。
	if tab_close::handles(child(owner, TABS), msg) {
		// SAFETY: この画面のタブ宛てのマウス操作だけをサブクラスへ配送します。
		unsafe {
			wm::DispatchMessageW(msg);
		}
		return true;
	}
	match editor.inline_input(msg) {
		Ok(true) => return true,
		Ok(false) => {}
		Err(error) => {
			editor.refresh(&format!("{} ({error})", editor.labels.capture_error));
			return true;
		}
	}
	// 番号欄を修正中でも履歴操作は配置済みの画像へ適用する。
	// 数字の入力中は Delete や Ctrl+C などの標準編集を入力欄に任せます。
	if msg.message == wm::WM_KEYDOWN && msg.hwnd == child(owner, NUMBER_FIELD) {
		let key = keys::pressed(msg.wParam);
		match key.code {
			kb::VK_RETURN => {
				// Enter で確定できた番号だけを表示し直す。
				if editor.commit_number() {
					editor.reset_number();
					editor.refresh("");
				}
				return true;
			}
			kb::VK_ESCAPE => {
				editor.reset_number();
				// SAFETY: 編集中の画面内で入力フォーカスだけを戻します。
				unsafe {
					kb::SetFocus(editor.canvas);
				}
				editor.refresh("");
				return true;
			}
			kb::VK_A if key.ctrl => {
				// SAFETY: 上で所有する番号欄との一致を確認済みです。
				unsafe {
					wm::SendMessageW(msg.hwnd, cc::EM_SETSEL, 0, -1);
				}
				return true;
			}
			kb::VK_DELETE | kb::VK_C => {
				// SAFETY: 所有する入力欄に元のキーメッセージを一度だけ配送します。
				unsafe {
					wm::TranslateMessage(msg);
					wm::DispatchMessageW(msg);
				}
				return true;
			}
			_ => {}
		}
	}
	// 表示位置や倍率の操作に使った入力を編集コマンドへ渡さない。
	if editor.navigate(msg) {
		return true;
	}
	// マウスと共通コマンドを分け、ほかの通知は一度だけ OS に渡す。
	let result = if msg.hwnd == editor.canvas
		&& matches!(
			msg.message,
			wm::WM_LBUTTONDOWN
				| wm::WM_LBUTTONDBLCLK
				| wm::WM_MOUSEMOVE
				| wm::WM_LBUTTONUP
				| wm::WM_RBUTTONDOWN
		) {
		editor.mouse(msg)
	// 画面の拡縮後は画像の表示範囲に合わせて寸法表示を更新する。
	} else if msg.message == frame::RESIZE && msg.hwnd == owner {
		editor.refresh("");
		Ok(())
	// 注釈の選択中は方向キーでその注釈を移動する。
	} else if msg.message == wm::WM_KEYDOWN
		&& editor.active().editing
		&& editor.active().selection().is_some()
		&& let Some(id) = match msg.wParam as u16 {
			kb::VK_LEFT => Some(LEFT),
			kb::VK_RIGHT => Some(RIGHT),
			kb::VK_UP => Some(UP),
			kb::VK_DOWN => Some(DOWN),
			_ => None,
		} {
		editor.command(id, ui)
	// ボタンとショートカットのどちらからでも同じ編集操作を実行する。
	} else if let Some(id) = command(msg) {
		// キー長押しで取消直後の画面まで閉じたり、保存を繰り返したりしない。
		if msg.message == wm::WM_KEYDOWN && msg.lParam & (1 << 30) != 0 {
			return true;
		}
		// ウィンドウ全体を閉じる要求では残りのタブも解放する。
		if id == CLOSE_ALL {
			*slot = None;
			return true;
		}
		// ドラッグ中の Esc はその操作だけを取り消す。
		if id == CLOSE {
			let escape = msg.message == wm::WM_KEYDOWN && msg.wParam == usize::from(kb::VK_ESCAPE);
			let cancelled =
				escape && (editor.adding_tips.replace(false) | editor.active_mut().cancel());
			// 取消時にも捕捉を外し、未編集の領域を戻す。
			if cancelled {
				editor.release();
				editor.refresh("");
			// 取消対象のドラッグがなければ Esc で画像を保ったまま閲覧に戻る。
			} else if escape && editor.active().editing {
				editor.active_mut().end_edit(false);
				editor.update_mode();
			} else {
				let index = editor.album.borrow().current;
				// 最後の画像を閉じたときに編集画面の所有権を手放す。
				if editor.close_tab(index) {
					*slot = None;
				}
			}
			return true;
		}
		editor.command(id, ui)
	} else {
		// SAFETY: 同一スレッドで取得した通知を、所有する有効な画面と子へ同期配送する。
		unsafe {
			// Tab 移動などの標準操作で処理されなかったものだけを個別に配送する。
			if wm::IsDialogMessageW(owner, msg) == 0 {
				wm::TranslateMessage(msg);
				wm::DispatchMessageW(msg);
			}
		}
		Ok(())
	};
	// 再試行できるよう、失敗した処理の情報を画像と同じ画面に残す。
	let drawing_error = editor.active_mut().error.take();
	// 操作と描画が両方失敗した場合は操作の原因を先に示す。
	if let Some(error) = result.err().or(drawing_error) {
		editor.refresh(&format!("{} ({error})", editor.labels.capture_error));
	}
	true
}

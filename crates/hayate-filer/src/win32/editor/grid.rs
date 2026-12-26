//------------------------------------------------------------------------------
/*!
 * - ファイル: grid.rs
 * - 概要: 行番号とルーラーを備えたテキスト表示面を描画します
 * - バージョン: 01.18.00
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

use super::{
	font, frame,
	model::{Point, next, width},
	session::{View, gutter_columns, text_columns},
	symbols::Tone,
};
use crate::win32::theme;
use std::{
	cell::{Cell, RefCell},
	io,
	ops::Range,
	ptr::null,
	rc::Rc,
};
use windows_sys::Win32::{
	Foundation::{HWND, POINT, RECT},
	Graphics::Gdi as g,
	UI::{
		Controls as cc,
		Input::{Ime, KeyboardAndMouse as kb},
		Shell, WindowsAndMessaging as wm,
	},
};

/// スクロール通知を所有ループへ配送します
pub(super) const SCROLL: u32 = wm::WM_APP + 92;
/// IME 確定文字を含む UTF-16 入力です
pub(super) const CHARACTER: u32 = wm::WM_APP + 93;
/// フォーカス変更通知です
pub(super) const FOCUS: u32 = wm::WM_APP + 94;
/// 検索画面の色指定と本文の強調に共通の色数です
pub(super) const MARK_COUNT: usize = 5;

/// 一回の描画に使う COLORREF 値です。表示データと分け、テーマ変更直後の再描画で切り替えます
pub(super) struct Palette {
	/// 本文と検索候補の文字色です
	pub(super) text: u32,
	/// 黄、緑、青、桃、橙の順に検索候補と本文で共有する背景色です
	pub(super) marks: [u32; MARK_COUNT],
	/// 本文と行末より後ろの余白です
	background: u32,
	/// 行番号欄の背景です
	gutter: u32,
	/// 行番号欄の現在行です
	current_number: u32,
	/// 行番号の文字色です
	number: u32,
	/// ルーラーの背景です
	ruler: u32,
	/// ルーラーの文字色です
	column: u32,
	/// ルーラーの短い目盛りです
	tick: u32,
	/// 操作中の行の背景です
	current: u32,
	/// 比較で異なる行の左右の背景です
	difference: [u32; 2],
	/// 現在行にも残す左右の差分表示です
	stripe: [u32; 2],
	/// 太字の予約語です
	keyword: u32,
	/// 通常コメントとドキュメントコメントです
	comment: u32,
	/// XML のタグ名と属性名です
	xml_name: u32,
	/// XML の山括弧や等号です
	xml_delimiter: u32,
	/// 文字列と XML の属性値です
	literal: u32,
	/// 文字と行末以降の空欄に共通の選択色です
	selection: u32,
	/// 対応する括弧を示す背景色です
	pair: u32,
	/// 検索結果と選択が重なった箇所を示す下線です
	underline: u32,
	/// 通常の空白記号です
	space: u32,
	/// 選択中の空白記号です
	selected_space: u32,
	/// 本文とルーラーに重ねるカーソルです
	caret: u32,
}

impl Palette {
	//------------------------------------------------------------------------------
	/** dark の示す配色を取得します。検索の色番号や構文の分類は変更しません */
	//------------------------------------------------------------------------------
	pub(super) fn new(dark: bool) -> Self {
		// 標準の配色を維持し、暗い背景では文字と重なっても読める明度に変える
		if dark {
			Self {
				text: theme::TEXT,
				marks: [0x11556a, 0x3c6324, 0xa14c36, 0x563980, 0x264482],
				background: theme::BASE,
				gutter: theme::PANEL,
				current_number: 0x664b31,
				number: 0xedcbad,
				ruler: 0x403630,
				column: 0xffd9b6,
				tick: 0xac9583,
				current: 0x503824,
				difference: [0x342945, 0x323c20],
				stripe: [0x9084ff, 0x97d970],
				keyword: 0xffffff,
				comment: 0x9bd980,
				literal: 0x9090ff,
				xml_name: 0xffa1ee,
				xml_delimiter: 0xead975,
				pair: 0x776000,
				selection: theme::SELECT,
				underline: 0xffd9b1,
				space: 0x968679,
				selected_space: 0xecd8c8,
				caret: 0xffd3a8,
			}
		} else {
			Self {
				text: 0x302820,
				marks: [0x76e9ff, 0x9ef2aa, 0xffd69c, 0xd6b1ff, 0x8ec1ff],
				pair: 0xe8eb69,
				background: 0xffffff,
				gutter: 0xf4f2ef,
				current_number: 0xe8d3b4,
				number: 0x875731,
				ruler: 0xeee8e0,
				column: 0x735132,
				tick: 0xab9680,
				current: 0xffedd7,
				difference: [0xe9e6ff, 0xe3f8df],
				stripe: [0x4144c7, 0x368329],
				keyword: 0x100c08,
				comment: 0x388020,
				literal: 0x2525d0,
				xml_name: 0xb0129c,
				xml_delimiter: 0x806800,
				selection: 0xb96117,
				underline: 0xb96117,
				space: 0xb3aaa2,
				selected_space: 0xe4daca,
				caret: 0x902600,
			}
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 文字枠の左上を原点として、小さな目印の矩形を順に渡します。
 * タブは山形、半角空白は下端の浅い U 字、全角空白は中央の点線の四角で示します
 */
//------------------------------------------------------------------------------
fn space_mark(ch: char, dx: i32, dy: i32, mut bar: impl FnMut(i32, i32, i32, i32)) {
	let unit = (dx / 6).clamp(1, 3);
	match ch {
		'\t' => {
			// 上下と中央の三点でタブの進行方向を示す小さな山形を作る
			for y in -1i32..=1 {
				bar((2 - y.abs()) * unit, dy / 2 + y * unit, unit, unit);
			}
		}
		'　' => {
			// 全角の中央に一辺を半角幅程度にした中空の点線を置く。四隅は一度だけ描く
			let radius = ((dx + unit) / (2 * unit)).max(1);
			let edge = radius * unit;
			let center_x = (2 * dx - unit) / 2;
			let center_y = (dy - unit) / 2;
			// 四角の一辺の両端を含め、点を置く位置を中心からの距離で決める
			for n in -radius..=radius {
				let offset = n * unit;
				// 角を起点に一つおきに描き、全角空白を中空の点線で表す
				if (n + radius) % 2 == 0 {
					// 向かい合う辺に同じ間隔で点を並べる
					for sign in [-1, 1] {
						bar(center_x + offset, center_y + sign * edge, unit, unit);
						// 四隅は上下の辺で描くため、左右の辺では重ねない
						if n.abs() != radius {
							bar(center_x + sign * edge, center_y + offset, unit, unit);
						}
					}
				}
			}
		}
		' ' => {
			let width = dx;
			// 狭い書体でも右端を空け、続く半角空白と線がつながらないようにする
			let inset = (width / 4).min((width - 4).max(0));
			let right = (width - (width / 4).max(1)).max(unit);
			let bottom = dy - 2 * unit;
			bar(inset, bottom, right - inset, unit);
			let height = (width / 4).max(unit);
			bar(inset, bottom - height, unit, height);
			bar(right - unit, bottom - height, unit, height);
		}
		_ => {}
	}
}

/// 編集位置と同じ固定格子上に描画します
#[derive(Clone)]
struct Image {
	/// Notes 本文上で最後に追跡したクライアント座標です
	hover: Option<isize>,
	/// 本文と同じ寸法で描く予約語用の太字です
	bold: Option<Rc<font::Bold>>,
	/// 表示内容の不変スナップショットです
	view: Rc<View>,
	/// 左右どちらかの番号です
	side: usize,
	/// 行高と半角幅です
	unit: (i32, i32),
	/// 行番号欄の幅です
	margin: i32,
	/// 不可視文字の表示設定です
	spaces: bool,
	/// 縦横の表示可能数です
	size: Point,
	/// 縦横スクロールの最終位置です
	last: Point,
}

/// 捕捉中のつまみの軸と、押した位置に対応する移動範囲です
#[derive(Clone, Copy)]
struct Thumb {
	/// 操作を始めた編集欄です
	window: HWND,
	/// 縦バーの場合は真です
	vertical: bool,
	/// つまみを先頭に置いたときのポインターのクライアント座標です
	origin: i32,
	/// 矢印とつまみを除いた移動可能なピクセル数です
	travel: i32,
	/// 押下時の最終行または最終桁の位置です
	limit: usize,
	/// 押しただけでは丸め誤差で移動しないように直前の位置を保持します
	previous: i32,
}

/// 画像の移動量と対象をドラッグ開始時の表示に固定します
struct Sizing {
	/// 捕捉した本文です
	h: HWND,
	/// 変更の対象ページです
	path: std::path::PathBuf,
	/// ノートの論理行です
	row: usize,
	/// 競合検査用の画像行です
	line: String,
	/// 画面上の左上です
	origin: (i32, i32),
	/// 開始時の画像寸法です
	size: (i32, i32),
	/// 開始時のマウスの横位置です
	start: i32,
	/// ドラッグ中の表示幅です
	width: i32,
}

thread_local! {
	/// 本文画像のドラッグ中だけ保持します
	static SIZING:RefCell<Option<Sizing>>=const{RefCell::new(None)};

	/// マウスを捕捉する編集欄は UI スレッドで一つだけです
	static THUMB: Cell<Option<Thumb>> = const { Cell::new(None) };
	/// 標準追跡ループで発生した矢印とページ送りを対象の軸ごとに集約します
	static TRACK: Cell<Option<(HWND, bool, usize)>> = const { Cell::new(None) };
	/// UI スレッド上の各コントロールが描画するスナップショットです
	static IMAGES:RefCell<Vec<(HWND,Image)>>=const{RefCell::new(Vec::new())};
}

//------------------------------------------------------------------------------
/** 符号付きのクライアント座標または画面座標から指定軸の値を取り出します */
//------------------------------------------------------------------------------
fn axis(lp: isize, vertical: bool) -> i32 {
	// 縦方向は上位ワードを使い、負の座標も符号付きで復元する
	(if vertical { lp >> 16 } else { lp }) as i16 as i32
}

//------------------------------------------------------------------------------
/** バーの移動距離を文書内の位置へ変換します。範囲外は両端に固定します */
//------------------------------------------------------------------------------
fn thumb_position(pixel: i32, travel: i32, limit: usize) -> usize {
	(pixel.clamp(0, travel) as u128 * limit as u128 / travel as u128) as usize
}

//------------------------------------------------------------------------------
/** 画面座標がつまみ上なら同じ子で捕捉し、寸法取得や捕捉に失敗したら標準操作に委ねます */
//------------------------------------------------------------------------------
fn begin_thumb(window: HWND, vertical: bool, lp: isize, limit: usize) -> bool {
	let mut bar = wm::SCROLLBARINFO {
		cbSize: size_of::<wm::SCROLLBARINFO>() as u32,
		..Default::default()
	};
	// 押した側のバーからつまみの寸法を得る
	let id = if vertical {
		wm::OBJID_VSCROLL
	} else {
		wm::OBJID_HSCROLL
	};
	let mut point = POINT {
		x: axis(lp, false),
		y: axis(lp, true),
	};
	// SAFETY: 所有スレッド上の編集欄を指定し、同期呼び出しに有効な出力先を渡します
	unsafe {
		// 移動範囲や押下位置を確定できないときは標準の操作に任せる
		if limit == 0
			|| wm::GetScrollBarInfo(window, id, &mut bar) == 0
			|| g::ScreenToClient(window, &mut point) == 0
		{
			return false;
		}
		let rect = bar.rcScrollBar;
		// 対象の軸でバーの両端と押下位置をそろえて移動量を測る
		let (start, end, previous) = if vertical {
			(rect.top, rect.bottom, point.y)
		} else {
			(rect.left, rect.right, point.x)
		};
		let travel = end - start - 2 * bar.dxyLineButton - (bar.xyThumbBottom - bar.xyThumbTop);
		// つまみ以外の押下や移動余地のない場合にドラッグを始めない
		if travel <= 0
			|| !(bar.xyThumbTop..bar.xyThumbBottom).contains(&(axis(lp, vertical) - start))
		{
			return false;
		}
		kb::SetCapture(window);
		// 移動と解放を追跡できることを確認してから開始位置を記録する
		if kb::GetCapture() != window {
			return false;
		}
		THUMB.set(Some(Thumb {
			window,
			vertical,
			previous,
			travel,
			limit,
			origin: previous - (bar.xyThumbTop - bar.dxyLineButton),
		}));
		true
	}
}

//------------------------------------------------------------------------------
/** 本文の選択ドラッグよりスクロール操作を優先するため、捕捉元を確認します */
//------------------------------------------------------------------------------
pub(super) fn tracking(window: HWND) -> bool {
	THUMB.get().is_some_and(|thumb| thumb.window == window)
}

//------------------------------------------------------------------------------
/** 現在の描画情報を借用を残さず取得します */
//------------------------------------------------------------------------------
fn image(h: HWND) -> Option<Image> {
	IMAGES.with_borrow(|v| v.iter().find(|p| p.0 == h).map(|p| p.1.clone()))
}

//------------------------------------------------------------------------------
/** UI スレッドの子に描画とスクロール処理を関連付けます */
//------------------------------------------------------------------------------
pub(super) fn init(h: HWND) -> io::Result<()> {
	// SAFETY: 生存している自画面の子だけに静的な手続きを登録する
	frame::check(unsafe { Shell::SetWindowSubclass(h, Some(proc), 1, 0) })
}

//------------------------------------------------------------------------------
/** UI 所有の h の本文書体で本文の表示行数と行番号を含む全桁数を返します。計測失敗時は文字高 px を使います */
//------------------------------------------------------------------------------
pub(super) fn dimensions(h: HWND, px: i32) -> Point {
	visible(h, units(h, px))
}

//------------------------------------------------------------------------------
/** h の表示領域から格子の行高 dy と桁幅 dx でルーラーを除く行数と行番号を含む全桁数を求めます */
//------------------------------------------------------------------------------
fn visible(h: HWND, (dy, dx): (i32, i32)) -> Point {
	let mut r = RECT::default();
	// SAFETY: 子の寸法を同期取得し、失敗時は最小の表示領域にする
	unsafe {
		wm::GetClientRect(h, &mut r);
	}
	(
		(r.bottom / dy - 1).max(1) as usize,
		(r.right / dx).max(1) as usize,
	)
}

//------------------------------------------------------------------------------
/** 本文と表の入力欄で使うカーソル幅を行高 dy に合わせ、最低 3 ピクセル確保します */
//------------------------------------------------------------------------------
pub(super) fn caret_width(dy: i32) -> i32 {
	((dy + 3) / 6).clamp(3, 8)
}

//------------------------------------------------------------------------------
/** 子 h が借用するフォントの行高と半角幅を実測し、失敗時は文字高 px から正の寸法を返します */
//------------------------------------------------------------------------------
pub(super) fn units(h: HWND, px: i32) -> (i32, i32) {
	// SAFETY: 本文の所有スレッド内でのみ参照し、書体を切り替える前に計測を終える
	let handle = unsafe { wm::SendMessageW(h, wm::WM_GETFONT, 0, 0) } as g::HFONT;
	font::metrics(handle).unwrap_or((px.max(1), (px / 2 + 1).max(1)))
}

//------------------------------------------------------------------------------
/**
 * 有限の選択範囲 selection から行末 end 以降で表示中の部分を切り出します。
 * left は先頭表示桁、columns は表示桁数です。表示範囲外や改行を含む通常選択は None を返します
 */
//------------------------------------------------------------------------------
fn selected_tail(
	selection: Option<&Range<usize>>,
	end: usize,
	left: usize,
	columns: usize,
) -> Option<Range<usize>> {
	let range = selection.filter(|span| span.end != usize::MAX)?;
	let start = range.start.max(end).max(left);
	let stop = range.end.min(left.saturating_add(columns));
	(start < stop).then_some(start..stop)
}

//------------------------------------------------------------------------------
/** ポインター座標を文書位置に変換します。cell が真ならクリックした文字、それ以外は最寄りの境界を返します */
//------------------------------------------------------------------------------
pub(super) fn point(h: HWND, lp: isize, cell: bool) -> Option<Point> {
	let p = image(h)?;
	let x = lp as i16 as i32;
	let y = (lp >> 16) as i16 as i32;
	let (dy, dx) = p.unit;
	Some((
		p.view
			.layout
			.line(p.view.origin.0 + (y / dy - 1).max(0) as usize),
		// 単語の選択には押した文字の桁、挿入位置には近い文字境界を使う
		p.view.origin.1 + ((x - p.margin + if cell { 0 } else { dx / 2 }) / dx).max(0) as usize,
	))
}

//------------------------------------------------------------------------------
/** 本文 h の論理行 row とセル番号 cell から本文内の入力矩形を返します。画面外は対象にしません */
//------------------------------------------------------------------------------
pub(super) fn cell_rect(h: HWND, row: usize, cell: usize) -> Option<RECT> {
	let p = image(h)?;
	let dy = p.unit.0;
	let (table, geo) = p.view.layout.table(row)?;
	let (left, top, right, bottom) = geo.bounds(cell, table)?;
	let offset = (p.view.layout.screen(row) as i64 - p.view.origin.0 as i64 + 1) * i64::from(dy);
	let y = i32::try_from(offset).ok()?;
	let mut client = RECT::default();
	// SAFETY: UI が所有する本文のクライアント領域をローカル変数に読み取る
	unsafe { wm::GetClientRect(h, &mut client) };
	let r = RECT {
		left: p.margin + left + 1,
		top: (y.checked_add(top)? + 1).max(dy),
		right: (p.margin + right - 1).min(client.right),
		bottom: (y.checked_add(bottom)? - 1).min(client.bottom),
	};
	(r.right - r.left >= 8 && r.bottom - r.top >= dy).then_some(r)
}

//------------------------------------------------------------------------------
/** スクロールを補正し、表の中だけ論理行とセル番号を返します */
//------------------------------------------------------------------------------
pub(super) fn table_at(h: HWND, lp: isize) -> Option<(usize, usize)> {
	hit_table(&image(h)?, lp)
}

//------------------------------------------------------------------------------
/** 表示中の本文の座標から表のセルを調べ、余白なら None を返します */
//------------------------------------------------------------------------------
fn hit_table(p: &Image, lp: isize) -> Option<(usize, usize)> {
	let (dy, _) = p.unit;
	let x = lp as i16 as i32 - p.margin;
	let y = (lp >> 16) as i16 as i32 - dy;
	if x < 0 || y < 0 {
		return None;
	}
	let screen = p.view.origin.0 + (y / dy) as usize;
	let line = p.view.layout.line(screen);
	let (_, geo) = p.view.layout.table(line)?;
	Some((
		line,
		geo.hit(
			x,
			((screen - p.view.layout.screen(line)) as i32) * dy + y % dy,
		)?,
	))
}
//------------------------------------------------------------------------------
/** Notes 本文のポインター位置を記録し、対象セルが変わった場合だけ枠を描き直します */
//------------------------------------------------------------------------------
pub(super) fn hover_cell(h: HWND, pos: Option<isize>) {
	let Some((old, new, start)) = IMAGES.with_borrow_mut(|images| {
		let (_, p) = images.iter_mut().find(|v| v.0 == h)?;
		let old = p.hover.and_then(|lp| hit_table(p, lp));
		let new = pos.and_then(|lp| hit_table(p, lp));
		let start = p.hover.is_none() && new.is_some();
		p.hover = pos.filter(|_| new.is_some());
		Some((old, new, start))
	}) else {
		return;
	};
	if old == new {
		return;
	}
	// SAFETY: 本文の借用を解除してから同じ UI スレッドで離脱を登録し、可視矩形だけ再描画する
	unsafe {
		if start {
			let mut track = kb::TRACKMOUSEEVENT {
				cbSize: size_of::<kb::TRACKMOUSEEVENT>() as u32,
				dwFlags: kb::TME_LEAVE,
				hwndTrack: h,
				dwHoverTime: 0,
			};
			kb::TrackMouseEvent(&mut track);
		}
		for (row, index) in [old, new].into_iter().flatten() {
			if let Some(r) = cell_rect(h, row, index) {
				g::InvalidateRect(h, &r, 0);
			}
		}
	}
}

//------------------------------------------------------------------------------
/** 表示済み画像の上を押した場合に限り、対応する論理行とプレビュー番号を返します */
//------------------------------------------------------------------------------
pub(super) fn picture_at(h: HWND, lp: isize) -> Option<(usize, usize)> {
	let p = image(h)?;
	let (dy, _) = p.unit;
	let x = lp as i16 as i32 - p.margin;
	let y = (lp >> 16) as i16 as i32 - dy;
	if x < 0 || y < 0 {
		return None;
	}
	let mut rect = RECT::default();
	// SAFETY: 同じ UI スレッドで管理中の本文領域の寸法を取得する
	if unsafe { wm::GetClientRect(h, &mut rect) } == 0 {
		return None;
	}

	p.view.pictures.iter().enumerate().find_map(|(i, pic)| {
		let (w, height) = pic.extent(rect.right - p.margin, dy);
		let top = (pic.start() as i64 - p.view.origin.0 as i64) * dy as i64;
		(x < w && (top..top + height as i64).contains(&(y as i64)))
			.then(|| (p.view.layout.line(pic.start()), i))
	})
}

//------------------------------------------------------------------------------
/** 選択中の画像の右端だけでドラッグを始め、解放時に一度だけ編集を送ります。Esc と捕捉喪失では保存しません */
//------------------------------------------------------------------------------
pub(super) fn resize_picture(e: &mut super::Editor, msg: &wm::MSG) -> bool {
	let h = e.win.h(0);
	let x = msg.lParam as i16 as i32;
	let active = SIZING.with_borrow(|v| v.as_ref().is_some_and(|s| s.h == h));
	if active {
		let cancel = matches!(
			msg.message,
			wm::WM_KEYDOWN | wm::WM_CLOSE | wm::WM_RBUTTONDOWN | frame::COMMAND | wm::WM_SIZE
		);
		if !cancel && !matches!(msg.message, wm::WM_MOUSEMOVE | wm::WM_LBUTTONUP) {
			return msg.message == wm::WM_MOUSEWHEEL;
		}
		let mut r = RECT::default();
		// SAFETY: 捕捉中の本文から幅だけを取得し、画面に再描画を要求する
		unsafe {
			wm::GetClientRect(h, &mut r);
			g::InvalidateRect(h, null(), 0);
		}
		let result = SIZING.with_borrow_mut(|slot| {
			let s = slot.as_mut()?;
			let limit = (r.right - s.origin.0).clamp(1, 32768);
			s.width = (s.size.0 + x - s.start).clamp(16.min(s.size.0).min(limit), limit);
			if cancel || msg.message == wm::WM_LBUTTONUP {
				slot.take()
			} else {
				None
			}
		});
		// SAFETY: 借用解放後に自分の捕捉だけを解除する。カーソルはシステム所有
		unsafe {
			if let Some(s) = result {
				if kb::GetCapture() == h {
					kb::ReleaseCapture();
					if !cancel && s.width != s.size.0 {
						e.send(super::Action::ResizePicture(
							s.path,
							s.row,
							s.line,
							s.width as usize,
						));
					}
				}
			} else {
				wm::SetCursor(wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_SIZEWE));
			}
		}
		return !cancel || msg.message == wm::WM_KEYDOWN && msg.wParam == kb::VK_ESCAPE as usize;
	}
	if msg.hwnd != h
		|| !matches!(msg.message, wm::WM_LBUTTONDOWN | wm::WM_MOUSEMOVE)
		|| e.drag.is_some()
		|| e.cutting
	{
		return false;
	}
	let Some((row, index)) = picture_at(h, msg.lParam) else {
		return false;
	};
	let Some(p) = image(h) else {
		return false;
	};
	let Some(page) = p.view.pages.first().filter(|page| page.writable) else {
		return false;
	};
	let Some(line) = page
		.lines
		.get(row.saturating_sub(p.view.layout.line(p.view.origin.0)))
	else {
		return false;
	};
	if !line.selection.as_ref().is_some_and(|r| !r.is_empty()) {
		return false;
	}
	let pic = &p.view.pictures[index];
	let mut r = RECT::default();
	// SAFETY: 入力元の本文のクライアント幅に限り寸法を算出する
	unsafe {
		wm::GetClientRect(h, &mut r);
	}
	let size = pic.extent(r.right - p.margin, p.unit.0);
	if x < p.margin + size.0 - 10.min(size.0) {
		return false;
	}
	// SAFETY: UI スレッドで同じ本文を捕捉し、解放・取り消しまで対象を保持する
	unsafe {
		wm::SetCursor(wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_SIZEWE));
		if msg.message == wm::WM_LBUTTONDOWN {
			e.click = None;
			kb::SetCapture(h);
			if kb::GetCapture() == h {
				let top = (pic.start() as i64 - p.view.origin.0 as i64 + 1) * p.unit.0 as i64;
				SIZING.replace(Some(Sizing {
					h,
					path: page.path.clone(),
					row,
					line: line.text.clone(),
					origin: (p.margin, top as i32),
					size,
					start: x,
					width: size.0,
				}));
			}
		}
	}
	true
}

//------------------------------------------------------------------------------
/**
 * UI 所有の h で view の side 側を表示し、両軸のスクロール範囲を更新します。
 * px は計測失敗時の文字高、spaces は空白類の可視化指定です。画像は表示更新まで保持します
 */
//------------------------------------------------------------------------------
pub(super) fn show(
	h: HWND,
	view: Rc<View>,
	side: usize,
	px: i32,
	spaces: bool,
	bold: Option<Rc<font::Bold>>,
) {
	let unit = units(h, px);
	let (height, columns) = visible(h, unit);
	let rows = view.pages.iter().map(|p| p.total).max().unwrap_or_default();
	let size = (height, text_columns(columns, rows));
	let cols = view
		.pages
		.iter()
		.flat_map(|p| p.lines.iter())
		.map(|l| width(&l.text, view.tab))
		.max()
		.unwrap_or_default();
	let last = (
		view.layout.screen(rows).saturating_sub(size.0),
		(cols + 1).saturating_sub(size.1).max(view.origin.1),
	);
	let margin = unit.1 * gutter_columns(rows) as i32;
	let origin = view.origin;
	let mut im = Image {
		hover: None,
		bold,
		view,
		side,
		unit,
		size,
		margin,
		spaces,
		last,
	};
	IMAGES.with_borrow_mut(|v| {
		im.hover = v.iter().find(|p| p.0 == h).and_then(|p| p.1.hover);
		v.retain(|p| p.0 != h);
		v.push((h, im.clone()));
	});
	// 表示位置と一画面分の範囲を縦横それぞれのバーに反映する
	for (bar, max, pos, page) in [
		(wm::SB_VERT, last.0, origin.0, size.0),
		(wm::SB_HORZ, last.1, origin.1, size.1),
	] {
		let scale = max.min(1_000_000_000);
		let info = wm::SCROLLINFO {
			cbSize: size_of::<wm::SCROLLINFO>() as u32,
			fMask: wm::SIF_PAGE | wm::SIF_RANGE | wm::SIF_POS | wm::SIF_DISABLENOSCROLL,
			nMax: (scale + page - 1) as i32,
			nPage: page as u32,
			nPos: (pos as u128 * scale as u128 / max.max(1) as u128) as i32,
			..Default::default()
		};
		// SAFETY: 子の所有スレッドが初期化済みの情報を同期送信する
		unsafe {
			cc::SetScrollInfo(h, bar, &info, 1);
		}
	}
	// SAFETY: 所有中の編集欄だけを更新する
	unsafe {
		g::InvalidateRect(h, null(), 0);
	}
	im.ime(h);
}

impl Image {
	//------------------------------------------------------------------------------
	/** IME の変換中表示をカーソル付近に配置し、取得したコンテキストを返します */
	//------------------------------------------------------------------------------
	fn ime(&self, h: HWND) {
		// 文書の準備前は変換位置を決められないため変更しない
		let Some(page) = self.view.pages.get(self.side) else {
			return;
		};
		let (dy, dx) = self.unit;
		// SAFETY: フォーカスのある子で取得した入力コンテキストを同じ子へ返す
		unsafe {
			// 比較の反対側の表示更新で入力中の変換位置を動かさない
			if kb::GetFocus() != h {
				return;
			}
			let ctx = Ime::ImmGetContext(h);
			// コンテキストを取得できた場合だけ変換位置を指定して借用を終える
			if !ctx.is_null() {
				let form = Ime::COMPOSITIONFORM {
					dwStyle: Ime::CFS_POINT,
					ptCurrentPos: POINT {
						x: self.margin
							+ page
								.pos
								.1
								.saturating_sub(self.view.origin.1)
								.min(self.size.1) as i32
								* dx,
						y: (1 + self
							.view
							.layout
							.screen(page.pos.0)
							.saturating_sub(self.view.origin.0)
							.min(self.size.0)) as i32
							* dy,
					},
					..Default::default()
				};
				Ime::ImmSetCompositionWindow(ctx, &form);
				Ime::ImmReleaseContext(h, ctx);
			}
		}
	}
	//------------------------------------------------------------------------------
	/** 借用した dc の領域 r に現在の配色で本文、行番号、行末以降を含む選択、検索色、ルーラーを描画します */
	//------------------------------------------------------------------------------
	fn draw(&self, dc: g::HDC, r: RECT) {
		let (dy, dx) = self.unit;
		let left = self.margin;
		let origin = self.view.origin;
		let paint = |x: i32, y: i32, w: i32, height: i32, bg: u32, fg: u32, text: &str| {
			let rect = RECT {
				left: x,
				top: y,
				right: x + w,
				bottom: y + height,
			};
			let s: Vec<_> = text.encode_utf16().collect();
			// SAFETY: 描画中の DC に、同期呼び出し中だけ有効な文字列と矩形を渡す
			unsafe {
				g::SetBkColor(dc, bg);
				g::SetTextColor(dc, fg);
				g::ExtTextOutW(
					dc,
					x,
					y,
					g::ETO_OPAQUE | g::ETO_CLIPPED,
					&rect,
					s.as_ptr(),
					s.len() as u32,
					null(),
				);
			}
		};
		let dark = theme::dark();
		let palette = Palette::new(dark);
		paint(0, 0, r.right, r.bottom, palette.background, 0, "");
		paint(0, 0, left, r.bottom, palette.gutter, 0, "");
		// 比較の片側が未読込でも本文と行番号の背景は描く
		let Some(page) = self.view.pages.get(self.side) else {
			return;
		};
		paint(0, 0, r.right, dy, palette.ruler, palette.column, " Ln");
		// 可視範囲にある桁だけを現在の横スクロール位置に合わせる
		for i in 0..=self.size.1 {
			let col = i + origin.1;
			let x = left + i as i32 * dx;
			// 十桁ごとの数字と中間の短い目盛りを区別する
			if col.is_multiple_of(10) {
				paint(
					x,
					0,
					dx * 6,
					dy,
					palette.ruler,
					palette.column,
					&col.to_string(),
				);
			// 十桁ごとの数字の中間に短い目盛りを入れる
			} else if col.is_multiple_of(5) {
				paint(x, dy - 5, 1, 5, palette.tick, 0, "");
			}
		}
		// 表示対象行の先頭から本文、選択、カーソルの順に描画する
		for (j, line) in page.lines.iter().enumerate() {
			let row = self.view.layout.line(origin.0) + j;
			let screen = self.view.layout.screen(row);
			let y = (screen.saturating_sub(origin.0) + 1) as i32 * dy;
			if let Some((table, geo)) = self.view.layout.table(row) {
				let top = y - origin.0.saturating_sub(screen) as i32 * dy;
				table.draw(
					dc,
					geo,
					(left, top),
					(dy, dx),
					windows_sys::Win32::Foundation::RECT {
						left,
						top: dy,
						right: r.right,
						bottom: r.bottom,
					},
				);
				if line.selection.as_ref().is_some_and(|r| !r.is_empty()) {
					paint(
						left,
						y,
						3,
						(top + geo.height()).min(r.bottom) - y,
						palette.selection,
						palette.selected_space,
						"",
					);
				}
				continue;
			}
			if let Some(pic) = self.view.pictures.iter().find(|p| p.start() == screen) {
				pic.draw(dc, origin.0, left, y, dy, r.right - left);
				if line
					.selection
					.as_ref()
					.is_some_and(|range| !range.is_empty())
				{
					let (w, height) = pic.extent(r.right - left, dy);
					let bottom =
						(y + height - origin.0.saturating_sub(screen) as i32 * dy).min(r.bottom);
					let high = bottom - y;
					if high > 0 {
						let edge = |x, y, w, h| {
							paint(x, y, w, h, palette.selection, palette.selected_space, "")
						};
						edge(left, y, w, 2.min(high));
						edge(left, bottom - 2.min(high), w, 2.min(high));
						edge(left, y, 2.min(w), high);
						edge(left + w - 2.min(w), y, 2.min(w), high);
						let grip = 10.min(w).min(high);
						edge(left + w - grip, bottom - grip, grip, grip);
					}
				}
				continue;
			}
			let active = row == page.pos.0 && self.view.active == self.side;
			// 操作中の行では背景に現在行を優先し、差分は左端にも示す
			let bg = if active {
				palette.current
			// 現在行以外の相違行には比較する側に応じた背景色を使う
			} else if line.changed {
				palette.difference[self.side]
			} else {
				palette.background
			};
			paint(left, y, r.right - left, dy, bg, palette.text, "");
			let label = (row + 1).to_string();
			let label_x = (left - dx * (label.len() as i32 + 1)).max(0);
			// 現在行は行番号欄でも判別できるようにする
			let number_bg = if active {
				palette.current_number
			} else {
				palette.gutter
			};
			paint(
				label_x,
				y,
				left - label_x,
				dy,
				number_bg,
				palette.number,
				&label,
			);
			// 行全体が選択されていても左右の差分を見失わないようにする
			if line.changed {
				paint(left - 4, y, 3, dy, palette.stripe[self.side], 0, "");
			}
			let mut col = 0;
			let mut mark = (0, 0);
			let mut spans = line.syntax.iter().peekable();
			// 表示端までの文字だけを処理し、元の UTF-8 位置で強調と構文の範囲をたどる
			for (i, ch) in line.text.char_indices() {
				// 右側にはみ出した後の文字は描かない
				if col > origin.1 + self.size.1 {
					break;
				}
				let end = next(col, ch, self.view.tab);
				// 横スクロールの左端に一部でも残る文字を描く
				if end > origin.1 {
					// 直前の強調語が終わったら、最後に登録した語から順に照合する
					if i >= mark.0
						&& let Some((s, color)) = self
							.view
							.marks
							.iter()
							.rev()
							.find(|(s, _)| line.text[i..].starts_with(s))
					{
						mark = (i + s.len(), palette.marks[*color]);
					}
					// 現在位置より手前で終了した構文の色指定を取り除く
					while spans.peek().is_some_and(|(span, _)| span.end <= i) {
						spans.next();
					}
					let tone = spans
						.peek()
						.filter(|(span, _)| span.start <= i)
						.map(|(_, tone)| *tone);
					// コメントは種類によらず緑にそろえ、文字列は赤で表示する
					let ink = match tone {
						Some(Tone::Keyword) => palette.keyword,
						Some(Tone::Comment | Tone::Documentation) => palette.comment,
						Some(Tone::String) => palette.literal,
						Some(Tone::XmlName) => palette.xml_name,
						Some(Tone::XmlDelimiter) => palette.xml_delimiter,
						None => palette.text,
					};
					let mut buf = [0; 4];
					let blank = matches!(ch, '\t' | ' ' | '　');
					// 空白の実体は描かず、可視化が有効なときだけ下で記号を重ねる
					let text = if blank {
						""
					} else {
						ch.encode_utf8(&mut buf) as &str
					};
					let mut color = ink;
					let selected = line.selection.as_ref().is_some_and(|r| r.contains(&col));
					// 検索結果は候補と同じ配色で残し、選択の重なりは下線で示す
					let paired = self.side == self.view.active
						&& self
							.view
							.pair
							.is_some_and(|(a, b)| a == (row, col) || b == (row, col));
					// 選択や検索語と重ならない括弧は背景色で対応関係を示す
					let shade = if paired && !selected && i >= mark.0 {
						color = palette.text;
						palette.pair
					// 検索語と重ならない選択部分では文字色も背景に合わせて切り替える
					} else if selected && i >= mark.0 {
						color = 0xffffff;
						palette.selection
					// 検索語の範囲では構文色より登録した強調色を優先する
					} else if i < mark.0 {
						color = palette.text;
						mark.1
					} else {
						bg
					};
					// 格子幅とルーラーは本文の測定値を使い、太字で桁をずらさない
					let previous = self
						.bold
						.as_ref()
						.filter(|_| tone == Some(Tone::Keyword))
						.map(|bold| {
							// SAFETY: 保存済みの DC と描画中の Rc が保持する書体だけを使う
							unsafe { g::SelectObject(dc, bold.handle) }
						});
					let start = col.max(origin.1);
					paint(
						left + (start - origin.1) as i32 * dx,
						y,
						(end - start) as i32 * dx,
						dy,
						shade,
						color,
						text,
					);
					// 可視化が有効な空白だけに小さな記号を重ねる
					if blank && self.spaces && col >= origin.1 {
						// 暗い塗りの上では空白記号も明るくして本文との区別を保つ
						let mark_color = if shade == palette.selection || (i < mark.0 && dark) {
							palette.selected_space
						} else {
							palette.space
						};
						let x = left + (col - origin.1) as i32 * dx;
						space_mark(ch, dx, dy, |off, v, w, h| {
							paint(x + off, y + v, w, h, mark_color, 0, "");
						});
					}
					// 太字の設定が成功したときだけ次の文字の前に元の書体へ戻す
					if let Some(handle) = previous
						&& !handle.is_null()
					{
						// SAFETY: 同一 DC が返した元の書体を次の文字の前に戻す
						unsafe {
							g::SelectObject(dc, handle);
						}
					}
					// 検索語と重なる部分の選択も明示する
					if paired && (selected || i < mark.0) {
						// 検索や選択の背景を残し、下線で括弧の対を示す
						paint(
							left + (start - origin.1) as i32 * dx,
							y + dy - 2,
							(end - start) as i32 * dx,
							2,
							color,
							0,
							"",
						);
					// 検索語の背景を残したまま、選択も分かるよう下線を加える
					} else if selected && i < mark.0 {
						paint(
							left + (start - origin.1) as i32 * dx,
							y + dy - 2,
							(end - start) as i32 * dx,
							2,
							palette.underline,
							0,
							"",
						);
					}
				}
				col = end;
			}
			// 短い行や空行も矩形の右端まで塗り、右端に一部だけ見える桁は描画先で切り取る
			if let Some(tail) =
				selected_tail(line.selection.as_ref(), col, origin.1, self.size.1 + 1)
			{
				paint(
					left + (tail.start - origin.1) as i32 * dx,
					y,
					tail.len() as i32 * dx,
					dy,
					palette.selection,
					0,
					"",
				);
			}

			// 改行も選択している場合は空行でも一文字分の選択色を示す
			if line.selection.as_ref().is_some_and(|r| r.end == usize::MAX)
				&& col >= origin.1
				&& col - origin.1 < self.size.1
			{
				paint(
					left + (col - origin.1) as i32 * dx,
					y,
					dx,
					dy,
					palette.selection,
					0,
					"",
				);
			}
			// 行末の選択色に隠れないようカーソルは最後に描く
			if active && page.pos.1 >= origin.1 && page.pos.1 - origin.1 <= self.size.1 {
				let x = left + (page.pos.1 - origin.1) as i32 * dx;
				let width = caret_width(dy);
				paint(
					(x - width / 2).max(left),
					y,
					width,
					dy,
					palette.caret,
					0,
					"",
				);
				paint(x, dy - 3, dx, 3, palette.caret, 0, "");
			}
		}
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで h の表示を借用先 dc に転送し、未読込時は現在の背景、バッファ不足時は本文を直接描画します */
//------------------------------------------------------------------------------
fn draw(h: HWND, dc: g::HDC) {
	let mut rect = RECT::default();
	// SAFETY: UI スレッド上の所有中の子から初期化済みの領域へ寸法を取得する
	unsafe { wm::GetClientRect(h, &mut rect) };
	// 最初のファイル読み取りを待つ間も、編集面全体を現在のテーマで塗る
	let Some(im) = image(h) else {
		// SAFETY: 描画中に借りた DC に有効な矩形だけを渡し、変更した背景色を元に戻す
		unsafe {
			let old = g::SetBkColor(dc, Palette::new(theme::dark()).background);
			g::ExtTextOutW(dc, 0, 0, g::ETO_OPAQUE, &rect, null(), 0, null());
			g::SetBkColor(dc, old);
		}
		return;
	};
	// SAFETY: 借用した DC とフォントは解放せず、作成したビットマップを選択解除して解放する
	unsafe {
		let mem = g::CreateCompatibleDC(dc);
		let bitmap = g::CreateCompatibleBitmap(dc, rect.right, rect.bottom);
		let buffer = !mem.is_null() && !bitmap.is_null();
		// 裏画面を用意できなければ通知で借りた描画先に直接描く
		let dst = if buffer { mem } else { dc };
		let saved = g::SaveDC(dst);
		// 描画先を確実に元に戻せる場合だけフォントや画像を交換する
		if saved != 0 {
			// 裏画面を使うときだけ作成したビットマップを選択する
			if buffer {
				g::SelectObject(dst, bitmap);
			}
			g::SelectObject(dst, wm::SendMessageW(h, wm::WM_GETFONT, 0, 0) as _);
			let _ = std::panic::catch_unwind(|| im.draw(dst, rect));
			SIZING.with_borrow(|slot| {
				if let Some(s) = slot.as_ref().filter(|s| s.h == h) {
					let (left, top) = s.origin;
					let height =
						(s.size.1 as i64 * s.width as i64 / s.size.0 as i64).clamp(1, 32768) as i32;
					let mut outline = RECT {
						left,
						top: top.max(im.unit.0),
						right: left + s.width,
						bottom: (top + height).min(rect.bottom),
					};
					g::SetDCBrushColor(dst, Palette::new(theme::dark()).selection);
					for _ in 0..2 {
						g::FrameRect(dst, &outline, g::GetStockObject(g::DC_BRUSH));
						g::InflateRect(&mut outline, -1, -1);
					}
				}
			});
			if let Some((row, index)) = im.hover.and_then(|lp| hit_table(&im, lp))
				&& let Some(r) = cell_rect(h, row, index)
			{
				g::SetDCBrushColor(dst, if theme::dark() { 0x7878ff } else { 0x2020e0 });
				g::FrameRect(dst, &r, g::GetStockObject(g::DC_BRUSH) as _);
			}
			// 描き終えた裏画面を一度に転送し、描画途中のちらつきを防ぐ
			if buffer {
				g::BitBlt(dc, 0, 0, rect.right, rect.bottom, dst, 0, 0, g::SRCCOPY);
			}
			g::RestoreDC(dst, saved);
		}
		// 描画先への選択を解除した後に作成済みの画像を解放する
		if !bitmap.is_null() {
			g::DeleteObject(bitmap);
		}
		// 裏画面を使えなかった場合も取得済みのメモリ DC を返す
		if !mem.is_null() {
			g::DeleteDC(mem);
		}
	}
}

//------------------------------------------------------------------------------
/** 編集欄の同期通知を数値に直してキューへ送ります
 * # Safety
 * UI スレッドでサブクラス化した子の生存中に OS が呼び出します
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn proc(
	h: HWND,
	msg: u32,
	wp: usize,
	lp: isize,
	_: usize,
	_: usize,
) -> isize {
	// SAFETY: 通知中だけ有効な子と描画先を使い、ドロップの所有権は投稿成功時だけループに渡す
	unsafe {
		match msg {
			wm::WM_DROPFILES => {
				if wm::PostMessageW(h, msg, wp, lp) == 0 {
					windows_sys::Win32::UI::Shell::DragFinish(wp as _);
				}
				return 0;
			}
			// SS_NOTIFY の標準動作ではバーまで本文扱いになるため、枠の判定は OS に任せます
			wm::WM_NCHITTEST => return wm::DefWindowProcW(h, msg, wp, lp),
			wm::WM_NCLBUTTONDOWN | wm::WM_NCLBUTTONDBLCLK
				if wp == wm::HTVSCROLL as usize || wp == wm::HTHSCROLL as usize =>
			{
				// 表示データがない間はスクロール先を決めない
				let Some(im) = image(h) else { return 0 };
				let vert = wp == wm::HTVSCROLL as usize;
				// 縦は行、横は桁を単位にして現在位置と移動上限をそろえる
				let (cur, limit) = if vert {
					(im.view.origin.0, im.last.0)
				} else {
					(im.view.origin.1, im.last.1)
				};
				// つまみを捕捉できた場合は標準の追跡ループに入らず移動を受け取る
				if begin_thumb(h, vert, lp, limit) {
					return 0;
				}
				// 標準追跡中は内部ループが投稿を消費するため、終了後に外側のループへ送ります
				let old = TRACK.replace(Some((h, vert, cur)));
				let result = wm::DefWindowProcW(h, wm::WM_NCLBUTTONDOWN, wp, lp);
				// 標準処理で位置が変わった場合だけ最後の移動先を外側のループへ送る
				if let Some((_, _, dest)) = TRACK.replace(old)
					&& dest != cur
				{
					wm::PostMessageW(h, SCROLL, usize::from(vert), dest as isize);
				}
				return result;
			}
			wm::WM_MOUSEMOVE | wm::WM_LBUTTONUP if tracking(h) => {
				// 捕捉開始時に控えた移動量と文書の上限を基準にする
				if let Some(mut thumb) = THUMB.get() {
					let pos = axis(lp, thumb.vertical);
					// 対象の軸で座標が変わったときだけ新しい移動先を通知する
					if pos != thumb.previous {
						let dest = thumb_position(pos - thumb.origin, thumb.travel, thumb.limit);
						thumb.previous = pos;
						THUMB.set(Some(thumb));
						wm::PostMessageW(h, SCROLL, usize::from(thumb.vertical), dest as isize);
					}
				}
				// 解放位置まで反映してからつまみの追跡を終える
				if msg == wm::WM_LBUTTONUP {
					THUMB.set(None);
					// 捕捉先が別の部品に切り替わっていれば解放しない
					if kb::GetCapture() == h {
						kb::ReleaseCapture();
					}
				}
				return 0;
			}
			wm::WM_NCDESTROY | wm::WM_CAPTURECHANGED | wm::WM_CANCELMODE => {
				if SIZING.with_borrow(|v| v.as_ref().is_some_and(|s| s.h == h)) {
					SIZING.replace(None);
					g::InvalidateRect(h, null(), 0);
					if msg == wm::WM_CANCELMODE && kb::GetCapture() == h {
						kb::ReleaseCapture();
					}
				}
				// 中断された編集欄の追跡だけを破棄し、他の欄には影響させない
				if tracking(h) {
					THUMB.set(None);
					// 中止通知の時点で自分が捕捉している場合に限り明示的に解除する
					if msg == wm::WM_CANCELMODE && kb::GetCapture() == h {
						kb::ReleaseCapture();
					}
				}
				// 破棄したハンドルが再利用されても以前の文書を描かないようにする
				if msg == wm::WM_NCDESTROY {
					IMAGES.with_borrow_mut(|v| v.retain(|p| p.0 != h));
				}
			}
			wm::WM_SETFOCUS => {
				wm::PostMessageW(h, FOCUS, 0, 0);
			}
			wm::WM_GETDLGCODE => return (wm::DLGC_WANTALLKEYS | wm::DLGC_WANTCHARS) as isize,
			wm::WM_CHAR | wm::WM_IME_CHAR => {
				wm::PostMessageW(h, CHARACTER, wp, lp);
				return 0;
			}
			wm::WM_IME_STARTCOMPOSITION => {
				// 入力開始時の表示内容から IME の変換位置を決める
				if let Some(im) = image(h) {
					im.ime(h);
				}
			}
			cc::WM_MOUSELEAVE => hover_cell(h, None),
			wm::WM_ERASEBKGND => return 1,
			wm::WM_PAINT | wm::WM_PRINTCLIENT => {
				let mut ps = g::PAINTSTRUCT::default();
				// 通常の再描画では DC を取得し、転送用の描画では指定された DC を借りる
				let dc = if msg == wm::WM_PAINT {
					g::BeginPaint(h, &mut ps)
				} else {
					wp as g::HDC
				};
				// 有効な描画先に限り描画し、失敗を OS の呼び出し境界で止める
				if !dc.is_null() {
					let _ = std::panic::catch_unwind(|| draw(h, dc));
				}
				// 自分で開始した描画だけを終了し、借りた DC は解放しない
				if msg == wm::WM_PAINT {
					g::EndPaint(h, &ps);
				}
				return 0;
			}
			wm::WM_VSCROLL | wm::WM_HSCROLL => {
				// 表示データの登録前はバーの通知で文書を移動しない
				let Some(im) = image(h) else {
					return 0;
				};
				let vert = msg == wm::WM_VSCROLL;
				// 操作した軸で現在位置とページ移動幅をそろえる
				let (cur, max, page, bar) = if vert {
					(im.view.origin.0, im.last.0, im.size.0, wm::SB_VERT)
				} else {
					(im.view.origin.1, im.last.1, im.size.1, wm::SB_HORZ)
				};
				let tracked = TRACK
					.get()
					.filter(|&(window, vertical, _)| window == h && vertical == vert);
				let cur = tracked.map_or(cur, |(_, _, pos)| pos);
				let x = match (wp & 0xffff) as i32 {
					wm::SB_LINEUP => cur.saturating_sub(1),
					wm::SB_LINEDOWN => cur + 1,
					wm::SB_PAGEUP => cur.saturating_sub(page),
					wm::SB_PAGEDOWN => cur + page,
					wm::SB_TOP => 0,
					wm::SB_BOTTOM => max,
					wm::SB_THUMBTRACK | wm::SB_THUMBPOSITION => {
						let mut info = wm::SCROLLINFO {
							cbSize: size_of::<wm::SCROLLINFO>() as u32,
							fMask: wm::SIF_TRACKPOS,
							..Default::default()
						};
						// つまみの位置を取得できなければ誤って先頭へ移動しない
						if wm::GetScrollInfo(h, bar, &mut info) == 0 {
							return 0;
						}
						(info.nTrackPos as u128 * max as u128 / max.clamp(1, 1_000_000_000) as u128)
							as usize
					}
					_ => return 0,
				};
				// 標準の追跡中は最新位置を保持し、内部ループの終了後に配送する
				if tracked.is_some() {
					TRACK.set(Some((h, vert, x.min(max))));
				} else {
					wm::PostMessageW(h, SCROLL, usize::from(vert), x.min(max) as isize);
				}
				return 0;
			}
			_ => {}
		}
		Shell::DefSubclassProc(h, msg, wp, lp)
	}
}

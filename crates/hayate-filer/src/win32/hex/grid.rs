//------------------------------------------------------------------------------
/*!
 * - ファイル: grid.rs
 * - 概要: 表示範囲のアドレス、16進数、ASCII を描画しスクロールを通知します。
 * - バージョン: 01.03.01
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

use super::{frame, model::Model};
use crate::win32::theme;
use std::{
	cell::{Cell, RefCell},
	io,
	rc::Rc,
};
use windows_sys::Win32::{
	Foundation::{HWND, POINT, RECT},
	Graphics::Gdi as gdi,
	UI::{Controls as cc, Input::KeyboardAndMouse as kb, Shell, WindowsAndMessaging as wm},
};

/// 親の入力ループへ確定した先頭行を渡します。
pub(super) const SCROLL: u32 = wm::WM_APP + 52;
/// スクロールバーが扱える範囲を超える場合の目盛り数です。
const SCALE: u64 = 1_000_000;

/// 一回の描画でアドレス、16 進数、ASCII 欄に適用する COLORREF 値です。
struct Palette {
	/// 見出しとアドレスの文字色です。
	address: u32,
	/// 上端の見出しと現在アドレスの背景です。
	header: u32,
	/// アドレス欄の通常の背景です。
	gutter: u32,
	/// 行を追いやすくするための交互の背景色です。
	rows: [u32; 2],
	/// カーソルのある行の背景です。
	current: u32,
	/// 通常のバイトの文字色です。
	text: u32,
	/// 値がゼロのバイトの文字色です。
	zero: u32,
	/// 未保存の変更の文字色と背景です。
	changed: (u32, u32),
	/// 選択したバイトの背景です。
	selection: u32,
	/// 選択したバイトが未保存の場合の文字色です。
	changed_selection: u32,
}

impl Palette {
	//------------------------------------------------------------------------------
	/** dark に合わせて配色を切り替えます。可視データとカーソルの状態は保持します。 */
	//------------------------------------------------------------------------------
	fn new(dark: bool) -> Self {
		// 暗い画面ではゼロ値をやや抑え、編集箇所を選択中にも明るい橙で示す。
		if dark {
			Self {
				address: 0xffd9b6,
				header: 0x403630,
				gutter: theme::PANEL,
				rows: [theme::BASE, 0x2c2623],
				current: 0x503824,
				text: theme::TEXT,
				zero: 0xbda998,
				changed: (0x78bfff, 0x1f3549),
				selection: theme::SELECT,
				changed_selection: 0x8ccfff,
			}
		} else {
			Self {
				address: 0x984915,
				header: 0xf9eee2,
				gutter: 0xf6f3ef,
				rows: [0xffffff, 0xfbfaf9],
				current: 0xfff4e8,
				text: 0x302419,
				zero: 0x998b7f,
				changed: (0x164bad, 0xd4ecff),
				selection: 0xb76513,
				changed_selection: 0xffffff,
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 値 byte、未保存 dirty、選択 selected と行の背景 row から左右両欄の文字色と背景を返します。 */
	//------------------------------------------------------------------------------
	fn cell(&self, byte: u8, dirty: bool, selected: bool, row: u32) -> (u32, u32) {
		// 選択と未保存が重なる場合を分け、変更後にゼロになったバイトも通常のゼロと区別する。
		match (selected, dirty, byte) {
			(true, true, _) => (self.changed_selection, self.selection),
			(true, false, _) => (0xffffff, self.selection),
			(false, true, _) => self.changed,
			(false, false, 0) => (self.zero, row),
			(false, false, _) => (self.text, row),
		}
	}
}

/// マウスと描画で共有するピクセル単位の配置です。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Layout {
	/// 一行分の表示バイト数です。
	pub cols: u64,
	/// ヘッダーを除く完全に見える行数です。
	pub rows: u64,
	/// 文字幅の基準です。
	pub unit: i32,
	/// データ一行の高さです。
	pub height: i32,
}

impl Layout {
	//------------------------------------------------------------------------------
	/** グリッドの実寸から桁数と行数を決めます。縮小時もゼロにはしません。 */
	//------------------------------------------------------------------------------
	pub fn measure(grid: HWND, px: i32) -> Self {
		let mut bounds = RECT::default();
		// SAFETY: UI スレッド上の子から初期化済み領域へ寸法を取得する。
		unsafe { wm::GetClientRect(grid, &mut bounds) };
		let unit = (px * 2 / 3).max(7);
		let height = px + 7;
		// アドレス、16進、ASCII の全欄が収まる最大の列数を選ぶ。
		let cols = if bounds.right >= 87 * unit {
			16
		// 標準の一行が収まらなくても八列分の幅があれば表示に使う。
		} else if bounds.right >= 54 * unit {
			8
		} else {
			4
		};
		Self {
			cols,
			rows: (bounds.bottom / height - 1).clamp(1, 512) as u64,
			unit,
			height,
		}
	}

	//------------------------------------------------------------------------------
	/** 8バイトごとの間隔を含めて16進欄のセル左端を返します。 */
	//------------------------------------------------------------------------------
	fn hex(self, i: i32) -> i32 {
		(19 + 3 * i + i / 8) * self.unit
	}

	//------------------------------------------------------------------------------
	/** ASCII 欄の先頭座標を返します。 */
	//------------------------------------------------------------------------------
	fn ascii(self) -> i32 {
		self.hex(self.cols as i32) + self.unit
	}

	//------------------------------------------------------------------------------
	/** グリッド内のクリックを表示先頭からの相対バイト位置に変換します。余白は None です。 */
	//------------------------------------------------------------------------------
	pub fn hit(self, x: i32, y: i32) -> Option<u64> {
		// 列見出しのクリックでデータを選択しない。
		if y < self.height {
			return None;
		}
		let row = (y / self.height - 1) as u64;
		// 最終表示行を越えた余白をバイト位置に読み替えない。
		if row >= self.rows {
			return None;
		}
		let col = (0..self.cols as i32).find(|&i| {
			let h = self.hex(i);
			let a = self.ascii() + i * self.unit;
			(h..h + 3 * self.unit).contains(&x) || (a..a + self.unit).contains(&x)
		})?;
		Some(row * self.cols + col as u64)
	}
}

/// 描画中に再入しても編集状態を借用しない読み取り専用のスナップショットです。
struct Image {
	/// スクロールできる最後の先頭行です。
	last: u64,
	/// 文字とクリック位置を合わせる配置です。
	layout: Layout,
	/// 先頭の絶対アドレスです。
	top: u64,
	/// 編集中のバイト位置です。
	cursor: u64,
	/// 下位桁を待っている状態です。
	low: bool,
	/// 各バイトと変更の有無です。
	data: Vec<(u8, bool)>,
}

/// 押下したつまみの位置を基準に、データの最終行までを移動できる範囲です。
#[derive(Clone, Copy)]
struct Drag {
	/// つまみを先頭へ移動したときのポインターのクライアント Y 座標です。
	origin: i32,
	/// 矢印とつまみ自身を除いた移動距離です。
	travel: i32,
	/// クリックだけで丸め誤差による移動が起きないよう直前の位置を保持します。
	y: i32,
}

//------------------------------------------------------------------------------
/** 画面座標 y がつまみの上なら追跡を開始します。取得失敗や他の領域では OS に任せます。 */
//------------------------------------------------------------------------------
fn begin_drag(hwnd: HWND, y: i32) -> bool {
	let mut bar = wm::SCROLLBARINFO {
		cbSize: size_of::<wm::SCROLLBARINFO>() as u32,
		..Default::default()
	};
	let mut point = POINT { x: 0, y };
	// SAFETY: 同一 UI スレッドのグリッドに対し、有効な出力領域を同期呼び出し中のみ渡す。
	unsafe {
		// スクロールバーの位置と押下点を同じ座標系で比較できなければ標準処理に任せる。
		if wm::GetScrollBarInfo(hwnd, wm::OBJID_VSCROLL, &mut bar) == 0
			|| gdi::ScreenToClient(hwnd, &mut point) == 0
		{
			return false;
		}
		let at = y - bar.rcScrollBar.top;
		let travel = bar.rcScrollBar.bottom
			- bar.rcScrollBar.top
			- 2 * bar.dxyLineButton
			- (bar.xyThumbBottom - bar.xyThumbTop);
		// 可動域がない場合とつまみ以外の押下では独自のドラッグを始めない。
		if travel <= 0 || !(bar.xyThumbTop..bar.xyThumbBottom).contains(&at) {
			return false;
		}
		kb::SetCapture(hwnd);
		// 捕捉を取得できた場合だけ画面外まで移動を追跡する。
		if kb::GetCapture() != hwnd {
			return false;
		}
		DRAG.set(Some(Drag {
			origin: point.y - (bar.xyThumbTop - bar.dxyLineButton),
			travel,
			y: point.y,
		}));
		true
	}
}

thread_local! {
	/// つまみを追跡しながら外側のループでページの読込結果も受け取ります。
	static DRAG: Cell<Option<Drag>> = const { Cell::new(None) };
	/// OS のバー追跡ループ中は入力ループが停止するため、移動先だけを集約します。
	static TRACK: Cell<Option<u64>> = const { Cell::new(None) };
	/// UI スレッドで同時に開くエディターは一つ。最後に更新した可視データだけを保持します。
	static IMAGE:RefCell<Option<Rc<Image>>>=const{RefCell::new(None)};
}

//------------------------------------------------------------------------------
/** グリッドの破棄時に最後の可視データを手放します。 */
//------------------------------------------------------------------------------
pub fn clear() {
	DRAG.set(None);
	IMAGE.with(|slot| slot.replace(None));
}

//------------------------------------------------------------------------------
/** UI 所有のグリッドに描画手順を設定します。失敗時は標準のまま親が破棄します。 */
//------------------------------------------------------------------------------
pub fn attach(grid: HWND) -> io::Result<()> {
	// SAFETY: 同じスレッドの静的なコールバックを登録し、借用ポインターは渡さない。
	frame::check(unsafe { Shell::SetWindowSubclass(grid, Some(procedure), 1, 0) })
}

//------------------------------------------------------------------------------
/** 同じ表示範囲での移動に限り、選択が変わるセルまたは行を更新します。再構築が必要なら偽を返します。 */
//------------------------------------------------------------------------------
pub fn move_cursor(grid: HWND, layout: Layout, m: &Model) -> bool {
	let old = IMAGE.with(|slot| {
		let mut slot = slot.borrow_mut();
		let view = Rc::get_mut(slot.as_mut()?)?;
		// 表示範囲や列数の変更を伴う操作では既存の描画データを再利用しない。
		if view.top != m.top || view.layout != layout {
			return None;
		}
		let old = (view.cursor, view.low);
		view.cursor = m.cursor;
		view.low = m.low;
		Some(old)
	});
	// 前のカーソル位置が分からない場合は全体を更新する。
	let Some((cursor, low)) = old else {
		return false;
	};
	// バイト位置と上位・下位の桁が同じ場合は再描画を省く。
	if (cursor, low) == (m.cursor, m.low) {
		return true;
	}
	let mut client = RECT::default();
	// SAFETY: UI 所有のグリッドで同期的に矩形を取得し、描画時の借用を解放した後に更新を予約する。
	unsafe {
		// 表示領域を取得できなければ部分描画から通常の更新に戻す。
		if wm::GetClientRect(grid, &mut client) == 0 {
			return false;
		}
		layout.damage(cursor - m.top, m.cursor - m.top, client.right, |rect| {
			gdi::InvalidateRect(grid, &rect, 0);
		});
	}
	true
}

impl Layout {
	//------------------------------------------------------------------------------
	/** 可視先頭からの相対位置を受け取り、同一行なら両欄のセル、行が変われば背景を含む二行を渡します。 */
	//------------------------------------------------------------------------------
	fn damage(self, old: u64, new: u64, width: i32, mut invalidate: impl FnMut(RECT)) {
		let whole_row = old / self.cols != new / self.cols;
		// 移動前後のセルに必要な描画範囲だけを求める。
		for offset in [old, new] {
			let top = (offset / self.cols + 1) as i32 * self.height;
			let rect = |left, size| RECT {
				left,
				right: left + size,
				top,
				bottom: top + self.height,
			};
			// 選択行が変わる場合は行背景もまとめて更新する。
			if whole_row {
				invalidate(rect(0, width));
			} else {
				let col = (offset % self.cols) as i32;
				invalidate(rect(self.hex(col), 2 * self.unit));
				// 同じバイト内の桁移動では ASCII 欄と新位置の重複更新を省く。
				if old == new {
					break;
				}
				invalidate(rect(self.ascii() + col * self.unit, self.unit));
			}
		}
	}
}

//------------------------------------------------------------------------------
/** 可視範囲 bytes と差分から表示内容を確定し、64ビットの行番号をスクロール位置へ縮小します。 */
//------------------------------------------------------------------------------
pub fn present(grid: HWND, layout: Layout, m: &Model, bytes: &[u8]) {
	let data = bytes
		.iter()
		.enumerate()
		.map(|(i, b)| {
			m.changes
				.get(&(m.top + i as u64))
				.map_or((*b, false), |p| (p.1, true))
		})
		.collect();
	IMAGE.with(|slot| {
		slot.replace(Some(Rc::new(Image {
			last: m.last_top(layout.cols, layout.rows),
			layout,
			top: m.top,
			cursor: m.cursor,
			low: m.low,
			data,
		})))
	});
	let last = m.last_top(layout.cols, layout.rows);
	let steps = last.min(SCALE);
	let pos = (m.top / layout.cols) as u128 * steps as u128 / u128::from(last.max(1));
	let page = layout.rows as u32;
	let info = wm::SCROLLINFO {
		cbSize: size_of::<wm::SCROLLINFO>() as u32,
		fMask: wm::SIF_PAGE | wm::SIF_RANGE | wm::SIF_POS | wm::SIF_DISABLENOSCROLL,
		nMax: steps as i32 + page as i32 - 1,
		nPage: page,
		nPos: pos as i32,
		..Default::default()
	};
	// SAFETY: グリッドは UI スレッドが所有し、構造体は同期呼出しの間だけ参照される。
	unsafe {
		cc::SetScrollInfo(grid, wm::SB_VERT, &info, 1);
		gdi::InvalidateRect(grid, std::ptr::null(), 0);
	}
}

//------------------------------------------------------------------------------
/** 縦スクロール要求から新しい先頭行を返します。大きなファイルの行番号は積を広げて計算します。 */
//------------------------------------------------------------------------------
fn scroll(now: u64, last: u64, rows: u64, op: i32, track: i32) -> u64 {
	match op {
		wm::SB_LINEUP => now.saturating_sub(1),
		wm::SB_LINEDOWN => now + 1,
		wm::SB_PAGEUP => now.saturating_sub(rows),
		wm::SB_PAGEDOWN => now + rows,
		wm::SB_TOP => 0,
		wm::SB_BOTTOM => last,
		wm::SB_THUMBTRACK | wm::SB_THUMBPOSITION if last > 0 => {
			((track.max(0) as u128 * last as u128) / last.min(SCALE) as u128) as u64
		}
		_ => now,
	}
	.min(last)
}

//------------------------------------------------------------------------------
/**
 * 描画と縦スクロールを扱い、領域の判定と矢印・余白の反復操作は OS に任せます。
 *
 * # Safety
 *
 * Win32 が同じ UI スレッドの登録済みグリッドからメッセージに対応する引数で呼びます。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn procedure(
	hwnd: HWND,
	msg: u32,
	wp: usize,
	lp: isize,
	_id: usize,
	_data: usize,
) -> isize {
	// SAFETY: OS から受け取った有効なウィンドウとメッセージをそのまま使用する。
	unsafe {
		match msg {
			// SS_NOTIFY の静的コントロールは縦バー上でも HTCLIENT を返す。
			wm::WM_NCHITTEST => wm::DefWindowProcW(hwnd, msg, wp, lp),
			wm::WM_NCLBUTTONDOWN if wp == wm::HTVSCROLL as usize => {
				// 独自に捕捉できたつまみだけ標準の移動処理を抑える。
				if begin_drag(hwnd, (lp >> 16) as i16 as i32) {
					return 0;
				}
				// 標準の追跡中に PostMessage すると内部ループ側で消費されるため、
				// ボタンを離してから一度だけ外側の編集画面へ通知する。
				let top = IMAGE.with(|slot| slot.borrow().as_ref().map(|v| v.top / v.layout.cols));
				TRACK.set(top);
				let result = wm::DefWindowProcW(hwnd, msg, wp, lp);
				// 標準処理が確定した移動先と開始行が異なる場合だけ編集画面へ知らせる。
				if let Some(row) = TRACK.take()
					&& Some(row) != top
				{
					wm::PostMessageW(hwnd, SCROLL, row as usize, 0);
				}
				result
			}
			wm::WM_CAPTURECHANGED | wm::WM_CANCELMODE => {
				DRAG.set(None);
				Shell::DefSubclassProc(hwnd, msg, wp, lp)
			}
			wm::WM_MOUSEMOVE | wm::WM_LBUTTONUP if DRAG.get().is_some() => {
				let y = (lp >> 16) as i16 as i32;
				// 位置が変わった通知からだけ新しい表示先頭行を計算する。
				if let Some(mut drag) = DRAG.get()
					&& y != drag.y
					&& let Some(view) = IMAGE.with(|slot| slot.borrow().clone())
				{
					let pixel = (y - drag.origin).clamp(0, drag.travel);
					let row = pixel as u128 * view.last as u128 / drag.travel as u128;
					drag.y = y;
					DRAG.set(Some(drag));
					wm::PostMessageW(hwnd, SCROLL, row as usize, 0);
				}
				// 解放位置を反映してからドラッグの開始情報を捨てる。
				if msg == wm::WM_LBUTTONUP {
					DRAG.set(None);
					// 他の子へ移った捕捉を誤って解除しない。
					if kb::GetCapture() == hwnd {
						kb::ReleaseCapture();
					}
				}
				0
			}
			wm::WM_PAINT | wm::WM_PRINTCLIENT => {
				let mut ps = gdi::PAINTSTRUCT::default();
				// 印刷用 DC は呼び出し側の所有物なので、通常の更新領域とは別に扱う。
				let dc = if msg == wm::WM_PRINTCLIENT {
					wm::GetClientRect(hwnd, &mut ps.rcPaint);
					wp as gdi::HDC
				} else {
					gdi::BeginPaint(hwnd, &mut ps)
				};
				// 有効な描画先を確保できたときだけグリッドの書体を使う。
				if !dc.is_null() {
					let font = wm::SendMessageW(hwnd, wm::WM_GETFONT, 0, 0);
					// 描画中の例外を OS へ伝播させず、描画を必ず終了する。
					let _ = std::panic::catch_unwind(|| {
						let image = IMAGE.with(|slot| slot.borrow().clone());
						// 表示データの受取前は未確定のバイトを描かない。
						if let Some(view) = image {
							view.draw(dc, &ps.rcPaint, font);
						}
					});
				}
				// 外部の描画先は返却せず、自分で開始した再描画だけを終える。
				if msg == wm::WM_PAINT {
					gdi::EndPaint(hwnd, &ps);
				}
				0
			}
			wm::WM_ERASEBKGND => 1,
			wm::WM_VSCROLL => {
				let op = (wp & 0xffff) as i32;
				// 終了通知をもう一回の移動として計算しない。
				if op == wm::SB_ENDSCROLL {
					return 0;
				}
				let mut info = wm::SCROLLINFO {
					cbSize: size_of::<wm::SCROLLINFO>() as u32,
					fMask: wm::SIF_TRACKPOS,
					..Default::default()
				};
				// つまみ位置を取得できない場合に誤って先頭へ飛ばないようにする。
				if matches!(op, wm::SB_THUMBTRACK | wm::SB_THUMBPOSITION)
					&& wm::GetScrollInfo(hwnd, wm::SB_VERT, &mut info) == 0
				{
					return 0;
				}
				// 表示中の列数と末尾行が確定した時点の情報で移動量を計算する。
				if let Some(view) = IMAGE.with(|slot| slot.borrow().clone()) {
					let current = TRACK.get();
					let now = current.unwrap_or(view.top / view.layout.cols);
					let row = scroll(now, view.last, view.layout.rows, op, info.nTrackPos);
					// 標準スクロールの処理中は連続した位置通知を一つにまとめる。
					if current.is_some() {
						TRACK.set(Some(row));
					} else {
						wm::PostMessageW(hwnd, SCROLL, row as usize, 0);
					}
				}
				0
			}
			_ => Shell::DefSubclassProc(hwnd, msg, wp, lp),
		}
	}
}

impl Image {
	//------------------------------------------------------------------------------
	/** 借用した dc の更新領域 area に交差する行・セルだけを現在の配色と font で描き、DC の設定を戻します。 */
	//------------------------------------------------------------------------------
	fn draw(&self, dc: gdi::HDC, area: &RECT, font: isize) {
		let l = self.layout;
		let u = l.unit;
		let h = l.height;
		let dark = theme::dark();
		let palette = Palette::new(dark);
		// SAFETY: BeginPaint と EndPaint の間だけ DC と親所有フォントを借用する。
		unsafe {
			let saved = gdi::SaveDC(dc);
			// 元の DC 設定に戻せないときは描画を始めない。
			if saved == 0 {
				return;
			}
			gdi::SelectObject(dc, font as _);
			gdi::SetBkMode(dc, gdi::TRANSPARENT as i32);
			// 余白、セル、下線を同じ矩形描画で塗り、色ごとのブラシを生成しない。
			let paint = |rect: &RECT, bg: u32| {
				gdi::SetBkColor(dc, bg);
				gdi::ExtTextOutW(
					dc,
					rect.left,
					rect.top,
					gdi::ETO_OPAQUE,
					rect,
					std::ptr::null(),
					0,
					std::ptr::null(),
				);
			};
			// 標準画面では OS の余白色を保ち、暗い画面では未使用の行も本文と同じ背景にする。
			if dark {
				paint(area, palette.rows[0]);
			} else {
				gdi::FillRect(dc, area, gdi::GetSysColorBrush(gdi::COLOR_WINDOW));
			}
			let cell = |x: i32, y: i32, width: i32, text: &str, ink: u32, bg: u32| {
				let mut r = RECT {
					left: x,
					top: y,
					right: x + width,
					bottom: y + h,
				};
				paint(&r, bg);
				gdi::SetTextColor(dc, ink);
				let mut s = super::wide(text);
				gdi::DrawTextW(
					dc,
					s.as_mut_ptr(),
					-1,
					&mut r,
					gdi::DT_CENTER | gdi::DT_VCENTER | gdi::DT_SINGLELINE | gdi::DT_NOPREFIX,
				);
			};
			let blue = palette.address;
			let head = palette.header;
			// 更新領域が見出しに届く場合だけアドレス、列番号、ASCII の見出しを描く。
			if area.top < h {
				cell(0, 0, area.right, "", blue, head);
				cell(0, 0, 18 * u, "OFFSET", blue, head);
				// 表示列数に合わせて先頭に十六進数の列見出しを並べる。
				for i in 0..l.cols as i32 {
					cell(l.hex(i), 0, 2 * u, &format!("{i:02X}"), blue, head);
				}
				cell(l.ascii(), 0, l.cols as i32 * u, "ASCII", blue, head);
			}
			let mut clip = RECT::default();
			let complex = gdi::GetClipBox(dc, &mut clip) == gdi::COMPLEXREGION;
			// 末尾の短い行も含め、取得済みのバイト列を行単位で配置する。
			for (index, row) in self.data.chunks(l.cols as usize).enumerate() {
				let y = (index as i32 + 1) * h;
				// 上下の更新範囲から外れた行は描画対象から除く。
				if y + h <= area.top || y >= area.bottom {
					continue;
				}
				// rcPaint は離れた更新領域を囲むため、隙間の行やセルの文字列生成も省く。
				let visible = |left: i32, right: i32| {
					left < area.right
						&& right > area.left
						&& (!complex
							|| gdi::RectVisible(
								dc,
								&RECT {
									left,
									right,
									top: y,
									bottom: y + h,
								},
							) != 0)
				};
				// 離れた無効領域の間にある行には触れない。
				if !visible(0, area.right) {
					continue;
				}
				let addr = self.top + index as u64 * l.cols;
				let active = addr == self.cursor / l.cols * l.cols;
				// カーソルのある行だけは交互の背景より現在行の配色を優先する。
				let bg = if active {
					palette.current
				} else {
					palette.rows[index % 2]
				};
				cell(0, y, area.right, "", 0, bg);
				// 行頭が更新範囲内なら現在行と通常行を区別してアドレスを表示する。
				if visible(0, 18 * u) {
					// 現在アドレスには見出しと同じ背景を使う。
					let address_bg = if active { head } else { palette.gutter };
					cell(0, y, 18 * u, &format!("{addr:016X}"), blue, address_bg);
				}
				// 行内に実在するバイトだけを 16 進欄と ASCII 欄に対応させる。
				for (col, &(byte, dirty)) in row.iter().enumerate() {
					let x = l.hex(col as i32);
					let a = l.ascii() + col as i32 * u;
					let hex_visible = visible(x, x + 2 * u);
					let ascii_visible = visible(a, a + u);
					// 両方の欄が更新対象外なら文字への変換も省く。
					if !hex_visible && !ascii_visible {
						continue;
					}
					let selected = addr + col as u64 == self.cursor;
					let (ink, fill) = palette.cell(byte, dirty, selected, bg);
					// 16 進欄に見えるバイトだけを二桁に整形する。
					if hex_visible {
						cell(x, y, 2 * u, &format!("{byte:02X}"), ink, fill);
					}
					// ASCII 欄の更新が必要な場合にだけ表示文字を求める。
					if ascii_visible {
						// 制御文字を印字可能な文字と区別して表示する。
						let ascii = if (32..127).contains(&byte) {
							byte as char
						} else {
							'.'
						};
						cell(a, y, u, &ascii.to_string(), ink, fill);
					}
					// 選択バイトの入力位置だけを下線で示す。
					if selected && hex_visible {
						// 下位桁の入力時は下線を一文字分右へ移す。
						let start = x + if self.low { u } else { 0 };
						let mark = RECT {
							left: start,
							top: y + h - 3,
							right: start + u,
							bottom: y + h - 1,
						};
						// 暗い画面の下線は選択中の文字色に合わせる。
						if dark {
							paint(&mark, ink);
						} else {
							gdi::FillRect(
								dc,
								&mark,
								gdi::GetSysColorBrush(gdi::COLOR_HIGHLIGHTTEXT),
							);
						}
					}
				}
			}
			gdi::RestoreDC(dc, saved);
		}
	}
}

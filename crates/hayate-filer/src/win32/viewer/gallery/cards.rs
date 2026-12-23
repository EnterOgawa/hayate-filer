//------------------------------------------------------------------------------
/*!
 * - ファイル: cards.rs
 * - 概要: サムネイル表示の行と列を決め、表示中の画像と名前をカードに描きます。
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

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::ptr::null;
use std::rc::{Rc, Weak};

use windows_sys::Win32::{
	Foundation::{HWND, RECT},
	Graphics::Gdi as gdi,
	UI::{Controls::DRAWITEMSTRUCT, Shell, WindowsAndMessaging as wm},
};

use super::{Identity, LIST, Preview, STATUS, frame, theme, wide};
use crate::language::Labels;
use crate::win32::view::place;

/// 同じ読み込みで得た表示画像と削除に必要な実体の識別値です。
#[derive(Default)]
pub(super) struct Thumbnail {
	/// 復号済みの縮小画像です。復号できなかった場合は None です。
	pub(super) image: Option<Preview>,
	/// 読込中に実体を識別できた通常ファイルだけの値です。
	pub(super) identity: Option<Identity>,
}

/// 同期描画で参照する一覧です。UI スレッド内でのみ共有します。
pub(super) struct Cards {
	/// 操作成功時に更新する各カードのパスです。描画中には変更しません。
	pub(super) paths: RefCell<Vec<PathBuf>>,
	/// 開いた時点の表示言語です。
	pub(super) labels: &'static Labels,
	/// 縮小画像、識別値、読み込み失敗を可視範囲に限って記憶します。
	pub(super) cache: RefCell<HashMap<usize, Thumbnail>>,
	/// 画像余白の配色です。
	pub(super) dark: Cell<bool>,
	/// 先頭を 0 とする選択中のカード位置です。
	pub(super) selected: Cell<usize>,
	/// 一行のカード数です。幅が小さいときにも一列を保ちます。
	pub(super) columns: Cell<usize>,
	/// カードの寸法の基準となるピクセル数です。
	unit: i32,
	/// 先頭の列までの左余白です。単位はピクセルです。
	origin: Cell<i32>,
}

thread_local! {
	/// 描画対象の子ハンドルと弱参照だけを登録し、閉じた画面の画像を保持しません。
	static DISPLAY: RefCell<Option<(HWND, Weak<Cards>)>> = const { RefCell::new(None) };
}

impl Cards {
	//------------------------------------------------------------------------------
	/** paths と表示言語 labels を保持し、scale に合わせて標準一覧の高さ上限内で初期化します。 */
	//------------------------------------------------------------------------------
	pub(super) fn new(paths: Vec<PathBuf>, labels: &'static Labels, scale: i32) -> Self {
		Self {
			paths: RefCell::new(paths),
			labels,
			cache: RefCell::default(),
			dark: Cell::new(theme::dark()),
			selected: Cell::new(0),
			columns: Cell::new(1),
			unit: scale.clamp(12, 18),
			origin: Cell::new(0),
		}
	}

	//------------------------------------------------------------------------------
	/** 余白を含まない画像枠の幅と高さをピクセル単位で返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn area(&self) -> (i32, i32) {
		(14 * self.unit, 10 * self.unit)
	}

	//------------------------------------------------------------------------------
	/** 左右の隙間を含む一列の幅をピクセル単位で返します。 */
	//------------------------------------------------------------------------------
	fn width(&self) -> i32 {
		16 * self.unit
	}

	//------------------------------------------------------------------------------
	/** 名前と上下の隙間を含む一行の高さをピクセル単位で返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn height(&self) -> i32 {
		13 * self.unit
	}

	//------------------------------------------------------------------------------
	/** owner 内で list と status を配置します。失敗時は完了した移動と元の選択を残します。 */
	//------------------------------------------------------------------------------
	pub(super) fn arrange(&self, owner: HWND, list: HWND, status: HWND) -> io::Result<()> {
		let mut bounds = RECT::default();
		// SAFETY: 同じ UI スレッドが所有する画面の寸法だけを照会する。
		frame::check(unsafe { wm::GetClientRect(owner, &mut bounds) })?;
		let bottom = bounds.bottom - self.unit * 2;
		place(list, 0, 0, bounds.right, bottom)?;
		place(
			status,
			self.unit,
			bottom,
			bounds.right - self.unit * 2,
			self.unit * 2,
		)?;
		// SAFETY: リストボックスのスクロールバーを除いた幅を取得する。
		frame::check(unsafe { wm::GetClientRect(list, &mut bounds) })?;
		let cols = (bounds.right / self.width()).max(1);
		self.origin
			.set(((bounds.right - self.width() * cols) / 2).max(0));
		let cols = cols as usize;
		let previous = self.columns.replace(cols);
		let rows = self.paths.borrow().len().div_ceil(cols);
		// SAFETY: 同じ画面の標準一覧に検証済み件数、行高、行番号だけを同期送信する。
		unsafe {
			// 列数の変更時も元の先頭の画像が表示される行を保つ
			if cols != previous || wm::SendMessageW(list, wm::LB_GETCOUNT, 0, 0) != rows as isize {
				let first =
					wm::SendMessageW(list, wm::LB_GETTOPINDEX, 0, 0).max(0) as usize * previous;
				frame::check(i32::from(
					wm::SendMessageW(list, wm::LB_SETITEMHEIGHT, 0, self.height() as isize) >= 0
						&& wm::SendMessageW(list, wm::LB_SETCOUNT, rows, 0) >= 0,
				))?;
				wm::SendMessageW(list, wm::LB_SETCURSEL, self.selected.get() / cols, 0);
				wm::SendMessageW(list, wm::LB_SETTOPINDEX, first / cols, 0);
			}
			gdi::InvalidateRect(list, null(), 1);
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 先頭行 top からの座標 x、y にあるカードの位置を返し、空き領域には None を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn hit(&self, top: usize, x: i32, y: i32) -> Option<usize> {
		let x = x - self.origin.get();
		let gap = self.unit / 3;
		// 空き列とカード間の隙間では画像を開かない
		if x < 0
			|| y < 0
			|| !(gap..self.width() - gap).contains(&(x % self.width()))
			|| !(gap..self.height() - gap).contains(&(y % self.height()))
		{
			return None;
		}
		let col = (x / self.width()) as usize;
		let index = (top + (y / self.height()) as usize) * self.columns.get() + col;
		(col < self.columns.get() && index < self.paths.borrow().len()).then_some(index)
	}

	//------------------------------------------------------------------------------
	/** 通知中だけ item の描画先を借用し、一行分のカードを描きます。未完成の画像は仮表示します。 */
	//------------------------------------------------------------------------------
	fn draw(&self, item: &DRAWITEMSTRUCT) {
		let dc = item.hDC;
		let dark = theme::dark();
		let color = |normal, night| {
			// 暗色時はギャラリーも共通の配色に合わせる。
			if dark {
				night
			} else {
				// SAFETY: 下記のシステム色識別子だけを渡し、色を値として取得する。
				unsafe { gdi::GetSysColor(normal) }
			}
		};
		let base = color(gdi::COLOR_WINDOW, theme::BASE);
		let normal = color(gdi::COLOR_BTNFACE, theme::PANEL);
		let active = color(gdi::COLOR_HIGHLIGHT, theme::SELECT);
		let text = color(gdi::COLOR_WINDOWTEXT, theme::TEXT);
		let highlight = color(gdi::COLOR_HIGHLIGHTTEXT, theme::TEXT);
		// SAFETY: 所有者描画で借りた DC の状態を保存し、全カードの描画後に戻す。
		let saved = unsafe { gdi::SaveDC(dc) };
		// 描画先の状態を復元できない場合は変更しない
		if saved == 0 {
			return;
		}
		// SAFETY: この行の描画中だけ借りた DC に子の共通フォントを選択する。
		unsafe {
			let font = wm::SendMessageW(item.hwndItem, wm::WM_GETFONT, 0, 0);
			gdi::SelectObject(dc, font as _);
			gdi::SetBkMode(dc, gdi::TRANSPARENT as i32);
		}
		fill(dc, &item.rcItem, base);
		let (width, height) = self.area();
		let first = item.itemID as usize * self.columns.get();
		let gap = self.unit / 3;
		let cache = self.cache.try_borrow().ok();
		let paths = self.paths.borrow();
		// 最終行の余った列にはカードやファイル名を描かない
		for col in 0..self.columns.get() {
			let index = first + col;
			// 読み込み済みかどうかに関係なく元の項目位置から名前を決める
			let Some(path) = paths.get(index) else {
				break;
			};
			let left = self.origin.get() + col as i32 * self.width();
			let top = item.rcItem.top;
			let rect = RECT {
				left: left + gap,
				top: top + gap,
				right: left + self.width() - gap,
				bottom: top + self.height() - gap,
			};
			let selected = index == self.selected.get();
			// 選択時は名前の背景と前景色を対にして切り替える
			let (bg, fg) = if selected {
				(active, highlight)
			} else {
				(normal, text)
			};
			fill(dc, &rect, bg);
			let image = RECT {
				left: left + self.unit,
				top: top + self.unit,
				right: left + self.unit + width,
				bottom: top + self.unit + height,
			};
			// 旧配色の余白を表示せず、現在の配色の画像が届くまで案内する
			let preview = cache
				.as_ref()
				.filter(|_| self.dark.get() == dark)
				.and_then(|map| map.get(&index));
			match preview.and_then(|thumbnail| thumbnail.image.as_ref()) {
				Some(bitmap) => blit(dc, image, bitmap),
				_ => {
					// 不正な画像を読み込み待ちと区別する
					let notice = if preview.is_some() {
						self.labels.gallery_failed
					} else {
						self.labels.gallery_loading
					};
					fill(dc, &image, base);
					label(dc, image, notice, text);
				}
			}
			let name = path
				.file_name()
				.unwrap_or(path.as_os_str())
				.to_string_lossy();
			label(
				dc,
				RECT {
					top: image.bottom,
					bottom: rect.bottom,
					..image
				},
				&name,
				fg,
			);
		}
		// SAFETY: 描画通知から戻る前にフォント、色と背景モードをまとめて復元する。
		unsafe { gdi::RestoreDC(dc, saved) };
	}
}

//------------------------------------------------------------------------------
/** 同期描画中の dc の指定範囲 rect を color で塗ります。システム所有のブラシを借用します。 */
//------------------------------------------------------------------------------
fn fill(dc: gdi::HDC, rect: &RECT, color: u32) {
	// SAFETY: 呼び出し元が DC の状態を保存しており、同期中にだけ矩形を貸す。
	unsafe {
		gdi::SetDCBrushColor(dc, color);
		gdi::FillRect(dc, rect, gdi::GetStockObject(gdi::DC_BRUSH));
	}
}

//------------------------------------------------------------------------------
/** dc の rect に指定色 color で text を一行に収めます。長いファイル名は末尾を省略します。 */
//------------------------------------------------------------------------------
fn label(dc: gdi::HDC, mut rect: RECT, text: &str, color: u32) {
	let format = gdi::DT_SINGLELINE
		| gdi::DT_CENTER
		| gdi::DT_VCENTER
		| gdi::DT_END_ELLIPSIS
		| gdi::DT_NOPREFIX;
	// SAFETY: 借用した DC と終端付きの文字列と可変矩形は同期描画中有効。
	unsafe {
		gdi::SetTextColor(dc, color);
		gdi::DrawTextW(dc, wide(text).as_ptr(), -1, &mut rect, format);
	}
}

//------------------------------------------------------------------------------
/** bitmap を借用して dc の同寸法の rect へ転送します。転送失敗時も画像の所有権は維持します。 */
//------------------------------------------------------------------------------
fn blit(dc: gdi::HDC, rect: RECT, bitmap: &Preview) {
	// SAFETY: 通知中だけ専用 DC を作り、未選択の画像を借りて元の選択に戻した後に破棄する。
	unsafe {
		let source = gdi::CreateCompatibleDC(dc);
		// 作成失敗時には既存の描画先を変更しない
		if !source.is_null() {
			let old = gdi::SelectObject(source, bitmap.0);
			// 元画像が選択できた場合にだけ転送し、選択を解除する
			if !old.is_null() {
				gdi::BitBlt(
					dc,
					rect.left,
					rect.top,
					rect.right - rect.left,
					rect.bottom - rect.top,
					source,
					0,
					0,
					gdi::SRCCOPY,
				);
				gdi::SelectObject(source, old);
			}
			gdi::DeleteDC(source);
		}
	}
}

//------------------------------------------------------------------------------
/** 親 owner と子 list が生存する UI スレッドで cards の描画を登録し、失敗時は前の表示を維持します。 */
//------------------------------------------------------------------------------
pub(super) fn install(owner: HWND, list: HWND, cards: &Rc<Cards>) -> io::Result<()> {
	// SAFETY: UI 上の画面に子ハンドルの値だけを渡し、表へのポインターは登録しない。
	frame::check(unsafe { Shell::SetWindowSubclass(owner, Some(notify), LIST, list as usize) })?;
	DISPLAY.with(|slot| slot.replace(Some((list, Rc::downgrade(cards)))));
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 一覧の同期描画とリサイズを処理し、その他は親の手続きへ渡します。
 *
 * # Safety
 *
 * owner を作成した UI スレッドで、OS の msg に対応する word と param を受け取ります。
 * id と list は登録時の識別子と子ウィンドウの値です。通知のポインターは保存しません。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn notify(
	owner: HWND,
	msg: u32,
	word: usize,
	param: isize,
	id: usize,
	list: usize,
) -> isize {
	// 表示し直す前の画面の通知で新しい一覧を参照しない
	let cards = || {
		DISPLAY.with_borrow(|slot| {
			slot.as_ref()
				.filter(|(window, _)| *window as usize == list)
				.and_then(|(_, weak)| weak.upgrade())
		})
	};
	// 直接の子からの同期通知だけを参照する
	match msg {
		wm::WM_DRAWITEM if word == LIST && param != 0 => {
			// SAFETY: OS から今回の描画通知中に貸された構造体を同期中だけ参照する。
			let item = unsafe { &*(param as *const DRAWITEMSTRUCT) };
			// 空行の通知や旧画面への描画要求には応じない
			if item.hwndItem as usize == list
				&& item.itemID != u32::MAX
				&& let Some(cards) = cards()
			{
				cards.draw(item);
				return 1;
			}
		}
		wm::WM_GETMINMAXINFO if param != 0 => {
			// 縮小時にも最低一枚分と状態欄を残す
			if let Some(cards) = cards() {
				// SAFETY: OS がこの通知中に限り書き込みを許した追跡下限を変更する。
				let min = unsafe { &mut (*(param as *mut wm::MINMAXINFO)).ptMinTrackSize };
				min.x = cards.width() + 64;
				min.y = cards.height() + 100;
				return 0;
			}
		}
		wm::WM_SIZE if word != wm::SIZE_MINIMIZED as usize => {
			// 枠のドラッグ中にも列数とスクロール範囲を更新し、読み込みは主ループへ任せる
			if let Some(cards) = cards() {
				// SAFETY: UI スレッドが所有する画面から同期呼び出し中だけ子を借用する。
				let status = unsafe { wm::GetDlgItem(owner, STATUS as i32) };
				// 配置の失敗時は選択を保持し、次回のサイズ通知で再試行する
				let _ = cards.arrange(owner, list as HWND, status);
			}
		}
		wm::WM_NCDESTROY => {
			// SAFETY: 同じ画面に対して登録した手続きだけを破棄時に解除する。
			unsafe { Shell::RemoveWindowSubclass(owner, Some(notify), id) };
		}
		_ => {}
	}
	// SAFETY: 受け取った引数を保持せず OS の次の手続きへ転送する。
	unsafe { Shell::DefSubclassProc(owner, msg, word, param) }
}

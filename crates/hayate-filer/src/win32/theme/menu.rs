//------------------------------------------------------------------------------
/*!
 * - ファイル: menu.rs
 * - 概要: 主画面とテキストエディターの既存メニューを暗い配色で描画します。
 * - バージョン: 01.01.02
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

use super::{MUTED, PANEL, SELECT, TEXT, dark, paint};
use std::{cell::RefCell, ptr::null_mut, rc::Rc};
use windows_sys::Win32::{
	Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
	Graphics::Gdi as gdi,
	UI::{Controls as cc, Shell, WindowsAndMessaging as wm},
};

/// 画面の配色処理とは別に、メニュー通知だけを受け取る識別子です。
const ID: usize = 0x484d;
/// メニュー項目に登録するのは専用の番号だけで、Rust 側のポインターは渡しません。
const FIRST: usize = ID << 16;
/// 同じ画面で右クリック中にもバーの再描画と混同しないための番号です。
const POPUP: usize = FIRST + 0x10000;

/// 内容と操作番号は Windows 側に残し、描画とアクセスキーの照合に必要な表示名だけを複製します。
struct Item {
	/// 親画面が所有する階層内のメニューです。
	menu: wm::HMENU,
	/// この階層での位置です。
	position: u32,
	/// タブまでの表示文字列です。
	label: Vec<u16>,
	/// 右端のショートカット表記です。
	key: Vec<u16>,
}

/// 所有ウィンドウのメニューと同じ期間だけ保持する UI スレッド用の描画資源です。
struct Bar {
	/// 画面が所有する最上位のメニューです。
	root: wm::HMENU,
	/// バーと一時メニューを区別する項目番号の起点です。
	first: usize,
	/// バーと各階層の項目です。
	items: Vec<Item>,
	/// 項目のない余白にも適用する所有ブラシです。
	brush: gdi::HBRUSH,
	/// 計測と描画の両方に使う MS UI Gothic です。
	font: gdi::HFONT,
}

thread_local! {
	/// 同期通知を受けるときは対象画面の Rc だけを取り出し、再入中は表を借用しません。
	static BARS: RefCell<Vec<(HWND, Rc<Bar>)>> = const { RefCell::new(Vec::new()) };
}

impl Drop for Bar {
	//------------------------------------------------------------------------------
	/** UI スレッドで背景の解除またはメニューの破棄後に、自身が作成した資源だけを解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: いずれも本画面が所有し、描画中は Rc が生存するため選択解除後に解放できます。
		unsafe {
			// 作成途中で失敗した場合は未取得のブラシを解放しない。
			if !self.brush.is_null() {
				gdi::DeleteObject(self.brush);
			}
			gdi::DeleteObject(self.font);
		}
	}
}

//------------------------------------------------------------------------------
/** メニューの label に含まれる最初のアクセスキーを取得し、二重の & は表示用として読み飛ばします。 */
//------------------------------------------------------------------------------
fn mnemonic(label: &[u16]) -> Option<char> {
	let mut units = label.iter();
	// 最初の単独の & が見つかるか、ラベルが終わるまで調べる。
	while let Some(&unit) = units.next() {
		// 通常の文字では次の文字を消費しない。
		if unit == u16::from(b'&') {
			let next = *units.next()?;
			// アクセスキーは言語ファイルと同じ英字で大小文字を区別しない。
			if next != u16::from(b'&') {
				return char::from_u32(u32::from(next)).map(|c| c.to_ascii_lowercase());
			}
		}
	}
	None
}

impl Bar {
	//------------------------------------------------------------------------------
	/** UI 所有の root を走査し、first から始まる描画情報を作ります。失敗時はメニューを変更しません。 */
	//------------------------------------------------------------------------------
	fn new(root: wm::HMENU, first: usize) -> Option<Self> {
		let (font, _) = crate::win32::frame::make_font(crate::settings::DEFAULT_FONT).ok()?;
		let mut bar = Self {
			root,
			first,
			items: Vec::new(),
			// SAFETY: 作成したブラシの解放は Bar が引き受けます。
			brush: unsafe { gdi::CreateSolidBrush(PANEL) },
			font,
		};
		// 項目以外の背景も同じ色にできる場合だけ独自描画を開始する。
		if bar.brush.is_null() {
			return None;
		}
		bar.collect(root)?;
		Some(bar)
	}

	//------------------------------------------------------------------------------
	/** menu の文字列と子の階層を順番に記録します。元から独自描画や項目データがある場合は処理を見送ります。 */
	//------------------------------------------------------------------------------
	fn collect(&mut self, menu: wm::HMENU) -> Option<()> {
		// SAFETY: 同じ UI スレッドで保持するメニューを参照し、文字数に終端分を足して出力先を確保します。
		unsafe {
			let count = u32::try_from(wm::GetMenuItemCount(menu)).ok()?;
			// 現在の階層を先頭から末尾までたどり、子のある位置でその階層にも降りる。
			for position in 0..count {
				let mut info = wm::MENUITEMINFOW {
					cbSize: size_of::<wm::MENUITEMINFOW>() as u32,
					fMask: wm::MIIM_FTYPE | wm::MIIM_STRING | wm::MIIM_SUBMENU | wm::MIIM_DATA,
					..Default::default()
				};
				// 独自の状態を持つ別のメニューは標準の処理に任せる。
				if wm::GetMenuItemInfoW(menu, position, 1, &mut info) == 0
					|| info.fType & (wm::MFT_OWNERDRAW | wm::MFT_BITMAP) != 0
					|| info.dwItemData != 0
				{
					return None;
				}
				// 区切りは標準メニューに任せ、選択できる項目には変換しない。
				if info.fType & wm::MFT_SEPARATOR != 0 {
					continue;
				}
				let mut label = vec![0u16; info.cch as usize + 1];
				let count = wm::GetMenuStringW(
					menu,
					position,
					label.as_mut_ptr(),
					label.len() as i32,
					wm::MF_BYPOSITION,
				);
				// 表示文字列の取得に失敗したまま空のメニューを登録しない。
				if count <= 0 {
					return None;
				}
				label.truncate(count as usize);
				let key = match label.iter().position(|&c| c == 9) {
					Some(i) => {
						let key = label.split_off(i + 1);
						label.pop();
						key
					}
					None => Vec::new(),
				};
				self.items.push(Item {
					menu,
					position,
					label,
					key,
				});
				// 文字コードとタブ幅などの入れ子も同じ画面の通知先にまとめる。
				if !info.hSubMenu.is_null() {
					self.collect(info.hSubMenu)?;
				}
			}
		}
		Some(())
	}

	//------------------------------------------------------------------------------
	/** on に合わせて描画形式と背景を切り替え、すべて適用できた場合に真を返します。操作番号と文字列は保持します。 */
	//------------------------------------------------------------------------------
	fn switch(&self, on: bool) -> bool {
		// SAFETY: UI が所有する同一メニュー内で値だけを送受信し、背景用のブラシは設定中保持します。
		unsafe {
			let background = wm::MENUINFO {
				cbSize: size_of::<wm::MENUINFO>() as u32,
				fMask: wm::MIM_BACKGROUND | wm::MIM_APPLYTOSUBMENUS,
				// 暗色を解除するときは独自ブラシを外す
				hbrBack: if on { self.brush } else { null_mut() },
				..Default::default()
			};
			let mut ok = wm::SetMenuInfo(self.root, &background) != 0;
			// 途中の失敗でも、復元可能な項目を残さず最後まで処理する。
			for (index, item) in self.items.iter().enumerate() {
				let mut info = wm::MENUITEMINFOW {
					cbSize: size_of::<wm::MENUITEMINFOW>() as u32,
					fMask: wm::MIIM_FTYPE | wm::MIIM_DATA,
					..Default::default()
				};
				// 実行中のラジオ項目の変更を保つため、最新の種類を読み直す。
				if wm::GetMenuItemInfoW(item.menu, item.position, 1, &mut info) == 0 {
					ok = false;
					continue;
				}
				// 文字列と子メニューを再登録せず、独自描画の指定だけを着脱する。
				if on {
					info.fType |= wm::MFT_OWNERDRAW;
					info.dwItemData = self.first + index;
				} else {
					info.fType &= !wm::MFT_OWNERDRAW;
					info.dwItemData = 0;
				}
				ok &= wm::SetMenuItemInfoW(item.menu, item.position, 1, &info) != 0;
			}
			ok
		}
	}
}

//------------------------------------------------------------------------------
/** UI 所有の h に対応する描画情報だけを取得し、登録表への借用は返しません。 */
//------------------------------------------------------------------------------
fn current(h: HWND) -> Option<Rc<Bar>> {
	BARS.with_borrow(|bars| {
		bars.iter()
			.find(|(owner, bar)| *owner == h && bar.first == FIRST)
			.map(|(_, bar)| bar.clone())
	})
}

//------------------------------------------------------------------------------
/** UI スレッドで h の既存メニューを現在の配色にします。生成失敗時は標準のメニューを残します。 */
//------------------------------------------------------------------------------
pub(super) fn apply(h: HWND) {
	// SAFETY: UI の生成・切り替え中だけ親が保持しているメニューを借ります。
	let root = unsafe { wm::GetMenu(h) };
	// 所有メニューのない補助画面には登録しない。
	if root.is_null() {
		return;
	}
	let on = dark();
	let old = current(h);
	// 同じメニューのチェック表示更新では描画情報を作り直さない。
	if let Some(bar) = &old
		&& bar.root == root
	{
		// 戻しきれない項目があれば使用中の資源は画面の破棄まで保持する。
		if on || !bar.switch(false) {
			return;
		}
	}
	BARS.with_borrow_mut(|bars| bars.retain(|(owner, bar)| *owner != h || bar.first != FIRST));
	// 配色を変える前に計測と描画の通知先を確保する。
	if on {
		// メニューの構築に失敗したら既存の表示を残す
		let Some(bar) = Bar::new(root, FIRST).map(Rc::new) else {
			return;
		};
		// SAFETY: 親と同じスレッドで登録し、コールバックへアプリのポインターは渡しません。
		if unsafe { Shell::SetWindowSubclass(h, Some(procedure), ID, 0) } == 0 {
			return;
		}
		BARS.with_borrow_mut(|bars| bars.push((h, bar.clone())));
		// 部分的に設定した場合は全項目を標準に戻す。
		if !bar.switch(true) && bar.switch(false) {
			BARS.with_borrow_mut(|bars| bars.retain(|(_, b)| !Rc::ptr_eq(b, &bar)));
		}
	}
	// SAFETY: メニューが接続済みの親へ再計測と再描画を要求します。
	unsafe { wm::DrawMenuBar(h) };
}

/// 右クリックメニューを追跡している間だけ有効な描画情報です。
struct Temporary(Rc<Bar>);

impl Drop for Temporary {
	//------------------------------------------------------------------------------
	/** 呼び出し側がポップアップを破棄する前に、元の表示とその画面の受信状態を復元します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// 復元に失敗した場合はブラシを利用中の可能性があるため、親を閉じるまで保持する。
		if self.0.switch(false) {
			BARS.with_borrow_mut(|bars| bars.retain(|(_, bar)| !Rc::ptr_eq(bar, &self.0)));
		}
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで h を所有者とする自前の popup に現在の色を適用し、追跡処理 f の選択番号を返します。
 * f は呼び出しが戻るまでメニューを保持します。描画準備ができなければ標準表示のまま追跡します。
 */
//------------------------------------------------------------------------------
pub(crate) fn track(h: HWND, popup: wm::HMENU, f: impl FnOnce() -> i32) -> i32 {
	// 明るい配色では既存のメニューへ手を加えない。
	if !dark() {
		return f();
	}
	// 組み立て中の失敗では表示と操作を標準処理に委ねる。
	let Some(bar) = Bar::new(popup, POPUP).map(Rc::new) else {
		return f();
	};
	// SAFETY: 同じ UI スレッド上の親に、メニューバーと共用する通知先を一度だけ登録します。
	if unsafe { Shell::SetWindowSubclass(h, Some(procedure), ID, 0) } == 0 {
		return f();
	}
	BARS.with_borrow_mut(|bars| bars.push((h, bar.clone())));
	let temporary = Temporary(bar);
	// 中途半端に配色された状態で追跡を始めない。
	if !temporary.0.switch(true) {
		drop(temporary);
	}
	f()
}

//------------------------------------------------------------------------------
/** UI 所有の h に対し、通知された項目番号 data を登録したメニューを特定します。 */
//------------------------------------------------------------------------------
fn by_item(h: HWND, data: usize) -> Option<Rc<Bar>> {
	BARS.with_borrow(|bars| {
		bars.iter()
			.rev()
			.find(|(owner, bar)| *owner == h && bar.item(data).is_some())
			.map(|(_, bar)| bar.clone())
	})
}

impl Bar {
	//------------------------------------------------------------------------------
	/** OS の通知に付いた data をこの画面の項目へ戻します。別の描画処理の番号は無視します。 */
	//------------------------------------------------------------------------------
	fn item(&self, data: usize) -> Option<&Item> {
		self.items.get(data.checked_sub(self.first)?)
	}

	//------------------------------------------------------------------------------
	/** 画面と互換のメモリー DC で計測通知 m に幅と高さを返します。作成失敗時は標準処理に委ねます。 */
	//------------------------------------------------------------------------------
	fn measure(&self, m: &mut cc::MEASUREITEMSTRUCT) -> Option<LRESULT> {
		let item = self.item(m.itemData)?;
		// SAFETY: メニュー計測中に親の非クライアント領域へ再入せず、専用 DC の書体を戻してから解放します。
		unsafe {
			let dc = gdi::CreateCompatibleDC(null_mut());
			// 描画先を得られないときは通知の値を変更しない。
			if dc.is_null() {
				return None;
			}
			let previous = gdi::SelectObject(dc, self.font);
			let mut label = RECT::default();
			let mut key = RECT::default();
			let flags = gdi::DT_SINGLELINE | gdi::DT_CALCRECT;
			gdi::DrawTextW(
				dc,
				item.label.as_ptr(),
				item.label.len() as i32,
				&mut label,
				flags,
			);
			// キー表記のない項目では空配列の先頭を OS へ渡さない。
			if !item.key.is_empty() {
				gdi::DrawTextW(
					dc,
					item.key.as_ptr(),
					item.key.len() as i32,
					&mut key,
					flags | gdi::DT_NOPREFIX,
				);
			}
			gdi::SelectObject(dc, previous);
			gdi::DeleteDC(dc);
			let height = wm::GetSystemMetrics(wm::SM_CYMENU).max(label.bottom + 4);
			// ポップアップにはチェック、ショートカット、子メニュー矢印の余白を確保する。
			let gap = if self.first == FIRST && item.menu == self.root {
				8
			} else {
				3 * height
			};
			m.itemWidth = (label.right + key.right + gap) as u32;
			m.itemHeight = height as u32;
			Some(1)
		}
	}

	//------------------------------------------------------------------------------
	/** 通知 d の矩形内に選択色、チェック、ラベルとキーを描きます。使用後は DC の設定を復元します。 */
	//------------------------------------------------------------------------------
	fn draw(&self, d: &cc::DRAWITEMSTRUCT) -> Option<LRESULT> {
		let item = self.item(d.itemData)?;
		let dc = d.hDC;
		let state = d.itemState;
		// 無効項目とキーボードによる選択を含めて OS の状態を反映する。
		let fg = if state & (cc::ODS_DISABLED | cc::ODS_GRAYED) != 0 {
			MUTED
		} else {
			TEXT
		};
		// マウスで指した項目とキーボードの選択を同じ色にする。
		let bg = if state & (cc::ODS_SELECTED | cc::ODS_HOTLIGHT) != 0 {
			SELECT
		} else {
			PANEL
		};
		let mut r = d.rcItem;
		// SAFETY: 通知中に限って OS の DC を借り、変更前の状態を保存して指定矩形内だけに描きます。
		unsafe {
			let saved = gdi::SaveDC(dc);
			// 借りた DC を復元できないときは独自描画を始めない。
			if saved == 0 {
				return None;
			}
			gdi::IntersectClipRect(dc, r.left, r.top, r.right, r.bottom);
			paint::fill(dc, &r, bg);
			gdi::SetTextColor(dc, fg);
			gdi::SetBkMode(dc, gdi::TRANSPARENT as i32);
			gdi::SelectObject(dc, self.font);
			let flags = gdi::DT_SINGLELINE | gdi::DT_VCENTER;
			let mut caption = flags;
			// マウス操作中は OS が指示した場合だけアクセスキーの下線を隠す。
			if state & cc::ODS_NOACCEL != 0 {
				caption |= gdi::DT_HIDEPREFIX;
			}
			// バーは中央、ポップアップは左右の記号位置を残して左寄せにする。
			if self.first == FIRST && item.menu == self.root {
				caption |= gdi::DT_CENTER;
			} else {
				let pad = r.bottom - r.top;
				// 言語とタブ幅などで、現在設定されている項目を明示する。
				if state & cc::ODS_CHECKED != 0 {
					let mut icon = RECT {
						right: r.left + pad,
						..r
					};
					let dot = [0x25cf];
					gdi::DrawTextW(dc, dot.as_ptr(), 1, &mut icon, flags | gdi::DT_CENTER);
				}
				r.left += pad;
				r.right -= pad;
				// キー表示の右端をそろえ、キー表記内の記号はそのまま描く。
				if !item.key.is_empty() {
					gdi::DrawTextW(
						dc,
						item.key.as_ptr(),
						item.key.len() as i32,
						&mut r,
						flags | gdi::DT_RIGHT | gdi::DT_NOPREFIX,
					);
				}
			}
			gdi::DrawTextW(
				dc,
				item.label.as_ptr(),
				item.label.len() as i32,
				&mut r,
				caption,
			);
			gdi::RestoreDC(dc, saved);
		}
		Some(1)
	}

	//------------------------------------------------------------------------------
	/** 開いている menu のアクセスキー key を処理します。対象がなければ標準処理に委ねます。 */
	//------------------------------------------------------------------------------
	fn access(&self, menu: wm::HMENU, key: WPARAM) -> Option<LRESULT> {
		let key = char::from_u32((key & 0xffff) as u32)?.to_ascii_lowercase();
		let item = self
			.items
			.iter()
			.find(|i| i.menu == menu && mnemonic(&i.label) == Some(key))?;
		// SAFETY: この画面のメニュー項目について、有効状態と位置だけを同期照会します。
		let state = unsafe { wm::GetMenuState(menu, item.position, wm::MF_BYPOSITION) };
		// 無効な項目はキーボードでも起動させない。
		if state & wm::MFS_DISABLED != 0 {
			return None;
		}
		Some(((wm::MNC_EXECUTE << 16) | item.position) as isize)
	}
}

//------------------------------------------------------------------------------
/**
 * 登録した画面 h のメニューに関係する通知だけを処理し、ほかは元の手順へ渡します。
 *
 * # Safety
 * 同一 UI スレッドで Windows が登録済みサブクラスへ同期通知し、l は各通知の間だけ有効とします。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn procedure(
	h: HWND,
	msg: u32,
	w: WPARAM,
	l: LPARAM,
	id: usize,
	_: usize,
) -> LRESULT {
	// SAFETY: 自身を登録した画面の同期通知を扱い、構造体を参照するのは該当通知の有効期間に限ります。
	unsafe {
		// 最終通知で登録を外し、標準手順がメニューを使い終えてから描画資源を解放する。
		if msg == wm::WM_NCDESTROY {
			Shell::RemoveWindowSubclass(h, Some(procedure), id);
			let result = Shell::DefSubclassProc(h, msg, w, l);
			BARS.with_borrow_mut(|bars| bars.retain(|(owner, _)| *owner != h));
			return result;
		}
		// 制御用のウィンドウ独自の通知もあるので、メニュー項目だけ処理を引き受ける。
		if matches!(msg, wm::WM_MEASUREITEM | wm::WM_DRAWITEM | wm::WM_MENUCHAR)
			&& l != 0
			&& let Ok(Some(result)) = std::panic::catch_unwind(|| {
				// コントロール ID がゼロでメニュー種別のときだけ描画情報を使う。
				match msg {
					wm::WM_MEASUREITEM
						if w == 0
							&& (*(l as *const cc::MEASUREITEMSTRUCT)).CtlType == cc::ODT_MENU =>
					{
						let m = &mut *(l as *mut cc::MEASUREITEMSTRUCT);
						by_item(h, m.itemData)?.measure(m)
					}
					wm::WM_DRAWITEM
						if w == 0
							&& (*(l as *const cc::DRAWITEMSTRUCT)).CtlType == cc::ODT_MENU =>
					{
						let d = &*(l as *const cc::DRAWITEMSTRUCT);
						by_item(h, d.itemData)?.draw(d)
					}
					wm::WM_MENUCHAR => {
						let menu = l as wm::HMENU;
						let bar = BARS.with_borrow(|bars| {
							bars.iter()
								.rev()
								.find(|(owner, bar)| {
									*owner == h && bar.items.iter().any(|item| item.menu == menu)
								})
								.map(|(_, bar)| bar.clone())
						})?;
						bar.access(menu, w)
					}
					_ => None,
				}
			}) {
			return result;
		}
		Shell::DefSubclassProc(h, msg, w, l)
	}
}

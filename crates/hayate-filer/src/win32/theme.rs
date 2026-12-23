//------------------------------------------------------------------------------
/*!
 * - ファイル: theme.rs
 * - 概要: 共通配色を全画面と標準部品へ適用します。
 * - バージョン: 01.02.00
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

pub(super) mod menu;
mod paint;
mod tabs;

use std::{
	cell::Cell,
	ptr::{null, null_mut},
};
use windows_sys::{
	Win32::{
		Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
		Graphics::{Dwm, Gdi as gdi},
		System::Threading::GetCurrentThreadId,
		UI::{Controls as cc, Shell, WindowsAndMessaging as wm},
	},
	core::w,
};

/// 本文と一覧の背景色です。共通色は Win32 の COLORREF 順です。
pub(super) const BASE: u32 = 0x24201e;
/// GDI+ のプレビュー余白用に本文色を不透明な ARGB 順に変換します。
pub(super) const PREVIEW: u32 = 0xff00_0000 | (BASE.swap_bytes() >> 8);
/// 補助領域の背景色です。
pub(super) const PANEL: u32 = 0x322c29;
/// 本文と見出しの文字色です。
pub(super) const TEXT: u32 = 0xefe9e6;
/// 選択中の面の背景色です。
pub(super) const SELECT: u32 = 0x8a5726;
/// 操作できない項目の文字色です。
const MUTED: u32 = 0xa69f99;
/// 描画時のクラス名取得を省くために保持する部品の種別です。
const TAB: usize = 1;
/// 一覧は列見出しからの描画通知を受け取ります。
const LIST: usize = 2;
/// 自前の画面とバンド内のコンテナです。
const FRAME: usize = 3;
/// 設定のグループ枠では見出しに共通の文字色を使います。
const GROUP: usize = 4;
/// このサブクラス専用の識別子です。
const ID: usize = 0x4846;

thread_local! {
	/// UI スレッドだけで初期化し、再入した描画からも借用せず参照します。
	static DARK: Cell<bool> = const { Cell::new(false) };
}

//------------------------------------------------------------------------------
/** UI スレッドで独自描画に使う配色を取得します。 */
//------------------------------------------------------------------------------
pub(super) fn dark() -> bool {
	DARK.get()
}

//------------------------------------------------------------------------------
/** 画面の生成前または一括再描画の前に配色を確定します。 */
//------------------------------------------------------------------------------
pub(super) fn set(value: bool) {
	DARK.set(value)
}

//------------------------------------------------------------------------------
/** 配色を示すボタンの押下状態を同期します。 */
//------------------------------------------------------------------------------
pub(super) fn sync(button: HWND) {
	// SAFETY: 呼出元が所有する標準ボタンに値だけを送ります。
	unsafe {
		wm::SendMessageW(button, wm::BM_SETCHECK, usize::from(dark()), 0);
	}
}

//------------------------------------------------------------------------------
/** UI スレッドでメニューの作成後や切替後に共通配色を適用します。 */
//------------------------------------------------------------------------------
pub(super) fn apply_menu(parent: HWND) {
	menu::apply(parent);
}

//------------------------------------------------------------------------------
/** 表示メニューの新規作成と切替の両方でチェックを更新します。 */
//------------------------------------------------------------------------------
pub(super) fn menu(parent: HWND) {
	apply_menu(parent);
	// SAFETY: 主画面が保持しているメニューを借り、識別子で表示を更新します。
	unsafe {
		let view = wm::GetSubMenu(wm::GetMenu(parent), 1);
		// 表示メニューを取得できたときだけ状態を更新する
		if !view.is_null() {
			wm::CheckMenuItem(
				view,
				super::DARK as u32,
				// 暗色配色の有効時にチェックを付ける
				if dark() {
					wm::MF_CHECKED
				} else {
					wm::MF_UNCHECKED
				},
			);
		}
	}
}

//------------------------------------------------------------------------------
/** 同じスレッドの部品を識別します。失敗時は空文字で標準描画を保ちます。 */
//------------------------------------------------------------------------------
fn class(h: HWND) -> String {
	let mut buf = [0u16; 128];
	// SAFETY: 呼出し中だけ固定長の出力先を貸します。
	let len = unsafe { wm::GetClassNameW(h, buf.as_mut_ptr(), buf.len() as i32) };
	String::from_utf16_lossy(&buf[..len as usize])
}

//------------------------------------------------------------------------------
/** 生成された自前画面と子だけに一度登録します。失敗時は標準操作を維持します。 */
//------------------------------------------------------------------------------
pub(super) fn attach(h: HWND) {
	// SAFETY: 作成スレッドでのみ登録し、アプリの参照やポインターを保持させません。
	unsafe {
		let mut kind = 0;
		// 同じ部品への描画処理の重複登録を防ぐ
		if Shell::GetWindowSubclass(h, Some(procedure), ID, &mut kind) != 0 {
			return;
		}
		let name = class(h);
		kind = match name.as_str() {
			"Button"
				if wm::GetWindowLongW(h, wm::GWL_STYLE) & wm::BS_TYPEMASK == wm::BS_GROUPBOX =>
			{
				GROUP
			}
			"SysTabControl32" => TAB,
			"SysListView32" => LIST,
			s if s.starts_with("HayateFiler") => FRAME,
			_ => 0,
		};
		// 登録に成功した部品へ現在の暗色設定を反映する
		if Shell::SetWindowSubclass(h, Some(procedure), ID, kind) != 0 && dark() {
			apply(h, &name);
		}
	}
}

//------------------------------------------------------------------------------
/** 作成時または切替時に標準色を設定します。OS が未対応の枠はそのままにします。 */
//------------------------------------------------------------------------------
fn apply(h: HWND, name: &str) {
	let on = dark();
	// SAFETY: 同一 UI スレッドで生存する部品へ静的文字列または数値を同期送信します。
	unsafe {
		// タイトルバーの指定は最上位の画面に限定する
		if wm::GetWindowLongW(h, wm::GWL_STYLE) as u32 & wm::WS_CHILD == 0 {
			let value = i32::from(on);
			Dwm::DwmSetWindowAttribute(
				h,
				Dwm::DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
				(&raw const value).cast(),
				size_of::<i32>() as u32,
			);
			return;
		}
		// ライト表示へ戻すときはテーマの強制を解除する
		let skin = if !on {
			null()
		} else {
			match name {
				"ComboBox" => w!("DarkMode_CFD"),
				"Edit" => w!("DarkMode_CFD"),
				_ => w!("DarkMode_Explorer"),
			}
		};
		// 標準部品の種類に合わせて配色方法を選ぶ
		if matches!(
			name,
			"SysListView32"
				| "SysTreeView32"
				| "Button"
				| "ComboBox"
				| "Edit"
				| "ListBox"
				| "ScrollBar"
				| "Static"
				| "msctls_updown32"
		) {
			cc::SetWindowTheme(h, skin, null());
		}
		let send = |msg, color: u32| wm::SendMessageW(h, msg, 0, color as isize);
		match name {
			"msctls_progress32" => {
				// テーマ描画中は標準進捗バーが指定色を無視するため、暗色時だけ解除する。
				let theme = if on { w!("") } else { null() };
				cc::SetWindowTheme(h, theme, theme);
				send(
					cc::PBM_SETBKCOLOR,
					// 進捗欄の背景を暗色または標準色に戻す
					if on { BASE } else { cc::CLR_DEFAULT as u32 },
				);
				send(
					cc::PBM_SETBARCOLOR,
					// 進捗の塗りを背景から識別できる色にする
					if on { 0xe3a352 } else { cc::CLR_DEFAULT as u32 },
				);
			}
			"SysListView32" => {
				send(
					cc::LVM_SETBKCOLOR,
					// 暗色を解除する場合は標準の背景に戻す
					if on {
						BASE
					} else {
						gdi::GetSysColor(gdi::COLOR_WINDOW)
					},
				);
				send(
					cc::LVM_SETTEXTBKCOLOR,
					// 文字の背後だけ旧背景が残るのを防ぐ
					if on {
						BASE
					} else {
						gdi::GetSysColor(gdi::COLOR_WINDOW)
					},
				);
				send(
					cc::LVM_SETTEXTCOLOR,
					// 一覧の前景を背景に合わせて戻す
					if on { TEXT } else { cc::CLR_DEFAULT as u32 },
				);
				let header = wm::SendMessageW(h, cc::LVM_GETHEADER, 0, 0) as HWND;
				// ヘッダーがある場合は列見出しにもテーマを適用する
				if !header.is_null() {
					cc::SetWindowTheme(header, skin, null());
				}
			}
			"SysTreeView32" => {
				send(
					cc::TVM_SETBKCOLOR,
					// ツリーの余白も各行と同色にする
					if on {
						BASE
					} else {
						gdi::GetSysColor(gdi::COLOR_WINDOW)
					},
				);
				// ライト時はツリーに標準文字色を選ばせる
				send(cc::TVM_SETTEXTCOLOR, if on { TEXT } else { u32::MAX });
				send(
					cc::TVM_SETLINECOLOR,
					// 階層線が本文より目立たないようにする
					if on { MUTED } else { cc::CLR_DEFAULT as u32 },
				);
			}
			"ReBarWindow32" => {
				let mut band = cc::REBARBANDINFOW {
					cbSize: size_of::<cc::REBARBANDINFOW>() as u32,
					fMask: cc::RBBIM_COLORS,
					// バンド名を配色に応じた文字色で表示する
					clrFore: if on {
						TEXT
					} else {
						gdi::GetSysColor(gdi::COLOR_BTNTEXT)
					},
					// 各バンドの背景を周囲のパネルとそろえる
					clrBack: if on {
						PANEL
					} else {
						gdi::GetSysColor(gdi::COLOR_BTNFACE)
					},
					..Default::default()
				};
				// 移動後の表示順ですべてのバンドを塗り直す
				for i in 0..wm::SendMessageW(h, cc::RB_GETBANDCOUNT, 0, 0) {
					wm::SendMessageW(h, cc::RB_SETBANDINFOW, i as usize, &raw mut band as isize);
				}
				send(
					cc::RB_SETBKCOLOR,
					// バンドのない余白にも同じ背景色を設定する
					if on { PANEL } else { cc::CLR_DEFAULT as u32 },
				);
				send(
					cc::RB_SETTEXTCOLOR,
					// 共通の文字色をバンドの既定値に反映する
					if on { TEXT } else { cc::CLR_DEFAULT as u32 },
				);
			}
			_ => {}
		}
	}
}

//------------------------------------------------------------------------------
/** 自前画面だけを対象に、非表示の補助画面も含めて再描画します。 */
//------------------------------------------------------------------------------
pub(super) fn refresh(main: HWND, button: HWND) {
	sync(button);
	menu(main);
	refresh_windows();
}

//------------------------------------------------------------------------------
/** 現在の UI スレッドが所有する登録済みの画面だけを再配色します。 */
//------------------------------------------------------------------------------
pub(super) fn refresh_windows() {
	// SAFETY: 同じ UI スレッド内で登録済み画面だけを同期列挙します。
	unsafe {
		wm::EnumThreadWindows(GetCurrentThreadId(), Some(update), 1);
	}
}

//------------------------------------------------------------------------------
/** 登録済みの親または子の配色を更新します。
 *
 * # Safety
 * 同一スレッドの同期列挙中に有効な HWND と、最上位なら1を受け取ります。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn update(h: HWND, root: LPARAM) -> i32 {
	let mut kind = 0;
	// SAFETY: OS が同期列挙する生存中の画面を照合し、所有する子だけを順に更新します。
	unsafe {
		// テーマ処理に登録済みのウィンドウだけを更新する
		if Shell::GetWindowSubclass(h, Some(procedure), ID, &mut kind) != 0 {
			apply(h, &class(h));
			// 最上位のウィンドウでメニューの配色を扱う
			if root != 0 {
				// メニューを持たない補助画面の設定を省く
				if !wm::GetMenu(h).is_null() {
					apply_menu(h);
				}
				wm::EnumChildWindows(h, Some(update), 0);
				gdi::RedrawWindow(
					h,
					null(),
					null_mut(),
					gdi::RDW_INVALIDATE | gdi::RDW_ERASE | gdi::RDW_ALLCHILDREN | gdi::RDW_FRAME,
				);
			}
		}
	}
	1
}

//------------------------------------------------------------------------------
/** 標準部品の色通知と枠内の背景を扱います。それ以外は既存手順に渡します。
 *
 * # Safety
 * Windows の同一スレッドのサブクラス通知からのみ呼び、描画先は呼出中に限り借用します。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn procedure(
	h: HWND,
	msg: u32,
	w: WPARAM,
	l: LPARAM,
	id: usize,
	kind: usize,
) -> LRESULT {
	// SAFETY: 通知の種類ごとに OS が保証する引数だけを使い、借用した HDC を保存しません。
	unsafe {
		// 最後の通知でサブクラスの参照を解除する
		if msg == wm::WM_NCDESTROY {
			Shell::RemoveWindowSubclass(h, Some(procedure), id);
		// 明色時は標準の描画に任せる
		} else if dark() {
			match msg {
				wm::WM_ERASEBKGND if kind == FRAME => {
					let mut r = RECT::default();
					wm::GetClientRect(h, &mut r);
					paint::fill(w as _, &r, PANEL);
					return 1;
				}
				wm::WM_PAINT | wm::WM_PRINTCLIENT if kind == GROUP => {
					// グループ枠を描けた場合だけ既定処理を止める
					if paint::group(
						h,
						// 通常の再描画時には描画先を内部で取得する
						if msg == wm::WM_PAINT {
							null_mut()
						} else {
							w as _
						},
					) {
						return 0;
					}
				}
				wm::WM_PAINT | wm::WM_PRINTCLIENT if kind == TAB => {
					// タブの独自描画に成功したら二重描画を避ける
					if tabs::paint(
						h,
						// 印刷用に渡された描画先と通常描画を区別する
						if msg == wm::WM_PAINT {
							null_mut()
						} else {
							w as _
						},
					) {
						return 0;
					}
				}
				wm::WM_CTLCOLORSTATIC
				| wm::WM_CTLCOLORBTN
				| wm::WM_CTLCOLOREDIT
				| wm::WM_CTLCOLORLISTBOX
				| wm::WM_CTLCOLORDLG => {
					let child = l as HWND;
					let dc = w as gdi::HDC;
					let bg = match msg {
						wm::WM_CTLCOLOREDIT | wm::WM_CTLCOLORLISTBOX => BASE,
						wm::WM_CTLCOLORSTATIC
							if matches!(
								wm::GetDlgCtrlID(child) as usize,
								super::ACCENT | super::TAB_MARKER
							) =>
						{
							0xffa35b
						}
						wm::WM_CTLCOLORSTATIC if class(child) == "Edit" => BASE,
						_ => PANEL,
					};
					gdi::SetTextColor(
						dc,
						// 無効な入力欄を通常の文字色で強調しない
						if windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(child)
							!= 0
						{
							TEXT
						} else {
							MUTED
						},
					);
					gdi::SetBkColor(dc, bg);
					gdi::SetDCBrushColor(dc, bg);
					return gdi::GetStockObject(gdi::DC_BRUSH) as isize;
				}
				wm::WM_NOTIFY if l != 0 && (*(l as *const cc::NMHDR)).code == cc::NM_CUSTOMDRAW => {
					// 独自描画で処理できた部品だけ応答を返す
					if let Some(result) =
						paint::draw(&*(l as *const cc::NMCUSTOMDRAW), kind == LIST)
					{
						return result;
					}
				}
				_ => {}
			}
		}
		Shell::DefSubclassProc(h, msg, w, l)
	}
}

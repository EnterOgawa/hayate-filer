//------------------------------------------------------------------------------
/*!
 * - ファイル: thumbnails.rs
 * - 概要: スクリーンショットの編集結果を小さく並べて切替先を選びます。
 * - バージョン: 01.01.00
 * - 作成日: 2026/12/22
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
	Editor, HWND, RECT, Screen, Shell, Shot, TABS, cc, check, child, client, frame, gdi, io, kb,
	pages, ptr, w, wide, wm,
};
use crate::win32::workset_dialog;
use windows_sys::Win32::System::SystemServices::{SS_CENTER, SS_CENTERIMAGE};

const LIST: usize = 8610;
const SMALLER: usize = 8611;
const LARGER: usize = 8612;
const PERCENT: usize = 8613;
const OK: usize = 1;
const CANCEL: usize = 2;

//------------------------------------------------------------------------------
/** 正の寸法の撮影画像から透明な余白付きの一覧用画素を作ります。元画像を変更せず、縮小後の各画素で最大四点を平均します。 */
//------------------------------------------------------------------------------
fn thumbnail(image: &Shot, width: i32, height: i32, percent: i32) -> Vec<u8> {
	// 小さい撮影画像も倍率に応じて原寸より大きく表示する。
	let scale = (f64::from(width) / f64::from(image.width))
		.min(f64::from(height) / f64::from(image.height))
		.min(f64::from(percent) / 100.0);
	let w = (f64::from(image.width) * scale).round().max(1.0) as i32;
	let h = (f64::from(image.height) * scale).round().max(1.0) as i32;
	let left = (width - w) / 2;
	let top = (height - h) / 2;
	let area = RECT {
		left,
		top,
		right: left + w,
		bottom: top + h,
	};
	let mut pixels = vec![0; (width * height * 4) as usize];
	let samples = |pos: i32, span: i32, source: i32| {
		[1, 3].map(|offset| {
			((4 * pos + offset) as i64 * i64::from(source) / i64::from(4 * span)) as usize
		})
	};
	// 縦横の比率を保ち、画像外は透明にして一覧の背景色を見せる。
	for y in area.top..area.bottom {
		let [a, b] = samples(y - area.top, area.bottom - area.top, image.height)
			.map(|row| row * image.width as usize);
		for x in area.left..area.right {
			let [l, r] = samples(x - area.left, area.right - area.left, image.width);
			let dst = ((y * width + x) * 4) as usize;
			for channel in 0..3 {
				let sum: u16 = [a + l, a + r, b + l, b + r]
					.into_iter()
					.map(|index| u16::from(image.pixels[index * 4 + channel]))
					.sum();
				pixels[dst + channel] = ((sum + 2) / 4) as u8;
			}
			pixels[dst + 3] = 255;
		}
	}
	pixels
}

//------------------------------------------------------------------------------
/** UI スレッドで一覧のクリックをタブ切替通知に変え、枠の変更に追従します。子の配置失敗時も撮影画像を保ちます。 */
//------------------------------------------------------------------------------
unsafe extern "system" fn notify(
	owner: HWND,
	msg: u32,
	wp: usize,
	lp: isize,
	id: usize,
	unit: usize,
) -> isize {
	// SAFETY: 有効な子と通知中だけ借りられる構造体を UI スレッドで使用し、参照を保持しない。
	unsafe {
		let u = unit as i32;
		if msg == wm::WM_GETMINMAXINFO && lp != 0 {
			let min = &mut (*(lp as *mut wm::MINMAXINFO)).ptMinTrackSize;
			min.x = 36 * u;
			min.y = 15 * u;
			return 0;
		}
		if msg == wm::WM_SIZE && wp != wm::SIZE_MINIMIZED as usize {
			layout(owner, u);
		}
		if msg == wm::WM_NOTIFY
			&& wp == LIST
			&& lp != 0
			&& (*(lp as *const cc::NMHDR)).code == cc::NM_CLICK
			&& (*(lp as *const cc::NMITEMACTIVATE)).iItem >= 0
		{
			wm::PostMessageW(owner, frame::COMMAND, OK, 0);
		}
		if msg == wm::WM_NCDESTROY {
			Shell::RemoveWindowSubclass(owner, Some(notify), id);
		}
		Shell::DefSubclassProc(owner, msg, wp, lp)
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで owner 内の一覧とボタンを文字寸法 u に合わせます。移動に失敗した子は次のサイズ変更で再配置します。 */
//------------------------------------------------------------------------------
fn layout(owner: HWND, u: i32) {
	let area = client(owner);
	let y = area.bottom - 3 * u;
	// SAFETY: 同じ親で作成済みの子だけを移動し、画像リストの内容と選択は保持する。
	unsafe {
		wm::MoveWindow(
			child(owner, LIST),
			u,
			u,
			(area.right - 2 * u).max(1),
			(y - 2 * u).max(1),
			1,
		);
		for (id, x, width) in [
			(SMALLER, u, 9 * u),
			(PERCENT, 10 * u, 5 * u),
			(LARGER, 15 * u, 9 * u),
			(CANCEL, area.right - 9 * u, 8 * u),
		] {
			wm::MoveWindow(child(owner, id), x, y, width, 2 * u, 1);
		}
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで list の選択位置を返します。未選択または照会失敗なら None です。 */
//------------------------------------------------------------------------------
fn selected(list: HWND) -> Option<usize> {
	// SAFETY: 所有中の標準一覧に整数引数だけで問い合わせる。
	usize::try_from(unsafe {
		wm::SendMessageW(
			list,
			cc::LVM_GETNEXTITEM,
			usize::MAX,
			cc::LVNI_SELECTED as isize,
		)
	})
	.ok()
}

//------------------------------------------------------------------------------
/** UI スレッドで editor の全タブを unit と percent に合わせて描き、owner の一覧画像だけを交換します。作成失敗時は新しいリストを解放して元の表示を残します。 */
//------------------------------------------------------------------------------
fn resize_images(editor: &Editor, owner: HWND, unit: i32, percent: i32) -> io::Result<()> {
	let list = child(owner, LIST);
	let width = 15 * unit * percent / 100;
	let height = 9 * unit * percent / 100;
	let spacing = (width + unit) | ((height + 3 * unit) << 16);
	// SAFETY: 全画素を同期コピーし、画像の所有権を移す前に一時ビットマップを解放する。
	unsafe {
		let album = editor.album.borrow();
		let images =
			cc::ImageList_Create(width, height, cc::ILC_COLOR32, album.pages.len() as i32, 1);
		check(i32::from(images != 0))?;
		for doc in &album.pages {
			let pixels = thumbnail(&doc.image, width, height, percent);
			let bitmap = gdi::CreateBitmap(width, height, 1, 32, pixels.as_ptr().cast());
			let added = if bitmap.is_null() {
				false
			} else {
				let icon = cc::ImageList_Add(images, bitmap, ptr::null_mut());
				gdi::DeleteObject(bitmap);
				icon >= 0
			};
			if !added {
				let error = io::Error::last_os_error();
				cc::ImageList_Destroy(images);
				return Err(error);
			}
		}
		drop(album);
		// LVS_SHAREIMAGELISTS のない一覧が現在の画像を破棄する。取り外した旧リストだけをここで解放する。
		let old = wm::SendMessageW(
			list,
			cc::LVM_SETIMAGELIST,
			cc::LVSIL_NORMAL as usize,
			images,
		);
		if old != 0 {
			cc::ImageList_Destroy(old);
		}
		wm::SendMessageW(list, cc::LVM_SETICONSPACING, 0, spacing as isize);
		wm::SendMessageW(list, cc::LVM_ARRANGE, cc::LVA_DEFAULT as usize, 0);
		if let Some(index) = selected(list) {
			wm::SendMessageW(list, cc::LVM_ENSUREVISIBLE, index, 0);
		}
		wm::SetWindowTextW(child(owner, PERCENT), wide(&format!("{percent}%")).as_ptr());
		kb::EnableWindow(child(owner, SMALLER), i32::from(percent > 75));
		kb::EnableWindow(child(owner, LARGER), i32::from(percent < 200));
		kb::SetFocus(list);
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** UI スレッドで editor の撮影順に list へ項目を追加します。失敗時も親の破棄で子と項目を回収します。 */
//------------------------------------------------------------------------------
fn populate(editor: &Editor, list: HWND) -> io::Result<()> {
	let tabs = child(editor.frame.handle, TABS);
	let album = editor.album.borrow();
	// SAFETY: 一覧とタブは同じ UI スレッド上で存続し、文字列は挿入時に同期複写される。
	unsafe {
		// 表示名は途中のタブを閉じた場合でも元の番号を維持する。
		for (index, doc) in album.pages.iter().enumerate() {
			let name = pages::tab_name(tabs, index)?;
			let shot = &doc.image;
			let mut text = wide(&format!(
				"{}  ·  {} × {}",
				name.trim_end(),
				shot.width,
				shot.height
			));
			let row = cc::LVITEMW {
				mask: cc::LVIF_TEXT | cc::LVIF_IMAGE | cc::LVIF_STATE,
				iItem: index as i32,
				iImage: index as i32,
				stateMask: cc::LVIS_SELECTED | cc::LVIS_FOCUSED,
				state: if index == album.current {
					cc::LVIS_SELECTED | cc::LVIS_FOCUSED
				} else {
					0
				},
				pszText: text.as_mut_ptr(),
				..Default::default()
			};
			check(i32::from(
				wm::SendMessageW(list, cc::LVM_INSERTITEMW, 0, &raw const row as isize) >= 0,
			))?;
		}
		wm::SendMessageW(list, cc::LVM_ENSUREVISIBLE, album.current, 0);
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** UI スレッドで ui の設定を借りて一覧を開き、選ぶたびに editor の表示を切り替えます。終了時や生成・入力失敗時は最後に表示したタブを保ちます。 */
//------------------------------------------------------------------------------
pub(super) fn choose(editor: &Editor, ui: &Screen) -> io::Result<()> {
	let labels = editor.labels;
	workset_dialog::with_modal_owner(
		ui,
		editor.frame.handle,
		labels.gallery_title,
		(628, 506),
		|modal| {
			let list = modal.place(
				cc::WC_LISTVIEWW,
				"",
				wm::WS_TABSTOP
					| wm::WS_BORDER
					| cc::LVS_ICON
					| cc::LVS_SINGLESEL
					| cc::LVS_AUTOARRANGE
					| cc::LVS_SHOWSELALWAYS,
				LIST,
				(12, 12, 604, 446),
			)?;
			let owner = modal.handle;
			let unit = modal.units;
			let mut percent = 100;
			let close = modal.place(
				w!("BUTTON"),
				labels.viewer_close,
				wm::WS_TABSTOP,
				CANCEL,
				(0, 0, 1, 1),
			)?;
			for (id, label) in [(SMALLER, labels.viewer_out), (LARGER, labels.viewer_in)] {
				modal.place(w!("BUTTON"), label, wm::WS_TABSTOP, id, (0, 0, 1, 1))?;
			}
			modal.place(
				w!("STATIC"),
				"",
				SS_CENTER | SS_CENTERIMAGE,
				PERCENT,
				(0, 0, 1, 1),
			)?;
			// SAFETY: 表示前の専用ダイアログだけにサイズ枠を設定し、サブクラスには整数の文字寸法を渡す。
			unsafe {
				let style = wm::GetWindowLongW(owner, wm::GWL_STYLE);
				wm::SetWindowLongW(
					owner,
					wm::GWL_STYLE,
					style | (wm::WS_THICKFRAME | wm::WS_MAXIMIZEBOX) as i32,
				);
				check(Shell::SetWindowSubclass(
					owner,
					Some(notify),
					LIST,
					unit as usize,
				))?;
				// 編集画像の中央を隠しにくいよう、作業領域の右端を初期位置にする。
				let mut bounds = RECT::default();
				check(wm::GetWindowRect(owner, &mut bounds))?;
				let mut monitor = gdi::MONITORINFO {
					cbSize: size_of::<gdi::MONITORINFO>() as u32,
					..Default::default()
				};
				let screen =
					gdi::MonitorFromWindow(editor.frame.handle, gdi::MONITOR_DEFAULTTONEAREST);
				check(gdi::GetMonitorInfoW(screen, &mut monitor))?;
				let work = monitor.rcWork;
				let width = (bounds.right - bounds.left).min(work.right - work.left);
				let height = (bounds.bottom - bounds.top).min(work.bottom - work.top);
				let y = bounds.top.clamp(work.top, work.bottom - height);
				check(wm::SetWindowPos(
					owner,
					ptr::null_mut(),
					work.right - width,
					y,
					width,
					height,
					wm::SWP_FRAMECHANGED | wm::SWP_NOZORDER | wm::SWP_NOACTIVATE,
				))?;
			}
			layout(owner, unit);
			resize_images(editor, owner, unit, percent)?;
			populate(editor, list)?;
			modal.show(list);
			loop {
				let action = modal.next_filtered(close, &[], None, &[SMALLER, LARGER], |msg| {
					(msg.hwnd == list
						&& msg.message == wm::WM_KEYDOWN
						&& msg.wParam == usize::from(kb::VK_RETURN))
					.then_some(OK)
				})?;
				match action {
					OK => {
						if let Some(index) = selected(list) {
							editor.activate(index);
						}
					}
					SMALLER | LARGER => {
						let next =
							(percent + if action == SMALLER { -25 } else { 25 }).clamp(75, 200);
						if next != percent {
							resize_images(editor, owner, unit, next)?;
							percent = next;
						}
					}
					_ => return Ok(()),
				}
			}
		},
	)
}

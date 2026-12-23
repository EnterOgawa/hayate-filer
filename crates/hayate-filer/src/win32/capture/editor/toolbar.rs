//------------------------------------------------------------------------------
/*!
 * - ファイル: toolbar.rs
 * - 概要: 編集ボタンのアイコンと操作名の表示を管理します。
 * - バージョン: 01.04.00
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

use super::{
	CLOSE, COPY, DELETE, DISCARD, EDIT, HWND, PDF, REDO, SAVE, TOOLS, UNDO, cc, check, child, gdi,
	glyph, palette, theme, viewport, wm,
};
use std::{io, ptr};

/// 編集完了時に表示する図柄の識別番号です。
pub(super) const DONE: usize = 8499;

/// 親ウィンドウより長く生存するアイコンの所有権をまとめます。
#[derive(Default)]
pub(super) struct Icons(Vec<(usize, wm::HICON)>);

impl Drop for Icons {
	//------------------------------------------------------------------------------
	/** ボタンが参照しなくなった自前のアイコンだけを解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// 作成途中で失敗した場合も含め、保管中のアイコンを一つずつ返す。
		for (_, handle) in self.0.drain(..) {
			// SAFETY: CreateIconIndirect が返した非共有の所有分です。
			unsafe {
				wm::DestroyIcon(handle);
			}
		}
	}
}

//------------------------------------------------------------------------------
/** 正方形の乗算済み BGRA 画素からアイコンを生成し、一時ビットマップは成否を問わず解放します。 */
//------------------------------------------------------------------------------
fn icon(id: usize, size: i32) -> io::Result<wm::HICON> {
	let data = glyph::pixels(id, size, theme::dark());
	let bytes = (size * size * 4) as usize;
	// 描画結果が指定寸法の BGRA 配列に収まることを転送前に確認する。
	if data.len() != bytes {
		return Err(io::ErrorKind::InvalidData.into());
	}
	let info = gdi::BITMAPINFO {
		bmiHeader: gdi::BITMAPINFOHEADER {
			biSize: size_of::<gdi::BITMAPINFOHEADER>() as u32,
			biWidth: size,
			biHeight: -size,
			biPlanes: 1,
			biBitCount: 32,
			..Default::default()
		},
		..Default::default()
	};
	let mut bits = ptr::null_mut();
	// SAFETY: size は正かつ上限付き。32ビットの上から下への行はパディング不要で、確保量と転送長が一致します。
	unsafe {
		let color = gdi::CreateDIBSection(
			ptr::null_mut(),
			&info,
			gdi::DIB_RGB_COLORS,
			&mut bits,
			ptr::null_mut(),
			0,
		);
		// ビットマップを作れなければ画素の書き込み先に触れない。
		if color.is_null() {
			return Err(io::Error::last_os_error());
		}
		ptr::copy_nonoverlapping(data.as_ptr(), bits.cast(), bytes);
		let mask = gdi::CreateBitmap(size, size, 1, 1, ptr::null());
		// マスクの作成に失敗した場合もカラー画像の後始末へ進む。
		let handle = if mask.is_null() {
			ptr::null_mut()
		} else {
			wm::CreateIconIndirect(&wm::ICONINFO {
				fIcon: 1,
				hbmColor: color,
				hbmMask: mask,
				..Default::default()
			})
		};
		// 一時画像の解放で失われる前にアイコン作成時のエラーを記録する。
		let result = if handle.is_null() {
			Err(io::Error::last_os_error())
		} else {
			Ok(handle)
		};
		// マスクを取得できたときは成否にかかわらず一度だけ解放する。
		if !mask.is_null() {
			gdi::DeleteObject(mask);
		}
		gdi::DeleteObject(color);
		result
	}
}

impl Icons {
	//------------------------------------------------------------------------------
	/** UIスレッドで標準ボタンに図柄を貸し、操作名は表示時に所有者へ問い合わせます。失敗時も作成済み資源を保持します。 */
	//------------------------------------------------------------------------------
	pub(super) fn attach(&mut self, owner: HWND, unit: i32) -> io::Result<()> {
		// SAFETY: 同一スレッドの親を所有者に指定し、親の破棄でツールチップも破棄されます。
		let tips = unsafe {
			wm::CreateWindowExW(
				wm::WS_EX_TOPMOST,
				cc::TOOLTIPS_CLASSW,
				ptr::null(),
				wm::WS_POPUP | cc::TTS_ALWAYSTIP | cc::TTS_NOPREFIX,
				0,
				0,
				0,
				0,
				owner,
				ptr::null_mut(),
				ptr::null_mut(),
				ptr::null(),
			)
		};
		// ツールチップを作成できなければボタンの登録を開始しない。
		if tips.is_null() {
			return Err(io::Error::last_os_error());
		}
		let actions = [
			EDIT,
			DISCARD,
			UNDO,
			REDO,
			DELETE,
			COPY,
			SAVE,
			PDF,
			super::THUMBNAILS,
			CLOSE,
			viewport::IN,
			viewport::OUT,
			viewport::FIT,
			super::ADD_TIP,
			super::REMOVE_TIP,
			DONE,
		];
		let ids = actions
			.into_iter()
			.chain(TOOLS.map(|t| t as usize))
			.chain(palette::PARTS.map(|p| p as usize));
		// 道具と色見本を含む操作ボタンに一つずつ説明を登録する。
		for id in ids.chain(palette::COLORS.map(|(id, _)| id)) {
			let button = child(owner, id);
			// 色見本は所有者が描画するため、専用アイコンを作らない。
			if !palette::COLORS.iter().any(|(key, _)| *key == id) {
				let handle = icon(id, (unit * 3 / 2).clamp(16, 64))?;
				self.0.push((id, handle));
				// 完了の図柄は編集ボタンの差し替え用として保管するだけにする。
				if id == DONE {
					continue;
				}
				// SAFETY: 標準ボタンは親の破棄まで所有アイコンを借用します。
				unsafe {
					wm::SendMessageW(
						button,
						wm::BM_SETIMAGE,
						wm::IMAGE_ICON as usize,
						handle as isize,
					);
				}
			}
			let tool = cc::TTTOOLINFOW {
				cbSize: size_of::<cc::TTTOOLINFOW>() as u32,
				uFlags: cc::TTF_IDISHWND | cc::TTF_SUBCLASS,
				hwnd: owner,
				uId: button as usize,
				// LPSTR_TEXTCALLBACKW は文字列を指さず親への通知を要求します。
				lpszText: usize::MAX as *mut u16,
				..Default::default()
			};
			check(
				// SAFETY: 登録情報は同期送信中に複製されます。子のハンドルは親が所有します。
				unsafe { wm::SendMessageW(tips, cc::TTM_ADDTOOLW, 0, &tool as *const _ as isize) }
					as i32,
			)?;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 編集開始と完了のアイコンを差し替えます。どちらの所有権も移しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn edit(&self, owner: HWND, editing: bool) {
		// 編集モードに応じて、次に実行できる操作の図柄を選ぶ。
		let id = if editing { DONE } else { EDIT };
		// 作成済みの図柄があるときだけ現在のアイコンを交換する。
		if let Some((_, icon)) = self.0.iter().find(|(key, _)| *key == id) {
			// SAFETY: 生成時に同じ所有者に登録したボタンとアイコンだけを参照します。
			unsafe {
				wm::SendMessageW(
					child(owner, EDIT),
					wm::BM_SETIMAGE,
					wm::IMAGE_ICON as usize,
					*icon as isize,
				);
			}
		}
	}
}

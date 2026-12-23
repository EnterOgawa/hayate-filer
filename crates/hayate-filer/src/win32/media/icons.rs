//------------------------------------------------------------------------------
/*!
 * - ファイル: icons.rs
 * - 概要: 再生操作の図柄と操作名を標準ボタンに設定します。
 * - バージョン: 01.00.01
 * - 作成日: 2026/12/20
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

use super::{CLOSE, FULL, MUTE, PLAY, STOP, label};
use crate::win32::{
	frame::check,
	tools::{ICON_SIZE, icon_from_pixels},
};
use std::{
	io,
	ptr::{null, null_mut},
};
use windows_sys::Win32::{
	Foundation::HWND,
	UI::{Controls as cc, WindowsAndMessaging as wm},
};

/// 操作ごとの通常時と切替後のアイコンを所有します。
#[derive(Default)]
pub(super) struct Icons(Vec<(usize, bool, wm::HICON)>);

impl Drop for Icons {
	//------------------------------------------------------------------------------
	/** 親の破棄後または作成中断時に所有分だけを解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// 標準ボタンに貸していた全図柄を一度ずつ解放する
		for (_, _, icon) in self.0.drain(..) {
			// SAFETY: 共有しない CreateIcon の戻り値を一度だけ破棄する。
			unsafe {
				wm::DestroyIcon(icon);
			}
		}
	}
}

impl Icons {
	//------------------------------------------------------------------------------
	/** UI スレッドで全図柄を用意し、各ボタンに親所有のツールチップを関連付けます。失敗時は親を呼び出し側で破棄します。 */
	//------------------------------------------------------------------------------
	pub(super) fn new(owner: HWND) -> io::Result<Self> {
		let mut icons = Self::default();
		// SAFETY: 所有者は同じ UI スレッドで、ツールチップも親の終了時に破棄される。
		let tips = unsafe {
			wm::CreateWindowExW(
				wm::WS_EX_TOPMOST,
				cc::TOOLTIPS_CLASSW,
				null(),
				wm::WS_POPUP | cc::TTS_ALWAYSTIP | cc::TTS_NOPREFIX,
				0,
				0,
				0,
				0,
				owner,
				null_mut(),
				null_mut(),
				null(),
			)
		};
		// ヒントの通知先を作れなければ画面構築を中止する
		if tips.is_null() {
			return Err(io::Error::last_os_error());
		}
		// 再生操作ごとに図柄と説明の参照先を用意する
		for id in [PLAY, STOP, MUTE, FULL, CLOSE] {
			// 通常時と切替後の両方を先に生成しておく
			for alt in [false, true] {
				// 状態が変わらないボタンの重複生成を省く
				if alt && matches!(id, STOP | CLOSE) {
					continue;
				}
				icons.0.push((id, alt, icon_from_pixels(&pixels(id, alt))?));
			}
			// SAFETY: 全ボタンの作成後に呼び、操作名は通知時に現在のタイトルを返す。
			unsafe {
				let tool = cc::TTTOOLINFOW {
					cbSize: size_of::<cc::TTTOOLINFOW>() as u32,
					uFlags: cc::TTF_IDISHWND | cc::TTF_SUBCLASS,
					hwnd: owner,
					uId: wm::GetDlgItem(owner, id as i32) as usize,
					lpszText: usize::MAX as *mut u16,
					..Default::default()
				};
				check(
					wm::SendMessageW(tips, cc::TTM_ADDTOOLW, 0, &tool as *const _ as isize) as i32,
				)?;
			}
		}
		Ok(icons)
	}

	//------------------------------------------------------------------------------
	/** 親が所有する各ボタンに初期図柄を貸します。 */
	//------------------------------------------------------------------------------
	pub(super) fn attach(&self, owner: HWND) {
		// 全操作を初期状態の図柄にそろえる
		for id in [PLAY, STOP, MUTE, FULL, CLOSE] {
			// SAFETY: 同じ親の作成済みボタンを取得する。
			self.show(unsafe { wm::GetDlgItem(owner, id as i32) }, false);
		}
	}

	//------------------------------------------------------------------------------
	/** 有効なボタンに現在の操作名と対応する図柄を設定します。 */
	//------------------------------------------------------------------------------
	pub(super) fn update(&self, button: HWND, alt: bool, name: &str) {
		label(button, name);
		self.show(button, alt);
	}

	//------------------------------------------------------------------------------
	/** 標準ボタンが借りる図柄を切り替えます。未知の操作は変更しません。 */
	//------------------------------------------------------------------------------
	fn show(&self, button: HWND, alt: bool) {
		// SAFETY: ハンドルは同じ画面の子で、アイコンは画面の破棄まで保持する。
		unsafe {
			let id = wm::GetDlgCtrlID(button) as usize;
			// 操作番号と切替状態の一致する図柄だけを貸す
			if let Some((_, _, icon)) = self
				.0
				.iter()
				.find(|(key, state, _)| *key == id && *state == alt)
			{
				wm::SendMessageW(
					button,
					wm::BM_SETIMAGE,
					wm::IMAGE_ICON as usize,
					*icon as isize,
				);
			}
		}
	}
}

//------------------------------------------------------------------------------
/** 中心からの座標で図柄の内側を判定します。左右対称の部分は絶対値で描きます。 */
//------------------------------------------------------------------------------
fn inside(id: usize, alt: bool, x: f32, y: f32) -> bool {
	let a = x.abs();
	let b = y.abs();
	match id {
		PLAY if alt => (1.5..=5.5).contains(&a) && b < 6.0,
		PLAY => x >= -4.5 && x + 1.6 * b <= 6.5,
		STOP => a.max(b) < 5.0,
		CLOSE => (a - b).abs() < 1.55 && a + b < 11.0,
		FULL => {
			(3.0..=6.7).contains(&a.min(b))
				&& a.max(b) <= 6.7
				// 復帰用の角は内側に向ける
				&& if alt { a.min(b) < 5.0 } else { a.max(b) > 4.7 }
		}
		MUTE if x <= 0.0 => x >= -7.0 && (b < 2.5 || b <= x + 6.0),
		MUTE if alt => ((x - 4.2).abs() - b).abs() < 1.1 && (x - 4.2).abs() + b < 5.0,
		MUTE => {
			let r = x * x + y * y;
			b < x && ((7.0..19.0).contains(&r) || (32.0..54.0).contains(&r))
		}
		_ => false,
	}
}

//------------------------------------------------------------------------------
/** 4×4 のサブピクセルを平均し、明暗両背景用の乗算済み ARGB を返します。 */
//------------------------------------------------------------------------------
fn pixels(id: usize, alt: bool) -> [u32; ICON_SIZE * ICON_SIZE] {
	let rgb = match id {
		PLAY if !alt => [18, 164, 100],
		CLOSE | STOP => [224, 65, 71],
		_ => [42, 133, 227],
	};
	std::array::from_fn(|i| {
		let mut count = 0u32;
		// 画素を格子状に細分し輪郭の被覆率を求める
		for n in 0..16 {
			let axis = |v: usize, s: usize| v as f32 + (s as f32 + 0.5) / 4.0 - 8.0;
			count += u32::from(inside(
				id,
				alt,
				axis(i % ICON_SIZE, n % 4),
				axis(i / ICON_SIZE, n / 4),
			));
		}
		rgb.into_iter()
			.fold(count * 255 / 16, |value, c| (value << 8) | (count * c / 16))
	})
}

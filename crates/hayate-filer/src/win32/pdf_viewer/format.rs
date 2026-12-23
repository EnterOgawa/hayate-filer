//------------------------------------------------------------------------------
/*!
 * - ファイル: format.rs
 * - 概要: PDF 編集の表示倍率、太字と文字色の操作をまとめます。
 * - バージョン: 01.00.01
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

use super::{Frame, Labels, frame, place, wide};
use std::io;
use windows_sys::{
	Win32::{
		Foundation::HWND,
		Graphics::Gdi as gdi,
		UI::{Input::KeyboardAndMouse as kb, Shell, WindowsAndMessaging as wm},
	},
	core::w,
};

/// 縮小ボタンです。
pub(super) const OUT: usize = 2321;
/// 幅合わせに戻すボタンです。
pub(super) const FIT: usize = 2322;
/// 拡大ボタンです。
pub(super) const IN: usize = 2323;
/// 太字の切り替えです。
pub(super) const BOLD: usize = 2324;
/// 色の候補一覧です。
pub(super) const COLOR: usize = 2325;

const COLORS: [Option<u32>; 9] = [
	None,
	Some(0),
	Some(0xe02020),
	Some(0x185acc),
	Some(0x138044),
	Some(0xf07800),
	Some(0xffd500),
	Some(0x777777),
	Some(0xffffff),
];

/// 原稿に追加する書式です。未指定の色では PDF 側の描画色を使います。
#[derive(Default, Clone, Copy, PartialEq)]
pub(super) struct Style {
	/// 太字を重ねるかどうかです。
	pub(super) bold: bool,
	/// RGB の順に格納した文字色です。
	pub(super) color: Option<u32>,
}

/// 画面に属する操作欄です。表示倍率は保存する PDF の文字サイズに影響しません。
pub(super) struct Bar {
	/// ズームと書式設定の子ウィンドウです。
	pub(super) controls: [HWND; 6],
	/// 用紙幅を 100% とする表示倍率です。
	pub(super) percent: i32,
}

//------------------------------------------------------------------------------
/**
 * 直接編集中の本文欄では指定色を反映して借用ブラシを返し、他の通知は後続へ渡します。
 *
 * # Safety
 *
 * `h` の作成スレッド上で、サブクラスの登録番号 `id` と `message` に対応する引数を渡してください。
 * `WM_CTLCOLOREDIT` の `word` は描画用 DC、`param` は子の HWND とし、同期通知中は有効に保ちます。
 * `data` は 0 または 24 ビットの RGB 値に 1 を加えた値です。ポインターは渡せません。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn tint(
	h: HWND,
	message: u32,
	word: usize,
	param: isize,
	id: usize,
	data: usize,
) -> isize {
	// 親の破棄完了後に通知が来ないよう、登録した組だけを外す。
	if message == wm::WM_NCDESTROY {
		// SAFETY: 破棄中の親に登録した関数と ID を、作成元のスレッドから指定する。
		unsafe { Shell::RemoveWindowSubclass(h, Some(tint), id) };
	}
	// 自動色と他の編集欄は共通テーマの処理を使う。
	if message == wm::WM_CTLCOLOREDIT
		&& data != 0
		// SAFETY: 編集欄の描画通知であることを確定してから、同期中だけ子の番号を照会する。
		&& unsafe { wm::GetDlgCtrlID(param as HWND) } as usize == id
	{
		let dc = word as gdi::HDC;
		let rgb = (data - 1) as u32;
		// 白に近い文字が用紙の上でも見えるよう入力欄だけ濃い背景に切り替える。
		let bg = if ((rgb >> 16) * 299 + ((rgb >> 8) & 255) * 587 + (rgb & 255) * 114) > 160000 {
			0x282828
		} else {
			0xffffff
		};
		// SAFETY: 同期中だけ借りた DC に設定し、返す標準ブラシは OS が所有する。
		unsafe {
			gdi::SetTextColor(dc, rgb.swap_bytes() >> 8);
			gdi::SetBkColor(dc, bg);
			gdi::SetDCBrushColor(dc, bg);
			return gdi::GetStockObject(gdi::DC_BRUSH) as isize;
		}
	}
	// SAFETY: 未処理のメッセージをそのまま後続へ渡し、再入し得る復帰後に子へ触れない。
	unsafe { Shell::DefSubclassProc(h, message, word, param) }
}

impl Bar {
	//------------------------------------------------------------------------------
	/** 親が所有する倍率ボタンとローカライズした色一覧を作成します。 */
	//------------------------------------------------------------------------------
	pub(super) fn create(owner: &Frame, t: &Labels) -> io::Result<Self> {
		let button = |name, id| frame::child(owner, w!("BUTTON"), name, wm::WS_TABSTOP, id);
		let colors = frame::child(
			owner,
			w!("COMBOBOX"),
			"",
			wm::WS_TABSTOP | wm::WS_VSCROLL | wm::CBS_DROPDOWNLIST as u32,
			COLOR,
		)?;
		// 色番号と一致するよう自動選択から白まで順に翻訳名を追加する。
		for name in [
			t.pdf_auto,
			t.capture_black,
			t.capture_red,
			t.capture_blue,
			t.capture_green,
			t.capture_orange,
			t.capture_yellow,
			t.capture_gray,
			t.capture_white,
		] {
			// SAFETY: 候補名を呼び出し中に複製し、失敗時は画面作成を中止します。
			if unsafe {
				wm::SendMessageW(colors, wm::CB_ADDSTRING, 0, wide(name).as_ptr() as isize)
			} < 0
			{
				return Err(io::ErrorKind::OutOfMemory.into());
			}
		}
		let bold = frame::child(
			owner,
			w!("BUTTON"),
			t.pdf_bold,
			wm::WS_TABSTOP | (wm::BS_CHECKBOX | wm::BS_PUSHLIKE) as u32,
			BOLD,
		)?;
		Ok(Self {
			controls: [
				button("−", OUT)?,
				button("100%", FIT)?,
				button("＋", IN)?,
				bold,
				frame::child(owner, w!("STATIC"), t.capture_digit_color, 0, COLOR + 1)?,
				colors,
			],
			percent: 100,
		})
	}

	//------------------------------------------------------------------------------
	/** 編集ペイン幅に合わせ、ラベルの隣にドロップダウンを配置します。 */
	//------------------------------------------------------------------------------
	pub(super) fn layout(&self, left: i32, available: i32, px: i32) -> io::Result<()> {
		let unit = (available / 32).clamp(1, px);
		let mut x = left;
		// 六つの子を幅の比率に従って左から配置する。
		for (i, n) in [3, 6, 3, 5, 6, 9].into_iter().enumerate() {
			place(
				self.controls[i],
				x,
				// 色見出しの文字高を隣の入力欄に合わせる。
				3 * px + if i == 4 { px / 2 } else { 0 },
				(unit * n - 3).max(1),
				// 色の候補を開けるようコンボだけ縦方向の余白を取る。
				if i == 5 { px * 19 } else { 2 * px },
			)?;
			x += unit * n;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 候補順から指定色を取得します。未選択の場合は原稿の色に戻します。 */
	//------------------------------------------------------------------------------
	pub(super) fn color(&self) -> Option<u32> {
		// SAFETY: 同一画面のコンボを問い合わせます。
		let index = unsafe { wm::SendMessageW(self.controls[5], wm::CB_GETCURSEL, 0, 0) };
		COLORS.get(index as usize).copied().flatten()
	}

	//------------------------------------------------------------------------------
	/** 選択された本文を切り替えるたび、チェック、色、操作可否を揃えます。 */
	//------------------------------------------------------------------------------
	pub(super) fn sync(&self, style: Style, idle: bool, field: HWND, inline: bool) {
		let index = COLORS.iter().position(|c| *c == style.color).unwrap_or(0);
		// SAFETY: 同一親のコントロールだけを操作し、色は所有権を伴わない数値で渡します。
		unsafe {
			// 倍率の上下限と保存状態に合わせて全ての操作部品を更新する。
			for (i, h) in self.controls.iter().enumerate() {
				kb::EnableWindow(
					*h,
					i32::from(
						idle && match i {
							0 => self.percent > 50,
							2 => self.percent < 400,
							_ => true,
						},
					),
				);
			}
			wm::SendMessageW(
				self.controls[3],
				wm::BM_SETCHECK,
				usize::from(style.bold),
				0,
			);
			wm::SendMessageW(self.controls[5], wm::CB_SETCURSEL, index, 0);
			let data = style.color.filter(|_| inline).map_or(0, |c| c as usize + 1);
			Shell::SetWindowSubclass(wm::GetParent(field), Some(tint), super::panel::FIELD, data);
		}
	}
}

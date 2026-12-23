//------------------------------------------------------------------------------
/*!
 * - ファイル: palette.rs
 * - 概要: 注釈の色見本と、道具に応じた太さ・文字サイズを管理します。
 * - バージョン: 01.05.00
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
	ARROW_HEAD, ArrowHead, HWND, Labels, RECT, RED, Style, Tool, WIDTH, YELLOW, check, child,
	frame, gdi, kb, theme, wide, wm,
};
use std::{io, ptr};
use windows_sys::{Win32::UI::Controls as cc, core::w};

/// 連番と吹き出しの色見本が操作する部位とボタン番号です。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Part {
	/// 外周の線です。
	Border = 8470,
	/// 数字の前景です。
	Digits = 8471,
	/// 円の内側です。
	Fill = 8472,
}

/// 連番と吹き出しの色指定を左から表示する順序です。
pub(super) const PARTS: [Part; 3] = [Part::Border, Part::Digits, Part::Fill];

impl Part {
	//------------------------------------------------------------------------------
	/** 連番と吹き出しは選択した部位だけを変更し、他の道具は描画色を変更します。 */
	//------------------------------------------------------------------------------
	pub(super) fn channel(self, tool: Tool, style: &mut Style) -> &mut [u8; 4] {
		match (tool, self) {
			(Tool::Number | Tool::Bubble, Self::Digits) => &mut style.text_color,
			(Tool::Number | Tool::Bubble, Self::Fill) => &mut style.fill_color,
			_ => &mut style.color,
		}
	}
}

/// ボタンの操作番号と、不透明な青・緑・赤・アルファの順に並べた色です。
pub(super) const COLORS: [(usize, [u8; 4]); 9] = [
	(8427, RED),
	(8441, [225, 100, 26, 255]),
	(8442, [89, 151, 15, 255]),
	(8443, [17, 132, 255, 255]),
	(8444, YELLOW),
	(8447, [187, 255, 255, 255]),
	(8448, [96, 96, 96, 255]),
	(8445, [24, 24, 24, 255]),
	(8446, [255; 4]),
];

//------------------------------------------------------------------------------
/** 名前を読み上げられる標準ボタンを作り、色見本の描画は所有者に委ねます。 */
//------------------------------------------------------------------------------
pub(super) fn create(parent: &frame::Frame, t: &Labels) -> io::Result<()> {
	// 枠、文字、塗りの各ボタンに読み上げ用の操作名を割り当てる。
	for (part, label) in PARTS.into_iter().zip([
		t.capture_border_color,
		t.capture_digit_color,
		t.capture_fill_color,
	]) {
		frame::child(
			parent,
			w!("BUTTON"),
			label,
			wm::WS_TABSTOP | (wm::BS_CHECKBOX | wm::BS_PUSHLIKE | wm::BS_ICON) as u32,
			part as usize,
		)?;
	}
	// 各色見本にパレットと同じ順序で色名を設定する。
	for ((id, _), label) in COLORS.into_iter().zip([
		t.capture_red,
		t.capture_blue,
		t.capture_green,
		t.capture_orange,
		t.capture_yellow,
		t.capture_pale_yellow,
		t.capture_gray,
		t.capture_black,
		t.capture_white,
	]) {
		frame::child(
			parent,
			w!("BUTTON"),
			label,
			wm::WS_TABSTOP | wm::BS_OWNERDRAW as u32,
			id,
		)?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 選択色には二重枠を描き、フォーカスと押下は内側に示します。描画先を解放しません。 */
//------------------------------------------------------------------------------
pub(super) fn draw(item: &cc::DRAWITEMSTRUCT, rgba: [u8; 4]) {
	let [b, g, r, _] = rgba;
	let mut rect = item.rcItem;
	let dc = item.hDC;
	// SAFETY: 同期描画の間だけボタンが貸す DC とシステムの共有ブラシを使用し、色を元に戻す。
	unsafe {
		let brush = gdi::GetStockObject(gdi::DC_BRUSH);
		let old = gdi::SetDCBrushColor(
			dc,
			// 見本の周囲を通常時のボタン色または暗色パネルに合わせる。
			if theme::dark() {
				theme::PANEL
			} else {
				gdi::GetSysColor(gdi::COLOR_BTNFACE)
			},
		);
		gdi::FillRect(dc, &rect, brush);
		let active = !wm::GetPropW(item.hwndItem, w!("HayateFiler.ActiveColor")).is_null();
		// 現在選択中の色は外枠を重ねて他の候補と区別する。
		if active {
			gdi::SetDCBrushColor(
				dc,
				// 選択枠には各配色で背景と区別できる文字色を使う。
				if theme::dark() {
					theme::TEXT
				} else {
					gdi::GetSysColor(gdi::COLOR_BTNTEXT)
				},
			);
			gdi::FrameRect(dc, &rect, brush);
			gdi::InflateRect(&mut rect, -1, -1);
			gdi::FrameRect(dc, &rect, brush);
		}
		// 選択中は色面を少し広げ、二重枠との間を詰める。
		let inset = if active { 2 } else { 3 };
		gdi::InflateRect(&mut rect, -inset, -inset);
		gdi::SetDCBrushColor(dc, u32::from_le_bytes([r, g, b, 0]));
		gdi::FillRect(dc, &rect, brush);
		gdi::SetDCBrushColor(dc, 0x00888888);
		gdi::FrameRect(dc, &rect, brush);
		// キーボードの移動先と押下中の見本には内側に点線を描く。
		if item.itemState & (cc::ODS_FOCUS | cc::ODS_SELECTED) != 0 {
			gdi::InflateRect(&mut rect, -2, -2);
			gdi::DrawFocusRect(dc, &rect);
		}
		gdi::SetDCBrushColor(dc, old);
	}
}

//------------------------------------------------------------------------------
/** 画面上の太さを画像中の実際のポイント数または画素数として表示します。 */
//------------------------------------------------------------------------------
fn caption(tool: Tool, width: i32) -> String {
	match tool {
		Tool::Text | Tool::Bubble => format!("{} pt", super::points(width)),
		Tool::Number => format!(
			"{} px",
			2 * super::render::radius(Style {
				width,
				..Style::default()
			}) + 1
		),
		Tool::Mosaic => format!("{} px", width * 4),
		_ => format!("{width} px"),
	}
}

//------------------------------------------------------------------------------
/** 選択した注釈の設定に合わせ、利用できるボタンと選択表示を更新します。 */
//------------------------------------------------------------------------------
pub(super) fn sync(owner: HWND, tool: Tool, mut style: Style, part: Part) {
	let editable = !matches!(tool, Tool::Select | Tool::Crop);
	// SAFETY: 同一スレッドの子に表示用の真偽値だけを保持する。プロパティには借用データを渡さない。
	unsafe {
		// 適用先ごとに表示の要否と選択状態をそろえる。
		for channel in PARTS {
			let button = child(owner, channel as usize);
			wm::ShowWindow(
				button,
				// 連番と吹き出しでは部分ごとに別の色を指定できるようにする。
				if matches!(tool, Tool::Number | Tool::Bubble) {
					wm::SW_SHOWNA
				} else {
					wm::SW_HIDE
				},
			);
			wm::SendMessageW(button, wm::BM_SETCHECK, usize::from(channel == part), 0);
		}
		let active = *part.channel(tool, &mut style);
		// 全ての見本を見直し、以前の道具の選択色を残さない。
		for (id, color) in COLORS {
			let button = child(owner, id);
			let selected = editable && tool != Tool::Mosaic && color == active;
			let prop = w!("HayateFiler.ActiveColor");
			// 色の選択が変わったボタンだけを描画し直す。
			if selected != (!wm::GetPropW(button, prop).is_null()) {
				// 選択した色にだけ描画用の印を付け、解除時は取り除く。
				if selected {
					wm::SetPropW(button, prop, button);
				} else {
					wm::RemovePropW(button, prop);
				}
				gdi::InvalidateRect(button, ptr::null(), 0);
			}
			kb::EnableWindow(button, i32::from(editable && tool != Tool::Mosaic));
		}
		let width = child(owner, WIDTH);
		let enabled = editable && !matches!(tool, Tool::Fill | Tool::Highlight);
		kb::EnableWindow(width, i32::from(enabled));
		// 幅を指定できない道具で以前の幅を表示しない。
		let title = if enabled {
			format!("{}  ▾", caption(tool, style.width))
		} else {
			"—".to_owned()
		};
		wm::SetWindowTextW(width, wide(&title).as_ptr());
	}
}

//------------------------------------------------------------------------------
/** 選択した道具の幅をポップアップで選びます。取消では値を変えず、作成済みメニューは破棄します。 */
//------------------------------------------------------------------------------
pub(super) fn choose_width(owner: HWND, tool: Tool, current: i32) -> io::Result<Option<i32>> {
	let widths: &[i32] = match tool {
		_ if tool.has_stroke() => &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, super::MAX_STROKE_WIDTH],
		Tool::Highlight | Tool::Fill => return Ok(None),
		_ => &[1, 3, 5, 9],
	};
	choose(owner, WIDTH, widths, current, |width| caption(tool, width))
}

//------------------------------------------------------------------------------
/** owner で現在の線種 current に印を付けて選択肢を表示し、取消時は None、作成失敗時はエラーを返します。 */
//------------------------------------------------------------------------------
pub(super) fn choose_stroke(
	owner: HWND,
	labels: &Labels,
	current: super::Stroke,
) -> io::Result<Option<super::Stroke>> {
	use super::Stroke;
	choose(
		owner,
		super::STROKE,
		&[Stroke::Solid, Stroke::Dash, Stroke::Dot, Stroke::DashDot],
		current,
		|stroke| stroke.label(labels).to_owned(),
	)
}

//------------------------------------------------------------------------------
/** 矢尻の形状を選択します。取消時は現在の設定を変更しません。 */
//------------------------------------------------------------------------------
pub(super) fn choose_head(
	owner: HWND,
	labels: &Labels,
	current: ArrowHead,
) -> io::Result<Option<ArrowHead>> {
	choose(
		owner,
		ARROW_HEAD,
		&[ArrowHead::Open, ArrowHead::Filled, ArrowHead::Outline],
		current,
		|head| head.label(labels).to_owned(),
	)
}

//------------------------------------------------------------------------------
/** UI スレッドで button の下に choices を表示し、選んだ値だけを返します。取消・失敗時にもメニューを破棄します。 */
//------------------------------------------------------------------------------
fn choose<T: Copy + Eq>(
	owner: HWND,
	button: usize,
	choices: &[T],
	current: T,
	label: impl Fn(T) -> String,
) -> io::Result<Option<T>> {
	let mut area = RECT::default();
	// SAFETY: 同じスレッドのボタン位置を調べ、所有するメニューへ同期呼び出し中のみ文字列を貸す。
	unsafe {
		check(wm::GetWindowRect(child(owner, button), &mut area))?;
		let menu = wm::CreatePopupMenu();
		check(i32::from(!menu.is_null()))?;
		let result = choices
			.iter()
			.enumerate()
			.try_for_each(|(index, &value)| {
				// 選択を変える前に現在値を確認できるようメニューに印を付ける。
				let flags = if current == value { wm::MF_CHECKED } else { 0 };
				check(wm::AppendMenuW(
					menu,
					flags,
					index + 1,
					wide(&label(value)).as_ptr(),
				))
			})
			.map(|_| {
				theme::menu::track(owner, menu, || {
					wm::TrackPopupMenu(
						menu,
						wm::TPM_RETURNCMD | wm::TPM_NONOTIFY,
						area.left,
						area.bottom,
						0,
						owner,
						ptr::null(),
					)
				})
			});
		wm::DestroyMenu(menu);
		Ok((result? as usize)
			.checked_sub(1)
			.and_then(|index| choices.get(index).copied()))
	}
}

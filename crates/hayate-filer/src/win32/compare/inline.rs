//------------------------------------------------------------------------------
/*!
 * - ファイル: inline.rs
 * - 概要: 比較一覧のテキスト内に変更箇所と片側だけにある文字の位置を表示します。
 * - バージョン: 01.01.01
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

use super::super::theme;
use super::{report::Row, table::CHANGED_BACKGROUND};
use std::ptr::null;
use windows_sys::Win32::{
	Foundation::{HWND, RECT, SIZE},
	Graphics::Gdi as gdi,
	UI::{Controls as cc, WindowsAndMessaging as wm},
};

/// 仮想一覧の一回の描画で測る最大文字数です。全文は別の詳細欄で扱います。
const PREVIEW: usize = 2048;

// 通常表示、ダークモードの順。各配色は左、右の文字背景と下線・欠落位置の COLORREF の組
const COLORS: [[(u32, u32); 2]; 2] = [
	[(0xb9b8ff, 0x2720b0), (0xbfeeb0, 0x386400)],
	[(0x544380, 0xbab1ff), (0x425d2a, 0xb0dda0)],
];
// 通常表示、ダークモードの順。文字欄の前景色と選択時の背景色
const TEXT: [u32; 2] = [0x211917, theme::TEXT];
const SELECTED_BACKGROUND: [u32; 2] = [0xffe7cc, theme::SELECT];

//------------------------------------------------------------------------------
/**
 * 借用中の一覧 DC に左右の変更行を重ねます。現在のテーマと行の選択に対応する背景を使います。
 *
 * # Arguments
 * - `list`: 描画通知元の仮想一覧です。
 * - `draw`: 対象行の描画通知のコピーです。
 * - `row`: 通知中だけ借用する比較行です。
 *
 * # Safety
 * 一覧を所有する UI スレッドで描画通知中に呼び出し、通知の DC が関数から戻るまで有効であること。
 *
 * # Notes
 * DC の保存に失敗した場合は標準の行描画を残します。
 */
//------------------------------------------------------------------------------
pub(super) unsafe fn paint(list: HWND, draw: cc::NMCUSTOMDRAW, row: &Row) {
	let dc = draw.hdc;
	let index = draw.dwItemSpec;
	// SAFETY: 同じ UI スレッドの一覧へ整数または同期呼び出し中だけ有効な RECT を渡す。
	unsafe {
		let selected = wm::SendMessageW(
			list,
			cc::LVM_GETITEMSTATE,
			index,
			cc::LVIS_SELECTED as isize,
		) != 0;
		let palette = usize::from(theme::dark());
		// 選択中の文字欄は選択色を敷き、非選択時は行の背景とそろえる。
		let background = if selected {
			SELECTED_BACKGROUND[palette]
		} else {
			CHANGED_BACKGROUND[palette]
		};
		let font = wm::SendMessageW(list, wm::WM_GETFONT, 0, 0);
		let saved = gdi::SaveDC(dc);
		// 元の描画状態を復元できないときは標準の描画に任せる。
		if saved == 0 {
			return;
		}
		gdi::SelectObject(dc, font as _);
		gdi::SetTextAlign(dc, gdi::TA_LEFT | gdi::TA_TOP);
		gdi::SetTextColor(dc, TEXT[palette]);
		gdi::SetBkMode(dc, gdi::TRANSPARENT as i32);
		// 左右の本文列だけに対応する差分色と下線を重ねる。
		for (side, col) in [1, 4].into_iter().enumerate() {
			let mut rect = RECT {
				top: col,
				left: cc::LVIR_BOUNDS as i32,
				..Default::default()
			};
			// 列の位置を取得できない側は処理を飛ばす。
			if wm::SendMessageW(list, cc::LVM_GETSUBITEMRECT, index, &raw mut rect as isize) == 0 {
				continue;
			}
			rect.right -= 1;
			rect.bottom -= 1;
			// 余白より広く画面に見えているセルだけを測定する。
			if rect.right - rect.left > 12 && gdi::RectVisible(dc, &rect) != 0 {
				cell(dc, rect, row, side, background, COLORS[palette][side]);
			}
		}
		gdi::RestoreDC(dc, saved);
	}
}

//------------------------------------------------------------------------------
/**
 * UTF-16 の位置に合わせて文字を実測し、異なる範囲に背景と下線、欠けた側に縦印を描きます。
 *
 * # Arguments
 * - `dc`: 一覧のフォントを選択した描画用 DC です。
 * - `rect`: 文字欄の描画範囲です。
 * - `row`: 呼び出し中だけ借用する比較行です。
 * - `side`: 左側は 0、右側は 1 です。
 * - `background`: 文字欄の地色です。
 * - `(shade, ink)`: 変更文字の背景と、下線・縦印に使う COLORREF の組です。
 *
 * # Safety
 * `dc` は一覧の所有スレッドで描画中の有効な DC であること。
 */
//------------------------------------------------------------------------------
unsafe fn cell(
	dc: gdi::HDC,
	rect: RECT,
	row: &Row,
	side: usize,
	background: u32,
	(shade, ink): (u32, u32),
) {
	let source = &row.cells[1 + 3 * side];
	let mut text: Vec<_> = source
		.encode_utf16()
		.take(PREVIEW + 1)
		// タブを一文字分の空白にして UTF-16 の差分位置を維持する。
		.map(|c| if c == 9 { 32 } else { c })
		.collect();
	let mut clipped = text.len() > PREVIEW;
	// プレビュー上限を超えた文字列の測定量を抑える。
	if clipped {
		text.truncate(PREVIEW);
		// 切れ目に残った上位サロゲートを除いて文字を分断しない。
		if text.last().is_some_and(|u| (0xd800..=0xdbff).contains(u)) {
			text.pop();
		}
	}
	let mut widths = vec![0i32; text.len()];
	let mut size = SIZE::default();
	let mut fit = 0;
	let width = rect.right - rect.left - 10;
	// SAFETY: 文字数は PREVIEW 以下。幅配列は UTF-16 単位数分確保し、同期描画中は全バッファを保持する。
	unsafe {
		// 文字幅を測れない行では誤った位置に下線を引かない。
		if !text.is_empty()
			&& gdi::GetTextExtentExPointW(
				dc,
				text.as_ptr(),
				text.len() as i32,
				width,
				&mut fit,
				widths.as_mut_ptr(),
				&mut size,
			) == 0
		{
			return;
		}
		clipped |= fit < text.len() as i32;
		// 幅配列のうち収まる文字分だけを使用し、省略記号を表示する余白を取る。
		let mut len = (fit.max(0) as usize).min(text.len());
		// 続きがある場合だけ省略記号の幅を確保する。
		if clipped {
			// 記号が収まりサロゲートペアも切れない末尾まで戻す。
			while len > 0
				&& (widths[len - 1] > width - 16 || (0xd800..=0xdbff).contains(&text[len - 1]))
			{
				len -= 1
			}
		}
		// 先頭は余白の直後、以降は直前の文字までの累積幅を使う。
		let x = |at: usize| rect.left + 6 + if at == 0 { 0 } else { widths[at - 1] };
		let fill = |r: RECT, color: u32| {
			gdi::SetBkColor(dc, color);
			gdi::ExtTextOutW(dc, 0, 0, gdi::ETO_OPAQUE, &r, null(), 0, null());
		};
		fill(rect, background);
		// 表示範囲の差分ごとに本文より先に背景と下線を描く。
		for pair in &row.highlight {
			let range = &pair[side];
			// 以降の差分も表示外なので幅配列の参照を終える。
			if range.start > len {
				break;
			}
			let left = x(range.start);
			let right = x(range.end.min(len)).max(left + 2).min(rect.right);
			// 文字のない側は塗らず、本文の後で欠落位置に印を付ける。
			if !range.is_empty() {
				fill(
					RECT {
						left,
						right,
						..rect
					},
					shade,
				);
				fill(
					RECT {
						left,
						right,
						top: rect.bottom - 2,
						..rect
					},
					ink,
				);
			}
		}
		let y = rect.top + (rect.bottom - rect.top - size.cy).max(0) / 2;
		gdi::ExtTextOutW(
			dc,
			x(0),
			y,
			gdi::ETO_CLIPPED,
			&rect,
			text.as_ptr(),
			len as u32,
			null(),
		);
		// 列幅または文字数の制限で隠れた続きがあることを示す。
		if clipped {
			gdi::ExtTextOutW(
				dc,
				x(len),
				y,
				gdi::ETO_CLIPPED,
				&rect,
				[0x2026u16].as_ptr(),
				1,
				null(),
			);
		}
		// 印は末尾や空文字列でも見えるようにし、元の文字列には追加しない。
		for pair in &row.highlight {
			let range = &pair[side];
			// 表示の末尾には印を許し、末尾を超えたら描画を終える。
			if range.start > len {
				break;
			}
			// 挿入や削除で片側に文字がない場合も対応位置を示す。
			if range.is_empty() {
				let at = x(range.start);
				fill(
					RECT {
						left: at - 1,
						right: at + 1,
						..rect
					},
					ink,
				);
				fill(
					RECT {
						left: at - 3,
						right: at + 3,
						top: rect.bottom - 3,
						..rect
					},
					ink,
				);
			}
		}
	}
}

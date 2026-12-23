//------------------------------------------------------------------------------
/*!
 * - ファイル: bands.rs
 * - 概要: アドレス、ドライブ、ツール、作業セットと同期セットの配置と並べ替えを管理します。
 * - バージョン: 01.11.00
 * - 作成日: 2026/12/17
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
	Screen,
	frame::{Frame, check, child, child_of},
	view::place,
};
use std::{cell::Cell, io};
use windows_sys::{
	Win32::{
		Foundation::{HWND, RECT, SIZE},
		Graphics::Gdi as gdi,
		UI::{Controls as cc, WindowsAndMessaging as wm},
	},
	core::w,
};

/// 標準 ReBar の通知元。
pub(super) const ID: usize = 26;

/// 親の破棄まで UI スレッドから利用する操作領域。
pub(super) struct Bands {
	/// 標準コントロールが順序、改行と幅を管理する。
	bar: HWND,
	/// アドレス欄とラベルの親。
	pub(super) address: HWND,
	/// ドライブボタンとラベルの親。
	pub(super) drives: HWND,
	/// ツールボタンの親。
	pub(super) tools: HWND,
	/// 作業セットと同期セットのラベル・操作部の親。
	pub(super) worksets: HWND,
	/// 同じ寸法の再設定でユーザーの配置を上書きしないための前回値。
	metrics: Cell<Option<[(i32, i32); 4]>>,
	/// 言語と文字サイズが同じ間は見出しの実測幅を再利用する。
	widths: Cell<Option<(super::Language, i32, [i32; 4])>>,
}

//------------------------------------------------------------------------------
/** UI スレッドで ui のアドレス、ドライブ、作業セット、同期セットの見出し幅をピクセルで返します。計測できない項目は 0 とし、呼び出し元の最小幅を使用します。 */
//------------------------------------------------------------------------------
fn label_widths(ui: &Screen) -> [i32; 4] {
	let language = ui.layout.language;
	let px = ui.frame.px;
	if let Some((previous, size, widths)) = ui.bands.widths.get()
		&& previous == language
		&& size == px
	{
		return widths;
	}
	let t = language.labels();
	let control = ui.labels[0];
	// SAFETY: 同じ UI スレッドの存続中のラベルからフォントを借り、選択を復元して DC を返す。
	unsafe {
		let font = wm::SendMessageW(control, wm::WM_GETFONT, 0, 0) as gdi::HGDIOBJ;
		if font.is_null() {
			return [0; 4];
		}
		let dc = gdi::GetDC(control);
		if dc.is_null() {
			return [0; 4];
		}
		let old = gdi::SelectObject(dc, font);
		if old.is_null() {
			gdi::ReleaseDC(control, dc);
			return [0; 4];
		}
		let widths = [t.address, t.drives, t.workset_label, t.sync_title].map(|label| {
			let units = super::wide(label);
			let mut size = SIZE::default();
			if gdi::GetTextExtentPoint32W(dc, units.as_ptr(), (units.len() - 1) as i32, &mut size)
				== 0
			{
				0
			} else {
				size.cx + 4
			}
		});
		gdi::SelectObject(dc, old);
		gdi::ReleaseDC(control, dc);
		ui.bands.widths.set(Some((language, px, widths)));
		widths
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで frame に操作領域と同じシステム色の標準 ReBar と四つの子を作成します。失敗時も生成済みの子は親が回収します。 */
//------------------------------------------------------------------------------
pub(super) fn create(frame: &Frame) -> io::Result<Bands> {
	let clip = wm::WS_CLIPCHILDREN | wm::WS_CLIPSIBLINGS;
	let bar = child(
		frame,
		cc::REBARCLASSNAMEW,
		"",
		clip | cc::RBS_BANDBORDERS | cc::RBS_VARHEIGHT | cc::CCS_NODIVIDER as u32,
		ID,
	)?;
	// ReBar だけ標準の非テーマ描画にし、コンテナと同じ COLOR_BTNFACE に追従させる
	// SAFETY: 作成直後の同一スレッドの ReBar に静的な空文字列を渡す。失敗時も標準の操作は維持する
	unsafe {
		cc::SetWindowTheme(bar, w!(""), w!(""));
	}
	let host = |id| child_of(frame, bar, w!("HayateFiler.Main"), "", clip, id);
	Ok(Bands {
		bar,
		address: host(27)?,
		drives: host(28)?,
		tools: host(29)?,
		worksets: host(79)?,
		metrics: Cell::new(None),
		widths: Cell::new(None),
	})
}

//------------------------------------------------------------------------------
/** UI スレッドで各バンドの最小寸法を反映します。初回以降は固定 ID で位置を照合し、順序と改行を維持します。登録または寸法更新の失敗は呼び出し元に返します。 */
//------------------------------------------------------------------------------
fn update(bands: &Bands, metrics: [(i32, i32); 4]) -> io::Result<()> {
	let previous = bands.metrics.get();
	// バンドの移動中は ReBar が決定したレイアウトを維持する
	for (index, host) in [bands.address, bands.drives, bands.tools, bands.worksets]
		.into_iter()
		.enumerate()
	{
		// 寸法に変更のないバンドの再配置を省く
		if previous.is_some_and(|old| old[index] == metrics[index]) {
			continue;
		}
		let id = index as u32 + 1;
		let (width, height) = metrics[index];
		let mut band = cc::REBARBANDINFOW {
			cbSize: size_of::<cc::REBARBANDINFOW>() as u32,
			fMask: cc::RBBIM_CHILDSIZE | cc::RBBIM_IDEALSIZE,
			hwndChild: host,
			wID: id,
			cxMinChild: width as u32,
			cyMinChild: height as u32,
			cxIdeal: width as u32,
			cyChild: height as u32,
			..Default::default()
		};
		// 初回だけ識別子と子ウィンドウを登録する
		let (message, position) = if previous.is_none() {
			band.fMask |= cc::RBBIM_ID | cc::RBBIM_CHILD | cc::RBBIM_STYLE | cc::RBBIM_SIZE;
			// 暗色時はバンド間の背景を統一する
			if super::theme::dark() {
				band.fMask |= cc::RBBIM_COLORS;
				band.clrBack = super::theme::PANEL;
				band.clrFore = super::theme::TEXT;
			}
			band.fStyle = cc::RBBS_GRIPPERALWAYS;
			// 初回はアドレス欄を一段目に置き、二段目にドライブと分割操作を並べる
			if index == 1 {
				band.fStyle |= cc::RBBS_BREAK;
			}
			band.cx = band.cxMinChild + 12;
			(cc::RB_INSERTBANDW, usize::MAX)
		} else {
			// SAFETY: 所有する ReBar にバンドの固定番号だけを渡す
			let position = unsafe { wm::SendMessageW(bands.bar, cc::RB_IDTOINDEX, id as usize, 0) };
			(
				cc::RB_SETBANDINFOW,
				usize::try_from(position).map_err(io::Error::other)?,
			)
		};
		check(
			// SAFETY: 同じ UI スレッドの子だけを登録し、同期送信中は band を保持する。
			unsafe { wm::SendMessageW(bands.bar, message, position, &raw mut band as isize) }
				as i32,
		)?;
	}
	// 初期配置ではドライブとツールの余白を詰め、作業セットを隣接させる
	if previous.is_none() {
		// SAFETY: 登録順が確定した直後の二番目と三番目のバンドに対して一回だけ指示する
		unsafe {
			wm::SendMessageW(bands.bar, cc::RB_MINIMIZEBAND, 1, 0);
			wm::SendMessageW(bands.bar, cc::RB_MINIMIZEBAND, 2, 0);
		}
	}
	bands.metrics.set(Some(metrics));
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * ツールと作業セットを含むバンド内の子を UI スレッドで配置します。
 * 作業セットの右に同期セットの操作部を置く幅がなければ、同じバンドの中で折り返します。
 *
 * # Arguments
 *
 * - `ui`: バンドと表示文字サイズを保持する画面。本呼出し中だけ借用します。
 * - `width`: 親のクライアント領域の幅（ピクセル）。
 *
 * # Returns
 *
 * 親のクライアント座標における ReBar 下端の位置をピクセルで返します。
 *
 * # Errors
 *
 * 寸法取得や配置の失敗を返します。失敗までに移動した子の位置は残ります。
 * 入力中の内容と子ウィンドウの所有権は保持します。
 */
//------------------------------------------------------------------------------
pub(super) fn arrange(ui: &Screen, width: i32) -> io::Result<i32> {
	let bands = &ui.bands;
	let px = ui.frame.px;
	let [address, drives, worksets, sync_sets] = label_widths(ui);
	let label = 56.max(px * 4).max(address).max(drives);
	let row = 23.max(px + 8);
	let step = 40.max(px + 27);
	let count = ui.drives.len() as i32;
	let per_row = ((width - label - 20) / step).max(1);
	let rows = (count + per_row - 1) / per_row;
	let drive_width = label + step * count.min(per_row);
	let name = (px * 6).max(72).max(worksets);
	let sync_name = (px * 6).max(72).max(sync_sets);
	let icon_width = 26;
	let base64_x = ui.tools.len() as i32 * 30;
	let base64_width = (px * 4 + 12).max(56);
	let tool_width = base64_x + base64_width;
	let controls = &ui.sets;
	let sync = &controls.sync;
	let gap = 4;
	let group_gap = 8;
	let workset_fixed_width = name + icon_width * 2 + gap * 3;
	let sync_fixed_width = sync_name + icon_width * 3 + gap * 4;
	let combo_min_width = 80;
	let combo_max_width = (px * 14).max(170);
	// ドライブ・ツールと同じ段に収める場合は、三つのグリップと境界を除いて残りの幅を分ける。
	let band_width = (width - 22).max(1);
	let shared_width = band_width - drive_width - tool_width - 44;
	let shared_combo = (shared_width - workset_fixed_width - sync_fixed_width - group_gap) / 2;
	let sync_below = shared_combo < combo_min_width;
	// 同じ段に収まらない場合は、各行の幅を選択欄に割り当てる。
	let (workset_combo, sync_combo) = if sync_below {
		(
			(band_width - workset_fixed_width).clamp(combo_min_width, combo_max_width),
			(band_width - sync_fixed_width).clamp(combo_min_width, combo_max_width),
		)
	} else {
		let combo = shared_combo.min(combo_max_width);
		(combo, combo)
	};
	let y = (row - px) / 2;
	let set_controls = [
		(controls.label, name, y, px + 3),
		(controls.combo, workset_combo, 0, row * 12),
		(controls.add, icon_width, 0, row),
		(controls.update, icon_width, 0, row),
		(sync.label, sync_name, y, px + 3),
		(sync.combo, sync_combo, 0, row * 12),
		(sync.add, icon_width, 0, row),
		(sync.update, icon_width, 0, row),
		(sync.execute, icon_width, 0, row),
	];
	let mut set_positions = [(0, 0, 0); 9];
	let mut right = 0;
	let mut top = 0;
	let mut workset_width = 0;
	// 全操作部がバンド幅に収まるよう、幅が足りなくなった位置で次の行に送る。
	for (index, ((_, width, _, _), position)) in
		set_controls.iter().zip(&mut set_positions).enumerate()
	{
		let width = (*width).min(band_width);
		let starts_sync = index == 4;
		// 同じ行に並ぶグループの間は広めに空ける。
		let spacing = if starts_sync { group_gap } else { gap };
		let mut left = right + spacing * i32::from(right > 0);
		// 幅が狭い場合は同期セットを新しい行から始める。
		if (starts_sync && sync_below) || left + width > band_width {
			left = 0;
			top += row;
		}
		*position = (left, top, width);
		right = left + width;
		workset_width = workset_width.max(right);
	}
	let metrics = [
		(label + 80, row),
		(drive_width, row * rows.max(1)),
		(tool_width, row),
		(workset_width, top + row),
	];
	update(bands, metrics)?;
	let mut area = RECT::default();
	// SAFETY: 親幅が変わった場合のみ標準の再配置を促す。各 RECT の出力先は同期処理中有効
	unsafe {
		check(wm::GetClientRect(bands.bar, &mut area))?;
		// 親幅の変更を標準のバンド配置に伝える
		if area.right != width {
			wm::SendMessageW(bands.bar, wm::WM_SIZE, 0, 0);
		}
		check(wm::GetClientRect(bands.address, &mut area))?;
	}
	place(ui.labels[0], 0, y, label, px + 3)?;
	place(
		ui.address,
		label,
		(row - px - 8) / 2,
		area.right - label - 2,
		px + 8,
	)?;
	place(ui.labels[1], 0, y, label, px + 3)?;
	// ドライブ数が多い場合もバンドの中で折り返す
	for (i, &button) in ui.drives.iter().enumerate() {
		let i = i as i32;
		place(
			button,
			label + (i % per_row) * step,
			(i / per_row) * row,
			step - 1,
			row,
		)?;
	}
	// 固定幅のアイコンに続けて、文字サイズに応じた幅で Base64 を配置する。
	for (i, &button) in ui.tools.iter().enumerate() {
		place(button, i as i32 * 30, 0, 28, row)?;
	}
	place(ui.base64, base64_x, 0, base64_width, row)?;
	// ReBar の高さを確定してから、作業セットと同期セットの各子を移動する。
	for ((control, _, offset, height), (left, top, width)) in
		set_controls.into_iter().zip(set_positions)
	{
		place(control, left, top + offset, width, height)?;
	}
	// SAFETY: バンドの標準操作で変わった段数を含む高さを値で取得する
	let height = unsafe { wm::SendMessageW(bands.bar, cc::RB_GETBARHEIGHT, 0, 0) };
	Ok(height as i32 + 2)
}

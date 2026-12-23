//------------------------------------------------------------------------------
/*!
 * - ファイル: split.rs
 * - 概要: フォルダツリーと一覧ペインの境界をドラッグで調整します。
 * - バージョン: 01.01.01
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

use std::cell::Cell;
use std::io;
use std::ptr::null_mut;

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

use super::{Screen, frame::check, tabs, view};
use crate::layout::{MIN_PANE_SPAN, PANE_GAP_PX, Rect, move_boundary, panes};

// 既存配置のツリー左端、右領域のオフセット、左右端から除く幅（ピクセル）。
const TREE_LEFT: i32 = 3;
const PANE_LEFT_OFFSET: i32 = 8;
const CONTENT_MARGINS: i32 = 11;
const MIN_TREE_WIDTH: i32 = 96;

/// 最後に配置した領域と分割状態です。
#[derive(Clone, Copy)]
struct Viewport {
	/// クライアント領域の幅。
	width: i32,
	/// 右ペインの上端。
	top: i32,
	/// 状態行より上の下端。
	bottom: i32,
	/// 表示する面数。
	count: usize,
	/// 左右配置なら `true`。
	columns: bool,
}

/// ドラッグで調整する境界です。
#[derive(Clone, Copy)]
enum Divider {
	/// ツリーと一覧の間の縦境界。
	Tree,
	/// 一覧ペイン同士の境界。
	Pane {
		/// 境界の前にあるペインの番号。
		index: usize,
		/// 開始時の面数。
		count: usize,
		/// 開始時に左右配置なら `true`。
		columns: bool,
	},
}

/// ウィンドウの捕捉中に保持する境界情報です。
#[derive(Clone, Copy)]
struct Drag {
	/// 開始時に確定した境界。
	divider: Divider,
	/// マウス座標と移動対象の境界座標との差。
	offset: i32,
}

/// 起動中の境界位置を UI スレッドで管理します。
#[derive(Default)]
pub(super) struct Split {
	/// 利用者が指定したツリーの幅。
	tree_width: Option<i32>,
	/// 上下2面、上下3面、左右2面、左右3面のサイズ比。
	sizes: [Option<[i32; 3]>; 4],
	/// 直近に取得した配置領域。描画時に更新します。
	viewport: Cell<Option<Viewport>>,
	/// マウス捕捉中の操作。捕捉喪失時は確定済みの幅を残します。
	drag: Option<Drag>,
}

//------------------------------------------------------------------------------
/**
 * 最新の配置領域を記録し、ツリー幅と右側のペイン矩形を返します。
 *
 * # Arguments
 *
 * `split` は起動中のサイズ設定、`width` は親の幅、`top` と `bottom` は内容の上下端です。
 * `count` は面数、`columns` は左右配置の場合 `true` です。座標および寸法の単位はピクセルです。
 */
//------------------------------------------------------------------------------
pub(super) fn areas(
	split: &Split,
	width: i32,
	top: i32,
	bottom: i32,
	count: usize,
	columns: bool,
) -> (i32, Vec<Rect>) {
	let viewport = Viewport {
		width,
		top,
		bottom,
		count,
		columns,
	};
	split.viewport.set(Some(viewport));
	calculate(split, viewport)
}

//------------------------------------------------------------------------------
/** 現在の入れ物に合わせたツリーの幅と右側の矩形を返します。座標の照会ではサイズ設定を変えません。 */
//------------------------------------------------------------------------------
fn calculate(split: &Split, viewport: Viewport) -> (i32, Vec<Rect>) {
	let width = viewport.width.max(0);
	let side = tree_width(viewport, split.tree_width.unwrap_or((width / 4).min(480)));
	let area = Rect {
		x: side + PANE_LEFT_OFFSET,
		y: viewport.top,
		width: width - side - CONTENT_MARGINS,
		height: viewport.bottom.saturating_sub(viewport.top),
	};
	let cells = panes(
		area,
		viewport.count,
		viewport.columns,
		split.sizes[slot(viewport)],
	);
	(side, cells)
}

//------------------------------------------------------------------------------
/** 分割方向と面数に対応する保存位置を返します。1 面では 2 面用の位置を使用します。 */
//------------------------------------------------------------------------------
fn slot(viewport: Viewport) -> usize {
	2 * usize::from(viewport.columns) + viewport.count.clamp(2, 3) - 2
}

//------------------------------------------------------------------------------
/** 指定幅を両側が表示できる範囲に収めます。幅が不足する場合は現在の親の幅に合わせて縮めます。 */
//------------------------------------------------------------------------------
fn tree_width(viewport: Viewport, desired: i32) -> i32 {
	let available = viewport.width.saturating_sub(CONTENT_MARGINS).max(0);
	let min_tree = MIN_TREE_WIDTH.min(available / 4);
	// 左右配置ではペイン数に応じて右端側に必要な幅を確保する。
	let panes = if viewport.columns {
		viewport.count.clamp(1, 3) as i32
	} else {
		1
	};
	let min_right = MIN_PANE_SPAN * panes + PANE_GAP_PX * (panes - 1);
	desired.clamp(min_tree, (available - min_right).max(min_tree))
}

//------------------------------------------------------------------------------
/** マウス位置が実際の隙間にあれば、操作境界とつかんだ位置の差を返します。 */
//------------------------------------------------------------------------------
fn hit(viewport: Viewport, side: i32, cells: &[Rect], x: i32, y: i32) -> Option<Drag> {
	// バーと状態欄は境界の操作範囲に含めない。
	if !(viewport.top..viewport.bottom).contains(&y) {
		return None;
	}
	// ツリーとペインの間の背景部分でツリー幅を調整する。
	if (side + TREE_LEFT..side + PANE_LEFT_OFFSET).contains(&x) && x < viewport.width {
		return Some(Drag {
			divider: Divider::Tree,
			offset: x - side,
		});
	}
	let (axis, cross) = axes(viewport.columns, x, y);
	// 現在表示している各面の組から、ポインターのある隙間を探す。
	for (index, pair) in cells.windows(2).enumerate() {
		let (start, cross_start) = axes(viewport.columns, pair[0].x, pair[0].y);
		let (span, cross_span) = axes(viewport.columns, pair[0].width, pair[0].height);
		let (next, _) = axes(viewport.columns, pair[1].x, pair[1].y);
		let edge = start + span;
		// 隣の面までの隙間だけを対象にし、一覧やタブのクリックを奪わない。
		if (edge..next).contains(&axis) && (cross_start..cross_start + cross_span).contains(&cross)
		{
			return Some(Drag {
				divider: Divider::Pane {
					index,
					count: viewport.count,
					columns: viewport.columns,
				},
				offset: axis - edge,
			});
		}
	}
	None
}

//------------------------------------------------------------------------------
/** 座標や寸法の組を分割方向、直交方向の順で返します。 */
//------------------------------------------------------------------------------
fn axes(columns: bool, x: i32, y: i32) -> (i32, i32) {
	// 左右配置では x が分割方向です。
	if columns { (x, y) } else { (y, x) }
}

//------------------------------------------------------------------------------
/** 境界の方向に合う共有カーソルを選びます。共有ハンドルを解放する必要はありません。 */
//------------------------------------------------------------------------------
fn cursor(divider: Divider) {
	let id = match divider {
		Divider::Tree | Divider::Pane { columns: true, .. } => wm::IDC_SIZEWE,
		Divider::Pane { columns: false, .. } => wm::IDC_SIZENS,
	};
	// SAFETY: NULL インスタンスと定義済み識別子で、システム所有のカーソルを借りる。
	let resize_cursor = unsafe { wm::LoadCursorW(null_mut(), id) };
	// 環境が共有カーソルを返さない場合は、既定の表示を維持する。
	if !resize_cursor.is_null() {
		// SAFETY: 取得した有効な共有カーソルを UI スレッドで設定する。
		unsafe { wm::SetCursor(resize_cursor) };
	}
}

//------------------------------------------------------------------------------
/**
 * 境界上のマウス入力だけを処理し、処理した場合は `true` を返します。
 *
 * # Errors
 *
 * 捕捉の解放または画面の再配置に失敗した場合はエラーを返します。
 */
//------------------------------------------------------------------------------
pub(super) fn input(ui: &mut Screen, msg: &wm::MSG) -> io::Result<bool> {
	let window = ui.frame.handle;
	// SAFETY: GetCapture は呼び出し元の UI スレッドの捕捉先を照会するだけ。
	let lost_capture = ui.split.drag.is_some() && unsafe { GetCapture() != window };
	// 捕捉を失った後は、最後に確定した配置を残してドラッグ状態を破棄する。
	if lost_capture {
		ui.split.drag = None;
	}
	// 子コントロールと、境界操作に関係のない通知は既存の処理へ渡す。
	if msg.hwnd != window
		|| !matches!(
			msg.message,
			wm::WM_MOUSEMOVE | wm::WM_LBUTTONDOWN | wm::WM_LBUTTONUP
		) {
		return Ok(false);
	}
	// 初期配置より前には操作対象がない。
	let Some(viewport) = ui.split.viewport.get() else {
		return Ok(false);
	};
	let (side, cells) = calculate(&ui.split, viewport);
	// マウス座標は親のクライアント領域の符号付き 16 ビット整数。
	let x = i32::from(msg.lParam as i16);
	let y = i32::from((msg.lParam >> 16) as i16);

	// 捕捉中は、マウスが境界やウィンドウの外に出ても開始時の境界を動かす。
	if let Some(drag) = ui.split.drag {
		let (valid, changed) = update(&mut ui.split, viewport, side, &cells, drag, x, y);
		// 終了操作や、方向・面数の変更で操作対象がなくなった場合は捕捉を返す。
		if msg.message == wm::WM_LBUTTONUP || !valid {
			ui.split.drag = None;
			// SAFETY: このスレッドが所有する親の捕捉を解放する。コールバックは UI 状態を参照しない。
			check(unsafe { ReleaseCapture() })?;
		} else {
			cursor(drag.divider);
		}
		// 位置を変えた場合にだけ、子コントロールを移動する。
		if changed {
			view::arrange(ui)?;
		}
		return Ok(true);
	}

	// 子コントロールの間にある露出した境界からだけドラッグを開始する。
	let Some(drag) = hit(viewport, side, &cells, x, y) else {
		return Ok(false);
	};
	// 左ボタンを押したときだけ捕捉を取得し、カーソルを動かすだけの操作と区別する。
	if msg.message == wm::WM_LBUTTONDOWN {
		// SAFETY: 同じ UI スレッドに属する有効な親に捕捉を設定する。
		let captured = unsafe {
			SetCapture(window);
			GetCapture() == window
		};
		// 親が捕捉を取得した場合にだけ、ドラッグを開始する。
		if captured {
			tabs::hide(ui);
			ui.split.drag = Some(drag);
		}
	}
	cursor(drag.divider);
	Ok(true)
}

//------------------------------------------------------------------------------
/** ドラッグ対象が現行配置でも有効かと、寸法を更新したかを順に返します。 */
//------------------------------------------------------------------------------
fn update(
	split: &mut Split,
	viewport: Viewport,
	side: i32,
	cells: &[Rect],
	drag: Drag,
	x: i32,
	y: i32,
) -> (bool, bool) {
	match drag.divider {
		Divider::Tree => {
			let new_side = tree_width(viewport, x - drag.offset);
			// 最小寸法で既に止まっている場合は希望寸法を上書きしない。
			if new_side == side {
				return (true, false);
			}
			split.tree_width = Some(new_side);
			(true, true)
		}
		Divider::Pane {
			index,
			count,
			columns,
		} => {
			// 方向や面数が変わった後に、別の境界を操作しない。
			if count != viewport.count || columns != viewport.columns {
				return (false, false);
			}
			// 極小の配置などで操作対象を失った場合もドラッグを取り消す。
			let Some(cell) = cells.get(index) else {
				return (false, false);
			};
			let ((axis, _), (start, _), (span, _)) = (
				axes(columns, x, y),
				axes(columns, cell.x, cell.y),
				axes(columns, cell.width, cell.height),
			);
			let delta = (axis - drag.offset).saturating_sub(start + span);
			// 最小寸法に達した場合や同じ位置では、現在のサイズ比を維持する。
			let Some(sizes) = move_boundary(cells, columns, index, delta) else {
				return (true, false);
			};
			split.sizes[slot(viewport)] = Some(sizes);
			(true, true)
		}
	}
}

//------------------------------------------------------------------------------
/** 記録済みの表示領域から現在のツリー幅と各面の寸法を返します。初回配置前は均等にします。 */
//------------------------------------------------------------------------------
pub(super) fn snapshot(split: &Split) -> (i32, [i32; 3]) {
	// 初回配置前は基準寸法を作業セットに記録する
	let Some(viewport) = split.viewport.get() else {
		return (240, [1, 0, 0]);
	};
	let (width, cells) = calculate(split, viewport);
	let mut sizes = [0; 3];
	// 各ペインの実寸を分割順に控える
	for (size, cell) in sizes.iter_mut().zip(cells) {
		// 左右分割なら幅、上下分割なら高さを記録する
		*size = if viewport.columns {
			cell.width
		} else {
			cell.height
		}
		.max(1);
	}
	(width, sizes)
}

//------------------------------------------------------------------------------
/** 検証済みの set の寸法を split に適用します。別の分割方向の比率は変更しません。 */
//------------------------------------------------------------------------------
pub(super) fn restore(split: &mut Split, set: &crate::worksets::Workset) {
	split.tree_width = Some(set.tree_width);
	// 分割時だけ方向と面数に対応する寸法を戻す
	if set.count > 1 {
		split.sizes[2 * usize::from(set.columns) + set.count - 2] = Some(set.sizes);
	}
}

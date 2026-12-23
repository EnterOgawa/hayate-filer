//------------------------------------------------------------------------------
/*!
 * - ファイル: paint.rs
 * - 概要: 書庫の仮想一覧にツリーの枝、開閉ボタン、アイコンと項目名を描きます。
 * - バージョン: 01.01.00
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

use windows_sys::Win32::{
	Foundation::{HWND, RECT},
	Graphics::Gdi as gdi,
	UI::{Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
};

use super::super::{theme, wide};

/// 同じ描画通知から取得した一行の表示情報です。
struct Row {
	/// 画面に表示する末尾名です。
	name: String,
	/// ファイルの展開後のバイト数。フォルダでは表示しません。
	size: Option<u64>,
	/// 同期描画中だけ借用する小画像リストと、項目の画像番号です。
	icon: (cc::HIMAGELIST, i32),
	/// ルートを 0 とする深さです。
	depth: usize,
	/// 子を持つフォルダだけの開閉状態です。
	expanded: Option<bool>,
	/// 同じ親の下で後続項目を持つかを示します。
	next_sibling: bool,
	/// 兄弟の表示が後続する祖先の深さです。
	branches: Vec<usize>,
}

/// 一覧から同期取得した小画像と、開閉ボタンに共通する物理ピクセル寸法です。
struct Layout {
	/// 設定された小画像の幅です。
	icon_width: i32,
	/// 設定された小画像の高さです。
	icon_height: i32,
}

impl Layout {
	//------------------------------------------------------------------------------
	/** UI スレッドで一覧の小画像サイズを照会し、未設定時は標準小画像の寸法を使います。 */
	//------------------------------------------------------------------------------
	fn new(list: HWND) -> Self {
		// SAFETY: 同一 UI スレッドの一覧から数値を取り、画像の寸法をローカル変数へ書き出す。
		unsafe {
			let images = wm::SendMessageW(list, cc::LVM_GETIMAGELIST, cc::LVSIL_SMALL as usize, 0)
				as cc::HIMAGELIST;
			let mut icon_width = wm::GetSystemMetrics(wm::SM_CXSMICON).max(1);
			let mut icon_height = wm::GetSystemMetrics(wm::SM_CYSMICON).max(1);
			// 画像があれば実寸から本文の開始位置を決める
			if images != 0 {
				cc::ImageList_GetIconSize(images, &mut icon_width, &mut icon_height);
			}
			Self {
				icon_width: icon_width.max(1),
				icon_height: icon_height.max(1),
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 小画像幅に合わせた余白をピクセルで返します。 */
	//------------------------------------------------------------------------------
	fn gap(&self) -> i32 {
		(self.icon_width / 4).max(3)
	}

	//------------------------------------------------------------------------------
	/** 第 0 列の `cell` と階層 `depth` から未クリップの開閉ボタン矩形を求めます。 */
	//------------------------------------------------------------------------------
	fn toggle(&self, cell: RECT, depth: usize) -> RECT {
		let step = self.icon_width + self.gap();
		let depth = i32::try_from(depth).unwrap_or(i32::MAX);
		let left = (cell.left + self.gap()).saturating_add(depth.saturating_mul(step));
		let size = (self.icon_width * 9 / 16).max(5) | 1;
		let top = cell.top + ((cell.bottom - cell.top - size) / 2).max(0);
		RECT {
			left,
			top,
			right: left.saturating_add(size),
			bottom: (top + size).min(cell.bottom),
		}
	}
}

//------------------------------------------------------------------------------
/** 横スクロールや列幅変更を反映した二列の横座標と、表示行の縦座標を取得します。 */
//------------------------------------------------------------------------------
fn cells(list: HWND, row: usize) -> Option<[RECT; 2]> {
	let mut bounds = RECT {
		left: cc::LVIR_BOUNDS as i32,
		..Default::default()
	};
	// SAFETY: UI スレッドの一覧と見出しへ、同期呼び出し中だけ有効な矩形を出力先として渡す。
	unsafe {
		// 行が消えていれば描画対象にしない
		if wm::SendMessageW(list, cc::LVM_GETITEMRECT, row, &raw mut bounds as isize) == 0 {
			return None;
		}
		let header = wm::SendMessageW(list, cc::LVM_GETHEADER, 0, 0) as HWND;
		// 列幅を特定できないときは標準描画に任せる
		if header.is_null() {
			return None;
		}
		let mut cells = [RECT::default(); 2];
		// 列ごとの左右端を現在のヘッダーから取得する
		for (index, rect) in cells.iter_mut().enumerate() {
			// 列位置を取得できなければ不完全な矩形を使わない
			if wm::SendMessageW(
				header,
				cc::HDM_GETITEMRECT,
				index,
				(rect as *mut RECT) as isize,
			) == 0
			{
				return None;
			}
			gdi::MapWindowPoints(header, list, (rect as *mut RECT).cast(), 2);
			rect.top = bounds.top.max(rect.bottom);
			rect.bottom = bounds.bottom;
		}
		Some(cells)
	}
}

//------------------------------------------------------------------------------
/**
 * 指定した一覧行と深さの開閉ボタンについて、描画と同じクライアント座標を返します。
 * 第 0 列と一覧クライアント領域でクリップし、画面外または照会失敗時は None を返します。
 * 呼び出し元が、指定行に開閉できる子があることを確認してから使用します。
 */
//------------------------------------------------------------------------------
pub(super) fn toggle_rect(list: HWND, row: usize, depth: usize) -> Option<RECT> {
	let [cell, _] = cells(list, row)?;
	let mut client = RECT::default();
	// SAFETY: 同一 UI スレッドの一覧へ有効なクライアント矩形の出力先を渡す。
	if unsafe { wm::GetClientRect(list, &mut client) } == 0 {
		return None;
	}
	let toggle = Layout::new(list).toggle(cell, depth);
	let rect = RECT {
		left: toggle.left.max(cell.left).max(client.left),
		top: toggle.top.max(cell.top).max(client.top),
		right: toggle.right.min(cell.right).min(client.right),
		bottom: toggle.bottom.min(cell.bottom).min(client.bottom),
	};
	(rect.left < rect.right && rect.top < rect.bottom).then_some(rect)
}

//------------------------------------------------------------------------------
/** 画面に必要な表示情報と取得済みの行画像を取得し、Win32 呼び出しより前に借用を終えます。 */
//------------------------------------------------------------------------------
fn row_visual(index: usize) -> Option<Row> {
	super::ROWS.with_borrow(|tree| {
		let member = tree.get(index)?;
		let mut branches = Vec::new();
		let mut item = index;
		// 親を上にたどり、先祖がなくなるか不正な参照で止める
		while let Some(parent) = tree.parent(item).filter(|&parent| parent < item) {
			let depth = tree.depth(parent);
			// 後続の兄弟に接続する縦線だけを残す
			if depth > 0 && tree.has_next_sibling(parent) {
				branches.push(depth);
			}
			item = parent;
		}
		let expanded = tree.expanded(index);
		Some(Row {
			name: member
				.name
				.rsplit('/')
				.next()
				.unwrap_or(&member.name)
				.to_owned(),
			size: (!member.directory).then_some(member.size),
			icon: super::images::picture(member, expanded),
			depth: tree.depth(index),
			expanded,
			next_sibling: tree.has_next_sibling(index),
			branches,
		})
	})
}

//------------------------------------------------------------------------------
/** 選択とフォーカスに対応する背景、文字、枝の COLORREF を共通テーマから選びます。 */
//------------------------------------------------------------------------------
fn colors(selected: bool, focused: bool) -> (u32, u32, u32) {
	// 暗色時は選択とフォーカスに合う背景色を選ぶ
	if theme::dark() {
		let background = match (selected, focused) {
			(true, true) => theme::SELECT,
			(true, false) => theme::PANEL,
			_ => theme::BASE,
		};
		return (background, theme::TEXT, 0xb3aaa2);
	}
	let (background, foreground, branch) = match (selected, focused) {
		(true, true) => (
			gdi::COLOR_HIGHLIGHT,
			gdi::COLOR_HIGHLIGHTTEXT,
			gdi::COLOR_HIGHLIGHTTEXT,
		),
		(true, false) => (
			gdi::COLOR_BTNFACE,
			gdi::COLOR_WINDOWTEXT,
			gdi::COLOR_GRAYTEXT,
		),
		_ => (
			gdi::COLOR_WINDOW,
			gdi::COLOR_WINDOWTEXT,
			gdi::COLOR_GRAYTEXT,
		),
	};
	// SAFETY: 通常色で OS の現在の選択色と文字色だけを照会する。
	unsafe {
		(
			gdi::GetSysColor(background),
			gdi::GetSysColor(foreground),
			gdi::GetSysColor(branch),
		)
	}
}

//------------------------------------------------------------------------------
/** 借用中の DC へ枝やボタンの矩形を塗ります。面積がなければ何も描きません。 */
//------------------------------------------------------------------------------
fn fill(dc: gdi::HDC, rect: RECT, color: u32) {
	// 空の領域に対する描画を省く
	if rect.left < rect.right && rect.top < rect.bottom {
		// SAFETY: 現在の描画通知の DC でシステム所有ブラシを借用し、その色を復元する。
		unsafe {
			let old = gdi::SetDCBrushColor(dc, color);
			gdi::FillRect(dc, &rect, gdi::GetStockObject(gdi::DC_BRUSH));
			gdi::SetDCBrushColor(dc, old);
		}
	}
}

//------------------------------------------------------------------------------
/** 列幅からはみ出す名前とサイズに省略記号を入れ、既定フォントで一行描きます。 */
//------------------------------------------------------------------------------
fn text(dc: gdi::HDC, mut rect: RECT, text: &str, align: u32) {
	// 幅のないセルに文字を描かない
	if rect.left >= rect.right {
		return;
	}
	let text = wide(text);
	// SAFETY: 同期描画中だけ借用する DC に終端付き UTF-16 と有効な矩形を渡す。
	unsafe {
		gdi::DrawTextW(
			dc,
			text.as_ptr(),
			-1,
			&mut rect,
			align | gdi::DT_NOPREFIX | gdi::DT_SINGLELINE | gdi::DT_VCENTER | gdi::DT_END_ELLIPSIS,
		);
	}
}

//------------------------------------------------------------------------------
/** 第 0 列の範囲内に枝、開閉記号、アイコンと末尾名を描き、DC のクリップを元に戻します。 */
//------------------------------------------------------------------------------
fn name_cell(dc: gdi::HDC, cell: RECT, row: &Row, layout: &Layout, background: u32, branch: u32) {
	// SAFETY: 同期描画中の DC のクリップを一時的に狭め、関数の末尾で復元する。
	let saved = unsafe { gdi::SaveDC(dc) };
	// 描画状態を復元できない場合は装飾を省く
	if saved == 0 {
		return;
	}
	// SAFETY: 列を超える枝、ボタンと画像に対して、有効な描画先のクリップだけを変更する。
	unsafe { gdi::IntersectClipRect(dc, cell.left, cell.top, cell.right, cell.bottom) };
	let toggle = layout.toggle(cell, row.depth);
	let mid_y = cell.top + (cell.bottom - cell.top) / 2;
	let mid_x = toggle.left + (toggle.right - toggle.left) / 2;
	let icon_x = toggle.right.saturating_add(layout.gap());
	// 祖先から続く枝を該当する深さに描く
	for &depth in &row.branches {
		let ancestor = layout.toggle(cell, depth);
		let x = ancestor.left + (ancestor.right - ancestor.left) / 2;
		fill(
			dc,
			RECT {
				left: x,
				right: x.saturating_add(1),
				..cell
			},
			branch,
		);
	}
	// ルート以外で列内に収まる枝だけを接続する
	if row.depth > 0 && mid_x < cell.right {
		// 次の兄弟があれば下端まで縦線を延ばす
		let end = if row.next_sibling {
			cell.bottom
		} else {
			mid_y + 1
		};
		fill(
			dc,
			RECT {
				left: mid_x,
				top: cell.top,
				right: mid_x + 1,
				bottom: end,
			},
			branch,
		);
		fill(
			dc,
			RECT {
				left: mid_x,
				top: mid_y,
				right: icon_x,
				bottom: mid_y + 1,
			},
			branch,
		);
	}
	// 列幅に収まる展開可能な項目にだけ操作枠を描く
	if let Some(expanded) = row.expanded
		&& toggle.left < cell.right
	{
		fill(dc, toggle, branch);
		fill(
			dc,
			RECT {
				left: toggle.left + 1,
				top: toggle.top + 1,
				right: toggle.right - 1,
				bottom: toggle.bottom - 1,
			},
			background,
		);
		let arm = (toggle.right - toggle.left - 3) / 2;
		fill(
			dc,
			RECT {
				left: mid_x - arm,
				top: mid_y,
				right: mid_x + arm + 1,
				bottom: mid_y + 1,
			},
			branch,
		);
		// 閉じた枝には縦棒を加えてプラスにする
		if !expanded {
			fill(
				dc,
				RECT {
					left: mid_x,
					top: mid_y - arm,
					right: mid_x + 1,
					bottom: mid_y + arm + 1,
				},
				branch,
			);
		}
	}
	let (images, icon) = row.icon;
	// 可視範囲に重なる画像だけを描画する
	if images != 0 && icon_x < cell.right && icon_x + layout.icon_width > cell.left {
		// SAFETY: 画像リストの所有者は描画中も生存し、描画通知の DC に一つの画像だけを描く。
		unsafe {
			cc::ImageList_Draw(
				images,
				icon,
				dc,
				icon_x,
				mid_y - layout.icon_height / 2,
				cc::ILD_TRANSPARENT,
			)
		};
	}
	text(
		dc,
		RECT {
			left: icon_x.saturating_add(layout.icon_width + layout.gap()),
			right: cell.right - layout.gap(),
			..cell
		},
		&row.name,
		gdi::DT_LEFT,
	);
	// SAFETY: この関数内で保存した状態だけを復元する。
	unsafe { gdi::RestoreDC(dc, saved) };
}

//------------------------------------------------------------------------------
/**
 * 書庫一覧の同期 NM_CUSTOMDRAW 通知を処理します。親から通知中の draw を借りる間だけ描画します。
 * 行の取得や DC の保存に失敗した場合は標準描画に任せ、描画できた行は既定の内容を抑止します。
 */
//------------------------------------------------------------------------------
pub(super) fn draw(draw: &cc::NMLVCUSTOMDRAW) -> isize {
	let info = &draw.nmcd;
	// 全体の描画開始時に行ごとの通知を依頼する
	if info.dwDrawStage == cc::CDDS_PREPAINT {
		return cc::CDRF_NOTIFYITEMDRAW as isize;
	}
	// 行の描画前以外は標準処理に戻す
	if info.dwDrawStage != cc::CDDS_ITEMPREPAINT || info.hdc.is_null() {
		return cc::CDRF_DODEFAULT as isize;
	}
	let list = info.hdr.hwndFrom;
	// 対象の行情報が失効していたら標準描画に任せる
	let Some(row) = row_visual(info.dwItemSpec) else {
		return cc::CDRF_DODEFAULT as isize;
	};
	// 両列の範囲を確定できない間は独自描画を避ける
	let Some([name, size]) = cells(list, info.dwItemSpec) else {
		return cc::CDRF_DODEFAULT as isize;
	};
	let layout = Layout::new(list);
	let dc = info.hdc;
	// SAFETY: 一覧の状態照会に値だけを渡し、描画通知が所有する DC の設定を保存する。
	let (state, focused, saved) = unsafe {
		(
			wm::SendMessageW(
				list,
				cc::LVM_GETITEMSTATE,
				info.dwItemSpec,
				(cc::LVIS_SELECTED | cc::LVIS_FOCUSED) as isize,
			) as u32,
			kb::GetFocus() == list,
			gdi::SaveDC(dc),
		)
	};
	// 描画元の状態を保存できない場合は変更しない
	if saved == 0 {
		return cc::CDRF_DODEFAULT as isize;
	}
	let (background, foreground, branch) = colors(state & cc::LVIS_SELECTED != 0, focused);
	let row_rect = RECT {
		left: name.left.min(size.left),
		right: name.right.max(size.right),
		..name
	};
	fill(dc, row_rect, background);
	// SAFETY: 同じ一覧が所有するフォントを選択し、保存済み DC の設定を変更する。
	unsafe {
		let font = wm::SendMessageW(list, wm::WM_GETFONT, 0, 0);
		// 一覧の指定フォントで列の文字寸法をそろえる
		if font != 0 {
			gdi::SelectObject(dc, font as _);
		}
		gdi::SetTextAlign(dc, gdi::TA_LEFT | gdi::TA_TOP);
		gdi::SetBkMode(dc, gdi::TRANSPARENT as i32);
		gdi::SetTextColor(dc, foreground);
	}
	name_cell(dc, name, &row, &layout, background, branch);
	// 長さが分かるファイルだけサイズ欄を埋める
	if let Some(bytes) = row.size {
		text(
			dc,
			RECT {
				left: size.left + layout.gap(),
				right: size.right - layout.gap(),
				..size
			},
			&format!("{bytes} B"),
			gdi::DT_RIGHT,
		);
	}
	// SAFETY: 表示中の行の枠だけを描き、保存した DC の設定を必ず戻す。
	unsafe {
		// 入力先の一覧の現在行だけに操作枠を示す
		if focused && state & cc::LVIS_FOCUSED != 0 {
			gdi::DrawFocusRect(dc, &row_rect);
		}
		gdi::RestoreDC(dc, saved);
	}
	(cc::CDRF_SKIPDEFAULT | cc::CDRF_SKIPPOSTPAINT) as isize
}

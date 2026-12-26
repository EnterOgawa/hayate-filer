//------------------------------------------------------------------------------
/*!
 * - ファイル: drag.rs
 * - 概要: ドラッグしたノートの移動先を強調し、ドロップ時に確定
 * - バージョン: 01.01.00
 * - 作成日: 2026/12/25
 * - 制作者: Shunji Ogawa
 * - 著作権: Copyright (c) 2026 EnterSystem CO.,LTD.
 *
 * ライセンス:
 * SPDX-License-Identifier: Apache-2.0
 * 本ファイルには Apache License, Version 2.0 が適用されます。
 * <https://www.apache.org/licenses/LICENSE-2.0>
 *
 * 会社名: EnterSystem
 */
//------------------------------------------------------------------------------

use super::*;

/// 押下時の項目と移動量です
pub(in super::super) struct Drag {
	/// 元の項目です
	item: isize,
	/// 押下座標です
	start: POINT,
	/// 移動開始を判定します
	active: bool,
}

//------------------------------------------------------------------------------
/** 自分のマウス捕捉と移動先表示だけを解除します */
//------------------------------------------------------------------------------
pub(in super::super) fn cancel_drag(s: &mut Sidebar) {
	if s.drag.take().is_some() {
		// SAFETY: 同一スレッドで所有中のツリーだけを対象にする
		unsafe {
			wm::SendMessageW(s.tree, cc::TVM_SETINSERTMARK, 0, 0);
			wm::SendMessageW(s.tree, cc::TVM_SELECTITEM, cc::TVGN_DROPHILITE as usize, 0);
			if kb::GetCapture() == s.tree {
				kb::ReleaseCapture();
			}
		}
	}
}

//------------------------------------------------------------------------------
/** 通常のクリックでは項目を選択し、挿入先かフォルダ上で離したときに移動を予約します。捕捉喪失と Esc は取り消します */
//------------------------------------------------------------------------------
pub(super) fn handle(s: &mut Sidebar, msg: &wm::MSG) -> bool {
	if s.drag.is_some() {
		// SAFETY: UI スレッドのマウス捕捉先を照合する
		if unsafe { kb::GetCapture() } != s.tree
			|| msg.message == wm::WM_KEYDOWN
			|| s.busy()
			|| s.job.is_some()
		{
			cancel_drag(s);
			return msg.message == wm::WM_KEYDOWN && msg.wParam == 27;
		}
	}
	if msg.hwnd != s.tree
		|| s.busy()
		|| s.job.is_some()
		|| s.filtered
		|| !matches!(
			msg.message,
			wm::WM_LBUTTONDOWN | wm::WM_MOUSEMOVE | wm::WM_LBUTTONUP
		) {
		return false;
	}
	if s.drag.is_none() && msg.message != wm::WM_LBUTTONDOWN {
		return false;
	}
	let pt = POINT {
		x: msg.lParam as i16 as i32,
		y: (msg.lParam >> 16) as i16 as i32,
	};
	let mut hit = cc::TVHITTESTINFO {
		pt,
		..Default::default()
	};
	// SAFETY: ツリーの同期通知内でだけ構造体を貸す
	unsafe {
		wm::SendMessageW(s.tree, cc::TVM_HITTEST, 0, &raw mut hit as isize);
	}
	if msg.message == wm::WM_LBUTTONDOWN {
		if hit.flags & cc::TVHT_ONITEM == 0 || !s.items.contains_key(&hit.hItem) {
			return false;
		}
		focus(s.tree, false);
		// SAFETY: 押下中のツリーを捕捉し、解除時に所有者を照合する
		unsafe {
			kb::SetCapture(s.tree);
		}
		s.drag = Some(Drag {
			item: hit.hItem,
			start: pt,
			active: false,
		});
		return true;
	}
	let Some(d) = s.drag.as_mut() else {
		return false;
	};
	d.active |= (pt.x - d.start.x).abs() >= 4 || (pt.y - d.start.y).abs() >= 4;
	let item = d.item;
	let active = d.active;
	let (source, dir) = &s.book.rows[s.items[&item]];
	let mut anchor = None;
	let target = if hit.hItem == item
		|| hit.flags & (cc::TVHT_ONITEM | cc::TVHT_ONITEMRIGHT | cc::TVHT_ONITEMINDENT) == 0
	{
		None
	} else if let Some(i) = s.items.get(&hit.hItem) {
		let (p, folder) = &s.book.rows[*i];
		let mut rect = windows_sys::Win32::Foundation::RECT::default();
		// SAFETY: 同じツリーの行ハンドルを RECT の先頭に格納し、同期送信中だけ貸す
		let valid = unsafe {
			(&raw mut rect)
				.cast::<cc::HTREEITEM>()
				.write_unaligned(hit.hItem);
			wm::SendMessageW(s.tree, cc::TVM_GETITEMRECT, 0, &raw mut rect as isize) != 0
		};
		let y = pt.y - rect.top;
		let h = rect.bottom - rect.top;
		if !valid || h <= 0 {
			None
		} else if *folder && y >= h / 4 && y < h - h / 4 {
			Some(p.as_path())
		} else {
			anchor = Some((p.clone(), y >= h / 2));
			p.parent()
		}
	} else {
		Some(s.book.profile.root.as_path())
	};
	let target = target
		.filter(|p| !p.starts_with(source) && (anchor.is_some() || source.parent() != Some(*p)));
	if msg.message == wm::WM_MOUSEMOVE {
		let mark = if active && target.is_some() {
			hit.hItem
		} else {
			0
		};
		// SAFETY: 同期照会した行に挿入線または移動先の強調を表示する
		unsafe {
			wm::SendMessageW(
				s.tree,
				cc::TVM_SELECTITEM,
				cc::TVGN_DROPHILITE as usize,
				if anchor.is_none() { mark } else { 0 },
			);
			wm::SendMessageW(
				s.tree,
				cc::TVM_SETINSERTMARK,
				usize::from(anchor.as_ref().is_some_and(|a| a.1)),
				if anchor.is_some() { mark } else { 0 },
			);
		}
		return true;
	}
	let change = target.map(|p| Change {
		action: MOVE,
		path: source.clone(),
		dir: *dir,
		name: String::new(),
		destination: Some(p.to_owned()),
		anchor,
		clip: None,
	});
	cancel_drag(s);
	if !active {
		// SAFETY: クリックしたツリーの有効な項目を選ぶ
		unsafe {
			wm::SendMessageW(s.tree, cc::TVM_SETINSERTMARK, 0, 0);
			wm::SendMessageW(s.tree, cc::TVM_SELECTITEM, cc::TVGN_CARET as usize, item);
		}
	} else if let Some(change) = change {
		s.waiting = None;
		s.change = Some(change);
		set(s.info, "移動中…");
	}
	true
}

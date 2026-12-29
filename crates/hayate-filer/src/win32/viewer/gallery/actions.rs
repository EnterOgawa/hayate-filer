//------------------------------------------------------------------------------
/*!
 * - ファイル: actions.rs
 * - 概要: サムネイルの選択画像を本体のファイル操作に渡し、確定した変更を反映します
 * - バージョン: 01.01.00
 * - 作成日: 2026/12/21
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

use super::{Gallery, HWND, Screen, kb, wm};
use crate::{
	shortcuts::{Bindings, COPY, RECYCLE},
	win32::{
		RENAME, context,
		file_job::{self, Jobs, Request},
		keys, rename,
	},
};
use std::{
	path::{Path, PathBuf},
	rc::{Rc, Weak},
};
use windows_sys::Win32::System::DataExchange;

/// UI スレッドで操作元の寿命だけを追跡し、画面を保持しません
#[derive(Clone)]
pub(in crate::win32) struct Origin(Weak<()>);

impl Origin {
	//------------------------------------------------------------------------------
	/** ui に発行元の一覧がまだ存在するときだけ確認画面の所有者を返します */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn owner(&self, ui: &Screen) -> Option<HWND> {
		let gallery = ui.gallery.as_ref()?;
		Rc::ptr_eq(&self.0.upgrade()?, &gallery.token).then_some(gallery.frame.handle)
	}

	//------------------------------------------------------------------------------
	/** 操作を始めた一覧の状態欄へ text を表示します。閉じた場合は何もしません */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn notice(&self, ui: &mut Screen, text: &'static str) {
		if self.owner(ui).is_some()
			&& let Some(gallery) = &mut ui.gallery
		{
			gallery.notice = Some(text);
			gallery.refresh();
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 一覧宛ての msg を bindings に従って変換します。右クリック時は対象を先に選択します。
 * 空欄・取消・長押しは 0、対象外のキーは None を返します
 */
//------------------------------------------------------------------------------
pub(super) fn command(g: &mut Gallery, msg: &wm::MSG, bindings: Bindings) -> Option<usize> {
	if msg.message == wm::WM_RBUTTONUP && msg.hwnd == g.list {
		let x = i32::from(msg.lParam as i16);
		let y = i32::from((msg.lParam >> 16) as i16);
		let Some(index) = g.cards.hit(g.top(), x, y) else {
			return Some(0);
		};
		g.select(index);
		let t = g.cards.labels;
		let items = [
			(COPY, t.context_copy),
			(RENAME, t.rename),
			(RECYCLE, t.context_recycle),
		]
		.map(|(id, label)| {
			let text = bindings
				.get(id)
				.map_or_else(|| label.to_owned(), |k| format!("{label}\t{}", k.label()));
			(id, text)
		});
		return Some(
			context::item_menu(g.frame.handle, msg.pt, &items).unwrap_or_else(|_| {
				g.notice = Some(t.context_error);
				g.refresh();
				0
			}),
		);
	}
	if msg.message != wm::WM_KEYDOWN {
		return None;
	}
	let key = keys::pressed(msg.wParam);
	let id = bindings
		.command(key)
		.or_else(|| file_job::permanent_key(key))?;
	if !matches!(id, COPY | RECYCLE | RENAME | file_job::PERMANENT) {
		return None;
	}
	if msg.lParam & (1 << 30) != 0 {
		return Some(0);
	}
	if id == RECYCLE && key.code == kb::VK_DELETE && !(key.ctrl || key.shift || key.alt) {
		return Some(file_job::DELETE_KEY);
	}
	Some(id)
}

//------------------------------------------------------------------------------
/** 選択中の一枚を固定して id の処理を依頼します。削除は表示時の実体を添え、受付失敗時は元の一覧を保持します */
//------------------------------------------------------------------------------
pub(super) fn run(ui: &mut Screen, jobs: &mut Jobs, id: usize) {
	let Some(g) = &ui.gallery else { return };
	if id == 0 {
		return;
	}
	let origin = Origin(Rc::downgrade(&g.token));
	let t = g.cards.labels;
	if rename::editing(ui) {
		origin.notice(ui, t.context_busy);
		return;
	}
	let selected = g.cards.selected.get();
	let path = g.cards.paths.borrow()[selected].clone();
	if id == RENAME {
		if Jobs::occupied(&path) {
			origin.notice(ui, t.context_busy);
			return;
		}
		let owner = g.frame.handle;
		if rename::image(ui, owner, path, origin.clone()).is_err() {
			origin.notice(ui, t.rename_failed);
		}
		return;
	}
	// 古いパスだけで削除を受け付けず、読み込んだカードの識別値を専用 STA へ渡す
	if matches!(id, RECYCLE | file_job::DELETE_KEY | file_job::PERMANENT) {
		let identity = g
			.cards
			.cache
			.borrow()
			.get(&selected)
			.and_then(|card| card.identity);
		// 未読込や識別不能の場合は削除を依頼せず、カードとファイルを保持する
		if identity.is_some_and(|identity| jobs.delete_image(id, path, identity)) {
			jobs.set_gallery(origin);
		} else {
			let message = if id == file_job::PERMANENT {
				t.local_delete_error
			} else {
				t.recycle_error
			};
			origin.notice(ui, message);
		}
		return;
	}
	let request = Request {
		id,
		zip: ui.zip,
		paths: vec![path],
		members: vec![],
		point: Default::default(),
		// SAFETY: クリップボードを開かず、開始時の更新番号のみ取得する
		sequence: unsafe { DataExchange::GetClipboardSequenceNumber() },
	};
	if jobs.enqueue(request, None) {
		jobs.set_gallery(origin);
	} else {
		origin.notice(ui, t.context_error);
	}
}

//------------------------------------------------------------------------------
/** 改名済みの old がある場合だけ new に置き換え、現在の選択位置を維持します */
//------------------------------------------------------------------------------
pub(in crate::win32) fn renamed(ui: &mut Screen, old: &Path, new: PathBuf) {
	let Some(g) = &mut ui.gallery else { return };
	let index = g.cards.paths.borrow().iter().position(|p| p == old);
	if let Some(index) = index {
		g.cards.paths.borrow_mut()[index] = new;
		g.cards.cache.borrow_mut().remove(&index);
		g.refresh();
	}
}

//------------------------------------------------------------------------------
/**
 * 削除に成功した paths だけを除き、選択画像が消えた場合は同位置か末尾を選びます。
 * 最後の画像が消えたら閉じ、再配置失敗時には古い位置で操作できないよう一覧を閉じます
 */
//------------------------------------------------------------------------------
pub(in crate::win32) fn removed(ui: &mut Screen, paths: &[PathBuf]) {
	let Some(g) = &mut ui.gallery else { return };
	let mut images = g.cards.paths.borrow_mut();
	let mut selected = g.cards.selected.get();
	let before = images.len();
	let deleted: std::collections::HashSet<_> = paths.iter().collect();
	let mut kept = 0;
	images.retain(|p| {
		if deleted.contains(p) {
			if kept < selected {
				selected -= 1;
			}
			return false;
		}
		kept += 1;
		true
	});
	drop(images);
	if kept == before {
		return;
	}
	if kept == 0 {
		ui.gallery.take();
		return;
	}
	g.cards.cache.borrow_mut().clear();
	g.cards.selected.set(selected.min(kept - 1));
	if g.cards.arrange(g.frame.handle, g.list, g.status).is_err() {
		ui.gallery.take();
		return;
	}
	g.select(selected);
}

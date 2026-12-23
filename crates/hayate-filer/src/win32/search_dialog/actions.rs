//------------------------------------------------------------------------------
/*!
 * - ファイル: actions.rs
 * - 概要: 検索で選んだ対象を保持し、主画面と同じファイル操作を行います。
 * - バージョン: 01.02.00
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
use super::{CURRENT, Dialog, LEFT, RIGHT, Screen, Search, check, keys, query, rows};
use crate::{
	search::Entry,
	shortcuts::{COPY, RECYCLE},
	win32::{
		context,
		file_job::{self, Jobs, Request},
	},
};
use std::{io, path::PathBuf, sync::Arc};
use windows_sys::Win32::{
	Foundation::HWND,
	System::DataExchange,
	UI::{Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
};

const MENU: u32 = wm::WM_APP + 1;

/// 行番号が再利用されても、開始時の項目と画面を識別できる操作対象です。
#[derive(Clone)]
pub(in crate::win32) struct Target {
	/// 検索の起点です。
	root: PathBuf,
	/// 集計時の相対パスと属性です。
	entry: Arc<Entry>,
	/// 発行した画面の識別子です。
	token: Arc<()>,
}

impl Target {
	//------------------------------------------------------------------------------
	/** 作業スレッドで集計後の差し替えを検査します。不一致時は実行しません。 */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn validate(&self) -> io::Result<()> {
		self.entry.validate(&self.root).map(|_| ())
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで発行元だけに結果を表示します。閉じた場合は無視します。 */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn notice(&self, text: &str) {
		// 要求元と同じ画面が残っている場合だけ通知する
		if let Some(d) = CURRENT
			.with_borrow(Clone::clone)
			.filter(|d| Arc::ptr_eq(&d.token, &self.token))
		{
			let message = d.rows.borrow().as_ref().map_or_else(
				|| text.to_owned(),
				|r| format!("{text}   {}", rows::summary(r, d.labels)),
			);
			let _ = rows::text(d.controls.status, &message);
		}
	}

	//------------------------------------------------------------------------------
	/** 発行元を一時的に無効にして確認します。既に閉じた場合は取消とします。 */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn confirm(
		&self,
		ask: impl FnOnce() -> io::Result<bool>,
	) -> io::Result<bool> {
		// 元の検索画面が閉じられていたら確認を中断する
		let Some(d) = CURRENT
			.with_borrow(Clone::clone)
			.filter(|d| Arc::ptr_eq(&d.token, &self.token))
		else {
			return Ok(false);
		};
		// SAFETY: UI スレッドで所有する画面を確認中だけ無効化する。
		let focus = unsafe {
			let focus = kb::GetFocus();
			kb::EnableWindow(d.window, 0);
			focus
		};
		let answer = ask();
		// 確認中に検索画面が入れ替わったら結果を適用しない
		if !CURRENT.with_borrow(|current| {
			current
				.as_ref()
				.is_some_and(|v| Arc::ptr_eq(&v.token, &self.token))
		}) {
			return Ok(false);
		}
		// SAFETY: 生存を確認した発行元とその子にだけ入力を戻す。
		unsafe {
			kb::EnableWindow(d.window, 1);
			wm::SetForegroundWindow(d.window);
			// 以前のフォーカスがまだ子なら操作位置を戻す
			if wm::IsChild(d.window, focus) != 0 {
				kb::SetFocus(focus);
			}
		}
		answer
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで一覧の選択位置と対象を同時に取得します。空欄なら何も返しません。 */
//------------------------------------------------------------------------------
fn selected(d: &Dialog, list: HWND) -> Option<(usize, Target)> {
	// 検索結果の選択を左側の行番号で解釈する
	let id = if list == d.controls.left {
		LEFT
	// 容量順の一覧には右側の対応を使う
	} else if list == d.controls.right {
		RIGHT
	} else {
		return None;
	};
	// SAFETY: 検索画面所有の仮想一覧から数値だけを得る。
	let row = unsafe {
		wm::SendMessageW(
			list,
			cc::LVM_GETNEXTITEM,
			usize::MAX,
			cc::LVNI_SELECTED as isize,
		)
	};
	let entry = rows::entry(d, id, row as i32)?;
	Some((
		row as usize,
		Target {
			root: d.root.clone(),
			entry,
			token: d.token.clone(),
		},
	))
}

//------------------------------------------------------------------------------
/** 右クリック位置の対象を固定してメインループへ通知します。失敗時は操作を実行しません。 */
//------------------------------------------------------------------------------
pub(super) fn menu(d: &Dialog, list: HWND, position: isize) -> io::Result<()> {
	let point = context::locate(list, position)?;
	// 対象を確定できた一覧を操作元として保持する
	if let Some((_, target)) = selected(d, list) {
		d.selection.set(list);
		d.menu.replace(Some((target, point)));
		// SAFETY: 発行元の画面にポインタを含まない合図だけを送る。
		check(unsafe { wm::PostMessageW(d.window, MENU, 0, 0) })?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 一覧のキーまたはメニューを解釈し、処理した場合は真を返します。競合時は先行操作を優先します。 */
//------------------------------------------------------------------------------
pub(super) fn input(
	d: &Dialog,
	msg: &wm::MSG,
	ui: &Screen,
	jobs: &mut Jobs,
	basket: &mut Option<crate::win32::basket::Dialog>,
) -> bool {
	// メニュー操作は表示時に確定した対象を使う
	let (id, target) = if msg.message == MENU && msg.hwnd == d.window {
		// 既に消費した選択要求を再度実行しない
		let Some((target, point)) = d.menu.take() else {
			return true;
		};
		match context::search_menu(d.window, point, d.labels, ui.bindings) {
			Ok(id @ (COPY | RECYCLE)) => (id, target),
			Ok(_) => return true,
			Err(_) => {
				target.notice(d.labels.context_error);
				return true;
			}
		}
	// 検索語の編集キーを一覧操作と区別する
	} else if msg.message == wm::WM_KEYDOWN
		&& [d.controls.left, d.controls.right].contains(&msg.hwnd)
	{
		let key = keys::pressed(msg.wParam);
		// 他の検索タブと同様に、選択時点の絶対パスだけを追加する。
		if crate::win32::toolbox::shortcut(key) == Some(crate::win32::toolbox::ADD)
			&& ui.bindings.command(key).is_none()
		{
			if msg.lParam & (1 << 30) == 0
				&& let Some((_, target)) = selected(d, msg.hwnd)
			{
				let path = target.root.join(&target.entry.relative);
				if crate::win32::basket::show(basket, ui, Some(vec![path])).is_err() {
					target.notice(d.labels.context_error);
				}
			}
			return true;
		}
		// 検索画面で許可したファイル操作だけを引き受ける
		let Some(mut id @ (COPY | RECYCLE | file_job::PERMANENT)) = ui
			.bindings
			.command(key)
			.or_else(|| file_job::permanent_key(key))
		else {
			return false;
		};
		// 長押しで次のファイルまで削除しない
		if msg.lParam & (1 << 30) != 0 {
			return true;
		}
		// 空の選択をファイル操作に渡さない
		let Some((_, target)) = selected(d, msg.hwnd) else {
			return true;
		};
		d.selection.set(msg.hwnd);
		// 修飾なしの Delete だけ通常のごみ箱操作に切り替える
		if id == RECYCLE && key.code == kb::VK_DELETE && !(key.ctrl || key.shift || key.alt) {
			id = file_job::DELETE_KEY;
		}
		(id, target)
	} else {
		return false;
	};
	// 実行中の操作があるときは発行元で案内する
	if jobs.busy() {
		target.notice(d.labels.context_busy);
		return true;
	}
	let request = Request {
		id,
		zip: ui.zip,
		paths: vec![target.root.join(&target.entry.relative)],
		members: vec![],
		point: Default::default(),
		// SAFETY: クリップボードを開かず更新番号だけを取得する。
		sequence: unsafe { DataExchange::GetClipboardSequenceNumber() },
	};
	// 送信失敗を検索画面へ戻す
	if !jobs.enqueue(request, Some(target.clone())) {
		target.notice(d.labels.context_error);
	}
	true
}

//------------------------------------------------------------------------------
/** 削除成功後に対象範囲だけ再集計します。古い行を無効にし、失敗時はステータスに表示します。 */
//------------------------------------------------------------------------------
pub(in crate::win32) fn removed(paths: &[PathBuf]) {
	// 検索画面が残っていなければ再集計しない
	let Some(d) = CURRENT.with_borrow(Clone::clone) else {
		return;
	};
	// 検索範囲外での削除は集計に影響させない
	if !paths
		.iter()
		.any(|p| p.starts_with(&d.root) || d.root.starts_with(p))
	{
		return;
	}
	let list = d.selection.get();
	let position = selected(&d, list).map(|(row, _)| {
		// SAFETY: 選択を取得できた同じ一覧の先頭位置を同期取得する。
		let top = unsafe { wm::SendMessageW(list, cc::LVM_GETTOPINDEX, 0, 0) };
		(list, row, top.max(0) as usize)
	});
	d.rows.take();
	d.search.take();
	let refresh = || -> io::Result<()> {
		rows::clear(&d, d.controls.right)?;
		rows::clear(&d, d.controls.left)?;
		rows::text(d.controls.largest, d.labels.search_largest)?;
		rows::text(d.controls.status, d.labels.search_scanning)?;
		d.search.replace(Some(Search::start(d.root.clone())?));
		query(&d)?;
		d.restore.set(position);
		Ok(())
	};
	// 再集計の開始失敗時は古い結果との混在を防ぐ
	if refresh().is_err() {
		d.search.take();
		let _ = rows::text(d.controls.status, d.labels.search_failed);
	}
}

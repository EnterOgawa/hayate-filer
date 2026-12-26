//------------------------------------------------------------------------------
/*!
 * - ファイル: drag_copy.rs
 * - 概要: 選択したファイルをドラッグし、一覧、タブ、ツリー上で転送します
 * - バージョン: 01.03.00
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
 *
 * 備考: UI スレッドで転送元と転送先を確定し、書き込みはファイル操作のワーカーに任せます。
 */
//------------------------------------------------------------------------------

use super::{DURING_DISPATCH, Screen, file_job::Jobs, list, status};
use std::{ffi::OsString, io, os::windows::ffi::OsStringExt, path::PathBuf, ptr::null_mut};
use windows_sys::Win32::{
	Foundation::{HWND, POINT},
	System::Ole,
	UI::{Controls as cc, Shell, WindowsAndMessaging as wm},
};

/// UI スレッドで対にして管理する OLE の初期化です
pub(super) struct Apartment(std::marker::PhantomData<*mut ()>);

impl Apartment {
	//------------------------------------------------------------------------------
	/** 主画面作成前に STA を初期化します。失敗時は終了処理を予約しません */
	//------------------------------------------------------------------------------
	pub(super) fn open() -> io::Result<Self> {
		// SAFETY: 予約引数は空で、成功時だけ同じスレッドで解放する
		if unsafe { Ole::OleInitialize(null_mut()) } < 0 {
			return Err(io::Error::other("OLE"));
		}
		Ok(Self(std::marker::PhantomData))
	}
}
impl Drop for Apartment {
	//------------------------------------------------------------------------------
	/** 主画面終了後に初期化したスレッドで参照を戻します */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 成功した初期化と一対一で呼び出す
		unsafe { Ole::OleUninitialize() };
	}
}

//------------------------------------------------------------------------------
/** UI 所有の各一覧、タブとツリーを通常ファイルの受け取り先にします */
//------------------------------------------------------------------------------
pub(super) fn register(ui: &Screen) {
	// ドロップ対象の各ウィンドウに受け入れ設定を適用する
	for handle in ui
		.panes
		.iter()
		.flat_map(|p| [p.list, p.strip])
		.chain([ui.tree])
	{
		// SAFETY: 子ウィンドウが破棄されるまで受け付ける。参照の保持はない
		unsafe { Shell::DragAcceptFiles(handle, 1) };
	}
}

//------------------------------------------------------------------------------
/** 一覧からの同期通知中に選択を固定します。取り消し時は元の選択・データを維持します */
//------------------------------------------------------------------------------
pub(super) fn begin(list: HWND, row: i32) {
	// 配送中の画面を取得できない場合はドラッグしない
	let Some(ui) = DURING_DISPATCH.take() else {
		return;
	};
	let paths = ui
		.panes
		.iter()
		.take(ui.layout.count)
		.find(|p| p.list == list)
		.and_then(|pane| {
			let index = *pane.order.get(usize::try_from(row).ok()?)?;
			let mut indices = list::selected_indices(pane);
			// 選択外からの開始ではポイントした一件だけを扱う
			if !indices.contains(&index) {
				indices = vec![index];
			}
			let folder = &pane.tabs[pane.current].path;
			Some(
				indices
					.into_iter()
					.map(|i| folder.join(&pane.entries[i].name))
					.collect::<Vec<_>>(),
			)
		});
	// OLE のネストしたメッセージループには UI の借用を持ち込まない
	DURING_DISPATCH.set(Some(ui));
	// 開始できなかった場合は元の選択を保持して通知する
	if let Some(paths) = paths
		&& super::drag_source::start(list, &paths).is_err()
		&& let Some(mut ui) = DURING_DISPATCH.take()
	{
		let text = ui.layout.language.labels().context_error;
		let _ = status::notice(&mut ui, text);
		DURING_DISPATCH.set(Some(ui));
	}
}

//------------------------------------------------------------------------------
/** クライアント座標にあるフォルダ、タブ、または一覧の現在地と、フォルダへの直接指定かを返します。無効な位置では実行しません */
//------------------------------------------------------------------------------
fn destination(ui: &Screen, handle: HWND, point: POINT) -> Option<(PathBuf, bool)> {
	// ツリー上の座標を移動先のフォルダに変換する
	if handle == ui.tree {
		return ui
			.paths
			.drop_folder(handle, point)
			.map(|folder| (folder, true));
	}
	// 表示ペインの中からポインター直下の部品を探す
	for pane in ui.panes.iter().take(ui.layout.count) {
		// タブ上ではそのタブが示すフォルダを使う
		if handle == pane.strip {
			return Some((
				pane.tabs[super::tabs::hit(pane, point)?].path.clone(),
				false,
			));
		}
		// 一覧では現在のフォルダを転送先の基準にする
		if handle == pane.list {
			let folder = &pane.tabs[pane.current].path;
			let mut hit = cc::LVHITTESTINFO {
				pt: point,
				..Default::default()
			};
			// SAFETY: 同一スレッドで表示中の一覧へ同期照会の間だけ座標を渡す
			let row =
				unsafe { wm::SendMessageW(handle, cc::LVM_HITTEST, 0, &raw mut hit as isize) };
			// フォルダ行へのドロップではその子階層を転送先とする
			if let Some(&index) = pane.order.get(row as usize)
				&& pane.entries[index].is_dir
			{
				return Some((folder.join(&pane.entries[index].name), true));
			}
			return Some((folder.clone(), false));
		}
	}
	None
}

/// WM_DROPFILES で受け取ったファイル名の所有権です
pub(super) struct Files(
	/// 受信側に解放責任が移ったハンドルを一つだけ所有します
	pub(super) Shell::HDROP,
);
impl Drop for Files {
	//------------------------------------------------------------------------------
	/** 成否に関わらず全パスを読み終えたハンドルを返します */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 受信した HDROP につき一度だけ解放する
		unsafe { Shell::DragFinish(self.0) };
	}
}
impl Files {
	//------------------------------------------------------------------------------
	/** 転送元をすべて絶対パスで取得し、読めない項目があれば全体を拒否します */
	//------------------------------------------------------------------------------
	pub(super) fn paths(&self) -> Option<Vec<PathBuf>> {
		// SAFETY: 保持中の HDROP の個数と必要な UTF-16 単位数を先に取得し、終端分も確保する
		unsafe {
			let count = Shell::DragQueryFileW(self.0, u32::MAX, null_mut(), 0);
			let mut paths = Vec::new();
			// シェルが示した全項目を元の順番で取得する
			for i in 0..count {
				let len = Shell::DragQueryFileW(self.0, i, null_mut(), 0);
				// 空のパスと文字数上限を超えるパスを拒否する
				if len == 0 || len > 32767 {
					return None;
				}
				let mut path = vec![0u16; len as usize + 1];
				// 照会と取得で長さが変われば対象一式を破棄する
				if Shell::DragQueryFileW(self.0, i, path.as_mut_ptr(), len + 1) != len {
					return None;
				}
				let path = PathBuf::from(OsString::from_wide(&path[..len as usize]));
				// 相対パスとドライブ全体のコピーを防ぐ
				if !path.is_absolute() || path.file_name().is_none() {
					return None;
				}
				paths.push(path);
			}
			(!paths.is_empty()).then_some(paths)
		}
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで WM_DROPFILES を一度消費し、ノート添付と一覧転送を振り分けます。終了中は書き込みません */
//------------------------------------------------------------------------------
pub(super) fn receive(
	ui: &mut Screen,
	jobs: &mut Jobs,
	msg: &wm::MSG,
	closing: bool,
) -> io::Result<()> {
	let files = Files(msg.wParam as _);
	let mut point = POINT::default();
	// SAFETY: WM_DROPFILES の受信先に相対的な座標を書き込む領域を渡す
	if closing || unsafe { Shell::DragQueryPoint(files.0, &mut point) } == 0 {
		return Ok(());
	}
	if super::editor::drop_notes(ui, msg.hwnd, point.y, &files) {
		return Ok(());
	}
	// 一覧外へのドロップは処理しない
	let Some((folder, direct)) = destination(ui, msg.hwnd, point) else {
		return Ok(());
	};
	let t = ui.layout.language.labels();
	// 転送先を変更する他のジョブとの競合を防ぐ
	if jobs.busy() || super::rename::busy(ui) {
		return status::notice(ui, t.context_busy);
	}
	// 一部だけの取得でコピーを始めない
	let Some(paths) = files.paths() else {
		return status::notice(ui, t.context_error);
	};
	// コピー元と転送先の組み合わせを投入前に検証する
	if paths
		.iter()
		.any(|p| p == &folder || p.parent() == Some(folder.as_path()))
	{
		return Ok(());
	}
	jobs.drop_files(ui, paths, folder, direct)
}

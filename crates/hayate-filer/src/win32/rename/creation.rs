//------------------------------------------------------------------------------
/*!
 * - ファイル: creation.rs
 * - 概要: 一覧の空欄で新しいフォルダーと文書を作成します
 * - バージョン: 01.03.00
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

use super::super::{Key, Screen, context, list, reconcile, status};
use std::{
	io,
	path::{Path, PathBuf},
	sync::mpsc::{self, Receiver, TryRecvError},
};
use windows_sys::Win32::UI::{Controls as cc, Input::KeyboardAndMouse as kb};

/// 書き込み完了と一覧への反映を区別し、タブ移動後も結果を回収します
pub(super) enum Pending {
	/// 操作時の世代、作成先、完了通知です
	Writing(Key, PathBuf, Receiver<io::Result<String>>),
	/// 作成後の再列挙の世代と実際に作成した名前です
	Listing(Key, String),
}

impl Pending {
	//------------------------------------------------------------------------------
	/** 終了時に作成結果の回収が必要な場合だけ真です */
	//------------------------------------------------------------------------------
	pub(super) fn writing(&self) -> bool {
		matches!(self, Self::Writing(..))
	}
}

//------------------------------------------------------------------------------
/** 作業スレッドで folder 直下に未使用の名前で作成します。競合時だけ連番で再試行し、既存項目は変更しません */
//------------------------------------------------------------------------------
fn make(folder: &Path, stem: &str, directory: bool) -> io::Result<String> {
	// 言語ファイルから受け取った名前をパスとして解釈させない
	if !super::valid_name(stem.as_ref()) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	// 候補名を順に試し、作成成功または同名以外の失敗で打ち切る
	for number in 1..=u32::MAX {
		// 最初の候補には番号を付けず、重複時だけ連番で区別する
		let mut name = if number == 1 {
			stem.to_owned()
		} else {
			format!("{stem} ({number})")
		};
		// 新規文書にだけテキストの拡張子を補う
		if !directory {
			name.push_str(".txt");
		}
		let path = folder.join(&name);
		let _claim = crate::win32::file_job::reservation::Reservation::change([path.as_path()])?;
		// フォルダと文書のどちらも既存項目を上書きしない方法で作成する
		let result = if directory {
			std::fs::create_dir(path)
		} else {
			std::fs::File::create_new(path).map(drop)
		};
		match result {
			Ok(()) => return Ok(name),
			Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
			Err(e) => return Err(e),
		}
	}
	Err(io::ErrorKind::AlreadyExists.into())
}

//------------------------------------------------------------------------------
/** UI スレッドで現在地と初期名を固定し、作成を一件だけ受け付けます。失敗時は状態欄へ通知します */
//------------------------------------------------------------------------------
pub(super) fn start(ui: &mut Screen, directory: bool) -> io::Result<()> {
	let t = ui.layout.language.labels();
	// 前の改名や作成処理の完了通知を新しい要求で失わないようにする
	if ui.rename.history.running()
		|| ui.rename.job.is_some()
		|| ui.rename.creation.as_ref().is_some_and(Pending::writing)
	{
		return status::notice(ui, t.context_busy);
	}
	let pane = &ui.panes[ui.active];
	let folder = pane.tabs[pane.current].path.clone();
	let destination = folder.clone();
	// 選択した種類の初期名を現在の表示言語から確定する
	let stem = if directory {
		t.folder_stem
	} else {
		t.text_stem
	};
	let (tx, rx) = mpsc::sync_channel(1);
	// 作成用スレッドを起動できなければ待機状態に移らず失敗を伝える
	if let Err(error) = std::thread::Builder::new().spawn(move || {
		let _ = tx.send(make(&destination, stem, directory));
	}) {
		return status::notice(ui, &format!("{} ({error})", t.context_error));
	}
	ui.rename.creation = Some(Pending::Writing(pane.key, folder, rx));
	status::notice(ui, t.context_busy)
}

//------------------------------------------------------------------------------
/** 作成成功を記録して作成先を再照合し、操作元の一覧が有効な場合だけ名前編集を始めます。失敗や移動後は編集しません */
//------------------------------------------------------------------------------
pub(super) fn poll(ui: &mut Screen) -> io::Result<()> {
	// 作成や列挙の結果待ちがなければ選択状態を維持する
	let Some(state) = ui.rename.creation.take() else {
		return Ok(());
	};
	let pane = &ui.panes[ui.active];
	// SAFETY: UI スレッドでフォーカスの同一性だけを照合する
	let focused = unsafe { kb::GetFocus() } == pane.list;
	match state {
		Pending::Writing(key, folder, rx) => {
			let result = match rx.try_recv() {
				Err(TryRecvError::Empty) => {
					ui.rename.creation = Some(Pending::Writing(key, folder, rx));
					return Ok(());
				}
				Err(TryRecvError::Disconnected) => Err(io::ErrorKind::BrokenPipe.into()),
				Ok(result) => result,
			};
			let name = match result {
				Ok(name) => name,
				Err(error) => {
					return status::notice(
						ui,
						&format!("{} ({error})", ui.layout.language.labels().context_error),
					);
				}
			};
			ui.rename.history.note(
				crate::win32::operation_history::NotedOperation::Create,
				&folder.join(&name),
				1,
			);
			let edit = focused
				&& pane.key == key
				&& pane.tabs[pane.current].path == folder
				&& list::selected_entry(pane).is_none();
			status::clear_notice(ui);
			reconcile(ui, Some(&folder), None)?;
			// 操作元と現在の表示が一致するときだけ再列挙後の編集を予約する
			if edit {
				ui.rename.creation = Some(Pending::Listing(ui.panes[ui.active].key, name));
			} else {
				status::sync(ui, true)?;
			}
		}
		Pending::Listing(key, name)
			if focused && pane.key == key && list::selected_entry(pane).is_none() =>
		{
			// 更新前の行を編集しないよう再列挙が終わるまで要求を保持する
			if pane.pending || pane.request.is_some() {
				ui.rename.creation = Some(Pending::Listing(key, name));
			// 作成時の名前と一致する行を見つけた場合だけ選択して改名を始める
			} else if let Some(row) = pane
				.order
				.iter()
				.position(|&i| pane.entries[i].name == name.as_str())
			{
				context::select(pane.list, usize::MAX, 0)?;
				context::select(pane.list, row, cc::LVIS_SELECTED | cc::LVIS_FOCUSED)?;
				super::start(ui)?;
			}
		}
		Pending::Listing(..) => {}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: favorite_menu.rs
 * - 概要: お気に入りのメニューと保存処理を管理します。
 * - バージョン: 01.02.00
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
use super::{Screen, address, favorite_dialog, frame, status, wide};
use crate::{
	favorites::Favorites,
	language::Labels,
	shortcuts::{Bindings, Key},
};
use std::{
	io,
	sync::mpsc::{self, Receiver, TryRecvError},
};
use windows_sys::Win32::{
	Foundation::RECT,
	UI::{Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
};

/// 主メニューと一覧の背景メニューで共用する現在地の登録操作です。
pub(super) const ADD: usize = 19_000;
const MANAGE: usize = 19_001;
const POPUP: usize = 19_002;
const FIRST: usize = 20_000;

/// 表示中の階層と保存中の候補を分離し、失敗時には表示を維持します。
#[derive(Default)]
pub(super) struct State {
	/// 読取失敗時は None として変更できないようにします。
	pub(super) items: Option<Favorites>,
	/// 同時に一つだけ実行する保存結果の受信端です。
	pending: Option<Receiver<io::Result<Favorites>>>,
}

impl State {
	//------------------------------------------------------------------------------
	/** UI スレッドで終了前に回収する保存結果が残っているかを返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn busy(&self) -> bool {
		self.pending.is_some()
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで明示した割当がない場合だけ、登録・管理と先頭九件のキーを解決します。 */
//------------------------------------------------------------------------------
pub(super) fn shortcut(items: Option<&Favorites>, key: Key) -> Option<usize> {
	// 予約した修飾キーの組み合わせだけを受け付ける
	if !key.ctrl || key.alt {
		return None;
	}
	match (key.code, key.shift) {
		(kb::VK_D, false) => Some(ADD),
		(kb::VK_B, true) => Some(MANAGE),
		(kb::VK_B, false) => Some(POPUP),
		(kb::VK_1..=kb::VK_9, false) => {
			let data = items?;
			(0..data.len())
				.filter(|&i| data.path(i).is_some())
				.nth(usize::from(key.code - kb::VK_1))
				.map(|i| FIRST + i)
		}
		_ => None,
	}
}

//------------------------------------------------------------------------------
/** 親に新しいサブメニューの所有権を渡し、失敗時は未接続のものだけを破棄します。 */
//------------------------------------------------------------------------------
fn group(parent: wm::HMENU, name: &str) -> io::Result<wm::HMENU> {
	// SAFETY: UI スレッドの有効な親に同期追加し、文字は呼び出し中だけ貸す。
	unsafe {
		let child = wm::CreatePopupMenu();
		frame::check(i32::from(!child.is_null()))?;
		// 親への登録失敗時に所有権が残るメニューを回収する
		if let Err(e) = frame::check(wm::AppendMenuW(
			parent,
			wm::MF_POPUP,
			child as usize,
			wide(name).as_ptr(),
		)) {
			wm::DestroyMenu(child);
			return Err(e);
		}
		Ok(child)
	}
}

//------------------------------------------------------------------------------
/** 既存の割当を優先し、利用できるキーだけを項目名に添えて同期追加します。 */
//------------------------------------------------------------------------------
fn item(
	parent: wm::HMENU,
	id: usize,
	name: &str,
	bindings: Bindings,
	code: Option<u16>,
) -> io::Result<()> {
	let mut caption = name.to_owned();
	// 番号を割り当てられる項目にだけキーを用意する
	if let Some(code) = code {
		let key = Key {
			code,
			ctrl: true,
			alt: false,
			shift: id == MANAGE,
		};
		// 既存のショートカットと重複する表記を避ける
		if bindings.command(key).is_none() {
			caption.push('\t');
			caption.push_str(&key.label());
		}
	}
	// SAFETY: メニューは親が保持し、文字列は同期処理内でコピーされる。
	frame::check(unsafe { wm::AppendMenuW(parent, 0, id, wide(&caption).as_ptr()) })
}

//------------------------------------------------------------------------------
/** 主メニュー末尾に管理操作と登録済みの階層を追加します。読取失敗時も管理操作から理由を案内します。 */
//------------------------------------------------------------------------------
pub(super) fn append(
	bar: wm::HMENU,
	t: &Labels,
	bindings: Bindings,
	items: Option<&Favorites>,
) -> io::Result<()> {
	let root = group(bar, t.menu_favorites)?;
	item(root, ADD, t.favorite_add_menu, bindings, Some(kb::VK_D))?;
	item(
		root,
		MANAGE,
		t.favorite_manage_menu,
		bindings,
		Some(kb::VK_B),
	)?;
	// 登録がなければ固定のメニューだけを残す
	let Some(data) = items.filter(|x| x.len() > 0) else {
		return Ok(());
	};
	// SAFETY: 区切り線は文字列を参照しない。
	frame::check(unsafe { wm::AppendMenuW(root, wm::MF_SEPARATOR, 0, std::ptr::null()) })?;
	let mut stack = vec![root];
	let mut number = kb::VK_1;
	// 登録順に階層を戻しながら親メニューを組み立てる
	for i in 0..data.len() {
		stack.truncate(data.depth(i) + 1);
		let parent = stack.last().copied().ok_or(io::ErrorKind::InvalidData)?;
		let name = data.name(i).replace('&', "&&");
		// パスを持たない行から配下のメニューを開始する
		if data.path(i).is_none() {
			stack.push(group(parent, &name)?);
		} else {
			item(
				parent,
				FIRST + i,
				&name,
				bindings,
				(number <= kb::VK_9).then_some(number),
			)?;
			number += 1;
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** Ctrl+B では主メニューと同じ階層を操作中の一覧左上に開きます。取消時は通知しません。 */
//------------------------------------------------------------------------------
fn popup(ui: &Screen) -> io::Result<()> {
	let owner = ui.frame.handle;
	let mut rect = RECT::default();
	// SAFETY: 追跡中も主画面が所有するお気に入りメニューを借り、確定時だけ通常の WM_COMMAND を送る。
	unsafe {
		let bar = wm::GetMenu(owner);
		// 他のメニューが増えても固定の管理コマンドから階層を特定する。
		let menu = (0..wm::GetMenuItemCount(bar))
			.map(|index| wm::GetSubMenu(bar, index))
			.find(|&menu| {
				!menu.is_null()
					&& wm::GetMenuState(menu, MANAGE as u32, wm::MF_BYCOMMAND) != u32::MAX
			})
			.ok_or(io::ErrorKind::NotFound)?;
		frame::check(wm::GetWindowRect(ui.panes[ui.active].list, &mut rect))?;
		wm::TrackPopupMenu(
			menu,
			wm::TPM_LEFTALIGN,
			rect.left,
			rect.top,
			0,
			owner,
			std::ptr::null(),
		);
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** UI スレッドで確定した変更をワーカーに渡します。取消や保存失敗では既存メニューを維持します。 */
//------------------------------------------------------------------------------
pub(super) fn command(ui: &mut Screen, id: usize) -> io::Result<bool> {
	let t = ui.layout.language.labels();
	match id {
		POPUP => popup(ui)?,
		ADD | MANAGE => {
			// 一覧の保存中に別の編集結果を重ねない
			if ui.favorites.busy() {
				status::notice(ui, t.favorite_busy)?;
				return Ok(true);
			}
			// 読めなかった登録内容を空の設定で上書きしない
			let Some(old) = ui.favorites.items.as_ref() else {
				status::notice(ui, t.favorite_error)?;
				return Ok(true);
			};
			let pane = &ui.panes[ui.active];
			let path = &pane.tabs[pane.current].path;
			let mut next = old.clone();
			match favorite_dialog::show(ui, &mut next, path, id == ADD) {
				Ok(true) if next != *old => {
					let previous = old.clone();
					let (tx, rx) = mpsc::sync_channel(1);
					// 保存ワーカーの起動失敗時は元の一覧を維持する
					if std::thread::Builder::new()
						.name("favorites".into())
						.spawn(move || {
							let result = next.save(&previous).map(|()| next);
							let _ = tx.send(result);
						})
						.is_ok()
					{
						ui.favorites.pending = Some(rx);
					} else {
						status::notice(ui, t.favorite_save_error)?;
					}
				}
				Err(_) => status::notice(ui, t.favorite_save_error)?,
				_ => {}
			}
		}
		FIRST..=20_999 => {
			let i = id - FIRST;
			// 現行の登録に対応する項目だけを開く
			if let Some(data) = &ui.favorites.items
				&& i < data.len()
				&& let Some(path) = data.path(i)
			{
				address::favorite(ui, path.to_owned())?;
			}
		}
		_ => return Ok(false),
	}
	Ok(true)
}

//------------------------------------------------------------------------------
/** 保存完了を非同期に回収し、成功時にだけ表示中の言語と配色でメニューを再構築します。 */
//------------------------------------------------------------------------------
pub(super) fn poll(ui: &mut Screen) -> io::Result<()> {
	// 未処理の保存要求があるときだけ結果を調べる
	let Some(rx) = &ui.favorites.pending else {
		return Ok(());
	};
	let result = rx.try_recv();
	// 結果待ちでは送受信の状態を残す
	if matches!(result, Err(TryRecvError::Empty)) {
		return Ok(());
	}
	ui.favorites.pending = None;
	// 保存が確定してからメニューの参照先を置き換える
	if let Ok(Ok(saved)) = result {
		ui.favorites.items = Some(saved);
		frame::menu(
			ui.frame.handle,
			ui.layout.language,
			ui.bindings,
			ui.favorites.items.as_ref(),
		)
	} else {
		status::notice(ui, ui.layout.language.labels().favorite_save_error)
	}
}
//------------------------------------------------------------------------------
/** 終了待ち中に新しい画面や移動を開始しないため、担当する通知番号を判定します。 */
//------------------------------------------------------------------------------
pub(super) fn handles(id: usize) -> bool {
	matches!(id, ADD | MANAGE | POPUP | FIRST..=20_999)
}

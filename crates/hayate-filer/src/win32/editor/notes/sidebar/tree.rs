//------------------------------------------------------------------------------
/*!
 * - ファイル: tree.rs
 * - 概要: ノートの項目を作成、改名、確認後にごみ箱へ移動
 * - バージョン: 01.05.00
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
use crate::win32::{rename::valid_name, workset_dialog};
use std::{fs, os::windows::ffi::OsStrExt};
use windows_sys::Win32::{
	Foundation::POINT, Graphics::Gdi::ClientToScreen, Storage::FileSystem::MoveFileW,
};
const RENAME: usize = 9250;
const DELETE: usize = 9251;
const MOVE: usize = 9252;
const PASTE: usize = 9253;
mod drag;
pub(in crate::win32::editor) mod one;
const ONENOTE: usize = 9254;
const SECTION: usize = 9256;
/// 新規ページの取得元です
enum Source {
	/// クリップボードの内容です
	Paste(super::super::picture::Clip),
	/// 読み取り済みの OneNote ページです
	One(one::Page),
	/// 取得済みのセクションです
	Section(one::Section),
}
pub(super) use drag::{Drag, cancel_drag};

/// ダイアログで確定した対象を保存完了まで保持します
pub(super) struct Change {
	/// ドロップ先です
	destination: Option<PathBuf>,
	/// 基準項目とその後ろに入れるかどうかです
	anchor: Option<(PathBuf, bool)>,
	/// 新規ページの貼り付け内容です
	clip: Option<Source>,
	/// 操作番号です
	action: usize,
	/// 作成先の親または変更元です
	path: PathBuf,
	/// 対象がフォルダの場合だけ真です
	dir: bool,
	/// 作成・改名後の表示名です
	name: String,
}

/// 成功した変更と現在の本文の対応です
pub(super) struct Updated {
	/// 変更済み一覧です
	book: Book,
	/// ツリーで選択する項目です
	select: PathBuf,
	/// 表示中のページが移動・削除されたときに開くページです
	open: Option<PathBuf>,
	/// 項目変更後に順序の保存だけが失敗した場合の説明です
	warning: Option<String>,
}

//------------------------------------------------------------------------------
/** 同期先内で既存の項目を置換せず移動します。失敗時は元の項目を維持します */
//------------------------------------------------------------------------------
fn move_item(from: &Path, to: &Path) -> io::Result<()> {
	let encode = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
	// SAFETY: 呼び出し中有効な終端付きのパスを渡し、置換を許可しない
	if unsafe { MoveFileW(encode(from).as_ptr(), encode(to).as_ptr()) } == 0 {
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** ワーカーで現在の一覧と対象を再確認します。最後のページとルートを守り、移動後は再読込に依存せず結果を返します */
//------------------------------------------------------------------------------
fn apply(profile: Profile, current: PathBuf, change: Change) -> io::Result<Updated> {
	let manual = change.anchor.is_some() || matches!(&change.clip, Some(Source::Section(_)));
	let same = change.anchor.is_some() && change.destination.as_deref() == change.path.parent();
	let mut updated = modify(profile, current, change)?;
	if let Err(err) = book::save_order(&updated.book, manual) {
		if same {
			return Err(err);
		}
		updated.warning = Some(format!("変更済み。並び順を保存できません。{err}"));
	}
	Ok(updated)
}

//------------------------------------------------------------------------------
/** ワーカーで基準項目の親を再確認し、異なるフォルダへ移す場合だけファイルも移動します */
//------------------------------------------------------------------------------
fn modify(profile: Profile, current: PathBuf, change: Change) -> io::Result<Updated> {
	let Change {
		anchor,
		destination,
		clip,
		action,
		path,
		dir,
		name,
	} = change;
	let root = &profile.root;
	let mut book = book::scan(profile.clone(), None)?;
	let create = matches!(action, PAGE | FOLDER | PASTE);
	if !(create && path == *root) && !book.rows.iter().any(|(p, d)| *p == path && *d == dir) {
		return Err(io::Error::other(
			"対象が変更されています。一覧を更新してください。",
		));
	}
	if !path.canonicalize()?.starts_with(root.canonicalize()?) {
		return Err(io::Error::other("ノート外は操作できません。"));
	}
	if let Some(clip) = clip {
		let select = match clip {
			Source::Paste(clip) => clip.page(root, &path)?,
			Source::One(page) => page.save(root, &path)?,
			Source::Section(section) => return section.save(book, &path),
		};
		book.rows.push((select.clone(), false));
		book.page = select.clone();
		return Ok(Updated {
			book,
			select,
			warning: None,
			open: None,
		});
	}
	let leaf = if dir && action != PAGE {
		name.clone()
	} else {
		format!("{name}.txt")
	};
	if matches!(action, RENAME | PAGE | FOLDER)
		&& (!valid_name(leaf.as_ref()) || book::reserved(&leaf))
	{
		return Err(io::Error::other("使用できない名前です。"));
	}
	if create {
		let select = path.join(leaf);
		let book = book::scan(profile, Some((path, name, action == FOLDER)))?;
		return Ok(Updated {
			book,
			select,
			warning: None,
			open: None,
		});
	}
	let affected = current.starts_with(&path);
	if action == DELETE {
		book.rows.retain(|(p, _)| !p.starts_with(&path));
		let next = book
			.rows
			.iter()
			.find(|(_, d)| !*d)
			.ok_or_else(|| io::Error::other("最後のページです。別のページを作成してください。"))?
			.0
			.clone();
		let trash = root.join(book::TRASH);
		if let Err(err) = fs::create_dir(&trash)
			&& err.kind() != io::ErrorKind::AlreadyExists
		{
			return Err(err);
		}
		if !fs::symlink_metadata(&trash)?.file_type().is_dir()
			|| trash.canonicalize()?.parent() != Some(root.canonicalize()?.as_path())
		{
			return Err(io::Error::other("ごみ箱の場所を確認してください。"));
		}
		let stamp = std::time::SystemTime::now()
			.duration_since(std::time::UNIX_EPOCH)
			.unwrap_or_default()
			.as_nanos();
		let slot = trash.join(stamp.to_string());
		fs::create_dir(&slot)?;
		if let Err(err) = move_item(&path, &slot.join(path.file_name().unwrap_or_default())) {
			let _ = fs::remove_dir(slot);
			return Err(err);
		}
		let select = if affected { next.clone() } else { current };
		book.page = select.clone();
		return Ok(Updated {
			book,
			select,
			warning: None,
			open: affected.then_some(next),
		});
	}
	let select = if let Some(parent) = destination {
		if parent.starts_with(&path)
			|| (parent != *root && !book.rows.iter().any(|(p, d)| *d && *p == parent))
			|| !parent.canonicalize()?.starts_with(root.canonicalize()?)
			|| parent.canonicalize()?.starts_with(path.canonicalize()?)
		{
			return Err(io::Error::other("このフォルダには移動できません。"));
		}
		parent.join(path.file_name().ok_or(io::ErrorKind::InvalidInput)?)
	} else {
		path.with_file_name(leaf)
	};
	if let Some((target, after)) = anchor {
		if target == path
			|| target.parent() != select.parent()
			|| !book.rows.iter().any(|(p, _)| *p == target)
		{
			return Err(io::Error::other("挿入先が変更されました。"));
		}
		let i = book
			.rows
			.iter()
			.position(|(p, _)| *p == path)
			.ok_or(io::ErrorKind::NotFound)?;
		let row = book.rows.remove(i);
		let j = book
			.rows
			.iter()
			.position(|(p, _)| *p == target)
			.ok_or(io::ErrorKind::NotFound)?;
		book.rows.insert(j + usize::from(after), row);
	} else if action == MOVE
		&& let Some(i) = book.rows.iter().position(|(p, _)| *p == path)
	{
		let row = book.rows.remove(i);
		book.rows.push(row);
	}
	if path != select {
		move_item(&path, &select)?;
	}
	for (p, _) in &mut book.rows {
		if let Ok(suffix) = p.strip_prefix(&path) {
			*p = if suffix.as_os_str().is_empty() {
				select.clone()
			} else {
				select.join(suffix)
			};
		}
	}
	book.rows
		.sort_by_cached_key(|(p, _)| p.components().count());
	let open = current.strip_prefix(&path).ok().map(|suffix| {
		if dir {
			select.join(suffix)
		} else {
			select.clone()
		}
	});
	book.page = open.clone().unwrap_or(current);
	Ok(Updated {
		book,
		select,
		open,
		warning: None,
	})
}

//------------------------------------------------------------------------------
/** ツリーの右クリック位置に簡易メニューを表示します。ルートでは作成だけを許可し、取消はゼロを返します */
//------------------------------------------------------------------------------
fn menu(tree: HWND, owner: HWND, pt: POINT, root: bool) -> usize {
	// SAFETY: 作成したメニューは同期選択の直後に一度だけ破棄し、文字列は追加時に複製される
	unsafe {
		let h = wm::CreatePopupMenu();
		if h.is_null() {
			return 0;
		}
		wm::AppendMenuW(h, 0, PAGE, w!("新しいページ(&P)"));
		wm::AppendMenuW(h, 0, FOLDER, w!("新しいフォルダ(&N)\tCtrl+Shift+N"));
		wm::AppendMenuW(h, 0, PASTE, w!("ページを貼り付け(&V)\tCtrl+V"));
		wm::AppendMenuW(h, 0, ONENOTE, w!("OneNote の表示ページを取り込む(&O)"));
		wm::AppendMenuW(h, 0, SECTION, w!("OneNote の表示セクションを取り込む(&S)"));
		wm::AppendMenuW(h, 0, REFRESH, w!("更新(&U)\tF5"));
		if !root {
			wm::AppendMenuW(h, wm::MF_SEPARATOR, 0, std::ptr::null());
			wm::AppendMenuW(h, 0, RENAME, w!("名前の変更(&R)\tF2"));
			wm::AppendMenuW(h, 0, DELETE, w!("削除(&D)…\tDel"));
		}
		let mut point = pt;
		ClientToScreen(tree, &mut point);
		let id = wm::TrackPopupMenu(
			h,
			wm::TPM_RETURNCMD | wm::TPM_RIGHTBUTTON,
			point.x,
			point.y,
			0,
			owner,
			std::ptr::null(),
		);
		wm::DestroyMenu(h);
		id as usize
	}
}

//------------------------------------------------------------------------------
/** ui 内の index のツリーに届いた msg を処理し、取消時はファイル操作を登録しません */
//------------------------------------------------------------------------------
pub(in crate::win32::editor) fn input(ui: &mut Screen, index: usize, msg: &wm::MSG) -> bool {
	if let Some(s) = ui.editors[index].win.notes.as_mut()
		&& drag::handle(s, msg)
	{
		return true;
	}
	let e = &ui.editors[index];
	let Some(s) = &e.win.notes else {
		return false;
	};
	if msg.hwnd != s.tree {
		return false;
	}
	if msg.message == wm::WM_RBUTTONDOWN {
		return true;
	}
	let mouse = msg.message == wm::WM_RBUTTONUP;
	if !mouse && !matches!(msg.message, wm::WM_KEYDOWN | wm::WM_PASTE) {
		return false;
	}
	let mut action = match msg.wParam {
		_ if mouse => 0,
		_ if msg.message == wm::WM_PASTE => PASTE,
		116 => REFRESH,
		// SAFETY: ツリーへの入力時に修飾キーだけを読み取る
		86 if unsafe { kb::GetKeyState(kb::VK_CONTROL as i32) < 0 } => PASTE,
		// SAFETY: ツリーへの入力時に修飾キーだけを読み取る
		78 if unsafe {
			kb::GetKeyState(kb::VK_CONTROL as i32) < 0 && kb::GetKeyState(kb::VK_SHIFT as i32) >= 0
		} =>
		{
			PAGE
		}
		113 => RENAME,
		46 => DELETE,
		// SAFETY: ツリー入力を受け取った UI スレッドで修飾キーだけを照会する
		78 if unsafe {
			kb::GetKeyState(kb::VK_CONTROL as i32) < 0 && kb::GetKeyState(kb::VK_SHIFT as i32) < 0
		} =>
		{
			FOLDER
		}
		_ => return false,
	};
	if s.busy() || s.job.is_some() {
		return true;
	}
	if s.filtered {
		set(s.info, "「戻る」でツリーに戻ってから操作してください。");
		return true;
	}
	let owner = e.win.frame.handle;
	let (path, dir) = if mouse {
		let mut hit = cc::TVHITTESTINFO {
			pt: POINT {
				x: msg.lParam as i16 as i32,
				y: (msg.lParam >> 16) as i16 as i32,
			},
			..Default::default()
		};
		// SAFETY: 座標を渡し、同期照会中だけ項目の書き込みを許可する
		unsafe {
			wm::SendMessageW(s.tree, cc::TVM_HITTEST, 0, &raw mut hit as isize);
		}
		let item = s
			.items
			.get(&hit.hItem)
			.filter(|_| hit.flags & cc::TVHT_ONITEM != 0);
		action = menu(s.tree, owner, hit.pt, item.is_none());
		item.map(|i| s.book.rows[*i].clone())
			.unwrap_or((s.book.profile.root.clone(), true))
	} else {
		let (p, d) = s.selection();
		(p.to_owned(), d)
	};
	let create = matches!(action, PAGE | FOLDER | PASTE);
	if matches!(action, ONENOTE | SECTION) {
		let parent = if dir {
			path
		} else {
			path.parent().unwrap_or(&s.book.profile.root).to_owned()
		};
		if let Some(s) = ui.editors[index].win.notes.as_mut() {
			one::start(s, parent, 0, (action == SECTION).then_some((0, 0)))
		}
		return true;
	}
	if action == REFRESH {
		if let Some(s) = ui.editors[index].win.notes.as_mut()
			&& let Err(err) = s.refresh()
		{
			set(s.info, &err.to_string());
		}
		return true;
	}
	if action == 0 || !create && path == s.book.profile.root {
		return true;
	}
	let original = if dir {
		path.file_name()
	} else {
		path.file_stem()
	}
	.unwrap_or_default()
	.to_string_lossy();
	let mut clip = None;
	let answer = if action == PASTE {
		super::super::picture::Clip::read(owner).map(|data| {
			clip = Some(Source::Paste(data));
			Some(String::new())
		})
	} else if action == DELETE {
		let message = format!(
			"「{}」{}をノートのごみ箱に移動しますか？\n同期先の他の端末にも反映されます。",
			path.strip_prefix(&s.book.profile.root)
				.unwrap_or(&path)
				.display(),
			if dir {
				"とその中のすべての項目"
			} else {
				""
			}
		);
		workset_dialog::question_for(ui, owner, "Hayate Notes — 削除", &message)
			.map(|yes| yes.then(String::new))
	} else {
		let (caption, name) = match action {
			PAGE => ("新しいページ", ""),
			FOLDER => ("新しいフォルダ", ""),
			_ => ("名前の変更", original.as_ref()),
		};
		workset_dialog::item_name(ui, owner, caption, name, name.encode_utf16().count())
	};
	let name = match answer {
		Ok(Some(value)) => value,
		Ok(None) => return true,
		Err(err) => {
			set(s.info, &err.to_string());
			return true;
		}
	};
	let path = if create && !dir {
		path.parent().unwrap_or(&s.book.profile.root).to_owned()
	} else {
		path
	};
	let Some(s) = ui.editors[index].win.notes.as_mut() else {
		return true;
	};
	s.waiting = None;
	s.change = Some(Change {
		destination: None,
		anchor: None,
		clip,
		action,
		path,
		dir: create || dir,
		name,
	});
	set(s.info, "変更を準備しています…");
	true
}

//------------------------------------------------------------------------------
/** e の保存終了を待って一度だけ変更します。保存失敗時は取消し、変更中だけ本文への入力を止めます */
//------------------------------------------------------------------------------
pub(super) fn poll(e: &mut Editor) -> bool {
	let Some(s) = e.win.notes.as_mut() else {
		return false;
	};
	if s.moving.is_some() && e.pending != 0 {
		return true;
	}
	if let Some(result) = take(&mut s.moving) {
		// SAFETY: ワーカーへ渡す前に無効にした同じ所有画面を戻す
		unsafe {
			kb::EnableWindow(e.win.frame.handle, 1);
		}
		match result {
			Err(err) => set(s.info, &err.to_string()),
			Ok(updated) => {
				s.book = updated.book;
				if let Err(err) = s.display() {
					set(s.info, &err.to_string());
				} else {
					s.select(&updated.select);
					if let Some(w) = updated.warning {
						set(s.info, &w);
					}
				}
				focus(s.tree, false);
			}
		}
		return true;
	}
	if s.moving.is_some() {
		return true;
	}
	if s.change.is_none() {
		return false;
	}
	if e.pending != 0 {
		return true;
	}
	if e.view.pages.iter().any(|p| p.dirty) {
		if s.attempted {
			s.change = None;
			set(s.info, "保存できないため操作を取り消しました。");
		} else {
			s.attempted = true;
			e.send(Action::Save);
		}
		return true;
	}
	s.attempted = false;
	let Some(change) = s.change.take() else {
		return true;
	};
	let Some(page) = e.view.pages.first() else {
		set(s.info, "本文を読み込めません。");
		return true;
	};
	let current = page.path.clone();
	let profile = s.book.profile.clone();
	if matches!(change.action, RENAME | DELETE | MOVE)
		&& current.starts_with(&change.path)
		&& change.destination.as_deref() != change.path.parent()
	{
		let (tx, rx) = std::sync::mpsc::sync_channel(1);
		s.moving = Some(rx);
		// SAFETY: ワーカーの再読込が終わるまで同じ編集画面の入力を止める
		unsafe {
			kb::EnableWindow(e.win.frame.handle, 0);
		}
		e.send(Action::MoveNote(
			current.clone(),
			Box::new(move || {
				let result = apply(profile, current, change);
				let open = result.as_ref().ok().and_then(|r| r.open.clone());
				let _ = tx.send(result);
				open
			}),
		));
		return true;
	}
	match book::start(move || apply(profile, current, change)) {
		Ok(job) => {
			s.moving = Some(job);
			// SAFETY: パス変更中の追加入力を止め、結果の受信時に必ず戻す
			unsafe {
				kb::EnableWindow(e.win.frame.handle, 0);
			}
		}
		Err(err) => set(s.info, &err.to_string()),
	}
	true
}

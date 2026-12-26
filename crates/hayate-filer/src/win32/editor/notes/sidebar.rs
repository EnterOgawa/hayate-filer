//------------------------------------------------------------------------------
/*!
 * - ファイル: sidebar.rs
 * - 概要: 既存の本文編集画面にノートのページツリーを配置
 * - バージョン: 01.09.00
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

mod search;
pub(in crate::win32::editor) mod tree;
use super::{
	super::{Action, Editor, dispatch, open_index},
	*,
};
use std::{collections::HashMap, path::Path, time::Instant};
use windows_sys::Win32::UI::Controls as cc;
pub(in crate::win32) const TREE: usize = 9240;
const PAGE: usize = 9242;
const FOLDER: usize = 9243;
const REFRESH: usize = 9244;
const QUERY: usize = 9245;
const FIND: usize = 9246;
const RESET: usize = 9247;

/// エディターと同じスレッドで操作するページ一覧です
pub(in crate::win32::editor) struct Sidebar {
	/// ノートと利用者の識別欄です
	label: HWND,
	/// 表の新規作成ボタンです
	table: HWND,
	/// 外部ページ取得中の状態です
	one: tree::one::State,
	/// ページの階層です
	tree: HWND,
	/// 検索中はページ一覧への変更を受け付けません
	filtered: bool,
	/// 左ボタンを押した時点の移動元です
	drag: Option<tree::Drag>,
	/// 操作の説明とエラー欄です
	info: HWND,
	/// 読み込み済みのパスです
	book: Book,
	/// ツリーのハンドルと一覧の添字です
	items: HashMap<isize, usize>,
	/// F5 の再取得だけを受信し、終了時には結果を破棄します
	job: Option<Receiver<io::Result<Book>>>,
	/// 自動保存までの待機開始時刻です
	idle: Option<Instant>,
	/// 同じ内容を繰り返し保存しないための印です
	attempted: bool,
	/// 保存の完了を待つ移動先です
	waiting: Option<(PathBuf, usize)>,
	/// 検索語、検索実行、ツリー復帰の順です
	controls: [HWND; 3],
	/// 保存完了後に開始する検索語です
	request: Option<String>,
	/// 本文保存後に実行する確定済みの操作です
	change: Option<tree::Change>,
	/// 変更後の一覧と選択先を受け取ります
	moving: Option<Receiver<io::Result<tree::Updated>>>,
	/// 現在の走査だけを保持します
	search: Option<search::Job>,
	/// 検索結果の項目とページ添字、本文の行番号です
	matches: HashMap<isize, (usize, usize)>,
}

//------------------------------------------------------------------------------
/** 本文にノート一覧を追加します。通常編集中の文書を自動保存の対象にはしません */
//------------------------------------------------------------------------------
pub(super) fn open(ui: &mut Screen, book: Book) -> io::Result<()> {
	let index = if let Some(i) = ui.editors.iter().position(|e| {
		e.win
			.notes
			.as_ref()
			.is_some_and(|s| s.book.profile.root == book.profile.root)
	}) {
		// SAFETY: UI が所有するノート画面を前面へ戻す
		unsafe {
			let h = ui.editors[i].win.frame.handle;
			wm::ShowWindow(h, wm::SW_RESTORE);
			wm::SetForegroundWindow(h);
		}
		return Ok(());
	} else {
		if ui.editors.iter().any(|e| {
			e.win.paths.len() == 1
				&& e.view.pages.first().map_or(&e.win.paths[0], |p| &p.path) == &book.page
		}) {
			return Err(io::Error::other(
				"このページを開いているエディターを閉じてください。",
			));
		}
		open_index(ui, vec![book.page.clone()])?
	};
	let e = &mut ui.editors[index];
	let f = &e.win.frame;
	let label = frame::child(
		f,
		w!("STATIC"),
		&format!(
			"{}  /  {}",
			PROVIDERS[book.profile.provider], book.profile.user
		),
		0,
		0,
	)?;
	let tree = frame::child(
		f,
		w!("SysTreeView32"),
		"",
		wm::WS_BORDER
			| wm::WS_TABSTOP
			| cc::TVS_HASBUTTONS
			| cc::TVS_LINESATROOT
			| cc::TVS_HASLINES
			| cc::TVS_SHOWSELALWAYS,
		TREE,
	)?;
	let button = |label, id| frame::child(f, w!("BUTTON"), label, wm::WS_TABSTOP, id);
	let info = frame::child(f, w!("STATIC"), "", 0, 0)?;
	let controls = [
		frame::child(
			f,
			w!("EDIT"),
			"",
			wm::WS_TABSTOP | wm::WS_BORDER | wm::ES_AUTOHSCROLL as u32,
			QUERY,
		)?,
		button("検索", FIND)?,
		button("戻る", RESET)?,
	];
	// SAFETY: 同じ画面の単一行入力へ静的な説明を同期的に渡す
	unsafe {
		wm::SendMessageW(
			controls[0],
			cc::EM_SETCUEBANNER,
			1,
			w!("ノート全体を検索") as isize,
		);
	}
	let mut s = Sidebar {
		one: Default::default(),
		controls,
		request: None,
		change: None,
		moving: None,
		search: None,
		matches: HashMap::new(),
		label,
		table: button("＋表", 9260)?,
		tree,
		filtered: false,
		drag: None,
		info,
		book,
		items: HashMap::new(),
		job: None,
		idle: None,
		attempted: false,
		waiting: None,
	};
	s.display()?;
	s.one.register(tree);
	s.select(&s.book.page);
	e.send(Action::NoteRoot(s.book.profile.root.clone()));
	e.win.notes = Some(s);
	// SAFETY: ノートを所有する UI スレッドで有効な本文ウィンドウだけを登録する
	unsafe { windows_sys::Win32::UI::Shell::DragAcceptFiles(e.win.h(0), 1) };
	e.resize();
	Ok(())
}

impl Sidebar {
	//------------------------------------------------------------------------------
	/** 変更入力から自動保存までの待機を延長します */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn activity(&mut self, action: &Action) {
		if matches!(
			action,
			Action::NoteImage(..)
				| Action::NoteFiles(..)
				| Action::NoteTable(..)
				| Action::NoteDrop(..)
				| Action::Insert(..)
				| Action::Delete(..)
				| Action::Indent(..)
				| Action::History(..)
		) {
			self.idle = Some(Instant::now());
			self.attempted = false;
		}
	}

	//------------------------------------------------------------------------------
	/** ページの登録中は画面を維持します */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn busy(&self) -> bool {
		self.change.is_some() || self.moving.is_some() || self.one.busy()
	}

	//------------------------------------------------------------------------------
	/** 本文と重ならないよう左ペインを配置し、使用した幅を返します */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn arrange(
		&self,
		width: i32,
		height: i32,
		u: i32,
	) -> io::Result<i32> {
		let w = (width / 3).min(20 * u);
		let pad = u / 3;
		place(self.label, pad, pad, w - pad - 5 * u, 2 * u)?;
		place(self.table, w - 5 * u, 0, 5 * u - pad, 2 * u)?;
		let bw = (4 * u).min(w / 4);
		place(self.controls[0], pad, 2 * u, w - 2 * bw - 2 * pad, 2 * u)?;
		place(self.controls[1], w - 2 * bw, 2 * u, bw - pad, 2 * u)?;
		place(self.controls[2], w - bw, 2 * u, bw, 2 * u)?;
		place(self.tree, pad, 4 * u + pad, w - pad, height - 6 * u - pad)?;
		place(self.info, pad, height - 2 * u, w - pad, 2 * u)?;
		Ok(w)
	}

	//------------------------------------------------------------------------------
	/** ツリーが文字列を複製できた場合だけ項目番号を返します */
	//------------------------------------------------------------------------------
	fn insert(&self, parent: isize, label: &str) -> io::Result<isize> {
		let mut name = wide(label);
		let mut item = cc::TVINSERTSTRUCTW {
			hParent: parent,
			hInsertAfter: cc::TVI_LAST,
			Anonymous: cc::TVINSERTSTRUCTW_0 {
				item: cc::TVITEMW {
					mask: cc::TVIF_TEXT,
					pszText: name.as_mut_ptr(),
					..Default::default()
				},
			},
		};
		// SAFETY: 同じスレッドで構造体と終端付きラベルを同期呼び出し中だけ貸す
		let id =
			unsafe { wm::SendMessageW(self.tree, cc::TVM_INSERTITEMW, 0, &raw mut item as isize) };
		if id == 0 {
			return Err(io::Error::other("ツリーを作成できません。"));
		}
		Ok(id)
	}

	//------------------------------------------------------------------------------
	/** 取得済みのページを親の下に登録します。本文は変更しません */
	//------------------------------------------------------------------------------
	fn display(&mut self) -> io::Result<()> {
		self.clear_tree();
		self.pages()
	}

	//------------------------------------------------------------------------------
	/** 一覧を消す前に項目番号の対応を破棄します */
	//------------------------------------------------------------------------------
	fn clear_tree(&mut self) {
		tree::cancel_drag(self);
		self.items.clear();
		self.matches.clear();
		// SAFETY: 所有中のツリーの全項目を破棄し、古い番号は再使用しない
		unsafe {
			wm::SendMessageW(self.tree, cc::TVM_DELETEITEM, 0, cc::TVI_ROOT);
		}
	}

	//------------------------------------------------------------------------------
	/** 空のツリーへフォルダとページを登録し、失敗時は登録済みの項目だけを残します */
	//------------------------------------------------------------------------------
	fn pages(&mut self) -> io::Result<()> {
		let root = &self.book.profile.root;
		let top = self.insert(
			cc::TVI_ROOT,
			&root.file_name().unwrap_or_default().to_string_lossy(),
		)?;
		let mut folders = HashMap::from([(root.as_path(), top)]);
		for (index, (path, dir)) in self.book.rows.iter().enumerate() {
			let parent = path
				.parent()
				.and_then(|p| folders.get(p))
				.copied()
				.unwrap_or(top);
			let name = if *dir {
				path.file_name()
			} else {
				path.file_stem()
			}
			.unwrap_or_default();
			let id = self.insert(parent, &name.to_string_lossy())?;
			if *dir {
				folders.insert(path.as_path(), id);
			}
			self.items.insert(id, index);
		}
		// SAFETY: 再構築後の同じツリーのルートだけを展開する
		unsafe {
			wm::SendMessageW(self.tree, cc::TVM_EXPAND, cc::TVE_EXPAND as usize, top);
		}
		set(self.info, "");
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 指定したページが一覧に残っていれば、親を展開して選択します */
	//------------------------------------------------------------------------------
	fn select(&self, path: &Path) {
		if let Some((&id, _)) = self
			.items
			.iter()
			.find(|(_, i)| self.book.rows[**i].0 == path)
		{
			// SAFETY: 現在のツリーが所有する項目を同期的に選択する
			unsafe {
				wm::SendMessageW(self.tree, cc::TVM_SELECTITEM, cc::TVGN_CARET as usize, id);
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 選択されている項目を返します。ルート選択時はノート直下を返します */
	//------------------------------------------------------------------------------
	fn selection(&self) -> (&Path, bool) {
		// SAFETY: ツリーを所有する UI スレッドで選択中の項目番号だけを取得する
		let id =
			unsafe { wm::SendMessageW(self.tree, cc::TVM_GETNEXTITEM, cc::TVGN_CARET as usize, 0) };
		self.items
			.get(&id)
			.map(|i| {
				let (p, d) = &self.book.rows[*i];
				(p.as_path(), *d)
			})
			.unwrap_or((&self.book.profile.root, true))
	}

	//------------------------------------------------------------------------------
	/** 表示中のノートの階層を再取得します。失敗時は表示を保ちます */
	//------------------------------------------------------------------------------
	fn refresh(&mut self) -> io::Result<()> {
		let profile = self.book.profile.clone();
		self.job = Some(book::start(move || book::scan(profile, None))?);
		set(self.info, "読み込み中…");
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** ツリーと追加欄の操作だけを横取りし、本文にキーを重複配送しません */
//------------------------------------------------------------------------------
pub(in crate::win32::editor) fn input(e: &mut Editor, msg: &wm::MSG) -> bool {
	let Some(s) = e.win.notes.as_mut() else {
		return false;
	};
	let id = if msg.message == frame::COMMAND {
		msg.wParam & 65535
	} else {
		0
	};
	// SAFETY: このエディター宛てのキー入力に対してのみ修飾キーを照会する
	if msg.message == wm::WM_KEYDOWN
		&& msg.wParam == usize::from(b'F')
		&& unsafe {
			kb::GetKeyState(kb::VK_CONTROL as i32) < 0 && kb::GetKeyState(kb::VK_SHIFT as i32) < 0
		} {
		focus(s.controls[0], true);
		return true;
	}
	if msg.message == wm::WM_KEYDOWN && msg.wParam == kb::VK_A as usize {
		let key = crate::win32::keys::pressed(msg.wParam);
		if key.ctrl && !key.alt && !key.shift {
			if msg.hwnd == s.controls[0] {
				focus(msg.hwnd, true);
				return true;
			}
			if msg.hwnd == s.tree || s.controls.contains(&msg.hwnd) {
				if !s.busy() && !e.cutting {
					e.command(35);
				}
				return true;
			}
		}
	}
	if s.controls.contains(&msg.hwnd) {
		if msg.message == wm::WM_KEYDOWN
			&& (msg.wParam == 27 || msg.hwnd == s.controls[0] && msg.wParam == 13)
		{
			// SAFETY: 検索欄のキー操作を同じ画面へ値だけで通知する
			unsafe {
				wm::PostMessageW(
					e.win.frame.handle,
					frame::COMMAND,
					if msg.wParam == 27 { RESET } else { FIND },
					0,
				);
			}
		} else {
			dispatch(msg);
		}
		return true;
	}
	if msg.hwnd == s.tree {
		dispatch(msg);
		return true;
	}
	if msg.hwnd != e.win.frame.handle || !(TREE..=RESET).contains(&id) {
		return false;
	}
	if id == QUERY {
		return true;
	}
	if s.busy() || s.job.is_some() {
		return true;
	}
	if id == RESET || id == FIND {
		let query = text(s.controls[0]);
		s.waiting = None;
		s.search = None;
		s.request = None;
		let reset = id == RESET || query.trim().is_empty();
		s.filtered = !reset;
		if reset {
			set(s.controls[0], "");
			if let Err(err) = s.display() {
				set(s.info, &err.to_string());
			} else if let Some(page) = e.view.pages.first() {
				s.select(&page.path);
			}
			focus(e.win.h(0), false);
		} else {
			s.clear_tree();
			s.request = Some(query.trim().to_owned());
			set(s.info, "検索準備中…");
		}
	} else if id == TREE && !s.matches.is_empty() {
		// SAFETY: ツリーから選択番号だけを同期取得する
		let item =
			unsafe { wm::SendMessageW(s.tree, cc::TVM_GETNEXTITEM, cc::TVGN_CARET as usize, 0) };
		if let Some(&(index, row)) = s.matches.get(&item) {
			s.waiting = Some((s.book.rows[index].0.clone(), row));
		}
	} else if id == TREE {
		let (path, dir) = s.selection();
		s.waiting = (!dir && !e.view.pages.first().is_some_and(|p| p.path == path))
			.then(|| (path.to_owned(), 0));
	}
	true
}

//------------------------------------------------------------------------------
/** 登録結果を反映し、未保存の変更が落ち着いたときに一度だけ既存の保存処理を呼びます */
//------------------------------------------------------------------------------
pub(in crate::win32::editor) fn poll(e: &mut Editor) {
	if tree::poll(e) {
		return;
	}
	let Some(s) = e.win.notes.as_mut() else {
		return;
	};
	if let Some(result) = take(&mut s.job) {
		match result {
			Ok(book) => {
				let fresh = !s.book.rows.iter().any(|(path, _)| path == &book.page);
				s.book = book;
				if let Err(err) = s.display() {
					set(s.info, &err.to_string());
					return;
				}
				if fresh {
					s.select(&s.book.page);
				} else if let Some(page) = e.view.pages.first() {
					s.select(&page.path);
				}
			}
			Err(err) => set(s.info, &err.to_string()),
		}
		return;
	}
	if let Some(job) = &mut s.search
		&& let Some(result) = take(&mut job.receiver)
	{
		s.search = None;
		if let Err(err) = result.and_then(|results| s.show_results(results)) {
			set(s.info, &err.to_string());
		}
	}
	if e.pending != 0 {
		return;
	}
	if !e.view.pages.iter().any(|p| p.dirty) {
		if s.attempted {
			set(s.info, "PC に保存済み");
		}
		s.idle = None;
		s.attempted = false;
		if let Some(query) = s.request.take() {
			if let Err(err) = s.start_search(query) {
				set(s.info, &err.to_string());
			}
		} else if let Some((path, row)) = s.waiting.take() {
			e.send(Action::Hit(path, row));
			focus(e.win.h(0), false);
		}
	} else if !s.attempted
		&& (s.waiting.is_some()
			|| s.request.is_some()
			|| s.idle
				.get_or_insert_with(Instant::now)
				.elapsed()
				.as_millis()
				>= 1500)
	{
		s.attempted = true;
		set(s.info, "保存中…");
		e.send(Action::Save);
	} else if s.attempted {
		if s.waiting.take().is_some()
			&& let Some(page) = e.view.pages.first()
		{
			s.select(&page.path);
		}
		set(s.info, "保存できません。Ctrl+S で再試行");
	}
}

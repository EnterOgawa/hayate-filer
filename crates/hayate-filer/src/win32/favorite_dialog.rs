//------------------------------------------------------------------------------
/*!
 * - ファイル: favorite_dialog.rs
 * - 概要: 現在のフォルダの登録と、階層別のお気に入り管理画面を提供します。
 * - バージョン: 01.04.01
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

mod tree;

use std::{
	ffi::{OsStr, OsString},
	io,
	os::windows::ffi::{OsStrExt, OsStringExt},
	path::Path,
};

use windows_sys::{
	Win32::{
		Foundation::HWND,
		System::SystemServices::SS_NOPREFIX,
		UI::{Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
	},
	core::w,
};

use super::{
	Screen,
	frame::check,
	wide,
	workset_dialog::{Modal, question_for, with_modal},
};
use crate::{favorites::Favorites, language::Labels};
use tree::Tree;

// モーダル画面共通の確定・取消と、お気に入り専用の操作番号
const SAVE: usize = 1;
const CANCEL: usize = 2;
/// ツリー選択通知をウィンドウ処理から受け取るための番号です。
pub(super) const TREE: usize = 2200;
const NAME: usize = 2201;
const PATH: usize = 2202;
const PARENT: usize = 2203;
const NEW: usize = 2204;
const GROUP: usize = 2205;
const APPLY: usize = 2206;
const UP: usize = 2207;
const DOWN: usize = 2208;
const DELETE: usize = 2209;
const HINT: usize = 2210;

/// 入力欄の初期値と未反映の変更の比較に使います。
#[derive(Default, PartialEq)]
struct Draft {
	/// 編集前の登録番号で、追加時は None です。
	edit: Option<usize>,
	/// 確定前の不正な UTF-16 も訂正できるように保持する表示名です。
	name: OsString,
	/// フォルダの元の表記です。グループにはパスがありません。
	path: Option<OsString>,
	/// 所属グループの登録番号です。最上位は None です。
	parent: Option<usize>,
}

impl Draft {
	//------------------------------------------------------------------------------
	/** 現在のフォルダ current と所属 parent から追加内容を作り、表示名だけを文字列に変換します。 */
	//------------------------------------------------------------------------------
	fn folder(current: &Path, parent: Option<usize>) -> Self {
		let name = current.file_name().unwrap_or(current.as_os_str());
		Self {
			edit: None,
			name: name.to_string_lossy().as_ref().into(),
			path: Some(current.into()),
			parent,
		}
	}

	//------------------------------------------------------------------------------
	/** data の選択した index を入力欄に複製し、登録の移動前まで使います。 */
	//------------------------------------------------------------------------------
	fn existing(data: &Favorites, index: usize) -> Self {
		Self {
			edit: Some(index),
			name: data.name(index).into(),
			path: data.path(index).map(OsString::from),
			parent: data.parent(index),
		}
	}
}

/// モーダル画面が所有する共通の入力欄です。作成した UI スレッドでのみ使用します。
struct Form {
	/// 表示名を編集します。
	name: HWND,
	/// フォルダの絶対パスを編集します。
	path: HWND,
	/// 所属グループを選択します。
	parent: HWND,
	/// 選択行と登録番号の対応です。先頭の None が最上位です。
	choices: Vec<Option<usize>>,
	/// 入力の訂正方法を示します。
	hint: HWND,
	/// Esc に対応する取消ボタンです。
	cancel: HWND,
}

//------------------------------------------------------------------------------
/** UI スレッドの子に OS 文字列を設定します。失敗時は画面全体を確定しません。 */
//------------------------------------------------------------------------------
fn set_text(control: HWND, text: impl AsRef<OsStr>) -> io::Result<()> {
	let value: Vec<_> = text.as_ref().encode_wide().chain([0]).collect();
	// SAFETY: 終端付き UTF-16 の領域を同一スレッドの同期処理中だけ貸す。
	check(unsafe { wm::SetWindowTextW(control, value.as_ptr()) })
}

//------------------------------------------------------------------------------
/** UI スレッドの欄から UTF-16 を欠損なく取り出し、長さ不一致では途中の値を使わず失敗します。 */
//------------------------------------------------------------------------------
fn read(control: HWND) -> io::Result<OsString> {
	// SAFETY: 所有中の入力欄について終端を除く長さを UTF-16 単位で取得する。
	let length = unsafe { wm::GetWindowTextLengthW(control) };
	let capacity = length.checked_add(1).ok_or(io::ErrorKind::InvalidData)?;
	let mut value = vec![0; capacity as usize];
	// SAFETY: 終端を含めた全容量と対応する出力領域を同期呼び出しの間だけ貸す。
	let count = unsafe { wm::GetWindowTextW(control, value.as_mut_ptr(), capacity) };
	// 読み取り失敗や途中までのパスによる別のフォルダの登録を防ぐ。
	if count != length {
		return Err(io::ErrorKind::InvalidData.into());
	}
	Ok(OsString::from_wide(&value[..count as usize]))
}

impl Form {
	//------------------------------------------------------------------------------
	/** UI スレッドで追加用または管理用の欄を modal に作ります。失敗時も親がすべての子を回収します。 */
	//------------------------------------------------------------------------------
	fn create(modal: &Modal<'_>, labels: &Labels, add: bool) -> io::Result<Self> {
		// 管理画面では左にツリー、上に新規入力の操作、下に反映ボタンの余白を取る。
		let (left, top, hint_top, bottom, caption) = if add {
			(12, 12, 163, 203, labels.workset_add)
		} else {
			(268, 51, 231, 271, labels.favorite_save)
		};
		let field = |label: &str, id, y| {
			modal.place(
				w!("STATIC"),
				label,
				SS_NOPREFIX,
				id + 20,
				(left, y, 348, 17),
			)?;
			// 所属は既存のグループだけを選べる形式にする。
			if id == PARENT {
				modal.place(
					w!("COMBOBOX"),
					"",
					wm::WS_TABSTOP | wm::WS_VSCROLL | wm::CBS_DROPDOWNLIST as u32,
					id,
					(left, y + 18, 348, 175),
				)
			} else {
				modal.place(
					w!("EDIT"),
					"",
					wm::WS_TABSTOP | wm::WS_BORDER | wm::ES_AUTOHSCROLL as u32,
					id,
					(left, y + 18, 348, 20),
				)
			}
		};
		let name = field(labels.name, NAME, top)?;
		let path = field(labels.favorite_path, PATH, top + 50)?;
		let parent = field(labels.favorite_parent, PARENT, top + 100)?;
		let hint = modal.place(
			w!("STATIC"),
			"",
			SS_NOPREFIX,
			HINT,
			(left, hint_top, 348, 36),
		)?;
		modal.place(
			w!("BUTTON"),
			caption,
			wm::WS_TABSTOP | wm::BS_DEFPUSHBUTTON as u32,
			SAVE,
			(left + 152, bottom, 94, 26),
		)?;
		let cancel = modal.place(
			w!("BUTTON"),
			labels.key_cancel,
			wm::WS_TABSTOP,
			CANCEL,
			(left + 254, bottom, 94, 26),
		)?;
		Ok(Self {
			name,
			path,
			parent,
			choices: Vec::new(),
			hint,
			cancel,
		})
	}

	//------------------------------------------------------------------------------
	/** data 内の選択または新規入力 draft を UI スレッドで表示し、未選択時は入力を無効にします。表示失敗時は確定しません。 */
	//------------------------------------------------------------------------------
	fn load(&mut self, labels: &Labels, data: &Favorites, draft: Option<&Draft>) -> io::Result<()> {
		let empty = Draft::default();
		let item = draft.unwrap_or(&empty);
		self.choices = tree::groups(
			self.parent,
			labels.favorite_root,
			data,
			item.edit,
			item.parent,
		)?;
		set_text(self.name, &item.name)?;
		set_text(self.path, item.path.as_deref().unwrap_or_default())?;
		// SAFETY: 現在の画面の子のみを変更し、グループにはパスを入力させない。
		unsafe {
			kb::EnableWindow(self.name, i32::from(draft.is_some()));
			kb::EnableWindow(self.parent, i32::from(draft.is_some()));
			kb::EnableWindow(self.path, i32::from(item.path.is_some()));
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで draft と同じ種類の入力を読みます。所属先が欠けた場合は最上位で代用せず失敗します。 */
	//------------------------------------------------------------------------------
	fn read(&self, draft: &Draft) -> io::Result<Draft> {
		// SAFETY: 表示時に行との対応を記録したコンボボックスの現在の行を取得する。
		let row = unsafe { wm::SendMessageW(self.parent, wm::CB_GETCURSEL, 0, 0) };
		Ok(Draft {
			edit: draft.edit,
			name: read(self.name)?,
			path: draft.path.as_ref().map(|_| read(self.path)).transpose()?,
			parent: *self
				.choices
				.get(row as usize)
				.ok_or(io::ErrorKind::InvalidData)?,
		})
	}

	//------------------------------------------------------------------------------
	/** 入力を作業用 data に反映して新しい番号を返します。訂正時は入力を残して None を返し、UI 障害は呼出元に返します。 */
	//------------------------------------------------------------------------------
	fn apply(
		&self,
		labels: &Labels,
		data: &mut Favorites,
		draft: &Draft,
	) -> io::Result<Option<usize>> {
		self.store(labels, data, self.read(draft)?, None)
	}

	//------------------------------------------------------------------------------
	/** 入力またはドロップで確定した input を作業用 data の指定境界 gap（通常は None）に反映し、重複・不正時は一覧を変えず labels の案内を表示します。 */
	//------------------------------------------------------------------------------
	fn store(
		&self,
		labels: &Labels,
		data: &mut Favorites,
		input: Draft,
		gap: Option<usize>,
	) -> io::Result<Option<usize>> {
		let path = input.path.as_deref().map(Path::new);
		let name = input.name.to_str().unwrap_or_default();
		// 有効な入力だけを反映し、不正な表示名やパスでは同じ項目を再編集できるようにする。
		let result = match gap {
			Some(_) => data.put_at(input.edit, input.parent, name, path, gap),
			None => data.put(input.edit, input.parent, name, path),
		};
		let (hint, target) = match result {
			Ok(index) => return Ok(Some(index)),
			Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
				(labels.favorite_duplicate, self.name)
			}
			Err(error) if error.kind() == io::ErrorKind::InvalidInput => {
				let invalid_path = path.is_some_and(|value| !value.is_absolute());
				(
					labels.favorite_invalid,
					// 入力を直せるよう問題のある欄にフォーカスを戻す
					if invalid_path { self.path } else { self.name },
				)
			}
			Err(error) => return Err(error),
		};
		set_text(self.hint, hint)?;
		// SAFETY: この画面の訂正可能な入力欄に同じスレッドでフォーカスを戻す。
		unsafe { kb::SetFocus(target) };
		Ok(None)
	}

	//------------------------------------------------------------------------------
	/** 同じ UI スレッドで両方の IME と候補の選択を優先し、許可した操作を返します。取得失敗時は確定しません。 */
	//------------------------------------------------------------------------------
	fn action(&self, modal: &Modal<'_>, actions: &[usize]) -> io::Result<usize> {
		modal.next_action_fields(
			self.cancel,
			&[self.name, self.path],
			Some(self.parent),
			actions,
		)
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで新しい項目の既定名を選択し、すぐに入力で置き換えられるようにします。 */
	//------------------------------------------------------------------------------
	fn focus_name(&self) {
		// SAFETY: 自画面が所有する有効な単一行 EDIT に対して選択範囲を設定する。
		unsafe {
			kb::SetFocus(self.name);
			wm::SendMessageW(self.name, cc::EM_SETSEL, 0, -1);
		}
	}
}

/// 管理画面から借りるツリーと操作ボタンです。
struct Manager {
	/// 登録の選択先です。
	tree: Tree,
	/// 未登録時の入力開始ボタンです。
	new: HWND,
	/// 入力をツリーへ反映するボタンです。
	apply: HWND,
	/// 前の兄弟との入れ替えです。
	up: HWND,
	/// 次の兄弟との入れ替えです。
	down: HWND,
	/// 選択中の部分木の削除です。
	delete: HWND,
}

impl Manager {
	//------------------------------------------------------------------------------
	/** UI スレッドで modal に管理用の部品を作ります。途中で失敗しても親が子とツリーを回収します。 */
	//------------------------------------------------------------------------------
	fn create(modal: &Modal<'_>, labels: &Labels) -> io::Result<Self> {
		modal.place(
			w!("STATIC"),
			labels.favorite_list,
			SS_NOPREFIX,
			TREE + 20,
			(12, 12, 240, 17),
		)?;
		let tree = Tree::new(modal.place(
			cc::WC_TREEVIEWW,
			"",
			wm::WS_TABSTOP
				| wm::WS_BORDER
				| cc::TVS_HASBUTTONS
				| cc::TVS_HASLINES
				| cc::TVS_LINESATROOT
				| cc::TVS_SHOWSELALWAYS,
			TREE,
			(12, 30, 240, 229),
		)?);
		let button = |id, label: &str, x, y, width| {
			modal.place(w!("BUTTON"), label, wm::WS_TABSTOP, id, (x, y, width, 26))
		};
		let new = button(NEW, labels.favorite_new, 268, 12, 170)?;
		button(GROUP, labels.favorite_group, 446, 12, 170)?;
		Ok(Self {
			tree,
			new,
			apply: button(APPLY, labels.favorite_apply, 482, 195, 134)?,
			up: button(UP, labels.favorite_up, 12, 271, 74)?,
			down: button(DOWN, labels.favorite_down, 94, 271, 74)?,
			delete: button(DELETE, labels.favorite_delete, 178, 271, 74)?,
		})
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで draft に選択を合わせ、data 内の前後の兄弟が存在する方向だけを有効にします。 */
	//------------------------------------------------------------------------------
	fn select(&self, data: &Favorites, draft: Option<&Draft>) {
		let edit = draft.and_then(|input| input.edit);
		self.tree.select(edit);
		let up = edit.is_some_and(|i| i > data.parent(i).map_or(0, |parent| parent + 1));
		let down = edit.is_some_and(|i| {
			(i + 1..data.len())
				.find(|&next| data.depth(next) <= data.depth(i))
				.is_some_and(|next| data.depth(next) == data.depth(i))
		});
		// SAFETY: 同じ UI スレッドで所有する管理画面のボタンの有効状態だけを設定する。
		unsafe {
			kb::EnableWindow(self.apply, i32::from(draft.is_some()));
			kb::EnableWindow(self.up, i32::from(up));
			kb::EnableWindow(self.down, i32::from(down));
			kb::EnableWindow(self.delete, i32::from(edit.is_some()));
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 管理画面 modal の操作を UI スレッドで繰り返し、保存で true、取消で false を返します。
 * ドラッグは登録先の所属だけを変更し、実フォルダは移動しません。
 * 新規登録の初期値に current を使い、入力の誤りはその場で訂正します。
 * 画面操作の失敗や取消の際は、呼出元で編集中の data を破棄します。
 */
//------------------------------------------------------------------------------
fn manage(
	ui: &Screen,
	modal: &Modal<'_>,
	data: &mut Favorites,
	current: &Path,
) -> io::Result<bool> {
	let t = ui.layout.language.labels();
	let mut manager = Manager::create(modal, t)?;
	manager.tree.attach(ui.tree);
	let mut form = Form::create(modal, t, false)?;
	manager.tree.refresh(data)?;
	let mut draft = (data.len() > 0).then(|| Draft::existing(data, 0));
	let mut first = true;
	// 保存または取消まで、対象が変わるたびに入力と選択を同期する。
	loop {
		let edit = draft.as_ref().and_then(|input| input.edit);
		manager.select(data, draft.as_ref());
		form.load(t, data, draft.as_ref())?;
		// 新規追加と選択済みの項目の変更をボタン名でも区別する。
		let caption = if edit.is_some() {
			t.favorite_apply
		} else {
			t.workset_add
		};
		set_text(manager.apply, caption)?;
		set_text(form.hint, t.favorite_hint)?;
		// 空の一覧では新規登録を案内し、最後の登録を削除しても現在のフォルダを追加しない。
		let focus = if draft.is_none() {
			manager.new
		} else {
			manager.tree.handle
		};
		// 初回表示は部品の初期化後とし、追加の準備ができたら既定名を選択する。
		if first {
			modal.show(focus);
			first = false;
		// 新規追加時はすぐに表示名を入力できるようにする
		} else if edit.is_none() && draft.is_some() {
			form.focus_name();
		} else {
			// SAFETY: 画面が所有する有効なボタンまたはツリーへフォーカスを戻す。
			unsafe { kb::SetFocus(focus) };
		}

		// 入力に訂正が必要な間は再表示せず、操作前の入力値や選択をそのまま残す。
		draft = loop {
			let (action, moved) = {
				let mut drag = tree::Drag::new(&manager.tree);
				let action = modal.next_filtered(
					form.cancel,
					&[form.name, form.path],
					Some(form.parent),
					&[
						SAVE, TREE, NEW, GROUP, APPLY, UP, DOWN, DELETE, NAME, PATH, PARENT,
					],
					|msg| drag.input(data, msg),
				)?;
				(action, drag.moved)
			};
			// ドラッグ元の内容を基準に移動先だけを変更する
			if let Some((source, target)) = moved {
				let mut item = Draft::existing(data, source);
				// 編集中の内容が移動操作で失われないようにする
				if let Some(input) = &draft {
					let pending = form.read(input)?;
					// 編集対象そのものを移動する場合は入力を引き継ぐ
					if edit == Some(source) {
						item = pending;
					// 別項目の未反映の編集を破棄する前に確認する
					} else if pending != *input
						&& !question_for(ui, modal.handle, t.favorite_manage, t.favorite_discard)?
					{
						continue;
					}
				}
				item.parent = target.parent;
				// 移動内容の検証に失敗したら管理画面に戻る
				let Some(index) = form.store(t, data, item, Some(target.gap))? else {
					continue;
				};
				manager.tree.refresh(data)?;
				break Some(Draft::existing(data, index));
			}
			// 画面全体の確定、新しい編集の開始、作業用一覧の操作を区別する。
			match action {
				CANCEL => return Ok(false),
				TREE | NEW | GROUP => {
					let selected = manager.tree.selected();
					// 再構成に伴う選択通知で入力欄を初期化しない。
					if action == TREE && selected == edit {
						continue;
					}
					// 別項目に切り替える前に、まだツリーに反映していない入力を保護する。
					if let Some(input) = &draft
						&& form.read(input)? != *input
						&& !question_for(ui, modal.handle, t.favorite_manage, t.favorite_discard)?
					{
						manager.tree.select(edit);
						continue;
					}
					// ツリーを選んだときはその登録を編集する。
					if action == TREE {
						break selected.map(|i| Draft::existing(data, i));
					}
					// 新規登録は選択グループの配下、フォルダ選択時は同じ階層から始める。
					let parent = draft.as_ref().and_then(|entry| {
						entry.edit.filter(|_| entry.path.is_none()).or(entry.parent)
					});
					// お気に入り追加時だけ現在地を初期値に使う
					break Some(if action == NEW {
						Draft::folder(current, parent)
					} else {
						Draft {
							name: t.favorite_group.into(),
							parent,
							..Draft::default()
						}
					});
				}
				DELETE => {
					// 新規入力や空の一覧を対象にした遅延通知では削除しない。
					let Some(index) = edit else { continue };
					let message = format!("{}\r\n{}", t.favorite_confirm, data.name(index));
					// 実フォルダに触れず、確認した登録と子孫だけを複製から削除する。
					if !question_for(ui, modal.handle, t.favorite_delete, &message)? {
						continue;
					}
					data.remove(index);
					manager.tree.refresh(data)?;
					break data
						.len()
						.checked_sub(1)
						.map(|last| Draft::existing(data, index.min(last)));
				}
				SAVE if draft.is_none() => return Ok(true),
				_ => {
					// 編集欄の Enter と「反映」は同じ操作とし、保存や並べ替えでも入力を失わない。
					let Some(input) = &draft else { continue };
					// 入力に問題がある間は一覧を確定しない
					let Some(mut index) = form.apply(t, data, input)? else {
						continue;
					};
					// 保存ではツリーの作り直しを省く。
					if action == SAVE {
						return Ok(true);
					}
					// 移動後の位置を基準に、部分木ごと同じ親の中で順序を変える。
					if matches!(action, UP | DOWN) {
						index = data.shift(index, action == UP);
					}
					manager.tree.refresh(data)?;
					break Some(Draft::existing(data, index));
				}
			}
		};
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで現在のフォルダ current の追加画面（add が真）または管理画面を開きます。
 * 追加では最後に保存した登録先グループを初期選択します。
 * ui からフォントと所有者を借り、data は呼出元が保存用に複製した一覧だけを受け取ります。
 * 保存確定時は true、取消時は false を返します。部品や通知処理の失敗はエラーを返します。
 * 取消・失敗時には作業中の変更が残るため、呼出元で複製を破棄します。
 */
//------------------------------------------------------------------------------
pub(super) fn show(
	ui: &Screen,
	data: &mut Favorites,
	current: &Path,
	add: bool,
) -> io::Result<bool> {
	let labels = ui.layout.language.labels();
	// 管理ではツリーの反映と一覧全体の保存を分ける。
	if !add {
		return with_modal(ui, labels.favorite_manage, (628, 309), |modal| {
			manage(ui, modal, data, current)
		});
	}
	with_modal(ui, labels.favorite_add_title, (372, 241), |modal| {
		let draft = Draft::folder(current, data.last_group());
		let mut form = Form::create(modal, labels, true)?;
		form.load(labels, data, Some(&draft))?;
		modal.show(form.name);
		form.focus_name();
		// 追加画面では Enter でそのまま登録し、不正な入力は取消または訂正まで保持する。
		while form.action(modal, &[])? == SAVE {
			// 追加内容が受理された時点でダイアログを閉じる
			if form.apply(labels, data, &draft)?.is_some() {
				return Ok(true);
			}
		}
		Ok(false)
	})
}

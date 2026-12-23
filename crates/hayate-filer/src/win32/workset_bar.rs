//------------------------------------------------------------------------------
/*!
 * - ファイル: workset_bar.rs
 * - 概要: 作業セットと同期セットの選択・編集操作を管理します。
 * - バージョン: 01.05.01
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

use std::cell::Cell;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use super::{Screen, frame, reload_all, split, status, sync_set, tabs, view, wide, workset_dialog};
use crate::language::Labels;
use crate::worksets::{self, Workset};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::{
	Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm,
};
use windows_sys::core::w;

const ADD: usize = 16;
const COMBO: usize = 17;
const UPDATE: usize = 78;
const SYNC_EXECUTE: usize = 80;
const SYNC_LABEL: usize = 81;
const SYNC_COMBO: usize = 82;
const SYNC_ADD: usize = 83;
const SYNC_UPDATE: usize = 84;

/// 作業セットと同じバンドが所有する同期セット操作部です。
pub(super) struct SyncControls {
	/// 選択欄の見出し。
	pub(super) label: HWND,
	/// 保存済みの同期セットの選択欄。
	pub(super) combo: HWND,
	/// 新しい同期セットの入力画面を開くボタン。
	pub(super) add: HWND,
	/// 確定した同期セットの編集画面を開くボタン。
	pub(super) update: HWND,
	/// 確定した同期セットで比較を始めるボタン。
	pub(super) execute: HWND,
	/// 選択を確定した登録の位置。候補の移動だけでは変えません。
	current: Cell<Option<usize>>,
}

impl SyncControls {
	//------------------------------------------------------------------------------
	/** UI スレッドで host に言語 t の操作部を作ります。生成に失敗した場合は親の破棄時に生成済みの子を回収します。 */
	//------------------------------------------------------------------------------
	fn create(frame: &frame::Frame, host: HWND, t: &Labels) -> io::Result<Self> {
		let label = frame::child_of(frame, host, w!("STATIC"), t.sync_title, 0, SYNC_LABEL)?;
		let combo = frame::child_of(
			frame,
			host,
			w!("COMBOBOX"),
			"",
			wm::CBS_DROPDOWNLIST as u32 | wm::WS_VSCROLL | wm::WS_TABSTOP | wm::WS_DISABLED,
			SYNC_COMBO,
		)?;
		let button = |name, id, style| {
			frame::child_of(
				frame,
				host,
				w!("BUTTON"),
				name,
				wm::WS_TABSTOP | wm::BS_ICON as u32 | style,
				id,
			)
		};
		Ok(Self {
			label,
			combo,
			add: button(t.workset_add, SYNC_ADD, 0)?,
			update: button(t.workset_update, SYNC_UPDATE, wm::WS_DISABLED)?,
			execute: button(t.sync_execute, SYNC_EXECUTE, wm::WS_DISABLED)?,
			current: Cell::new(None),
		})
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで確定位置を選択欄とボタンへ反映します。候補表示を閉じた後にも確定位置へ戻します。 */
	//------------------------------------------------------------------------------
	fn show_selection(&self) {
		let current = self.current.get();
		let enabled = i32::from(current.is_some());
		// SAFETY: 同じスレッドの子へ確定済み位置と有効状態だけを同期的に渡す。
		unsafe {
			wm::SendMessageW(
				self.combo,
				wm::CB_SETCURSEL,
				current.unwrap_or(usize::MAX),
				0,
			);
			kb::EnableWindow(self.update, enabled);
			kb::EnableWindow(self.execute, enabled);
		}
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで ui の同期セットの確定位置を返します。未確定の強調位置と未選択は登録に結び付けません。 */
//------------------------------------------------------------------------------
pub(super) fn sync_selection(ui: &Screen) -> Option<usize> {
	ui.sets.sync.current.get()
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで ui の同期セット名を names の順で表示し、有効な index を確定位置にします。
 *
 * # Arguments
 *
 * - `ui`: 同期セット操作部を所有する画面です。
 * - `names`: 表示順の登録名。通知処理中にコントロールが複製します。
 * - `index`: 選択位置。未指定または範囲外の場合は空欄にします。
 *
 * # Errors
 *
 * 表示できない場合は選択欄を空にして無効にします。呼び出し元が所有する登録内容は保持します。
 */
//------------------------------------------------------------------------------
pub(super) fn sync_list(ui: &Screen, names: &[&str], index: Option<usize>) -> io::Result<()> {
	let sync = &ui.sets.sync;
	sync.current.set(None);
	sync.show_selection();
	// SAFETY: UI スレッドが所有するコンボへ、同期送信中に有効な終端付き項目名を渡す。
	unsafe {
		kb::EnableWindow(sync.combo, 0);
		wm::SendMessageW(sync.combo, wm::CB_RESETCONTENT, 0, 0);
		// 登録位置と表示位置が一致するよう、保存順で全件を挿入する。
		for (position, &name) in names.iter().enumerate() {
			let result = wm::SendMessageW(
				sync.combo,
				wm::CB_ADDSTRING,
				0,
				wide(name).as_ptr() as isize,
			);
			// 不完全な候補一覧で実行や更新を受け付けない。
			if result != position as isize {
				wm::SendMessageW(sync.combo, wm::CB_RESETCONTENT, 0, 0);
				return Err(io::Error::other("同期セット名を表示できません。"));
			}
		}
		kb::EnableWindow(sync.combo, i32::from(!names.is_empty()));
	}
	sync.current.set(index.filter(|&index| index < names.len()));
	sync.show_selection();
	Ok(())
}

/// 保存の完了後にだけ反映する候補です。
struct Pending {
	/// 保存結果を受け取る専用の通信路。
	result: Receiver<io::Result<Vec<Workset>>>,
	/// 保存後に表示する名前の位置。削除対象が選択中なら未選択に戻します。
	selected: Option<usize>,
}

/// 専用バンド上の作業セットと同期セットの操作部です。
pub(super) struct Bar {
	/// バンドが所有する操作名の表示ウィンドウです。
	tips: HWND,
	/// ツールチップの登録先です。
	host: HWND,
	/// バンドが所有する見出し。
	pub(super) label: HWND,
	/// 登録した作業セットの選択欄。
	pub(super) combo: HWND,
	/// 名前入力を開くボタン。
	pub(super) add: HWND,
	/// 選択を確定した登録だけを上書きするボタン。
	pub(super) update: HWND,
	/// 同期セットの操作部。作業セットの保存状態とは独立します。
	pub(super) sync: SyncControls,
	/// 読み込みに失敗した場合は未設定とし、既存ファイルを保護します。
	path: Option<PathBuf>,
	/// 保存の成功を確認した項目。
	items: Vec<Workset>,
	/// 選択を確定した項目。候補の移動だけでは変更しません。
	current: Option<usize>,
	/// 選択名の保存先と通知です。登録一覧の保存とは別に処理します。
	selection: Option<worksets::Selection>,
	/// 保存中の変更。多重操作は受け付けません。
	pending: Option<Pending>,
}

impl Bar {
	//------------------------------------------------------------------------------
	/** UI スレッドの frame 内の host に、言語 t で作業セットと同期セットの操作部を作ります。生成失敗時は親が子を破棄します。 */
	//------------------------------------------------------------------------------
	pub(super) fn create(frame: &frame::Frame, host: HWND, t: &Labels) -> io::Result<Self> {
		let label = frame::child_of(frame, host, w!("STATIC"), t.workset_label, 0, 18)?;
		let combo = frame::child_of(
			frame,
			host,
			w!("COMBOBOX"),
			"",
			wm::CBS_DROPDOWNLIST as u32 | wm::WS_VSCROLL | wm::WS_TABSTOP,
			COMBO,
		)?;
		let add = frame::child_of(
			frame,
			host,
			w!("BUTTON"),
			t.workset_add,
			wm::WS_TABSTOP | wm::BS_ICON as u32,
			ADD,
		)?;
		let update = frame::child_of(
			frame,
			host,
			w!("BUTTON"),
			t.workset_update,
			wm::WS_TABSTOP | wm::WS_DISABLED | wm::BS_ICON as u32,
			UPDATE,
		)?;
		// SAFETY: 同一 UI スレッドのバンドを所有者とし、バンドとともに破棄されます。
		let tips = unsafe {
			wm::CreateWindowExW(
				wm::WS_EX_TOPMOST,
				cc::TOOLTIPS_CLASSW,
				std::ptr::null(),
				wm::WS_POPUP | cc::TTS_ALWAYSTIP | cc::TTS_NOPREFIX,
				0,
				0,
				0,
				0,
				host,
				std::ptr::null_mut(),
				std::ptr::null_mut(),
				std::ptr::null(),
			)
		};
		// ボタンの説明を表示できない場合は構築を中止する
		if tips.is_null() {
			return Err(io::Error::last_os_error());
		}
		let bar = Self {
			tips,
			host,
			update,
			sync: SyncControls::create(frame, host, t)?,
			label,
			combo,
			add,
			path: None,
			items: Vec::new(),
			current: None,
			selection: None,
			pending: None,
		};
		bar.hints(t, true)?;
		Ok(bar)
	}

	//------------------------------------------------------------------------------
	/** 初回は選択欄だけを復元します。ペイン配置を適用せず、読込失敗した保存先の変更を禁止します。 */
	//------------------------------------------------------------------------------
	pub(super) fn load(&mut self, saved: Option<worksets::Catalog>) -> io::Result<()> {
		// 設定にない名前や削除済みの名前を別の登録の位置に読み替えない
		if let Some(saved) = saved {
			self.path = Some(saved.path);
			self.items = saved.items;
			self.selection = saved.selection;
			self.current = self.selection.as_ref().and_then(|s| s.index(&self.items));
		}
		self.refresh()
	}

	//------------------------------------------------------------------------------
	/** 確定した選択名を保存します。選択設定が読めなかった場合も登録一覧の操作は許可します。 */
	//------------------------------------------------------------------------------
	fn remember(&mut self) -> io::Result<()> {
		// 選択ファイルだけが壊れている場合は元のファイルを保つ
		if let Some(selection) = &mut self.selection {
			let name = self.current.map(|i| self.items[i].name.as_str());
			selection.remember(name)?;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** アイコン設定順にボタンの借用ハンドルを返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn buttons(&self) -> [HWND; 5] {
		[
			self.add,
			self.update,
			self.sync.add,
			self.sync.update,
			self.sync.execute,
		]
	}

	//------------------------------------------------------------------------------
	/** UI スレッドでボタンごとに操作名を登録・翻訳します。登録失敗時は親とともに解放します。 */
	//------------------------------------------------------------------------------
	fn hints(&self, t: &Labels, initial: bool) -> io::Result<()> {
		let actions = [
			t.workset_add,
			t.workset_update,
			t.workset_add,
			t.workset_update,
			t.sync_execute,
		];
		// 各ボタンにグループを含めた操作名を割り当てる
		for (i, (button, action)) in self.buttons().into_iter().zip(actions).enumerate() {
			// 同じ追加操作でも作業セットと同期セットを区別する
			let group = if i < 2 { t.workset_label } else { t.sync_title };
			let mut text = wide(&format!("{group} — {action}"));
			let info = cc::TTTOOLINFOW {
				cbSize: size_of::<cc::TTTOOLINFOW>() as u32,
				uFlags: cc::TTF_IDISHWND | cc::TTF_SUBCLASS,
				hwnd: self.host,
				uId: button as usize,
				lpszText: text.as_mut_ptr(),
				..Default::default()
			};
			// 初回は登録し言語変更時は説明のみを入れ替える
			let message = if initial {
				cc::TTM_ADDTOOLW
			} else {
				cc::TTM_UPDATETIPTEXTW
			};
			// SAFETY: 標準ツールチップは同期呼び出し中に文字列を複製します。各ボタンはバンドが所有します。
			let result =
				unsafe { wm::SendMessageW(self.tips, message, 0, &info as *const _ as isize) };
			// 登録時に限り成否を返すメッセージを検証する
			if initial {
				frame::check(result as i32)?;
			}
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで言語 t の見出しとボタン名を反映します。失敗時はそれまでに設定した表示を保持し、登録した名前は変更しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn translate(&self, t: &Labels) -> io::Result<()> {
		// 表示を翻訳する固定の見出しとボタンを順に更新する。
		for (hwnd, label) in [
			(self.label, t.workset_label),
			(self.add, t.workset_add),
			(self.update, t.workset_update),
			(self.sync.label, t.sync_title),
			(self.sync.add, t.workset_add),
			(self.sync.update, t.workset_update),
			(self.sync.execute, t.sync_execute),
		] {
			// SAFETY: UI 所有の子に終端付き文字列を同期的に渡す
			frame::check(unsafe { wm::SetWindowTextW(hwnd, wide(label).as_ptr()) })?;
		}
		self.hints(t, false)
	}

	//------------------------------------------------------------------------------
	/** 一覧と選択名の両方を保存できる場合に真を返し、異常時はステータス欄で案内します。 */
	//------------------------------------------------------------------------------
	pub(super) fn available(&self) -> bool {
		self.path.is_some() && self.selection.is_some()
	}

	//------------------------------------------------------------------------------
	/** 登録一覧または選択名について、終了前に回収する保存結果があるかを返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn busy(&self) -> bool {
		self.pending.is_some()
			|| self
				.selection
				.as_ref()
				.is_some_and(worksets::Selection::busy)
	}

	//------------------------------------------------------------------------------
	/** 確定した選択に戻し、一覧が保存中でなく登録と選択が有効なときだけ更新を許可します。 */
	//------------------------------------------------------------------------------
	fn select(&self) {
		let enabled = self.path.is_some() && self.pending.is_none() && self.current.is_some();
		// SAFETY: 同じバンドが所有するコンボと更新ボタンを UI スレッドから操作する。
		unsafe {
			kb::EnableWindow(self.update, i32::from(enabled));
			wm::SendMessageW(
				self.combo,
				wm::CB_SETCURSEL,
				self.current.unwrap_or(usize::MAX),
				0,
			);
		}
	}

	//------------------------------------------------------------------------------
	/** 保存順に項目を再登録します。表示位置がずれる場合は処理を中断します。 */
	//------------------------------------------------------------------------------
	fn refresh(&self) -> io::Result<()> {
		// SAFETY: UI 所有の子が同期送信中に各項目名を複製する
		unsafe {
			wm::SendMessageW(self.combo, wm::CB_RESETCONTENT, 0, 0);
			// 登録順にコンボの項目番号を対応させる
			for (index, item) in self.items.iter().enumerate() {
				// 挿入位置がずれた場合は誤った登録の選択を防ぐ
				if wm::SendMessageW(
					self.combo,
					wm::CB_ADDSTRING,
					0,
					wide(&item.name).as_ptr() as isize,
				) != index as isize
				{
					return Err(io::Error::other("作業セット名を表示できません。"));
				}
			}
			kb::EnableWindow(self.add, i32::from(self.path.is_some()));
			kb::EnableWindow(self.combo, i32::from(!self.items.is_empty()));
		}
		self.select();
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** next の保存を予約します。外部更新・書込失敗時は候補を破棄し、元の一覧と選択を維持します。 */
	//------------------------------------------------------------------------------
	fn submit(&mut self, next: Vec<Workset>, selected: Option<usize>) -> io::Result<()> {
		// 保存先のない状態では一覧の変更を確定しない
		let Some(path) = self.path.clone() else {
			return Err(io::ErrorKind::NotFound.into());
		};
		let previous = self.items.clone();
		let (tx, result) = mpsc::channel();
		std::thread::Builder::new().spawn(move || {
			let save = || {
				// 同時起動した別画面の照合と置換が重ならないようにする。既存のファイルは開かない
				if let Some(parent) = path.parent() {
					std::fs::create_dir_all(parent)?;
				}
				let _guard = std::fs::OpenOptions::new()
					.write(true)
					.create_new(true)
					.share_mode(0)
					.custom_flags(
						windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE,
					)
					.open(path.with_added_extension("lock"))?;
				// 他から更新されたファイルを古い一覧で上書きしない
				if worksets::load(&path)? != previous {
					return Err(io::ErrorKind::AlreadyExists.into());
				}
				worksets::save(&path, &next)?;
				Ok(next)
			};
			let _ = tx.send(save());
		})?;
		self.pending = Some(Pending { result, selected });
		// SAFETY: 書き込み中はこの UI の作業セット操作だけを停止する
		unsafe {
			kb::EnableWindow(self.add, 0);
			kb::EnableWindow(self.update, 0);
			kb::EnableWindow(self.combo, 0);
		}
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** 登録成功後の選択名を保存します。選択名の保存失敗時も確定済みの登録と表示を維持します。 */
//------------------------------------------------------------------------------
pub(super) fn poll(ui: &mut Screen) -> io::Result<()> {
	// 選択名の変更は登録一覧を更新せず、連続した選択もここで回収する
	if let Some(selection) = &mut ui.sets.selection
		&& selection.poll().is_err()
	{
		status::notice(ui, ui.layout.language.labels().workset_error)?;
	}
	// 登録一覧の保存がなければコンボを再構築しない
	let Some(pending) = &ui.sets.pending else {
		return Ok(());
	};
	// 追加・更新・削除が保存できたときだけ選択名を次の起動用に記録する
	match pending.result.try_recv() {
		Err(TryRecvError::Empty) => return Ok(()),
		Ok(Ok(items)) => {
			ui.sets.items = items;
			ui.sets.current = pending.selected;
			status::clear_notice(ui);
			// 登録が保存済みなので、選択名の通知だけを行い登録を元に戻さない
			if ui.sets.remember().is_err() {
				status::notice(ui, ui.layout.language.labels().workset_error)?;
			}
		}
		_ => status::notice(ui, ui.layout.language.labels().workset_error)?,
	}
	ui.sets.pending = None;
	ui.sets.refresh()
}

//------------------------------------------------------------------------------
/** UI の現在地と寸法を名前 name で記録します。未ロックの選択は先頭のロック位置に戻します。 */
//------------------------------------------------------------------------------
fn snapshot(ui: &Screen, name: String) -> Workset {
	let (layout, tabs) = tabs::snapshot(ui);
	let (tree_width, sizes) = split::snapshot(&ui.split);
	let mut selected = [0; 3];
	// 各ペインで復元対象となる選択位置を記録する
	for (index, pane) in ui.panes.iter().enumerate() {
		selected[index] = pane
			.tabs
			.iter()
			.filter(|t| t.locked)
			.position(|tab| tab.id == pane.tabs[pane.current].id)
			.unwrap_or(0);
	}
	Workset {
		name,
		count: layout.count,
		columns: layout.columns,
		active: ui.active,
		tree_width,
		sizes,
		selected,
		tabs,
	}
}

//------------------------------------------------------------------------------
/** 明示的に確定した位置 index の配置を適用します。選択名の保存失敗時も現在の配置は保ちます。 */
//------------------------------------------------------------------------------
fn apply(ui: &mut Screen, index: usize) -> io::Result<()> {
	tabs::hide(ui);
	// 選択後に登録がなくなっていたら現在の配置を保つ
	let Some(set) = ui.sets.items.get(index) else {
		return Ok(());
	};
	ui.navigation.cancel();
	ui.layout.count = set.count;
	ui.layout.columns = set.columns;
	ui.active = set.active;
	split::restore(&mut ui.split, set);
	// すべてのペインでロック済みタブの配置を復元する
	for (i, pane) in ui.panes.iter_mut().enumerate() {
		let (tabs, _) = tabs::restore(i, &ui.start_path, &set.tabs);
		pane.tabs = tabs;
		pane.current = set.selected[i];
	}
	ui.sets.current = Some(index);
	ui.sets.select();
	reload_all(ui)?;
	view::arrange(ui)?;
	// SAFETY: 選択した面は表示中で、その一覧がフォーカスを受け取る
	unsafe {
		kb::SetFocus(ui.panes[ui.active].list);
	}
	view::sync(ui)?;
	// 操作を確定したときだけ次回の選択名を更新し、登録配置は変更しない
	if ui.sets.remember().is_err() {
		status::notice(ui, ui.layout.language.labels().workset_error)?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * UI スレッドの画面 ui で、作業セットと同期セットの操作通知 word を処理します。
 *
 * # Returns
 *
 * このバンド宛ての通知を受け取った場合は真を返します。
 *
 * # Errors
 *
 * 画面表示などの失敗を返します。同期セット画面が開けない場合や作業セット入力の取消では、登録内容と現在の配置を保持します。
 */
//------------------------------------------------------------------------------
pub(super) fn command(ui: &mut Screen, word: usize) -> io::Result<bool> {
	let id = word & 0xffff;
	// 同期セットの選択と操作は作業セットの保存状態に関係なく処理する。
	if matches!(id, SYNC_ADD | SYNC_UPDATE | SYNC_EXECUTE | SYNC_COMBO) {
		match word {
			SYNC_ADD => sync_set::request(ui, sync_set::Request::New)?,
			SYNC_UPDATE if sync_selection(ui).is_some() => {
				sync_set::request(ui, sync_set::Request::Edit)?;
			}
			SYNC_EXECUTE if sync_selection(ui).is_some() => {
				sync_set::request(ui, sync_set::Request::Run)?;
			}
			_ if id == SYNC_COMBO && (word >> 16) == wm::CBN_SELENDOK as usize => {
				let sync = &ui.sets.sync;
				// SAFETY: 自画面が所有するコンボの確定通知から現在位置だけを取得する。
				let position = unsafe { wm::SendMessageW(sync.combo, wm::CB_GETCURSEL, 0, 0) };
				sync.current.set(usize::try_from(position).ok());
				sync.show_selection();
			}
			_ => {}
		}
		return Ok(true);
	}
	// 他のツールバー操作は呼び出し元へ返す
	if !matches!(id, ADD | COMBO | UPDATE) {
		return Ok(false);
	}
	// 選択名だけの保存中は、続けて別のセットを選んだり登録を変更したりできる
	if ui.sets.pending.is_some() || ui.sets.path.is_none() {
		return Ok(true);
	}
	let t = ui.layout.language.labels();
	// 新しい名前で現在の配置を登録する
	if word == ADD {
		// 上限に達していれば名前の入力前に知らせる
		if ui.sets.items.len() >= worksets::MAX_SETS {
			status::notice(ui, t.workset_full)?;
		// 名前が確定した場合だけ追加用の一覧を用意する
		} else if let Some(name) = workset_dialog::name(ui, &ui.sets.items)? {
			let mut next = ui.sets.items.clone();
			let index = next.len();
			next.push(snapshot(ui, name));
			// 保存を開始できない場合は既存の選択を残す
			if ui.sets.submit(next, Some(index)).is_err() {
				status::notice(ui, t.workset_error)?;
			}
		}
	// 既存のセットを現在の配置で置き換える
	} else if word == UPDATE {
		// 候補の強調位置ではなく、確定済みの登録と操作開始時の配置を使用する。
		let Some(index) = ui.sets.current else {
			return Ok(true);
		};
		let name = &ui.sets.items[index].name;
		let replacement = snapshot(ui, name.clone());
		let prompt = t.workset_update_confirm.replace("{name}", name);
		// 確認が取れてから更新先の一覧を複製する
		if workset_dialog::question(ui, t.workset_update_title, &prompt)? {
			let mut next = ui.sets.items.clone();
			next[index] = replacement;
			// 更新要求の失敗をステータス欄で知らせる
			if ui.sets.submit(next, Some(index)).is_err() {
				status::notice(ui, t.workset_error)?;
			}
		}
	// ドロップダウンの移動中には配置を切り替えない
	} else if id == COMBO && (word >> 16) == wm::CBN_SELENDOK as usize {
		// SAFETY: 確定通知を受けたコンボから位置だけを照会する
		let index = unsafe { wm::SendMessageW(ui.sets.combo, wm::CB_GETCURSEL, 0, 0) };
		// 未選択を表す負の番号は無視する
		if let Ok(index) = usize::try_from(index) {
			apply(ui, index)?;
		}
	}
	Ok(true)
}

//------------------------------------------------------------------------------
/** UI スレッドで msg の入力先 hwnd が、開いている combo の候補一覧または選択欄の場合に、所有権を移さずリストを返します。 */
//------------------------------------------------------------------------------
fn open_list(combo: HWND, hwnd: HWND) -> Option<HWND> {
	let mut info = cc::COMBOBOXINFO {
		cbSize: std::mem::size_of::<cc::COMBOBOXINFO>() as u32,
		..Default::default()
	};
	// SAFETY: 同じスレッドに属するコンボを照会し、出力構造体を同期中だけ貸す。
	unsafe {
		(wm::SendMessageW(combo, wm::CB_GETDROPPEDSTATE, 0, 0) != 0
			&& cc::GetComboBoxInfo(combo, &mut info) != 0
			&& (hwnd == combo || hwnd == info.hwndList))
			.then_some(info.hwndList)
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで開いた候補一覧の Del を処理します。対象を強調位置で確定し、確認前に選択表示を元に戻します。 */
//------------------------------------------------------------------------------
pub(super) fn key(ui: &mut Screen, msg: &wm::MSG) -> io::Result<bool> {
	// 一覧中で Del を押した場合だけ、該当するセットの削除を処理する。
	if msg.message != wm::WM_KEYDOWN || msg.wParam != usize::from(kb::VK_DELETE) {
		return Ok(false);
	}
	// 作業セットの保存中は、その候補一覧の処理だけを止める。
	let (combo, list, sync) = if let Some(list) = open_list(ui.sets.sync.combo, msg.hwnd) {
		(ui.sets.sync.combo, list, true)
	// 保存待ちでないときだけ候補一覧からの削除を許可する
	} else if ui.sets.pending.is_none()
		&& let Some(list) = open_list(ui.sets.combo, msg.hwnd)
	{
		(ui.sets.combo, list, false)
	} else {
		return Ok(false);
	};
	// SAFETY: 開いている同一スレッドの候補一覧から強調位置だけを取得する。
	let position = unsafe { wm::SendMessageW(list, wm::LB_GETCURSEL, 0, 0) };
	// 強調位置がなければ削除の確認には進まない。
	let Ok(index) = usize::try_from(position) else {
		return Ok(true);
	};
	// キーリピートや、更新途中で過去の候補を指した通知は受け付けない。
	if msg.lParam & (1 << 30) != 0 || (!sync && index >= ui.sets.items.len()) {
		return Ok(true);
	}
	// SAFETY: 確認画面に移る前に対象のコンボの候補一覧だけを閉じる。
	unsafe {
		wm::SendMessageW(combo, wm::CB_SHOWDROPDOWN, 0, 0);
	}
	// 候補一覧で強調していた同期セットを削除対象として渡す。
	if sync {
		ui.sets.sync.show_selection();
		sync_set::request(ui, sync_set::Request::Remove(index))?;
		return Ok(true);
	}
	ui.sets.select();
	// 登録名を確認してから一覧から取り除く
	if workset_dialog::confirm(ui, &ui.sets.items[index].name)? {
		let mut next = ui.sets.items.clone();
		next.remove(index);
		let selected = ui
			.sets
			.current
			.filter(|&i| i != index)
			.map(|i| i - usize::from(i > index));
		// 削除の確定に失敗したときは元の一覧を維持する
		if ui.sets.submit(next, selected).is_err() {
			status::notice(ui, ui.layout.language.labels().workset_error)?;
		}
	}
	Ok(true)
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: notes.rs
 * - 概要: クラウドの選択・端末設定とノートの起動
 * - バージョン: 01.03.00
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

mod book;
pub(super) mod picture;
pub(super) mod sidebar;
pub(super) mod table;
use super::{
	Screen, frame, wide,
	window::{choice, focus, set, text},
};
use crate::win32::{sync_set, view::place};
use book::{Book, PROVIDERS, Profile, Setup};
pub(super) use sidebar::Sidebar;
pub(in crate::win32) use sidebar::TREE;
use std::{
	io,
	path::PathBuf,
	sync::mpsc::{Receiver, TryRecvError},
};
use windows_sys::{
	Win32::{
		Foundation::HWND,
		UI::{Input::KeyboardAndMouse as kb, Shell, WindowsAndMessaging as wm},
	},
	core::w,
};

/// UI スレッドが所有する設定ウィザードです
pub(in crate::win32) struct Wizard {
	/// 子の所有者です
	frame: frame::Frame,
	/// 前回のノートの再表示を試す間は設定画面を隠します
	quick: bool,
	/// 表示中の手順です
	step: usize,
	/// 前回設定と候補です
	setup: Option<Setup>,
	/// 候補検出の結果です
	detect: Option<Receiver<io::Result<Setup>>>,
	/// 設定保存とページ取得の結果です
	job: Option<Receiver<io::Result<Book>>>,
}
const NEXT: usize = 9201;
const BACK: usize = 9202;
const SERVICE: usize = 9203;
const PATH: usize = 9204;
const BROWSE: usize = 9205;
const MODE: usize = 9206;
const USER: usize = 9207;
const DEVICE: usize = 9208;
const COLOR: usize = 9209;
const TITLE: usize = 9210;
const INFO: usize = 9211;
const HELP: usize = 9212;
const LAST: usize = 9213;

//------------------------------------------------------------------------------
/** UI を待機させず、完了または切断した受信口だけを外します */
//------------------------------------------------------------------------------
fn take<T>(slot: &mut Option<Receiver<io::Result<T>>>) -> Option<io::Result<T>> {
	let value = match slot.as_ref()?.try_recv() {
		Ok(v) => v,
		Err(TryRecvError::Empty) => return None,
		Err(TryRecvError::Disconnected) => Err(io::ErrorKind::BrokenPipe.into()),
	};
	*slot = None;
	Some(value)
}

//------------------------------------------------------------------------------
/** 同じ画面のコンボボックスへ選択肢を複製します */
//------------------------------------------------------------------------------
fn fill(h: HWND, items: &[&str], selected: usize) {
	// SAFETY: 所有中のコンボに同期呼び出しの間だけ文字列を渡す
	unsafe {
		wm::SendMessageW(h, wm::CB_RESETCONTENT, 0, 0);
		for s in items {
			wm::SendMessageW(h, wm::CB_ADDSTRING, 0, wide(s).as_ptr() as isize);
		}
		wm::SendMessageW(h, wm::CB_SETCURSEL, selected, 0);
	}
}

//------------------------------------------------------------------------------
/** 主画面から設定を開き、quick なら前回のノートの復帰を優先します。再表示時は入力を維持し、作成失敗時は未表示の子も回収します */
//------------------------------------------------------------------------------
pub(in crate::win32) fn open(
	slot: &mut Option<Wizard>,
	ui: &Screen,
	quick: bool,
) -> io::Result<()> {
	if slot.is_none() {
		let u = ui.frame.px.max(12);
		let f = frame::popup(
			&ui.frame,
			"HayateFiler.Notes",
			&format!("Hayate Notes — {}", crate::TITLE),
			46 * u,
			24 * u,
		)?;
		let tab = wm::WS_TABSTOP;
		let combo = tab | wm::WS_VSCROLL | wm::CBS_DROPDOWNLIST as u32;
		let edit = tab | wm::WS_BORDER | wm::ES_AUTOHSCROLL as u32;
		for (id, class, label, style, x, y, width, height) in [
			(TITLE, w!("STATIC"), "", 0, 2, 2, 42, 2),
			(SERVICE, w!("COMBOBOX"), "", combo, 2, 6, 42, 10),
			(HELP, w!("BUTTON"), "公式サイトを開く", tab, 2, 10, 15, 2),
			(LAST, w!("BUTTON"), "前回のノートを開く", tab, 23, 10, 21, 2),
			(MODE, w!("COMBOBOX"), "", combo, 2, 5, 42, 8),
			(
				PATH,
				w!("COMBOBOX"),
				"",
				tab | wm::WS_VSCROLL | wm::CBS_DROPDOWN as u32 | wm::CBS_AUTOHSCROLL as u32,
				2,
				9,
				34,
				12,
			),
			(BROWSE, w!("BUTTON"), "参照…", tab, 37, 9, 7, 2),
			(9220, w!("STATIC"), "表示名", 0, 2, 5, 9, 2),
			(USER, w!("EDIT"), "", edit, 12, 5, 32, 2),
			(9221, w!("STATIC"), "端末名", 0, 2, 8, 9, 2),
			(DEVICE, w!("EDIT"), "", edit, 12, 8, 32, 2),
			(9222, w!("STATIC"), "カラー", 0, 2, 11, 9, 2),
			(COLOR, w!("COMBOBOX"), "", combo, 12, 11, 32, 10),
			(INFO, w!("STATIC"), "", 0, 2, 14, 42, 5),
			(BACK, w!("BUTTON"), "戻る", tab, 13, 20, 9, 2),
			(
				NEXT,
				w!("BUTTON"),
				"次へ",
				tab | wm::BS_DEFPUSHBUTTON as u32,
				23,
				20,
				10,
				2,
			),
			(2, w!("BUTTON"), "キャンセル", tab, 34, 20, 10, 2),
		] {
			let h = frame::child(&f, class, label, style, id)?;
			place(h, x * u, y * u, width * u, height * u)?;
		}
		let wizard = Wizard {
			frame: f,
			quick,
			step: 0,
			setup: None,
			detect: Some(book::start(book::detect)?),
			job: None,
		};
		wizard.show();
		*slot = Some(wizard);
	}
	if let Some(w) = slot
		&& !w.quick
	{
		w.reveal();
	}
	Ok(())
}

impl Wizard {
	//------------------------------------------------------------------------------
	/** 入力内容を維持して設定画面を表示し、自動復帰を終了します */
	//------------------------------------------------------------------------------
	fn reveal(&mut self) {
		self.quick = false;
		// SAFETY: 所有するモデルレス画面を同じスレッドで表示する
		unsafe {
			wm::ShowWindow(self.frame.handle, wm::SW_RESTORE);
			wm::SetForegroundWindow(self.frame.handle);
		}
	}

	//------------------------------------------------------------------------------
	/** この画面が所有する子だけを参照します */
	//------------------------------------------------------------------------------
	fn h(&self, id: usize) -> HWND {
		// SAFETY: 親の生存期間内に子の識別番号で照会する
		unsafe { wm::GetDlgItem(self.frame.handle, id as i32) }
	}

	//------------------------------------------------------------------------------
	/** 選択サービスの番号を返します */
	//------------------------------------------------------------------------------
	fn service(&self) -> usize {
		choice(self.h(SERVICE)).min(2)
	}

	//------------------------------------------------------------------------------
	/** この PC で確定する値を読み取ります */
	//------------------------------------------------------------------------------
	fn profile(&self) -> Profile {
		Profile {
			root: PathBuf::from(text(self.h(PATH)).trim()),
			provider: self.service(),
			user: text(self.h(USER)).trim().into(),
			device: text(self.h(DEVICE)).trim().into(),
			color: choice(self.h(COLOR)),
		}
	}

	//------------------------------------------------------------------------------
	/** 手順に対応する子を表示し、未確定の入力を保持します */
	//------------------------------------------------------------------------------
	fn show(&self) {
		let ready = self.setup.is_some();
		let last = self.setup.as_ref().is_some_and(|s| s.last.is_some());
		for (step, ids) in [
			(0, &[SERVICE, HELP, LAST][..]),
			(1, &[MODE, PATH, BROWSE]),
			(2, &[USER, DEVICE, COLOR, 9220, 9221, 9222]),
		] {
			for &id in ids {
				let visible = self.step == step && (id != LAST || last);
				// SAFETY: 同じ画面の子だけを表示する
				unsafe {
					wm::ShowWindow(
						self.h(id),
						if visible { wm::SW_SHOWNA } else { wm::SW_HIDE },
					);
				}
			}
		}
		for id in [NEXT, BACK, HELP, LAST, SERVICE, 2] {
			let enabled = self.job.is_none() && (ready || id == 2) && (id != BACK || self.step > 0);
			// SAFETY: 登録中の二重操作を防ぐ
			unsafe {
				kb::EnableWindow(self.h(id), enabled.into());
			}
		}
		set(
			self.h(TITLE),
			[
				"1 / 4     保存に使うクラウドを選択",
				"2 / 4     ノートの保存先を指定",
				"3 / 4     この PC の利用者情報",
				"4 / 4     設定内容の確認",
			][self.step],
		);
		set(
			self.h(NEXT),
			if self.step == 3 {
				"利用を開始"
			} else {
				"次へ"
			},
		);
		let p = self.profile();
		let info = if !ready {
			"同期フォルダを確認しています…".into()
		} else if self.job.is_some() {
			"ノートを準備しています…".into()
		} else {
			match self.step {
			0 => {
				let count=self.setup.as_ref().map_or(0,|s|s.roots[self.service()].len());
				format!("保存先候補  {count} 件　　未検出でも次へ進んで指定できます。\r\n同期と共有権限は各社のアプリで設定してください。")
			}
			1 => "新規作成では参照先の中に HayateNotes を作成します。\r\n入力欄には作成先または既存ノートのフルパスを指定します。".into(),
			2 => "表示名、端末名、カラーはこの PC にだけ保存します。\r\nクラウドのパスワードは不要です。".into(),
			_ => format!("{}　／　{}\r\n\r\n保存先\r\n{}\r\n\r\n表示名　{}　　カラー　{}\r\n端末名　{}\r\n\r\n選択したフォルダが同期対象かご確認ください。",PROVIDERS[p.provider],text(self.h(MODE)),p.root.display(),p.user,text(self.h(COLOR)),p.device)
			}
		};
		let u = self.frame.px.max(12);
		let y = if self.step == 3 { 5 } else { 14 };
		let _ = place(self.h(INFO), 2 * u, y * u, 42 * u, (19 - y) * u);
		set(self.h(INFO), &info);
	}

	//------------------------------------------------------------------------------
	/** サービス変更時に候補を入れ替えます。未検出の場合は手入力を受け付けます */
	//------------------------------------------------------------------------------
	fn paths(&self) {
		if let Some(setup) = &self.setup {
			let i = self.service();
			let paths: Vec<_> = setup.roots[i].iter().filter_map(|p| p.to_str()).collect();
			fill(self.h(PATH), &paths, 0);
			let last = setup.last.as_ref().is_some_and(|p| p.provider == i);
			fill(
				self.h(MODE),
				&["新しいノートを作成", "既存のノートを開く"],
				usize::from(last),
			);
		}
	}

	//------------------------------------------------------------------------------
	/** 確定操作だけをワーカーに送り、登録失敗時にも再編集できるよう入力を残します */
	//------------------------------------------------------------------------------
	fn command(&mut self, id: usize) -> io::Result<()> {
		if self.job.is_some() || self.setup.is_none() {
			return Ok(());
		}
		match id {
			SERVICE if self.step == 0 => self.paths(),
			HELP => {
				let url = [
					"https://www.microsoft.com/microsoft-365/onedrive/download",
					"https://www.google.com/drive/download/",
					"https://www.dropbox.com/install",
				][self.service()];
				// SAFETY: 固定の HTTPS URL だけを OS に渡す
				let value = unsafe {
					Shell::ShellExecuteW(
						self.frame.handle,
						w!("open"),
						wide(url).as_ptr(),
						std::ptr::null(),
						std::ptr::null(),
						wm::SW_SHOWNORMAL,
					)
				};
				if value as usize <= 32 {
					return Err(io::Error::other("公式サイトを開けません。"));
				}
			}
			LAST => {
				if let Some(last) = self.setup.as_ref().and_then(|s| s.last.clone()) {
					self.job = Some(book::start(move || book::connect(last, false))?)
				}
			}
			BROWSE => {
				if let Some(dir) = sync_set::browse(self.frame.handle, "同期フォルダを選択")
				{
					let mut path = PathBuf::from(dir);
					if choice(self.h(MODE)) == 0 {
						path.push("HayateNotes")
					}
					set(self.h(PATH), &path.to_string_lossy());
				}
			}
			BACK => self.step = self.step.saturating_sub(1),
			NEXT => {
				let p = self.profile();
				if self.step == 1 && !p.root.is_absolute() {
					return Err(io::Error::other(
						"同期フォルダの絶対パスを入力してください。",
					));
				}
				if self.step == 2 && (p.user.is_empty() || p.device.is_empty()) {
					return Err(io::Error::other("表示名と端末名を入力してください。"));
				}
				if self.step == 3 {
					let new = choice(self.h(MODE)) == 0;
					self.job = Some(book::start(move || book::connect(p, new))?);
				} else {
					self.step += 1;
				}
			}
			_ => return Ok(()),
		}
		self.show();
		focus(self.h([SERVICE, MODE, USER, NEXT][self.step]), false);
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** ウィザード内の操作を処理します。登録中はキャンセルを受け付けません */
//------------------------------------------------------------------------------
pub(in crate::win32) fn input(slot: &mut Option<Wizard>, msg: &wm::MSG) -> bool {
	let Some(w) = slot else { return false };
	// SAFETY: 配送対象のトップレベルを取得する
	if msg.hwnd.is_null() || unsafe { wm::GetAncestor(msg.hwnd, wm::GA_ROOT) } != w.frame.handle {
		return false;
	}
	let id = match msg.message {
		frame::COMMAND
			if msg.wParam >> 16 == 0 || msg.wParam >> 16 == wm::CBN_SELCHANGE as usize =>
		{
			msg.wParam & 65535
		}
		wm::WM_KEYDOWN if msg.wParam == 27 => 2,
		wm::WM_KEYDOWN if msg.wParam == 13 => NEXT,
		_ => {
			// SAFETY: 所有中の画面のメッセージだけを一度配送する
			unsafe {
				if wm::IsDialogMessageW(w.frame.handle, msg) == 0 {
					wm::TranslateMessage(msg);
					wm::DispatchMessageW(msg);
				}
			}
			return true;
		}
	};
	if id == 2 && w.job.is_none() {
		*slot = None
	} else if let Err(err) = w.command(id) {
		set(w.h(INFO), &err.to_string())
	}
	true
}

//------------------------------------------------------------------------------
/** 処理の完了を取り出し、成功後だけ編集画面へ移ります */
//------------------------------------------------------------------------------
pub(in crate::win32) fn poll(slot: &mut Option<Wizard>, ui: &mut Screen) {
	let Some(w) = slot else { return };
	if let Some(setup) = take(&mut w.detect) {
		match setup {
			Ok(setup) => {
				let last = setup.last.as_ref();
				let local = |key: &str| std::env::var(key).unwrap_or_default();
				fill(w.h(SERVICE), &PROVIDERS, last.map_or(0, |p| p.provider));
				fill(
					w.h(COLOR),
					&["青", "緑", "赤", "オレンジ", "紫"],
					last.map_or(0, |p| p.color),
				);
				set(
					w.h(USER),
					&last.map_or_else(|| local("USERNAME"), |p| p.user.clone()),
				);
				set(
					w.h(DEVICE),
					&last.map_or_else(|| local("COMPUTERNAME"), |p| p.device.clone()),
				);
				w.setup = Some(setup);
				w.paths();
				w.show();
				if w.quick
					&& let Some(last) = w.setup.as_ref().and_then(|s| s.last.clone())
				{
					// 既存ノートの再表示ではプロファイルを書き換えない
					match book::start(move || book::scan(last, None)) {
						Ok(job) => {
							w.job = Some(job);
							return;
						}
						Err(err) => set(w.h(INFO), &err.to_string()),
					}
				}
				if w.quick {
					w.reveal();
				}
				focus(w.h(SERVICE), false);
			}
			Err(e) => {
				w.reveal();
				set(w.h(INFO), &e.to_string());
			}
		}
	}
	if let Some(result) = take(&mut w.job) {
		match result.and_then(|book| sidebar::open(ui, book)) {
			Ok(()) => *slot = None,
			Err(e) => {
				w.show();
				w.reveal();
				set(w.h(INFO), &e.to_string());
			}
		}
	}
}

//------------------------------------------------------------------------------
/** データ変更を行う時間だけ終了を保留します */
//------------------------------------------------------------------------------
pub(in crate::win32) fn busy(slot: &Option<Wizard>, ui: &Screen) -> bool {
	slot.as_ref().is_some_and(|w| !w.quick && w.job.is_some())
		|| ui
			.editors
			.iter()
			.any(|e| e.win.notes.as_ref().is_some_and(Sidebar::busy))
}

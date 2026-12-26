//------------------------------------------------------------------------------
/*!
 * - ファイル: editor.rs
 * - 概要: 選択したテキストを非同期で編集し、比較表示と検索操作を管理します
 * - バージョン: 01.31.00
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

mod clipboard;

//------------------------------------------------------------------------------
/** UI スレッドでパス一覧を通常テキストとして渡します。転送に失敗した場合はエラーを返します */
//------------------------------------------------------------------------------
pub(super) fn copy_paths(
	owner: windows_sys::Win32::Foundation::HWND,
	text: &str,
) -> std::io::Result<()> {
	write_clipboard_text(owner, text)
}

//------------------------------------------------------------------------------
/** UI スレッドで owner のクリップボードから Unicode 本文を読み、取得できない場合はエラーを返します */
//------------------------------------------------------------------------------
pub(super) fn read_clipboard_text(owner: HWND) -> io::Result<String> {
	clipboard::read(owner).map(|(text, _)| text)
}

//------------------------------------------------------------------------------
/** UI スレッドで owner から text を通常の Unicode テキストとして送り、書き込めない場合はエラーを返します */
//------------------------------------------------------------------------------
pub(super) fn write_clipboard_text(owner: HWND, text: &str) -> io::Result<()> {
	clipboard::write(owner, text, false)
}
mod font;
mod grid;
mod keywords;
mod menu;
mod model;
pub(super) mod notes;
mod print;
mod queries;
mod session;
mod size;
mod storage;
mod symbols;

mod window;

pub(super) use storage::{Document, Revision};

use super::{Screen, frame, keys, wide, workset_dialog};
use session::{Action, ListKind, Reply, View};
use std::{
	io,
	path::PathBuf,
	rc::Rc,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
		mpsc::{self, Receiver, Sender, TryRecvError},
	},
};
use window::{Results, Window, choice, focus, set, text};
use windows_sys::Win32::{
	Foundation::HWND,
	UI::{Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
};

/// 応答キューを遅延なく処理するための値通知です
pub(super) const READY: u32 = wm::WM_APP + 91;

/// 同じ本文上の連続クリックです。時刻は Windows の入力メッセージのミリ秒です
struct Click {
	/// 対象の本文です
	grid: HWND,
	/// 子のクライアント座標です
	pos: (i32, i32),
	/// 最後に押した時刻です
	time: u32,
	/// 次の押下が行選択候補かどうかです
	double: bool,
}

impl Click {
	//------------------------------------------------------------------------------
	/** 同じ本文で Windows の指定時間・距離内に次の押下があったかを判定します */
	//------------------------------------------------------------------------------
	fn follows(&self, h: HWND, time: u32, (x, y): (i32, i32)) -> bool {
		// SAFETY: OS のクリック許容範囲を値で取得する
		unsafe {
			self.grid == h
				&& time.wrapping_sub(self.time) <= kb::GetDoubleClickTime()
				&& (x - self.pos.0).abs() * 2 <= wm::GetSystemMetrics(wm::SM_CXDOUBLECLK)
				&& (y - self.pos.1).abs() * 2 <= wm::GetSystemMetrics(wm::SM_CYDOUBLECLK)
		}
	}
}

/// 親と同じ UI スレッドで入力・表示だけを管理します
pub(super) struct Editor {
	/// 本文の表に重ねる入力欄と編集中のセルです
	cell: Option<notes::table::Inline>,
	/// 新規表を挿入した応答で最初のセルを開くためのページと候補行です
	new_table: Option<(PathBuf, usize, String)>,
	/// 結果画面を所有者より先に閉じます
	results: Option<Results>,
	/// 編集画面と子です
	win: Window,
	/// この編集画面だけに適用する印刷文字サイズの選択位置です
	print_size: usize,
	/// 一画面だけを複数の描画先と共有します
	view: Rc<View>,
	/// 操作を順に送る専用の通信路です
	tx: Sender<Action>,
	/// この画面の応答だけを受け取ります
	rx: Receiver<Reply>,
	/// 処理未完了の依頼数です
	pending: usize,
	/// 貼り付け内容確定まで入力順を維持します
	cutting: bool,
	/// 走査の中断要求です
	stop: Arc<AtomicBool>,
	/// サロゲートペアの上位です
	high: Option<u16>,
	/// ドラッグ中の矩形指定です
	drag: Option<bool>,
	/// 次のクリックと照合する位置です
	click: Option<Click>,
	/// 再描画を待つ間に変化した最後の行数・桁数です
	next_size: Option<(usize, usize)>,
	/// アクティブ側の指定です
	side: usize,
}

impl Drop for Editor {
	//------------------------------------------------------------------------------
	/** 終了待ちをせずに長い検索の中止を要求します */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		self.stop.store(true, Ordering::Relaxed);
	}
}

//------------------------------------------------------------------------------
/** 起動時に左右の順を確定します。同じ文書構成は再利用し、新規起動失敗時も他の編集画面を保持します */
//------------------------------------------------------------------------------
pub(super) fn open(ui: &mut Screen, paths: Vec<PathBuf>) -> io::Result<()> {
	open_index(ui, paths).map(|_| ())
}

//------------------------------------------------------------------------------
/** 同じ文書を再利用し、移動先の画面番号を返します。作成失敗時は既存画面を保持します */
//------------------------------------------------------------------------------
fn open_index(ui: &mut Screen, paths: Vec<PathBuf>) -> io::Result<usize> {
	// 同じ順序で開いた文書の組を再利用し、編集中の内容や選択を保つ
	if let Some(index) = ui.editors.iter().position(|e| {
		// 初回読込中の側は起動時のパス、Grep などで移動した側は現在のパスで照合する
		e.win
			.paths
			.iter()
			.enumerate()
			.map(|(i, path)| e.view.pages.get(i).map_or(path, |p| &p.path))
			.eq(paths.iter())
	}) {
		let e = &ui.editors[index];
		// SAFETY: 既存画面のハンドルを所有する UI スレッドで復元と前面表示を行う
		unsafe {
			// 最小化されている画面は入力先が見える状態に戻す
			if wm::IsIconic(e.win.frame.handle) != 0 {
				wm::ShowWindow(e.win.frame.handle, wm::SW_RESTORE);
			}
			wm::SetForegroundWindow(e.win.frame.handle);
		}
		focus(e.win.h(e.side), false);
		return Ok(index);
	}
	// 単独編集と左右比較以外の組み合わせを画面の作成前に退ける
	if !(1..=2).contains(&paths.len()) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let win = Window::new(ui, paths.clone())?;
	let show = size::restore(&ui.frame, &win.frame, ui.editor_size, ui.editors.len())?;
	let (tx, requests) = mpsc::channel();
	let (responses, rx) = mpsc::sync_channel(2);
	let stop = Arc::new(AtomicBool::new(false));
	let token = stop.clone();
	let hwnd = win.frame.handle as usize;
	let labels = win.t;
	std::thread::Builder::new()
		.name("hayate-editor".into())
		.spawn(move || session::run(paths, labels, requests, responses, token, hwnd))?;
	let mut e = Editor {
		results: None,
		win,
		print_size: menu::DEFAULT_SIZE,
		view: Rc::default(),
		tx,
		rx,
		pending: 0,
		cutting: false,
		stop,
		high: None,
		drag: None,
		click: None,
		cell: None,
		new_table: None,
		next_size: None,
		side: 0,
	};
	e.resize();
	e.send(Action::Reload(0));
	// 比較編集では右側も読み込み、最初の操作対象を左側に戻す
	if e.win.count == 2 {
		e.send(Action::Side(1));
		e.send(Action::Reload(0));
		e.send(Action::Side(0));
	}
	// SAFETY: 所有者と同じスレッドで作成した編集画面を表示する
	unsafe {
		wm::ShowWindow(e.win.frame.handle, show);
		wm::SetForegroundWindow(e.win.frame.handle);
	}
	focus(e.win.h(0), false);
	ui.editors.push(e);
	Ok(ui.editors.len() - 1)
}

//------------------------------------------------------------------------------
/** 同一画面内では該当側へ移動し、別文書は元の編集と一覧を残して開きます */
//------------------------------------------------------------------------------
fn navigate(ui: &mut Screen, index: usize, path: PathBuf, row: usize) {
	let e = &mut ui.editors[index];
	// 左右どちらかで開いている移動先には未保存の内容を保ったまま移る
	if e.view.pages.iter().any(|page| page.path == path) {
		e.send(Action::Hit(path, row));
		return;
	}
	match open_index(ui, vec![path]) {
		Ok(target) => ui.editors[target].send(Action::Jump(row)),
		Err(err) => set(ui.editors[index].win.h(12), &err.to_string()),
	}
}

//------------------------------------------------------------------------------
/** 処理中は中止可能な走査にだけ停止を要求し、画面と未保存内容を残します */
//------------------------------------------------------------------------------
fn idle(e: &Editor) -> bool {
	// 本文の操作と書体設定の保存が両方終わるまで画面を保持する
	if e.win.notes.as_ref().is_some_and(notes::Sidebar::busy) {
		return false;
	}
	if e.pending == 0 && !e.win.font.is_saving() {
		return true;
	}
	e.stop.store(true, Ordering::Relaxed);
	set(e.win.h(12), e.win.t.ed_run);
	false
}

//------------------------------------------------------------------------------
/** 変更のある文書を示し、確認中だけ各編集画面の入力を止めます。失敗時は破棄しません */
//------------------------------------------------------------------------------
fn confirm(ui: &Screen, e: &Editor) -> bool {
	let mut message = e.win.t.hex_discard.to_string();
	// 破棄の対象が分かるよう未保存の文書のパスを全て列挙する
	for page in e.view.pages.iter().filter(|p| p.dirty) {
		message.push_str(&format!("\n{}", page.path.display()));
	}
	// 変更のない画面は破棄を尋ねずに閉じられる
	if message == e.win.t.hex_discard {
		return true;
	}
	let mut disabled = Vec::new();
	// 破棄確認中に別の編集画面から新しい変更を加えられないようにする
	for other in &ui.editors {
		// 各編集画面に属する検索欄や結果一覧も含めて操作を止める
		for h in other.frames() {
			// SAFETY: 同じ UI スレッドが所有する画面を確認終了まで保持する
			if unsafe { kb::EnableWindow(h, 0) } == 0 {
				disabled.push(h);
			}
		}
	}
	let accepted = workset_dialog::question(ui, e.win.t.editor_title, &message);
	// 確認前から無効だった画面を除き、操作を止めた画面を全て戻す
	for h in disabled {
		// SAFETY: この確認で無効にした画面だけを元に戻す
		unsafe {
			kb::EnableWindow(h, 1);
		}
	}
	// 取消や確認失敗の後は元の編集位置から作業を続けられるようにする
	if !matches!(accepted, Ok(true)) {
		focus(e.win.h(e.side), false);
		return false;
	}
	true
}

//------------------------------------------------------------------------------
/** 全画面の完了と破棄許可を確認します。途中で取り消しても各文書を残します */
//------------------------------------------------------------------------------
pub(super) fn can_close(ui: &mut Screen) -> bool {
	for e in &mut ui.editors {
		notes::table::finish(e);
	}
	poll(ui);
	// 一画面でも処理中か破棄の同意がなければ全ての編集画面を残す
	if !ui.editors.iter().all(idle) || !ui.editors.iter().rev().all(|e| confirm(ui, e)) {
		return false;
	}
	// 最後の編集画面から次回用の寸法を取得し、失敗時は前回値を保つ
	if let Some(e) = ui.editors.last() {
		ui.editor_size = super::window_size(&e.win.frame).or(ui.editor_size);
	}
	true
}

//------------------------------------------------------------------------------
/** タイマーから各画面の応答を回収します */
//------------------------------------------------------------------------------
pub(super) fn poll(ui: &mut Screen) {
	// 応答を持つ画面が複数あっても、タイマーの一巡で全画面を確認する
	for index in 0..ui.editors.len() {
		poll_one(ui, index);
		notes::sidebar::tree::one::poll(ui, index);
		notes::sidebar::poll(&mut ui.editors[index]);
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで有効な添字の画面だけを更新し、保存先を表示中の一覧へ反映します */
//------------------------------------------------------------------------------
pub(super) fn poll_one(ui: &mut Screen, index: usize) {
	let e = &mut ui.editors[index];
	let mut folders = vec![];
	let mut destination = None;
	let mut attachments = Vec::new();
	let mut last = None;
	let mut reading = None;
	let mut progress_changed = false;
	let mut wrap_request = None;
	// 受信箱が空か切断されるまで届いた応答だけを取り出し、UI を待たせない
	loop {
		let reply = match e.rx.try_recv() {
			Ok(reply) => reply,
			Err(TryRecvError::Empty) => break,
			Err(TryRecvError::Disconnected) if e.pending == 0 => {
				progress_changed = true;
				reading = None;
				break;
			}
			Err(TryRecvError::Disconnected) => {
				e.pending = 0;
				e.cutting = false;
				last = Some(e.win.t.ed_bad.to_owned());
				reading = None;
				break;
			}
		};
		// 印刷ワーカーは確認に応じるまで同じ文書を保持する。完了応答は別に届く
		if let Some(request) = reply.wrap_request {
			wrap_request = Some(request);
			break;
		}
		// 同じキューに届く最後の状態だけを表示し、完了応答だけで待機数を減らす
		progress_changed = true;
		reading = reply.reading;
		// 進捗通知だけでは要求が完了していないので待機数を維持する
		if reading.is_some() {
			continue;
		}
		// 追加の構文色は新しい操作の完了に数えず、再描画だけに使う
		if reply.recolor {
			// 同じワーカーの FIFO なので後続操作が未完了なら、この追加描画は既に古い
			if e.pending == 0 {
				e.view = Rc::new(reply.view);
				e.win.redraw(&e.view);
				// 配色だけの更新では既存の案内を消さない
				if !reply.notice.is_empty() {
					set(e.win.h(12), &reply.notice);
				}
			}
			continue;
		}
		e.pending -= 1 + reply.merged;
		let mut notice = reply.notice;
		// 本文側での選択の取得が済んでから検索画面を開く
		if let Some(word) = reply.query {
			// 検索に使える選択がないときは以前の検索語と配色を残す
			if !word.is_empty() {
				set(e.win.h(2), &word);
				let color = reply
					.view
					.marks
					.iter()
					.find(|(s, _)| s == &word)
					.map_or(0, |(_, i)| i + 1);
				// SAFETY: 既存語の配色を維持し、新規語だけを自動配色にする
				unsafe {
					wm::SendMessageW(e.win.h(16), wm::CB_SETCURSEL, color, 0);
				}
			}
			e.win.prompt(2);
		}
		// 編集画面の更新後に保存先の一覧も照合できるよう控える
		if let Some(folder) = reply.saved {
			folders.push(folder);
		}
		attachments.extend(reply.attachment);
		// 切り取りではクリップボードへの転送に成功してから本文を削除する
		if let Some((s, rect, cut)) = reply.clip {
			match clipboard::write(e.win.frame.handle, &s, rect) {
				Ok(()) if cut => e.send(Action::Insert(String::new(), false)),
				Ok(()) => notice = "✓ Ctrl+C".into(),
				Err(err) => notice = format!("{} ({err})", e.win.t.ed_bad),
			}
		}
		// 検索の種類と候補数で案内、直接移動、一覧表示を選ぶ
		if let Some((kind, mut hits)) = reply.hits {
			// 候補がない場合は移動せず、検索条件とともに結果を知らせる
			if hits.is_empty() {
				notice = format!("{}  {notice}", e.win.t.ed_missing);
			// 定義が一件に絞れた場合は一覧での選択を省く
			} else if kind == ListKind::Definition && hits.len() == 1 {
				let hit = hits.remove(0);
				destination = Some((hit.path, hit.row));
			} else {
				match Results::new(&e.win, kind, hits) {
					Ok(res) => e.results = Some(res),
					Err(err) => notice = err.to_string(),
				}
			}
		}
		// ワーカーが反映したタブ幅に合わせて該当メニューの印を更新する
		if reply.view.tab != e.view.tab
			&& let Some(index) = [2, 4, 8].iter().position(|n| *n == reply.view.tab)
		{
			menu::tab(e.win.frame.handle, 40 + index);
		}
		// 強調する語や配色が変わったときだけ候補一覧を更新する
		if e.view.marks != reply.view.marks {
			queries::update(e.win.h(2), &reply.view.marks);
		}
		e.view = Rc::new(reply.view);
		// 同時に届いた空の通知で直前の結果やエラーを消さない
		if !notice.is_empty() || last.is_none() {
			last = Some(notice);
		}
	}
	// 進捗や完了を受け取ったときにパス欄と進捗表示を切り替える
	if progress_changed || last.is_some() {
		// 古い表示位置の解析中に次の操作が届いた場合、途中通知は表示しない
		if e.pending != 0
			&& reading
				.as_ref()
				.is_some_and(|r| r.phase == session::Phase::Syntax)
		{
			reading = None;
		}
		e.win.reading(reading.as_ref());
	}
	// 複数の完了通知をまとめ、最後の表示状態を一度だけ反映する
	if let Some(notice) = last {
		// 処理が残る間は切り取りや中止要求の状態を維持する
		if e.pending == 0 {
			// 前面の比較画面で有効な編集側が変わったときだけフォーカスを移す
			if e.side != e.view.active && e.view.active < e.win.count && e.win.active() {
				focus(e.win.h(e.view.active), false);
			}
			e.cutting = false;
			e.side = e.view.active;
			e.stop.store(false, Ordering::Relaxed);
		}
		e.win.refresh(&e.view, &notice);
		notes::table::refresh(e);
	}
	// 処理中に重なったサイズ変更は直近の寸法だけを空き次第送る
	if e.pending == 0
		&& let Some((rows, cols)) = e.next_size.take()
	{
		e.send(Action::Size(
			rows,
			cols,
			grid::units(e.win.h(0), e.win.frame.px),
		));
	}
	// 本文の表示更新と重ならない時点で書体変更後の行数を計算し直す
	if e.pending == 0 {
		match e.win.poll_font() {
			Ok(true) => e.resize(),
			Ok(false) => {}
			Err(err) => set(e.win.h(12), &err.to_string()),
		}
	}
	// 編集画面の排他的な借用を終えてから印刷前の確認を開く
	if let Some((points, answer)) = wrap_request {
		let owner = e.win.frame.handle;
		let labels = e.win.t;
		let title = format!(
			"{} ({} pt)",
			labels.viewer_print.trim_end_matches('…'),
			points
		);
		let result = workset_dialog::question_for(ui, owner, &title, labels.ed_print_wrap);
		let _ = answer.send(result);
	}
	// 応答の反映を終えてから別の編集画面を開き得る移動を行う
	if let Some((path, row)) = destination {
		navigate(ui, index, path, row);
	}
	// 編集画面の追加で借用中の一覧が変わらないよう、応答回収後に開く
	for (path, kind) in attachments {
		use super::activate::Handler;
		let result = match kind {
			Handler::Html => super::html_editor::open(ui, path),
			Handler::Markdown => super::markdown::open(ui, path),
			Handler::Pdf => super::pdf_viewer::open(ui, path),
			Handler::Media => super::media::open(ui, &path),
			Handler::Archive => super::archive_dialog::open(ui, &path),
			_ => open(ui, vec![path]),
		};
		if let Err(err) = result {
			set(ui.editors[index].win.h(12), &err.to_string());
		}
	}
	// 今回の保存先を順に照合し、表示中のファイル一覧にも反映する
	for folder in folders {
		let _ = super::reconcile(ui, Some(&folder), None);
	}
}

//------------------------------------------------------------------------------
/** 画面の親子関係を調べます */
//------------------------------------------------------------------------------
fn belongs(hwnd: HWND, h: HWND) -> bool {
	// SAFETY: 同じスレッドの親子関係だけを照会する
	hwnd == h || unsafe { wm::IsChild(hwnd, h) } != 0
}

//------------------------------------------------------------------------------
/** OS の枠操作を主ループへ渡し、サイズ変更中も画面の所有権を同期通知へ貸せるようにします */
//------------------------------------------------------------------------------
pub(super) fn native_loop(ui: &Screen, msg: &wm::MSG) -> bool {
	ui.editors.iter().any(|e| {
		matches!(
			msg.message,
			wm::WM_NCLBUTTONDOWN | wm::WM_NCLBUTTONDBLCLK | wm::WM_SYSCOMMAND | wm::WM_SYSKEYDOWN
		) && belongs(e.win.frame.handle, msg.hwnd)
			&& !matches!(
				msg.wParam as u16,
				kb::VK_LEFT | kb::VK_RIGHT | kb::VK_UP | kb::VK_DOWN | kb::VK_F10
			)
	})
}

//------------------------------------------------------------------------------
/** UI スレッドでノート本文宛てのドロップだけを消費します。ページ切替中や不正な入力では文書を変更しません */
//------------------------------------------------------------------------------
pub(super) fn drop_notes(
	ui: &mut Screen,
	h: HWND,
	y: i32,
	files: &super::drag_copy::Files,
) -> bool {
	let Some(e) = ui
		.editors
		.iter_mut()
		.find(|e| e.win.notes.is_some() && e.win.h(0) == h)
	else {
		return false;
	};
	if e.pending != 0 || e.cutting || e.win.notes.as_ref().is_some_and(notes::Sidebar::busy) {
		set(
			e.win.h(12),
			"処理中です。完了後にもう一度ドロップしてください。",
		);
		return true;
	}
	let Some((row, _)) = grid::point(h, (y as isize) << 16, false) else {
		return true;
	};
	let Some(paths) = files.paths().filter(|paths| paths.len() <= 256) else {
		set(
			e.win.h(12),
			"添付するファイルを選択してください（最大256件）。",
		);
		return true;
	};
	notes::table::finish(e);
	e.click = None;
	focus(h, false);
	e.send(Action::NoteDrop(row, paths));
	true
}

//------------------------------------------------------------------------------
/** UI スレッドでノート画像への二度目の押下だけを編集用の画素に変換します */
//------------------------------------------------------------------------------
pub(super) fn note_edit(ui: &mut Screen, msg: &wm::MSG) -> Option<(i32, i32, Vec<u8>)> {
	let e = ui
		.editors
		.iter_mut()
		.find(|e| e.win.notes.is_some() && e.win.h(0) == msg.hwnd && !e.cutting)?;
	let pos = (msg.lParam as i16 as i32, (msg.lParam >> 16) as i16 as i32);
	if msg.message != wm::WM_LBUTTONDBLCLK
		&& !e
			.click
			.as_ref()
			.is_some_and(|c| c.follows(msg.hwnd, msg.time, pos))
	{
		return None;
	}
	let (row, i) = grid::picture_at(msg.hwnd, msg.lParam)?;
	let data = e.view.pictures.get(i)?.pixels();
	e.click = None;
	e.send(Action::Select(0, (row, 0), true));
	Some(data)
}

//------------------------------------------------------------------------------
/** 編集画面のキーをファイラー側へ渡さず、閉じる前に未保存の変更を確認します */
//------------------------------------------------------------------------------
pub(super) fn input(ui: &mut Screen, msg: &wm::MSG) -> bool {
	// 編集画面がないときやスレッド宛ての通知は主画面の処理に任せる
	if ui.editors.is_empty() || msg.hwnd.is_null() {
		return false;
	}
	// SAFETY: 入力先が属する最上位の画面を値として取得する。所有者は辿らない
	let root = unsafe { wm::GetAncestor(msg.hwnd, wm::GA_ROOT) };
	// 補助画面も含めて所有元を照合し、他の画面の入力を取り込まない
	let Some(index) = ui
		.editors
		.iter()
		.position(|e| e.frames().any(|h| h == root))
	else {
		return false;
	};
	if ui.editors[index].win.notes.is_some() && grid::resize_picture(&mut ui.editors[index], msg) {
		return true;
	}
	if notes::table::input(ui, index, msg) || notes::sidebar::tree::input(ui, index, msg) {
		return true;
	}
	let e = &mut ui.editors[index];
	// 検索結果の操作を本文のショートカットとして解釈しない
	if e.results.as_ref().is_some_and(|r| r.frame.handle == root) {
		// 結果一覧で候補を確定した場合だけ該当文書と行へ移る
		if let Some((path, row)) = e.result_input(msg) {
			navigate(ui, index, path, row);
		}
		return true;
	}
	// 検索と行移動の各画面を調べ、該当する画面でだけ入力を処理する
	for popup in [e.win.find.handle, e.win.jump.handle] {
		// 入力先の画面に配送したキーを本文へ重ねて送らない
		if popup == root {
			e.prompt_input(popup, msg);
			return true;
		}
	}
	// ワーカーからの通知では該当する画面の進捗と完了結果だけを回収する
	if notes::sidebar::input(e, msg) {
		return true;
	}
	if msg.message == READY {
		poll_one(ui, index);
	// 閉じる要求では破棄の確認前に届いている変更を反映する
	} else if e.handle(msg) {
		poll_one(ui, index);
		let e = &ui.editors[index];
		// 処理完了と破棄の許可を確認した画面だけを閉じる
		if idle(e) && confirm(ui, e) {
			ui.editor_size = super::window_size(&e.win.frame).or(ui.editor_size);
			ui.editors.remove(index);
		}
	}
	true
}

//------------------------------------------------------------------------------
/** 未処理の入力は Windows の標準コントロールへ渡します */
//------------------------------------------------------------------------------
fn dispatch(msg: &wm::MSG) {
	// SAFETY: 対象画面を所有する UI スレッドでメッセージを一度だけ配送する
	unsafe {
		wm::TranslateMessage(msg);
		wm::DispatchMessageW(msg);
	}
}

impl Editor {
	//------------------------------------------------------------------------------
	/** ノート本文ではファイル、文字、画像の順に貼り付けます。取得失敗時は本文を変えません */
	//------------------------------------------------------------------------------
	fn paste(&self, shift: bool) -> io::Result<Action> {
		let owner = self.win.frame.handle;
		if self.win.notes.is_some() {
			return notes::picture::Clip::read(owner)
				.map(|clip| clip.action(shift || window::checked(self.win.h(28))));
		}
		match clipboard::read(owner) {
			Ok((text, rect)) => Ok(Action::Insert(
				text,
				rect || shift || window::checked(self.win.h(28)),
			)),
			Err(err) => Err(err),
		}
	}

	//------------------------------------------------------------------------------
	/** この文書の入力を受け取る本体と補助画面を列挙します */
	//------------------------------------------------------------------------------
	fn frames(&self) -> impl Iterator<Item = HWND> {
		[
			self.win.frame.handle,
			self.win.find.handle,
			self.win.jump.handle,
		]
		.into_iter()
		.chain(self.results.as_ref().map(|r| r.frame.handle))
	}
	//------------------------------------------------------------------------------
	/** 同期通知が編集画面本体へ届いた場合だけ真を返します */
	//------------------------------------------------------------------------------
	pub(super) fn owns_frame(&self, h: HWND) -> bool {
		self.win.frame.handle == h
	}
	//------------------------------------------------------------------------------
	/** 操作を受信箱に送ります。切断時は画面を維持して失敗を表示します */
	//------------------------------------------------------------------------------
	fn send(&mut self, action: Action) {
		if let Some(notes) = self.win.notes.as_mut() {
			notes.activity(&action);
		}

		// 走査などに時間がかかる操作では完了を待たず開始を知らせる
		if matches!(action, Action::Print(..)) {
			set(self.win.h(12), self.win.t.viewer_printing);
		} else if matches!(
			action,
			Action::Outline
				| Action::NoteDrop(..)
				| Action::Lookup(_)
				| Action::Grep(..)
				| Action::Save
				| Action::Reload(_)
				| Action::Find(..)
				| Action::Previous(..)
		) {
			set(self.win.h(12), self.win.t.ed_run);
		}
		// 送信が成立した操作だけを待機数に含め、切断時の永久待ちを防ぐ
		if self.tx.send(action).is_ok() {
			self.pending += 1;
		} else {
			set(self.win.h(12), self.win.t.ed_bad);
		}
	}
	//------------------------------------------------------------------------------
	/** 左右の共通表示サイズを更新します */
	//------------------------------------------------------------------------------
	pub(super) fn resize(&mut self) {
		match self.win.arrange() {
			Ok(size) if self.pending > 0 => self.next_size = Some(size),
			Ok((r, c)) => self.send(Action::Size(
				r,
				c,
				grid::units(self.win.h(0), self.win.frame.px),
			)),
			Err(e) => set(self.win.h(12), &e.to_string()),
		}
	}
	//------------------------------------------------------------------------------
	/** 定義と使用箇所は一覧を残し、移動先を親に返します。Grep だけは移動時に閉じます */
	//------------------------------------------------------------------------------
	fn result_input(&mut self, msg: &wm::MSG) -> Option<(PathBuf, usize)> {
		let res = self.results.as_mut()?;
		let key = msg.message == wm::WM_KEYDOWN;
		// 操作通知に限って下位ワードを取り出し、キーコードとの混同を防ぐ
		let id = if msg.message == frame::COMMAND {
			msg.wParam & 65535
		} else {
			0
		};
		// 取消と Esc は編集画面を残し、結果一覧だけを閉じる
		if id == 2 || id == 1554 || key && msg.wParam == kb::VK_ESCAPE as usize {
			self.results = None;
		// 前の千件へ戻るときは先頭より前に移動しない
		} else if id == 1551 {
			res.page(res.start.saturating_sub(1000));
		// 次の千件へ進み、表示範囲を一覧側で調整する
		} else if id == 1552 {
			res.page(res.start + 1000);
		// 移動ボタン、Enter、ダブルクリックで同じ候補を確定する
		} else if id == 1553
			|| key && msg.wParam == kb::VK_RETURN as usize
			|| id == 1550 && msg.wParam >> 16 == wm::LBN_DBLCLK as usize
		{
			// SAFETY: 同期照会で現在のページ内の選択番号だけを取得する
			let index = unsafe { wm::SendMessageW(res.list, wm::LB_GETCURSEL, 0, 0) };
			// 未選択や範囲外の番号では移動先を作らない
			if index >= 0
				&& let Some(hit) = res.hits.get(res.start + index as usize)
			{
				let action = Action::Hit(hit.path.clone(), hit.row);
				// 定義と使用箇所への移動は別画面も開ける親に任せる
				if matches!(res.kind, ListKind::Definition | ListKind::References) {
					return Some((hit.path.clone(), hit.row));
				}
				// 関数一覧は移動後も次の候補を選べるように残す
				if res.kind == ListKind::Outline {
					focus(res.list, false);
				} else {
					self.results = None;
				}
				self.send(action);
			}
		} else {
			dispatch(msg);
			return None;
		}
		// 一覧を閉じた場合に限り、元の編集面へ入力を戻す
		if self.results.is_none() {
			focus(self.win.h(self.side), false);
		}
		None
	}
	//------------------------------------------------------------------------------
	/** 入力画面の確定・取消とキー移動を処理し、未確定の変換は編集欄に任せます */
	//------------------------------------------------------------------------------
	fn prompt_input(&mut self, popup: HWND, msg: &wm::MSG) {
		let jump = popup == self.win.jump.handle;
		let query = self.win.h(2);
		let in_query = belongs(query, msg.hwnd);
		// 強調中の語を選んだら登録済みの配色も検索欄へ戻す
		if msg.message == frame::COMMAND
			&& msg.wParam == 1502 | ((wm::CBN_SELCHANGE as usize) << 16)
		{
			queries::choose(query, self.win.h(16));
			return;
		}
		let id = match msg.message {
			frame::COMMAND if msg.wParam >> 16 == 0 => msg.wParam,
			wm::WM_KEYDOWN if !super::rename::composing(msg.hwnd) => {
				// 展開中の候補を選ぶキー操作はコンボボックス自身に渡す
				if (in_query || msg.hwnd == self.win.h(16))
					// SAFETY: 同じ画面の検索語欄か色選択欄に対し、展開状態だけを照会する
					&& unsafe {
						wm::SendMessageW(
							// 検索語の入力部分から届いたキーでも親コンボの展開状態を調べる
							if in_query { query } else { msg.hwnd },
							wm::CB_GETDROPPEDSTATE,
							0,
							0,
						)
					} != 0
				{
					return dispatch(msg);
				}
				let key = keys::pressed(msg.wParam);
				match key.code {
					kb::VK_ESCAPE => 2,
					kb::VK_TAB => {
						// SAFETY: フォーカス移動だけを同じスレッドのダイアログ処理に任せる
						unsafe {
							wm::IsDialogMessageW(popup, msg);
						}
						return;
					}
					kb::VK_RETURN if jump => 1,
					kb::VK_RETURN if msg.hwnd == self.win.h(3) => 1505,
					kb::VK_RETURN if in_query => 1504,
					kb::VK_RETURN => {
						// SAFETY: この画面に属する子の整数 ID だけを取得する
						unsafe { wm::GetDlgCtrlID(msg.hwnd) as usize }
					}
					kb::VK_F1 => 1536,
					kb::VK_F2 => 1504,
					0x46 | 0x48 if key.ctrl => {
						// 検索画面を開いたまま検索語と置換先の入力を切り替える
						return self.win.prompt(if key.code == 0x46 { 2 } else { 3 });
					}
					_ => return dispatch(msg),
				}
			}
			_ => return dispatch(msg),
		};
		// 取消と行移動の確定では補助画面を閉じて本文に戻る
		if id == 2 || jump && id == 1 {
			// 取消時は入力された行番号を使わない
			if id == 1 {
				// 1 から始まる行番号に変換できなければ、欄を選択して再入力を待つ
				let Some(row) = text(self.win.h(8))
					.parse::<usize>()
					.ok()
					.and_then(|r| r.checked_sub(1))
				else {
					return focus(self.win.h(8), true);
				};
				self.send(Action::Jump(row));
			}
			// SAFETY: 入力内容を次回まで残し、所有者にフォーカスを戻す
			unsafe {
				wm::ShowWindow(popup, wm::SW_HIDE);
				wm::SetForegroundWindow(self.win.frame.handle);
			}
			focus(self.win.h(self.side), false);
		// 切り取り中は検索や置換で対象範囲が変わるのを防ぐ
		} else if matches!(id, 1504..=1506 | 1511 | 1517 | 1536) && !self.cutting {
			self.command(id - window::BASE);
		}
	}
	//------------------------------------------------------------------------------
	/** ボタン操作を処理します。入力欄の変更通知は編集操作にしません */
	//------------------------------------------------------------------------------
	fn command(&mut self, id: usize) {
		let action = match id {
			4..=6 | 11 | 36 if text(self.win.h(2)).is_empty() => return self.win.prompt(2),
			36 => Action::Previous(text(self.win.h(2)), choice(self.win.h(16))),
			4..=6 => Action::Find(
				text(self.win.h(2)),
				(id != 4).then(|| text(self.win.h(3))),
				id == 6,
				choice(self.win.h(16)),
			),
			7 => Action::Save,
			menu::PRINT => {
				// ダイアログの取消では要求を送らず、編集中の表示と履歴を保つ
				match print::Printer::choose(self.win.frame.handle) {
					Ok(Some(printer)) => Action::Print(printer, menu::POINTS[self.print_size]),
					Ok(None) => return,
					Err(err) => {
						return set(self.win.h(12), &format!("{} ({err})", self.win.t.ed_bad));
					}
				}
			}
			id if (menu::SIZE_BASE..menu::SIZE_BASE + menu::POINTS.len()).contains(&id) => {
				self.print_size = id - menu::SIZE_BASE;
				menu::print_size(self.win.frame.handle, self.print_size);
				return;
			}
			9 => return self.win.prompt(8),
			10 => Action::Outline,
			37 => Action::MatchPair,
			38 | 39 => Action::Lookup(id == 38),
			11 => Action::Grep(text(self.win.h(2)), choice(self.win.h(16))),
			40..=42 => Action::Tab([2, 4, 8][id - 40]),
			14 | 28 => {
				let on = self.win.toggle(id);
				// 矩形選択の切り替えだけは編集側にも送り、選択の伸ばし方を変える
				if id == 28 {
					self.send(Action::BoxMode(on));
				}
				self.win.refresh(&self.view, "");
				focus(self.win.h(self.side), false);
				return;
			}
			17 => Action::Clear,
			30 => Action::Query,
			31 => {
				match self.win.choose_font() {
					Ok(true) => self.resize(),
					Ok(false) => {}
					Err(e) => set(self.win.h(12), &e.to_string()),
				}
				focus(self.win.h(self.side), false);
				return;
			}
			32 | 33 => {
				self.cutting = id == 33;
				Action::Copy(self.cutting)
			}
			34 => match self.paste(false) {
				Ok(action) => action,
				Err(e) => return set(self.win.h(12), &e.to_string()),
			},
			35 => Action::All,
			60..=66 => Action::Reload(id - 60),
			19 | 20 => Action::History(id == 20),
			23 => {
				// 処理中の要求だけを止め、次の操作に中止指示を持ち越さない
				if self.pending != 0 {
					self.stop.store(true, Ordering::Relaxed);
					focus(self.win.h(self.side), false);
				}
				return;
			}
			24 | 25 => Action::Merge(id - 24),
			_ => return,
		};
		// 検索や置換を続けるときは入力欄にフォーカスを残す
		if !matches!(id, 4..=6 | 11 | 17 | 36) {
			focus(self.win.h(self.side), false);
		}
		self.send(action);
	}
	//------------------------------------------------------------------------------
	/** UTF-16 入力を文字単位に復元し、未確定の上位サロゲートは保持します */
	//------------------------------------------------------------------------------
	fn character(&mut self, unit: u16) {
		// 上位サロゲートは次の入力と組み合わせるまで本文に送らない
		if (0xd800..=0xdbff).contains(&unit) {
			self.high = Some(unit);
			return;
		}
		let text = match unit {
			9 => return self.send(Action::Indent(false)),
			13 => "\n".into(),
			0..=31 | 127 => return,
			_ => {
				let data: Vec<_> = self.high.take().into_iter().chain([unit]).collect();
				// 不正な組み合わせは置換文字として本文に残さない
				let Ok(s) = String::from_utf16(&data) else {
					return;
				};
				s
			}
		};
		self.send(Action::Insert(text, false));
	}
	//------------------------------------------------------------------------------
	/** 編集面の通常キーとアクセラレータを処理します */
	//------------------------------------------------------------------------------
	fn key(&mut self, msg: &wm::MSG, grid: bool) -> bool {
		let key = keys::pressed(msg.wParam);
		// Ctrl との組み合わせを通常の文字やカーソル操作から分ける
		if key.ctrl {
			match key.code {
				0x46 => self.command(30),
				0x48 => self.win.prompt(3),
				0x47 => self.win.prompt(8),
				0x53 => self.command(7),
				0x50 => self.command(menu::PRINT),
				0x4f => self.command(10),
				kb::VK_A if !key.alt && !key.shift => self.command(35),
				0x43 | 0x58 if grid => {
					self.cutting = key.code == 0x58;
					self.send(Action::Copy(self.cutting));
				}
				0x56 if grid => match self.paste(key.shift) {
					Ok(action) => self.send(action),
					Err(e) => set(self.win.h(12), &e.to_string()),
				},
				0x5a | 0x59 if grid => self.send(Action::History(key.code == 0x59)),
				kb::VK_HOME | kb::VK_END if grid => self.send(Action::Move(
					key.code,
					true,
					key.shift,
					window::checked(self.win.h(28)),
				)),
				_ => dispatch(msg),
			}
			return false;
		}
		match key.code {
			kb::VK_ESCAPE if window::checked(self.win.h(28)) => self.command(28),
			kb::VK_ESCAPE if grid => return true,
			kb::VK_ESCAPE => focus(self.win.h(self.side), false),

			kb::VK_F10 if key.shift || key.alt => dispatch(msg),
			kb::VK_F1..=kb::VK_F10 => {
				let id = menu::KEYS[(key.code - kb::VK_F1) as usize];
				// 長押しによるモードの反転や同じ移動要求の繰り返しを防ぐ
				if !matches!(id, 14 | 28 | 37..=39) || msg.lParam & (1 << 30) == 0 {
					self.command(id);
				}
			}
			kb::VK_LEFT
			| kb::VK_RIGHT
			| kb::VK_UP
			| kb::VK_DOWN
			| kb::VK_HOME
			| kb::VK_END
			| kb::VK_PRIOR
			| kb::VK_NEXT
				if grid =>
			{
				self.send(Action::Move(
					key.code,
					false,
					key.shift,
					key.alt || window::checked(self.win.h(28)),
				))
			}
			kb::VK_DELETE | kb::VK_BACK if grid => {
				self.send(Action::Delete(key.code == kb::VK_BACK))
			}
			kb::VK_TAB if grid => self.send(Action::Indent(key.shift)),
			kb::VK_RETURN if grid => self.character(13),
			_ => dispatch(msg),
		}
		false
	}
	//------------------------------------------------------------------------------
	/** UI スレッドでメッセージを振り分け、閉じる操作だけを所有側へ返します */
	//------------------------------------------------------------------------------
	fn handle(&mut self, msg: &wm::MSG) -> bool {
		let id = msg.wParam & 0xffff;
		// 別の操作を挟んだクリックを単語や行の連続選択に使わない
		if matches!(
			msg.message,
			wm::WM_KEYDOWN | wm::WM_MOUSEWHEEL | grid::SCROLL | frame::COMMAND | wm::WM_RBUTTONDOWN
		) {
			self.click = None;
		}
		let pane = (0..self.win.count).find(|i| self.win.h(*i) == msg.hwnd);
		// 画面の破棄は処理完了と未保存の確認を行う所有元に任せる
		if msg.message == frame::COMMAND && id == 2 {
			return true;
		}
		// 切り取り先への転送が終わるまで本文や選択を変更する操作を止める
		if self.cutting
			&& matches!(
				msg.message,
				frame::COMMAND
					| wm::WM_SYSKEYDOWN
					| wm::WM_KEYDOWN
					| wm::WM_CHAR
					| wm::WM_CUT
					| wm::WM_PASTE
					| grid::CHARACTER
					| wm::WM_LBUTTONDOWN
					| wm::WM_LBUTTONDBLCLK
					| wm::WM_MOUSEMOVE
					| grid::FOCUS
			) {
			return false;
		}
		match msg.message {
			frame::RESIZE => self.resize(),
			frame::COMMAND => {
				let code = msg.wParam >> 16;
				// 子の状態通知をボタン操作やメニュー選択として実行しない
				if code == 0 {
					self.command(id.saturating_sub(window::BASE));
				}
			}
			grid::FOCUS => {
				// 比較画面で入力先が変わったときだけ編集側を切り替える
				if let Some(i) = pane
					&& self.side != i
				{
					self.side = i;
					self.send(Action::Side(i));
				}
			}
			grid::CHARACTER | wm::WM_CHAR if pane.is_some() => self.character(msg.wParam as u16),
			wm::WM_COPY | wm::WM_CUT if pane.is_some() => {
				self.cutting = msg.message == wm::WM_CUT;
				self.send(Action::Copy(self.cutting));
			}
			wm::WM_PASTE if pane.is_some() => match self.paste(false) {
				Ok(action) => self.send(action),
				Err(e) => set(self.win.h(12), &e.to_string()),
			},
			grid::SCROLL => self.send(Action::Scroll(msg.wParam != 0, msg.lParam as usize)),
			wm::WM_MOUSEWHEEL if pane.is_some() => {
				self.send(Action::Wheel(-3 * (msg.wParam as i32 >> 16) as isize / 120))
			}
			wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK if pane.is_some() => {
				let side = pane.unwrap();
				let key = keys::pressed(0);
				focus(msg.hwnd, false);
				self.side = side;
				let rect = key.alt || window::checked(self.win.h(28));
				let pos = (msg.lParam as i16 as i32, (msg.lParam >> 16) as i16 as i32);
				let prior = self
					.click
					.take()
					.filter(|c| c.follows(msg.hwnd, msg.time, pos));
				// 修飾キーでの範囲指定や矩形選択では連続クリックによる選択を省く
				if !rect && !key.shift && !key.ctrl {
					let line = prior.as_ref().is_some_and(|p| p.double);
					let repeat = prior.is_some() || msg.message == wm::WM_LBUTTONDBLCLK;
					// 三回目で行を選んだら次のクリックは新しい一回目として扱う
					if !line {
						self.click = Some(Click {
							grid: msg.hwnd,
							pos,
							time: msg.time,
							double: repeat,
						});
					}
					if self.win.notes.is_some()
						&& let Some((row, _)) = grid::picture_at(msg.hwnd, msg.lParam)
					{
						self.drag = None;
						self.send(Action::Select(side, (row, 0), true));
						return false;
					}
					// 同じ場所の連続押下では通常のドラッグを始めず、単語か行を選ぶ
					if repeat && let Some(p) = grid::point(msg.hwnd, msg.lParam, true) {
						self.drag = None;
						self.send(Action::Select(side, p, line));
						return false;
					}
				}
				// SAFETY: 自画面の編集欄にだけドラッグ中のマウスを捕捉する
				unsafe {
					kb::SetCapture(msg.hwnd);
				}
				self.drag = Some(rect);
				// 本文上の位置が分かるときだけ選択の始点を送る
				if let Some(p) = grid::point(msg.hwnd, msg.lParam, false) {
					self.send(Action::Click(side, p, key.shift, rect));
				}
			}
			wm::WM_MOUSEMOVE | wm::WM_LBUTTONUP if grid::tracking(msg.hwnd) => {
				self.drag = None;
				dispatch(msg);
			}
			wm::WM_MOUSEMOVE | wm::WM_LBUTTONUP if self.drag.is_some() && pane.is_some() => {
				// 左ボタンを押したまま本文上を動かしたときだけ選択範囲を伸ばす
				if let Some(p) = grid::point(msg.hwnd, msg.lParam, false)
					&& msg.wParam & 1 != 0
				{
					let pos = (msg.lParam as i16 as i32, (msg.lParam >> 16) as i16 as i32);
					// 移動量や経過時間が上限を越えたら次のクリックと連結しない
					if self
						.click
						.as_ref()
						.is_some_and(|c| !c.follows(msg.hwnd, msg.time, pos))
					{
						self.click = None;
					}
					self.send(Action::Click(pane.unwrap(), p, true, self.drag.unwrap()));
				}
				// 左ボタンを離した後の移動で選択が伸び続けないようにする
				if msg.message == wm::WM_LBUTTONUP {
					self.drag = None;
					// SAFETY: 捕捉を開始したスレッドで、対象の編集欄との一致を確認して解放する
					unsafe {
						// 別の画面が新たに取得した捕捉は維持する
						if kb::GetCapture() == msg.hwnd {
							kb::ReleaseCapture();
						}
					}
				}
			}
			wm::WM_SYSKEYDOWN if msg.wParam as u16 == kb::VK_F10 => {
				return self.key(msg, pane.is_some());
			}
			wm::WM_SYSKEYDOWN
				if pane.is_some()
					&& matches!(
						msg.wParam as u16,
						kb::VK_LEFT | kb::VK_RIGHT | kb::VK_UP | kb::VK_DOWN
					) =>
			{
				return self.key(msg, true);
			}
			wm::WM_KEYDOWN => return self.key(msg, pane.is_some()),
			_ => dispatch(msg),
		}
		false
	}
}

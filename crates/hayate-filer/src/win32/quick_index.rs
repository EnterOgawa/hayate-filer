//------------------------------------------------------------------------------
/*!
 * - ファイル: quick_index.rs
 * - 概要: 指定フォルダの重複ファイル検索を主画面と並行して操作します
 * - バージョン: 01.04.00
 * - 作成日: 2026/12/23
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

mod catalog;
mod controls;
mod duplicates;
mod query;

use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, atomic::Ordering, mpsc};

use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::UI::{
	Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm,
};

use super::{Screen, address, file_job, frame, frame::check, keys, rename, timestamp};
use crate::language::Labels;
use catalog::{Catalog, Progress, Results};
use query::Query;

// 検索画面に属する編集欄、ボタン、一覧、進捗表示の識別番号
const ROOTS: usize = 2301;
const QUERY: usize = 2302;
const SEARCH: usize = 2303;
const STOP: usize = 2305;
const LIST: usize = 2307;
const STATUS: usize = 2308;
const OPEN: usize = 2309;
const LOCATION: usize = 2310;
const ADD: usize = 2311;
const CURRENT_FOLDER: usize = 2312;
const CLOSE: usize = 2;
// 受信待ちと連続入力中の再検索を別々に解除する
const POLL: usize = 1;

/// 一回の検索を所有する画面側の通信路です。要求ごとに受信先を替えて過去の応答を分離します
struct Job {
	/// UI の停止通知とワーカーの進捗を共有します
	progress: Arc<Progress>,
	/// この要求の完了だけを受け取る、容量一件の通信路です
	result: mpsc::Receiver<io::Result<Results>>,
}

impl Drop for Job {
	//------------------------------------------------------------------------------
	/** 通信路の切断前に中止を知らせます。読み取り専用のため UI は I/O の完了を待たず、ワーカーが資源を回収します */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		self.progress.stop.store(true, Ordering::Relaxed);
	}
}

impl Job {
	//------------------------------------------------------------------------------
	/** 起点 `roots` と条件 `text` をワーカーへ移し、`labels` を診断に使って走査します。起動失敗時は要求を登録しません */
	//------------------------------------------------------------------------------
	fn start(roots: Vec<PathBuf>, text: String, labels: &'static Labels) -> io::Result<Self> {
		let progress = Arc::new(Progress::default());
		let worker = Arc::clone(&progress);
		let (sender, result) = mpsc::sync_channel(1);
		std::thread::Builder::new()
			.name("hayate-duplicates".into())
			.spawn(move || {
				let outcome = (|| {
					let query = Query::parse(&text, labels)?;
					// 入力の妥当性を先に検査し、必要な場合だけファイルシステムにアクセスする
					Catalog::build(roots, &worker, labels)?.search(&query, &worker)
				})();
				// 終了済みの画面には結果を届けず、未受理の索引もこのスレッドで解放する
				let _ = sender.send(outcome);
			})?;
		Ok(Self { progress, result })
	}
}

/// 主画面と同じ UI スレッドだけで使う検索タブのページです
struct Dialog {
	/// 親と全子コントロール、フォント、タイマーを所有します
	frame: frame::Frame,
	/// 閉じる操作を受け取る検索画面です
	parent: HWND,
	/// このページと検索ワーカーに共通の、親画面が選んだ静的な翻訳です
	labels: &'static Labels,
	/// 未完了の要求は一つだけ保持します
	job: RefCell<Option<Job>>,
	/// 同期描画と行操作で参照する最後の成功結果です
	rows: RefCell<Option<Results>>,
}

thread_local! {
	/// 再入する OS 操作へ UI の可変借用を持ち越さないよう、画面の共有所有だけを複製します
	static PAGE: RefCell<Option<Rc<Dialog>>> = const { RefCell::new(None) };
}

//------------------------------------------------------------------------------
/** 重複検索のページまたはその子の通知に限り同じ UI スレッドで状態を借ります */
//------------------------------------------------------------------------------
fn current(window: HWND) -> Option<Rc<Dialog>> {
	PAGE.with_borrow(Clone::clone).filter(|page| {
		// SAFETY: 同じ UI スレッド上のページと通知先の親子関係を照会する
		page.frame.handle == window || unsafe { wm::IsChild(page.frame.handle, window) } != 0
	})
}

//------------------------------------------------------------------------------
/** 検索画面の破棄開始時に重複検索の中止を伝えます。作業スレッドの終了は待ちません */
//------------------------------------------------------------------------------
pub(super) fn dismiss() {
	drop(PAGE.take());
}

//------------------------------------------------------------------------------
/** 操作時点の `ui` のアクティブなフォルダーを借用します。選択行の有無には依存しません */
//------------------------------------------------------------------------------
fn location(ui: &Screen) -> &Path {
	let pane = &ui.panes[ui.active];
	&pane.tabs[pane.current].path
}

//------------------------------------------------------------------------------
/**
 * UI スレッド上の検索画面 `parent` に、初期フォルダー `root`、文字サイズ `points`、
 * 静的な翻訳 `labels` を使用する重複検索ページを初回だけ作ります。
 * 失敗時は未表示の子を回収します。作成済みのページと入力はそのまま使います
 */
//------------------------------------------------------------------------------
pub(super) fn prepare(
	parent: HWND,
	root: &Path,
	points: u8,
	labels: &'static Labels,
) -> io::Result<()> {
	if PAGE.with_borrow(Option::is_some) {
		return Ok(());
	}
	let mut frame = frame::empty(points)?;
	frame.handle = frame::child_of(
		&frame,
		parent,
		windows_sys::core::w!("STATIC"),
		"",
		wm::WS_CLIPCHILDREN,
		2356,
	)?;
	// SAFETY: サイズがゼロの子を表示前に隠し、配置が終わるまで入力対象にしない
	unsafe { wm::ShowWindow(frame.handle, wm::SW_HIDE) };
	controls::create(&frame, labels)?;
	let dialog = Rc::new(Dialog {
		frame,
		parent,
		labels,
		job: RefCell::default(),
		rows: RefCell::default(),
	});
	dialog.set_roots(&[root.to_owned()])?;
	dialog.enable(false);
	dialog.guide()?;
	PAGE.replace(Some(dialog));
	Ok(())
}

//------------------------------------------------------------------------------
/** UI スレッドで選択中のページだけを配置します。再配置ではフォーカスを変えず、切替時は検索欄を選びます */
//------------------------------------------------------------------------------
pub(super) fn arrange(parent: HWND, top: i32, selected: usize, focus: bool) -> io::Result<()> {
	let mut area = RECT::default();
	// SAFETY: 検索画面のクライアント領域を同期取得する
	check(unsafe { wm::GetClientRect(parent, &mut area) })?;
	let Some(page) = PAGE.with_borrow(Clone::clone) else {
		return Ok(());
	};
	let hwnd = page.frame.handle;
	if selected == 1 {
		super::view::place(hwnd, 0, top, area.right, area.bottom - top)?;
		page.arrange()?;
		if focus {
			if page.job.borrow().is_none() && page.rows.borrow().is_none() {
				page.guide()?;
			}
			// SAFETY: 表示中の有効な欄にだけフォーカスを移す
			unsafe {
				wm::ShowWindow(hwnd, wm::SW_SHOWNA);
				let query = page.child(QUERY);
				kb::SetFocus(if kb::IsWindowEnabled(query) != 0 {
					query
				} else {
					page.child(LIST)
				});
			}
		}
	} else if focus {
		// SAFETY: ページを破棄せず検索条件、選択とスクロール位置を保持する
		unsafe { wm::ShowWindow(hwnd, wm::SW_HIDE) };
	}
	Ok(())
}

impl Dialog {
	//------------------------------------------------------------------------------
	/** 対象の指定方法を表示し、表示できない場合はエラーを返します */
	//------------------------------------------------------------------------------
	fn guide(&self) -> io::Result<()> {
		self.text(STATUS, self.labels.dup_guide)
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで `id` のタイマーを `delay_ms` ミリ秒に設定し、失敗時は検索を開始しません */
	//------------------------------------------------------------------------------
	fn timer(&self, id: usize, delay_ms: u32) -> io::Result<()> {
		// SAFETY: 呼び出し先ポインターは使わず、親の破棄時にも自動停止するウィンドウタイマーとする
		check(i32::from(
			unsafe { wm::SetTimer(self.frame.handle, id, delay_ms, None) } != 0,
		))
	}

	//------------------------------------------------------------------------------
	/** 予約済みの `id` の通知を解除します。未設定や解除済みの場合は何もしません */
	//------------------------------------------------------------------------------
	fn unschedule(&self, id: usize) {
		// SAFETY: 検索画面自身のタイマーだけを操作し、遅延通知は受信側でも状態を確認する
		unsafe { wm::KillTimer(self.frame.handle, id) };
	}

	//------------------------------------------------------------------------------
	/** 指定されたフォルダを再走査します。失敗時は前回の表示を維持します */
	//------------------------------------------------------------------------------
	fn start(&self) -> io::Result<()> {
		if self.job.borrow().is_some() {
			return Ok(());
		}
		let roots = self.roots()?;
		let text = String::from_utf16(&self.read(QUERY)?)
			.map_err(|_| io::Error::other(self.labels.dup_invalid_text))?;
		let job = Job::start(roots, text, self.labels)?;
		self.timer(POLL, 70)?;
		self.job.replace(Some(job));
		self.enable(true);
		self.text(STATUS, self.labels.dup_preparing)
	}

	//------------------------------------------------------------------------------
	/** 最新要求の停止を伝えます。完了が競合しても未受理の結果を表示せず、既存の索引を保持します */
	//------------------------------------------------------------------------------
	fn stop(&self) -> io::Result<()> {
		// 完了直後の遅延した通知では成功結果を取り消さない
		if let Some(job) = self.job.borrow().as_ref() {
			job.progress.stop.store(true, Ordering::Relaxed);
		} else {
			return Ok(());
		}
		self.text(STATUS, self.labels.sync_stopping)
	}

	//------------------------------------------------------------------------------
	/** 実行中の通信路だけを待たずに調べます。完了した重複検索の結果だけを表示します */
	//------------------------------------------------------------------------------
	fn poll(&self) -> io::Result<()> {
		let (completion, progress) = {
			let running = self.job.borrow();
			// 遅れて届いた解除済みタイマーを無視する
			let Some(job) = running.as_ref() else {
				return Ok(());
			};
			(job.result.try_recv(), Arc::clone(&job.progress))
		};
		let stopped = progress.stop.load(Ordering::Relaxed);
		// 途中では表示用の数値のみ受け取り、通信切断も含め終端は一度だけ処理する
		let outcome = match completion {
			Err(mpsc::TryRecvError::Empty) => {
				// 読込待ちの間に中止の案内を上書きしない
				if stopped {
					return Ok(());
				}
				let count = progress.done.load(Ordering::Relaxed);
				let checked = progress.checked.load(Ordering::Relaxed);
				// UI はまとめた数値だけを表示し、大量の通知を発生させない
				let (message, value) = if checked > 0 {
					(self.labels.dup_checking, checked)
				} else if progress.indexed.load(Ordering::Relaxed) {
					(self.labels.dup_filtering, count)
				} else {
					(self.labels.dup_scanning, count)
				};
				return self.text(STATUS, &message.replace("{count}", &value.to_string()));
			}
			Err(mpsc::TryRecvError::Disconnected) => {
				Err(io::Error::other(self.labels.dup_disconnected))
			}
			Ok(result) => result,
		};
		self.unschedule(POLL);
		self.job.take();
		self.enable(false);
		// 中止時は成功済みの結果を置き換えない
		if stopped {
			return self.text(STATUS, self.labels.dup_cancelled);
		}
		let results = outcome?;
		let summary = summary(&results, self.labels);
		self.publish(Some(results))?;
		self.text(STATUS, &summary)
	}

	//------------------------------------------------------------------------------
	/** 仮想一覧の行番号を失効させてから `results` を登録します。件数設定の失敗時にも古い選択を新しい行に転用しません */
	//------------------------------------------------------------------------------
	fn publish(&self, results: Option<Results>) -> io::Result<()> {
		let list = self.child(LIST);
		let count = results.as_ref().map_or(0, |r| r.rows.len());
		// SAFETY: 以前の索引行を解放する前に、自画面の一覧へ件数ゼロを送る
		check(unsafe { wm::SendMessageW(list, cc::LVM_SETITEMCOUNT, 0, 0) } as i32)?;
		self.rows.replace(results);
		// SAFETY: 表示要求の参照先を登録した後で、その範囲に限り一覧へ公開する
		check(unsafe { wm::SendMessageW(list, cc::LVM_SETITEMCOUNT, count, 0) } as i32)
	}

	/** 結果行の元のパスとフォルダ種別を取得します。行の確定後は一覧の借用を残しません */
	fn target(&self, row: usize, parent: bool) -> io::Result<(PathBuf, bool)> {
		let rows = self.rows.borrow();
		// 再検索の直後や未選択状態で別の項目を開かない
		let Some(results) = rows.as_ref().filter(|r| row < r.rows.len()) else {
			return Err(io::Error::other(self.labels.dup_select_result));
		};
		let entry = results.catalog.entry(results.rows[row]);
		// 画面表示用文字列を経由せず、操作した行の OS 名を使用する
		Ok(if parent {
			(entry.folder.to_owned(), true)
		} else {
			(entry.folder.join(entry.name), entry.bytes.is_none())
		})
	}
	/** 選択中の仮想行を取得します。未選択は範囲外として対象確定時に拒否します */
	fn selected_row(&self) -> usize {
		// SAFETY: 所有する単一選択の一覧から数値だけを受け取ります
		unsafe {
			wm::SendMessageW(
				self.child(LIST),
				cc::LVM_GETNEXTITEM,
				usize::MAX,
				cc::LVNI_SELECTED as isize,
			) as usize
		}
	}
	//------------------------------------------------------------------------------
	/** `row` の対象を確定し、`parent` なら親へ、それ以外は対象自身を開きます。ファイルは既存の `opening` に渡し、移動失敗時は元のタブを維持します */
	//------------------------------------------------------------------------------
	fn activate(
		&self,
		ui: &mut Screen,
		opening: &mut file_job::Jobs,
		row: usize,
		parent: bool,
	) -> io::Result<()> {
		let (path, directory) = self.target(row, parent)?;
		// タブ、ペインと世代の照合を既存の非同期フォルダー移動経路に任せる
		if directory {
			address::favorite(ui, path)?;
			// SAFETY: 所有スレッドで存続中の主画面へ表示を戻す
			unsafe { wm::SetForegroundWindow(ui.frame.handle) };
			return Ok(());
		}
		if super::activate::needs_probe(&path, super::activate::handler(&path)) {
			return opening.open_document(ui, path);
		}
		opening.submit(
			ui,
			file_job::Request {
				id: file_job::OPEN,
				paths: vec![path],
				zip: ui.zip,
				members: Vec::new(),
				point: POINT::default(),
				sequence: 0,
			},
		)
	}

	//------------------------------------------------------------------------------
	/** `ui` の操作時点で `id` の操作を受け付けます。ファイル起動は `opening` に分離し、失敗は検索画面に戻します */
	//------------------------------------------------------------------------------
	fn command(&self, ui: &mut Screen, opening: &mut file_job::Jobs, id: usize) -> io::Result<()> {
		// 前回の確定行を開く操作と停止だけは走査中も利用できる
		match id {
			SEARCH => self.start(),
			STOP => self.stop(),
			OPEN | LOCATION => self.activate(ui, opening, self.selected_row(), id == LOCATION),
			_ if self.job.borrow().is_some() => Ok(()),
			CURRENT_FOLDER => self.add_root(location(ui)),
			ADD => {
				// 選択を取り消した場合は確定済みの入力を維持する
				if let Some(path) = self.browse()? {
					self.add_root(&path)?;
				}
				Ok(())
			}
			_ => Ok(()),
		}
	}

	//------------------------------------------------------------------------------
	/** 検索画面に属する `msg` だけを UI スレッドで処理します。`closing` 中は新しい操作を受け付けません。主画面の状態は `ui`、起動は `opening` が所有します */
	//------------------------------------------------------------------------------
	fn dispatch(
		&self,
		ui: &mut Screen,
		opening: &mut file_job::Jobs,
		msg: &wm::MSG,
		closing: bool,
	) -> io::Result<()> {
		let hwnd = self.frame.handle;
		let list = self.child(LIST);
		let edit = msg.hwnd == self.child(QUERY) || msg.hwnd == self.child(ROOTS);
		let keydown = msg.message == wm::WM_KEYDOWN && !(edit && rename::composing(msg.hwnd));
		// 閉じる操作は初回の Esc だけを扱い、IME の確定・取消の連続入力から画面を保護する
		if (msg.message == frame::COMMAND && msg.wParam == CLOSE)
			|| (keydown && msg.wParam == kb::VK_ESCAPE as usize && msg.lParam & (1 << 30) == 0)
		{
			// SAFETY: 親の検索画面に終了を予約し、配送から戻った後に子を破棄する
			check(unsafe { wm::PostMessageW(self.parent, wm::WM_CLOSE, 0, 0) })?;
			return Ok(());
		}
		// 主画面に戻す前に、検索画面内の通知と標準部品へ配送する入力を区別する
		match msg.message {
			frame::RESIZE => return self.arrange(),
			wm::WM_TIMER if msg.hwnd == hwnd && msg.wParam == POLL => return self.poll(),
			frame::COMMAND if !closing => {
				// 入力変更だけをまとめる。フォーカス変更では検索を開始しない
				let id = msg.wParam & 0xffff;
				// ボタンの確定は通知コード 0 で扱い、編集欄は変更時だけ処理する
				match msg.wParam >> 16 {
					code if code == wm::EN_CHANGE as usize
						&& id == ROOTS
						&& self.job.borrow().is_none() =>
					{
						return self.guide();
					}
					0 => return self.command(ui, opening, id),
					_ => return Ok(()),
				}
			}
			wm::WM_LBUTTONDBLCLK if msg.hwnd == list && !closing => {
				let mut hit = cc::LVHITTESTINFO {
					pt: POINT {
						x: msg.lParam as i16 as i32,
						y: (msg.lParam >> 16) as i16 as i32,
					},
					..Default::default()
				};
				// SAFETY: 一覧の座標を渡し、同期的なヒット判定の出力先を呼び出し中だけ貸す
				let row = unsafe {
					wm::SendMessageW(list, cc::LVM_SUBITEMHITTEST, 0, &raw mut hit as isize)
				};
				// 余白のダブルクリックで直前の選択を開かない
				if row >= 0 {
					return self.activate(ui, opening, row as usize, false);
				}
				return Ok(());
			}
			wm::WM_KEYDOWN if keydown && !closing => {
				let key = keys::pressed(msg.wParam);
				// 対象の複数行編集欄では Enter を改行として残す
				match key.code {
					kb::VK_A if key.ctrl && edit => {
						// SAFETY: 検索欄または対象欄自身に全選択だけを指示する
						unsafe { wm::SendMessageW(msg.hwnd, cc::EM_SETSEL, 0, -1) };
						return Ok(());
					}
					kb::VK_RETURN if msg.hwnd == list || msg.hwnd == self.child(QUERY) => {
						// キーリピートによる複数回の起動を防ぐ
						if msg.lParam & (1 << 30) == 0 {
							// 一覧にフォーカスがある時だけ開く操作とする
							let id = if msg.hwnd == list { OPEN } else { SEARCH };
							return self.command(ui, opening, id);
						}
						return Ok(());
					}
					kb::VK_TAB | kb::VK_RETURN
						if msg.hwnd != self.child(ROOTS) || key.code == kb::VK_TAB =>
					{
						// SAFETY: 取得元と同じ UI スレッドで、当該画面のキー入力だけを渡す
						if unsafe { wm::IsDialogMessageW(hwnd, msg) } != 0 {
							return Ok(());
						}
					}
					_ => {}
				}
			}
			_ => {}
		}
		// SAFETY: 未処理の通知は同じ UI スレッドで取得したままの引数を一度だけ配送する
		unsafe {
			wm::TranslateMessage(msg);
			wm::DispatchMessageW(msg);
		}
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** `results` の組数、表示件数、確認件数、検索日時と除外数を `labels` で整形します。引数と一覧の状態は変更しません */
//------------------------------------------------------------------------------
fn summary(results: &Results, labels: &Labels) -> String {
	let count = results.rows.len();
	let index = &results.catalog;
	let date = timestamp(Some(index.started));
	let groups = results.groups.last().copied().unwrap_or(0);
	let skipped = index.skipped + results.skipped;
	labels
		.dup_summary
		.replace("{groups}", &groups.to_string())
		.replace("{count}", &count.to_string())
		.replace("{checked}", &index.count.to_string())
		.replace("{date}", &date)
		.replace("{skipped}", &skipped.to_string())
}

//------------------------------------------------------------------------------
/**
 * `ui` と同じ UI スレッドで検索画面と子の `msg` だけを引き受け、処理したら真を返します。
 * 終了処理 `closing` 中の新しい要求を拒否し、外部アプリの起動は `opening` に任せます
 */
//------------------------------------------------------------------------------
pub(super) fn input(
	ui: &mut Screen,
	opening: &mut file_job::Jobs,
	basket: &mut Option<super::basket::Dialog>,
	msg: &wm::MSG,
	closing: bool,
) -> bool {
	// 未作成のときは主画面側の入力処理に任せる
	let Some(dialog) = current(msg.hwnd) else {
		return false;
	};
	// 失敗時も元の検索結果と索引を残して、操作をやり直せるようにする
	let result = if !closing
		&& msg.hwnd == dialog.child(LIST)
		&& msg.message == wm::WM_KEYDOWN
		&& super::toolbox::shortcut(super::keys::pressed(msg.wParam)) == Some(super::toolbox::ADD)
	{
		if msg.lParam & (1 << 30) != 0 {
			return true;
		}
		dialog
			.target(dialog.selected_row(), false)
			.and_then(|(path, _)| super::basket::show(basket, ui, Some(vec![path])))
	} else {
		dialog.dispatch(ui, opening, msg, closing)
	};
	if let Err(error) = result
		&& dialog
			.text(
				STATUS,
				&dialog
					.labels
					.dup_action_error
					.replace("{error}", &error.to_string()),
			)
			.is_err()
	{
		// 案内も表示できない場合だけ当該画面を閉じる
		// SAFETY: 所有する検索画面だけに終了を予約する
		unsafe { wm::PostMessageW(dialog.parent, wm::WM_CLOSE, 0, 0) };
	}
	true
}

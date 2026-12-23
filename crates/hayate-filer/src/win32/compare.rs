//------------------------------------------------------------------------------
/*!
 * - ファイル: compare.rs
 * - 概要: 選択した二件を非同期に比較し、主画面と独立した読み取り専用画面で確認します。
 * - バージョン: 01.04.00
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

mod controls;
mod data;
mod inline;
mod report;
mod table;
pub(super) mod text;
mod tree;

use super::{Screen, context, frame, list, status, wide};
use crate::language::Labels;
use controls::{Controls, choice, set};
use data::Status;
use report::{Kind, Report};
use std::{
	io,
	path::PathBuf,
	rc::Rc,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
		mpsc::{self, Receiver, TryRecvError},
	},
};
use table::Table;
use windows_sys::Win32::UI::{
	Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm,
};

/// 一度の要求専用の受信端。再比較時に破棄し、遅延した応答を分離します。
struct Pending {
	/// ファイル操作は行わず、照合のみを中断します。
	stop: Arc<AtomicBool>,
	/// 当該要求の結果だけを受信します。
	rx: Receiver<io::Result<Report>>,
}

impl Drop for Pending {
	//------------------------------------------------------------------------------
	/** 画面を閉じるときや要求の切り替え時に終了を待たずに中止します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		self.stop.store(true, Ordering::Relaxed);
	}
}

/// ファイル比較から戻る際に復元するフォルダの表示状態です。
struct Parent {
	/// 左右の起点です。
	paths: [PathBuf; 2],
	/// 比較済みの内容です。
	report: Rc<Report>,
	/// 表示フィルター適用前の選択位置です。
	selection: usize,
	/// 詳細を開いたときのフォーカスがツリーなら復帰時にも戻します。
	from_tree: bool,
	/// 比較方式と左右の文字コードです。
	options: [usize; 3],
}

/// 主画面と独立した比較要求とその表示状態です。
pub(super) struct Dialog {
	/// 比較専用ウィンドウと子の所有者です。
	c: Controls,
	/// 比較開始時に確定した左右のパスです。
	paths: [PathBuf; 2],
	/// フォルダからファイルへ移動したときの戻り先と元の選択行です。
	parent: Option<Parent>,
	/// 結果に対応する比較方式と左右の文字コードです。
	options: [usize; 3],
	/// 読み込み中の要求です。
	pending: Option<Pending>,
	/// 同期描画専用の一覧と共有します。
	table: Option<Rc<Table>>,
}

impl Drop for Dialog {
	//------------------------------------------------------------------------------
	/** 子の破棄前に同期通知用の行を解除します。ワーカーは待ちません。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		self.pending = None;
		table::publish(self.c.list, None);
	}
}

/// 一覧を移動しても比較対象が変わらないように保持する一件です。
pub(super) struct Target {
	/// 選択時の絶対パスです。
	pub(super) path: PathBuf,
	/// フォルダ同士とファイル同士を区別します。
	directory: bool,
}

impl Target {
	//------------------------------------------------------------------------------
	/** UI スレッドで pane の indices が有効な一件なら比較対象を複製します。ファイルは開きません。 */
	//------------------------------------------------------------------------------
	pub(super) fn single(pane: &super::Pane, indices: &[usize]) -> Option<Self> {
		// 空欄や複数選択はキューに追加しない。
		let &[index] = indices else {
			return None;
		};
		let entry = pane.entries.get(index)?;
		Some(Self {
			path: pane.tabs[pane.current].path.join(&entry.name),
			directory: entry.is_dir,
		})
	}

	//------------------------------------------------------------------------------
	/** right が別のパスを持つ同種の項目の場合だけ、左側の登録と組み合わせられます。 */
	//------------------------------------------------------------------------------
	pub(super) fn accepts(&self, right: &Self) -> bool {
		self.directory == right.directory && self.path != right.path
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで right を登録済みの左側と比較します。無効な組や画面作成失敗では登録を保持します。 */
//------------------------------------------------------------------------------
pub(super) fn queued(ui: &mut Screen, right: Target) -> io::Result<()> {
	// 画面作成が成功するまでは登録を消さない。
	let Some(left) = ui
		.compare_queue
		.as_ref()
		.filter(|left| left.accepts(&right))
	else {
		return status::notice(ui, ui.layout.language.labels().compare_select);
	};
	show(ui, [left.path.clone(), right.path], true)
}

//------------------------------------------------------------------------------
/** 現在の一覧の二件を優先し、一件なら比較キュー、次に他の可視ペインとの組を調べます。 */
//------------------------------------------------------------------------------
pub(super) fn selected(ui: &mut Screen) -> io::Result<()> {
	let pane = &ui.panes[ui.active];
	let indices = list::selected_indices(pane);
	// キューを使う場合は登録順を固定し、別ペインの選択は混ぜない。
	if let Some(right) = Target::single(pane, &indices)
		&& ui
			.compare_queue
			.as_ref()
			.is_some_and(|left| left.accepts(&right))
	{
		return queued(ui, right);
	}
	let paths = context::comparison_paths(pane, &indices).or_else(|| {
		// 別ペインと比較する場合は操作中のペインから一件だけを左側に取る。
		let &[active] = indices.as_slice() else {
			return None;
		};
		let left = pane.entries.get(active)?;
		let mut other = None;
		// 表示中のペインを調べ、右側の候補が一件だけか確認する。
		for (i, p) in ui.panes.iter().take(ui.layout.count).enumerate() {
			// 左側に採用した選択を二重に数えない。
			if i == ui.active {
				continue;
			}
			// 同じペインの複数選択も一件ずつ数えて候補の重複を検出する。
			for index in list::selected_indices(p) {
				let entry = p.entries.get(index)?;
				// 候補が複数ある場合やファイルとフォルダが混在する場合は組を決めない。
				if other.is_some() || entry.is_dir != left.is_dir {
					return None;
				}
				other = Some(p.tabs[p.current].path.join(&entry.name));
			}
		}
		Some([pane.tabs[pane.current].path.join(&left.name), other?])
	});
	// 対象が決まらないときは比較画面を作らず、選択方法を案内する。
	let Some(paths) = paths else {
		return status::notice(ui, ui.layout.language.labels().compare_select);
	};
	open(ui, paths)
}

//------------------------------------------------------------------------------
/** UI で確定済みの二件を専用画面で開きます。画面を作れないときは主画面に通知します。 */
//------------------------------------------------------------------------------
pub(super) fn open(ui: &mut Screen, paths: [PathBuf; 2]) -> io::Result<()> {
	show(ui, paths, false)
}

//------------------------------------------------------------------------------
/** UI スレッドで paths の比較を開始します。consume が真なら画面作成成功時だけキューを消費します。 */
//------------------------------------------------------------------------------
fn show(ui: &mut Screen, paths: [PathBuf; 2], consume: bool) -> io::Result<()> {
	let c = match Controls::new(ui) {
		Ok(c) => c,
		Err(e) => {
			return status::notice(
				ui,
				&format!("{} ({e})", ui.layout.language.labels().compare_failed),
			);
		}
	};
	// 二件を直接選んだ比較では次の比較用の登録を残す。
	if consume {
		ui.compare_queue = None;
	}
	ui.comparison = None;
	let mut dialog = Dialog {
		c,
		paths,
		parent: None,
		options: [0; 3],
		pending: None,
		table: None,
	};
	dialog.start();
	// SAFETY: UI が所有する作成済みの比較画面を表示して一覧にフォーカスを渡す。
	unsafe {
		wm::ShowWindow(dialog.c.frame.handle, wm::SW_SHOW);
		wm::SetForegroundWindow(dialog.c.frame.handle);
		kb::SetFocus(dialog.c.list);
	}
	ui.comparison = Some(dialog);
	Ok(())
}

impl Dialog {
	//------------------------------------------------------------------------------
	/** 画面の選択肢とパスを複製し、読み取りを別スレッドで開始します。起動失敗時は空の結果とエラーを表示します。 */
	//------------------------------------------------------------------------------
	fn start(&mut self) {
		// 実行中の比較とその結果の受取先を新しい要求で置き換えない。
		if self.pending.is_some() {
			return;
		}
		// SAFETY: 再比較時に非表示となるツリーから同じ親の一覧へフォーカスを移す。
		unsafe {
			// 再比較でツリーが隠れる場合もキーボード操作を続けられるようにする。
			if kb::GetFocus() == self.c.tree {
				kb::SetFocus(self.c.list);
			}
		}
		self.table = None;
		table::publish(self.c.list, None);
		tree::clear(self.c.tree);
		// 結果を表示する領域を用意できなければワーカーを起動しない。
		if let Err(e) = self.c.arrange(Kind::Text) {
			self.fail(e);
			return;
		}
		self.c.paths(&self.paths, self.parent.is_some());
		let t = self.c.t;
		set(self.c.status, t.compare_busy);
		let mode = choice(self.c.mode);
		let enc = self.c.enc.map(choice);
		self.options = [mode, enc[0], enc[1]];
		let paths = self.paths.clone();
		let (tx, rx) = mpsc::sync_channel(1);
		let stop = Arc::new(AtomicBool::new(false));
		let token = stop.clone();
		// 開始できた比較だけを中止・回収の対象にして、起動失敗時は再操作を妨げない。
		match std::thread::Builder::new()
			.name("hayate-compare".into())
			.spawn(move || {
				let _ = tx.send(report::build(&paths, mode, enc, &token, t));
			}) {
			Ok(_) => {
				self.pending = Some(Pending { stop, rx });
				self.c.busy(true);
			}
			Err(e) => self.fail(e),
		}
	}

	//------------------------------------------------------------------------------
	/** 比較に失敗してもファイルを変更せず、設定を変更して再試行できる状態を保ちます。 */
	//------------------------------------------------------------------------------
	fn fail(&self, e: io::Error) {
		let t = self.c.t;
		// 比較できる量の上限とファイルの読取失敗を区別して案内する。
		let reason = if e.kind() == io::ErrorKind::FileTooLarge {
			t.compare_limit.to_owned()
		} else {
			e.to_string()
		};
		set(self.c.status, &format!("{}    {reason}", t.compare_failed));
	}

	//------------------------------------------------------------------------------
	/** 主画面のタイマーから待機せず一件だけ受信します。破棄済みの比較結果を表示しません。 */
	//------------------------------------------------------------------------------
	pub fn poll(&mut self) {
		// 未回収の要求がなければ以前の表示を保持する。
		let Some(job) = &self.pending else { return };
		// 未着なら比較を続け、応答なしでワーカーが終了した場合は操作を再開できるようにする。
		let result = match job.rx.try_recv() {
			Err(TryRecvError::Empty) => return,
			Err(TryRecvError::Disconnected) => Err(io::ErrorKind::BrokenPipe.into()),
			Ok(result) => result,
		};
		self.pending = None;
		self.c.busy(false);
		match result {
			Ok(report) => self.show(Rc::new(report), None),
			Err(e) => self.fail(e),
		}
	}

	//------------------------------------------------------------------------------
	/** 画面上の絞り込みを適用し、指定された元行または最初の差分へ移動します。 */
	//------------------------------------------------------------------------------
	fn show(&mut self, report: Rc<Report>, restore: Option<usize>) {
		let t = self.c.t;
		// SAFETY: 親所有のチェックボックスから数値を取得する。
		let only = unsafe { wm::SendMessageW(self.c.buttons[3], wm::BM_GETCHECK, 0, 0) } == 1;
		let view = Rc::new(Table::new(report, only));
		let rows = &view.report.rows;
		let changed = rows.iter().filter(|r| r.state != Status::Same).count();
		let unchecked = rows
			.iter()
			.filter(|r| matches!(r.state, Status::Skipped | Status::Error))
			.count();
		// 未確認項目も含めて相違候補がなければ一致と伝える。
		let mut summary = if changed == 0 {
			t.compare_same.to_owned()
		} else {
			format!("{} {}", t.compare_count, changed - unchecked)
		};
		// 読取不能や対象外の件数を確認できた差分から分ける。
		if unchecked > 0 {
			summary.push_str(&format!("    {} {}", t.compare_not_checked, unchecked));
		}
		set(
			self.c.status,
			&format!("{summary}    {}", view.report.summary),
		);
		// 比較種別に合わせて配置できなければ途中の表示で操作させない。
		if let Err(e) = self.c.arrange(view.report.kind) {
			self.fail(e);
			return;
		}
		let selected = restore
			.and_then(|i| view.indices.binary_search(&i).ok())
			.or_else(|| view.targets.first().copied())
			.unwrap_or(0);
		table::publish(self.c.list, None);
		tree::clear(self.c.tree);
		table::publish(self.c.list, Some(view.clone()));
		// 一覧とツリーが食い違う状態で選択を同期しない。
		if let Err(e) = tree::populate(self.c.tree, &view, None) {
			self.fail(e);
		}
		// 絞り込み後に一行も残らなければ選択を作らない。
		if !view.indices.is_empty() {
			table::select(self.c.list, selected);
		}
		self.table = Some(view);
		self.detail();
	}

	//------------------------------------------------------------------------------
	/** 選択行の左右を読み取り専用欄に表示し、相違範囲の先頭までスクロールします。 */
	//------------------------------------------------------------------------------
	fn detail(&self) {
		let index = table::selected(self.c.list);
		// 対応する枝を表示できなければ一覧との同期失敗を案内する。
		if let Some(view) = &self.table
			&& let Err(e) = tree::follow(self.c.tree, view, index)
		{
			self.fail(e);
		}
		let row = self.table.as_ref().and_then(|v| v.row(index));
		// 左右それぞれの本文を詳細欄に移し、未選択時は両欄を空にする。
		for (side, (h, col)) in self.c.detail.into_iter().zip([1, 4]).enumerate() {
			set(h, row.map_or("", |r| r.cells[col].as_str()));
			// 差分の先頭を選んで長い行でも変更位置を見つけられるようにする。
			if let Some(pair) = row.and_then(|r| r.highlight.first()) {
				let range = &pair[side];
				// SAFETY: 自画面の読み取り専用欄へ比較時に計算した UTF-16 位置だけを渡す。
				unsafe {
					wm::SendMessageW(h, cc::EM_SETSEL, range.end, range.start as isize);
					wm::SendMessageW(h, cc::EM_SCROLLCARET, 0, 0);
				}
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 差分ブロック単位で前後に移動します。末端からは反対側へ戻ります。 */
	//------------------------------------------------------------------------------
	fn step(&self, forward: bool) {
		// 比較結果を待つ間は移動先を決めない。
		let Some(view) = &self.table else { return };
		let targets = &view.targets;
		// 差分がなければ現在行を保ち、循環位置の計算を省く。
		if targets.is_empty() {
			return;
		}
		let row = table::selected(self.c.list);
		// 現在行を飛ばして次の差分を探し、末端まで来たら反対端に回る。
		let index = if forward {
			targets.partition_point(|&v| v <= row) % targets.len()
		} else {
			(targets.partition_point(|&v| v < row) + targets.len() - 1) % targets.len()
		};
		table::select(self.c.list, targets[index]);
		self.detail();
	}

	//------------------------------------------------------------------------------
	/** フォルダの選択行が双方で通常ファイルのときだけ内容比較に進みます。 */
	//------------------------------------------------------------------------------
	fn enter(&mut self) {
		// 再比較中に旧結果のファイルを開かない。
		let Some(view) = &self.table else { return };
		let i = table::selected(self.c.list);
		// 両側に対応するファイルのある行だけを詳細比較へ渡す。
		let Some(path) = view.row(i).and_then(|r| r.pair.as_ref()) else {
			return;
		};
		let child = self.paths.each_ref().map(|p| p.join(path));
		self.parent = Some(Parent {
			paths: self.paths.clone(),
			report: view.report.clone(),
			selection: view.indices[i],
			// SAFETY: UI スレッド上で現在のフォーカスだけを照合する。
			from_tree: unsafe { kb::GetFocus() } == self.c.tree,
			options: self.options,
		});
		self.paths = child;
		self.start();
	}

	//------------------------------------------------------------------------------
	/** 比較、移動、絞り込み、フォルダ一覧への復帰を処理します。 */
	//------------------------------------------------------------------------------
	fn command(&mut self, id: usize) {
		match id {
			controls::RUN => self.start(),
			controls::NEXT | controls::PREV => self.step(id == controls::NEXT),
			controls::ONLY => {
				// 絞り込みを変えるときは比較をやり直さず、元の行から選択を復元する。
				if let Some(view) = &self.table {
					self.show(
						view.report.clone(),
						view.indices.get(table::selected(self.c.list)).copied(),
					);
				}
			}
			controls::BACK => {
				// 詳細比較から戻るときは親の比較結果と選択、設定を一緒に復元する。
				if let Some(Parent {
					paths,
					report,
					selection,
					from_tree,
					options,
				}) = self.parent.take()
				{
					self.pending = None;
					self.c.busy(false);
					self.options = options;
					// 比較方式と左右の文字コードを親画面で使った組に戻す。
					for (combo, index) in [self.c.mode, self.c.enc[0], self.c.enc[1]]
						.into_iter()
						.zip(options)
					{
						// SAFETY: 親の比較開始時に同じコンボから取得した番号を戻す。
						unsafe {
							wm::SendMessageW(combo, wm::CB_SETCURSEL, index, 0);
						}
					}
					self.paths = paths;
					self.c.paths(&self.paths, false);
					self.show(report, Some(selection));
					// ツリーから内容比較へ進んだ場合だけ、元の操作位置に戻す。
					if from_tree {
						// SAFETY: 比較画面が所有するツリーを同じ UI スレッドで指定する。
						unsafe {
							kb::SetFocus(self.c.tree);
						}
					}
				}
			}
			_ => {}
		}
	}
}

//------------------------------------------------------------------------------
/** 比較画面の入力だけを消費します。閉じた場合は未完了の要求を中断し、主画面を維持します。 */
//------------------------------------------------------------------------------
pub(super) fn input(slot: &mut Option<Dialog>, msg: &wm::MSG) -> bool {
	// 比較画面がなければ入力を主画面へ渡す。
	let Some(d) = slot else { return false };
	let hwnd = d.c.frame.handle;
	// SAFETY: UI スレッド所有の親子関係を照会するだけでハンドルを保持しない。
	if msg.hwnd != hwnd && unsafe { wm::IsChild(hwnd, msg.hwnd) } == 0 {
		return false;
	}
	let key = msg.wParam as u16;
	let down = msg.message == wm::WM_KEYDOWN;
	let combo = d.c.enc.contains(&msg.hwnd) || msg.hwnd == d.c.mode;
	// SAFETY: コンボの展開中は Esc と Enter をコンボ自身に渡す。
	let dropped = combo && unsafe { wm::SendMessageW(msg.hwnd, wm::CB_GETDROPPEDSTATE, 0, 0) } != 0;
	// 候補一覧が開いている間は Esc を画面終了に使わない。
	if (msg.message == frame::COMMAND && msg.wParam == 2)
		|| (down && key == kb::VK_ESCAPE && !dropped)
	{
		*slot = None;
		return true;
	}
	match msg.message {
		frame::RESIZE => {
			// 現在の比較種別で再配置に失敗した場合は状態欄に原因を残す。
			if let Err(e) =
				d.c.arrange(d.table.as_ref().map_or(Kind::Text, |v| v.report.kind))
			{
				d.fail(e)
			}
		}
		frame::COMMAND => d.command(msg.wParam),
		table::DETAIL => d.detail(),
		wm::WM_LBUTTONDBLCLK if msg.hwnd == d.c.list => {
			let mut hit = cc::LVHITTESTINFO::default();
			hit.pt.x = msg.lParam as i16 as i32;
			hit.pt.y = (msg.lParam >> 16) as i16 as i32;
			// SAFETY: 同じスレッドの一覧に有効な出力領域を同期呼び出しの間だけ貸す。
			let index = unsafe {
				wm::SendMessageW(d.c.list, cc::LVM_SUBITEMHITTEST, 0, &raw mut hit as isize)
			};
			// 余白のダブルクリックで直前に選んだ行を開かない。
			if index >= 0 {
				table::select(d.c.list, index as usize);
				d.enter();
			}
		}
		wm::WM_LBUTTONDBLCLK if msg.hwnd == d.c.tree => {
			let mut hit = cc::TVHITTESTINFO::default();
			hit.pt.x = msg.lParam as i16 as i32;
			hit.pt.y = (msg.lParam >> 16) as i16 as i32;
			// SAFETY: 有効なツリーに対する同期照会。フォルダーの展開操作は標準処理に渡す。
			unsafe {
				let item = wm::SendMessageW(d.c.tree, cc::TVM_HITTEST, 0, &raw mut hit as isize);
				// 選択中のファイル対の名前とアイコンだけを詳細比較の入口にする。
				if item != 0
					&& hit.flags & (cc::TVHT_ONITEMICON | cc::TVHT_ONITEMLABEL) != 0
					&& d.table
						.as_ref()
						.and_then(|v| v.row(table::selected(d.c.list)))
						.is_some_and(|r| r.pair.is_some())
					&& item
						== wm::SendMessageW(
							d.c.tree,
							cc::TVM_GETNEXTITEM,
							cc::TVGN_CARET as usize,
							0,
						) {
					d.enter();
				} else {
					wm::DispatchMessageW(msg);
				}
			}
		}
		wm::WM_KEYDOWN
			if key == kb::VK_RETURN && (msg.hwnd == d.c.list || msg.hwnd == d.c.tree) =>
		{
			d.enter()
		}
		wm::WM_KEYDOWN if key == kb::VK_F7 || key == kb::VK_F8 => d.step(key == kb::VK_F8),
		wm::WM_KEYDOWN if key == kb::VK_F5 => d.start(),
		_ => {
			// SAFETY: 同一 UI スレッドの対象画面に限り通常のキー操作を配送する。
			unsafe {
				// Tab 移動を標準処理が受け取ったときはキーを再配送しない。
				if !(down && key == kb::VK_TAB && wm::IsDialogMessageW(hwnd, msg) != 0) {
					wm::TranslateMessage(msg);
					wm::DispatchMessageW(msg);
				}
			}
		}
	}
	true
}

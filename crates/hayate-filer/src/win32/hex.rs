//------------------------------------------------------------------------------
/*!
 * - ファイル: hex.rs
 * - 概要: バイナリ編集画面の入出力を専用ワーカーで行い、主画面と独立して操作します。
 * - バージョン: 01.01.01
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

mod grid;
mod model;
mod storage;
mod window;

use super::{Screen, frame, list, status, wide, workset_dialog};
use crate::language::Labels;
use model::{Changes, Model};
use std::{
	io,
	path::PathBuf,
	sync::{
		Arc,
		mpsc::{self, Receiver, SyncSender, TryRecvError},
	},
};
use window::Window;
use windows_sys::Win32::UI::{
	Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm,
};

/// 最大表示量より大きい固定読込量。常に一つの要求だけを処理します。
const PAGE: usize = 64 * 1024;

/// UI がワーカーに依頼する操作です。
enum Request {
	/// ファイル先頭からの絶対バイト位置を指定します。
	Read(u64),
	/// 直前の保存以降の変更です。保存中は UI で編集を受け付けません。
	Save(Arc<Changes>),
}

/// 同じファイルを所有するワーカーの完了通知です。
enum Reply {
	/// オープン結果。成功時に論理長と編集可否を返します。
	Opened(io::Result<(u64, bool)>),
	/// 要求の先頭とその範囲のデータです。
	Page(u64, io::Result<Vec<u8>>),
	/// 保存結果と、失敗後も編集できるかどうかです。
	Saved(io::Result<()>, bool),
}

//------------------------------------------------------------------------------
/** path のハンドルをこのスレッドだけで所有します。UI 切断時は処理中の要求を終えてから解放します。 */
//------------------------------------------------------------------------------
fn worker(path: PathBuf, rx: Receiver<Request>, tx: SyncSender<Reply>) {
	let mut file = match storage::Document::open(&path) {
		Ok(file) => file,
		Err(e) => {
			let _ = tx.send(Reply::Opened(Err(e)));
			return;
		}
	};
	// 開いた直後に画面が閉じていれば文書を解放して終了する。
	if tx
		.send(Reply::Opened(Ok((file.len(), file.writable()))))
		.is_err()
	{
		return;
	}
	// 画面が送信側を閉じるまで同じ文書の読込と保存を順番に処理する。
	while let Ok(req) = rx.recv() {
		let reply = match req {
			Request::Read(start) => Reply::Page(start, file.read(start, PAGE)),
			Request::Save(changes) => Reply::Saved(file.save(&changes), file.writable()),
		};
		// 受取先が消えたら追加の要求を待たずにファイルを閉じる。
		if tx.send(reply).is_err() {
			break;
		}
	}
}

/// 読み取りと保存は直列化し、保存中の破棄と重複要求を禁止します。
#[derive(PartialEq)]
enum State {
	/// オープン結果待ち。
	Opening,
	/// 新しい要求を発行できます。
	Idle,
	/// 表示位置が変わっても現在の読み取りの完了を待ちます。
	Reading,
	/// 保存結果の確定まで閉じる操作を保留します。
	Saving,
	/// 開けないか、ワーカーとの通信が終了しました。
	Failed,
}

/// 一つのウィンドウに一つのファイルと通信路を対応させます。
pub(super) struct Editor {
	/// UI が所有する親と子です。
	window: Window,
	/// 開いた時点の表示言語です。
	t: &'static Labels,
	/// 開いたファイルの絶対パスです。
	path: PathBuf,
	/// 選択位置と編集履歴です。
	model: Model,
	/// ワーカーへの容量1の要求口です。
	tx: SyncSender<Request>,
	/// ワーカーごとに分離した完了受け取り口です。
	rx: Receiver<Reply>,
	/// 現在の通信状態です。
	state: State,
	/// 書き込み権限と復旧状態による編集可否です。
	writable: bool,
	/// ページ先頭の絶対アドレスです。
	start: u64,
	/// 保存前の原本を最大 PAGE バイト保持します。
	page: Vec<u8>,
	/// エラーや保存完了を状態欄に表示します。
	notice: String,
}

impl Drop for Editor {
	//------------------------------------------------------------------------------
	/** UI スレッドの表示データだけを解放します。ワーカー終了は同期的に待ちません。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		grid::clear();
	}
}

//------------------------------------------------------------------------------
/** 一件だけ選択された通常ファイルを開きます。別の編集中ファイルは破棄の確認なしに置き換えません。 */
//------------------------------------------------------------------------------
pub(super) fn open(slot: &mut Option<Editor>, ui: &mut Screen) -> io::Result<()> {
	let t = ui.layout.language.labels();
	let pane = &ui.panes[ui.active];
	// SAFETY: 所有中の一覧から選択件数だけを同期取得する。
	let count = unsafe { wm::SendMessageW(pane.list, cc::LVM_GETSELECTEDCOUNT, 0, 0) };
	// 単独の通常ファイルだけを編集対象に確定する。
	let Some((_, index)) =
		list::selected_entry(pane).filter(|&(_, i)| count == 1 && !pane.entries[i].is_dir)
	else {
		return status::notice(ui, t.hex_select);
	};
	let path = pane.tabs[pane.current].path.join(&pane.entries[index].name);
	// 同じ文書を開き直して未保存の履歴を失わないよう既存画面を使う。
	if let Some(editor) = slot.as_ref()
		&& editor.path == path
	{
		editor.window.focus();
		return Ok(());
	}
	// 終了確認を取り消した場合は編集中の文書を維持する。
	if !close(slot, ui) {
		return Ok(());
	}
	match Editor::new(ui, path) {
		Ok(editor) => *slot = Some(editor),
		Err(err) => status::notice(ui, &format!("{} ({err})", t.context_error))?,
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 開き直しや編集画面の終了時に、破棄を確認できた場合だけ編集状態を解放して真を返します。 */
//------------------------------------------------------------------------------
fn close(slot: &mut Option<Editor>, ui: &Screen) -> bool {
	// 保存中や破棄の取消時は開いたままにする。
	if !can_close(slot, ui) {
		return false;
	}
	*slot = None;
	true
}

//------------------------------------------------------------------------------
/**
 * 親または編集画面の終了前に UI スレッドで破棄の可否を確認します。
 * 保存中や破棄の取消時は偽を返します。判定結果にかかわらず編集状態を保持します。
 */
//------------------------------------------------------------------------------
pub(super) fn can_close(slot: &Option<Editor>, ui: &Screen) -> bool {
	// 編集画面がない場合は直ちに終了を許可する。
	let Some(editor) = slot.as_ref() else {
		return true;
	};
	// 保存結果を受け取るまで編集画面を維持する。
	if editor.state == State::Saving {
		editor.window.focus();
		return false;
	}
	// 未保存の上書きがある場合は破棄の同意を得る。
	if !editor.model.changes.is_empty() {
		let hwnd = editor.window.frame.handle;
		// SAFETY: 確認画面のメッセージループで編集を受け付けず、戻るまで親を保持する。
		unsafe { kb::EnableWindow(hwnd, 0) };
		let accepted = workset_dialog::question(ui, editor.t.hex_title, editor.t.hex_discard);
		// SAFETY: 同じ UI スレッドで入力可能な状態へ戻す。
		unsafe { kb::EnableWindow(hwnd, 1) };
		// 確認に失敗した場合も入力を維持する。
		if !matches!(accepted, Ok(true)) {
			editor.window.focus();
			return false;
		}
	}
	true
}

//------------------------------------------------------------------------------
/** 編集画面宛てのメッセージを消費した場合だけ真を返し、主画面のショートカットから隔離します。 */
//------------------------------------------------------------------------------
pub(super) fn input(slot: &mut Option<Editor>, ui: &Screen, msg: &wm::MSG) -> bool {
	// エディターがなければキー操作を主画面へ渡す。
	let Some(editor) = slot.as_mut() else {
		return false;
	};
	let hwnd = editor.window.frame.handle;
	// SAFETY: 同じスレッドで所有する編集画面の親子関係だけを照合する。
	if msg.hwnd != hwnd && unsafe { wm::IsChild(hwnd, msg.hwnd) } == 0 {
		return false;
	}
	// 入力処理で終了を求められたときだけ破棄の可否を確認する。
	if editor.input(msg) {
		close(slot, ui);
	}
	true
}

impl Editor {
	//------------------------------------------------------------------------------
	/** UI の生成後に path のオープンを予約します。生成失敗時はファイルを変更しません。 */
	//------------------------------------------------------------------------------
	fn new(ui: &Screen, path: PathBuf) -> io::Result<Self> {
		let t = ui.layout.language.labels();
		let window = Window::new(ui, &path)?;
		let (tx, requests) = mpsc::sync_channel(1);
		let (results, rx) = mpsc::sync_channel(1);
		let source = path.clone();
		std::thread::Builder::new()
			.name("hayate-hex".into())
			.spawn(move || worker(source, requests, results))?;
		let mut editor = Self {
			window,
			t,
			path,
			model: Model::default(),
			tx,
			rx,
			state: State::Opening,
			writable: false,
			start: 0,
			page: Vec::new(),
			notice: String::new(),
		};
		editor.refresh();
		editor.window.focus();
		Ok(editor)
	}

	//------------------------------------------------------------------------------
	/** タイマーで一件の完了を回収します。保存成功時だけファイラーへ再列挙する親を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn poll(&mut self) -> Option<PathBuf> {
		// 応答待ちの要求がない状態では受信処理を行わない。
		if matches!(self.state, State::Idle | State::Failed) {
			return None;
		}
		let result = self.rx.try_recv();
		// まだ結果が来ていない場合は処理中の状態を保つ。
		if matches!(result, Err(TryRecvError::Empty)) {
			return None;
		}
		self.state = State::Idle;
		let mut folder = None;
		// 要求ごとに更新範囲を分け、ページ読込の失敗では既読の範囲を利用できるか調べる。
		match result {
			Ok(Reply::Opened(Ok((len, writable)))) => {
				self.model.len = len;
				self.writable = writable;
			}
			Ok(Reply::Page(start, Ok(bytes))) => {
				self.start = start;
				self.page = bytes;
				// 予期しない短い読み込みでは再発行を繰り返さない。
				if self.page.len() as u64 != (self.model.len - start).min(PAGE as u64) {
					self.fail(io::ErrorKind::UnexpectedEof.into());
				}
			}
			Ok(Reply::Saved(result, writable)) => {
				self.writable = writable;
				// 差分を消すのは保存成功時だけとし、復旧失敗後の再書込は禁止する。
				match result {
					Ok(()) => {
						// 画面に保持している範囲だけ保存後の値に更新し、再読込を避ける。
						for (&pos, &(_, value)) in self
							.model
							.changes
							.range(self.start..self.start + self.page.len() as u64)
						{
							self.page[(pos - self.start) as usize] = value;
						}
						self.model.saved();
						self.notice = self.t.hex_saved.to_owned();
						folder = self.path.parent().map(PathBuf::from);
					}
					Err(_) if !writable => {
						self.state = State::Failed;
						self.notice = self.t.hex_recovery_failed.to_owned();
					}
					Err(e) => self.notice = format!("{} ({e})", self.t.context_error),
				}
			}
			Ok(Reply::Page(_, Err(e))) if !self.page.is_empty() => {
				// 既読の範囲へ戻し、未保存の編集の取り消しや保存を可能にする。
				let l = self.window.layout;
				self.model.top = self.start;
				self.model.locate(self.start, l.cols, l.rows);
				self.notice = format!("{} ({e})", self.t.context_error);
			}
			Ok(Reply::Opened(Err(e)) | Reply::Page(_, Err(e))) => self.fail(e),
			Err(_) => self.fail(io::ErrorKind::BrokenPipe.into()),
		}
		self.refresh();
		folder
	}

	//------------------------------------------------------------------------------
	/** 継続できない I/O エラーを表示します。差分を破棄したり不明な保存を再試行したりしません。 */
	//------------------------------------------------------------------------------
	fn fail(&mut self, e: io::Error) {
		self.notice = format!("{} ({e})", self.t.context_error);
		self.state = State::Failed;
		self.writable = false;
	}

	//------------------------------------------------------------------------------
	/** 容量一件の送信箱に待機せず要求を入れます。通信失敗時には状態欄へ通知します。 */
	//------------------------------------------------------------------------------
	fn send(&mut self, request: Request, next: State) {
		// ワーカーが受け取れる要求に限って応答待ちへ移る。
		if self.tx.try_send(request).is_ok() {
			self.state = next;
		} else {
			self.fail(io::ErrorKind::BrokenPipe.into());
		}
	}

	//------------------------------------------------------------------------------
	/** 可視範囲が現在のページから外れたときだけ読み込みを要求し、古いページは別の位置に表示しません。 */
	//------------------------------------------------------------------------------
	fn refresh(&mut self) {
		let l = self.window.layout;
		let m = &self.model;
		let end = (m.top + l.rows * l.cols).min(m.len);
		let valid = m.top >= self.start && end <= self.start + self.page.len() as u64;
		// 表示範囲が不足した場合も処理中の要求に重ねて読込を依頼しない。
		if !valid && self.state == State::Idle {
			// 前後のページ移動でも境界で往復読み込みにならないよう、少し前から読み込む。
			let start = m.top.saturating_sub(PAGE as u64 / 4) & !4095;
			self.send(Request::Read(start), State::Reading);
		}
		let m = &self.model;
		// 現在位置に対応する有効なページだけを描画に渡す。
		let visible = if valid && self.state != State::Failed {
			&self.page[(m.top - self.start) as usize..(end - self.start) as usize]
		} else {
			&[]
		};
		grid::present(self.window.grid, l, m, visible);
		self.window
			.update(m, self.t, &self.state, self.writable, &self.notice);
	}
}

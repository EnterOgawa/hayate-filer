//------------------------------------------------------------------------------
/*!
 * - ファイル: dialog.rs
 * - 概要: 退避の転送状況と照合結果を表示し、削除の承認をワーカーへ返します
 * - バージョン: 01.01.00
 * - 作成日: 2026/12/27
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

use super::{State, execute};
use crate::win32::{Screen, frame, reconcile, sync_set, view::place, wide};
use std::{
	io,
	path::{Path, PathBuf},
	sync::{Arc, atomic::Ordering::Relaxed, mpsc},
};
use windows_sys::{
	Win32::{Foundation::HWND, UI::WindowsAndMessaging as wm},
	core::w,
};

/// ワーカーが UI に渡す確認要求または確定結果
enum Notice {
	/// 明示的な承認が届くまで元のフォルダを維持する
	Confirm(mpsc::Sender<bool>),
	/// 退避または中止処理の結果
	Done(io::Result<()>),
}

//------------------------------------------------------------------------------
/** UI スレッドで control に text を複製します */
//------------------------------------------------------------------------------
fn text(control: HWND, text: &str) {
	// SAFETY: モーダル画面が所有するコントロールへ終端付き文字列を同期で渡す
	unsafe {
		wm::SetWindowTextW(control, wide(text).as_ptr());
	}
}

//------------------------------------------------------------------------------
/** 画面に表示する処理段階、件数、転送量をワーカーの共有値から組み立てます */
//------------------------------------------------------------------------------
fn progress(state: &State) -> String {
	let phase = state.phase.load(Relaxed);
	let (title, files, bytes) = match phase {
		0 => return format!("調査中　{} 件", state.copy.scanned.load(Relaxed)),
		4 => {
			return format!(
				"退避可否の確認中　{} / {} 件",
				state.count.load(Relaxed),
				state.total.load(Relaxed)
			);
		}
		1 if state.copy.created.load(Relaxed) < state.folders.load(Relaxed) => {
			return format!(
				"フォルダ作成中　{} / {} 件",
				state.copy.created.load(Relaxed),
				state.folders.load(Relaxed)
			);
		}
		1 => (
			"高速コピー中",
			state.copy.done.load(Relaxed),
			state.copy.bytes.load(Relaxed),
		),
		_ => (
			if phase == 2 {
				"全ファイルを照合中"
			} else {
				"再照合・原本の削除中"
			},
			state.count.load(Relaxed),
			state.bytes.load(Relaxed),
		),
	};
	format!(
		"{title}　{files} / {} 件　{:.1} / {:.1} MiB",
		state.total.load(Relaxed),
		bytes as f64 / 1048576.,
		state.size.load(Relaxed) as f64 / 1048576.
	)
}

//------------------------------------------------------------------------------
/// 退避画面の操作段階です
enum Step {
	/// 利用者が開始を押すまでファイルを扱わない
	Ready,
	/// 転送、照合、削除の処理中
	Running,
	/// 削除の承認待ち
	Confirm(mpsc::Sender<bool>),
	/// 結果を表示中
	Done,
}

/// 主画面の入力を妨げずにワーカーの完了を回収する退避画面です
pub(in crate::win32) struct Offload {
	/// 画面と子コントロールを所有する枠
	frame: frame::Frame,
	/// 件数と容量
	status: HWND,
	/// 対象のパスとエラー
	details: HWND,
	/// 安全上の案内
	note: HWND,
	/// 初回転送の開始
	go: HWND,
	/// 開始操作の重複で確定しないよう独立させた最終承認
	approve: HWND,
	/// 中止と閉じる操作
	cancel: HWND,
	/// 選択時の元パス
	source: PathBuf,
	/// 確認中も元と転送先への重複した変更を防ぎます
	claim: Option<std::sync::Arc<crate::win32::file_job::reservation::Reservation>>,
	/// 退避先の親
	base: PathBuf,
	/// 共有する進捗
	state: Arc<State>,
	/// 所有するワーカーだけからの応答
	rx: Option<mpsc::Receiver<Notice>>,
	/// 承認を受け付ける段階
	step: Step,
}

impl Drop for Offload {
	//------------------------------------------------------------------------------
	/** 画面の破棄時はワーカーの次の変更を止め、終了を待ちません */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		self.state.copy.stop.store(true, Relaxed);
	}
}

impl Offload {
	//------------------------------------------------------------------------------
	/** UI スレッドで src の退避先を選びます。取消・画面作成失敗ではファイルを変更しません */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn new(ui: &Screen, src: &Path) -> io::Result<Option<Self>> {
		let Some(base) = sync_set::browse(
			ui.frame.handle,
			"退避先の親フォルダを選択（同名フォルダを新規作成）",
		) else {
			return Ok(None);
		};
		Self::create(ui, src, PathBuf::from(base)).map(Some)
	}

	//------------------------------------------------------------------------------
	/** 同じ UI スレッドで src と base を表示します。開始操作までワーカーを起動しません */
	//------------------------------------------------------------------------------
	fn create(ui: &Screen, src: &Path, base: PathBuf) -> io::Result<Self> {
		let target = base.join(src.file_name().ok_or(io::ErrorKind::InvalidInput)?);
		let paths = format!(
			"元の場所　{}\r\n退避先　　{}",
			src.display(),
			target.display()
		);
		let u = ui.frame.px.max(12);
		let title = format!("フォルダの退避とリンク置換 — {}", crate::TITLE);
		let window = frame::popup(&ui.frame, "HayateFiler.Offload", &title, 46 * u, 23 * u)?;
		let status = frame::child(
			&window,
			w!("STATIC"),
			"コピーと全件照合の後、削除前にもう一度確認します。",
			0,
			10,
		)?;
		let details = frame::child(
			&window,
			w!("EDIT"),
			&paths,
			wm::WS_BORDER
				| wm::WS_VSCROLL
				| wm::WS_TABSTOP
				| (wm::ES_READONLY | wm::ES_MULTILINE | wm::ES_AUTOVSCROLL) as u32,
			11,
		)?;
		let note = frame::child(
			&window,
			w!("STATIC"),
			"退避先には新しいフォルダを作成します。既存のフォルダには上書きしません。\r\nリンクの作成には開発者モードまたは作成権限が必要です。",
			0,
			12,
		)?;
		let go = frame::child(
			&window,
			w!("BUTTON"),
			"コピーと照合を開始",
			wm::WS_TABSTOP,
			20,
		)?;
		let approve = frame::child(
			&window,
			w!("BUTTON"),
			"リンクに置換して原本を完全削除",
			wm::WS_TABSTOP,
			21,
		)?;
		let cancel = frame::child(&window, w!("BUTTON"), "キャンセル", wm::WS_TABSTOP, 2)?;
		place(status, u, u, 44 * u, 2 * u)?;
		place(details, u, 3 * u, 44 * u, 10 * u)?;
		place(note, u, 14 * u, 44 * u, 4 * u)?;
		place(go, 14 * u, 19 * u, 21 * u, 2 * u)?;
		place(approve, u, 19 * u, 23 * u, 2 * u)?;
		place(cancel, 36 * u, 19 * u, 9 * u, 2 * u)?;
		// SAFETY: 同じ UI スレッドで所有している枠と子を表示する
		unsafe {
			wm::ShowWindow(approve, wm::SW_HIDE);
			wm::ShowWindow(window.handle, wm::SW_SHOW);
			wm::SetForegroundWindow(window.handle);
			windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(cancel);
		}
		Ok(Self {
			frame: window,
			status,
			details,
			note,
			go,
			approve,
			cancel,
			source: src.to_owned(),
			claim: None,
			base,
			state: Arc::default(),
			rx: None,
			step: Step::Ready,
		})
	}

	//------------------------------------------------------------------------------
	/** 未完了の変更がある間だけ真を返します */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn busy(&self) -> bool {
		!matches!(self.step, Step::Done)
	}

	//------------------------------------------------------------------------------
	/** 固定した二つのパスでワーカーを起動します。照合後は画面からの明示的な承認だけを受け付けます */
	//------------------------------------------------------------------------------
	fn begin(&mut self) -> io::Result<()> {
		let (tx, rx) = mpsc::channel();
		let claim = Some(crate::win32::file_job::reservation::Reservation::transfer(
			std::slice::from_ref(&self.source),
			&self.base,
			true,
		)?);
		let source = self.source.clone();
		let dest = self.base.clone();
		let state = self.state.clone();
		std::thread::Builder::new()
			.name("hayate-offload".into())
			.spawn(move || {
				let result = execute(&source, &dest, &state, || {
					let (send, answer) = mpsc::channel();
					tx.send(Notice::Confirm(send)).is_ok() && answer.recv() == Ok(true)
				});
				let _ = tx.send(Notice::Done(result));
			})?;
		self.claim = claim;
		self.rx = Some(rx);
		text(
			self.note,
			"中止した場合も転送済みのファイルは退避先に残ります。",
		);
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** UI タイマーで進捗を表示し、終了時に元と先の一覧を更新します。照合失敗時は理由を画面に残します */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn poll(&mut self, ui: &mut Screen) -> io::Result<()> {
		let Some(rx) = &self.rx else {
			return Ok(());
		};
		let result = match rx.try_recv() {
			Ok(Notice::Done(r)) => r,
			Err(mpsc::TryRecvError::Disconnected) => Err(io::Error::other(
				"処理が終了しました。両方の場所を確認してください。",
			)),
			Err(mpsc::TryRecvError::Empty) => {
				if matches!(self.step, Step::Running) {
					let line = if self.state.copy.stop.load(Relaxed) {
						"停止処理中…".to_string()
					} else {
						progress(&self.state)
					};
					text(self.status, &line);
				}
				return Ok(());
			}
			Ok(Notice::Confirm(reply)) => {
				if self.state.copy.stop.load(Relaxed) {
					let _ = reply.send(false);
					return Ok(());
				}
				self.step = Step::Confirm(reply);
				text(
					self.status,
					&format!(
						"全 {} ファイル、{} バイトの内容が一致しました。",
						self.state.total.load(Relaxed),
						self.state.bytes.load(Relaxed)
					),
				);
				text(
					self.note,
					"元の場所をリンクに置き換え、再照合した原本を順次完全削除します。\r\n以後はリンク先を直接操作します。退避先に接続できないと開けません。",
				);

				text(self.cancel, "原本を残す");
				// SAFETY: 画面を操作中の場合のみ、削除を承認しない側へフォーカスを移す
				unsafe {
					wm::ShowWindow(self.approve, wm::SW_SHOWNA);
					if wm::GetForegroundWindow() == self.frame.handle {
						windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(self.cancel);
					}
				}
				return Ok(());
			}
		};
		self.rx = None;
		self.claim = None;
		self.step = Step::Done;
		match result {
			Ok(()) => {
				text(
					self.status,
					"退避が完了しました。元のパスからリンク先を開けます。",
				);
				text(
					self.note,
					"リンク先のデータを削除すると元の場所からも参照できなくなります。",
				);
			}
			Err(e) if e.kind() == io::ErrorKind::Interrupted => {
				text(self.status, "退避を中止しました。");
				text(self.note, "原本と転送済みのファイルは残っています。");
			}
			Err(e) => {
				text(self.status, "退避を完了できませんでした。");
				text(
					self.details,
					&format!(
						"{e}\r\n元の場所　{}\r\n退避先の親　{}",
						self.source.display(),
						self.base.display()
					),
				);
				text(
					self.note,
					"転送済みのデータは削除していません。上記の場所を確認してください。",
				);
			}
		}
		text(self.cancel, "閉じる");
		reconcile(ui, Some(&self.base), self.source.parent())
	}

	//------------------------------------------------------------------------------
	/** この画面宛ての入力だけを配送します。処理中の閉じる操作はワーカーの次の変更を止めます */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn input(slot: &mut Option<Self>, msg: &wm::MSG) -> bool {
		use windows_sys::Win32::UI::Input::KeyboardAndMouse as kb;
		let Some(d) = slot else {
			return false;
		};
		let h = d.frame.handle;
		// SAFETY: 同一 UI スレッドで所有するウィンドウの親子関係だけを照会する
		if msg.hwnd != h && unsafe { wm::IsChild(h, msg.hwnd) } == 0 {
			return false;
		}
		let down = msg.message == wm::WM_KEYDOWN;
		let key = msg.wParam as u16;
		if (msg.message == frame::COMMAND && msg.wParam == 2) || (down && key == kb::VK_ESCAPE) {
			if d.rx.is_none() {
				*slot = None;
			} else {
				d.state.copy.stop.store(true, Relaxed);
				if let Step::Confirm(reply) = &d.step {
					let _ = reply.send(false);
				}
				d.step = Step::Running;
				// SAFETY: 対話操作を終了して承認ボタンを隠す
				unsafe {
					wm::ShowWindow(d.go, wm::SW_HIDE);
					wm::ShowWindow(d.approve, wm::SW_HIDE);
				}
			}
		} else if msg.message == frame::COMMAND && matches!(msg.wParam, 20 | 21) {
			match &d.step {
				Step::Ready if msg.wParam == 20 => {
					if let Err(e) = d.begin() {
						text(d.status, &e.to_string());
						return true;
					}
				}
				Step::Confirm(reply) if msg.wParam == 21 => {
					let _ = reply.send(true);
					text(
						d.note,
						"途中で停止した場合は未削除の原本を元の親フォルダに残します。",
					);
				}
				_ => return true,
			}
			d.step = Step::Running;
			text(d.cancel, "中止");
			// SAFETY: 所有するボタンを隠し、同じ画面の中止ボタンに入力を移す
			unsafe {
				wm::ShowWindow(d.go, wm::SW_HIDE);
				wm::ShowWindow(d.approve, wm::SW_HIDE);
				kb::SetFocus(d.cancel);
			}
		} else {
			// SAFETY: 画面配下のメッセージを一度だけ標準配送する
			unsafe {
				if !(down
					&& matches!(key, kb::VK_TAB | kb::VK_RETURN)
					&& wm::IsDialogMessageW(h, msg) != 0)
				{
					wm::TranslateMessage(msg);
					wm::DispatchMessageW(msg);
				}
			}
		}
		true
	}
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: queue.rs
 * - 概要: 転送待ちの項目を受付順に管理します。
 * - バージョン: 01.02.00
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

use super::{Dialog, Entry, controls::*, worker::Action};
use std::{
	collections::{HashSet, VecDeque},
	path::PathBuf,
	sync::{Arc, Mutex},
};
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

/// 操作時の送受信方向と一覧上の実体です。
pub(super) struct Item {
	/// 同名でも取り消した行と再追加した行を区別する番号です。
	id: usize,
	/// ローカルからの送信なら真です。
	pub sending: bool,
	/// 追加時のファイル名と属性です。
	pub file: Entry,
	/// バスケットだけが持つ送信元の絶対パスです。通常の送受信は現在地を使います。
	pub source: Option<PathBuf>,
}

/// ロック内では通信や UI 呼び出しを行いません。
#[derive(Default)]
struct State {
	/// 未着手の項目だけを入れます。
	waiting: VecDeque<Item>,
	/// 同じ方向とファイル名の重複を除きます。
	names: HashSet<(bool, String)>,
	/// 発行済みの最終番号です。
	serial: usize,
	/// 取り出し済みの件数です。
	started: usize,
}

/// 同じ接続・両側の現在地を固定している間だけ共有するキューです。
#[derive(Clone, Default)]
pub(super) struct Queue(Arc<Mutex<State>>);

impl Queue {
	//------------------------------------------------------------------------------
	/** 転送方向、ファイルと一括送信の元パスを保持し、追加行の番号を返します。重複を拒否します。 */
	//------------------------------------------------------------------------------
	pub(super) fn push(
		&self,
		sending: bool,
		file: Entry,
		source: Option<PathBuf>,
	) -> Option<usize> {
		let mut q = self.0.lock().ok()?;
		// 同名でも逆方向の転送は許し、同じ向きの重複を防ぐ。
		if !q.names.insert((sending, file.name.clone())) {
			return None;
		}
		q.serial += 1;
		let id = q.serial;
		q.waiting.push_back(Item {
			id,
			sending,
			file,
			source,
		});
		Some(id)
	}

	//------------------------------------------------------------------------------
	/** ワーカーで開始する項目を取り出し、現在の順番と全件数を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn take(&self) -> Option<(Item, usize, usize)> {
		let mut q = self.0.lock().ok()?;
		let item = q.waiting.pop_front()?;
		q.started += 1;
		Some((item, q.started, q.started + q.waiting.len()))
	}

	//------------------------------------------------------------------------------
	/** 表示番号がまだ待機中なら取り消します。実行中の行や別の行は取り消しません。 */
	//------------------------------------------------------------------------------
	fn cancel(&self, id: usize) {
		// 取り消し対象がまだ待機中のときだけ重複判定用の名前も解放する。
		if let Ok(mut q) = self.0.lock()
			&& let Some(i) = q.waiting.iter().position(|v| v.id == id)
			&& let Some(item) = q.waiting.remove(i)
		{
			q.names.remove(&(item.sending, item.file.name));
		}
	}
	//------------------------------------------------------------------------------
	/** 開始済みの項目を除いた最初の番号を返します。 */
	//------------------------------------------------------------------------------
	fn front(&self) -> Option<usize> {
		self.0.lock().ok()?.waiting.front().map(|v| v.id)
	}
}

impl Dialog {
	//------------------------------------------------------------------------------
	/** UI から待機一覧に追加します。バスケットは空の列に全件を登録できた場合だけ送信を開始します。 */
	//------------------------------------------------------------------------------
	pub(super) fn enqueue(
		&mut self,
		sending: bool,
		files: impl Iterator<Item = (Entry, Option<PathBuf>)>,
	) {
		let queue = self.queue.get_or_insert_with(Queue::default).clone();
		// 確定した選択順に転送方向を付け、各項目を待機欄に反映する。
		for (file, source) in files {
			let label = format!("{}  {}", if sending { "→" } else { "←" }, file.name);
			let basket = source.is_some();
			// キューに受理された要求にだけ表示行を割り当てる。
			if let Some(id) = queue.push(sending, file, source) {
				let row = self.send(WAITING, wm::LB_ADDSTRING, 0, &label);
				// 待機欄に追加できなかった項目は番号で取り消し、残る選択の処理を続ける。
				if row < 0 {
					queue.cancel(id);
					self.set(STATUS, self.t.ftp_failed);
					// 一括送信は不完全な表示で開始しない。
					if basket {
						self.finish_queue(false);
						return;
					}
					continue;
				}
				// SAFETY: 直前に作成した行に整数の識別子を設定します。
				let assigned = unsafe {
					wm::SendMessageW(
						self.h(WAITING),
						wm::LB_SETITEMDATA,
						row as usize,
						id as isize,
					)
				};
				// 待機中の項目を識別できなければ全件を取り消す。
				if basket && assigned < 0 {
					self.set(STATUS, self.t.ftp_failed);
					self.finish_queue(false);
					return;
				}
			// 重複や待機列の取得失敗でも一括送信は一件も送らない。
			} else if basket {
				self.set(STATUS, self.t.ftp_failed);
				self.finish_queue(false);
				return;
			}
		}
		// 実行中のワーカーがないときだけキューの処理を開始する。
		if !self.busy {
			self.start(Action::Transfer(queue));
			// 開始を受け付けられなかった待機項目を次の転送へ持ち越さない。
			if !self.busy {
				self.finish_queue(false);
			}
		}
		self.sync_queue();
	}

	//------------------------------------------------------------------------------
	/** 待機中に選択された行だけを外します。開始済みなら表示だけを同期します。 */
	//------------------------------------------------------------------------------
	pub(super) fn remove_waiting(&self) {
		let row = self.send(WAITING, wm::LB_GETCURSEL, 0, "");
		// 選択位置とキューの両方が有効なときだけ対象の番号を取り出す。
		if row >= 0
			&& let Some(q) = &self.queue
		{
			let id = self.send(WAITING, wm::LB_GETITEMDATA, row as usize, "") as usize;
			q.cancel(id);
			self.send(WAITING, wm::LB_DELETESTRING, row as usize, "");
			self.sync_queue();
		}
	}

	//------------------------------------------------------------------------------
	/** UI の先頭から開始済みの行を取り除きます。 */
	//------------------------------------------------------------------------------
	pub(super) fn sync_queue(&self) {
		// 完了済みのキューに古い表示状態を反映しない。
		let Some(q) = &self.queue else {
			return;
		};
		let first = q.front();
		// 未着手の先頭番号が現れるか一覧が空になるまで開始済みの行を外す。
		while self.send(WAITING, wm::LB_GETCOUNT, 0, "") > 0
			&& Some(self.send(WAITING, wm::LB_GETITEMDATA, 0, "") as usize) != first
		{
			self.send(WAITING, wm::LB_DELETESTRING, 0, "");
		}
		// 待機行の選択が失われたときだけ次の項目を選び直す。
		if first.is_some() && self.send(WAITING, wm::LB_GETCURSEL, 0, "") < 0 {
			self.send(WAITING, wm::LB_SETCURSEL, 0, "");
		}
		// SAFETY: 所有する待機欄に項目がある場合だけ取消を許可します。
		unsafe {
			windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow(
				self.h(REMOVE_WAITING),
				i32::from(first.is_some() && !self.stopping),
			);
		}
	}

	//------------------------------------------------------------------------------
	/** 完了通知の直前に追加された分だけ再開します。中止・失敗時は残りを送信しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn finish_queue(&mut self, success: bool) {
		// 正常終了の直前に追加された要求だけを次の転送に引き継ぐ。
		if success
			&& let Some(q) = &self.queue
			&& q.front().is_some()
		{
			self.start(Action::Transfer(q.clone()));
			// 再開を受理した場合はキューと待機表示を維持する。
			if self.busy {
				return;
			}
		}
		self.queue = None;
		self.send(WAITING, wm::LB_RESETCONTENT, 0, "");
		self.enable();
	}
}

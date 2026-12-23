//------------------------------------------------------------------------------
/*!
 * - ファイル: ftp.rs
 * - 概要: カレントフォルダと FTP サーバーの間で選択ファイルを転送します。
 * - バージョン: 01.20.00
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

pub(super) mod backup;
mod client;
mod consent;
mod controls;
mod exchange;
mod folder;
mod images;
mod keys;
mod manager;
mod permissions;
mod picker;
mod protocol;
mod queue;
mod sftp;
mod ssh_connect;
pub(super) use ssh_connect::{Connection, open_terminal, terminal_input};
mod sites;
mod vault;
mod worker;

/// 実際の文字数と無関係な保存済み表示です。
const MASK: &str = "••••••••";

/// メニューを閉じた後に入力画面を必要とする操作と、開始時の対象です。
enum Prompt {
	/// 新規名を入力する一覧の識別子です。
	Folder(usize),
	/// 権限の変更前に再確認する項目です。
	Permissions(Entry),
}

use super::{Screen, context, frame, icons, keys as keyboard, list, status, wide};
use crate::language::Labels;
use controls::*;
use protocol::Entry;
use std::{
	cell::RefCell,
	collections::HashSet,
	io,
	path::{Path, PathBuf},
	rc::Rc,
	sync::mpsc::TryRecvError,
};
use windows_sys::Win32::{
	Foundation::HWND,
	UI::{Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
};
use worker::{Action, Worker};

//------------------------------------------------------------------------------
/** UI を起動しない明示的なインポートです。失敗時は既存設定を維持します。 */
//------------------------------------------------------------------------------
pub(crate) fn import_sites(path: &Path) -> io::Result<()> {
	exchange::import(path).map(|_| ())
}

/// 仮想一覧の同期表示にだけ貸し出す不変の明細です。
struct Rows {
	/// 一覧の種別を表示する言語です。
	t: &'static Labels,
	/// 再生成された別の一覧と区別するための表示先です。
	list: HWND,
	/// UI が保持する、最後に確定した順序です。
	items: Vec<Entry>,
	/// この明細の世代に対応するシステム画像です。
	images: images::Cache,
}

thread_local! {
	/// ローカルとリモートの表示を画面の所有スレッドに限定します。
	static ROWS: RefCell<[Option<Rc<Rows>>;2]> = const {RefCell::new([None,None])};
}

/// 同じ画面の生存期間に限りワーカーとの通信路を所有します。
pub(super) struct Dialog {
	/// 所有者の転送画面より先に破棄します。
	manager_frame: Option<frame::Frame>,
	/// 親が存続する間だけ所有します。
	frame: frame::Frame,
	/// 画面内で共有する接続先の一覧です。
	manager: manager::Manager,
	/// 非対応応答を受けた接続条件です。個別の許可を他の接続に使いません。
	plain_offer: Option<sites::Site>,
	/// 確認を経て平文を使用中のとき、接続方式の説明を維持します。
	plain_active: bool,
	/// 未登録のホストに対してのみ、提示された指紋と照合前の入力を保持します。
	trust: Option<(sites::Site, String)>,
	/// 画面作成時の言語です。
	t: &'static Labels,
	/// 送受信対象のローカルパスです。
	folder: PathBuf,
	/// 移動完了後に入力を戻す一覧です。
	navigation: Option<usize>,
	/// 転送中だけワーカーと共有する待機項目です。
	queue: Option<queue::Queue>,
	/// 管理画面で本人確認が通った一時表示の開始時刻です。
	visible_since: Option<std::time::Instant>,
	/// 初回の列挙に引き継ぐファイラーの選択です。
	selected: HashSet<String>,
	/// 通信中も画面を操作できるよう I/O を分離します。
	worker: Worker,
	/// 通信と独立して可視ファイルの画像を取得します。
	images: Option<images::Loader>,
	/// 同じ接続へ重複送信しません。
	busy: bool,
	/// サーバー一覧を確定できた状態です。
	connected: bool,
	/// 停止が確定するまで画面を残します。
	closing: bool,
	/// 停止依頼中は進捗の上書きを防ぎます。
	stopping: bool,
	/// 同じ値の繰り返し描画を抑えます。
	last: (String, u32),
}

impl Drop for Dialog {
	//------------------------------------------------------------------------------
	/** UI 終了時にもワーカーを待たず、表示用の借用を解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		self.worker.cancel();
		ROWS.with_borrow_mut(|rows| *rows = [None, None]);
	}
}

//------------------------------------------------------------------------------
/** メイン画面の通知手順が FTP 専用の一覧だけを識別します。 */
//------------------------------------------------------------------------------
pub(super) fn is_list(id: usize) -> bool {
	matches!(id, LOCAL | REMOTE)
}

//------------------------------------------------------------------------------
/** 同期通知から名前とサイズと画像番号を返します。該当しない行には書き込みません。
 *
 * # Safety
 * 一覧の UI スレッドで LVN_GETDISPINFOW の生存中に限り、通知が指定する文字数まで出力可能なこと。
 */
//------------------------------------------------------------------------------
pub(super) unsafe fn display(info: &mut cc::NMLVDISPINFOW) {
	ROWS.with_borrow(|rows| {
		// 再作成前の一覧から届いた通知には現在の行を渡さない。
		let Some(data) = rows.iter().flatten().find(|r| r.list == info.hdr.hwndFrom) else {
			return;
		};
		let item = &mut info.item;
		// 一覧更新で消えた行の通知は出力先に触れず返す。
		let Some(entry) = data.items.get(item.iItem as usize) else {
			return;
		};
		// 画像欄を要求されたときだけ番号を決定する。
		if item.mask & cc::LVIF_IMAGE != 0 {
			// 画像が届いた行は拡張子による仮表示から切り替える。
			item.iImage = if let Some(image) = data.images.image(item.iItem as usize, entry.dir) {
				image
			// 取得待ちでもリンクであることを区別できる画像を使う。
			} else if entry.link {
				icons::link_index(entry.dir)
			// フォルダにはファイルの拡張子による関連付けを適用しない。
			} else if entry.dir {
				0
			} else {
				Path::new(&entry.name)
					.extension()
					.map_or(1, icons::file_index)
			};
		}
		// サーバーのリンクはフォルダや関連付け画像の上に矢印を重ねる。
		if item.mask & cc::LVIF_STATE != 0 {
			item.state = (item.state & !cc::LVIS_OVERLAYMASK) | data.images.overlay(entry.link);
		}
		// 画像だけの通知や終端すら書けないバッファでは文字列の生成を省く。
		if item.mask & cc::LVIF_TEXT == 0 || item.pszText.is_null() || item.cchTextMax <= 0 {
			return;
		}
		let t = data.t;
		let caption = match item.iSubItem {
			0 => entry.name.clone(),
			1 => entry.size.map_or_else(String::new, |v| format!("{v} B")),
			2 => match (entry.link, entry.dir, entry.transferable) {
				(true, true, _) => t.ftp_dir_link,
				(true, false, true) => t.ftp_file_link,
				(true, false, false) => t.ftp_unresolved,
				(false, true, _) => t.folder,
				(false, false, true) => t.file,
				_ => t.ftp_other,
			}
			.to_owned(),
			3 => entry.permissions.clone().unwrap_or_else(|| "—".to_owned()),
			_ => String::new(),
		};
		let mut used = 0;
		// SAFETY: 終端一文字分を残し、サロゲートペアの途中では切りません。
		unsafe {
			// 表示幅に収まるところまで Unicode の文字単位で列の内容を転記する。
			for ch in caption.chars() {
				// 終端を置けなくなる文字の手前で切り上げる。
				if used + ch.len_utf16() >= item.cchTextMax as usize {
					break;
				}
				// 補助文字を構成する二つの符号単位も順にコピーする。
				for &unit in ch.encode_utf16(&mut [0; 2]).iter() {
					item.pszText.add(used).write(unit);
					used += 1;
				}
			}
			item.pszText.add(used).write(0);
		}
	});
}

//------------------------------------------------------------------------------
/**
 * UI スレッドでバスケットの送信先を owner 上に提示し、承認した接続のみに paths を渡します。
 * 未接続なら画面を開くだけで自動送信しません。取消・受付失敗では案内を返し、画面の失敗は伝播します。
 */
//------------------------------------------------------------------------------
pub(super) fn send_basket(
	ui: &mut Screen,
	owner: HWND,
	paths: Vec<PathBuf>,
) -> io::Result<&'static str> {
	let t = ui.layout.language.labels();
	// 既存の転送画面を主一覧の選択で更新せず、接続と現在地を保持する。
	if ui.ftp.is_none() {
		open(ui)?;
	}
	// 画面生成に失敗した場合は送信を予約しない。
	let Some(dialog) = ui.ftp.as_ref() else {
		return Ok(t.ftp_failed);
	};
	// 進行中の操作や設定変更に重ねて転送を始めない。
	if dialog.busy || dialog.closing || dialog.manager.active || !dialog.connected {
		dialog.show();
		return Ok(t.tool_connect);
	}
	let text = format!(
		"{}\n{}:{}\n{}",
		t.tool_confirm.replace("{count}", &paths.len().to_string()),
		dialog.text(HOST),
		dialog.text(PORT),
		dialog.text(REMOTE_PATH)
	);
	// 未承認の接続へ送信元の内容を渡さない。
	if !super::workset_dialog::question_for(ui, owner, t.tool_send, &text)? {
		return Ok(t.ftp_stopped);
	}
	// 確認後の処理中は接続と現在地を引き続き固定する。
	let dialog = ui.ftp.as_mut().ok_or(io::ErrorKind::NotConnected)?;
	dialog.start(Action::PrepareBasket(paths));
	dialog.show();
	// 受付失敗を送信の完了として表示しない。
	Ok(if dialog.busy {
		t.tool_progress
	} else {
		t.ftp_failed
	})
}

//------------------------------------------------------------------------------
/** ファイラーの選択ファイルを引き継ぎます。作成失敗は主画面に通知し、他の操作を維持します。 */
//------------------------------------------------------------------------------
pub(super) fn open(ui: &mut Screen) -> io::Result<()> {
	let pane = &ui.panes[ui.active];
	let folder = pane.tabs[pane.current].path.clone();
	let selected = list::selected_indices(pane)
		.into_iter()
		.filter_map(|i| pane.entries.get(i))
		.filter(|e| !e.is_dir)
		.filter_map(|e| e.name.to_str().map(String::from))
		.collect();
	let initial = ui.ftp.is_none();
	// 通信ワーカーと画面を初回にまとめて作成し、再表示で接続を失わないようにする。
	if initial {
		let t = ui.layout.language.labels();
		let created = controls::create(ui).and_then(|frame| {
			let worker = Worker::start(folder.clone(), ui.scanner.limit, t)?;
			Ok(Dialog {
				manager_frame: None,
				manager: Default::default(),
				plain_offer: None,
				plain_active: false,
				trust: None,
				frame,
				t,
				folder: folder.clone(),
				navigation: None,
				queue: None,
				visible_since: None,
				selected: HashSet::new(),
				worker,
				images: images::Loader::new().ok(),
				busy: false,
				connected: false,
				closing: false,
				stopping: false,
				last: Default::default(),
			})
		});
		let d = match created {
			Ok(d) => d,
			Err(err) => return status::notice(ui, &format!("{} ({err})", t.ftp_failed)),
		};
		// SAFETY: ツリーの画像リストは親が両方の共有一覧を破棄した後まで所有します。
		unsafe {
			let images =
				wm::SendMessageW(ui.tree, cc::TVM_GETIMAGELIST, cc::TVSIL_NORMAL as usize, 0);
			// ローカルとサーバーの両一覧で主画面と同じ画像番号を使えるようにする。
			for id in [LOCAL, REMOTE] {
				wm::SendMessageW(
					d.h(id),
					cc::LVM_SETIMAGELIST,
					cc::LVSIL_SMALL as usize,
					images,
				);
			}
		}
		ui.ftp = Some(d);
	}
	// 画面の所有権を取得できなければ前面化や更新を行わない。
	let Some(d) = &mut ui.ftp else { return Ok(()) };
	d.show();
	// 接続先の編集中は元の画面の選択を変えない。
	if d.manager.active {
		return Ok(());
	}
	// 進行中の転送が参照するローカルフォルダを維持する。
	if d.busy {
		return status::notice(ui, ui.layout.language.labels().ftp_current);
	}
	d.selected = selected;
	d.folder = folder;
	d.set(LOCAL_PATH, &d.folder.to_string_lossy());
	d.publish(LOCAL, Vec::new());
	d.start(Action::Refresh(d.folder.clone(), ui.scanner.limit, initial));
	// SAFETY: 接続済みなら転送元、未接続ならホストに入力先を移します。
	unsafe {
		// 接続後はファイル選択、接続前は相手先の入力から再開する。
		kb::SetFocus(d.h(if d.connected { LOCAL } else { HOST }));
	}
	Ok(())
}

impl Dialog {
	//------------------------------------------------------------------------------
	/** UI スレッドで既存の転送画面を前面へ移し、接続と選択を保ちます。 */
	//------------------------------------------------------------------------------
	fn show(&self) {
		// SAFETY: 同じ UI スレッドに属する存続中の画面だけを対象とする。
		unsafe {
			// 最小化からの復帰時だけ通常位置を復元し、最大化済みならそのまま前面に出す。
			let mode = if wm::IsIconic(self.frame.handle) != 0 {
				wm::SW_RESTORE
			} else {
				wm::SW_SHOW
			};
			wm::ShowWindow(self.frame.handle, mode);
			wm::SetForegroundWindow(self.active_window());
		}
	}

	//------------------------------------------------------------------------------
	/** 入力と共通項目は開いている管理画面を優先します。 */
	//------------------------------------------------------------------------------
	fn active_window(&self) -> HWND {
		self.manager_frame.as_ref().unwrap_or(&self.frame).handle
	}
	//------------------------------------------------------------------------------
	/** 生成に成功した画面の子を番号で参照します。 */
	//------------------------------------------------------------------------------
	fn h(&self, id: usize) -> HWND {
		// SAFETY: 生存中の親が所有する子を UI スレッドから取得します。
		unsafe {
			let child = wm::GetDlgItem(self.active_window(), id as i32);
			// 管理画面にない一覧などの部品は転送画面から取得する。
			if child.is_null() && self.manager_frame.is_some() {
				wm::GetDlgItem(self.frame.handle, id as i32)
			} else {
				child
			}
		}
	}
	//------------------------------------------------------------------------------
	/** 入力値をローカル配列に読み、画面を変更せず返します。 */
	//------------------------------------------------------------------------------
	fn text(&self, id: usize) -> String {
		let h = self.h(id);
		// SAFETY: 標準編集欄を同期で読み、終端を含めた領域を確保します。
		unsafe {
			let mut buf =
				zeroize::Zeroizing::new(vec![0; wm::GetWindowTextLengthW(h) as usize + 1]);
			let n = wm::GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32);
			String::from_utf16_lossy(&buf[..n as usize])
		}
	}
	//------------------------------------------------------------------------------
	/** 文字列は標準部品に同期複製し、ポインターを保持しません。 */
	//------------------------------------------------------------------------------
	fn set(&self, id: usize, text: &str) {
		// SAFETY: 終端付き配列を呼出中だけ貸します。
		unsafe {
			wm::SetWindowTextW(self.h(id), zeroize::Zeroizing::new(wide(text)).as_ptr());
		}
	}
	//------------------------------------------------------------------------------
	/** 要求の受理可否に合わせてボタンと接続情報欄の状態を揃えます。 */
	//------------------------------------------------------------------------------
	fn enable(&self) {
		let idle = !self.busy && !self.closing;
		// 保存したパスワードを表示するボタンは管理画面だけで更新する。
		if self.manager.active {
			// SAFETY: このボタンは管理画面だけで生成します。
			unsafe {
				kb::EnableWindow(
					self.h(REVEAL),
					i32::from(idle && self.saved_target().is_some()),
				);
			}
		}
		self.set(
			CONNECT,
			// 接続中のボタン操作が切断になることを明示する。
			if self.connected {
				self.t.ftp_disconnect
			// 再確認中は今回限りの平文接続であることを示す。
			} else if self.plain_offer.is_some() {
				self.t.ftp_plain_once
			} else {
				self.t.ftp_connect
			},
		);
		// 入力欄と操作ボタンを一巡し、現在の接続状態で受け付ける操作に絞る。
		for id in [
			HOST,
			PORT,
			USER,
			PASSWORD,
			REMEMBER,
			CONNECT,
			CANCEL,
			REMOVE_WAITING,
			LOCAL,
			REMOTE,
			IMPORT,
			EXPORT,
			KEY_FILE,
			BROWSE,
			PIN,
			PRESENTED,
			TRUST,
			INITIAL,
			MANAGER,
			SITES,
			SITE_NAME,
			DELETE_SITE,
			NEW_SITE,
			DUPLICATE,
			SITE_LIST,
			SECURITY,
			BACK,
		] {
			let enabled = match id {
				REMEMBER => idle && !self.connected,
				TRUST => idle && self.manager.active && self.trust.is_some(),
				KEY_FILE | BROWSE | PIN | PRESENTED => idle && !self.connected && self.ssh(),
				INITIAL | IMPORT | EXPORT => idle && !self.connected,
				DELETE_SITE | DUPLICATE => idle && self.manager.has_selection(),
				MANAGER | SITES | SITE_NAME | NEW_SITE | SITE_LIST | SECURITY | BACK | HOST
				| PORT | USER | PASSWORD => idle && !self.connected,
				CANCEL => self.busy && !self.stopping,
				CONNECT => idle && self.trust.is_none(),
				REMOVE_WAITING => self.queue.is_some() && !self.stopping,
				LOCAL | REMOTE if self.queue.is_some() => !self.stopping && !self.closing,
				LOCAL => idle,
				_ => idle && self.connected,
			};
			// SAFETY: 画面が所有する子の入力可能状態だけを変更します。
			unsafe {
				kb::EnableWindow(self.h(id), i32::from(enabled));
			}
		}
	}
	//------------------------------------------------------------------------------
	/** 同期通知に渡す一覧を差し替えてから件数を確定し、前の選択を別の行に流用しません。 */
	//------------------------------------------------------------------------------
	fn publish(&self, id: usize, items: Vec<Entry>) {
		let list = self.h(id);
		let data = Rc::new(Rows {
			list,
			items,
			t: self.t,
			images: self
				.images
				.as_ref()
				.map_or_else(Default::default, |loader| loader.cache(id)),
		});
		// SAFETY: 件数と選択操作は子の生存中に同じスレッドから同期送信します。
		unsafe {
			wm::SendMessageW(list, cc::LVM_SETITEMCOUNT, 0, 0);
			ROWS.with_borrow_mut(|v| v[id - LOCAL] = Some(data.clone()));
			wm::SendMessageW(list, cc::LVM_SETITEMCOUNT, data.items.len(), 0);
			// 元の一覧から引き継いだファイル名はローカル側だけで使う。
			if id == LOCAL && !self.selected.is_empty() {
				let mut first = true;
				// 更新後も残っている名前を一覧順に探し、複数選択を復元する。
				for (i, _) in data
					.items
					.iter()
					.enumerate()
					.filter(|(_, e)| self.selected.contains(&e.name))
				{
					let mut state = cc::LVIS_SELECTED;
					// 最初の一致行だけにフォーカスを与え、表示位置を揃える。
					if first {
						state |= cc::LVIS_FOCUSED;
						wm::SendMessageW(list, cc::LVM_ENSUREVISIBLE, i, 0);
						first = false;
					}
					let _ = context::select(list, i, state);
				}
			}
		}
	}
	//------------------------------------------------------------------------------
	/** 選択位置を確定済みの項目に変換し、表示用文字列は操作対象に戻しません。 */
	//------------------------------------------------------------------------------
	fn selection(&self, id: usize) -> Vec<Entry> {
		// 行情報がまだ届いていない一覧は選択なしとして扱う。
		let Some(rows) = ROWS.with_borrow(|r| r[id - LOCAL].clone()) else {
			return Vec::new();
		};
		let mut result = Vec::new();
		let mut i = usize::MAX;
		// 次の選択行がなくなるまで、一覧順に転送候補を確定する。
		loop {
			// SAFETY: 所有一覧の次の選択行番号を取得するだけです。
			i = unsafe {
				wm::SendMessageW(
					rows.list,
					cc::LVM_GETNEXTITEM,
					i,
					cc::LVNI_SELECTED as isize,
				)
			} as usize;
			// 末尾の通知や一覧外の番号を受けたら、取得済みの行までを返す。
			let Some(entry) = rows.items.get(i) else {
				break;
			};
			result.push(entry.clone());
		}
		result
	}
	//------------------------------------------------------------------------------
	/** 同じ接続では常に一件だけ実行し、通信路が閉じたときは失敗を表示します。 */
	//------------------------------------------------------------------------------
	fn start(&mut self, action: Action) {
		self.plain_offer = None;
		let navigation = match &action {
			Action::Enter(_) | Action::CreateRemote(_) | Action::Chmod(..) => Some(REMOTE),
			Action::Local(_) | Action::CreateLocal(_) => Some(LOCAL),
			_ => None,
		};
		self.busy = self.worker.submit(action);
		self.navigation = navigation.filter(|_| self.busy);
		self.last = Default::default();
		self.progress(0);
		self.set(
			STATUS,
			// ワーカーが要求を受理した場合だけ処理中の表示を出す。
			if self.busy {
				self.t.ftp_busy
			} else {
				self.t.ftp_failed
			},
		);
		self.enable();
	}
	//------------------------------------------------------------------------------
	/** 進捗バーを 0 から 100 の範囲で更新します。 */
	//------------------------------------------------------------------------------
	fn progress(&self, value: u32) {
		// SAFETY: 標準の進捗バーへ数値だけを送ります。
		unsafe {
			wm::SendMessageW(self.h(PROGRESS), cc::PBM_SETPOS, value as usize, 0);
		}
	}
	//------------------------------------------------------------------------------
	/** 接続条件の変更や別操作で先の平文接続の提案を破棄します。 */
	//------------------------------------------------------------------------------
	fn revoke_plain(&mut self) {
		// 平文接続の再確認を取り消す際は、入力済みの資格情報も使い回さない。
		if self.plain_offer.take().is_some() {
			self.clear_password();
			self.set(STATUS, self.t.ftp_ready);
			self.explain();
			self.enable();
		}
	}
	//------------------------------------------------------------------------------
	/** 停止を要求し、処理結果の到着まではワーカーと画面を保持します。 */
	//------------------------------------------------------------------------------
	fn stop(&mut self) {
		self.stopping = true;
		self.worker.cancel();
		self.set(STATUS, self.t.ftp_stopping);
		self.enable();
	}
	//------------------------------------------------------------------------------
	/** 接続開始時に登録候補を固定します。認証前の照合や平文の再確認ではまだ保存しません。 */
	//------------------------------------------------------------------------------
	fn connect(&mut self, register: bool) {
		// 未入力や不正な接続条件をワーカーへ送らない。
		let Some(mut site) = self.site() else {
			self.set(STATUS, self.t.ftp_invalid);
			return;
		};
		let register = register || self.manager.pending.as_ref() == Some(&site);
		// 今回の登録または照合待ちだった登録の候補を接続前に確定する。
		let registration = if register {
			match self.prepare_registration(&mut site) {
				Ok(change) => change,
				Err(reason) => {
					self.set(STATUS, reason);
					return;
				}
			}
		} else {
			None
		};
		// 管理画面から転送画面に戻れなければ接続を始めない。
		if self.manager.active && self.manage(false).is_err() {
			self.set(STATUS, self.t.ftp_failed);
			return;
		}
		self.plain_active = self.plain_offer.take().as_ref() == Some(&site) && site.prefer_tls;
		let remember = (register || self.registered(&site)).then(|| self.remember());
		let value = zeroize::Zeroizing::new(self.text(PASSWORD));
		// 保存済みを示す伏せ字を実際のパスワードとして送らない。
		let password = if self.manager.masked.is_some() && value.as_str() == MASK {
			// 登録先・保存設定・ログイン情報のどれかが変わったら再入力を求める。
			if !self.registered(&site)
				|| remember != Some(true)
				|| !self
					.manager
					.masked
					.as_ref()
					.is_some_and(|s| s.same_login(&site))
			{
				self.clear_password();
				self.set(STATUS, self.t.ftp_invalid);
				return;
			}
			None
		} else {
			Some(value)
		};
		// 初回のホスト鍵確認に入力を引き継ぐ場合だけパスワード欄を維持する。
		if !site.sftp || !site.fingerprint.is_empty() {
			self.clear_password();
		}
		self.set(PRESENTED, "");
		self.manager.pending = registration.as_ref().map(|_| site.clone());
		self.start(Action::Connect(worker::Login {
			registration,
			site,
			password,
			remember,
			plain_once: self.plain_active,
		}));
	}

	//------------------------------------------------------------------------------
	/** 所有画面が前面のときだけ一覧に入力を戻し、未選択なら先頭行を選びます。 */
	//------------------------------------------------------------------------------
	fn focus_list(&self, id: usize) {
		let list = self.h(id);
		// SAFETY: 同じスレッドで所有する一覧の件数と前面状態を照会します。
		unsafe {
			// 非同期処理の完了で別画面のフォーカスを奪わない。
			if wm::GetForegroundWindow() != self.frame.handle {
				return;
			}
			kb::SetFocus(list);
			// 既存の選択を尊重し、項目がある未選択の一覧だけ先頭に合わせる。
			if wm::SendMessageW(list, cc::LVM_GETITEMCOUNT, 0, 0) > 0
				&& wm::SendMessageW(list, cc::LVM_GETSELECTEDCOUNT, 0, 0) == 0
			{
				let _ = context::select(list, 0, cc::LVIS_SELECTED | cc::LVIS_FOCUSED);
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 選択済みの通常ファイルだけを確認付き削除に渡します。通信中と不正な混在選択は拒否します。 */
	//------------------------------------------------------------------------------
	fn remove_files(&mut self, id: usize, files: Vec<Entry>) {
		// 待機中の転送元を削除せず、管理画面の登録削除とも区別する。
		if self.busy
			|| self.closing
			|| self.manager.active
			|| (id == REMOTE && !self.connected)
			|| files.is_empty()
		{
			return;
		}
		// 選択にリンクやフォルダを含む場合は一部だけ削除しない。
		if files.iter().any(|e| e.dir || e.link || !e.transferable) {
			self.set(STATUS, self.t.ftp_unsafe);
			return;
		}
		self.start(Action::Remove {
			remote: id == REMOTE,
			files,
		});
	}

	//------------------------------------------------------------------------------
	/** 右クリック位置で送受信・削除を開始するか、入力を要する操作と対象を返します。取消時は変更しません。 */
	//------------------------------------------------------------------------------
	fn transfer_menu(&mut self, source: HWND, position: isize) -> io::Result<Option<Prompt>> {
		// 一覧以外の右クリックで転送方向を決めない。
		let Some(id) = [LOCAL, REMOTE].into_iter().find(|&id| self.h(id) == source) else {
			return Ok(None);
		};
		let point = context::locate(source, position)?;
		let files = self.selection(id);
		// フォルダや転送不可の項目を含む選択から一部だけを送信しない。
		let transferable = !files.is_empty() && files.iter().all(|e| !e.dir && e.transferable);
		// 呼び出し元の一覧を転送元としてメニューの操作を確定する。
		let command = if id == LOCAL { UPLOAD } else { DOWNLOAD };
		const REMOVE_FILE: usize = 1;
		let mut choices = Vec::new();
		// 未接続のローカル側には送信項目を出さない。
		if transferable && self.connected {
			choices.push((command, self.t.ftp_send_other.into()));
		}
		// 処理中のファイルやリンクは削除候補にしない。
		if transferable && !self.busy && !files.iter().any(|entry| entry.link) {
			choices.push((REMOVE_FILE, self.t.ftp_delete.into()));
		}
		const CREATE: usize = 2;
		// 空欄または転送可能な選択に限り、現在地の直下にフォルダを追加する。
		if !self.busy && (files.is_empty() || transferable) {
			choices.push((CREATE, format!("{}\tCtrl+Shift+N", self.t.ftp_new_folder)));
		}
		const TERMINAL: usize = 4;
		if !self.busy && self.connected && self.ssh() && id == REMOTE {
			choices.push((TERMINAL, self.t.tool_open_ssh.to_owned()));
		}
		const CHMOD: usize = 3;
		// リンクを経由せず、サーバー上で選んだ一件の権限だけを扱う。
		if !self.busy
			&& id == REMOTE
			&& let [entry] = files.as_slice()
			&& !entry.link
			&& (entry.dir || entry.transferable)
		{
			choices.push((CHMOD, self.t.ftp_change_permissions.into()));
		}
		// 転送中の空欄には操作がない。
		if choices.is_empty() {
			return Ok(None);
		}
		// 選択を確定した後のメニュー取消では何もしない。
		match context::item_menu(self.frame.handle, point, &choices)? {
			TERMINAL => self.start(Action::Terminal),
			CREATE => return Ok(Some(Prompt::Folder(id))),
			CHMOD => return Ok(files.into_iter().next().map(Prompt::Permissions)),
			REMOVE_FILE => self.remove_files(id, files),
			selected if selected == command => {
				self.enqueue(id == LOCAL, files.into_iter().map(|entry| (entry, None)))
			}
			_ => {}
		}
		Ok(None)
	}

	//------------------------------------------------------------------------------
	/** 編集前の登録情報と保存済みマスクが一致する場合だけ対象を返します。 */
	//------------------------------------------------------------------------------
	fn saved_target(&self) -> Option<sites::Site> {
		// 未接続の管理画面で保存を選んでいる場合にだけ表示対象を調べる。
		if !self.manager.active || !self.remember() || self.connected {
			return None;
		}
		let site = self.manager.masked.as_ref()?;
		(self.manager.matches_saved(site)
			&& self.site().as_ref() == Some(site)
			&& zeroize::Zeroizing::new(self.text(PASSWORD)).as_str() == MASK)
			.then(|| site.clone())
	}

	//------------------------------------------------------------------------------
	/** 専用表示欄を空にし、通信に使う元の入力欄を戻します。 */
	//------------------------------------------------------------------------------
	fn hide_preview(&mut self) {
		// 既に非表示の場合や管理画面を閉じた後は専用欄に触れない。
		if self.visible_since.take().is_none() || !self.manager.active {
			return;
		}
		self.set(PREVIEW, "");
		// SAFETY: 両方とも所有する管理画面の子です。
		unsafe {
			wm::ShowWindow(self.h(PREVIEW), wm::SW_HIDE);
			wm::ShowWindow(self.h(PASSWORD), wm::SW_SHOW);
		}
		self.set(REVEAL, self.t.ftp_reveal);
		self.set(STATUS, self.t.ftp_hint);
	}

	//------------------------------------------------------------------------------
	/** ボタンとキーの実行条件を共通化します。入力不備や中止時は既存ファイルを維持します。 */
	//------------------------------------------------------------------------------
	fn command(&mut self, id: usize) {
		// ワーカーへの重複要求を避け、待機項目の整理と中止だけを受け付ける。
		if self.busy {
			// 停止要求後はキューを確定させたまま完了を待つ。
			if id == REMOVE_WAITING && self.queue.is_some() && !self.stopping {
				self.remove_waiting();
			// 実行中の項目は待ち行列から直接取り除かず停止を要求する。
			} else if id == CANCEL {
				self.stop();
			}
			return;
		}
		let visible = self.visible_since.is_some();
		self.hide_preview();
		// 表示中に再度押された場合は隠すだけで再認証を始めない。
		if id == REVEAL {
			// 対応する保存情報が現在も選択されている場合に限り本人確認へ進む。
			if !visible && let Some(site) = self.saved_target() {
				self.start(Action::Verify(self.active_window() as isize, site));
			}
			return;
		}
		// 接続の再試行以外では平文接続の提案を持ち越さない。
		if id != CONNECT {
			self.revoke_plain();
			// 提示された鍵の確認から離れたら以前の承認候補を無効にする。
			if id != TRUST && self.trust.take().is_some() {
				self.set(PRESENTED, "");
				self.enable();
			}
		}
		match id {
			REMEMBER => {
				// 保存を解除したら入力欄に以前の伏せ字を残さない。
				if !self.remember() && self.manager.masked.is_some() {
					self.clear_password();
				// 保存を選び直しても、手で入力したパスワードは上書きしない。
				} else if self.remember() && self.text(PASSWORD).is_empty() {
					self.show_password();
				}
				self.enable();
			}
			TRUST if self.manager.active => {
				// 一度消費した確認操作を再度実行しない。
				let Some((site, actual)) = self.trust.take() else {
					return;
				};
				// 鍵の提示後に接続先や認証条件が変わった場合は承認を見送る。
				if self.site().as_ref() != Some(&site) || !site.fingerprint.is_empty() || !site.sftp
				{
					self.set(PRESENTED, "");
					self.enable();
					return;
				}
				let register = self.manager.matches_saved(&site)
					|| self.manager.pending.as_ref() == Some(&site);
				self.set(PIN, &actual);
				self.connect(register);
			}
			CONNECT if self.trust.is_some() => self.set(STATUS, self.t.ftp_verify),
			CONNECT if self.connected => self.start(Action::Disconnect),
			CONNECT => self.connect(self.manager.active),
			IMPORT | EXPORT | BROWSE | MANAGER | SITES | SECURITY | SITE_LIST | NEW_SITE
			| DUPLICATE | DELETE_SITE | BACK => self.profile(id),
			REFRESH if !self.manager.active => {
				self.selected = self.selection(LOCAL).into_iter().map(|e| e.name).collect();
				self.start(Action::Reload);
			}
			LOCAL if !self.manager.active => {
				// ローカル側でフォルダ一件を指定したときだけ移動先を確定する。
				if let [entry] = self.selection(LOCAL).as_slice()
					&& entry.dir
				{
					self.start(Action::Local(self.folder.join(&entry.name)));
				}
			}
			UP if self.connected => self.start(Action::Enter("..".into())),
			REMOTE if self.connected => {
				// サーバー側の移動では選択された一つのフォルダ名をそのまま渡す。
				if let [entry] = self.selection(REMOTE).as_slice()
					&& entry.dir
				{
					self.start(Action::Enter(entry.name.clone()));
				}
			}
			_ => {}
		}
	}
}

//------------------------------------------------------------------------------
/** 閉じる操作では実行中の変更の完了を待たず、停止要求を出してタイマーで回収します。 */
//------------------------------------------------------------------------------
pub(super) fn closing(slot: &mut Option<Dialog>) -> bool {
	// 終了要求後もワーカーの結果を受け取るまで画面の状態を保持する。
	if let Some(d) = slot
		&& d.busy
	{
		d.closing = true;
		d.stop();
		return true;
	}
	*slot = None;
	false
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで操作の承認と結果を一度ずつ扱い、受信・削除済みのローカルフォルダを再照合に渡します。
 * バスケットは全件の検査成功時のみ転送待ちに追加し、中止や失敗では接続と元データを保ちます。
 */
//------------------------------------------------------------------------------
pub(super) fn poll(ui: &mut Screen) -> Option<PathBuf> {
	let d = ui.ftp.as_ref()?;
	// ワーカーのロックを解放してから確認画面を開く。応答先はこの一件で使い切る。
	if d.busy
		&& !d.closing
		&& !d.stopping
		&& let Some(q) = d.worker.question()
	{
		// 確認対象と同じ側のフォルダを提示する。
		let (side, path_id) = if q.remote {
			(d.t.ftp_remote, REMOTE_PATH)
		} else {
			(d.t.ftp_local, LOCAL_PATH)
		};
		// 削除と上書きを異なる警告で区別する。
		let warning = if q.deleting {
			d.t.ftp_remove_file
		} else {
			d.t.ftp_overwrite
		};
		let folder = d.text(path_id);
		let text = format!("{side}  {warning}\n{}\n{folder}", q.name);
		let approved =
			super::workset_dialog::question_for(ui, d.frame.handle, d.t.ftp_title, &text)
				.unwrap_or(false);
		let _ = q.reply.try_send(approved);
		return None;
	}
	let slot = &mut ui.ftp;
	let d = slot.as_mut()?;
	// 通信のないときもスクロールした範囲の画像を更新する。
	if !d.closing
		&& let Some(loader) = &mut d.images
	{
		loader.poll(d.frame.handle, &d.folder);
	}
	// パスワードの表示中は通信していないときも期限を監視する。
	if let Some(since) = d.visible_since {
		// 表示期限に達したときや別画面に移ったときはパスワードを隠す。
		if since.elapsed().as_secs() >= 10
			// SAFETY: 前面の HWND は NULL を含め、値の比較だけに使う。
			|| unsafe { wm::GetForegroundWindow() } != d.active_window()
		{
			d.hide_preview();
		}
	}
	// 受理済みの処理がなければキューや完了結果を調べない。
	if !d.busy {
		return None;
	}
	d.sync_queue();
	let report = match d.worker.poll() {
		Err(TryRecvError::Empty) => {
			// 停止案内を上書きせず、進捗が変わったときだけ再描画する。
			if !d.stopping
				&& let Some(value) = d.worker.progress()
				&& value != d.last
			{
				d.set(STATUS, &format!("{}  {}%", value.0, value.1));
				d.progress(value.1);
				d.last = value;
			}
			return None;
		}
		Err(TryRecvError::Disconnected) => {
			d.set(STATUS, d.t.ftp_failed);
			d.busy = false;
			d.connected = false;
			d.set(REMOTE + LABEL, d.t.ftp_remote);
			d.finish_queue(false);
			// ワーカー切断時は完了通知を待てないため閉じる処理を済ませる。
			if d.closing {
				*slot = None;
			}
			return None;
		}
		Ok(report) => report,
	};
	let changed = report.changed.then(|| d.folder.clone());
	// 終了要求後は画面を再表示せず、主画面で再確認する場所だけを返す。
	if d.closing {
		*slot = None;
		return changed;
	}
	d.busy = false;
	// 検査中は転送を受け付けず、同じ接続で全件を検査できた場合だけ待機列を開始する。
	if let Some(result) = report.basket {
		let cancelled = std::mem::take(&mut d.stopping);
		// 中止依頼と検査完了が重なった場合は転送へ進まない。
		match result {
			_ if cancelled => d.set(STATUS, d.t.ftp_stopped),
			Err(error) => d.set(STATUS, &format!("{}  ({error})", d.t.ftp_failed)),
			Ok(files) if d.connected && d.queue.is_none() && !files.is_empty() => {
				d.enqueue(
					true,
					files.into_iter().map(|(path, entry)| (entry, Some(path))),
				);
			}
			_ => d.set(STATUS, d.t.ftp_failed),
		}
		d.enable();
		return None;
	}
	// 本人確認の結果を通常の転送結果と分け、接続先の一覧を維持する。
	if let Some((owner, site, secret)) = report.preview {
		d.enable();
		d.set(STATUS, &report.message);
		// 要求時の管理画面と登録先が引き続き選ばれている間だけ表示する。
		if !d.stopping
			&& d.active_window() as isize == owner
			// SAFETY: 前面の HWND を借用し、自画面と一致するかだけを調べる。
			&& unsafe { wm::GetForegroundWindow() } == d.active_window()
			&& d.saved_target().as_ref() == Some(&site)
			&& let Some(secret) = secret
		{
			d.set(PREVIEW, &secret);
			// SAFETY: 専用欄は読み取り専用です。元のマスクを維持し、通信には渡しません。
			unsafe {
				wm::ShowWindow(d.h(PASSWORD), wm::SW_HIDE);
				wm::ShowWindow(d.h(PREVIEW), wm::SW_SHOW);
			}
			d.visible_since = Some(std::time::Instant::now());
			d.set(REVEAL, d.t.ftp_hide);
			d.set(STATUS, d.t.ftp_preview);
		}
		d.stopping = false;
		return None;
	}
	let resume_queue = report.complete
		&& report.remote.is_some()
		&& !d.stopping
		&& report
			.remote
			.as_ref()
			.is_some_and(|(path, _)| *path == d.text(REMOTE_PATH));
	// 中断した接続の登録候補を次の接続に引き継がない。
	if d.stopping {
		d.manager.pending = None;
	}
	d.stopping = false;
	let navigation = d.navigation.take();
	// ローカル一覧を受け取った場合だけ表示パスと項目を一緒に更新する。
	if let Some((folder, items)) = report.local {
		d.folder = folder;
		d.set(LOCAL_PATH, &d.folder.to_string_lossy());
		d.publish(LOCAL, items);
		d.selected.clear();
	}
	// ローカル移動の結果で接続状態やサーバー一覧を初期化しない。
	if navigation == Some(LOCAL) {
		d.set(STATUS, &report.message);
		d.enable();
		d.focus_list(LOCAL);
		return changed;
	}
	d.connected = report.remote.is_some();
	d.plain_active &= d.connected;
	d.plain_offer = report.plain_offer;
	d.explain();
	// 接続確定後は登録候補を再試行用に残さない。
	if d.connected {
		d.manager.pending = None;
	}
	// 保存状況が届いたときだけ管理画面のマスク表示の根拠を更新する。
	if let Some((stored, disabled)) = report.passwords {
		d.manager.stored = stored;
		d.manager.disabled = disabled;
	}
	// 履歴を再取得した場合はホスト欄の候補にも反映する。
	if let Some(history) = report.history {
		d.rebuild_history(history);
	}
	// 登録一覧と選択位置を同じ応答から復元する。
	if let Some((items, index)) = report.sites {
		d.rebuild(items, index);
	}
	// 初回の設定読み込みが終わった時点で、実在する接続先を選択欄に反映する。
	if let Some(last) = report.last_site {
		d.choose_last(last);
	}
	d.manager.saving = false;
	// 接続済みまたは平文接続の確認待ちでは保存済みの表示を戻す。
	if d.connected || d.plain_offer.is_some() {
		d.show_password();
	}
	let (path, entries) = report.remote.unwrap_or_default();
	d.publish(REMOTE, entries);
	d.set(REMOTE_PATH, &path);
	d.set(REMOTE + LABEL, &folder::heading(d.t, report.space));
	// 失敗や中止を完了と誤認させないよう進捗を戻す。
	d.progress(if report.complete { 100 } else { 0 });
	// サーバーから提示された鍵は接続結果と分けて確認を求める。
	if let Some(actual) = report.presented {
		// 転送画面から確認画面に移れなかった場合も失敗を表示する。
		if !d.manager.active && d.manage(true).is_err() {
			d.set(STATUS, d.t.ftp_failed);
		}
		d.set(PRESENTED, &actual);
		d.trust = d
			.site()
			.filter(|s| s.sftp && s.fingerprint.is_empty())
			.map(|site| (site, actual));
		d.set(
			STATUS,
			// 初回の鍵確認と既存の登録鍵との不一致を区別する。
			if d.text(PIN).is_empty() {
				d.t.ftp_verify
			} else {
				d.t.ftp_mismatch
			},
		);
	} else {
		d.set(STATUS, &report.message);
	}
	// 待機項目の再開可否を確定してから次の要求を受け付ける。
	if d.queue.is_some() {
		d.finish_queue(resume_queue);
	} else {
		d.enable();
	}
	// 移動後も接続が有効なときだけサーバー一覧へ戻す。
	if navigation == Some(REMOTE) && d.connected {
		d.focus_list(REMOTE);
	}
	changed
}

//------------------------------------------------------------------------------
/** UI スレッドで転送画面の入力と再配置を処理し、フォルダ名の入力に ui の画面設定を使います。再配置失敗時も接続と待機項目を残し、通常キーと IME は標準の部品へ渡します。 */
//------------------------------------------------------------------------------
pub(super) fn input(ui: &mut Screen, msg: &wm::MSG) -> bool {
	let slot = &mut ui.ftp;
	// 転送画面を閉じた後のキー入力を横取りしない。
	let Some(d) = slot else { return false };
	// ドラッグ終了時や同期配置の失敗時は、確定したクライアント領域を使って再配置する。
	if msg.message == frame::RESIZE && msg.hwnd == d.frame.handle {
		// SAFETY: 最小化中は通常の配置を保持し、復帰時の同期通知で更新する。
		if unsafe { wm::IsIconic(d.frame.handle) } == 0
			&& controls::arrange(d.frame.handle, d.frame.px).is_err()
			&& !d.manager.active
		{
			d.set(STATUS, d.t.ftp_failed);
		}
		return true;
	}
	let h = d.active_window();
	// SAFETY: 同一 UI スレッドで所有する画面の子かを調べます。
	if h != msg.hwnd && unsafe { wm::IsChild(h, msg.hwnd) } == 0 {
		return false;
	}
	// 右クリックは専用の転送メニューで扱い、通常の一覧操作と重複させない。
	if msg.message == frame::CONTEXT {
		// 接続とキューが転送を受け付けられる状態でのみメニューを開く。
		if !d.manager.active
			&& (d.connected || msg.wParam as HWND == d.h(LOCAL))
			&& (!d.busy || d.queue.is_some())
			&& !d.stopping
			&& !d.closing
		{
			match d.transfer_menu(msg.wParam as HWND, msg.lParam) {
				Ok(Some(Prompt::Folder(id))) => folder::create(ui, id),
				Ok(Some(Prompt::Permissions(entry))) => permissions::edit(ui, entry),
				Ok(None) => {}
				Err(_) => d.set(STATUS, d.t.ftp_failed),
			}
		}
		return true;
	}
	let down = msg.message == wm::WM_KEYDOWN;
	let key = msg.wParam as u16;
	// SAFETY: 受信対象はこの画面かその子です。
	let mut id = unsafe { wm::GetDlgCtrlID(msg.hwnd) } as usize;
	// 表示欄と表示ボタンから操作が移ったらパスワードを隠す。
	if d.visible_since.is_some()
		&& ((msg.message == frame::COMMAND
			&& msg.wParam & 0xffff != REVEAL
			&& msg.wParam & 0xffff != PREVIEW)
			|| (down && !matches!(id, PREVIEW | REVEAL)))
	{
		d.hide_preview();
	}
	// 履歴付きのホスト入力は転送画面でのみ処理する。
	if !d.manager.active {
		// SAFETY: 編集可能コンボの内部 EDIT を同じ UI スレッドのホスト入力として扱います。
		if down && unsafe { wm::IsChild(d.h(HOST), msg.hwnd) } != 0 {
			id = HOST;
		}
		// 候補一覧が開いている間は確定・取消を接続操作より優先する。
		if id == HOST
			&& down
			&& matches!(key, kb::VK_ESCAPE | kb::VK_RETURN)
			&& d.send(HOST, wm::CB_GETDROPPEDSTATE, 0, "") != 0
		{
			// SAFETY: 候補一覧の確定と取消をコンボへ渡し、接続や画面終了を同時に実行させません。
			unsafe {
				wm::TranslateMessage(msg);
				wm::DispatchMessageW(msg);
			}
			return true;
		}
		// 接続処理が始まった後はホストの変更通知を反映しない。
		if msg.message == frame::COMMAND && msg.wParam & 0xffff == HOST && !d.busy && !d.connected {
			let notice = (msg.wParam >> 16) as u32;
			// ドロップダウンの閲覧中と選択確定を区別する。
			if matches!(notice, wm::CBN_DROPDOWN | wm::CBN_CLOSEUP) {
				d.manager.browsing = notice == wm::CBN_DROPDOWN;
				return true;
			}
			// 手入力に切り替えたら前の接続先への平文接続許可を破棄する。
			if notice == wm::CBN_EDITCHANGE {
				d.revoke_plain();
				d.edit_host();
				return true;
			}
			// 履歴の選択が確定してから接続条件をまとめて反映する。
			if notice == wm::CBN_SELENDOK || (notice == wm::CBN_SELCHANGE && !d.manager.browsing) {
				d.revoke_plain();
				d.choose_history();
				return true;
			}
		}
	}
	// 保存済みの伏せ字に手入力が追記されないようにする。
	if id == PASSWORD
		&& d.manager.masked.is_some()
		&& (msg.message == wm::WM_LBUTTONDOWN
			|| (down && !matches!(key, kb::VK_TAB | kb::VK_RETURN | kb::VK_ESCAPE)))
	{
		d.clear_password();
	}
	// 編集通知で伏せ字と保存元の対応がまだ有効か確認する。
	if msg.message == frame::COMMAND
		&& msg.wParam >> 16 == wm::EN_CHANGE as usize
		&& d.manager.masked.is_some()
	{
		// 手で入力した値は保存済みパスワードと区別する。
		if zeroize::Zeroizing::new(d.text(PASSWORD)).as_str() != MASK {
			d.manager.masked = None;
			d.enable();
		// ログイン先が変わったら以前の伏せ字を取り除く。
		} else if !d
			.site()
			.is_some_and(|s| d.manager.masked.as_ref().is_some_and(|m| m.same_login(&s)))
		{
			d.clear_password();
		}
	}
	// 平文接続の再確認は同じ接続条件の間だけ有効とする。
	if msg.message == frame::COMMAND
		&& msg.wParam >> 16 == wm::EN_CHANGE as usize
		&& matches!(msg.wParam & 0xffff, HOST | PORT | USER | INITIAL)
	{
		d.revoke_plain();
	}
	// 登録情報の編集と鍵確認は管理画面の部品に限定する。
	if d.manager.active {
		// 登録条件の変更後に以前のホスト鍵を承認できないようにする。
		if msg.message == frame::COMMAND
			&& msg.wParam >> 16 == wm::EN_CHANGE as usize
			&& matches!(
				msg.wParam & 0xffff,
				HOST | PORT | USER | KEY_FILE | PIN | SITE_NAME | INITIAL
			)
			&& d.trust
				.as_ref()
				.is_some_and(|(s, _)| d.site().as_ref() != Some(s))
			&& d.trust.take().is_some()
		{
			d.set(PRESENTED, "");
			d.set(STATUS, d.t.ftp_ready);
			d.enable();
		}
		// 管理画面の独自の移動順を適用したら標準の Tab 処理を重ねない。
		if down && key == kb::VK_TAB && d.move_focus(id) {
			return true;
		}
		// 登録情報の編集を反映してからボタンの有効状態を更新する。
		if msg.message == frame::COMMAND && msg.wParam >> 16 == wm::EN_CHANGE as usize {
			// 認証鍵の入力値が変化したときだけ認証欄を初期化する。
			if msg.wParam & 0xffff == KEY_FILE && d.manager.key != d.text(KEY_FILE) {
				d.manager.key = d.text(KEY_FILE);
				// 鍵を解除した後、パスフレーズをパスワードとして送らないようにする。
				d.clear_password();
				d.enable();
				d.explain();
			}
			d.edited();
			d.enable();
			return true;
		}
	}
	// 操作番号だけの通知をキー入力と同じ実行経路に渡す。
	let command = if msg.message == frame::COMMAND && msg.wParam <= u16::MAX as usize {
		Some(msg.wParam)
	// 接続先や通信方式の変更は選択確定時に受け付ける。
	} else if msg.message == frame::COMMAND
		&& msg.wParam >> 16 == wm::CBN_SELCHANGE as usize
		&& matches!(msg.wParam & 0xffff, SITES | SECURITY | SITE_LIST)
	{
		Some(msg.wParam & 0xffff)
	// Esc では画面の状態に応じて安全に一段階戻る。
	} else if down && key == kb::VK_ESCAPE {
		// 処理中は画面を閉じず中止要求を優先する。
		Some(if d.busy {
			CANCEL
		// 登録管理中は転送画面に戻って接続設定を維持する。
		} else if d.manager.active {
			BACK
		} else {
			CLOSE
		})
	// 一覧からの Ctrl+Shift+N はメニューと同じ現在地を対象にする。
	} else if down && matches!(id, LOCAL | REMOTE) && key == kb::VK_N && {
		let modifiers = keyboard::pressed(msg.wParam);
		modifiers.ctrl && modifiers.shift && !modifiers.alt
	} {
		// キーリピートで入力画面を開き直さない。
		if msg.lParam & (1 << 30) == 0 {
			folder::create(ui, id);
		}
		return true;
	// 一覧の Delete だけを実ファイルの確認付き削除に割り当てる。
	} else if down && matches!(id, LOCAL | REMOTE) && key == kb::VK_DELETE {
		// キーを押し続けても次の行に対して削除を繰り返さない。
		if msg.lParam & (1 << 30) == 0 {
			d.remove_files(id, d.selection(id));
		}
		return true;
	// 待機欄での Delete は未処理の要求だけを対象にする。
	} else if down && id == WAITING && key == kb::VK_DELETE {
		Some(REMOVE_WAITING)
	// F5 は一覧ボタンと同じ更新条件を適用する。
	} else if down && key == kb::VK_F5 {
		Some(REFRESH)
	// 接続欄の Enter は IME の確定に使われていない場合だけ受け付ける。
	} else if down
		&& key == kb::VK_RETURN
		&& matches!(id, HOST | PORT | USER | PASSWORD)
		&& !super::rename::composing(msg.hwnd)
	{
		// 平文への切り替えには明示的なボタン操作を求める。
		if d.plain_offer.is_some() {
			return true;
		}
		Some(CONNECT)
	// ローカル一覧の親への移動は現在のフォルダを基準にする。
	} else if down && key == kb::VK_BACK && id == LOCAL {
		// 処理中や最上位では新しい一覧要求を出さない。
		if !d.busy
			&& !d.closing
			&& let Some(parent) = d.folder.parent()
		{
			d.start(Action::Local(parent.to_owned()));
		}
		return true;
	// サーバー側の親への移動はセッションに委ねる。
	} else if down && key == kb::VK_BACK && id == REMOTE {
		Some(UP)
	// Enter とダブルクリックを同じ一覧の移動操作として扱う。
	} else if is_list(id) && ((down && key == kb::VK_RETURN) || msg.message == wm::WM_LBUTTONDBLCLK)
	{
		Some(id)
	} else {
		None
	};
	// 共通の実行経路で管理画面と転送画面の閉じ方を区別する。
	if let Some(command) = command {
		// 管理画面の閉じる操作では転送画面へ戻る。
		if command == CLOSE && d.manager.active {
			d.command(BACK);
		// 未処理の要求がなければその場で画面を破棄できる。
		} else if command == CLOSE && !d.busy {
			closing(slot);
		// 転送中は中止を要求して結果の受信を待つ。
		} else if command == CLOSE {
			d.stop();
		} else {
			d.command(command);
		}
	// 一覧にフォーカスがあるときだけ全項目を選択する。
	} else if down && is_list(id) && key == kb::VK_A && keyboard::pressed(msg.wParam).ctrl {
		let _ = context::select(msg.hwnd, usize::MAX, cc::LVIS_SELECTED);
	} else {
		// SAFETY: 画面に属する未処理の通知を一度だけ配送し、Tab 移動とボタン操作を維持します。
		unsafe {
			// 標準のダイアログ処理で消費済みの移動・確定キーを再配送しない。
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

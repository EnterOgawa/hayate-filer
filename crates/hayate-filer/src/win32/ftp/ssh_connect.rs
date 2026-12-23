//------------------------------------------------------------------------------
/*!
 * - ファイル: ssh_connect.rs
 * - 概要: ファイル転送を使わずに SSH 端末を起動します。
 * - バージョン: 01.02.00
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

use super::{
	controls::BROWSE,
	picker, sftp,
	sites::{self, Site},
	vault,
};
use crate::language::Labels;
use crate::win32::{Screen, frame, rename, status, view::place, wide};
use std::{
	io,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
		mpsc,
	},
	thread,
	time::Duration,
};
use windows_sys::{
	Win32::{
		Foundation::HWND,
		UI::{Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
	},
	core::w,
};
use zeroize::Zeroizing;

const CONNECT: usize = 1;
const CLOSE: usize = 2;
const PROFILE: usize = 2401;
const HOST: usize = 2402;
const PORT: usize = 2403;
const USER: usize = 2404;
const KEY: usize = 2405;
const PASSWORD: usize = 2406;
const PIN: usize = 2407;
const STATUS: usize = 2408;
const SECRET_LABEL: usize = 2409;
const USE_SAVED: usize = 2410;
const POLL: usize = 1;

/// SSH 接続設定だけを表示します。認証成功後は端末が接続を保持します。
pub(in crate::win32) struct Connection {
	/// 接続画面と起動した端末が共有する表示言語です。
	t: &'static Labels,
	/// UI スレッドが所有する親と子です。
	frame: frame::Frame,
	/// 保存済みの接続先と資格情報の有無です。平文は保持しません。
	profiles: Vec<(Site, bool)>,
	/// 初回に提示された鍵を、入力した接続先と対で保持します。
	pending: Option<Site>,
	/// 読み込み中または接続中だけ受け取る通知です。
	reply: Option<mpsc::Receiver<Reply>>,
	/// 接続要求を取り消すためのフラグです。
	stop: Arc<AtomicBool>,
}

/// ワーカーから設定画面に戻す非機密の結果です。
enum Reply {
	/// SSH に利用可能な登録先です。
	Profiles(Vec<(Site, bool)>, Option<Box<Site>>),
	/// 未登録のホスト鍵です。認証はまだ行いません。
	Verify(Box<Site>),
	/// エラーの案内です。
	Failed(&'static str),
	/// 端末の起動を確認しました。
	Opened,
}

impl Drop for Connection {
	//------------------------------------------------------------------------------
	/** 接続途中の画面を閉じたら送信を中止します。UI スレッドでは待ちません。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		self.stop.store(true, Ordering::Relaxed);
	}
}

//------------------------------------------------------------------------------
/** ワーカーで SSH 用の登録だけを取得し、設定が読めない場合は表示言語 t で手入力を案内します。 */
//------------------------------------------------------------------------------
fn profiles(t: &Labels) -> Reply {
	let Ok(items) = sites::load() else {
		return Reply::Failed(t.ssh_profiles_error);
	};
	Reply::Profiles(
		items
			.into_iter()
			.filter(|s| s.sftp)
			.map(|site| {
				let saved = vault::exists(&site).unwrap_or(false)
					&& !vault::disabled(&site).unwrap_or(true);
				(site, saved)
			})
			.collect(),
		sites::load_last_ssh().ok().flatten().map(Box::new),
	)
}

//------------------------------------------------------------------------------
/** 登録先は照合用に保存します。手動入力時はホスト、ポート、ユーザーだけを次回に引き継ぎます。 */
//------------------------------------------------------------------------------
fn last_site(mut site: Site, registered: bool) -> Site {
	if registered {
		site.remote = "registered".into();
	} else {
		site.remote = "manual".into();
		site.key.clear();
		site.fingerprint.clear();
	}
	site
}

//------------------------------------------------------------------------------
/** 登録名と接続条件の両方が一致したときだけ復元し、それ以外は手動入力を選びます。 */
//------------------------------------------------------------------------------
fn initial_index(items: &[(Site, bool)], last: Option<&Site>) -> usize {
	last.filter(|s| s.remote == "registered")
		.and_then(|s| items.iter().position(|(item, _)| item.same_login(s)))
		.map_or(0, |index| index + 1)
}

//------------------------------------------------------------------------------
/** 手入力または完全に一致する登録先の資格情報で接続します。端末と失敗時の案内は表示言語 t を使い、ホスト鍵不一致時は新しい鍵を承認させません。 */
//------------------------------------------------------------------------------
fn connect(
	mut site: Site,
	password: Zeroizing<String>,
	saved: bool,
	stop: Arc<AtomicBool>,
	t: &'static Labels,
) -> Result<sftp::Terminal, Reply> {
	let secret = if saved && password.is_empty() {
		// 画面表示から接続までの登録解除・保存停止も反映する。
		if !sites::load().is_ok_and(|items| items.iter().any(|s| s.same_login(&site)))
			|| vault::disabled(&site).unwrap_or(true)
		{
			return Err(Reply::Failed(t.ssh_profile_changed));
		}
		vault::load(&site)
			.ok()
			.flatten()
			.ok_or(Reply::Failed(t.ssh_credentials_error))?
	} else {
		password
	};
	sftp::Terminal::connect(&site, &secret, stop, t).map_err(|error| {
		if let Some(key) = error
			.get_ref()
			.and_then(|e| e.downcast_ref::<sftp::HostKey>())
		{
			if !site.fingerprint.is_empty() {
				return Reply::Failed(t.ftp_mismatch);
			}
			site.fingerprint = key.actual.clone();
			return Reply::Verify(Box::new(site));
		}
		if error.to_string().starts_with("SFTP KEY") {
			return Reply::Failed(t.ftp_key_error);
		}
		Reply::Failed(match error.kind() {
			io::ErrorKind::PermissionDenied => t.ssh_denied,
			io::ErrorKind::TimedOut => t.ssh_timeout,
			_ => t.ssh_connect_failed,
		})
	})
}

impl Connection {
	//------------------------------------------------------------------------------
	/** 主画面と同じ UI スレッドと表示言語で独立した接続画面を作成します。作成失敗時は全ての子を破棄します。 */
	//------------------------------------------------------------------------------
	fn create(ui: &Screen) -> io::Result<Self> {
		let u = ui.frame.px.max(12);
		let t = ui.layout.language.labels();
		let title = format!("{} — {}", t.ssh_terminal, crate::TITLE);
		let frame = frame::popup(&ui.frame, "HayateFiler.SshConnect", &title, 56 * u, 30 * u)?;
		let edit = wm::WS_TABSTOP | wm::WS_BORDER | wm::ES_AUTOHSCROLL as u32;
		// パスワード欄の次に保存済み認証情報のチェック欄を専用の行で表示する。
		for (id, label, row) in [
			(PROFILE, t.ftp_sites, 1),
			(HOST, t.ftp_host, 4),
			(PORT, t.ftp_port, 7),
			(USER, t.ftp_user, 10),
			(KEY, t.ftp_key, 13),
			(PASSWORD, t.ftp_password, 16),
			(PIN, t.ftp_pin, 21),
		] {
			let y = row * u;
			let prompt = frame::child(
				&frame,
				w!("STATIC"),
				label,
				0,
				if id == PASSWORD { SECRET_LABEL } else { 0 },
			)?;
			// 秘密鍵や指紋の見出しが長い言語でも入力欄と重ならない幅を取る。
			place(prompt, u, y + u / 3, 17 * u, 2 * u)?;
			let field = if id == PROFILE {
				frame::child(
					&frame,
					w!("COMBOBOX"),
					"",
					wm::WS_TABSTOP | wm::WS_VSCROLL | wm::CBS_DROPDOWNLIST as u32,
					id,
				)?
			} else {
				let style = match id {
					PASSWORD => wm::ES_PASSWORD,
					PIN => wm::ES_READONLY,
					PORT => wm::ES_NUMBER,
					_ => 0,
				};
				frame::child(
					&frame,
					w!("EDIT"),
					if id == PORT { "22" } else { "" },
					edit | style as u32,
					id,
				)?
			};
			let width = match id {
				PORT => 8,
				KEY => 27,
				_ => 37,
			};
			place(
				field,
				18 * u,
				y,
				width * u,
				if id == PROFILE { 16 * u } else { u + 6 },
			)?;
		}
		let reuse = frame::child(
			&frame,
			w!("BUTTON"),
			t.ssh_use_saved,
			wm::WS_TABSTOP | wm::BS_AUTOCHECKBOX as u32,
			USE_SAVED,
		)?;
		place(reuse, 18 * u, 18 * u, 37 * u, 2 * u)?;
		// 初回接続時に長い照合ボタン名に変わっても閉じるボタンを動かさない。
		for (id, label, x, y, width) in [
			(BROWSE, t.ftp_browse, 46, 13, 9),
			(CONNECT, t.ftp_connect, 21, 27, 24),
			(CLOSE, t.viewer_close, 46, 27, 9),
		] {
			let button = frame::child(&frame, w!("BUTTON"), label, wm::WS_TABSTOP, id)?;
			place(button, x * u, y * u, width * u, 2 * u)?;
		}
		place(
			frame::child(&frame, w!("STATIC"), t.ssh_profiles_loading, 0, STATUS)?,
			u,
			23 * u,
			54 * u,
			4 * u,
		)?;
		let mut dialog = Self {
			t,
			frame,
			profiles: Vec::new(),
			pending: None,
			reply: None,
			stop: Arc::default(),
		};
		dialog.submit(None)?;
		Ok(dialog)
	}

	//------------------------------------------------------------------------------
	/** この画面の子を所有スレッドで借ります。 */
	//------------------------------------------------------------------------------
	fn h(&self, id: usize) -> HWND {
		// SAFETY: 初期化済みの親の生存中に子を照会する。
		unsafe { wm::GetDlgItem(self.frame.handle, id as i32) }
	}

	//------------------------------------------------------------------------------
	/** 同じ UI スレッドで非機密の表示文を同期コピーします。 */
	//------------------------------------------------------------------------------
	fn set(&self, id: usize, value: &str) {
		// SAFETY: 終端付き文字列は同期呼び出し中有効。
		unsafe { wm::SetWindowTextW(self.h(id), wide(value).as_ptr()) };
	}

	//------------------------------------------------------------------------------
	/** 編集欄の入力全体を取得します。不正な文字や読み取り失敗は拒否し、一時領域を消去します。 */
	//------------------------------------------------------------------------------
	fn read(&self, id: usize) -> io::Result<Zeroizing<String>> {
		let h = self.h(id);
		// SAFETY: 同一 UI スレッドで、終端を含む出力先を確保する。
		unsafe {
			let length = wm::GetWindowTextLengthW(h);
			let mut buffer = Zeroizing::new(vec![0u16; length as usize + 1]);
			if wm::GetWindowTextW(h, buffer.as_mut_ptr(), length + 1) != length {
				return Err(io::ErrorKind::InvalidInput.into());
			}
			String::from_utf16(&buffer[..length as usize])
				.map(Zeroizing::new)
				.map_err(|_| io::ErrorKind::InvalidInput.into())
		}
	}

	//------------------------------------------------------------------------------
	/** コンボの選択を登録先に対応付けます。先頭は手入力です。 */
	//------------------------------------------------------------------------------
	fn selected(&self) -> Option<&(Site, bool)> {
		// SAFETY: 自画面のコンボから整数のみ取得する。
		let index = unsafe { wm::SendMessageW(self.h(PROFILE), wm::CB_GETCURSEL, 0, 0) };
		self.profiles.get(usize::try_from(index - 1).ok()?)
	}

	//------------------------------------------------------------------------------
	/** 現在の登録に保存済みの認証情報があり、利用を選択している場合だけ真を返します。 */
	//------------------------------------------------------------------------------
	fn use_saved(&self) -> bool {
		// SAFETY: この画面のチェック状態だけを同期取得する。
		self.selected().is_some_and(|(_, saved)| *saved)
			&& unsafe { wm::SendMessageW(self.h(USE_SAVED), wm::BM_GETCHECK, 0, 0) } == 1
	}

	//------------------------------------------------------------------------------
	/** 入力値を破棄し、保存済みの値を使う場合だけ固定長の伏せ字を表示します。 */
	//------------------------------------------------------------------------------
	fn reset_secret(&self) {
		self.set(PASSWORD, if self.use_saved() { super::MASK } else { "" });
	}

	//------------------------------------------------------------------------------
	/** 処理中と登録先選択中の誤編集を防ぎます。閉じるボタンは常に操作可能です。 */
	//------------------------------------------------------------------------------
	fn enable(&self) {
		let ready = self.reply.is_none();
		let selected = self.selected();
		for id in [
			PROFILE, HOST, PORT, USER, KEY, BROWSE, PASSWORD, USE_SAVED, CONNECT,
		] {
			let enabled = ready
				&& match id {
					PROFILE | CONNECT => true,
					USE_SAVED => selected.is_some_and(|(_, saved)| *saved),
					PASSWORD => !self.use_saved(),
					_ => selected.is_none(),
				};
			// SAFETY: 所有する子の有効状態のみ変更する。
			unsafe { kb::EnableWindow(self.h(id), enabled.into()) };
		}
	}

	//------------------------------------------------------------------------------
	/** 接続先変更時は入力済みの秘密と前回の鍵確認を破棄します。 */
	//------------------------------------------------------------------------------
	fn choose(&mut self) {
		self.pending = None;
		let selected = self.selected();
		let site = selected.map(|(s, _)| s);
		self.set(HOST, site.map_or("", |s| &s.host));
		self.set(PORT, &site.map_or(22, |s| s.port).to_string());
		self.set(USER, site.map_or("", |s| &s.user));
		self.set(KEY, site.map_or("", |s| &s.key));
		self.set(PIN, site.map_or("", |s| &s.fingerprint));
		let saved = selected.is_some_and(|(_, saved)| *saved);
		// SAFETY: 選択した登録の保存状態を自画面のボタンへ反映する。
		unsafe { wm::SendMessageW(self.h(USE_SAVED), wm::BM_SETCHECK, usize::from(saved), 0) };
		self.reset_secret();
		self.set(CONNECT, self.t.ftp_connect);
		self.set(
			STATUS,
			if saved {
				self.t.ssh_saved_hint
			} else {
				self.t.ssh_login_hint
			},
		);
		self.enable();
	}

	//------------------------------------------------------------------------------
	/** 接続先の読み込みまたは SSH 接続を別スレッドで開始します。起動失敗時は入力を保持します。 */
	//------------------------------------------------------------------------------
	fn submit(&mut self, login: Option<(Site, Zeroizing<String>, bool)>) -> io::Result<()> {
		// SAFETY: 画面所有のタイマーで非同期結果だけを確認し、待機中は停止する。
		if unsafe { wm::SetTimer(self.frame.handle, POLL, 100, None) } == 0 {
			return Err(io::Error::last_os_error());
		}
		let previous = login.as_ref().map(|(site, _, _)| {
			let registered = self.selected().map(|(profile, _)| profile);
			last_site(registered.unwrap_or(site).clone(), registered.is_some())
		});
		let (tx, rx) = mpsc::channel();
		let stop = self.stop.clone();
		let t = self.t;
		let started = thread::Builder::new()
			.name("ssh-connect".into())
			.spawn(move || {
				let Some((site, secret, saved)) = login else {
					let _ = tx.send(profiles(t));
					return;
				};
				match connect(site, secret, saved, stop.clone(), t) {
					Err(reply) => {
						let _ = tx.send(reply);
					}
					Ok(terminal) => {
						// 入力画面を閉じて接続の所有を端末へ渡した後も、転送の有無に依存せず稼働する。
						if !stop.load(Ordering::Relaxed) && tx.send(Reply::Opened).is_ok() {
							// 記録の失敗は確立済みの端末に影響させない。
							if let Some(last) = previous {
								let _ = sites::remember_last_ssh(&last);
							}
							while !stop.load(Ordering::Relaxed) && terminal.active() {
								thread::sleep(Duration::from_millis(200));
							}
						}
					}
				}
			});
		if let Err(error) = started {
			// SAFETY: ワーカーが存在しない場合は開始済みのタイマーだけを解除する。
			unsafe { wm::KillTimer(self.frame.handle, POLL) };
			return Err(error);
		}
		self.reply = Some(rx);
		self.enable();
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 確定した接続先だけに対して認証を依頼します。保存済みの値は登録ホスト選択時だけ参照します。 */
	//------------------------------------------------------------------------------
	fn start(&mut self) -> io::Result<()> {
		let saved = self.use_saved();
		let mut site = if let Some((profile, _)) = self.selected() {
			profile.clone()
		} else {
			let host = self.read(HOST)?.trim().to_owned();
			Site {
				name: host.clone(),
				host,
				port: self.read(PORT)?.parse().unwrap_or(0),
				user: self.read(USER)?.trim().into(),
				key: self.read(KEY)?.trim().into(),
				secure: true,
				sftp: true,
				prefer_tls: false,
				remote: String::new(),
				fingerprint: String::new(),
			}
		};
		if !sites::valid(&site) {
			self.set(STATUS, self.t.ftp_invalid);
			return Ok(());
		}
		// 伏せ字は表示専用。保存値の取得は接続ワーカーでのみ行う。
		let secret = if saved {
			Zeroizing::new(String::new())
		} else {
			self.read(PASSWORD)?
		};
		if secret.is_empty() && site.key.is_empty() && !saved {
			self.set(STATUS, self.t.ssh_password_required);
			return Ok(());
		}
		if let Some(mut verified) = self.pending.take() {
			let fingerprint = std::mem::take(&mut verified.fingerprint);
			if verified != site {
				self.set(STATUS, self.t.ssh_recheck_host);
				return Ok(());
			}
			site.fingerprint = fingerprint;
		}
		let confirmed = !site.fingerprint.is_empty();
		self.set(CONNECT, self.t.ftp_connect);
		self.submit(Some((site, secret, saved)))?;
		if confirmed {
			self.reset_secret();
		}
		self.set(STATUS, self.t.ssh_connecting);
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 通知を待たずに受け取り、端末起動時のみ真を返します。成功するまで前回の選択を保持します。 */
	//------------------------------------------------------------------------------
	fn poll(&mut self) -> bool {
		let Some(rx) = self.reply.as_ref() else {
			return false;
		};
		let result = match rx.try_recv() {
			Ok(reply) => reply,
			Err(mpsc::TryRecvError::Empty) => return false,
			Err(mpsc::TryRecvError::Disconnected) => Reply::Failed(self.t.ssh_connect_failed),
		};
		// SAFETY: 応答受領後は次の操作までこのタイマーを停止する。
		unsafe { wm::KillTimer(self.frame.handle, POLL) };
		self.reply = None;
		self.set(CONNECT, self.t.ftp_connect);
		match result {
			Reply::Profiles(items, last) => {
				let combo = self.h(PROFILE);
				for name in std::iter::once(self.t.ftp_manual)
					.chain(items.iter().map(|(site, _)| site.name.as_str()))
				{
					// SAFETY: 終端付きの登録名はコンボに同期複製される。失敗したときは一部の登録を使わない。
					if unsafe {
						wm::SendMessageW(combo, wm::CB_ADDSTRING, 0, wide(name).as_ptr() as isize)
					} < 0
					{
						self.set(STATUS, self.t.ssh_profiles_error);
						return false;
					}
				}
				self.profiles = items;
				let index = initial_index(&self.profiles, last.as_deref());
				// SAFETY: 一覧内の位置だけを同期設定する。自動接続は行わない。
				unsafe { wm::SendMessageW(combo, wm::CB_SETCURSEL, index, 0) };
				self.choose();
				if let Some(site) = last.filter(|s| s.sftp && s.remote == "manual") {
					self.set(HOST, &site.host);
					self.set(PORT, &site.port.to_string());
					self.set(USER, &site.user);
				}
			}
			Reply::Verify(site) => {
				self.set(PIN, &site.fingerprint);
				self.set(STATUS, self.t.ftp_verify);
				self.pending = Some(*site);
				self.set(CONNECT, self.t.ftp_trust);
			}
			Reply::Failed(reason) => {
				self.set(
					PIN,
					self.selected().map_or("", |(site, _)| &site.fingerprint),
				);
				self.reset_secret();
				self.set(STATUS, reason);
			}
			Reply::Opened => {
				// 確定済みの接続は設定画面の Drop による中止の対象から外す。
				self.stop = Arc::default();
				return true;
			}
		}
		self.enable();
		false
	}

	//------------------------------------------------------------------------------
	/** 同じ UI スレッドで接続画面の操作を処理します。取消時は鍵パスを変更しません。 */
	//------------------------------------------------------------------------------
	fn command(&mut self, word: usize) -> io::Result<()> {
		let id = word & 0xffff;
		let event = word >> 16;
		if self.reply.is_some() {
			return Ok(());
		}
		if id == PROFILE && event == wm::CBN_SELCHANGE as usize {
			self.choose();
		} else if word == USE_SAVED {
			self.reset_secret();
			self.enable();
			self.set(
				STATUS,
				if self.use_saved() {
					self.t.ssh_saved_hint
				} else {
					self.t.ssh_temporary
				},
			);
		} else if matches!(id, HOST | PORT | USER | KEY) && event == wm::EN_CHANGE as usize {
			if id == KEY {
				self.set(
					SECRET_LABEL,
					if self.read(KEY)?.is_empty() {
						self.t.ftp_password
					} else {
						self.t.ftp_passphrase
					},
				);
			}
			if self.selected().is_none() {
				self.reset_secret();
				if self.pending.take().is_some() {
					self.set(PIN, "");
					self.set(CONNECT, self.t.ftp_connect);
					self.set(STATUS, self.t.ssh_recheck_host);
				}
			}
		} else if word == BROWSE && self.selected().is_none() {
			if let Some(path) = picker::select(self.frame.handle, BROWSE, self.t.ssh_choose_key)? {
				self.set(KEY, path.to_str().ok_or(io::ErrorKind::InvalidData)?);
			}
		} else if word == CONNECT {
			self.start()?;
		}
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** 主画面の UI スレッドで接続画面を表示します。転送画面と認証済み接続には触れません。 */
//------------------------------------------------------------------------------
pub(in crate::win32) fn open_terminal(ui: &mut Screen) -> io::Result<()> {
	if ui.ssh.is_none() {
		match Connection::create(ui) {
			Ok(dialog) => ui.ssh = Some(dialog),
			Err(_) => return status::notice(ui, ui.layout.language.labels().ssh_dialog_failed),
		}
	}
	if let Some(dialog) = &ui.ssh {
		let h = dialog.frame.handle;
		// SAFETY: 所有するウィンドウだけを前面に戻す。
		unsafe {
			wm::ShowWindow(h, wm::SW_RESTORE);
			wm::SetForegroundWindow(h);
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 所有する接続画面への通知だけを処理します。アプリ終了待ちでは新しい SSH 接続を始めません。 */
//------------------------------------------------------------------------------
pub(in crate::win32) fn terminal_input(
	slot: &mut Option<Connection>,
	msg: &wm::MSG,
	closing: bool,
) -> bool {
	let Some(dialog) = slot.as_mut() else {
		return false;
	};
	let window = dialog.frame.handle;
	// SAFETY: 送信先がこの画面の子である場合だけメッセージを引き受ける。
	if msg.hwnd != window && unsafe { wm::IsChild(window, msg.hwnd) } == 0 {
		return false;
	}
	let key = msg.message == wm::WM_KEYDOWN && !rename::composing(msg.hwnd);
	if closing
		|| (msg.message == frame::COMMAND && msg.wParam == CLOSE)
		|| (key && msg.wParam == kb::VK_ESCAPE as usize)
	{
		*slot = None;
	} else if msg.message == wm::WM_TIMER && msg.hwnd == window && msg.wParam == POLL {
		if dialog.poll() {
			*slot = None;
		}
	} else if msg.message == frame::COMMAND {
		if dialog.command(msg.wParam).is_err() {
			dialog.set(STATUS, dialog.t.ssh_start_failed);
		}
	} else if key && msg.wParam == kb::VK_RETURN as usize && msg.hwnd != dialog.h(PROFILE) {
		// 初回照合は入力欄からの Enter 連打で承認せず、ボタンの明示操作を求める。
		if msg.lParam & (1 << 30) == 0
			&& (dialog.pending.is_none() || msg.hwnd == dialog.h(CONNECT))
		{
			let id = if msg.hwnd == dialog.h(CLOSE) {
				CLOSE
			} else if msg.hwnd == dialog.h(BROWSE) {
				BROWSE
			} else {
				CONNECT
			};
			// SAFETY: 所有する親に番号だけを非同期配送する。
			unsafe { wm::PostMessageW(window, frame::COMMAND, id, 0) };
		}
	} else {
		// SAFETY: 同じ UI スレッドで未処理の入力を一度だけ配送する。
		unsafe {
			if !(key && msg.wParam == kb::VK_TAB as usize && wm::IsDialogMessageW(window, msg) != 0)
			{
				wm::TranslateMessage(msg);
				wm::DispatchMessageW(msg);
			}
		}
	}
	true
}

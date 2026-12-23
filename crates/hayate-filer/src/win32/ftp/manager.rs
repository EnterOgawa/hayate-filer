//------------------------------------------------------------------------------
/*!
 * - ファイル: manager.rs
 * - 概要: 登録ホストを一覧から選び、接続設定を編集します。
 * - バージョン: 01.08.00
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

use super::{
	Action, Dialog,
	controls::*,
	sites::{LastFtp, Site},
	wide,
};
use std::io;
use windows_sys::Win32::UI::{Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm};

/// 表示順と保存順を一致させます。未保存のパスワードを一覧に持ちません。
#[derive(Default)]
pub(super) struct Manager {
	/// ディスクへの保存が成功した内容です。
	items: Vec<Site>,
	/// 手動接続に成功したホストを新規追加順に保持します。
	history: Vec<Site>,
	/// 候補の移動中は確定操作まで接続条件を変更しません。
	pub browsing: bool,
	/// 一覧の選択位置です。未登録時は空です。
	current: Option<usize>,
	/// 連続して削除を選んだときだけ確定します。
	delete: bool,
	/// サイトマネージャーが開いている間は転送操作を止めます。
	pub active: bool,
	/// 設定の書き出し中です。
	pub saving: bool,
	/// 暗号化の確認や認証の再試行で同じ登録だけを引き継ぐための接続条件です。
	pub pending: Option<Site>,
	/// 保存済みの接続先です。秘密情報は含みません。
	pub stored: Vec<Site>,
	/// パスワード保存を解除した登録です。
	pub disabled: Vec<Site>,
	/// 伏せ字を表示した時点の接続先です。
	pub masked: Option<Site>,
	/// 編集通知と初期化を区別するための鍵パスです。
	pub key: String,
}

impl Manager {
	//------------------------------------------------------------------------------
	/** 照合した設定と保存済みの選択先が一致する場合だけ指紋を登録します。 */
	//------------------------------------------------------------------------------
	pub(super) fn matches_saved(&self, site: &Site) -> bool {
		self.current.and_then(|i| self.items.get(i)) == Some(site)
	}
	//------------------------------------------------------------------------------
	/** 複製や削除の対象になる登録があるかを返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn has_selection(&self) -> bool {
		self.current.is_some()
	}
}

impl Dialog {
	//------------------------------------------------------------------------------
	/** 登録の編集順に Tab 移動し、無効な操作は飛ばします。未処理なら標準処理へ返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn move_focus(&self, id: usize) -> bool {
		let order = [
			SITE_LIST,
			SITE_NAME,
			HOST,
			PORT,
			SECURITY,
			USER,
			KEY_FILE,
			BROWSE,
			PASSWORD,
			REVEAL,
			REMEMBER,
			PIN,
			PRESENTED,
			TRUST,
			INITIAL,
			IMPORT,
			EXPORT,
			CONNECT,
			BACK,
			NEW_SITE,
			DUPLICATE,
			DELETE_SITE,
		];
		// 管理対象外の部品からの Tab は標準処理に委ねる。
		let Some(start) = order.iter().position(|&item| item == id) else {
			return false;
		};
		// SAFETY: 同じダイアログの有効な子だけに入力を渡します。
		unsafe {
			// Shift と併用したときは巡回順を逆方向にする。
			let step = if kb::GetKeyState(kb::VK_SHIFT as i32) < 0 {
				order.len() - 1
			} else {
				1
			};
			// 現在位置を除いて一巡するまで入力可能な移動先を探す。
			for offset in 1..order.len() {
				let control = self.h(order[(start + step * offset) % order.len()]);
				// 無効な入力欄を飛ばし、最初に操作できる部品で止める。
				if kb::IsWindowEnabled(control) != 0 {
					kb::SetFocus(control);
					return true;
				}
			}
		}
		false
	}
	//------------------------------------------------------------------------------
	/** 登録内容を編集した後は、削除の意思を再度確認します。 */
	//------------------------------------------------------------------------------
	pub(super) fn edited(&mut self) {
		// 編集後に以前の削除確認を適用しないよう案内を戻す。
		if std::mem::take(&mut self.manager.delete) {
			self.set(STATUS, self.t.ftp_hint);
		}
	}

	//------------------------------------------------------------------------------
	/** 標準部品への値通知です。文字列は同期でコピーします。 */
	//------------------------------------------------------------------------------
	pub(super) fn send(&self, id: usize, msg: u32, index: usize, text: &str) -> isize {
		// SAFETY: 子は同一スレッドで生存し、引数は整数か呼び出し中有効な文字列です。
		unsafe {
			let value = wide(text);
			// 文字列を受け取る追加メッセージにだけ配列の先頭を渡す。
			let ptr = if matches!(msg, wm::LB_ADDSTRING | wm::CB_ADDSTRING) {
				value.as_ptr() as isize
			} else {
				0
			};
			wm::SendMessageW(self.h(id), msg, index, ptr)
		}
	}
	//------------------------------------------------------------------------------
	/** SFTP が選択されているかを返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn ssh(&self) -> bool {
		self.send(SECURITY, wm::CB_GETCURSEL, 0, "") == 2
	}

	//------------------------------------------------------------------------------
	/** 暗号化方式と鍵の有無を説明します。 */
	//------------------------------------------------------------------------------
	pub(super) fn explain(&self) {
		let t = self.t;
		let ssh = self.ssh();
		self.set(
			WARNING,
			// 平文接続の確認中と利用中は暗号化されないことを伝える。
			if self.plain_offer.is_some() || self.plain_active {
				t.ftp_plain
			// 秘密鍵を指定しない SFTP ではパスワード認証の案内を出す。
			} else if ssh && self.text(KEY_FILE).is_empty() {
				t.ftp_ssh_password
			// 秘密鍵が指定された場合は鍵による接続方法を示す。
			} else if ssh {
				t.ftp_ssh
			// TLS 優先では平文接続を再確認する可能性を伝える。
			} else if self.send(SECURITY, wm::CB_GETCURSEL, 0, "") == 3 {
				t.ftp_prefer_hint
			// 暗号化を必須とした FTP の案内を平文接続と区別する。
			} else if self.secure() {
				t.ftp_protected
			} else {
				t.ftp_plain
			},
		);
		self.set(
			REMEMBER,
			// 鍵認証では保存対象がパスフレーズであることを明示する。
			if ssh && !self.text(KEY_FILE).is_empty() {
				t.ftp_remember_phrase
			} else {
				t.ftp_remember
			},
		);
		self.set(
			PASSWORD + LABEL,
			// 鍵を指定した場合は入力欄の見出しも認証方法に合わせる。
			if ssh && !self.text(KEY_FILE).is_empty() {
				t.ftp_passphrase
			} else {
				t.ftp_password
			},
		);
	}
	//------------------------------------------------------------------------------
	/** 平文を明示選択した場合だけ暗号化を無効にします。 */
	//------------------------------------------------------------------------------
	fn secure(&self) -> bool {
		self.send(SECURITY, wm::CB_GETCURSEL, 0, "") != 1
	}
	//------------------------------------------------------------------------------
	/** ホストとポート、ユーザーの形式を確認し、パスワード以外の入力値だけを返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn site(&self) -> Option<Site> {
		let host = self.text(HOST).trim().to_owned();
		let user = self.text(USER);
		let port = self.text(PORT).parse::<u16>().ok()?;
		// 宛先や利用者が欠けている場合やホストにパスを含む場合は接続先を確定しない。
		if port == 0
			|| host.is_empty()
			|| user.trim().is_empty()
			|| host.contains(['/', '\\', '@'])
			|| host.chars().any(char::is_whitespace)
		{
			return None;
		}
		Some(Site {
			name: self.text(SITE_NAME).trim().to_owned(),
			host,
			port,
			user,
			secure: self.secure(),
			prefer_tls: self.send(SECURITY, wm::CB_GETCURSEL, 0, "") == 3,
			sftp: self.ssh(),
			// FTP の設定には以前の SFTP 用鍵パスを残さない。
			key: if self.ssh() {
				self.text(KEY_FILE).trim().to_owned()
			} else {
				String::new()
			},
			// ホスト鍵の照合情報は SFTP の接続先にだけ含める。
			fingerprint: if self.ssh() {
				self.text(PIN).trim().to_owned()
			} else {
				String::new()
			},
			remote: self.text(INITIAL),
		})
	}
	//------------------------------------------------------------------------------
	/** 一覧と簡易選択欄の両方を確定した保存順で再構築します。 */
	//------------------------------------------------------------------------------
	pub(super) fn rebuild(&mut self, items: Vec<Site>, index: usize) {
		self.manager.items = items;
		self.send(SITES, wm::CB_RESETCONTENT, 0, "");
		self.send(SITE_LIST, wm::LB_RESETCONTENT, 0, "");
		self.send(SITES, wm::CB_ADDSTRING, 0, self.t.ftp_manual);
		// 登録順に両方の選択欄を埋め、同じ番号が同じ接続先を指すようにする。
		for site in &self.manager.items {
			self.send(SITES, wm::CB_ADDSTRING, 0, &site.name);
			self.send(SITE_LIST, wm::LB_ADDSTRING, 0, &site.name);
		}
		// 保存直後や選択位置が明示された場合は応答で指定された登録を優先する。
		if self.manager.saving || index > 0 {
			self.manager.saving = false;
			// 保存後に選択対象がない場合は手動入力へ戻す。
			if index == 0 {
				self.choose(None, false);
			} else {
				// 接続中の表示を保ち、自動保存された登録に選択を合わせる。
				self.manager.current = Some(index - 1);
				self.mark();
			}
		} else {
			let selected = self.site();
			self.manager.current = self
				.manager
				.items
				.iter()
				.position(|s| Some(s) == selected.as_ref());
			self.mark();
		}
	}
	//------------------------------------------------------------------------------
	/** 両方の一覧の選択を揃えます。手動入力はコンボの先頭に対応します。 */
	//------------------------------------------------------------------------------
	fn mark(&self) {
		let i = self.manager.current;
		self.send(SITES, wm::CB_SETCURSEL, i.map_or(0, |i| i + 1), "");
		self.send(SITE_LIST, wm::LB_SETCURSEL, i.unwrap_or(usize::MAX), "");
	}
	//------------------------------------------------------------------------------
	/** 転送画面の履歴候補を更新します。表示中のホストや他の接続条件は変えません。 */
	//------------------------------------------------------------------------------
	pub(super) fn rebuild_history(&mut self, history: Vec<Site>) {
		// 候補が変わらないときはホスト欄の編集状態を保つ。
		if self.manager.history == history {
			return;
		}
		let host = self.text(HOST);
		self.send(HOST, wm::CB_RESETCONTENT, 0, "");
		self.manager.history = history;
		// 読み直した全履歴を順番に追加し、選択番号との対応を保つ。
		for site in &self.manager.history {
			self.send(HOST, wm::CB_ADDSTRING, 0, &site.host);
		}
		self.set(HOST, &host);
	}

	//------------------------------------------------------------------------------
	/** 履歴から接続条件だけを復元し、登録先のパスワードを引き継がず入力を待ちます。 */
	//------------------------------------------------------------------------------
	pub(super) fn choose_history(&mut self) {
		let index = self.send(HOST, wm::CB_GETCURSEL, 0, "") as usize;
		// 未選択や古い候補の番号から接続条件を上書きしない。
		let Some(site) = self.manager.history.get(index).cloned() else {
			return;
		};
		self.fill_site(Some(&site), None);
		self.set(STATUS, self.t.ftp_ready);
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで、最後に接続した相手先に対応する入力欄だけを復元します。削除・変更済みの登録と、履歴にない手動ホストでは初期状態を維持します。 */
	//------------------------------------------------------------------------------
	pub(super) fn choose_last(&mut self, last: LastFtp) {
		match last {
			LastFtp::Registered(site) => {
				// 登録名だけでなく全接続条件を照合し、別の相手先や認証情報の誤選択を防ぐ。
				if let Some(index) = self
					.manager
					.items
					.iter()
					.position(|current| *current == site)
				{
					self.choose(Some(index), false);
				}
			}
			LastFtp::Manual(site) => {
				// 履歴の並びと元の条件を保持し、画面には最後に成功した条件を復元する。
				if let Some(index) = self
					.manager
					.history
					.iter()
					.position(|current| current.host.eq_ignore_ascii_case(&site.host))
				{
					// 候補と同じ条件の場合だけ、ホストコンボの選択もその候補に合わせる。
					if self.manager.history[index] == site {
						self.send(HOST, wm::CB_SETCURSEL, index, "");
					}
					self.fill_site(Some(&site), None);
				}
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 直接編集されたホストを登録先や履歴の認証情報から切り離します。 */
	//------------------------------------------------------------------------------
	pub(super) fn edit_host(&mut self) {
		self.manager.pending = None;
		self.manager.current = None;
		self.mark();
		self.clear_password();
		// ホストの手入力を始めたら以前の登録固有の項目を全て消す。
		for id in [SITE_NAME, KEY_FILE, PIN, PRESENTED, INITIAL] {
			self.set(id, "");
		}
		self.manager.key.clear();
		self.explain();
		self.enable();
	}

	//------------------------------------------------------------------------------
	/** 別の登録や複製に以前のパスワードを引き継ぎません。 */
	//------------------------------------------------------------------------------
	fn choose(&mut self, index: Option<usize>, duplicate: bool) {
		let site = index.and_then(|i| self.manager.items.get(i)).cloned();
		let current = index.filter(|_| !duplicate && site.is_some());
		self.fill_site(site.as_ref(), current);
	}

	//------------------------------------------------------------------------------
	/** 選択元に応じて登録名と保存設定を適用します。履歴、複製、未登録には登録番号を付けません。 */
	//------------------------------------------------------------------------------
	fn fill_site(&mut self, site: Option<&Site>, current: Option<usize>) {
		self.manager.pending = None;
		self.clear_password();
		let secure = site.is_none_or(|s| s.secure);
		self.set(SITE_NAME, current.and(site).map_or("", |s| &s.name));
		let host = site.map_or("", |s| s.host.as_str());
		// 同じホスト名を再設定して編集中の位置を動かさない。
		if self.text(HOST) != host {
			self.set(HOST, host);
		}
		self.set(USER, site.map_or("", |s| &s.user));
		self.set(PORT, &site.map_or(21, |s| s.port).to_string());
		self.set(KEY_FILE, site.map_or("", |s| &s.key));
		self.set(PIN, site.map_or("", |s| &s.fingerprint));
		self.set(PRESENTED, "");
		self.set(INITIAL, site.map_or("", |s| &s.remote));
		self.send(
			SECURITY,
			wm::CB_SETCURSEL,
			// TLS 優先の登録を暗号化必須の選択肢から区別する。
			if site.is_some_and(|s| s.prefer_tls) {
				3
			// SFTP では SSH 専用の認証項目が使える選択位置に戻す。
			} else if site.is_some_and(|s| s.sftp) {
				2
			} else {
				usize::from(!secure)
			},
			"",
		);
		self.explain();
		self.manager.current = current;
		self.mark();
		self.manager.key = self.text(KEY_FILE);
		let disabled = current.is_some()
			&& site.is_some_and(|s| self.manager.disabled.iter().any(|d| d.same_login(s)));
		self.send(REMEMBER, wm::BM_SETCHECK, usize::from(!disabled), "");
		self.show_password();
		self.enable();
	}
	//------------------------------------------------------------------------------
	/** 保存済みパスワードの参照と編集欄を同時に解除します。 */
	//------------------------------------------------------------------------------
	pub(super) fn clear_password(&mut self) {
		self.manager.masked = None;
		self.set(PASSWORD, "");
	}

	//------------------------------------------------------------------------------
	/** 保存チェックの状態を取得します。 */
	//------------------------------------------------------------------------------
	pub(super) fn remember(&self) -> bool {
		self.send(REMEMBER, wm::BM_GETCHECK, 0, "") == 1
	}

	//------------------------------------------------------------------------------
	/** 選択中の登録と認証条件が一致する場合だけ保存対象とします。 */
	//------------------------------------------------------------------------------
	pub(super) fn registered(&self, site: &Site) -> bool {
		self.manager
			.current
			.and_then(|i| self.manager.items.get(i))
			.is_some_and(|s| s.same_login(site))
	}

	//------------------------------------------------------------------------------
	/** 保存済みを示す固定長の記号だけを編集欄に表示します。 */
	//------------------------------------------------------------------------------
	pub(super) fn show_password(&mut self) {
		// 保存が有効でログイン先が登録内容と一致したときだけ伏せ字を表示する。
		if self.remember()
			&& let Some(site) = self.site()
			&& self.registered(&site)
			&& self.manager.stored.iter().any(|s| s.same_login(&site))
		{
			self.manager.masked = Some(site);
			self.set(PASSWORD, super::MASK);
		}
	}

	//------------------------------------------------------------------------------
	/** 登録編集は別の所有ウィンドウで行い、作成失敗時は転送画面をそのまま残します。 */
	//------------------------------------------------------------------------------
	pub(super) fn manage(&mut self, on: bool) -> io::Result<()> {
		// 同じ画面への切り替えで入力や確認状態を初期化しない。
		if on == self.manager.active {
			return Ok(());
		}
		let fields = [
			SITE_NAME, HOST, PORT, USER, KEY_FILE, PIN, INITIAL, PRESENTED,
		]
		.map(|id| (id, self.text(id)));
		let security = self.send(SECURITY, wm::CB_GETCURSEL, 0, "");
		let remember = self.remember();
		let password = zeroize::Zeroizing::new(self.text(PASSWORD));
		// 管理画面の生成に成功してから元のパスワード欄を空にする。
		if on {
			let child = create_manager(&self.frame, self.t)?;
			self.set(PASSWORD, "");
			self.manager_frame = Some(child);
			// 新しい管理画面に全登録名を元の順序で復元する。
			for site in &self.manager.items {
				self.send(SITE_LIST, wm::LB_ADDSTRING, 0, &site.name);
			}
		}
		// SAFETY: 両方ともこのスレッドの所有。管理画面を破棄する前に所有者を再度有効にします。
		unsafe {
			kb::EnableWindow(self.frame.handle, i32::from(!on));
		}
		// 所有者への入力を有効にしてから管理画面を破棄する。
		if !on {
			self.manager_frame = None;
		}
		self.manager.active = on;
		self.manager.delete = false;
		// 切り替え前に控えた全入力値を新しい画面の対応する欄へ移す。
		for (id, value) in fields {
			self.set(id, &value);
		}
		self.send(SECURITY, wm::CB_SETCURSEL, security as usize, "");
		self.send(REMEMBER, wm::BM_SETCHECK, usize::from(remember), "");
		self.manager.key = self.text(KEY_FILE);
		self.set(PASSWORD, &password);
		self.mark();
		self.explain();
		self.enable();
		self.set(
			STATUS,
			// 管理画面では登録方法、転送画面では接続準備の案内に戻す。
			if on {
				self.t.ftp_hint
			} else {
				self.t.ftp_ready
			},
		);
		// SAFETY: 表示済みの所有者または管理画面に入力を戻します。
		unsafe {
			// 入力値の復元が済んでから新しい管理画面を表示する。
			if on {
				wm::ShowWindow(self.active_window(), wm::SW_SHOW);
			}
			wm::SetForegroundWindow(self.active_window());
			// 登録を選ぶ画面では一覧、転送を始める画面ではホストに入力を戻す。
			kb::SetFocus(self.h(if on { SITE_LIST } else { HOST }));
		}
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** 登録名と接続条件を検査し、変更時だけ編集前の一覧と1始まりの登録位置を返します。失敗しても登録を変更しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn prepare_registration(
		&self,
		site: &mut Site,
	) -> Result<Option<(Vec<Site>, usize)>, &'static str> {
		// 登録名を省略したら画面にも保存候補にも同じホスト名を補う。
		if site.name.is_empty() {
			site.name.clone_from(&site.host);
			self.set(SITE_NAME, &site.name);
		}
		// 保存済みの内容と同じなら更新要求を省く。
		if self.manager.matches_saved(site) {
			return Ok(None);
		}
		let current = self.manager.current;
		let name = site.name.to_lowercase();
		// 編集中の登録自身を除き、大小文字だけが違う登録名の重複も防ぐ。
		if self
			.manager
			.items
			.iter()
			.enumerate()
			.any(|(i, s)| Some(i) != current && s.name.to_lowercase() == name)
		{
			return Err(self.t.ftp_name_error);
		}
		// 保存形式で扱えない項目を登録候補に含めない。
		if !super::sites::valid(site) {
			return Err(self.t.ftp_invalid);
		}
		let index = current.unwrap_or(self.manager.items.len());
		// 上限まで登録済みでも既存の位置への更新は許す。
		if index >= super::sites::SITE_LIMIT {
			return Err(self.t.ftp_store_error);
		}
		Ok(Some((self.manager.items.clone(), index + 1)))
	}

	//------------------------------------------------------------------------------
	/** 登録の選択、追加、更新、削除を処理します。保存完了までは元の登録を維持します。 */
	//------------------------------------------------------------------------------
	pub(super) fn profile(&mut self, id: usize) {
		let t = self.t;
		let current = self.manager.current;
		let confirmed = std::mem::take(&mut self.manager.delete);
		// 接続中の相手先を登録操作で別の設定に切り替えない。
		if self.connected {
			return;
		}
		match id {
			MANAGER | BACK => {
				self.manager.pending = None;
				// 管理画面へ移れなければ現在の画面で失敗を知らせる。
				if self.manage(id == MANAGER).is_err() {
					self.set(STATUS, t.ftp_failed);
				}
			}
			SECURITY => {
				self.clear_password();
				self.set(PRESENTED, "");
				let port = self.text(PORT);
				// FTP の既定ポートを使用中なら SSH の既定値に合わせる。
				if self.ssh() && port == "21" {
					self.set(PORT, "22");
				// SSH の既定値から FTP に戻す場合も独自のポート指定は保持する。
				} else if !self.ssh() && port == "22" {
					self.set(PORT, "21");
				}
				self.set(
					STATUS,
					// 通信方式の変更後は現在の画面に応じた操作案内を戻す。
					if self.manager.active {
						t.ftp_hint
					} else {
						t.ftp_ready
					},
				);
				self.explain();
				self.enable();
			}
			IMPORT | EXPORT | BROWSE if self.manager.active => {
				match super::picker::choose(self, id) {
					Ok(Some(path)) if id == IMPORT => {
						self.manager.saving = true;
						self.start(Action::Import(path));
					}
					Ok(Some(path)) if id == EXPORT => {
						self.start(Action::Export(path, self.manager.items.clone()))
					}
					Ok(Some(path)) => {
						// 鍵ファイルのパスを損失なく登録文字列に変換できる場合だけ適用する。
						if let Some(key) = path.to_str() {
							self.set(KEY_FILE, key);
							self.clear_password();
							self.explain();
						} else {
							self.set(STATUS, t.ftp_invalid);
						}
					}
					Ok(None) => {}
					Err(_) => self.set(STATUS, t.ftp_store_error),
				}
			}
			SITES | SITE_LIST | DUPLICATE | NEW_SITE => {
				let index = match id {
					SITES => (self.send(SITES, wm::CB_GETCURSEL, 0, "") as usize).checked_sub(1),
					SITE_LIST => {
						usize::try_from(self.send(SITE_LIST, wm::LB_GETCURSEL, 0, "")).ok()
					}
					DUPLICATE => current,
					_ => None,
				};
				self.choose(index, id == DUPLICATE);
				self.set(
					STATUS,
					// 接続先の選択後も管理画面では編集用の案内を出す。
					if self.manager.active {
						t.ftp_hint
					} else {
						t.ftp_ready
					},
				);
				// 新規登録と複製では新しい名前をすぐに入力できるようにする。
				if matches!(id, NEW_SITE | DUPLICATE) {
					// SAFETY: 作成済みの登録名入力欄に入力を渡します。
					unsafe {
						kb::SetFocus(self.h(SITE_NAME));
					}
				}
			}
			DELETE_SITE if self.manager.active => {
				// 手動入力中は削除できる登録がないため確認を開始しない。
				let Some(i) = current else {
					return;
				};
				// 登録名を示して再操作を待ち、初回の押下だけでは一覧を変えない。
				if !confirmed {
					self.manager.delete = true;
					self.set(
						STATUS,
						&format!("{}  {}", t.ftp_confirm_delete, self.manager.items[i].name),
					);
					return;
				}
				let mut items = self.manager.items.clone();
				items.remove(i);
				self.manager.saving = true;
				self.start(Action::Delete(items));
			}
			_ => {}
		}
	}
}

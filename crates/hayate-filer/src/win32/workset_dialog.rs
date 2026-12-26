//------------------------------------------------------------------------------
/*!
 * - ファイル: workset_dialog.rs
 * - 概要: 所有者付きの入力画面と確認画面を共通化します
 * - バージョン: 01.19.00
 * - 作成日: 2026/12/17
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
 *
 * 備考: 操作結果を呼び出し元に返します。子コントロールは所有者のフォントを借用します。
 */
//------------------------------------------------------------------------------

use std::io;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemServices::{
	SS_CENTERIMAGE, SS_ICON, SS_NOPREFIX, SS_PATHELLIPSIS,
};
use windows_sys::Win32::UI::{
	Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm,
};
use windows_sys::core::{PCWSTR, w};
use zeroize::Zeroizing;

use super::{
	Screen,
	frame::{self, check},
	rename, wide,
};
use crate::worksets::{Workset, valid_name};

// 所有者付き画面の WM_CLOSE は frame が CANCEL に変換する
const OK: usize = 1;
const CANCEL: usize = 2;

//------------------------------------------------------------------------------
/**
 * UI スレッドで主画面 ui の言語とフォントを借りて製品情報を表示します。
 * 閉じる操作でも画面の生成や入力の失敗時でも、選択や設定は変更しません
 */
//------------------------------------------------------------------------------
pub(super) fn about(ui: &Screen) -> io::Result<()> {
	let labels = ui.layout.language.labels();
	// 更新元のビルド設定で判定し、最適化済みの開発版も区別する
	let channel = if super::updates::PUBLIC {
		labels.about_public
	} else {
		labels.about_dev
	};
	let build = format!("{channel}  ·  Windows {}", std::env::consts::ARCH);
	let publisher = format!("{}    Shunji Ogawa", labels.about_publisher);
	let license = format!("{}    Apache License 2.0", labels.about_license);
	with_modal(ui, labels.about_title, (380, 194), |modal| {
		let icon = modal.place(
			w!("STATIC"),
			"",
			SS_ICON | SS_CENTERIMAGE,
			8700,
			(12, 12, 44, 44),
		)?;
		// SAFETY: 同じ UI スレッドの標準部品に実行形式の共有アイコンを貸す。解放は不要
		unsafe {
			wm::SendMessageW(icon, wm::STM_SETICON, frame::app_icon(false) as usize, 0);
		}
		// 著作権者はソースヘッダ、発行元はインストーラーの表記に合わせる
		for (id, text, top) in [
			(8701, crate::TITLE, 12),
			(8703, build.as_str(), 34),
			(8704, publisher.as_str(), 70),
			(8702, license.as_str(), 92),
			(8705, "Copyright © 2026 EnterSystem CO.,LTD.", 114),
		] {
			modal.place(
				w!("STATIC"),
				text,
				SS_NOPREFIX | SS_CENTERIMAGE,
				id,
				(66, top, 302, 22),
			)?;
		}
		let close = modal.place(
			w!("BUTTON"),
			labels.viewer_close,
			wm::WS_TABSTOP | wm::BS_DEFPUSHBUTTON as u32,
			CANCEL,
			(276, 156, 90, 24),
		)?;
		modal.show(close);
		modal.next_action(close, None, &[])?;
		Ok(())
	})
}
const FIELD: usize = 1061;
const CONFIRM_TEXT: usize = 1062;
const PROMPT: usize = 1063;
const HINT: usize = 1064;
const LOCATION: usize = 1065;
const CONFIRM_PASSWORD: usize = 1066;
const PASSWORD_HINT: usize = 1067;

//------------------------------------------------------------------------------
/**
 * UI スレッドで owner の選択画像の original を編集し、拡張子を除く end までを選択します。
 * 不正名は訂正を促し、取消は None、生成や読み取り失敗はエラーを返します
 */
//------------------------------------------------------------------------------
pub(super) fn image_name(
	ui: &Screen,
	owner: HWND,
	original: &str,
	end: usize,
) -> io::Result<Option<String>> {
	item_name(ui, owner, ui.layout.language.labels().rename, original, end)
}

//------------------------------------------------------------------------------
/** owner 上で caption の名前入力を表示します。original の先頭 end 単位を選択し、取消時は変更せず None を返します */
//------------------------------------------------------------------------------
pub(super) fn item_name(
	ui: &Screen,
	owner: HWND,
	caption: &str,
	original: &str,
	end: usize,
) -> io::Result<Option<String>> {
	let t = ui.layout.language.labels();
	with_modal_owner(ui, owner, caption, (420, 138), |modal| {
		modal.place(w!("STATIC"), t.name, 0, PROMPT, (12, 12, 396, 18))?;
		let field = modal.place(
			w!("EDIT"),
			original,
			wm::WS_TABSTOP | wm::WS_BORDER | wm::ES_AUTOHSCROLL as u32,
			FIELD,
			(12, 34, 396, 18),
		)?;
		let hint = modal.place(w!("STATIC"), t.rename_edit, 0, HINT, (12, 61, 396, 33))?;
		let (_, cancel) = modal.buttons(t.key_ok, OK, 100)?;
		modal.show(field);
		// SAFETY: 同じスレッドの入力欄へ UTF-16 単位の範囲を渡す
		unsafe { wm::SendMessageW(field, cc::EM_SETSEL, 0, end as isize) };
		while modal.accepted(cancel, Some(field))? {
			if let Some(value) = input(field)?
				&& rename::valid_name(value.as_ref())
			{
				return Ok(Some(value));
			}
			// SAFETY: 表示中の子に終端付きの案内を同期送信する
			unsafe {
				check(wm::SetWindowTextW(hint, wide(t.rename_invalid).as_ptr()))?;
				kb::SetFocus(field);
			}
		}
		Ok(None)
	})
}

/// UI スレッドの所有者付きウィンドウと配置に必要な情報です
pub(super) struct Modal<'a> {
	/// 子ウィンドウがフォントを借用する主画面です
	ui: &'a Screen,
	/// `create` の呼び出し元が所有するウィンドウです。すべての子を所有します
	pub(super) handle: HWND,
	/// この画面に対する操作中に無効にする所有者です
	owner: HWND,
	/// 既存の設定画面と同じ、配置の基準にする文字高です
	pub(super) units: i32,
	/// モーダル操作中に受け取った主画面の値通知を、終了後に順序を保って返します
	deferred: std::cell::RefCell<Vec<wm::MSG>>,
}

impl Modal<'_> {
	//------------------------------------------------------------------------------
	/** 指定クラスと ID の子を同じ UI スレッドで作成し、親に対する矩形に配置します。失敗時は親が子を回収します */
	//------------------------------------------------------------------------------
	pub(super) fn place(
		&self,
		class: PCWSTR,
		label: &str,
		style: u32,
		id: usize,
		(x, y, width, height): (i32, i32, i32, i32),
	) -> io::Result<HWND> {
		let control = frame::child_of(&self.ui.frame, self.handle, class, label, style, id)?;
		let scale = |value| value * self.units / 12;
		// SAFETY: 子の生成直後に、所有する UI スレッドで配置する
		check(unsafe {
			wm::MoveWindow(control, scale(x), scale(y), scale(width), scale(height), 0)
		})?;
		Ok(control)
	}

	//------------------------------------------------------------------------------
	/**
	 * `top` に確定と取消のボタンを配置し、UI スレッドで借用するハンドルをその順に返します。
	 * 確定の表示名は `caption`、既定枠のボタンは `default` で指定します。
	 * `top` は [`Self::place`] と同じ単位です。作成失敗時は親が子を回収します
	 */
	//------------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "契約コメントをタブで字下げします。"
	)]
	fn buttons(&self, caption: &str, default: usize, top: i32) -> io::Result<(HWND, HWND)> {
		let style = |id| {
			// キーボード移動時に使われる既定のボタン枠を指定する
			wm::WS_TABSTOP
				// Enter の既定操作に対応するボタンだけを強調する
				| if id == default {
					wm::BS_DEFPUSHBUTTON as u32
				} else {
					wm::BS_PUSHBUTTON as u32
				}
		};
		let ok = self.place(w!("BUTTON"), caption, style(OK), OK, (224, top, 86, 26))?;
		let cancel = self.place(
			w!("BUTTON"),
			self.ui.layout.language.labels().key_cancel,
			style(CANCEL),
			CANCEL,
			(318, top, 90, 26),
		)?;
		Ok((ok, cancel))
	}

	//------------------------------------------------------------------------------
	/** 子を配置済みの画面を表示し、同じ UI スレッドで子 `focus` に入力を渡します */
	//------------------------------------------------------------------------------
	pub(super) fn show(&self, focus: HWND) {
		// SAFETY: 呼び出し元は有効な画面を所有し、その直接の子へ入力を渡す
		unsafe {
			wm::ShowWindow(self.handle, wm::SW_SHOW);
			kb::SetFocus(focus);
		}
	}

	//------------------------------------------------------------------------------
	/** 確定で `true`、取消・終了要求で `false` を返します。`field` は存在する場合だけ IME の状態を調べます。取得失敗時は操作を確定しません */
	//------------------------------------------------------------------------------
	fn accepted(&self, cancel: HWND, field: Option<HWND>) -> io::Result<bool> {
		Ok(self.next_action(cancel, field, &[])? == OK)
	}

	//------------------------------------------------------------------------------
	/** 指定したボタンの操作番号を返します。終了は取消に変換し、複数行の編集欄には改行キーを渡します */
	//------------------------------------------------------------------------------
	pub(super) fn next_action(
		&self,
		cancel: HWND,
		field: Option<HWND>,
		actions: &[usize],
	) -> io::Result<usize> {
		self.next_action_fields(cancel, field.as_slice(), None, actions)
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで fields の IME と combo の展開を優先し、確定・取消・actions の番号を返します。取得失敗時は確定しません */
	//------------------------------------------------------------------------------
	pub(super) fn next_action_fields(
		&self,
		cancel: HWND,
		fields: &[HWND],
		combo: Option<HWND>,
		actions: &[usize],
	) -> io::Result<usize> {
		self.next_filtered(cancel, fields, combo, actions, |_| None)
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで next_action_fields と同じ入力を扱い、filter が返す 0 は消費、正数は操作として返し、None は通常配送します。取得失敗時は確定しません */
	//------------------------------------------------------------------------------
	pub(super) fn next_filtered(
		&self,
		cancel: HWND,
		fields: &[HWND],
		combo: Option<HWND>,
		actions: &[usize],
		mut filter: impl FnMut(&wm::MSG) -> Option<usize>,
	) -> io::Result<usize> {
		let mut message = wm::MSG::default();
		// IME の合成ウィンドウはダイアログの子ではないため、スレッド全体を対象にする
		loop {
			// SAFETY: 現在のスレッドが所有する画面と書き込み可能なメッセージ領域を渡す
			match unsafe { wm::GetMessageW(&raw mut message, null_mut(), 0, 0) } {
				-1 => return Err(io::Error::last_os_error()),
				0 => {
					// SAFETY: 外側の UI ループに同じ終了コードを引き継ぐ
					unsafe { wm::PostQuitMessage(message.wParam as i32) };
					return Ok(CANCEL);
				}
				_ => {}
			}
			// 無効化した画面と主画面の専用通知は、それぞれ外側のループで処理する
			if (message.hwnd == self.ui.frame.handle || message.hwnd == self.owner)
				&& matches!(
					message.message,
					frame::COMMAND | frame::RESIZE | frame::SORT | frame::EXPAND
				) {
				self.deferred.borrow_mut().push(message);
				continue;
			}
			// SAFETY: 所有するダイアログの親子関係を照会し、外部の IME 通知はその宛先へ直接渡す
			if message.hwnd != self.handle && unsafe { wm::IsChild(self.handle, message.hwnd) } == 0
			{
				// SAFETY: 同じスレッドのキューから受け取った通知をそのまま同期配送する
				unsafe {
					wm::TranslateMessage(&message);
					wm::DispatchMessageW(&message);
				}
				continue;
			}
			// 入力欄固有の処理を通常のキー配送より優先する
			if let Some(action) = filter(&message) {
				// 消費済みの通知はダイアログを閉じずに読み飛ばす
				if action == 0 {
					continue;
				}
				return Ok(action);
			}
			// 画面の確定・取消と、IME の合成テキストに対する操作を区別する
			let key = message.wParam as u16;
			// 候補の選択・取消で画面まで閉じないよう、展開中はコンボボックスに処理を任せる
			if message.message == wm::WM_KEYDOWN
				&& matches!(key, kb::VK_RETURN | kb::VK_ESCAPE)
				&& Some(message.hwnd) == combo
				// SAFETY: 同じ UI スレッドで所有する子の展開状態だけを同期照会する
				&& unsafe { wm::SendMessageW(message.hwnd, wm::CB_GETDROPPEDSTATE, 0, 0) } != 0
			{
				// SAFETY: 入力先と同じスレッドのキューから取得したキーを元の宛先に渡す
				unsafe { wm::DispatchMessageW(&message) };
				continue;
			}
			let composing = message.message == wm::WM_KEYDOWN
				&& matches!(key, kb::VK_RETURN | kb::VK_ESCAPE | kb::VK_TAB)
				&& fields.contains(&message.hwnd)
				&& rename::composing(message.hwnd);
			match (message.message, message.wParam) {
				(frame::COMMAND, id) if id == OK || id == CANCEL || actions.contains(&id) => {
					return Ok(id);
				}
				// 変換を確定したキーの長押しでダイアログまで確定・取消しない
				(wm::WM_KEYDOWN, _)
					if !composing
						&& matches!(key, kb::VK_RETURN | kb::VK_ESCAPE)
						&& message.lParam & (1 << 30) != 0 =>
				{
					continue;
				}
				(wm::WM_KEYDOWN, _) if !composing && key == kb::VK_ESCAPE => return Ok(CANCEL),
				(wm::WM_KEYDOWN, _) if !composing && key == kb::VK_RETURN => {
					// 取消ボタンを既定の確定操作より優先する
					if message.hwnd == cancel {
						return Ok(CANCEL);
					}
					// 追加操作のない画面では標準の確定結果を返す
					if actions.is_empty() {
						return Ok(OK);
					}
					// SAFETY: 入力元は上で確認したダイアログの子です。編集欄には通常の改行操作を配送します
					unsafe {
						let id = wm::GetDlgCtrlID(message.hwnd) as usize;
						// 呼び出し側が登録した操作番号だけを受け付ける
						if actions.contains(&id) {
							return Ok(id);
						}
						wm::TranslateMessage(&message);
						wm::DispatchMessageW(&message);
					}
				}
				_ => {
					// SAFETY: OS から受け取った入力を、この画面と同じ UI スレッドで配送する
					unsafe {
						// 変換中のキーはダイアログの決定操作に使わない
						if composing || wm::IsDialogMessageW(self.handle, &message) == 0 {
							wm::TranslateMessage(&message);
							wm::DispatchMessageW(&message);
						}
					}
				}
			}
		}
	}
}

//------------------------------------------------------------------------------
/**
 * `ui` の中央に `caption` と製品バージョンを持つ画面を作り、同じ UI スレッドで `run` を呼びます。
 * `run` は画面と所有者のフォントを処理中だけ借用します。正常終了・失敗のいずれでも、
 * 主画面を有効に戻してからモーダル画面を破棄します。失敗時は操作を確定しません
 */
//------------------------------------------------------------------------------
pub(super) fn with_modal<T>(
	ui: &Screen,
	caption: &str,
	(width, height): (i32, i32),
	run: impl FnOnce(&Modal<'_>) -> io::Result<T>,
) -> io::Result<T> {
	with_modal_owner(ui, ui.frame.handle, caption, (width, height), run)
}

//------------------------------------------------------------------------------
/**
 * 同じ UI スレッドの owner を操作中だけ無効にして run を実行します。
 * run が失敗した場合も所有者の有効状態を戻し、共有フォントを借りた画面と子を破棄します
 */
//------------------------------------------------------------------------------
pub(super) fn with_modal_owner<T>(
	ui: &Screen,
	owner: HWND,
	caption: &str,
	(width, height): (i32, i32),
	run: impl FnOnce(&Modal<'_>) -> io::Result<T>,
) -> io::Result<T> {
	let modal = create_for(ui, owner, caption, (width, height), true)?;
	let handle = modal.handle;
	// SAFETY: 所有者は同じ UI スレッドで、画面を破棄するまで存続する
	let (was_enabled, focus) = unsafe {
		let was_enabled = kb::IsWindowEnabled(owner);
		let focus = kb::GetFocus();
		kb::EnableWindow(owner, 0);
		(was_enabled, focus)
	};
	let result = run(&modal);
	// SAFETY: 所有者の状態を戻してから画面と子を一度だけ破棄する。復帰先は生存する所有者と子に限る
	let destroyed = unsafe {
		kb::EnableWindow(owner, was_enabled);
		let destroyed = check(wm::DestroyWindow(handle));
		// 再び有効になった所有画面内だけでフォーカスを復元する
		if was_enabled != 0 && (focus == owner || wm::IsChild(owner, focus) != 0) {
			kb::SetFocus(focus);
		}
		destroyed
	};
	// 保留した通知を元の順でメッセージキューへ戻す
	for msg in modal.deferred.into_inner() {
		// SAFETY: 主画面と所有者の生存中に数値のみを運ぶ自前の通知を元の宛先に戻す
		check(unsafe { wm::PostMessageW(msg.hwnd, msg.message, msg.wParam, msg.lParam) })?;
	}
	let value = result?;
	destroyed?;
	Ok(value)
}

//------------------------------------------------------------------------------
/** この UI スレッドの入力欄 `field` から UTF-16 の入力を読み取ります。空欄は空文字列、不正な UTF-16 は `None` を返します。読み取りに失敗するとエラーを返します */
//------------------------------------------------------------------------------
fn input(field: HWND) -> io::Result<Option<String>> {
	// SAFETY: 有効な EDIT にテキストの長さを同期照会する
	let length = unsafe { wm::GetWindowTextLengthW(field) };
	// 空欄は検証側で不正値として案内する
	if length == 0 {
		return Ok(Some(String::new()));
	}
	let capacity = length
		.checked_add(1)
		.ok_or_else(|| io::Error::other("作業セット名の入力が長すぎます。"))?;
	let mut text = vec![0_u16; capacity as usize];
	// SAFETY: 終端分を含む UTF-16 コード単位数と一致する書き込み領域を貸す
	let copied = unsafe { wm::GetWindowTextW(field, text.as_mut_ptr(), capacity) };
	// 長さ照会とコピーの間に入力は配送しない。途中まで読み取った名前は使わない
	if copied != length {
		return Err(io::Error::other("作業セット名を読み取れません。"));
	}
	Ok(String::from_utf16(&text[..copied as usize]).ok())
}

//------------------------------------------------------------------------------
/** 同じ UI スレッドのパスワード欄から、終端を除く UTF-16 を消去付きの所有領域へ読み取ります */
//------------------------------------------------------------------------------
fn read_password(field: HWND) -> io::Result<Zeroizing<Vec<u16>>> {
	// SAFETY: 現在の UI スレッドで所有する EDIT の長さだけを照会する
	let length = unsafe { wm::GetWindowTextLengthW(field) };
	let capacity = length.checked_add(1).ok_or(io::ErrorKind::InvalidData)?;
	let mut password = Zeroizing::new(vec![0; capacity as usize]);
	// SAFETY: 終端を含めた容量の書き込み領域を同期処理中だけ貸す
	let copied = unsafe { wm::GetWindowTextW(field, password.as_mut_ptr(), capacity) };
	// 照会した長さと違う入力を認証に使わない
	if copied != length {
		return Err(io::ErrorKind::InvalidData.into());
	}
	password.truncate(copied as usize);
	Ok(password)
}

//------------------------------------------------------------------------------
/**
 * 書庫操作のパスワードを UI スレッドで取得します。owner は処理の終わりまで同じスレッドで生存し、
 * name は表示だけに用います。create が Some(true) なら ZIP、Some(false) なら 7z の作成用に
 * 確認欄を設け、None は解凍用とします。retry では前回の試行の失敗を案内します。
 * 確定入力は消去付きの終端なし UTF-16 を返します。取消は None、画面や読み取りの失敗はエラーを
 * 返し、入力値を保持しません。この画面内で書庫の読み書きは実行しません
 */
//------------------------------------------------------------------------------
pub(super) fn archive_password(
	ui: &Screen,
	owner: HWND,
	name: &str,
	create: Option<bool>,
	retry: bool,
) -> io::Result<Option<Zeroizing<Vec<u16>>>> {
	let labels = ui.layout.language.labels();
	password(
		ui,
		owner,
		PasswordPrompt {
			caption: labels.archive_password,
			location: Some(name),
			confirmation: create.is_some(),
			required: create.map(|_| labels.archive_mismatch),
			zip_hint: create.filter(|zip| *zip).map(|_| labels.archive_zip_hint),
			policy: create
				.filter(|zip| !zip)
				.map(|_| labels.archive_names_visible),
			// 認証失敗後の再入力を最初の要求と区別する
			notice: if retry {
				labels.archive_wrong_password
			} else {
				""
			},
		},
	)
}

/**
 * `ui` を所有するスレッドで設定バックアップのパスワードを受け付けます。
 * `import` が真なら入力は一欄、偽なら確認欄を設けます。いずれも空欄では確定しません。
 * 確定で終端を含まない消去付き UTF-16、取消で `None`、画面や入力の取得失敗でエラーを
 * 返します。設定とファイルには触れません
 */
pub(super) fn backup_password(
	ui: &Screen,
	import: bool,
) -> io::Result<Option<Zeroizing<Vec<u16>>>> {
	let labels = ui.layout.language.labels();
	password(
		ui,
		ui.frame.handle,
		PasswordPrompt {
			caption: labels.backup_password,
			location: None,
			confirmation: !import,
			required: Some(labels.backup_password_required),
			zip_hint: None,
			policy: None,
			notice: "",
		},
	)
}

/// パスワード画面の構成と、認証に渡す前に確かめる条件です
struct PasswordPrompt<'a> {
	/// ウィンドウタイトルと最初の入力欄の表示名です
	caption: &'a str,
	/// 表示する対象名です。指定がある場合だけ上段を設けます
	location: Option<&'a str>,
	/// パスワードを再入力する欄を設けるかを示します
	confirmation: bool,
	/// 空欄を拒否する場合の案内です
	required: Option<&'a str>,
	/// ZIP の入力を印字可能な ASCII 99 文字以下に制限する場合の案内です
	zip_hint: Option<&'a str>,
	/// ZIP 固有の制限に代わる書庫形式の注意事項です
	policy: Option<&'a str>,
	/// 最初の表示時に入力欄の下へ置く案内です
	notice: &'a str,
}

/**
 * 同じ UI スレッドの `owner` に対して `prompt` のパスワード画面を開きます。
 * 確定時は検査済みの消去付き UTF-16、取消時は `None` を返します。
 * 入力取得の失敗時はエラーを返し、確定・取消・失敗のどの場合も編集欄と履歴を破棄前に消します
 */
fn password(
	ui: &Screen,
	owner: HWND,
	prompt: PasswordPrompt<'_>,
) -> io::Result<Option<Zeroizing<Vec<u16>>>> {
	let labels = ui.layout.language.labels();
	// 対象と入力条件の表示に必要な段だけを確保する
	let top = if prompt.location.is_some() { 39 } else { 12 };
	let confirm_top = top + 49;
	let policy_top = confirm_top + 46;
	let policy = prompt.zip_hint.or(prompt.policy);
	let hint_top = if policy.is_some() {
		policy_top + 30
	} else if prompt.confirmation {
		policy_top
	} else {
		confirm_top
	};
	let buttons_top = hint_top + 38;
	with_modal_owner(
		ui,
		owner,
		prompt.caption,
		(420, buttons_top + 38),
		|modal| {
			if let Some(name) = prompt.location {
				modal.place(
					w!("STATIC"),
					name,
					SS_NOPREFIX | SS_PATHELLIPSIS,
					LOCATION,
					(12, 12, 396, 23),
				)?;
			}
			modal.place(
				w!("STATIC"),
				prompt.caption,
				SS_NOPREFIX,
				PROMPT,
				(12, top, 396, 18),
			)?;
			let password_style =
				wm::WS_TABSTOP | wm::WS_BORDER | (wm::ES_PASSWORD | wm::ES_AUTOHSCROLL) as u32;
			let field = modal.place(
				w!("EDIT"),
				"",
				password_style,
				FIELD,
				(12, top + 19, 396, 23),
			)?;
			// 新しいパスワードを決めるときだけ確認を求める
			let confirmation = if prompt.confirmation {
				modal.place(
					w!("STATIC"),
					labels.archive_confirm_password,
					SS_NOPREFIX,
					CONFIRM_TEXT,
					(12, confirm_top, 396, 18),
				)?;
				Some(modal.place(
					w!("EDIT"),
					"",
					password_style,
					CONFIRM_PASSWORD,
					(12, confirm_top + 19, 396, 23),
				)?)
			} else {
				None
			};
			// 書庫形式で異なるパスワードの制限を案内する
			if let Some(policy) = policy {
				modal.place(
					w!("STATIC"),
					policy,
					SS_NOPREFIX,
					PASSWORD_HINT,
					(12, policy_top, 396, 29),
				)?;
			}
			let hint = modal.place(
				w!("STATIC"),
				prompt.notice,
				SS_NOPREFIX,
				HINT,
				(12, hint_top, 396, 35),
			)?;
			let (_, cancel) = modal.buttons(labels.key_ok, OK, buttons_top)?;
			let fields = [field, confirmation.unwrap_or(null_mut())];
			let fields = &fields[..1 + usize::from(prompt.confirmation)];
			modal.show(field);
			let result = (|| {
				// 確定入力を検証し受理または取消まで再入力を許す
				while modal.next_action_fields(cancel, fields, None, &[])? == OK {
					let value = read_password(field)?;
					// ZIP 固有の制限に違反したら最初の欄に戻す
					let (reason, focus) = if let Some(reason) = prompt.zip_hint.filter(|_| {
						value.len() > 99 || value.iter().any(|unit| !(0x20..=0x7e).contains(unit))
					}) {
						(reason, field)
					// 必須の場合は、空欄のまま確定させない
					} else if let Some(reason) = prompt.required.filter(|_| value.is_empty()) {
						(reason, field)
					// 再入力が異なる場合は確認欄だけに戻す
					} else if let Some(confirm) = confirmation
						&& *value != *read_password(confirm)?
					{
						(labels.archive_mismatch, confirm)
					} else {
						return Ok(Some(value));
					};
					// SAFETY: メッセージには案内文だけを渡し、有効な子の選択位置を同期設定する
					unsafe {
						check(wm::SetWindowTextW(hint, wide(reason).as_ptr()))?;
						kb::SetFocus(focus);
						wm::SendMessageW(focus, cc::EM_SETSEL, 0, -1);
					}
				}
				Ok(None)
			})();
			// 閉じる前にすべてのパスワード欄と取り消し履歴を消す
			for &field in fields {
				// SAFETY: 破棄前に自画面の EDIT の表示と取り消し履歴を消去する
				unsafe {
					wm::SetWindowTextW(field, w!(""));
					wm::SendMessageW(field, cc::EM_EMPTYUNDOBUFFER, 0, 0);
				}
			}
			result
		},
	)
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで作業セット名の入力画面を開き、`sets` に重複しない名前を返します。
 * 文字が上下中央に収まるように入力枠を設定フォントに合わせます。
 * 前後の空白を取り除き、不正な名前では訂正できるよう入力欄を残します。
 * 取消は `None`、画面や入力の読み取りに失敗した場合はエラーを返します。
 * 作業セットやロック中のタブは変更しません
 */
//------------------------------------------------------------------------------
pub(super) fn name(ui: &Screen, sets: &[Workset]) -> io::Result<Option<String>> {
	let labels = ui.layout.language.labels();
	with_modal(ui, labels.workset_add_title, (420, 138), |modal| {
		modal.place(
			w!("STATIC"),
			labels.workset_name,
			0,
			PROMPT,
			(12, 12, 396, 18),
		)?;
		// 単一行 EDIT は上端から描画するため、上下の枠と余白を文字高に加える
		let field = frame::child_of(
			&ui.frame,
			modal.handle,
			w!("EDIT"),
			"",
			wm::WS_TABSTOP | wm::WS_BORDER | wm::ES_AUTOHSCROLL as u32,
			FIELD,
		)?;
		let height = ui.frame.px + 5;
		let top = 31 * modal.units / 12 + (23 * modal.units / 12 - height) / 2;
		// SAFETY: UI スレッドで表示前の子を元の入力領域の中央に配置する
		check(unsafe { wm::MoveWindow(field, modal.units, top, 33 * modal.units, height, 0) })?;
		let hint = modal.place(w!("STATIC"), "", 0, HINT, (12, 61, 396, 33))?;
		let (_, cancel) = modal.buttons(labels.key_ok, OK, 100)?;
		modal.show(field);
		// 確定を押すたびに検証し、正しい名前または取消を受け取るまで表示を続ける
		while modal.accepted(cancel, Some(field))? {
			let text = input(field)?;
			let value = text
				.as_deref()
				.map(str::trim)
				.filter(|name| valid_name(name));
			let reason = match value {
				Some(value) => {
					let folded = value.to_lowercase();
					// 永続化と同じ比較で既存名の上書きを防ぐ
					if !sets.iter().any(|set| set.name.to_lowercase() == folded) {
						return Ok(Some(value.to_owned()));
					}
					labels.workset_duplicate
				}
				None => labels.workset_invalid,
			};
			// SAFETY: 画面の子へ終端付きの文言と選択範囲を同期的に渡す
			unsafe {
				check(wm::SetWindowTextW(hint, wide(reason).as_ptr()))?;
				kb::SetFocus(field);
				wm::SendMessageW(field, cc::EM_SETSEL, 0, -1);
			}
		}
		Ok(None)
	})
}

//------------------------------------------------------------------------------
/** UI スレッドで `name` の作業セットを表示し、削除を選んだ場合だけ `true` を返します。取消やエラーで作業セットを変更しません */
//------------------------------------------------------------------------------
pub(super) fn confirm(ui: &Screen, name: &str) -> io::Result<bool> {
	let labels = ui.layout.language.labels();
	question(
		ui,
		labels.workset_delete_title,
		&labels.workset_delete_confirm.replace("{name}", name),
	)
}

//------------------------------------------------------------------------------
/** UI スレッドで確認文を表示します。取消に初期フォーカスを置き、失敗時には操作を確定しません */
//------------------------------------------------------------------------------
pub(super) fn question(ui: &Screen, title: &str, text: &str) -> io::Result<bool> {
	question_for(ui, ui.frame.handle, title, text)
}

//------------------------------------------------------------------------------
/** UI スレッドで owner を借りて title と text を表示します。OK で true、取消で false を返し、失敗時は確定しません */
//------------------------------------------------------------------------------
pub(super) fn question_for(ui: &Screen, owner: HWND, title: &str, text: &str) -> io::Result<bool> {
	let labels = ui.layout.language.labels();
	with_modal_owner(ui, owner, title, (420, 138), |modal| {
		modal.place(
			w!("STATIC"),
			text,
			SS_NOPREFIX,
			CONFIRM_TEXT,
			(12, 12, 396, 78),
		)?;
		let (_, cancel) = modal.buttons(labels.key_ok, CANCEL, 100)?;
		// Enter だけで誤って削除しないよう、初期フォーカスを取消に置く
		modal.show(cancel);
		modal.accepted(cancel, None)
	})
}

//------------------------------------------------------------------------------
/**
 * UI スレッドでネットワーク上の削除を確認します。初期フォーカスと既定枠は OK に置きます
 *
 * # Arguments
 *
 * - `ui`: 画面と共有フォントの所有者です
 * - `title`: 製品名とバージョンを付ける前のタイトルです
 * - `owner`: 確認中に無効化する操作元の画面です
 * - `text`: 警告文と場所の表示を一つの改行でつないだ文字列です。警告文は画面の幅で折り返します
 *
 * # Returns
 *
 * OK で `true`、取消・Esc・閉じる操作で `false` を返します
 *
 * # Errors
 *
 * 画面の作成、メッセージ取得、後始末に失敗した場合はエラーを返します。
 * 操作を確定した場合も、この関数内ではファイルを変更しません
 */
//------------------------------------------------------------------------------
pub(super) fn confirm_network_delete(
	ui: &Screen,
	owner: HWND,
	title: &str,
	text: &str,
) -> io::Result<bool> {
	let (warning, location) = text.split_once('\n').unwrap_or((text, ""));
	let labels = ui.layout.language.labels();
	with_modal_owner(ui, owner, title, (420, 124), |modal| {
		modal.place(
			w!("STATIC"),
			warning,
			SS_NOPREFIX,
			CONFIRM_TEXT,
			(12, 12, 396, 34),
		)?;
		// 二行程度で折り返して表示し、長いパスはスクロールして末尾まで確認できるようにする
		modal.place(
			w!("EDIT"),
			location,
			wm::WS_TABSTOP
				| wm::WS_VSCROLL
				| (wm::ES_MULTILINE | wm::ES_READONLY | wm::ES_AUTOVSCROLL) as u32,
			LOCATION,
			(12, 48, 396, 32),
		)?;
		let (ok, cancel) = modal.buttons(labels.key_ok, OK, 86)?;
		modal.show(ok);
		modal.accepted(cancel, None)
	})
}

//------------------------------------------------------------------------------
/** 画像・動画用に主画面から独立した非表示画面を生成します。成功時は呼出元が同じ UI スレッドで破棄します */
//------------------------------------------------------------------------------
pub(super) fn create<'a>(
	ui: &'a Screen,
	caption: &str,
	(width, height): (i32, i32),
) -> io::Result<Modal<'a>> {
	create_for(ui, ui.frame.handle, caption, (width, height), false)
}

//------------------------------------------------------------------------------
/** owner を基準に非表示画面を作成し、modal のときだけ owner の手前に固定します。失敗時は親を維持します */
//------------------------------------------------------------------------------
fn create_for<'a>(
	ui: &'a Screen,
	owner: HWND,
	caption: &str,
	(width, height): (i32, i32),
	modal: bool,
) -> io::Result<Modal<'a>> {
	let units = ui.frame.px.max(12);
	let style = wm::WS_POPUP | wm::WS_CAPTION | wm::WS_SYSMENU;
	let extended = wm::WS_EX_DLGMODALFRAME;
	let title = wide(&format!("{caption} — {}", crate::TITLE));
	let mut bounds = RECT {
		right: width * units / 12,
		bottom: height * units / 12,
		..Default::default()
	};
	let mut parent = RECT::default();
	// SAFETY: 登録済みクラスと有効な所有者、書き込み可能な矩形、終端付きのタイトルを貸す
	let handle = unsafe {
		check(wm::AdjustWindowRectEx(&raw mut bounds, style, 0, extended))?;
		check(wm::GetWindowRect(owner, &raw mut parent))?;
		let width = bounds.right - bounds.left;
		let height = bounds.bottom - bounds.top;
		wm::CreateWindowExW(
			extended,
			w!("HayateFiler.Main"),
			title.as_ptr(),
			style,
			parent.left + (parent.right - parent.left - width) / 2,
			parent.top + (parent.bottom - parent.top - height) / 2,
			width,
			height,
			if modal { owner } else { null_mut() },
			null_mut(),
			GetModuleHandleW(null()),
			null(),
		)
	};
	check(i32::from(!handle.is_null()))?;
	let modal = Modal {
		ui,
		handle,
		owner,
		units,
		deferred: Default::default(),
	};
	Ok(modal)
}

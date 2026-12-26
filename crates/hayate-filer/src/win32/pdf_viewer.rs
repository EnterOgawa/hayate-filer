//------------------------------------------------------------------------------
/*!
 * - ファイル: pdf_viewer.rs
 * - 概要: ローカル PDF を WebView2 で表示し、テキストの選択・コピー、本文編集と印刷を提供します
 * - バージョン: 01.08.00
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

mod bitmap;
mod canvas;
mod codec;
mod document;
mod font;
mod format;
mod geometry;
mod panel;
mod split;
mod split_dialog;

use super::{
	Screen,
	frame::{self, Frame, check},
	theme,
	view::place,
	viewer, wide,
};
use crate::language::Labels;
use std::{
	cell::{Cell, OnceCell},
	fmt::Write,
	io,
	path::{Path, PathBuf},
	rc::Rc,
};
use webview2_com::{self as web, Microsoft::Web::WebView2::Win32 as edge};
use windows::Win32::Foundation::{HWND, RECT};
use windows_core::{HSTRING, Interface, PCWSTR, Result as ComResult};
use windows_sys::{
	Win32::{
		Foundation as sys,
		System::SystemServices::{SS_CENTERIMAGE, SS_NOPREFIX, SS_PATHELLIPSIS},
		UI::{Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
	},
	core::w,
};

const STATUS: usize = 2305;
const COPY_FAILED: &str = "コピーできませんでした。Ctrl+C をお試しください。";
const COPY: usize = 2327;
const SPLIT: usize = 2326;
const PRINT: usize = 2306;
const CLOSE: usize = 2;

/// UI ループが所有する PDF 画面です。WebView2 の通知には編集状態を公開しません
pub(super) struct Dialog {
	/// 編集欄のフォントを解放する前に、閲覧部と親子のウィンドウを閉じます
	browser: Rc<Browser>,
	/// UI ループで主画面の所有権を移すときのサイズを抑えるため、編集状態を別に確保します
	panel: Box<panel::Panel>,
	/// ボタンが借用する画像です。親の破棄後まで保持します
	icons: std::cell::RefCell<super::tools::Tools<3>>,
	/// 親とともに破棄する操作説明です
	tips: sys::HWND,
}

/// WebView2 のコールバックが UI スレッドで弱参照から取得できる閲覧部です
struct Browser {
	/// WebView2 を閉じた後に破棄する親です
	frame: Frame,
	/// 編集中は閲覧の完了通知で状態欄と分割ボタンを上書きしません
	editing: Cell<bool>,
	/// 印刷プレビューが閲覧面に重なっている間だけ真です
	preview: Cell<bool>,
	/// 読込状態と原文のパスを表示します
	status: sys::HWND,
	/// 標準タイトルバーに戻すファイル名と版数です
	title: String,
	/// 編集に切り替える子ボタンです
	toggle: sys::HWND,
	/// 閲覧中の原本を安全分割するボタンです
	split: sys::HWND,
	/// 閲覧時の本文コピーです
	copy: sys::HWND,
	/// 閲覧画面の読み込み結果です。初回の通知までは未確定です
	loaded: Cell<Option<bool>>,
	/// 初期化中の通知にも使う表示言語です
	labels: &'static Labels,
	/// 開く時点で選択したパスです
	path: PathBuf,
	/// UI スレッドで一度だけ初期化し同じスレッドで閉じます
	controller: OnceCell<edge::ICoreWebView2Controller>,
}

impl Drop for Browser {
	//------------------------------------------------------------------------------
	/** 所有するウィンドウと OLE が有効な間にブラウザーとの接続を閉じます */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// 初期化前に閉じた場合は作成完了通知が未使用のコントローラーを回収する
		if let Some(c) = self.controller.take() {
			// SAFETY: 作成元の STA 上で所有するコントローラーだけを閉じる
			unsafe {
				// 最後の所有参照もここで破棄し、既に閉じる画面へ再試行を求めない
				let _ = c.Close();
			}
		}
	}
}

//------------------------------------------------------------------------------
/** 絶対パスのみを file URL に変換します。ファイル名の記号や非 ASCII は UTF-8 で符号化します */
//------------------------------------------------------------------------------
fn url(path: &Path) -> Option<String> {
	// プロセスの作業フォルダで対象が変わる相対指定は受け付けない
	if !path.is_absolute() {
		return None;
	}
	let raw = path.to_str()?;
	// 拡張 UNC の共有名を URL のホスト・共有部分に戻す
	let name = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
		format!("//{rest}")
	} else {
		raw.strip_prefix(r"\\?\").unwrap_or(raw).to_string()
	}
	.replace('\\', "/");
	// デバイス名前空間をファイル共有として解釈させない
	if name.starts_with("//./") {
		return None;
	}
	// 共有はホスト名から、ローカルはドライブ名からパスを組み立てる
	let mut out = String::from(if name.starts_with("//") {
		"file:"
	} else {
		"file:///"
	});
	// 日本語も含め、UTF-8 の各バイトを URL の表現に変換する
	for b in name.bytes() {
		// 区切り記号と非予約文字だけをそのまま残す
		if b.is_ascii_alphanumeric() || b"/:-._~".contains(&b) {
			out.push(b as char);
		} else {
			write!(out, "%{b:02X}").ok()?;
		}
	}
	Some(out)
}

impl Dialog {
	//------------------------------------------------------------------------------
	/** UI スレッドで `word` の操作を実行します。保存先の選択を取り消した場合は編集も履歴も変更しません */
	//------------------------------------------------------------------------------
	fn command(&mut self, word: usize) -> io::Result<()> {
		let pdf = &self.browser;
		// 保存ダイアログでメッセージを処理する間、編集中の原稿を借りない
		if word == panel::SAVE {
			// 読込前や重複した要求では保存先を尋ねず、実行中の処理を続ける
			if pdf.editing.get()
				&& self.panel.can_save()
				&& let Some(target) = pdf.choose()?
			{
				self.panel.save(pdf, target)?;
			}
			return Ok(());
		}
		self.panel.command(pdf, word)?;
		// 閲覧部と編集部のどちらを配置するかは切り替え完了後に判定する
		if word == panel::EDIT {
			self.toolbar();
			self.arrange()?;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで閲覧用のツールバーを共通配色に合わせます。用紙の色や編集状態は保持します */
	//------------------------------------------------------------------------------
	pub(super) fn palette(&self) {
		self.browser.palette();
		self.toolbar();
	}

	//------------------------------------------------------------------------------
	/** 表示テーマと閲覧・編集の状態に合わせ、操作名と図柄を同期します */
	//------------------------------------------------------------------------------
	fn toolbar(&self) {
		let b = &self.browser;
		let editing = b.editing.get();
		if let Ok(icons) = super::tools::pdf_icons([self.panel.toggle, b.split, b.copy], editing) {
			self.icons.replace(icons);
		}
		if !self.tips.is_null() {
			super::tools::update_hints(
				self.tips,
				b.frame.handle,
				&[(
					self.panel.toggle,
					if editing {
						b.labels.pdf_done
					} else {
						b.labels.pdf_edit
					},
				)],
			);
		}
	}

	//------------------------------------------------------------------------------
	/** 親の寸法で操作欄を配置します。途中失敗時は完了した配置を残し、次のサイズ通知で再試行します */
	//------------------------------------------------------------------------------
	fn arrange(&mut self) -> io::Result<()> {
		let pdf = &self.browser;
		let area = pdf.viewport()?;
		let px = pdf.frame.px.max(12);
		if pdf.editing.get() {
			self.panel.layout(area.right, area.bottom, px)?;
		}
		pdf.place_actions(area.right)?;
		// 初期化中なら WebView2 の生成通知側が最新の寸法を取り直す
		if let Some(controller) = pdf.controller.get() {
			pdf.position(controller, area).map_err(io::Error::other)?;
		}
		Ok(())
	}
}

impl Browser {
	//------------------------------------------------------------------------------
	/** UI スレッドで標準印刷ボタンから開いたプレビューも検出し、開閉時だけ独自ボタンを切り替えます */
	//------------------------------------------------------------------------------
	fn sync_preview(&self) {
		//------------------------------------------------------------------------------
		/** 表示中の描画面を data の件数に加え、閲覧面と印刷面が揃ったら列挙を終えます */
		//------------------------------------------------------------------------------
		unsafe extern "system" fn count_renderers(child: sys::HWND, data: isize) -> i32 {
			let mut name = [0u16; 64];
			// SAFETY: 同期列挙中の子のクラス名を配列長以内で取得し、呼出元の件数だけを更新する
			unsafe {
				let n = wm::GetClassNameW(child, name.as_mut_ptr(), name.len() as i32);
				if name[..n as usize]
					.iter()
					.copied()
					.eq("Chrome_RenderWidgetHostHWND".encode_utf16())
					&& wm::GetWindowLongW(child, wm::GWL_STYLE) as u32 & wm::WS_VISIBLE != 0
				{
					let count = &mut *(data as *mut u32);
					*count += 1;
					return i32::from(*count < 2);
				}
			}
			1
		}

		// WebView2 の標準印刷 UI は元の閲覧面を残し、別の描画面を重ねる
		let mut count = 0u32;
		// SAFETY: 列挙は同期的で、件数と親子ウィンドウは UI スレッドの処理中有効
		unsafe {
			if self.editing.get()
				|| self.controller.get().is_none()
				|| wm::IsIconic(self.frame.handle) != 0
			{
				return;
			}
			wm::EnumChildWindows(
				self.frame.handle,
				Some(count_renderers),
				(&raw mut count) as isize,
			);
			let preview = count >= 2;
			if self.preview.replace(preview) != preview {
				let mode = if preview { wm::SW_HIDE } else { wm::SW_SHOWNA };
				for button in [self.toggle, self.split, self.copy] {
					wm::ShowWindow(button, mode);
				}
			}
		}
	}

	//------------------------------------------------------------------------------
	/** WebView2 の検索ボタンの左に配置します。狭いときは中央の操作を避けて左側を使います */
	//------------------------------------------------------------------------------
	fn place_actions(&self, width: i32) -> io::Result<()> {
		// SAFETY: フレームの生存中に WebView2 と同じウィンドウの DPI を読み取る
		let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(self.frame.handle) }
			.clamp(96, 768) as i32;
		let scale = |n: i32| (n * dpi + 48) / 96;
		let px = self.frame.px.max(12);
		let editing = self.editing.get();
		let (left, top, step, size) = if editing {
			((width - 6 * px).max(0), px / 2, 3 * px, 2 * px)
		} else {
			// 右端の検索・印刷等に 248、中央のページ操作に左右各 144 の論理画素を残す
			let right_slot = width - scale(350);
			let left = if right_slot >= width / 2 + scale(144) {
				right_slot
			} else {
				scale(48)
			};
			(left, scale(6), scale(34), scale(28))
		};
		place(self.status, px, 0, (width - 8 * px).max(1), 3 * px)?;
		for (i, h) in [self.toggle, self.split, self.copy].into_iter().enumerate() {
			// SAFETY: 親内の前後関係だけを更新し、WebView2 のキーボードフォーカスは奪わない
			check(unsafe {
				wm::SetWindowPos(
					h,
					wm::HWND_TOP,
					left + step * i as i32,
					top,
					size,
					size,
					wm::SWP_NOACTIVATE,
				)
			})?;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 閲覧時の通知はタイトルに添え、編集時は既存の編集欄に表示します */
	//------------------------------------------------------------------------------
	fn notice(&self, message: &str) {
		let title = if self.editing.get() {
			self.title.clone()
		} else {
			format!("{message} — {}", self.title)
		};
		// SAFETY: 同じスレッドの親と状態欄に同期呼び出し中だけ文字列を貸す
		unsafe {
			wm::SetWindowTextW(self.frame.handle, wide(&title).as_ptr());
			wm::SetWindowTextW(self.status, wide(message).as_ptr());
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで原本に `-edited` を付けた別名を提案します。取消では `None`、選択に失敗するとエラーを返し、ファイルを作成しません */
	//------------------------------------------------------------------------------
	fn choose(&self) -> io::Result<Option<PathBuf>> {
		let mut stem = self.path.file_stem().unwrap_or_default().to_owned();
		stem.push("-edited.pdf");
		let name = self.path.with_file_name(stem);
		super::markdown::pdf::choose(self.frame.handle, &name, self.labels.pdf_save)
	}

	//------------------------------------------------------------------------------
	/** 親の UI スレッドで操作失敗を状態欄に通知します。既に反映された編集操作は取り消しません */
	//------------------------------------------------------------------------------
	fn edit_error(&self) {
		self.notice(self.labels.pdf_write_error);
	}

	//------------------------------------------------------------------------------
	/** UI スレッドの通知で読み込みの成否 `ok` を記録します。編集中は閲覧に戻るまで表示を保留します */
	//------------------------------------------------------------------------------
	fn tell(&self, ok: bool) {
		self.loaded.set(Some(ok));
		self.refresh();
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで原本の読込状況を反映し、編集時は分割を無効にして編集用の状態欄を保ちます */
	//------------------------------------------------------------------------------
	fn refresh(&self) {
		let editing = self.editing.get();
		// SAFETY: 親と同じスレッドのボタンへ有効状態だけを渡し、編集状態を参照しない
		unsafe {
			wm::ShowWindow(
				self.copy,
				if editing || self.preview.get() {
					wm::SW_HIDE
				} else {
					wm::SW_SHOWNA
				},
			);
			kb::EnableWindow(
				self.copy,
				i32::from(!editing && self.loaded.get() == Some(true)),
			);
			kb::EnableWindow(
				self.split,
				i32::from(!editing && self.loaded.get() == Some(true)),
			);
		}
		// SAFETY: 閲覧時は WebView2 に全領域を渡し、独自の操作行を作らない
		unsafe {
			wm::ShowWindow(
				self.status,
				if editing { wm::SW_SHOWNA } else { wm::SW_HIDE },
			);
			wm::SetWindowTextW(self.frame.handle, wide(&self.title).as_ptr());
		}
		if let Ok(area) = self.viewport() {
			let _ = self.place_actions(area.right);
		}
		// 編集中の表示は保存やプレビューの進捗に使う
		if editing {
			return;
		}
		// 編集から戻った時点で届いている最終結果を表示する
		let text = match self.loaded.get() {
			Some(true) => wide(&self.path.to_string_lossy()),
			Some(false) => wide(self.labels.pdf_failed),
			None => wide(self.labels.loading),
		};
		// SAFETY: 同一 UI スレッドの子に同期呼び出し中だけ文字列を渡す
		unsafe {
			wm::SetWindowTextW(self.status, text.as_ptr());
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで PDF にフォーカスを戻し、標準の選択コピーを依頼します。未選択時は既存の内容を保持します */
	//------------------------------------------------------------------------------
	fn copy_selection(self: &Rc<Self>) {
		if self.editing.get() || self.preview.get() || self.loaded.get() != Some(true) {
			return;
		}
		let Some(controller) = self.controller.get() else {
			return;
		};
		let weak = Rc::downgrade(self);
		let done =
			web::CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, _| {
				if result.is_err()
					&& let Some(owner) = weak.upgrade()
				{
					owner.notice(COPY_FAILED);
				}
				Ok(())
			}));
		// SAFETY: 所有 STA で生存中の閲覧面に固定コマンドのみを送り、完了通知には弱参照だけを残す
		let result = unsafe {
			controller.MoveFocus(edge::COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
				.and_then(|()| controller.CoreWebView2())
				.and_then(|view| view.CallDevToolsProtocolMethod(
					&HSTRING::from("Input.dispatchKeyEvent"),
					&HSTRING::from(r#"{"type":"rawKeyDown","commands":["Copy"],"key":"c","code":"KeyC","windowsVirtualKeyCode":67,"modifiers":2}"#),
					&done))
		};
		if result.is_err() {
			self.notice(COPY_FAILED);
		}
	}

	//------------------------------------------------------------------------------
	/** WebView2 の印刷画面を開きます。確定までは送信せず、失敗時も閲覧を継続します */
	//------------------------------------------------------------------------------
	fn print(&self) {
		// SAFETY: 作成した STA 内で有効なコントローラーだけを使い、エラー表示は同期中にコピーされる
		unsafe {
			// 読込完了前や編集中の印刷を避け、受付失敗時だけ状態欄で案内する
			if !self.editing.get()
				&& self.loaded.get() == Some(true)
				&& let Some(controller) = self.controller.get()
				&& controller
					.CoreWebView2()
					.and_then(|view| view.cast::<edge::ICoreWebView2_16>())
					.and_then(|view| view.ShowPrintUI(edge::COREWEBVIEW2_PRINT_DIALOG_KIND_BROWSER))
					.is_err()
			{
				self.notice(self.labels.viewer_print_failed);
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 共通配色に合わせて PDF ツールバーの色を更新します。文書の用紙色は保持します */
	//------------------------------------------------------------------------------
	fn palette(&self) {
		// 作成前の変更は初期化時の配色取得に任せる
		if let Some(controller) = self.controller.get() {
			// アプリの選択を WebView2 のツールバーにも反映する
			let color = if theme::dark() {
				edge::COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK
			} else {
				edge::COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT
			};
			// SAFETY: 同一 STA 上で取得したプロファイルだけを使う。未対応環境は標準色を維持する
			unsafe {
				let _ = controller
					.CoreWebView2()
					.and_then(|v| v.cast::<edge::ICoreWebView2_13>())
					.and_then(|v| v.Profile())
					.and_then(|p| p.SetPreferredColorScheme(color));
			}
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで標準のタイトルバーを除く本文の矩形を画素単位で返します。照会失敗時は配置を変えません */
	//------------------------------------------------------------------------------
	fn viewport(&self) -> io::Result<RECT> {
		let mut area = sys::RECT::default();
		// SAFETY: 同一スレッドで有効な親の寸法を書き込み可能な領域に取得する
		check(unsafe { wm::GetClientRect(self.frame.handle, &mut area) })?;
		Ok(RECT {
			left: 0,
			top: 0,
			right: area.right.max(1),
			bottom: area.bottom.max(1),
		})
	}

	//------------------------------------------------------------------------------
	/** 同じ STA の `controller` に表示状態と本文の画素範囲 `area` を順に適用し、失敗した段階で終了します */
	//------------------------------------------------------------------------------
	fn position(&self, controller: &edge::ICoreWebView2Controller, area: RECT) -> ComResult<()> {
		// SAFETY: 親と同じ STA に所属する閲覧部へ、編集状態の値と親のクライアント座標だけを渡す
		unsafe {
			controller.SetIsVisible(!self.editing.get())?;
			controller.SetBounds(area)
		}
	}

	//------------------------------------------------------------------------------
	/** 専用プロファイルを指定し、非同期で表示部を作成します。閉じた画面の通知は無視します */
	//------------------------------------------------------------------------------
	fn start(self: &Rc<Self>, lang: &str) -> ComResult<()> {
		let path = std::env::var_os("LOCALAPPDATA")
			.map(PathBuf::from)
			.filter(|p| p.is_absolute())
			.ok_or(windows::Win32::Foundation::E_FAIL)?
			.join("HayateFiler")
			.join("PdfWebView");
		let weak = Rc::downgrade(self);
		let ready = web::CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
			move |status, env| {
				// 作成待ちの間に親を閉じた場合は閲覧部を作らない
				if let Some(owner) = weak.upgrade() {
					let result = status
						.and_then(|_| env.ok_or(windows::Win32::Foundation::E_FAIL.into()))
						.and_then(|env| owner.create_controller(&env));
					// 後続の作成通知を待てない失敗もここで案内する
					if result.is_err() {
						owner.tell(false);
					}
				}
				Ok(())
			},
		));
		let options: edge::ICoreWebView2EnvironmentOptions =
			web::CoreWebView2EnvironmentOptions::default().into();
		// SAFETY: OLE 初期化済みの UI スレッドで環境に設定とコールバックの参照を渡す
		unsafe {
			options.SetLanguage(&HSTRING::from(lang))?;
			edge::CreateCoreWebView2EnvironmentWithOptions(
				PCWSTR::null(),
				&HSTRING::from(path.as_os_str()),
				&options,
				&ready,
			)
		}
	}

	//------------------------------------------------------------------------------
	/** 有効な環境 env に子の作成を依頼し、完了前に閉じられた場合は生成物だけを解放します */
	//------------------------------------------------------------------------------
	fn create_controller(self: &Rc<Self>, env: &edge::ICoreWebView2Environment) -> ComResult<()> {
		let weak = Rc::downgrade(self);
		let ready = web::CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
			move |status, c| {
				// この閲覧部がまだ親を所有していれば作成結果を受け取る
				if let Some(owner) = weak.upgrade() {
					// コントローラーの取得と通知登録のどちらの失敗も読込失敗として扱う
					if status.is_err() || c.is_none_or(|c| owner.attach(c).is_err()) {
						owner.tell(false);
					}
				// 親の終了後に届いたコントローラーを未使用のまま残さない
				} else if let Some(c) = c {
					// SAFETY: 作成通知の STA で未使用のコントローラーを一度だけ閉じる
					unsafe {
						let _ = c.Close();
					}
				}
				Ok(())
			},
		));
		// SAFETY: 親はこの呼び出し中有効で、通知先の寿命は弱参照で照合する
		unsafe { env.CreateCoreWebView2Controller(HWND(self.frame.handle), &ready) }
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで表示範囲と入力制限を設定し、選択した一件だけを開きます。失敗時も親が子を回収します */
	//------------------------------------------------------------------------------
	fn attach(self: &Rc<Self>, controller: edge::ICoreWebView2Controller) -> ComResult<()> {
		let fail = windows::Win32::Foundation::E_FAIL;
		let uri = url(&self.path).ok_or(fail)?;
		self.controller.set(controller.clone()).map_err(|_| fail)?;
		// 生成通知が編集操作へ再入しても、編集中の子は配置し直さない
		self.position(&controller, self.viewport().map_err(|_| fail)?)?;
		self.palette();
		let weak = Rc::downgrade(self);
		let done = web::NavigationCompletedEventHandler::create(Box::new(move |_, args| {
			// 別の文書を開いてから届いた古い読込結果を捨てる
			if let Some(owner) = weak.upgrade() {
				let mut ok = windows_core::BOOL::default();
				// 成否を受け取れない場合は印刷を有効にしない
				if let Some(a) = args {
					// SAFETY: 通知引数を同期中だけ参照し、成功フラグの出力領域を貸す
					unsafe {
						a.IsSuccess(&mut ok)?;
					}
				}
				owner.tell(ok.as_bool());
			}
			Ok(())
		}));
		let weak = Rc::downgrade(self);
		let key = web::AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
			// 親が存続し、キー情報を取得できる通知だけを処理する
			if let (Some(owner), Some(a)) = (weak.upgrade(), args) {
				let mut vk = 0;
				let mut kind = edge::COREWEBVIEW2_KEY_EVENT_KIND::default();
				// SAFETY: 通知中だけキー情報を読み取り、破棄は外側の入力ループに依頼する
				unsafe {
					a.VirtualKey(&mut vk)?;
					a.KeyEventKind(&mut kind)?;
					// Esc の押下だけで閉じる処理を予約し、キーを離したときに重複させない
					if vk == u32::from(kb::VK_ESCAPE)
						&& kind == edge::COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
					{
						a.SetHandled(true)?;
						wm::PostMessageW(owner.frame.handle, wm::WM_CLOSE, 0, 0);
					}
				}
			}
			Ok(())
		}));
		let first = Cell::new(true);
		let navigation = web::NavigationStartingEventHandler::create(Box::new(move |_, args| {
			// 初回の原本表示に続く別ページへの移動を止める
			if let Some(a) = args
				&& !first.replace(false)
			{
				// SAFETY: 最初の文書以外のリンクへの移動を同期中に取り消す
				unsafe {
					a.SetCancel(true)?;
				}
			}
			Ok(())
		}));
		let popup = web::NewWindowRequestedEventHandler::create(Box::new(|_, args| {
			// 原文から別のウィンドウを開かせない
			if let Some(a) = args {
				// SAFETY: 有効な要求オブジェクトを同じ STA の通知中だけ処理する
				unsafe {
					a.SetHandled(true)?;
				}
			}
			Ok(())
		}));
		let mut token = 0;
		// SAFETY: 全参照は作成元 STA で使用し、イベントは Close でまとめて解除される。選択とコピーは標準機能を利用する
		unsafe {
			let view = controller.CoreWebView2()?;
			let settings = view.Settings()?;
			settings.SetIsScriptEnabled(false)?;
			settings.SetAreHostObjectsAllowed(false)?;
			settings.SetIsWebMessageEnabled(false)?;
			settings.SetAreDevToolsEnabled(false)?;
			settings.SetIsStatusBarEnabled(false)?;
			settings.SetIsBuiltInErrorPageEnabled(false)?;
			controller
				.cast::<edge::ICoreWebView2Controller4>()?
				.SetAllowExternalDrop(false)?;
			controller.add_AcceleratorKeyPressed(&key, &mut token)?;
			view.add_NavigationStarting(&navigation, &mut token)?;
			view.add_NewWindowRequested(&popup, &mut token)?;
			view.add_NavigationCompleted(&done, &mut token)?;
			view.Navigate(&HSTRING::from(uri))?;
		}
		Ok(())
	}
}

//------------------------------------------------------------------------------
/**
 * `parent` の UI スレッドで `path` と翻訳 `t` を保持する非表示の PDF 画面を作ります。
 * 初期の幅・高さは画素単位です。文書の読み込みは開始せず、生成失敗時は作成済みの子も破棄します
 */
//------------------------------------------------------------------------------
fn create(
	parent: &Frame,
	path: PathBuf,
	t: &'static Labels,
	(width, height): (i32, i32),
) -> io::Result<Dialog> {
	let title = format!(
		"{} — {} — {}",
		t.pdf_title,
		path.file_name().unwrap_or_default().to_string_lossy(),
		crate::TITLE
	);
	let frame = frame::popup(parent, "HayateFiler.Pdf", &title, width, height)?;
	let owner = frame.handle;
	let status = frame::child(
		&frame,
		w!("STATIC"),
		t.loading,
		SS_CENTERIMAGE | SS_NOPREFIX | SS_PATHELLIPSIS,
		STATUS,
	)?;
	let copy = frame::child(
		&frame,
		w!("BUTTON"),
		t.capture_copy,
		wm::WS_TABSTOP | wm::WS_DISABLED | wm::BS_ICON as u32,
		COPY,
	)?;
	let split = frame::child(
		&frame,
		w!("BUTTON"),
		"安全分割…",
		wm::WS_TABSTOP | wm::WS_DISABLED | wm::BS_ICON as u32,
		SPLIT,
	)?;
	// SAFETY: 標準のタイトルバーとシステムメニューを残してサイズ変更を許可する
	unsafe {
		wm::ShowWindow(status, wm::SW_HIDE);
		let style = wm::GetWindowLongW(owner, wm::GWL_STYLE) as u32
			| wm::WS_THICKFRAME
			| wm::WS_MAXIMIZEBOX
			| wm::WS_CLIPCHILDREN;
		check(wm::SetWindowLongW(owner, wm::GWL_STYLE, style as i32))?;
		check(wm::SetWindowPos(
			owner,
			std::ptr::null_mut(),
			0,
			0,
			0,
			0,
			wm::SWP_NOSIZE | wm::SWP_NOMOVE | wm::SWP_NOZORDER | wm::SWP_FRAMECHANGED,
		))?;
	}
	let panel = Box::new(panel::Panel::create(&frame, t)?);
	let browser = Rc::new(Browser {
		frame,
		editing: Cell::new(false),
		preview: Cell::new(false),
		status,
		split,
		copy,
		title,
		toggle: panel.toggle,
		loaded: Cell::new(None),
		labels: t,
		path,
		controller: OnceCell::new(),
	});
	let icons =
		std::cell::RefCell::new(super::tools::pdf_icons([panel.toggle, split, copy], false)?);
	let tips = super::tools::hints(
		owner,
		&[
			(panel.toggle, t.pdf_edit),
			(split, "安全分割…"),
			(copy, t.capture_copy),
		],
	);
	let mut dialog = Dialog {
		browser,
		panel,
		icons,
		tips,
	};
	dialog.arrange()?;
	Ok(dialog)
}

//------------------------------------------------------------------------------
/** `ui` で選んだ絶対パス `path` を別画面に開きます。生成や読込開始の失敗時は以前の閲覧画面を保持します */
//------------------------------------------------------------------------------
pub(super) fn open(ui: &mut Screen, path: PathBuf) -> io::Result<()> {
	// 保存中の文書や破棄を取り消した文書を差し替えない
	if !can_close(ui) {
		return Ok(());
	}
	let dialog = create(
		&ui.frame,
		path,
		ui.layout.language.labels(),
		viewer::dialog_size(ui),
	)?;
	let owner = dialog.browser.frame.handle;
	dialog
		.browser
		.start(ui.layout.language.code())
		.map_err(io::Error::other)?;
	ui.pdf = Some(dialog);
	// SAFETY: 親の所有権が主画面に移った後で表示する
	unsafe {
		wm::ShowWindow(owner, crate::win32::viewer_size::Kind::Pdf.prepare(owner));
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 新しい文書を開く前や終了時、未保存の変更を確認し、保存中の画面を保護します */
//------------------------------------------------------------------------------
pub(super) fn can_close(ui: &Screen) -> bool {
	// PDF 画面のない主画面は破棄確認の対象外とする
	let Some(pdf) = &ui.pdf else { return true };
	// 未回収の保存結果を残したまま終了しない
	if pdf.panel.saving() {
		return false;
	}
	!pdf.panel.dirty()
		|| super::workset_dialog::question_for(
			ui,
			pdf.browser.frame.handle,
			pdf.browser.labels.pdf_edit,
			pdf.browser.labels.hex_discard,
		)
		.unwrap_or(false)
}

//------------------------------------------------------------------------------
/** 編集作業の終了を監視し、保存先が表示中なら一覧を更新します */
//------------------------------------------------------------------------------
pub(super) fn poll(ui: &mut Screen) {
	// 編集部は UI ループが所有し、閲覧部の非同期通知には貸し出さない
	let Some(pdf) = &mut ui.pdf else { return };
	let result = pdf.panel.poll(&pdf.browser);
	// 新しい PDF の保存先が返された場合だけ一覧に反映し、編集部の更新失敗は状態欄で知らせる
	match result {
		Ok(Some(path)) => {
			let _ = super::reconcile(ui, path.parent(), None);
		}
		Err(_) => {
			// SAFETY: 有効な子へ同期呼び出し中だけメッセージ文字列を渡します
			unsafe {
				wm::SetWindowTextW(
					pdf.browser.status,
					wide(pdf.browser.labels.pdf_read_error).as_ptr(),
				);
			}
		}
		_ => (),
	}
}

//------------------------------------------------------------------------------
/** 同じ UI スレッドで取得した配送先 `target` が `owner` 自身またはその子のとき真を返します */
//------------------------------------------------------------------------------
fn owns_input(owner: sys::HWND, target: sys::HWND) -> bool {
	// SAFETY: 親と入力通知の宛先を同期照会し、ハンドルを保持しない
	owner == target || unsafe { wm::IsChild(owner, target) } != 0
}

//------------------------------------------------------------------------------
/** UI スレッドで取り出した入力メッセージに対応する Ctrl キーが押されていれば真を返します */
//------------------------------------------------------------------------------
fn control_pressed() -> bool {
	// SAFETY: 入力を取り出したスレッドで仮想キーの押下状態だけを参照する
	unsafe { kb::GetKeyState(i32::from(kb::VK_CONTROL)) < 0 }
}

//------------------------------------------------------------------------------
/** 親と同じ UI スレッドで `msg` を一度だけ配送します。同期通知が戻るまで編集状態を借りません */
//------------------------------------------------------------------------------
fn dispatch(msg: &wm::MSG) {
	// SAFETY: 入力ループで取り出した未配送のメッセージを取得元のスレッドで処理する
	unsafe {
		wm::TranslateMessage(msg);
		wm::DispatchMessageW(msg);
	}
}

//------------------------------------------------------------------------------
/** UI ループで `ui` の PDF 画面が `msg` を消費した場合に真を返します。保存や編集の失敗時は画面を維持します */
//------------------------------------------------------------------------------
pub(super) fn input(ui: &mut Screen, msg: &wm::MSG) -> bool {
	// 閲覧画面がなければ他の画面へ配送する
	let Some(pdf) = &mut ui.pdf else { return false };
	let owner = pdf.browser.frame.handle;
	// 主画面の定期処理を止めず、閲覧中だけ印刷画面の開閉を追跡する
	if msg.message == wm::WM_TIMER && msg.hwnd == ui.frame.handle {
		pdf.browser.sync_preview();
		return false;
	}
	// この親のサイズ変更だけを処理する
	if msg.hwnd == owner && msg.message == frame::RESIZE {
		// 次のサイズ通知で再配置できるためドラッグ中にエラー画面を出さない
		let _ = pdf.arrange();
		return true;
	}
	// 別ウィンドウの同じ操作番号に応答しない
	if msg.hwnd == owner && msg.message == frame::COMMAND {
		// 閉じる操作の確認と印刷は編集用ボタンの処理から分離する
		match msg.wParam {
			CLOSE => {
				// 保存中や破棄の取消時は元のウィンドウに戻る
				if can_close(ui) {
					ui.pdf = None;
				}
			}
			word if panel::handles(word) => {
				// 操作失敗後も入力欄と原稿を保持して再試行を可能にする
				if pdf.command(word).is_err() {
					pdf.browser.edit_error();
				}
			}
			SPLIT if !pdf.browser.editing.get() && pdf.browser.loaded.get() == Some(true) => {
				let browser = pdf.browser.clone();
				let message = match split_dialog::show(ui, owner, browser.path.clone()) {
					Ok(0) => return true,
					Ok(n) => format!("安全分割　{n} 件を元のフォルダに保存しました。"),
					Err(e) => format!("安全分割を停止しました。{e}"),
				};
				browser.notice(&message);
				let _ = super::reconcile(ui, browser.path.parent(), None);
			}
			COPY => pdf.browser.copy_selection(),
			PRINT => pdf.browser.print(),
			_ => return false,
		}
		return true;
	}
	// 印刷画面の Esc や Ctrl+P を閲覧画面の終了や再印刷に使わない
	if pdf.browser.preview.get() {
		return false;
	}
	// IME の変換確定・取消は PDF の確定・終了に使わず、入力欄へ一度だけ配送する
	if pdf.browser.editing.get() && pdf.panel.ime_key(msg) {
		dispatch(msg);
		return true;
	}
	// 直接編集で処理しなかった入力だけを閲覧側に送る
	match pdf.panel.input_message(&pdf.browser, msg) {
		Ok(true) => return true,
		Err(_) => {
			pdf.browser.edit_error();
			return true;
		}
		Ok(false) => (),
	}
	// 他のツールや主画面へのキー操作を奪わない
	if matches!(msg.message, wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN) && owns_input(owner, msg.hwnd) {
		// 直接編集で使わなかった Esc だけを閉じる操作とする
		if msg.wParam == usize::from(kb::VK_ESCAPE) {
			// ボタンと同じ破棄確認を経てから画面を手放す
			if can_close(ui) {
				ui.pdf = None;
			}
		// 独自ボタンや親枠にフォーカスがあるときも、選択のある閲覧面へコピーを渡す
		} else if !pdf.browser.editing.get()
			&& msg.message == wm::WM_KEYDOWN
			&& msg.wParam == usize::from(b'C')
			&& control_pressed()
			&& [
				owner,
				pdf.browser.toggle,
				pdf.browser.split,
				pdf.browser.copy,
			]
			.contains(&msg.hwnd)
		{
			pdf.browser.copy_selection();
		// P 単独は入力欄へ残し、Ctrl と組み合わせたときだけ印刷する
		} else if msg.wParam == usize::from(b'P') && control_pressed() {
			pdf.browser.print();
		} else {
			dispatch(msg);
		}
		return true;
	}
	false
}

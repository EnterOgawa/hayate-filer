//------------------------------------------------------------------------------
/*!
 * - ファイル: html_editor.rs
 * - 概要: サイトを起点とする WebView2 の HTML 編集画面を管理します。
 * - バージョン: 01.03.00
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

mod resources;
mod site;

use super::{
	Screen,
	frame::{self, Frame, check},
	theme, viewer, wide,
};
use crate::language::Labels;
use std::{
	cell::{Cell, OnceCell},
	fmt::Write,
	io,
	path::{Path, PathBuf},
	rc::Rc,
	sync::mpsc::{self, Receiver, Sender},
	thread,
};
use webview2_com::{self as web, Microsoft::Web::WebView2::Win32 as edge};
use windows::Win32::Foundation::{HWND, RECT};
use windows_core::{HSTRING, Interface, PCWSTR, Result as ComResult};
use windows_sys::{
	Win32::{Foundation as sys, UI::WindowsAndMessaging as wm},
	core::w,
};

/// 信頼する画面と編集対象を分け、UIスレッドだけがブラウザーを所有します。
pub(super) struct Dialog {
	/// 表示先の親ウィンドウ。
	frame: Frame,
	/// 初期化状況の表示先。
	status: sys::HWND,
	/// 表示言語。
	labels: &'static Labels,
	/// サイトの起点。
	index: PathBuf,
	/// 許可されたリソースのルート。
	root: OnceCell<PathBuf>,
	/// 仮想サイトの隔離されたローカル配信処理。
	resources: OnceCell<resources::Resources>,
	/// STAで生成した表示コントローラー。
	controller: OnceCell<edge::ICoreWebView2Controller>,
	/// 直列化した文書操作の送信先。
	tx: Sender<String>,
	/// ファイル操作と構造解析の結果。
	rx: Receiver<Reply>,
	/// 信頼する画面の起動完了。
	ready: Cell<bool>,
	/// 未保存のページの有無。
	dirty: Cell<bool>,
	/// 保存完了を確認するまで閉じない。
	saving: Cell<usize>,
	/// 非同期イベントから終了を予約する。
	close: Cell<bool>,
	/// 最後に反映した配色。
	dark: Cell<bool>,
}

/// ワーカーから所有権を移す応答です。
enum Reply {
	/// 初期化に失敗した場合は表示を開始しない。
	Root(io::Result<PathBuf>),
	/// 読み込んだ文書。
	Load(String, io::Result<String>),
	/// 上書き結果。
	Save(String, io::Result<()>),
	/// サイト配下のファイル。
	Files(io::Result<Vec<String>>),
}

//------------------------------------------------------------------------------
/** ワーカーでサイトを初期化し、最初のページを読み込んでから別スレッドで構造を調べます。
 * 画面の破棄で送受信が終了した場合には新しい作業を開始しません。
 */
//------------------------------------------------------------------------------
fn worker(index: PathBuf, rx: Receiver<String>, tx: Sender<Reply>) {
	let mut site = match site::Site::new(&index) {
		Ok(s) => s,
		Err(e) => {
			let _ = tx.send(Reply::Root(Err(e)));
			return;
		}
	};
	let root = site.root().to_owned();
	// 初期化中に画面が閉じた場合は構造の走査も開始しない。
	if tx.send(Reply::Root(Ok(root.clone()))).is_err() {
		return;
	}
	let mut scan = Some(root.clone());
	// 同じサイトの読込と保存を受付順に処理し、直前に読んだ内容と照合できるようにする。
	for request in rx {
		// 命令と引数の境界がない要求はファイル操作に渡さない。
		let Some((op, args)) = request.split_once('\n') else {
			continue;
		};
		// 更新時だけ初回と同じルートから構造を調べ直す。
		if op == "refresh" {
			scan = Some(root.clone());
		}
		// 読込と保存だけをここで処理し、構造の更新要求は別のワーカーに渡す。
		let result = match op {
			"open" => Some(Reply::Load(args.into(), site.load(args))),
			"refresh" => None,
			"save" => {
				// 先頭の一箇所でパスを分離し、本文中の改行をそのまま保存する。
				let Some((path, text)) = args.split_once('\n') else {
					continue;
				};
				Some(Reply::Save(path.into(), site.save(path, text)))
			}
			_ => continue,
		};
		// 処理結果の受け取り手がなくなったら次のファイル操作へ進まない。
		if let Some(result) = result
			&& tx.send(result).is_err()
		{
			return;
		}
		// 初回または更新要求のときだけ、ページの応答を優先してから構造を走査する。
		if let Some(root) = scan.take() {
			let out = tx.clone();
			// 列挙ワーカーを起動できなくても文書操作は続け、一覧の失敗だけを伝える。
			if let Err(e) = thread::Builder::new()
				.name("html-tree".into())
				.spawn(move || {
					let _ = out.send(Reply::Files(site::scan(&root)));
				}) {
				let _ = tx.send(Reply::Files(Err(e)));
			}
		}
	}
}

//------------------------------------------------------------------------------
/** 文書をスクリプトとして評価せず、Web メッセージの JSON 文字列に変換します。 */
//------------------------------------------------------------------------------
fn quote(value: &str) -> String {
	let mut out = String::with_capacity(value.len() + 2);
	out.push('"');
	// 引用符や制御文字を JSON の構文と区別し、日本語などは原文のまま渡す。
	for c in value.chars() {
		match c {
			'"' | '\\' => {
				out.push('\\');
				out.push(c);
			}
			'\n' => out.push_str("\\n"),
			'\t' => out.push_str("\\t"),
			'\0'..='\x1f' => {
				let _ = write!(out, "\\u{:04x}", c as u32);
			}
			_ => out.push(c),
		}
	}
	out.push('"');
	out
}

impl Drop for Dialog {
	//------------------------------------------------------------------------------
	/** 所有するウィンドウを破棄する前に STA 上の接続を終了します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// 非同期作成が完了した場合だけ親の破棄に先立ってブラウザーを閉じる。
		if let Some(c) = self.controller.take() {
			// SAFETY: 作成元のSTAで一度だけ閉じる。
			unsafe {
				let _ = c.Close();
			}
		}
	}
}

impl Dialog {
	//------------------------------------------------------------------------------
	/** 起動できない場合は親画面にエラーを示し、他の画面を操作可能なまま保ちます。 */
	//------------------------------------------------------------------------------
	fn failed(&self) {
		// SAFETY: 親と状態欄はこのスレッドの所有で、文字列は呼び出し中有効。
		unsafe {
			wm::SetWindowTextW(self.status, wide(self.labels.html_failed).as_ptr());
			wm::ShowWindow(self.status, wm::SW_SHOW);
			// 表示済みのブラウザーがエラー案内を覆わないようにする。
			if let Some(c) = self.controller.get() {
				let _ = c.SetIsVisible(false);
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 画面に JSON を渡します。初期化前や通信失敗時はエラーを返します。 */
	//------------------------------------------------------------------------------
	fn post(&self, json: &str) -> ComResult<()> {
		let controller = self
			.controller
			.get()
			.ok_or(windows::Win32::Foundation::E_FAIL)?;
		// SAFETY: 初期化済みコントローラーに所有する JSON を同期呼び出し中渡す。
		unsafe {
			controller
				.CoreWebView2()?
				.PostWebMessageAsJson(&HSTRING::from(json))
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで有効な命令だけを処理し、保存はワーカーの完了まで追跡します。 */
	//------------------------------------------------------------------------------
	fn message(&self, msg: String) -> ComResult<()> {
		// 編集状態の通知は UI に反映し、形式を確認したファイル操作だけをワーカーに送る。
		match msg.as_str() {
			"ready" if !self.ready.replace(true) => {
				let index = self.index.file_name().unwrap_or_default().to_string_lossy();
				// 訳文はスクリプトに埋め込まず、初期化時に一度だけ JSON データで渡す。
				let labels = self
					.labels
					.web
					.iter()
					.map(|(key, value)| format!("{}:{}", quote(key), quote(value)))
					.collect::<Vec<_>>()
					.join(",");
				self.post(&format!(
					r#"{{"type":"init","language":{},"labels":{{{labels}}},"dark":{},"index":{}}}"#,
					quote(self.labels.code),
					self.dark.get(),
					quote(&index)
				))?;
				// SAFETY: 表示中の親が所有する状態欄だけを隠す。
				unsafe {
					wm::ShowWindow(self.status, wm::SW_HIDE);
				}
			}
			"close" if self.saving.get() == 0 => self.close.set(true),
			"dirty" => self.dirty.set(true),
			"clean" => self.dirty.set(false),
			_ if msg == "refresh\n"
				|| msg.starts_with("open\n")
				|| msg.starts_with("save\n") && msg.matches('\n').nth(1).is_some() =>
			{
				let save = msg.starts_with("save\n");
				self.tx
					.send(msg)
					.map_err(|_| windows::Win32::Foundation::E_FAIL)?;
				// 送信成功分だけを未完了として数え、保存結果を受け取る前の終了を防ぐ。
				if save {
					self.saving.set(self.saving.get() + 1);
				}
			}
			_ => {}
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 画面の寸法に合わせてブラウザーを配置します。失敗時も原文には触れません。 */
	//------------------------------------------------------------------------------
	fn resize(&self) -> ComResult<()> {
		let mut r = RECT::default();
		// SAFETY: STA 所有の親と子を同期操作する。
		unsafe {
			windows::Win32::UI::WindowsAndMessaging::GetClientRect(
				HWND(self.frame.handle),
				&mut r,
			)?;
			wm::MoveWindow(self.status, 12, 12, (r.right - 24).max(1), 50, 1);
			// 作成待ちの間は状態欄だけを配置し、初期化後にブラウザーも追従させる。
			if let Some(c) = self.controller.get() {
				c.SetBounds(r)?;
			}
		}
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** 専用プロファイルを指定し、非同期で表示部を作成します。閉じた画面の通知は無視します。 */
	//------------------------------------------------------------------------------
	fn start(self: &Rc<Self>, lang: &str) -> ComResult<()> {
		let path = std::env::var_os("LOCALAPPDATA")
			.map(PathBuf::from)
			.filter(|p| p.is_absolute())
			.ok_or(windows::Win32::Foundation::E_FAIL)?
			.join("HayateFiler")
			.join("HtmlWebView");
		let weak = Rc::downgrade(self);
		let ready = web::CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
			move |status, env| {
				// 環境の作成中に閉じた親には表示部の作成を依頼しない。
				if let Some(owner) = weak.upgrade() {
					let result = status
						.and_then(|_| env.ok_or(windows::Win32::Foundation::E_FAIL.into()))
						.and_then(|env| owner.create_controller(&env));
					// 環境取得や後続処理の開始に失敗したときは読込中の表示を解除する。
					if result.is_err() {
						owner.failed();
					}
				}
				Ok(())
			},
		));
		let options: edge::ICoreWebView2EnvironmentOptions =
			web::CoreWebView2EnvironmentOptions::default().into();
		// SAFETY: OLE 初期化済みの UI スレッドで環境に設定とコールバックの参照を渡す。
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
	/** 有効な環境 env に子の作成を依頼し、完了前に閉じられた場合は生成物だけを解放します。 */
	//------------------------------------------------------------------------------
	fn create_controller(self: &Rc<Self>, env: &edge::ICoreWebView2Environment) -> ComResult<()> {
		let weak = Rc::downgrade(self);
		let ready = web::CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
			move |status, c| {
				// 非同期で作られた表示部は依頼元の画面がまだある場合だけ使う。
				if let Some(owner) = weak.upgrade() {
					// 作成失敗や表示の設定失敗を一つの初期化エラーとして案内する。
					if status.is_err() || c.is_none_or(|c| owner.attach(c).is_err()) {
						owner.failed();
					}
				// 作成を待たずに親が閉じた場合も WebView2 の接続を残さない。
				} else if let Some(c) = c {
					// SAFETY: 作成通知の STA で未使用のコントローラーを一度だけ閉じる。
					unsafe {
						let _ = c.Close();
					}
				}
				Ok(())
			},
		));
		// SAFETY: 親はこの呼び出し中有効で、通知先の寿命は弱参照で照合する。
		unsafe { env.CreateCoreWebView2Controller(HWND(self.frame.handle), &ready) }
	}

	//------------------------------------------------------------------------------
	/** 信頼する操作画面を一度だけ開き、サイトをローカルの仮想ホストに限定します。 */
	//------------------------------------------------------------------------------
	fn attach(self: &Rc<Self>, controller: edge::ICoreWebView2Controller) -> ComResult<()> {
		let fail = windows::Win32::Foundation::E_FAIL;
		self.controller.set(controller.clone()).map_err(|_| fail)?;
		self.resize()?;
		let root = self.root.get().ok_or(fail)?;
		let weak = Rc::downgrade(self);
		let receive = web::WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
			// 破棄済みの編集画面や通知内容のないイベントでは文書操作を開始しない。
			if let (Some(owner), Some(a)) = (weak.upgrade(), args) {
				let mut value = windows_core::PWSTR::null();
				// SAFETY: 最上位の専用画面から受け取ったCOM文字列の所有権を一度だけ回収する。
				unsafe {
					a.TryGetWebMessageAsString(&mut value)?;
				}
				// ワーカーへの送信などに失敗した場合は編集画面でエラーを知らせる。
				if owner.message(web::take_pwstr(value)).is_err() {
					owner.failed();
				}
			}
			Ok(())
		}));
		let first = Cell::new(true);
		let navigation = web::NavigationStartingEventHandler::create(Box::new(move |_, args| {
			// 最初の操作画面だけを許可し、リンクなどで別の文書に遷移させない。
			if let Some(a) = args
				&& !first.replace(false)
			{
				// SAFETY: 最初の文書以外のリンクへの移動を同期中に取り消す。
				unsafe {
					a.SetCancel(true)?;
				}
			}
			Ok(())
		}));
		let popup = web::NewWindowRequestedEventHandler::create(Box::new(|_, args| {
			// 新しいウィンドウが開かないよう要求を処理済みにする。
			if let Some(a) = args {
				// SAFETY: WebView2 の通知引数は通知を受けたスレッドでコールバック中だけ使う。
				unsafe {
					a.SetHandled(true)?;
				}
			}
			Ok(())
		}));
		let mut token = 0;

		let html=include_str!("html_editor/shell.html")
			.replacen("<head>",r#"<head><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; img-src data: blob: https://site.hayate.invalid; style-src 'unsafe-inline' https://site.hayate.invalid; font-src data: https://site.hayate.invalid; connect-src https://site.hayate.invalid; media-src https://site.hayate.invalid; frame-src about: 'self'; object-src 'none'; form-action 'none'; base-uri https://site.hayate.invalid">"#,1)
			.replace("/*GRAPH*/",include_str!("html_editor/graph.js"))
			.replace("/*DESIGN*/",include_str!("html_editor/design.js"));
		// SAFETY: 同じSTAで一度だけ専用画面を登録する。外部遷移・ポップアップ・ホストオブジェクトを無効化し、終了時にコントローラーを閉じる。
		unsafe {
			let view = controller.CoreWebView2()?;
			let settings = view.Settings()?;
			settings.SetAreHostObjectsAllowed(false)?;
			settings.SetAreDevToolsEnabled(false)?;
			settings.SetIsStatusBarEnabled(false)?;
			settings.SetAreDefaultContextMenusEnabled(false)?;
			settings
				.cast::<edge::ICoreWebView2Settings3>()?
				.SetAreBrowserAcceleratorKeysEnabled(false)?;
			controller
				.cast::<edge::ICoreWebView2Controller4>()?
				.SetAllowExternalDrop(false)?;
			let env = view.cast::<edge::ICoreWebView2_2>()?.Environment()?;
			self.resources
				.set(
					resources::Resources::new(root.clone(), self.frame.handle as usize, env)
						.map_err(|_| fail)?,
				)
				.map_err(|_| fail)?;
			let weak = Rc::downgrade(self);
			let request =
				web::WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
					// 要求元の編集画面に結び付いた配信処理だけに仮想サイトの読込を任せる。
					if let (Some(d), Some(a)) = (weak.upgrade(), args)
						&& let Some(r) = d.resources.get()
					{
						r.request(a)?;
					}
					Ok(())
				}));
			view.AddWebResourceRequestedFilter(
				&HSTRING::from("https://site.hayate.invalid/*"),
				edge::COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
			)?;
			view.add_WebResourceRequested(&request, &mut token)?;
			view.add_NavigationStarting(&navigation, &mut token)?;
			view.add_NewWindowRequested(&popup, &mut token)?;
			view.add_WebMessageReceived(&receive, &mut token)?;
			controller.SetIsVisible(true)?;
			view.NavigateToString(&HSTRING::from(html))?;
		}
		Ok(())
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで `path` が `ui` の編集サイト内の HTML なら画面を手前に出し、真を返します。
 * 初期化済みならページを開くよう依頼します。初期化中や送信失敗時も別画面は開きません。
 */
//------------------------------------------------------------------------------
pub(super) fn route(ui: &Screen, path: &Path) -> bool {
	// 再利用できる画面がなければ通常のファイル起動処理に戻す。
	let Some(d) = &ui.html else { return false };
	// サイト外のファイルはこの編集画面へ送らない。
	let Some(p) = d.index.parent().and_then(|r| path.strip_prefix(r).ok()) else {
		return false;
	};
	// 画像やスタイルシートは HTML の編集ページとして開かない。
	if !path
		.extension()
		.is_some_and(|s| s.eq_ignore_ascii_case("html") || s.eq_ignore_ascii_case("htm"))
	{
		return false;
	}
	// 初期化通知を受け取った画面にだけサイト内の相対パスを渡す。
	if d.ready.get() {
		let _ = d.post(&format!(
			r#"{{"type":"open","path":{}}}"#,
			quote(&p.to_string_lossy().replace('\\', "/"))
		));
	}
	// SAFETY: 所有する画面を手前に出す。
	unsafe {
		// 最小化を解除してから既存の編集画面を手前に出す。
		if wm::IsIconic(d.frame.handle) != 0 {
			wm::ShowWindow(d.frame.handle, wm::SW_RESTORE);
		}
		wm::SetForegroundWindow(d.frame.handle);
	}
	true
}

//------------------------------------------------------------------------------
/**
 * UI スレッドでサイトの入口 `index` を非同期で開きます。保存中や破棄確認の取消では `ui` の旧画面を維持します。
 * 画面の準備やワーカー起動の失敗は旧画面を残して返し、切替後の初期化失敗は新しい画面で案内します。
 */
//------------------------------------------------------------------------------
pub(super) fn open(ui: &mut Screen, index: PathBuf) -> io::Result<()> {
	// 保存中や未保存ページの破棄を取り消したときは現在のサイトを維持する。
	if !can_close(ui) {
		return Ok(());
	}
	let labels = ui.layout.language.labels();
	let title = format!(
		"{} — {} — {}",
		labels.html_title,
		index.display(),
		crate::TITLE
	);
	let (width, height) = viewer::dialog_size_with_limit(ui, 1540, 940);
	let frame = frame::popup(&ui.frame, "HayateFiler.Html", &title, width, height)?;
	let owner = frame.handle;
	let status = frame::child(
		&frame,
		w!("STATIC"),
		labels.loading,
		windows_sys::Win32::System::SystemServices::SS_NOPREFIX,
		2501,
	)?;
	// SAFETY: 自スレッドの新規ウィンドウの枠と最大化操作を有効にする。
	unsafe {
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
	let (tx, input) = mpsc::channel();
	let (output, rx) = mpsc::channel();
	let path = index.clone();
	thread::Builder::new()
		.name("html-site".into())
		.spawn(move || worker(path, input, output))?;
	let d = Rc::new(Dialog {
		frame,
		status,
		labels,
		index,
		root: OnceCell::new(),
		resources: OnceCell::new(),
		controller: OnceCell::new(),
		tx,
		rx,
		ready: Cell::new(false),
		dirty: Cell::new(false),
		saving: Cell::new(0),
		close: Cell::new(false),
		dark: Cell::new(theme::dark()),
	});
	d.resize().map_err(io::Error::other)?;
	ui.html = Some(d);
	// SAFETY: 初期化済み親の表示のみ変更する。
	unsafe {
		wm::ShowWindow(owner, crate::win32::viewer_size::Kind::Html.prepare(owner));
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 主画面を閉じる際は保存中の終了を禁止し、未保存の変更を破棄する前に確認します。 */
//------------------------------------------------------------------------------
pub(super) fn can_close(ui: &Screen) -> bool {
	ui.html.as_ref().is_none_or(|d| {
		d.saving.get() == 0
			&& (!d.dirty.get()
				|| super::workset_dialog::question_for(
					ui,
					d.frame.handle,
					d.labels.html_title,
					d.labels.html_discard,
				)
				.unwrap_or(false))
	})
}

//------------------------------------------------------------------------------
/** UI スレッドで応答を順次処理し、サイト読み書きの失敗時は未保存ページを残します。 */
//------------------------------------------------------------------------------
pub(super) fn poll(ui: &mut Screen) {
	// サイトを閉じた後はワーカーの応答を受け取る画面がない。
	let Some(d) = &ui.html else { return };
	// 完了メッセージが届かない場合にもタイマーで配信待ちの要求を進める。
	if let Some(r) = d.resources.get() {
		r.poll();
	}
	// 通知内での画面破棄を避け、保存結果をすべて回収してから閉じる。
	if d.close.get() && d.saving.get() == 0 {
		ui.html = None;
		return;
	}
	// 起動後に変わった配色だけを通知し、編集中のページは再読込しない。
	if d.ready.get() && d.dark.replace(theme::dark()) != theme::dark() {
		let _ = d.post(&format!(r#"{{"type":"theme","dark":{}}}"#, theme::dark()));
	}
	// 大量の応答が届いても UI の入力を処理できるよう、一度の回収数を絞る。
	for reply in d.rx.try_iter().take(8) {
		let error = |path: &str, e: io::Error| {
			format!(
				r#"{{"type":"error","path":{},"message":{}}}"#,
				quote(path),
				quote(&format!("{} ({e})", d.labels.html_io))
			)
		};
		// サイトの初期化は親で完結し、ページや一覧の応答は編集画面へ渡す。
		let data = match reply {
			Reply::Root(result) => {
				// 配信範囲のルートが確定してから WebView2 の起動に進む。
				if let Ok(path) = result {
					let _ = d.root.set(path);
					// 非同期の生成を開始できなければ完了通知を待たずに案内する。
					if d.start(ui.layout.language.code()).is_err() {
						d.failed();
					}
				} else {
					d.failed();
				}
				continue;
			}
			Reply::Files(Ok(files)) => format!(
				r#"{{"type":"files","files":[{}]}}"#,
				files.iter().map(|s| quote(s)).collect::<Vec<_>>().join(",")
			),
			Reply::Files(Err(e)) => error("", e),
			Reply::Load(path, Ok(text)) => format!(
				r#"{{"type":"loaded","path":{},"text":{}}}"#,
				quote(&path),
				quote(&text)
			),
			Reply::Load(path, Err(e)) => error(&path, e),
			Reply::Save(path, result) => {
				d.saving.set(d.saving.get().saturating_sub(1));
				match result {
					Ok(()) => format!(r#"{{"type":"saved","path":{}}}"#, quote(&path)),
					Err(e) => error(&path, e),
				}
			}
		};
		// ワーカーの応答を編集側へ届けられなければ状態欄で通信失敗を知らせる。
		if d.post(&data).is_err() {
			d.failed();
		}
	}
}

//------------------------------------------------------------------------------
/** 編集画面のキー入力が主画面のファイル操作にならないよう、同じ STA で配送します。 */
//------------------------------------------------------------------------------
pub(super) fn input(ui: &mut Screen, msg: &wm::MSG) -> bool {
	// 編集画面がない間はキーを主画面側に渡す。
	let Some(d) = &ui.html else { return false };
	let owner = d.frame.handle;
	// 子コントロールからの同じ番号の通知を親の専用命令と混同しない。
	if msg.hwnd == owner {
		// 配信の完了合図を受けたら次のタイマーを待たずに応答を返す。
		if msg.message == resources::READY {
			// この画面で初期化した配信処理の保留分だけを回収する。
			if let Some(r) = d.resources.get() {
				r.poll();
			}
			return true;
		}
		// 親のサイズ変更に合わせて状態欄とブラウザーの範囲を直す。
		if msg.message == frame::RESIZE {
			let _ = d.resize();
			return true;
		}
		// 閉じる操作では未保存のページを確認できるまで親を破棄しない。
		if msg.message == frame::COMMAND && msg.wParam == 2 {
			// 操作画面の起動前には確認を依頼できないため親を直接閉じる。
			if !d.ready.get() {
				ui.html = None;
			// 保存中は終了要求を送らず、完了後の操作で編集中のページを確認する。
			} else if d.saving.get() == 0 {
				let _ = d.post(r#"{"type":"closing"}"#);
			}
			return true;
		}
	}
	// SAFETY: 親子関係を確認した編集画面宛てのキーのみを一度だけ配送する。
	unsafe {
		// 編集画面のショートカットが主画面のファイル操作にも使われるのを防ぐ。
		if matches!(msg.message, wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN)
			&& (msg.hwnd == owner || wm::IsChild(owner, msg.hwnd) != 0)
		{
			wm::TranslateMessage(msg);
			wm::DispatchMessageW(msg);
			return true;
		}
	}
	false
}

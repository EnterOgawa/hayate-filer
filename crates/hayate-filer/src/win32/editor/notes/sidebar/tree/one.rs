//------------------------------------------------------------------------------
/*!
 * - ファイル: one.rs
 * - 概要: OneNote のページとセクションをツリーに取り込む
 * - バージョン: 01.10.00
 * - 作成日: 2026/12/25
 * - 制作者: Shunji Ogawa
 * - 著作権: Copyright (c) 2026 EnterSystem CO.,LTD.
 *
 * ライセンス:
 * SPDX-License-Identifier: Apache-2.0
 * 本ファイルには Apache License, Version 2.0 が適用されます。
 * <https://www.apache.org/licenses/LICENSE-2.0>
 *
 * 会社名: EnterSystem
 */
//------------------------------------------------------------------------------

use super::super::super::picture::{Cache, write_page};
mod cursor;
mod tables;
use crate::win32::editor::notes::table::Table;
mod section;
mod target;
use super::*;
use crate::win32::one_bridge;
use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, CoCreateInstance};
use windows_core::{BSTR, Interface};
/// 表示順に保持した本文と画像です
enum Part {
	/// 編集可能な表です
	Table(Table),
	/// 書式を外した文字列です
	Text(String),
	/// OneNote に埋め込まれた画像です
	Image(Vec<u8>),
}
/// 保存前のページです。添付ファイルのローカルパスは使用しません
pub(super) struct Page {
	/// ツリーに表示する名前です
	title: String,
	/// 本文の段落です
	parts: Vec<Part>,
	/// 取り込めない要素があれば取り込み中の表示で伝えます
	partial: bool,
}

//------------------------------------------------------------------------------
/** OneNote の文字列からタグを除き、改行とエスケープされた記号を元に戻します */
//------------------------------------------------------------------------------
fn plain(mut s: &str) -> String {
	let mut out = String::new();
	while let Some((before, rest)) = s.split_once('<') {
		let Some((tag, after)) = rest.split_once('>') else {
			break;
		};
		out.push_str(before);
		if tag
			.split([' ', '/'])
			.next()
			.is_some_and(|v| v.eq_ignore_ascii_case("br"))
		{
			out.push('\n')
		}
		s = after;
	}
	out.push_str(s);
	let out = out.replace("&nbsp;", " ");
	quick_xml::escape::unescape(&out)
		.map(|v| v.into_owned())
		.unwrap_or(out)
}

//------------------------------------------------------------------------------
/** XML からページを組み立てます。外部リンクや添付先を開かず、不完全な XML は拒否します */
//------------------------------------------------------------------------------
fn parse(xml: &str) -> io::Result<Page> {
	parse_with_title(xml, None)
}

//------------------------------------------------------------------------------
/** セクション内の空白ページは一覧にあるタイトルを使って残します */
//------------------------------------------------------------------------------
fn parse_with_title(xml: &str, fallback: Option<&str>) -> io::Result<Page> {
	use base64ct::{Base64, Encoding};
	use quick_xml::{Reader, events::Event};
	let mut r = Reader::from_str(xml);
	let mut page = Page {
		title: String::new(),
		parts: vec![],
		partial: false,
	};
	let mut table = None;
	let mut title = false;
	let mut text = false;
	let mut image = false;
	let mut data = false;
	let mut complete = false;
	let mut buf = String::new();
	loop {
		match r.read_event().map_err(io::Error::other)? {
			Event::Start(e) if e.local_name().as_ref() == "Table" => {
				if table.is_some() {
					return Err(io::Error::other("入れ子の表には対応していません。"));
				}
				table = Some(tables::Builder::new(&e));
			}
			Event::Start(ref e) | Event::Empty(ref e)
				if table.is_some()
					&& matches!(e.local_name().as_ref(), "Column" | "Row" | "Cell") =>
			{
				if let Some(t) = &mut table {
					t.start(e)?;
				}
			}
			Event::Start(e) => match e.local_name().as_ref() {
				"Title" => title = true,
				"T" => {
					text = true;
					buf.clear()
				}
				"Image" => image = true,
				"Data" if image => {
					data = true;
					buf.clear()
				}
				"InsertedFile" | "InkDrawing" | "MediaFile" => page.partial = true,
				_ => (),
			},
			Event::Empty(e)
				if matches!(
					e.local_name().as_ref(),
					"InsertedFile" | "InkDrawing" | "MediaFile" | "Image"
				) =>
			{
				page.partial = true
			}
			Event::CData(e) if text || data => buf.push_str(&e),
			Event::Text(e) if text || data => buf.push_str(&e),
			Event::GeneralRef(e) if text => {
				buf.push('&');
				buf.push_str(&e);
				buf.push(';')
			}
			Event::End(e) => match e.local_name().as_ref() {
				"Table" => page.parts.push(Part::Table(
					table.take().ok_or(io::ErrorKind::InvalidData)?.finish()?,
				)),
				"Title" => title = false,
				"T" => {
					text = false;
					let value = plain(&buf);
					if let Some(t) = &mut table {
						t.text(value)?
					} else if title {
						page.title.push_str(&value)
					} else {
						page.parts.push(Part::Text(value))
					}
				}
				"Data" if data => {
					data = false;
					buf.retain(|c| !c.is_ascii_whitespace());
					match Base64::decode_vec(&buf) {
						Ok(bytes) if !bytes.is_empty() => {
							if let Some(t) = &mut table {
								t.image(bytes)?
							} else {
								page.parts.push(Part::Image(bytes))
							}
						}
						_ => page.partial = true,
					}
				}
				"Image" => image = false,
				"Page" => complete = true,
				_ => (),
			},
			Event::Eof => break,
			_ => (),
		}
	}
	if page.title.trim().is_empty()
		&& let Some(title) = fallback
	{
		page.title = if title.trim().is_empty() {
			"無題".into()
		} else {
			title.to_owned()
		};
	}
	if !complete || page.title.trim().is_empty() && page.parts.is_empty() {
		return Err(io::Error::other("読み取れるページがありません。"));
	}
	page.title = page
		.title
		.lines()
		.map(str::trim)
		.find(|s| !s.is_empty())
		.unwrap_or("OneNote")
		.to_owned();
	Ok(page)
}

impl Page {
	//------------------------------------------------------------------------------
	/** 取得済みのページを、指定フォルダへの新規追加として返します。ここでは書き込みません */
	//------------------------------------------------------------------------------
	fn into_change(self, path: PathBuf) -> Change {
		Change {
			destination: None,
			anchor: None,
			clip: Some(Source::One(self)),
			action: PASTE,
			path,
			dir: true,
			name: String::new(),
		}
	}

	//------------------------------------------------------------------------------
	/** 作業スレッドで画像を保存し、従来の重複回避と同じ規則でページを作ります */
	//------------------------------------------------------------------------------
	pub(super) fn save(self, root: &Path, parent: &Path) -> io::Result<PathBuf> {
		self.save_tracked(root, parent, &mut vec![])
	}

	//------------------------------------------------------------------------------
	/** 本文を書き込む前に新規画像のパスだけを記録し、まとめて保存するときの撤回に備えます */
	//------------------------------------------------------------------------------
	fn save_tracked(
		self,
		root: &Path,
		parent: &Path,
		assets: &mut Vec<PathBuf>,
	) -> io::Result<PathBuf> {
		let mut body = String::new();
		let cache = Cache::new(root.to_owned());
		for (index, part) in self.parts.into_iter().enumerate() {
			if index != 0 {
				body.push('\n');
			}
			match part {
				Part::Table(t) => body.push_str(&t.store(&cache, assets)?),
				Part::Text(t) => body.push_str(&t),
				Part::Image(bytes) => body.push_str(
					&cache.save_tracked(super::super::super::picture::decode(&bytes)?, assets)?,
				),
			}
		}
		write_page(parent, &self.title, &body)
	}
}

/// 受け取ったページまたはセクションです
enum Import {
	/// 単一のページです
	Page(Page),
	/// セクション名と全ページです
	Section(section::Section),
}
pub(super) use section::Section;

/// ドラッグ開始元と確定した保存先を画面ごとに保持します
#[derive(Default)]
pub(in crate::win32::editor) struct State {
	/// ボタンを離すまで中止を保持します
	cancel: bool,
	/// 取り込み先の強調項目です。ツリー外では 0 です
	hover: isize,
	/// ドラッグ元への表示要求です。破棄すると専用スレッドが終了します
	cursor: Option<std::sync::mpsc::Sender<()>>,
	/// OLE と共用する操作情報です
	signals: std::rc::Rc<target::Signals>,
	/// 画面の破棄に先立ち登録を解除します
	registration: Option<target::Registration>,
	/// 取得結果と保存先です
	job: Option<(PathBuf, Receiver<io::Result<Import>>)>,
	/// 押下直前のポインター位置です
	previous: one_bridge::Origin,
	/// OneNote のドラッグ開始位置です
	origin: one_bridge::Origin,
}

impl State {
	//------------------------------------------------------------------------------
	/** ツリー作成後に同じ STA で一度だけ登録します */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn register(&mut self, tree: HWND) {
		self.registration = target::register(tree, self.signals.clone());
	}

	//------------------------------------------------------------------------------
	/** 取得中のツリー変更を止めます */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor) fn busy(&self) -> bool {
		self.job.is_some()
	}
}

//------------------------------------------------------------------------------
/** 取得できなかった理由を Notes の前面で案内します。編集中のページや取り込み先は変更しません */
//------------------------------------------------------------------------------
fn failure(ui: &Screen, owner: HWND, err: &io::Error) -> io::Result<()> {
	let message = format!(
		"OneNote から取得できませんでした。\nデスクトップ版 OneNote で対象ページを開いてください。\n\n{err}"
	);
	workset_dialog::with_modal_owner(
		ui,
		owner,
		"OneNote から取り込み",
		(420, 164),
		|modal| {
			modal.place(
				w!("STATIC"),
				&message,
				windows_sys::Win32::System::SystemServices::SS_NOPREFIX,
				9255,
				(12, 12, 396, 110),
			)?;
			let close = modal.place(
				w!("BUTTON"),
				ui.layout.language.labels().viewer_close,
				wm::WS_TABSTOP | wm::BS_DEFPUSHBUTTON as u32,
				2,
				(318, 128, 90, 24),
			)?;
			modal.show(close);
			modal.next_action(close, None, &[])?;
			Ok(())
		},
	)
}

//------------------------------------------------------------------------------
/** デスクトップ経由で自分自身に内部生成した起動引数を渡します。起動に失敗した場合はシェルのエラーを返します */
//------------------------------------------------------------------------------
fn launch_desktop(option: &str) -> io::Result<()> {
	use windows::Win32::{
		System::{Com::IServiceProvider, Variant::VARIANT},
		UI::Shell::*,
	};
	let _sta = crate::win32::drag_copy::Apartment::open()?;
	let exe = std::env::current_exe()?;
	let path = BSTR::from_wide(&exe.as_os_str().encode_wide().collect::<Vec<_>>());
	// SAFETY: STA 内でデスクトップのシェルを取得し、同期呼び出し中だけ有効な VARIANT と BSTR を渡す
	unsafe {
		let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
		let empty = VARIANT::default();
		let mut hwnd = 0;
		let desktop = windows.FindWindowSW(
			&VARIANT::from(0i32),
			&empty,
			SWC_DESKTOP,
			&mut hwnd,
			SWFO_NEEDDISPATCH,
		)?;
		let browser: IShellBrowser = desktop
			.cast::<IServiceProvider>()?
			.QueryService(&SID_STopLevelBrowser)?;
		let folder: IShellFolderViewDual = browser
			.QueryActiveShellView()?
			.GetItemObject::<windows::Win32::System::Com::IDispatch>(SVGIO_BACKGROUND)?
			.cast()?;
		let shell = folder.Application()?.cast::<IShellDispatch2>()?;
		shell.ShellExecute(
			&path,
			&VARIANT::from(BSTR::from(option)),
			&empty,
			&VARIANT::from(BSTR::from("open")),
			&VARIANT::from(1i32),
		)?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** ドラッグ元の権限を照会し、通常権限の OneNote に管理者から接続する場合だけ真を返します */
//------------------------------------------------------------------------------
fn needs_desktop(source: usize) -> bool {
	if !crate::win32::view::elevated() {
		return false;
	}
	if source == 0 {
		return true;
	}
	use windows_sys::Win32::{Foundation::CloseHandle, Security as sec, System::Threading as th};
	let mut pid = 0;
	let mut token = std::ptr::null_mut();
	let mut info = sec::TOKEN_ELEVATION::default();
	let mut length = 0;
	// SAFETY: 操作元の照会権のみを要求し、取得したプロセスとトークンのハンドルは同じ呼出し中に閉じる
	unsafe {
		wm::GetWindowThreadProcessId(source as HWND, &mut pid);
		let process = th::OpenProcess(th::PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
		if process.is_null() {
			return true;
		}
		let ok = th::OpenProcessToken(process, sec::TOKEN_QUERY, &mut token);
		CloseHandle(process);
		if ok == 0 {
			return true;
		}
		let ok = sec::GetTokenInformation(
			token,
			sec::TokenElevation,
			(&raw mut info).cast(),
			size_of::<sec::TOKEN_ELEVATION>() as u32,
			&mut length,
		);
		CloseHandle(token);
		ok == 0 || info.TokenIsElevated == 0
	}
}

//------------------------------------------------------------------------------
/** 確定した対象を作業スレッドで取得します。失敗した場合はツリーを維持します */
//------------------------------------------------------------------------------
pub(super) fn start(s: &mut Sidebar, path: PathBuf, source: usize, origin: one_bridge::Origin) {
	match book::start(move || {
		// OneNote のドロップ終了処理中に COM を呼ばない。待機はこの作業スレッドだけに限定する
		if source != 0 {
			std::thread::sleep(std::time::Duration::from_millis(180));
		}
		let xml = if needs_desktop(source) {
			one_bridge::fetch(source, origin, launch_desktop)?
		} else {
			one_bridge::read_page(source, origin)?
		};
		section::decode(&xml)
	}) {
		Ok(job) => {
			s.one.job = Some((path, job));
			set(s.info, "OneNote から取得中…");
		}
		Err(err) => set(s.info, &err.to_string()),
	}
}

//------------------------------------------------------------------------------
/** ドラッグ用の一時ウィンドウを避け、OneNote のフレームを前面または捕捉元から特定します */
//------------------------------------------------------------------------------
fn foreground() -> usize {
	// SAFETY: 前面スレッドが所有するハンドルのクラス名だけを同期照会する
	unsafe {
		let mut info = wm::GUITHREADINFO {
			cbSize: std::mem::size_of::<wm::GUITHREADINFO>() as u32,
			..Default::default()
		};
		wm::GetGUIThreadInfo(0, &mut info);
		for h in [info.hwndCapture, wm::GetForegroundWindow(), info.hwndActive] {
			if h.is_null() {
				continue;
			}
			let root = wm::GetAncestor(h, wm::GA_ROOTOWNER);
			let mut name = [0u16; 64];
			let n = wm::GetClassNameW(root, name.as_mut_ptr(), 64);
			if name[..n as usize]
				.iter()
				.copied()
				.eq("Framework::CFrame".encode_utf16())
			{
				return root as usize;
			}
		}
	}
	0
}

//------------------------------------------------------------------------------
/** ドロップ時点の画面座標をツリーに変換し、保存フォルダの項目とパスを返します */
//------------------------------------------------------------------------------
fn destination(s: &Sidebar, mut pt: POINT) -> Option<(isize, PathBuf)> {
	// SAFETY: 所有スレッドで有効なツリーに照会し、同期通知の間だけ出力先を貸す
	unsafe {
		let mut rect = windows_sys::Win32::Foundation::RECT::default();
		if wm::IsWindowVisible(s.tree) == 0
			|| kb::IsWindowEnabled(s.tree) == 0
			|| wm::GetWindowRect(s.tree, &mut rect) == 0
			|| !(rect.left..rect.right).contains(&pt.x)
			|| !(rect.top..rect.bottom).contains(&pt.y)
			|| windows_sys::Win32::Graphics::Gdi::ScreenToClient(s.tree, &mut pt) == 0
		{
			return None;
		}
		let mut row = cc::TVHITTESTINFO {
			pt,
			..Default::default()
		};
		wm::SendMessageW(s.tree, cc::TVM_HITTEST, 0, &raw mut row as isize);
		match s.items.get(&row.hItem).map(|i| &s.book.rows[*i]) {
			Some((p, true)) => Some((row.hItem, p.clone())),
			Some((p, false)) => Some((
				wm::SendMessageW(
					s.tree,
					cc::TVM_GETNEXTITEM,
					cc::TVGN_PARENT as usize,
					row.hItem,
				),
				p.parent()?.to_owned(),
			)),
			None => Some((
				wm::SendMessageW(s.tree, cc::TVM_GETNEXTITEM, cc::TVGN_ROOT as usize, 0),
				s.book.profile.root.clone(),
			)),
		}
	}
}

//------------------------------------------------------------------------------
/** 保存先の強調だけを変更し、表示中のページと通常のツリー選択は保持します */
//------------------------------------------------------------------------------
fn feedback(s: &mut Sidebar, item: isize) {
	if s.one.hover != item {
		if s.one.hover == 0 && item != 0 && !s.one.signals.ole_active() {
			s.one.cursor = cursor::start(s.tree, s.one.signals.source.get());
		} else if item == 0 {
			s.one.cursor = None;
		}
		s.one.hover = item;
		target::highlight(s.tree, item);
		set(
			s.info,
			if item == 0 {
				""
			} else {
				"＋ ここに OneNote から取り込みます。"
			},
		);
	}
	if item != 0 {
		target::pointer();
	}
}

//------------------------------------------------------------------------------
/** OLE の確定位置を優先し、独自ドラッグは押下中に継続して元画面を確認します */
//------------------------------------------------------------------------------
fn gesture(s: &mut Sidebar) -> Option<(PathBuf, usize)> {
	let signals = s.one.signals.clone();
	let dropped = signals.dropped.take();
	// SAFETY: ボタン状態とカーソル位置はこの処理内だけで使用する
	let mut pt = POINT::default();
	let (down, escape, located) = unsafe {
		(
			kb::GetAsyncKeyState(kb::VK_LBUTTON as i32) < 0,
			kb::GetAsyncKeyState(kb::VK_ESCAPE as i32) < 0,
			wm::GetCursorPos(&mut pt) != 0,
		)
	};
	if !down && located {
		s.one.previous = Some((pt.x, pt.y));
	}
	let blocked = s.busy() || s.filtered || s.job.is_some() || s.drag.is_some();
	signals.blocked.set(blocked);
	if blocked || escape {
		s.one.cancel = true
	}
	if blocked || escape || !down || dropped.is_some() {
		let source = signals.source.replace(0);
		let cancel = s.one.cancel;
		s.one.cancel = down;
		feedback(s, 0);
		if cancel {
			return None;
		}
		if let Some((owner, point)) = dropped {
			return Some((destination(s, point)?.1, owner));
		}
		if source == 0 || !located || signals.cancelled.get() || signals.rejected.get() {
			return None;
		}
		// SAFETY: 通常のドロップで別アプリの背後にあるツリーを誤って使わない
		if unsafe { wm::WindowFromPoint(pt) } != s.tree {
			return None;
		}
		return Some((destination(s, pt)?.1, source));
	}
	if s.one.cancel || !located {
		feedback(s, 0);
		return None;
	}
	if signals.source.get() == 0 {
		signals.cancelled.set(false);
		signals.rejected.set(false);
		let owner = foreground();
		signals.source.set(owner);
		if owner != 0 {
			// SAFETY: 押下を検出した時点で同じフレームに属する位置だけを候補にする
			let inside = |&(x, y): &(i32, i32)| unsafe {
				wm::GetAncestor(wm::WindowFromPoint(POINT { x, y }), wm::GA_ROOT) as usize == owner
			};
			let now = Some((pt.x, pt.y)).filter(inside);
			s.one.origin = s
				.one
				.previous
				.take()
				.filter(|&(x, y)| x.abs_diff(pt.x) < 80 && y.abs_diff(pt.y) < 24)
				.filter(inside)
				.or(now);
		}
	}
	// SAFETY: 確定時と同様に別ウィンドウの背後のツリーは受け付けない
	let item = if signals.source.get() != 0
		&& !signals.cancelled.get()
		&& !signals.rejected.get()
		&& unsafe { wm::WindowFromPoint(pt) } == s.tree
	{
		destination(s, pt).map_or(0, |(item, _)| item)
	} else {
		0
	};
	feedback(s, item);
	None
}

//------------------------------------------------------------------------------
/** 取得に成功したページを開始時の保存先とともに自動保存待ちへ渡します。失敗時は編集中のページを保持します */
//------------------------------------------------------------------------------
pub(in crate::win32::editor) fn poll(ui: &mut Screen, index: usize) {
	let e = &mut ui.editors[index];
	let owner = e.win.frame.handle;
	let Some(s) = e.win.notes.as_mut() else {
		return;
	};
	if let Some((path, source)) = gesture(s) {
		let origin = s.one.origin.take();
		start(s, path, source, origin)
	} else if s.one.signals.source.get() == 0 {
		s.one.origin = None;
	}
	let Some((_, rx)) = s.one.job.as_ref() else {
		return;
	};
	let result = match rx.try_recv() {
		Ok(result) => result,
		Err(std::sync::mpsc::TryRecvError::Empty) => return,
		Err(_) => Err(io::Error::other("OneNote からの読み込みが中断されました。")),
	};
	let Some((path, _)) = s.one.job.take() else {
		return;
	};
	let page = match result {
		Ok(page) => page,
		Err(err) => {
			set(s.info, &format!("OneNote から取得できません。{err}"));
			let _ = failure(ui, owner, &err);
			return;
		}
	};
	s.waiting = None;
	if let Import::Section(section) = page {
		let count = section.pages.len();
		s.change = Some(Change {
			destination: None,
			anchor: None,
			clip: Some(Source::Section(section)),
			action: PASTE,
			path,
			dir: true,
			name: String::new(),
		});
		set(
			s.info,
			&format!("セクションを取り込み中…（{count} ページ）"),
		);
		return;
	}
	let Import::Page(page) = page else { return };
	let status = if page.partial {
		"ページを取り込み中…（添付・手書きなどは対象外）"
	} else {
		"ページを取り込み中…"
	};
	s.change = Some(page.into_change(path));
	set(s.info, status);
}

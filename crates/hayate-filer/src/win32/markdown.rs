//------------------------------------------------------------------------------
/*!
 * - ファイル: markdown.rs
 * - 概要: Markdown を読み取り専用の別画面で表示します
 * - バージョン: 01.05.00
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

mod format;
pub(super) mod pdf;
mod rich;

use super::{
	Screen, compare, editor,
	frame::{self, Frame, check},
	keys, theme, tools,
	view::place,
	wide,
};
use crate::language::Labels;
use std::{
	io::{self, Read},
	path::{Path, PathBuf},
	sync::{
		Arc,
		mpsc::{self, Receiver, TryRecvError},
	},
};
use windows_sys::{
	Win32::{
		Foundation::{HWND, RECT},
		System::SystemServices::{SS_CENTERIMAGE, SS_NOPREFIX, SS_PATHELLIPSIS},
		UI::{Controls as cc, Input::KeyboardAndMouse as kb, Shell, WindowsAndMessaging as wm},
	},
	core::w,
};

const BODY: usize = 2300;
const STATUS: usize = 2301;
const RELOAD: usize = 2302;
const EDIT: usize = 2303;
const PDF: usize = 2304;
const CLOSE: usize = 2;
const LIMIT: usize = 4 * 1024 * 1024;

/// 読み込みから表示までの結果です。配色の切り替えだけならディスクを再読込しません
struct Document {
	/// 改行を正規化した本文の共有所有権
	source: Arc<str>,
	/// この要求の配色で整形した表示用データ
	rtf: Vec<u8>,
	/// 描画を依頼した時点のテーマ
	dark: bool,
}

/// 同じ画面で一度に一件の読み込みだけを処理します
pub(super) struct Dialog {
	/// DLL より先に破棄して RichEdit の終了処理を完了します
	frame: Frame,
	/// PDF 保存、再読込、編集の順で親画面から借りるボタンです
	buttons: [HWND; 3],
	/// 親画面がボタンを破棄するまで画像を保持します
	icons: tools::Tools<3>,
	/// この画面が保持するシステム DLL の参照
	_library: rich::Library,
	/// プレビューを開いた時点の絶対パスです
	path: PathBuf,
	/// 親画面が所有する読み取り専用欄
	body: HWND,
	/// 読み込み状態と現在のパスを表示する領域
	status: HWND,
	/// この画面の作成時の翻訳
	labels: &'static Labels,
	/// 読み込み済みの本文。更新失敗でも以前の内容を保持します
	source: Option<Arc<str>>,
	/// 応答先を画面ごとに分け、閉じた画面への結果は破棄します
	pending: Option<Receiver<io::Result<Document>>>,
	/// 最後に要求した配色です
	dark: bool,
	/// 整形処理中の再読込要求を一件にまとめます
	reload: bool,
}

//------------------------------------------------------------------------------
/** ワーカーでファイルの先頭から上限までを読み、エディターと共通の自動判別で復号します */
//------------------------------------------------------------------------------
fn read(path: &Path) -> io::Result<Arc<str>> {
	let file = std::fs::File::open(path)?;
	let mut bytes = Vec::new();
	file.take((LIMIT + 1) as u64).read_to_end(&mut bytes)?;
	// 上限を超えたことを示す余分な一バイトを検出し、途中までの本文を表示しない
	if bytes.len() > LIMIT {
		return Err(io::ErrorKind::FileTooLarge.into());
	}
	let (text, _) = compare::text::decode(&bytes, 0).ok_or(io::ErrorKind::InvalidData)?;
	// 復号後も NUL が残る入力はバイナリの可能性があるため本文に渡さない
	if text.contains('\0') {
		return Err(io::ErrorKind::InvalidData.into());
	}
	Ok(text.into())
}

//------------------------------------------------------------------------------
/** UI スレッドで本文と下端の操作部を現在のクライアント寸法に合わせます。再配置失敗時は次の通知で再試行できます */
//------------------------------------------------------------------------------
fn arrange(owner: HWND, px: i32) -> io::Result<()> {
	let mut rect = RECT::default();
	// SAFETY: 同じスレッドの生存中の画面に対する同期照会で、受け取り先は有効
	check(unsafe { wm::GetClientRect(owner, &mut rect) })?;
	// SAFETY: 子は作成済みで親の破棄まで有効
	let child = |id: usize| unsafe { wm::GetDlgItem(owner, id as i32) };
	let gap = px / 2;
	let h = px + 12;
	let top = rect.bottom - 2 * gap - h;
	let button = h + gap;
	let mut right = rect.right - gap;
	// 編集ボタンを右端に固定し、残りの幅を左の状態欄に割り当てる
	for id in [EDIT, RELOAD, PDF] {
		right -= button;
		place(child(id), right, top + gap, button, h)?;
		right -= gap;
	}
	place(child(STATUS), px, top + gap, right - px, h)?;
	place(child(BODY), 0, 0, rect.right, top)
}

//------------------------------------------------------------------------------
/**
 * ウィンドウのドラッグ中も本文を伸縮し、操作部の下限を維持します
 *
 * # Safety
 *
 * 作成元スレッドで OS から通知を受け、WM_GETMINMAXINFO では有効な出力構造体を同期中だけ借ります
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn resize(
	owner: HWND,
	msg: u32,
	word: usize,
	param: isize,
	id: usize,
	data: usize,
) -> isize {
	let px = data as i32;
	match msg {
		wm::WM_GETMINMAXINFO if param != 0 => {
			// SAFETY: OS が書き込みを許可した今回の最小追跡寸法だけを変更する
			let min = unsafe { &mut (*(param as *mut wm::MINMAXINFO)).ptMinTrackSize };
			min.x = (px * 44 + 32).max(640);
			min.y = px * 14 + 56;
			return 0;
		}
		wm::WM_SIZE if word != wm::SIZE_MINIMIZED as usize => {
			let _ = arrange(owner, px);
		}
		wm::WM_NCDESTROY => {
			// SAFETY: 同じ所有者と識別子で登録を一度だけ解除する
			unsafe {
				Shell::RemoveWindowSubclass(owner, Some(resize), id);
			}
		}
		_ => {}
	}
	// SAFETY: 元の引数を保持せずに同じ画面の次の手続きに渡す
	unsafe { Shell::DefSubclassProc(owner, msg, word, param) }
}

//------------------------------------------------------------------------------
/** UI スレッドで path を別画面に開きます。新しい画面の準備に失敗したときは前の画面を保持します */
//------------------------------------------------------------------------------
pub(super) fn open(ui: &mut Screen, path: PathBuf) -> io::Result<()> {
	let labels = ui.layout.language.labels();
	let name = path
		.file_name()
		.unwrap_or(path.as_os_str())
		.to_string_lossy();
	let title = format!("{} — {name} — {}", labels.markdown_title, crate::TITLE);
	let library = rich::Library::load()?;
	let (width, height) = super::viewer::dialog_size(ui);
	let px = ui.frame.px.max(12);
	let frame = frame::popup(
		&ui.frame,
		"HayateFiler.Markdown",
		&title,
		width * px / 12,
		height * px / 12,
	)?;
	let owner = frame.handle;
	let body = rich::create(&frame, BODY)?;
	let status = frame::child(
		&frame,
		w!("STATIC"),
		labels.loading,
		SS_CENTERIMAGE | SS_NOPREFIX | SS_PATHELLIPSIS,
		STATUS,
	)?;
	// 表示上の左から右へ Tab で移動できるようにボタンを生成する
	let commands = [
		(PDF, labels.markdown_pdf),
		(RELOAD, labels.markdown_reload),
		(EDIT, labels.markdown_edit),
	];
	let mut buttons = [std::ptr::null_mut(); 3];
	for (button, (id, label)) in buttons.iter_mut().zip(commands) {
		*button = frame::child(
			&frame,
			w!("BUTTON"),
			label,
			wm::WS_TABSTOP | wm::BS_ICON as u32,
			id,
		)?;
	}
	let icons = tools::markdown_icons(buttons)?;
	let hints: [_; 3] = std::array::from_fn(|i| (buttons[i], commands[i].1));
	tools::hints(owner, &hints);
	// SAFETY: 同一 UI スレッドで未表示の画面に可変枠を付け、配置には数値だけを渡す
	unsafe {
		let style = wm::GetWindowLongW(owner, wm::GWL_STYLE) as u32
			| wm::WS_THICKFRAME
			| wm::WS_MAXIMIZEBOX
			| wm::WS_CLIPCHILDREN;
		check(wm::SetWindowLongW(owner, wm::GWL_STYLE, style as i32))?;
		check(Shell::SetWindowSubclass(
			owner,
			Some(resize),
			BODY,
			px as usize,
		))?;
		check(wm::SetWindowPos(
			owner,
			std::ptr::null_mut(),
			0,
			0,
			0,
			0,
			wm::SWP_NOMOVE
				| wm::SWP_NOSIZE
				| wm::SWP_NOZORDER
				| wm::SWP_NOACTIVATE
				| wm::SWP_FRAMECHANGED,
		))?;
	}
	arrange(owner, px)?;
	let mut dialog = Dialog {
		frame,
		buttons,
		icons,
		_library: library,
		path,
		body,
		status,
		labels,
		source: None,
		pending: None,
		dark: theme::dark(),
		reload: false,
	};
	dialog.enable_pdf(false);
	dialog.start(true)?;
	ui.markdown = Some(dialog);
	// SAFETY: 表示前に画面と子の所有権を主画面へ移した
	unsafe {
		wm::ShowWindow(
			owner,
			crate::win32::viewer_size::Kind::Markdown.prepare(owner),
		);
		kb::SetFocus(body);
	}
	Ok(())
}

/// 画面を閉じても主画面が終了まで回収する PDF 保存結果です
pub(super) struct Export {
	/// 開始時点の元ファイルです
	source: PathBuf,
	/// 完了時に案内する保存先です
	target: PathBuf,
	/// 出力完了または失敗時に一度だけ応答します
	result: Receiver<io::Result<()>>,
}

impl Dialog {
	//------------------------------------------------------------------------------
	/** 本文の準備完了後、保存中以外にだけ PDF ボタンを有効にします */
	//------------------------------------------------------------------------------
	fn enable_pdf(&self, enabled: bool) {
		// SAFETY: 同じ UI スレッドが所有する画面のボタンを参照します
		unsafe {
			let button = wm::GetDlgItem(self.frame.handle, PDF as i32);
			// タイマーのたびに同じ有効状態を通知して再描画するのを避ける
			if (kb::IsWindowEnabled(button) != 0) != enabled {
				kb::EnableWindow(button, i32::from(enabled));
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 表示時点の本文と保存先を確定します。取消時は None、開始失敗時はエラーを返し、画面を変更しません */
	//------------------------------------------------------------------------------
	fn export(&self) -> io::Result<Option<Export>> {
		// 初回読込が済むまでは空の PDF を作らない
		let Some(source) = self.source.clone() else {
			return Ok(None);
		};
		// 保存先の選択を取り消したときはボタンと状態表示をそのまま残す
		let Some(target) = pdf::choose(self.frame.handle, &self.path, self.labels.markdown_pdf)?
		else {
			return Ok(None);
		};
		let destination = target.clone();
		let points = self.frame.points;
		let (tx, result) = mpsc::sync_channel(1);
		std::thread::Builder::new()
			.name("markdown-pdf".into())
			.spawn(move || {
				let _ = tx.send(pdf::save(&source, points, &destination));
			})?;
		self.enable_pdf(false);
		self.tell(self.labels.markdown_exporting);
		Ok(Some(Export {
			source: self.path.clone(),
			target,
			result,
		}))
	}

	//------------------------------------------------------------------------------
	/** 操作中の画面の状態欄だけを同期更新します。本文は変更しません */
	//------------------------------------------------------------------------------
	fn tell(&self, text: &str) {
		// SAFETY: この画面の子が同期中に終端付きバッファを複製する
		unsafe {
			wm::SetWindowTextW(self.status, wide(text).as_ptr());
		}
	}

	//------------------------------------------------------------------------------
	/** 再読込時のみファイルを開き直します。開始失敗時も表示済みの本文を維持します */
	//------------------------------------------------------------------------------
	fn start(&mut self, reload: bool) -> io::Result<()> {
		// 整形処理を並走させず、ファイルを読み直す要求だけを次回まで保持する
		if self.pending.is_some() {
			self.reload |= reload;
			return Ok(());
		}
		let path = self.path.clone();
		// 配色変更だけなら表示中の本文を使い、外部編集を意図せず取り込まない
		let old = if reload { None } else { self.source.clone() };
		let dark = theme::dark();
		if self.dark != dark
			&& let Ok(icons) = tools::markdown_icons(self.buttons)
		{
			self.icons = icons;
		}
		self.dark = dark;
		let points = self.frame.points;
		let (tx, rx) = mpsc::sync_channel(1);
		std::thread::Builder::new()
			.name("markdown".into())
			.spawn(move || {
				let load = || {
					let source = match old {
						Some(text) => text,
						None => read(&path)?,
					};
					let rtf = format::render(&source, dark, points)
						.map_err(|_| io::ErrorKind::FileTooLarge)?;
					Ok(Document { source, rtf, dark })
				};
				let _ = tx.send(load());
			})?;
		self.pending = Some(rx);
		self.tell(self.labels.loading);
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで結果を待たずに回収し、配色と再読込の最新要求を優先します */
	//------------------------------------------------------------------------------
	fn receive(&mut self) -> io::Result<()> {
		// 待機中の処理がなければ前回の要求後に生じたテーマ変更を調べる
		let Some(rx) = &self.pending else {
			// 本文は保持したまま、新しい配色の RTF を作る
			if self.dark != theme::dark() {
				return self.start(false);
			}
			return Ok(());
		};
		// 整形中は受信先を保持し、応答がないまま通信が切れた場合はエラーとして待機を終える
		let result = match rx.try_recv() {
			Err(TryRecvError::Empty) => return Ok(()),
			Err(TryRecvError::Disconnected) => Err(io::ErrorKind::BrokenPipe.into()),
			Ok(result) => result,
		};
		self.pending = None;
		// 再読込の要求があれば直前の結果は表示せず、一度だけ開き直す
		if std::mem::take(&mut self.reload) {
			return self.start(true);
		}
		let document = result?;
		// 整形中にテーマが変わった場合は取得済みの本文から色だけを作り直す
		if document.dark != theme::dark() {
			self.source = Some(document.source);
			return self.start(false);
		}
		rich::display(self.body, &document.rtf, document.dark)?;
		// 白紙の表示と読込失敗を状態欄で区別できるようにする
		if document.source.is_empty() {
			self.tell(self.labels.markdown_empty);
		} else {
			self.tell(&self.path.to_string_lossy());
		}
		self.source = Some(document.source);
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** 主画面のタイマーで閲覧画面と独立した PDF 保存を回収し、成功時は出力先の一覧を更新します。失敗は状態欄へ通知します */
//------------------------------------------------------------------------------
pub(super) fn poll(ui: &mut Screen) {
	// 閲覧画面を閉じた後も主画面で保存結果を受け取る
	if let Some(job) = &ui.pdf_job {
		let result = job.result.try_recv();
		// 応答待ちの間だけジョブを残し、切断も失敗として一度だけ通知する
		if !matches!(result, Err(TryRecvError::Empty)) {
			let labels = ui.layout.language.labels();
			// 出力が確定したときだけ利用者に保存先を案内する
			let notice = if matches!(result, Ok(Ok(()))) {
				format!("{}  {}", labels.markdown_saved, job.target.display())
			} else {
				labels.markdown_pdf_error.to_owned()
			};
			// 別の文書へ切り替えた後はその状態欄を古い保存結果で上書きしない
			if let Some(dialog) = &ui.markdown
				&& dialog.path == job.source
			{
				dialog.tell(&notice);
			}
			let folder = job.target.parent().map(Path::to_owned);
			ui.pdf_job = None;
			// 保存に成功したフォルダの一覧に新しい PDF を反映する
			if matches!(result, Ok(Ok(()))) && folder.is_some() {
				let _ = super::reconcile(ui, folder.as_deref(), None);
			}
			let _ = super::status::notice(ui, &notice);
		}
	}
	// 現在の閲覧画面の読込状況と保存ジョブの両方からボタンの可否を決める
	if let Some(dialog) = &mut ui.markdown {
		let result = dialog.receive();
		dialog.enable_pdf(
			ui.pdf_job.is_none() && dialog.source.is_some() && dialog.pending.is_none(),
		);
		// 再読込に失敗しても直前の本文を消さず状態欄で知らせる
		if let Err(e) = result {
			// 容量制限に達した場合は通常の読込失敗と区別して上限を案内する
			dialog.tell(if e.kind() == io::ErrorKind::FileTooLarge {
				dialog.labels.markdown_limit
			} else {
				dialog.labels.markdown_failed
			});
		}
	}
}

//------------------------------------------------------------------------------
/** 閲覧画面の入力だけを配送します。編集中の本文とは共有せず、編集には表示中のファイルパスを渡します */
//------------------------------------------------------------------------------
pub(super) fn input(ui: &mut Screen, msg: &wm::MSG, closing: bool) -> bool {
	// 閲覧画面がなければ主画面などの入力処理に委ねる
	let Some(dialog) = &mut ui.markdown else {
		return false;
	};
	let owner = dialog.frame.handle;
	// SAFETY: 同一スレッドの親子関係のみを照会し、無関係の画面には触れない
	if msg.hwnd != owner && unsafe { wm::IsChild(owner, msg.hwnd) } == 0 {
		return false;
	}
	// ボタンとキーの操作を共通の命令に揃え、本文の全選択はこの画面内で完結させる
	let command = match msg.message {
		frame::COMMAND if msg.hwnd == owner => msg.wParam,
		wm::WM_KEYDOWN => {
			let key = keys::pressed(msg.wParam);
			match key.code {
				kb::VK_ESCAPE => CLOSE,
				kb::VK_F5 => RELOAD,
				kb::VK_P if key.ctrl && !key.alt && !key.shift => PDF,
				kb::VK_E if !key.ctrl && !key.alt && !key.shift => EDIT,
				kb::VK_A if key.ctrl && !key.alt => {
					// SAFETY: UI 所有の読み取り専用欄へ全選択の範囲だけを渡す
					unsafe {
						wm::SendMessageW(dialog.body, cc::EM_SETSEL, 0, -1);
					}
					return true;
				}
				_ => 0,
			}
		}
		_ => 0,
	};
	// 終了処理中も閲覧画面を閉じられるように先に扱う
	if command == CLOSE {
		ui.markdown = None;
		return true;
	}
	// 作業を開始する三操作にはボタンとキーで同じ制約を適用する
	if matches!(command, EDIT | RELOAD | PDF) {
		// 終了開始後とキーの自動反復時には作業を重ねて開始しない
		if closing || (msg.message == wm::WM_KEYDOWN && msg.lParam & (1 << 30) != 0) {
			return true;
		}
		// 印刷用の本文と出力先を確定し、完了の追跡を主画面に引き継ぐ
		if command == PDF {
			// 整形中の旧本文の保存やショートカットからの二重保存を防ぐ
			if ui.pdf_job.is_none() && dialog.pending.is_none() {
				match dialog.export() {
					Ok(job) => ui.pdf_job = job,
					Err(_) => dialog.tell(dialog.labels.markdown_pdf_error),
				}
			}
		// 明示的な再読込では配色の再適用と異なりディスクの変更も取り込む
		} else if command == RELOAD {
			// 開始できなければ結果の通知が来ないためこの場で失敗を伝える
			if dialog.start(true).is_err() {
				dialog.tell(dialog.labels.markdown_failed);
			}
		} else {
			let path = dialog.path.clone();
			// 編集画面の起動に失敗した場合は、残っている閲覧画面で知らせる
			if editor::open(ui, vec![path]).is_err()
				&& let Some(dialog) = &ui.markdown
			{
				dialog.tell(dialog.labels.ed_bad);
			}
		}
		return true;
	}
	// SAFETY: 閲覧画面に属する未処理の通知を一度だけ標準処理へ配送する
	unsafe {
		// Tab 移動などで処理済みの入力を子コントロールへ二重に配送しない
		if wm::IsDialogMessageW(owner, msg) == 0 {
			wm::TranslateMessage(msg);
			wm::DispatchMessageW(msg);
		}
	}
	true
}

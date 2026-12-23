//------------------------------------------------------------------------------
/*!
 * - ファイル: basket.rs
 * - 概要: 複数フォルダの項目を一時登録し、確定した順序で一括操作へ渡します。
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
	Screen, archive, drag_copy,
	file_job::{self, Jobs, Request},
	frame, ftp, keys, list, pdf_pages_dialog, rename, status, tools,
	view::place,
	wide,
};
use crate::language::{Labels, Language};
use crate::shortcuts::{COPY, CUT, SELECT_ALL};
use std::{
	collections::HashSet,
	io,
	path::{Component, PathBuf},
};
use windows_sys::{
	Win32::{
		Foundation::{HWND, POINT},
		System::DataExchange,
		UI::{Input::KeyboardAndMouse as kb, Shell, WindowsAndMessaging as wm},
	},
	core::w,
};

// 閉じる操作だけは共通の通知番号を使う。
const CLOSE: usize = 2;
const LIST: usize = 7101;
const REMOVE: usize = 7103;
const ZIP: usize = 7105;
const FTP: usize = 7106;
const MERGE: usize = 7107;
const INFO: usize = 7108;

/// 主画面と同じスレッドで、明示的な解除またはアプリの終了まで登録を保ちます。
pub(super) struct Dialog {
	/// すべての子とその共有フォントを所有します。
	frame: frame::Frame,
	/// 登録全件を操作する ZIP、FTP、PDF ボタンです。
	buttons: [HWND; 3],
	/// 画面破棄まで各ボタンに貸し出す画像です。
	icons: tools::Tools<3>,
	/// 最後に画像を描いたときの配色です。
	dark: bool,
	/// 画面と案内の表示言語です。
	language: Language,
	/// 登録方法を表示します。
	hint: HWND,
	/// ボタンの説明を表示し、画面とともに破棄されます。
	tips: HWND,
	/// 複数選択は登録解除の範囲だけを示します。
	list: HWND,
	/// 全件に対する操作と失敗時の案内を表示します。
	info: HWND,
	/// 表示文字列とは独立に保持する登録順の絶対パスです。
	paths: Vec<PathBuf>,
}

//------------------------------------------------------------------------------
/**
 * paths の全件を検査し、existing と今回の重複を取り除いて登録順で返します。
 * 入力が不完全な場合は全体を拒否し、ファイルや登録済みの内容は変更しません。
 */
//------------------------------------------------------------------------------
fn additions(existing: &[PathBuf], mut paths: Vec<PathBuf>) -> io::Result<Vec<PathBuf>> {
	// 相対パスや親参照、ルート、名前の途中で終わる入力を一括操作に渡さない。
	if paths.iter().any(|path| {
		!path.is_absolute()
			|| path.file_name().is_none()
			|| path.as_os_str().as_encoded_bytes().contains(&0)
			|| path.components().any(|part| part == Component::ParentDir)
	}) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let mut seen: HashSet<_> = existing.iter().collect();
	// 同じ名前でもフォルダの違うファイルは別項目として残す。
	let keep: Vec<_> = paths.iter().map(|path| seen.insert(path)).collect();
	drop(seen);
	let mut flags = keep.into_iter();
	paths.retain(|_| flags.next().unwrap_or(false));
	Ok(paths)
}

//------------------------------------------------------------------------------
/** 全項目が PDF の候補で二件以上なら真を返します。実体の読み取りはワーカーに任せます。 */
//------------------------------------------------------------------------------
fn can_merge(paths: &[PathBuf]) -> bool {
	paths.len() >= 2
		&& paths.iter().all(|path| {
			path.extension()
				.is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
		})
}

//------------------------------------------------------------------------------
/** 主一覧の選択を画面上の順に確定します。入力後のフォルダ移動に追従しません。 */
//------------------------------------------------------------------------------
fn selected(ui: &Screen) -> Vec<PathBuf> {
	let pane = &ui.panes[ui.active];
	let folder = &pane.tabs[pane.current].path;
	list::selected_indices(pane)
		.into_iter()
		.map(|index| folder.join(&pane.entries[index].name))
		.collect()
}

//------------------------------------------------------------------------------
/** ZIP、FTP、PDF の順にボタンと説明に使う表示名を返します。 */
//------------------------------------------------------------------------------
fn command_labels(labels: &Labels) -> [&'static str; 3] {
	[labels.basket_zip, labels.basket_ftp, labels.pdf_merge]
}

impl Dialog {
	//------------------------------------------------------------------------------
	/** UI スレッドで owner の上に language のモデルレス画面を作ります。失敗時は未表示の子も含めて回収します。 */
	//------------------------------------------------------------------------------
	fn create(owner: &frame::Frame, language: Language) -> io::Result<Self> {
		let u = owner.px.max(12);
		let labels = language.labels();
		let title = format!("{} — {}", labels.basket_title, crate::TITLE);
		let frame = frame::popup(owner, "HayateFiler.Basket", &title, 48 * u, 21 * u)?;
		let hint = frame::child(&frame, w!("STATIC"), labels.basket_hint, 0, 0)?;
		let list = frame::child(
			&frame,
			w!("LISTBOX"),
			"",
			wm::WS_TABSTOP
				| wm::WS_BORDER
				| wm::WS_VSCROLL
				| wm::WS_HSCROLL
				| (wm::LBS_EXTENDEDSEL | wm::LBS_NOINTEGRALHEIGHT) as u32,
			LIST,
		)?;
		let info = frame::child(&frame, w!("STATIC"), "", 0, INFO)?;
		place(hint, u, u / 2, 34 * u, 3 * u)?;
		place(list, u, 4 * u, 46 * u, 12 * u)?;
		place(info, u, 16 * u + u / 2, 46 * u, 4 * u)?;
		let mut buttons = [std::ptr::null_mut(); 3];
		let commands = command_labels(labels);
		for (i, id) in [ZIP, FTP, MERGE].into_iter().enumerate() {
			let button = frame::child(
				&frame,
				w!("BUTTON"),
				commands[i],
				wm::WS_TABSTOP | wm::BS_ICON as u32,
				id,
			)?;
			place(button, (36 + i as i32 * 4) * u, u / 2, 3 * u, 3 * u)?;
			buttons[i] = button;
		}
		let items: [_; 3] = std::array::from_fn(|i| (buttons[i], commands[i]));
		let tips = tools::hints(frame.handle, &items);
		let icons = tools::basket_icons(buttons)?;
		// SAFETY: 同じスレッドで主画面より先に破棄するポップアップの所有者を設定する。
		// 位置関係だけを固定し、主一覧の操作を妨げず、他アプリより上には固定しない。
		unsafe {
			wm::SetWindowLongPtrW(frame.handle, wm::GWLP_HWNDPARENT, owner.handle as isize);
			Shell::DragAcceptFiles(frame.handle, 1);
			Shell::DragAcceptFiles(list, 1);
		}
		let dialog = Self {
			frame,
			buttons,
			icons,
			dark: super::theme::dark(),
			language,
			hint,
			tips,
			list,
			info,
			paths: Vec::new(),
		};
		dialog.refresh("")?;
		Ok(dialog)
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで表示言語を更新し、既存の登録、選択と画面の位置を維持します。 */
	//------------------------------------------------------------------------------
	fn translate(&mut self, language: Language) -> io::Result<()> {
		if self.language == language {
			return Ok(());
		}
		let labels = language.labels();
		let title = format!("{} — {}", labels.basket_title, crate::TITLE);
		let commands = command_labels(labels);
		let items: [_; 3] = std::array::from_fn(|i| (self.buttons[i], commands[i]));
		// SAFETY: 同一スレッドの所有画面と子に終端付き文字列を同期更新の間だけ貸す。
		unsafe {
			frame::check(wm::SetWindowTextW(self.frame.handle, wide(&title).as_ptr()))?;
			frame::check(wm::SetWindowTextW(
				self.hint,
				wide(labels.basket_hint).as_ptr(),
			))?;
			for (button, label) in items {
				frame::check(wm::SetWindowTextW(button, wide(label).as_ptr()))?;
			}
		}
		tools::update_hints(self.tips, self.frame.handle, &items);
		self.language = language;
		self.refresh("")
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで件数と一括操作の可否を表示し、案内の更新に失敗しても登録は保ちます。 */
	//------------------------------------------------------------------------------
	fn refresh(&self, message: &str) -> io::Result<()> {
		let count = self.paths.len();
		let labels = self.language.labels();
		// 確定できない対象をボタンから実行させない。
		for id in [ZIP, FTP, MERGE] {
			let enabled = count > 0 && (id != MERGE || can_merge(&self.paths));
			// SAFETY: 生成済みの子ボタンに対して同じ UI スレッドから操作可否だけを設定する。
			unsafe {
				kb::EnableWindow(
					wm::GetDlgItem(self.frame.handle, id as i32),
					i32::from(enabled),
				);
			}
		}
		// 操作後の説明がないときは選択行と一括対象の違いを案内する。
		let detail = if message.is_empty() {
			labels.basket_scope
		} else {
			message
		};
		let total = labels.basket_count.replace("{count}", &count.to_string());
		let text = wide(&format!("{total}  {detail}"));
		// SAFETY: 終端付き文字列を子への同期コピーが終わるまで保持する。
		frame::check(unsafe { wm::SetWindowTextW(self.info, text.as_ptr()) })
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで paths を追加します。表示できない場合は今回の追加だけを戻し、元の登録を保ちます。 */
	//------------------------------------------------------------------------------
	fn add(&mut self, paths: Vec<PathBuf>) -> io::Result<()> {
		// 選択なしと重複だけの場合を区別する。
		if paths.is_empty() {
			return self.refresh(self.language.labels().basket_select);
		}
		let paths = additions(&self.paths, paths)?;
		// 登録済みの項目は元の順序を保つ。
		if paths.is_empty() {
			return self.refresh(self.language.labels().basket_duplicate);
		}
		let first = self.paths.len();
		// SAFETY: 表示幅をピクセル単位で読み、以前の長い項目の表示を維持する。
		let mut width =
			unsafe { wm::SendMessageW(self.list, wm::LB_GETHORIZONTALEXTENT, 0, 0) } as usize;
		// 全件を表示できたときだけ操作対象にも追加する。
		for (index, path) in paths.iter().enumerate() {
			let text = wide(&path.to_string_lossy());
			width = width.max(text.len() * self.frame.px.max(12) as usize);
			// SAFETY: ソートしない所有中の一覧に、同期挿入の間だけ終端付きの表示文字列を渡す。
			let row =
				unsafe { wm::SendMessageW(self.list, wm::LB_ADDSTRING, 0, text.as_ptr() as isize) };
			// 確定前に追加できた行だけを末尾から除く。
			if usize::try_from(row).ok() != Some(first + index) {
				// 先に存在した行を削除しない。
				for old in (first..first + index).rev() {
					// SAFETY: この呼び出しで追加済みの末尾行の番号だけを渡す。
					unsafe { wm::SendMessageW(self.list, wm::LB_DELETESTRING, old, 0) };
				}
				return Err(io::ErrorKind::OutOfMemory.into());
			}
		}
		self.paths.extend(paths);
		// SAFETY: 確定済みの一覧に横幅と最初の追加行だけを指定する。
		unsafe {
			wm::SendMessageW(self.list, wm::LB_SETHORIZONTALEXTENT, width, 0);
			wm::SendMessageW(self.list, wm::LB_SETTOPINDEX, first, 0);
		}
		self.refresh("")
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで選択行だけを解除します。取得失敗時は全行を保ち、行の削除失敗時は後続の解除を止めます。 */
	//------------------------------------------------------------------------------
	fn remove(&mut self) -> io::Result<()> {
		// SAFETY: 所有中の複数選択一覧から件数だけを読み取る。
		let count = unsafe { wm::SendMessageW(self.list, wm::LB_GETSELCOUNT, 0, 0) };
		// 未選択の場合に全解除しない。
		if count == 0 {
			return self.refresh(self.language.labels().basket_select_remove);
		}
		let mut rows = vec![0i32; usize::try_from(count).map_err(|_| io::ErrorKind::InvalidData)?];
		// SAFETY: 指定した要素数分の INT 領域を同期呼び出しが終了するまで保持する。
		let copied = unsafe {
			wm::SendMessageW(
				self.list,
				wm::LB_GETSELITEMS,
				rows.len(),
				rows.as_mut_ptr() as isize,
			)
		};
		// 位置の食い違いがあれば元の行を維持する。
		if copied != count
			|| rows
				.iter()
				.any(|&i| i < 0 || i as usize >= self.paths.len())
		{
			return Err(io::ErrorKind::InvalidData.into());
		}
		// 後ろの行から解除し、残りの行の番号を変えない。
		for row in rows.into_iter().rev() {
			// SAFETY: 自画面の複数選択一覧から取得した有効な行番号で、ファイルには触れない。
			if unsafe { wm::SendMessageW(self.list, wm::LB_DELETESTRING, row as usize, 0) } < 0 {
				return Err(io::ErrorKind::InvalidData.into());
			}
			self.paths.remove(row as usize);
		}
		self.refresh("")
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで登録操作と一括依頼を振り分けます。実ファイルを扱う依頼は対象を複製し、失敗・取消でも登録を維持します。 */
	//------------------------------------------------------------------------------
	fn command(&mut self, ui: &mut Screen, jobs: &mut Jobs, id: usize) -> io::Result<()> {
		let labels = self.language.labels();
		// 登録だけの操作はファイル処理中も受け付ける。
		match id {
			REMOVE => return self.remove(),
			SELECT_ALL => {
				// SAFETY: 複数選択の一覧に標準の全行選択指定を送る。
				unsafe { wm::SendMessageW(self.list, wm::LB_SETSEL, 1, -1) };
				return Ok(());
			}
			COPY | CUT | ZIP | FTP | MERGE if !self.paths.is_empty() => {}
			_ => return Ok(()),
		}
		// 進行中の改名やファイル変更に重ねて一括操作を開始しない。
		if jobs.busy() || rename::busy(ui) {
			return self.refresh(labels.basket_busy);
		}
		let paths = self.paths.clone();
		// 確定画面を経る操作は受理済みの目的別ジョブにだけ渡す。
		match id {
			FTP => return self.refresh(ftp::send_basket(ui, self.frame.handle, paths)?),
			MERGE => {
				// PDF 以外を省いて部分的な出力を作らない。
				if !can_merge(&paths) {
					return self.refresh(labels.basket_merge_select);
				}
				// 順序の編集を取り消しても元のバスケットは維持する。
				let Some((paths, ranges)) = pdf_pages_dialog::choose(ui, paths)? else {
					return self.refresh("");
				};
				// 受理できたときだけ主画面にも処理中の表示を出す。
				if jobs.pages(paths, ranges) {
					status::notice(ui, ui.layout.language.labels().pdf_pages_busy)?;
					return self.refresh(labels.basket_merge_output);
				}
				return self.refresh(labels.basket_merge_failed);
			}
			_ => {}
		}
		// 書庫の内部番号は対応形式の一覧から確定する。
		let action = if id == ZIP {
			let index = archive::WRITABLE
				.iter()
				.position(|&ext| ext == "zip")
				.ok_or(io::ErrorKind::InvalidInput)?;
			file_job::COMPRESS + index
		} else {
			id
		};
		// SAFETY: クリップボード本体を開かず、操作前の通番だけを取得する。
		let sequence = unsafe { DataExchange::GetClipboardSequenceNumber() };
		jobs.submit(
			ui,
			Request {
				id: action,
				zip: ui.zip,
				paths,
				members: Vec::new(),
				point: POINT::default(),
				sequence,
			},
		)?;
		// 起動失敗時は主画面の通知と矛盾する保存先・貼り付け案内を出さない。
		if !jobs.busy() {
			return self.refresh(labels.basket_start_failed);
		}
		// 実行結果は主画面のジョブ管理が通知する。
		self.refresh(match id {
			ZIP => labels.basket_zip_output,
			CUT => labels.basket_cut_ready,
			_ => labels.basket_copy_ready,
		})
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで slot の画面を表示します。add のときだけ主一覧の選択を追加し、主一覧で作業を続けられます。
 * 生成失敗時は既存の画面を維持し、追加できなかった場合はエラーを返します。
 */
//------------------------------------------------------------------------------
pub(super) fn open(slot: &mut Option<Dialog>, ui: &mut Screen, add: bool) -> io::Result<()> {
	// 画面生成中に一覧の選択を取り直さない。
	show(slot, ui, add.then(|| selected(ui)))
}

/** 主画面または検索画面で確定したパスだけを登録します。未指定なら画面の再表示だけを行います。 */
pub(super) fn show(
	slot: &mut Option<Dialog>,
	ui: &Screen,
	paths: Option<Vec<PathBuf>>,
) -> io::Result<()> {
	// 既に登録のある画面を優先して再表示する。
	let dialog = match slot {
		Some(existing) => existing,
		None => slot.insert(Dialog::create(&ui.frame, ui.layout.language)?),
	};
	dialog.translate(ui.layout.language)?;
	let window = dialog.frame.handle;
	// 連続追加では主画面のフォーカスを保持し、メニュー起動ではバスケットへ移す。
	if let Some(paths) = paths {
		dialog.add(paths)?;
		// SAFETY: 同じ UI スレッドの所有画面だけを入力先の変更なしで表示する。
		unsafe { wm::ShowWindow(window, wm::SW_SHOWNOACTIVATE) };
	} else {
		dialog.refresh("")?;
		// SAFETY: 主画面と同じスレッドで生存中の一覧にフォーカスを移す。
		unsafe {
			wm::ShowWindow(window, wm::SW_RESTORE);
			wm::SetForegroundWindow(window);
			kb::SetFocus(dialog.list);
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * UI スレッドでバスケットのメッセージを一度だけ処理し、処理済みなら真を返します。
 * closing の間は新規操作を抑止し、ドロップした媒体だけ回収します。
 * 操作失敗時は案内を表示し、案内自体の失敗だけを呼び出し元へ返します。
 */
//------------------------------------------------------------------------------
pub(super) fn input(
	slot: &mut Option<Dialog>,
	ui: &mut Screen,
	jobs: &mut Jobs,
	msg: &wm::MSG,
	closing: bool,
) -> io::Result<bool> {
	// バスケットを開く前は主画面の配送を変更しない。
	let Some(dialog) = slot else { return Ok(false) };
	dialog.translate(ui.layout.language)?;
	let labels = dialog.language.labels();
	// 配色が切り替わったときだけ画像を交換し、失敗時も既存の画像を残す。
	let dark = super::theme::dark();
	if dark != dialog.dark
		&& let Ok(icons) = tools::basket_icons(dialog.buttons)
	{
		dialog.icons = icons;
		dialog.dark = dark;
	}
	let window = dialog.frame.handle;
	// SAFETY: 同一 UI スレッドに届いたメッセージの宛先と所有中の親子関係を調べる。
	if msg.hwnd != window && unsafe { wm::IsChild(window, msg.hwnd) } == 0 {
		return Ok(false);
	}
	// メイン画面のコピー処理へ同じドロップを二重配送しない。
	if msg.message == wm::WM_DROPFILES {
		let files = drag_copy::Files(msg.wParam as _);
		// 受信失敗時や登録失敗時は既存の項目で一括処理を開始しない。
		if !closing && files.paths().is_none_or(|paths| dialog.add(paths).is_err()) {
			dialog.refresh(labels.basket_drop_failed)?;
		}
		return Ok(true);
	}
	let down = msg.message == wm::WM_KEYDOWN;
	// Del は登録解除専用とし、主一覧の削除や完全削除の処理には渡さない。
	let action = match msg.message {
		frame::COMMAND => Some(msg.wParam),
		wm::WM_KEYDOWN if msg.wParam == usize::from(kb::VK_ESCAPE) => Some(CLOSE),
		wm::WM_KEYDOWN if msg.wParam == usize::from(kb::VK_DELETE) => Some(REMOVE),
		wm::WM_KEYDOWN => ui
			.bindings
			.command(keys::pressed(msg.wParam))
			.filter(|id| matches!(*id, SELECT_ALL | COPY | CUT)),
		_ => None,
	};
	// ボタンとキーは共通の登録・実行経路を使う。
	if let Some(id) = action {
		// 閉じてもアプリの終了までは登録を維持する。
		if id == CLOSE {
			// SAFETY: 所有中の画面を非表示にするだけで、子やフォントを解放しない。
			unsafe { wm::ShowWindow(window, wm::SW_HIDE) };
		// 長押しや終了待ちから二回目のジョブを開始しない。
		} else if !closing
			&& (!down || msg.lParam & (1 << 30) == 0)
			&& dialog.command(ui, jobs, id).is_err()
		{
			dialog.refresh(labels.basket_failed)?;
		}
		return Ok(true);
	}
	// SAFETY: 子の有効期間内に所有する画面のメッセージだけを一度配送する。
	unsafe {
		// Tab と Enter は標準ボタンの移動・実行に使い、他のキーは一覧で処理する。
		if !(down
			&& matches!(msg.wParam as u16, kb::VK_TAB | kb::VK_RETURN)
			&& wm::IsDialogMessageW(window, msg) != 0)
		{
			wm::TranslateMessage(msg);
			wm::DispatchMessageW(msg);
		}
	}
	Ok(true)
}

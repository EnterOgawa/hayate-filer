//------------------------------------------------------------------------------
/*!
 * - ファイル: archive_dialog.rs
 * - 概要: 書庫内のパスを仮想一覧に表示し、選択項目の閲覧とコピーを行います。
 * - バージョン: 01.08.00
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
 */

mod images;
mod paint;
mod preview;
pub(super) use preview::Previews;
mod tree;

use super::{
	Screen,
	archive::{self, Member},
	file_job::{Jobs, Request},
	frame, keys, status, wide, workset_dialog,
};
use crate::shortcuts::{COPY, SELECT_ALL};
use std::{
	cell::RefCell,
	fs, io,
	path::{Path, PathBuf},
	sync::mpsc,
};
use windows_sys::Win32::{
	Foundation::{HWND, POINT},
	System::{DataExchange, SystemServices::SS_NOPREFIX},
	UI::{Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
};

/// 書庫の仮想一覧。通常ペインの通知番号とは分けます。
pub(super) const LIST: usize = 1070;
const COPY_BUTTON: usize = 1071;
const CLOSE: usize = 2;
const NOTICE: usize = 1072;

/// 選択項目を展開した、一操作専用の作業領域です。
struct Stage {
	/// この操作だけが作成した一時フォルダです。
	path: PathBuf,
	/// 終了後も貼り付け先から参照できるように残すかを示します。
	preserve: bool,
}

impl Drop for Stage {
	//------------------------------------------------------------------------------
	/** 排他的に確保した作業領域だけを解放します。使用中なら OS の一時領域に残します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// 貼り付け元として保持する必要がなくなれば作業領域を回収する
		if !self.preserve {
			let _ = fs::remove_dir_all(&self.path);
		}
	}
}

/// クリップボードが参照する実体を、別の内容に置き換わるまで保持します。
#[derive(Default)]
pub(super) struct Clipboard {
	/// このワーカーが作成した領域と OLE 所有者のハンドル値です。
	current: Option<(Stage, usize)>,
}

impl Clipboard {
	//------------------------------------------------------------------------------
	/** STA で選択した項目だけを展開します。同じ親なら項目自身を、それ以外は上位階層を含めて登録します。 */
	//------------------------------------------------------------------------------
	pub(super) fn copy(&mut self, source: &Path, members: &[Member]) -> io::Result<()> {
		let unique = std::time::SystemTime::now()
			.duration_since(std::time::UNIX_EPOCH)
			.unwrap_or_default()
			.as_nanos();
		let root =
			std::env::temp_dir().join(format!("HayateFiler-copy-{}-{unique}", std::process::id()));
		fs::create_dir(&root)?;
		let stage = Stage {
			path: root,
			preserve: false,
		};
		archive::copy_members(source, members, &stage.path)?;
		let first = Path::new(&members[0].name)
			.parent()
			.ok_or(io::ErrorKind::InvalidInput)?;
		// 選択した階層を保つため出力の基準位置を決める
		let parent = if members
			.iter()
			.all(|m| Path::new(&m.name).parent() == Some(first))
		{
			stage.path.join(first)
		} else {
			stage.path.clone()
		};
		let paths = fs::read_dir(parent)?
			.map(|e| e.map(|item| item.path()))
			.collect::<io::Result<Vec<_>>>()?;
		// 空の選択でクリップボードを置き換えない
		if paths.is_empty() {
			return Err(io::ErrorKind::InvalidData.into());
		}
		// SAFETY: 変更通番と所有者は照合用の値だけを取得する。
		let before = unsafe { DataExchange::GetClipboardSequenceNumber() };
		super::shell_menu::invoke(&paths, super::shell_menu::Action::Copy, POINT::default())?;
		// SAFETY: 同じ STA の同期コピー直後に OS が保持する値を参照する。
		let (after, owner) = unsafe {
			(
				DataExchange::GetClipboardSequenceNumber(),
				DataExchange::GetClipboardOwner(),
			)
		};
		// 内容が更新されて所有者が確定したことを確認する
		if before == after || owner.is_null() {
			return Err(io::ErrorKind::PermissionDenied.into());
		}
		self.current = Some((stage, owner as usize));
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** STA の待機中に所有者が交代した場合だけ、使用済みの作業領域を解放します。 */
	//------------------------------------------------------------------------------
	pub(super) fn collect(&mut self) {
		// 前回のコピーがまだ有効か所有者を比較する
		if let Some((_, owner)) = &self.current {
			// SAFETY: 借用ハンドルを比較するだけで操作・解放しない。
			let current = unsafe { DataExchange::GetClipboardOwner() } as usize;
			// 他のアプリが内容を更新したら前回の展開先を手放す
			if current != 0 && *owner != current {
				self.current = None;
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 終了後も貼り付けられるよう、参照中の実体を Windows の一時領域に残します。 */
	//------------------------------------------------------------------------------
	pub(super) fn finish(&mut self) {
		self.collect();
		// 終了後の貼り付けに必要な作業領域を残す
		if let Some((mut stage, _)) = self.current.take() {
			stage.preserve = true;
		}
	}
}

thread_local! {
	/// 同一 UI スレッドの書庫一覧が借用する読み取り専用の行です。
	static ROWS: RefCell<tree::Tree> = RefCell::default();
}

//------------------------------------------------------------------------------
/**
 * 書庫一覧から要求された画像番号、末尾名、サイズを返します。範囲外なら出力しません。
 *
 * # Safety
 *
 * UI スレッドの LVN_GETDISPINFOW 通知中に呼び出します。文字列を要求する項目は、
 * 指定文字数を書き込めるバッファを渡します。
 */
//------------------------------------------------------------------------------
pub(super) unsafe fn display(item: &mut cc::LVITEMW) {
	ROWS.with_borrow(|rows| {
		// 再配置で消えた行に旧情報を返さない
		let row = item.iItem as usize;
		let Some(member) = rows.get(row) else {
			return;
		};
		// 先頭列の画像は通知からも取得可能にする。
		if item.mask & cc::LVIF_IMAGE != 0 && item.iSubItem == 0 {
			item.iImage = images::index(member, rows.expanded(row));
		}
		// 文字列を要求しない通知や無効な転送先では画像番号だけを返す。
		if item.mask & cc::LVIF_TEXT == 0 || item.pszText.is_null() || item.cchTextMax <= 0 {
			return;
		}
		let value = match (item.iSubItem, member.directory) {
			(0, _) => member
				.name
				.rsplit('/')
				.next()
				.unwrap_or_default()
				.to_owned(),
			(_, true) => String::new(),
			_ => format!("{} B", member.size),
		};
		let mut text = wide(&value);
		let len = text.len().min(item.cchTextMax as usize);
		text[len - 1] = 0;
		// SAFETY: 通知元が指定した文字数以内の終端付きデータを別バッファから転送する。
		unsafe {
			std::ptr::copy_nonoverlapping(text.as_ptr(), item.pszText, len);
		}
	});
}

//------------------------------------------------------------------------------
/** UI スレッドで選択されたメンバーを確定します。元の一覧は変更しません。 */
//------------------------------------------------------------------------------
fn selection(list: HWND) -> Vec<Member> {
	let mut result = Vec::new();
	let mut row = usize::MAX;
	// 選択行を順にたどり、次の行がなくなれば終了する
	loop {
		// SAFETY: 同一 UI スレッドの一覧から表示行を順に取得する。
		row =
			unsafe { wm::SendMessageW(list, cc::LVM_GETNEXTITEM, row, cc::LVNI_SELECTED as isize) }
				as usize;
		// 一覧と書庫の対応が失われた位置で収集を終える
		let Some(member) = ROWS.with_borrow(|rows| rows.get(row).cloned()) else {
			break;
		};
		result.push(member);
	}
	result
}

/// 主画面から独立した書庫の表示状態です。読込先とパスワードはこの画面だけが保持します。
pub(super) struct Dialog {
	/// 子コントロールと専用の表示フォントを所有します。
	frame: frame::Frame,
	/// 書庫の仮想一覧です。
	list: HWND,
	/// 処理結果の表示欄です。
	notice: HWND,
	/// コピー操作のボタンです。
	copy: HWND,
	/// 主画面で移動しても変えない書庫のパスです。
	path: PathBuf,
	/// 読み込み中だけ結果を受信します。
	loading: Option<mpsc::Receiver<io::Result<tree::Tree>>>,
	/// 画面の生存中だけ対応するシェルの画像取得結果を受信します。
	images: Option<images::Loader>,
	/// 一時閲覧の対象と専用の受信口です。
	opening: Option<preview::Pending>,
	/// 閲覧中の書庫でのみ利用する入力です。
	secret: Option<archive::Secret>,
	/// 共有ジョブがこの画面からのコピーを受理した場合だけ真です。
	pub(super) copying: bool,
}

impl Drop for Dialog {
	//------------------------------------------------------------------------------
	/** UI スレッドで仮想一覧と借用画像の情報を解放します。受理済みのコピーには独立した選択項目が残ります。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		ROWS.take();
		images::clear();
	}
}

//------------------------------------------------------------------------------
/** 一覧の描画通知を受けた UI スレッドで、表示中の行だけを描きます。 */
//------------------------------------------------------------------------------
pub(super) fn draw(draw: &cc::NMLVCUSTOMDRAW) -> isize {
	paint::draw(draw)
}

impl Dialog {
	//------------------------------------------------------------------------------
	/** この画面を登録後、UI スレッドで主画面のツリーから種類別の小画像を借用します。 */
	//------------------------------------------------------------------------------
	pub(super) fn attach_icons(&self, tree: HWND) {
		images::attach_stock(self.list, tree);
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで生存中の通知欄を更新します。表示失敗でもジョブの成否は変えません。 */
	//------------------------------------------------------------------------------
	fn tell(&self, text: &str) {
		// SAFETY: 同じ画面が所有するコントロールに同期呼び出しの間だけ文字列を貸す。
		unsafe {
			wm::SetWindowTextW(self.notice, wide(text).as_ptr());
		}
	}

	//------------------------------------------------------------------------------
	/** ワーカーの結果を一度だけ通知し、一覧の選択とスクロール位置を保ちます。 */
	//------------------------------------------------------------------------------
	pub(super) fn complete(&mut self, result: io::Result<()>, t: &crate::language::Labels) {
		self.copying = false;
		// SAFETY: 同じ UI スレッドで所有中のボタンを有効にする。
		unsafe {
			kb::EnableWindow(self.copy, 1);
		}
		self.tell(match result {
			Ok(()) => t.context_copied,
			Err(e) if e.kind() == io::ErrorKind::PermissionDenied => t.context_denied,
			Err(_) => t.context_error,
		});
	}

	//------------------------------------------------------------------------------
	/** 選択した内部項目だけをコピーします。別の操作が進行中なら依頼も選択も変更しません。 */
	//------------------------------------------------------------------------------
	fn start_copy(
		&mut self,
		jobs: &mut Jobs,
		zip: crate::zip_settings::ZipSettings,
		t: &crate::language::Labels,
	) {
		// 実行中の操作と書庫の展開を重ねない
		if jobs.busy() || self.opening.is_some() {
			self.tell(t.context_busy);
			return;
		}
		let members = selection(self.list);
		// 対象がなければ展開ジョブを開始しない
		if members.is_empty() {
			self.tell(t.archive_empty);
			return;
		}
		let request = Request {
			id: COPY,
			paths: vec![self.path.clone()],
			point: POINT::default(),
			zip,
			members,
			sequence: 0,
		};
		// 受付成功後にだけコピー中の操作制限を適用する
		if jobs.protected(request, self.secret.clone()) {
			self.copying = true;
			// SAFETY: 自分の画面で開始した操作に限って一覧へ入力を戻す。
			unsafe {
				kb::SetFocus(self.list);
				kb::EnableWindow(self.copy, 0);
			}
			self.tell(t.context_busy);
		} else {
			self.tell(t.context_error);
		}
	}
}

//------------------------------------------------------------------------------
/** ワーカーにパスを複製して渡します。画面を閉じた場合は応答を破棄し、読み取り終了を待ちません。 */
//------------------------------------------------------------------------------
fn load(
	source: PathBuf,
	key: Option<archive::Secret>,
) -> io::Result<mpsc::Receiver<io::Result<tree::Tree>>> {
	let (tx, rx) = mpsc::sync_channel(1);
	std::thread::Builder::new().spawn(move || {
		let result = match key {
			Some(value) => archive::with_password(&value, || archive::contents(&source)),
			None => archive::contents(&source),
		};
		let _ = tx.send(result.map(tree::Tree::new));
	})?;
	Ok(rx)
}

//------------------------------------------------------------------------------
/** 主画面を有効に保ったまま書庫を開きます。生成に失敗した場合は既存の画面を残します。 */
//------------------------------------------------------------------------------
pub(super) fn open(ui: &mut Screen, path: &Path) -> io::Result<()> {
	// 同じ書庫の再表示では開いている画面を再利用する
	if let Some(dialog) = &ui.archive
		&& dialog.path == path
		&& (dialog.loading.is_some() || ROWS.with_borrow(|rows| rows.len() != 0))
	{
		// SAFETY: 開いている同一の画面を再利用し、選択を変えずに復元する。
		unsafe {
			wm::ShowWindow(dialog.frame.handle, wm::SW_RESTORE);
			wm::SetForegroundWindow(dialog.frame.handle);
			kb::SetFocus(dialog.list);
		}
		return Ok(());
	}
	match create(ui, path) {
		Ok(dialog) => {
			// 旧画面のキャッシュを解放した後に新しい一覧へ種類別の画像を設定する。
			ui.archive = None;
			ui.archive.insert(dialog).attach_icons(ui.tree);
			Ok(())
		}
		Err(_) => status::notice(ui, ui.layout.language.labels().archive_failed),
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで専用の枠と子を作成し、非同期読み込みを始めます。失敗時は枠が子も回収します。 */
//------------------------------------------------------------------------------
fn create(ui: &Screen, path: &Path) -> io::Result<Dialog> {
	let t = ui.layout.language.labels();
	let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
	let title = format!(
		"{} — {} — {}",
		t.archive_title,
		name.to_string_lossy(),
		crate::TITLE
	);
	let units = ui.frame.px.max(12);
	let scale = |v: i32| v * units / 12;
	let frame = frame::popup(
		&ui.frame,
		"HayateFiler.Archive",
		&title,
		scale(590),
		scale(370),
	)?;
	let place = |class, text: &str, style, id, (x, y, w, h)| -> io::Result<HWND> {
		let control = frame::child(&frame, class, text, style, id)?;
		super::view::place(control, scale(x), scale(y), scale(w), scale(h))?;
		Ok(control)
	};
	let list = place(
		cc::WC_LISTVIEWW,
		"",
		wm::WS_BORDER
			| wm::WS_TABSTOP
			| cc::LVS_SHAREIMAGELISTS
			| cc::LVS_REPORT
			| cc::LVS_OWNERDATA
			| cc::LVS_SHOWSELALWAYS
			| cc::LVS_NOSORTHEADER,
		LIST,
		(10, 10, 570, 315),
	)?;
	let notice = place(
		windows_sys::core::w!("STATIC"),
		t.archive_loading,
		SS_NOPREFIX,
		NOTICE,
		(12, 339, 355, 22),
	)?;
	let copy_label = ui.bindings.get(COPY).map_or_else(
		|| t.archive_copy.to_owned(),
		|key| format!("{} ({})", t.archive_copy, key.label()),
	);
	let copy = place(
		windows_sys::core::w!("BUTTON"),
		&copy_label,
		wm::WS_TABSTOP,
		COPY_BUTTON,
		(370, 334, 118, 26),
	)?;
	place(
		windows_sys::core::w!("BUTTON"),
		t.archive_close,
		wm::WS_TABSTOP,
		CLOSE,
		(494, 334, 86, 26),
	)?;
	let style = cc::LVS_EX_FULLROWSELECT | cc::LVS_EX_DOUBLEBUFFER;
	// SAFETY: 親が所有する初期化中の子に数値のみを同期送信する。
	unsafe {
		wm::SendMessageW(
			list,
			cc::LVM_SETEXTENDEDLISTVIEWSTYLE,
			style as usize,
			style as isize,
		);
		kb::EnableWindow(copy, 0);
	}
	// パスとサイズの各列に幅と配置を設定する
	for (i, (label, width, fmt)) in [
		(t.archive_path, 430, cc::LVCFMT_LEFT),
		(t.size, 112, cc::LVCFMT_RIGHT),
	]
	.into_iter()
	.enumerate()
	{
		let mut text = wide(label);
		let column = cc::LVCOLUMNW {
			mask: cc::LVCF_TEXT | cc::LVCF_FMT | cc::LVCF_WIDTH,
			pszText: text.as_mut_ptr(),
			fmt,
			cx: width * units / 12,
			..Default::default()
		};
		// SAFETY: 一覧は同期呼び出し中に列名を複製する。
		if unsafe { wm::SendMessageW(list, cc::LVM_INSERTCOLUMNW, i, &raw const column as isize) }
			< 0
		{
			return Err(io::Error::last_os_error());
		}
	}

	let loading = Some(load(path.to_owned(), None)?);
	// SAFETY: 生存中の所有画面と一覧を UI スレッドで初回表示する。
	unsafe {
		wm::ShowWindow(frame.handle, wm::SW_SHOW);
		kb::SetFocus(list);
	}
	Ok(Dialog {
		frame,
		list,
		copy,
		notice,
		path: path.to_owned(),
		loading,
		images: images::Loader::start(),
		secret: None,
		opening: None,
		copying: false,
	})
}

//------------------------------------------------------------------------------
/** 主画面のタイマーで現在の書庫と可視行の画像を更新します。読込失敗時は空の一覧にし、入力取消時は閉じます。 */
//------------------------------------------------------------------------------
pub(super) fn poll(ui: &mut Screen) {
	// 画面を閉じた後に結果を反映しない
	let Some(dialog) = ui.archive.as_mut() else {
		return;
	};
	// 画像取得に失敗した画面は種類別画像を維持する。
	if let Some(images) = &dialog.images {
		images.poll(dialog.list);
	}
	// 読込待ちのときだけ通知を確認する
	let Some(rx) = dialog.loading.as_ref() else {
		return;
	};
	let response = match rx.try_recv() {
		Ok(value) => value,
		Err(mpsc::TryRecvError::Empty) => return,
		Err(mpsc::TryRecvError::Disconnected) => Err(io::ErrorKind::BrokenPipe.into()),
	};
	dialog.loading = None;
	let t = ui.layout.language.labels();
	let rows = match response {
		Ok(rows) => rows,
		Err(error) if archive::needs_password(&error) => {
			let name = dialog
				.path
				.file_name()
				.unwrap_or_default()
				.to_string_lossy()
				.into_owned();
			let owner = dialog.frame.handle;
			let retry = dialog.secret.take().is_some();
			let key = workset_dialog::archive_password(ui, owner, &name, None, retry);
			// 再入力中に閉じた画面への再試行を防ぐ
			let Some(dialog) = ui.archive.as_mut() else {
				return;
			};
			match key {
				Ok(Some(key)) => {
					// 再読込を開始できたときだけ今回の認証情報を保持する
					if let Ok(rx) = load(dialog.path.clone(), Some(key.clone())) {
						dialog.secret = Some(key);
						dialog.loading = Some(rx);
					} else {
						dialog.tell(t.archive_failed);
					}
				}
				Ok(None) => ui.archive = None,
				Err(_) => dialog.tell(t.archive_failed),
			}
			return;
		}
		Err(_) => {
			dialog.secret = None;
			dialog.tell(t.archive_failed);
			return;
		}
	};
	let count = rows.len();
	ROWS.replace(rows);
	// SAFETY: 同期描画の参照元を登録後に件数を設定し、主画面の入力先には触れない。
	unsafe {
		wm::SendMessageW(dialog.list, cc::LVM_SETITEMCOUNT, count, 0);
		kb::EnableWindow(dialog.copy, i32::from(count > 0));
	}
	dialog.tell(&t.archive_items.replace("{count}", &count.to_string()));
}

//------------------------------------------------------------------------------
/** 書庫画面に宛てた入力だけを処理します。終了待ちでは新しい閲覧やコピーを開始しません。 */
//------------------------------------------------------------------------------
pub(super) fn input(ui: &mut Screen, jobs: &mut Jobs, msg: &wm::MSG, closing: bool) -> bool {
	// 書庫画面がなければ主画面の通常処理に戻す
	let Some(dialog) = ui.archive.as_ref() else {
		return false;
	};
	let handle = dialog.frame.handle;
	// SAFETY: 所有中の枠に属する入力かだけを同期確認する。
	if msg.hwnd != handle && unsafe { wm::IsChild(handle, msg.hwnd) } == 0 {
		return false;
	}
	let list = dialog.list;
	// 展開操作を処理済みのキーは再配送しない
	let mut open = None;
	if msg.hwnd == list && tree_input(list, msg, &mut open) {
		if !closing
			&& let Some(member) = open
			&& let Some(dialog) = ui.archive.as_mut()
		{
			preview::start(dialog, member, ui.layout.language.labels());
		}
		return true;
	}
	let key = msg.message == wm::WM_KEYDOWN;
	// ボタンとキーから同じ操作番号を取得する
	let command = if msg.message == frame::COMMAND {
		msg.wParam & 0xffff
	// フォーカス位置によらず Esc で閉じる
	} else if key && msg.wParam == usize::from(kb::VK_ESCAPE) {
		CLOSE
	// 一覧のキー割り当てを他の入力欄に適用しない
	} else if key && msg.hwnd == list {
		match ui.bindings.command(keys::pressed(msg.wParam)) {
			Some(COPY) => COPY_BUTTON,
			Some(SELECT_ALL) => SELECT_ALL,
			_ => 0,
		}
	} else {
		0
	};

	match command {
		CLOSE => ui.archive = None,
		COPY_BUTTON => {
			// 終了処理中はクリップボードの新規作成を止める
			if !closing && let Some(dialog) = ui.archive.as_mut() {
				dialog.start_copy(jobs, ui.zip, ui.layout.language.labels());
			}
		}
		SELECT_ALL => {
			let item = cc::LVITEMW {
				state: cc::LVIS_SELECTED,
				stateMask: cc::LVIS_SELECTED,
				..Default::default()
			};
			// SAFETY: 一覧への同期送信中は item が有効。
			unsafe {
				wm::SendMessageW(
					list,
					cc::LVM_SETITEMSTATE,
					usize::MAX,
					&raw const item as isize,
				);
			}
		}

		_ => {
			// SAFETY: 自分の画面の未処理通知だけを標準処理へ一度渡す。
			unsafe {
				// 標準のダイアログ操作で消費しなかった入力だけを配送する
				if wm::IsDialogMessageW(handle, msg) == 0 {
					wm::TranslateMessage(msg);
					wm::DispatchMessageW(msg);
				}
			}
		}
	}
	true
}

//------------------------------------------------------------------------------
/** 一覧で指定した状態を持つ次の表示行を取得し、該当なしなら None を返します。 */
//------------------------------------------------------------------------------
fn next_row(list: HWND, after: usize, state: u32) -> Option<usize> {
	// SAFETY: UI スレッド上の一覧に数値だけを同期送信する。
	usize::try_from(unsafe { wm::SendMessageW(list, cc::LVM_GETNEXTITEM, after, state as isize) })
		.ok()
}

//------------------------------------------------------------------------------
/** 開閉前の項目番号を基準に、表示の残る選択だけを復元して操作した行にフォーカスを置きます。 */
//------------------------------------------------------------------------------
fn toggle(list: HWND, row: usize) {
	let mut selected = Vec::new();
	let mut next = usize::MAX;
	// 選択行が尽きるまで展開前の項目番号を集める
	while let Some(at) = next_row(list, next, cc::LVNI_SELECTED) {
		// 表示行から実際の書庫項目へ戻せたものだけ残す
		if let Some(index) = ROWS.with_borrow(|tree| tree.index(at)) {
			selected.push(index);
		}
		next = at;
	}
	// 開閉できない行では表示件数を変更しない
	let Some(count) = ROWS.with_borrow_mut(|tree| tree.toggle(row).then(|| tree.len())) else {
		return;
	};
	// SAFETY: 可視行の組み替えが済んでから同一スレッドの一覧を更新する。再描画停止中に終了しない。
	unsafe {
		wm::SendMessageW(list, wm::WM_SETREDRAW, 0, 0);
		let _ = super::context::select(list, usize::MAX, 0);
		wm::SendMessageW(
			list,
			cc::LVM_SETITEMCOUNT,
			count,
			cc::LVSICF_NOSCROLL as isize,
		);
		// 別の枝を開くだけでフォルダ全体をコピー対象に追加しない。
		let mut restored = false;
		let mut selected_here = false;
		// 開閉前に選択した項目を新しい行番号で復元する
		for index in selected {
			// 折り畳みで隠れた項目には選択を付けない
			if let Some(at) = ROWS.with_borrow(|tree| tree.row(index)) {
				restored = true;
				selected_here |= at == row;
				let _ = super::context::select(list, at, cc::LVIS_SELECTED);
			}
		}
		// 他の選択を復元できたら操作行にはフォーカスだけを戻す
		let state = if restored && !selected_here {
			cc::LVIS_FOCUSED
		} else {
			cc::LVIS_SELECTED | cc::LVIS_FOCUSED
		};
		let _ = super::context::select(list, row, state);
		wm::SendMessageW(list, cc::LVM_SETSELECTIONMARK, 0, row as isize);
		wm::SendMessageW(list, wm::WM_SETREDRAW, 1, 0);
		wm::SendMessageW(list, cc::LVM_ENSUREVISIBLE, row, 0);
		wm::SendMessageW(
			list,
			cc::LVM_REDRAWITEMS,
			0,
			count.saturating_sub(1) as isize,
		);
		kb::SetFocus(list);
	}
}

//------------------------------------------------------------------------------
/** 左右キーで親や先頭の子に移動し、一覧の選択と表示範囲を合わせます。 */
//------------------------------------------------------------------------------
fn focus_row(list: HWND, row: usize) {
	let _ = super::context::select(list, usize::MAX, 0);
	let _ = super::context::select(list, row, cc::LVIS_SELECTED | cc::LVIS_FOCUSED);
	// SAFETY: UI スレッド上の一覧に確認済みの行番号だけを同期送信する。
	unsafe {
		wm::SendMessageW(list, cc::LVM_SETSELECTIONMARK, 0, row as isize);
		wm::SendMessageW(list, cc::LVM_ENSUREVISIBLE, row, 0);
	}
}

//------------------------------------------------------------------------------
/** 表示行の開閉と親子間移動を処理し、閲覧操作時だけ対象を `open` に返します。未処理なら偽を返します。 */
//------------------------------------------------------------------------------
fn tree_input(list: HWND, msg: &wm::MSG, open: &mut Option<Member>) -> bool {
	match msg.message {
		wm::WM_KEYDOWN
			if matches!(
				msg.wParam as u16,
				kb::VK_LEFT | kb::VK_RIGHT | kb::VK_RETURN
			) =>
		{
			// 基準になる行がなければ方向キーを奪わない
			let Some(row) = next_row(list, usize::MAX, cc::LVNI_FOCUSED) else {
				return false;
			};
			let (expanded, parent) =
				ROWS.with_borrow(|tree| (tree.expanded(row), tree.parent(row)));
			match (msg.wParam as u16, expanded) {
				(kb::VK_RIGHT, Some(true)) => focus_row(list, row + 1),
				(kb::VK_LEFT, Some(true)) | (kb::VK_RIGHT, Some(false)) => toggle(list, row),
				(kb::VK_LEFT, _) => {
					// 折り畳む枝がない場合は親へ戻る
					if let Some(at) = parent {
						focus_row(list, at)
					} else {
						return false;
					}
				}
				(kb::VK_RETURN, None) => {
					if msg.lParam & (1 << 30) == 0 {
						*open = ROWS
							.with_borrow(|tree| tree.get(row).filter(|m| !m.directory).cloned());
					}
				}
				(kb::VK_RETURN, Some(_)) => {
					// キーの自動反復で開閉が繰り返されるのを防ぐ
					if msg.lParam & (1 << 30) == 0 {
						toggle(list, row);
					}
				}
				_ => return false,
			}
			true
		}
		wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK => {
			let point = POINT {
				x: msg.lParam as i16 as i32,
				y: (msg.lParam >> 16) as i16 as i32,
			};
			let mut hit = cc::LVHITTESTINFO {
				pt: point,
				..Default::default()
			};
			// SAFETY: 呼び出し中だけ書き込み可能な座標と結果の領域を貸す。
			let index =
				unsafe { wm::SendMessageW(list, cc::LVM_SUBITEMHITTEST, 0, &raw mut hit as isize) };
			// 空欄へのクリックを行操作から除く
			let Ok(row) = usize::try_from(index) else {
				return false;
			};
			// 子がない項目には開閉領域を設けない
			let Some(depth) = ROWS.with_borrow(|tree| tree.expanded(row).map(|_| tree.depth(row)))
			else {
				if msg.message == wm::WM_LBUTTONDBLCLK {
					*open =
						ROWS.with_borrow(|tree| tree.get(row).filter(|m| !m.directory).cloned());
					return open.is_some();
				}
				return false;
			};
			let on_box = paint::toggle_rect(list, row, depth).is_some_and(|r| {
				(r.left..r.right).contains(&point.x) && (r.top..r.bottom).contains(&point.y)
			});
			// 開閉ボタンで二度目のクリックを重ねて処理しない
			if on_box && msg.message == wm::WM_LBUTTONDBLCLK {
				return true;
			}
			// ボタン以外はダブルクリックに限って枝を開閉する
			if on_box || msg.message == wm::WM_LBUTTONDBLCLK {
				toggle(list, row);
				return true;
			}
			false
		}
		_ => false,
	}
}

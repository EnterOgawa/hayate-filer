//------------------------------------------------------------------------------
/*!
 * - ファイル: context.rs
 * - 概要: ファイル一覧の右クリックとキー操作を同じ選択対象に適用します
 * - バージョン: 01.35.00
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

use super::{
	Pane, RENAME, Screen, archive, compare,
	file_job::{self, Jobs, Request},
	frame, status, view, wide,
};
use crate::shortcuts::{COMPARE, COPY, CUT, Key, PASTE, RECYCLE, SELECT_ALL};
use std::{
	io,
	path::{Path, PathBuf},
	ptr::null,
};
use windows_sys::Win32::{
	Foundation::{HWND, POINT, RECT},
	Graphics::Gdi,
	System::DataExchange,
	UI::{Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
};

/// 空欄で作成するフォルダーと文書の操作番号
const NEW_FOLDER: usize = 68;
const NEW_TEXT: usize = 69;
/// 一件目を比較用に登録するか、登録済みの項目と比較します
const QUEUE_COMPARE: usize = 501;
/// 比較用の登録だけを取り消します
const CLEAR_COMPARE: usize = 502;
/// ファイル一覧から SHA-256 を計算します
const HASH: usize = 70;
/// ローカルのフォルダを別の場所に退避する操作です
const OFFLOAD: usize = 508;
const GALLERY: usize = 77;
const COPY_PATH: usize = 74;
/// ファイル名の先頭にローカル日付を付けるメニュー番号です
const ADD_DATE: usize = 79;
/// 直前の一括改名を取り消すメニュー操作です
const UNDO_BATCH: usize = 95;
const ZIP_PASSWORD: usize = 75;
const SEVEN_PASSWORD: usize = 76;

/// ポップアップは作成した UI スレッド上でメニューを閉じた後に破棄します
struct Popup(
	/// CreatePopupMenu から受け取った有効なメニューハンドル
	wm::HMENU,
);
impl Drop for Popup {
	//------------------------------------------------------------------------------
	/** Windows が追跡を終えたメニューを同じ UI スレッドで破棄します */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 所有権を移していないメニューを一度だけ解放する
		unsafe {
			wm::DestroyMenu(self.0);
		}
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで子メニューを構築し、追加に成功した場合だけ親へ所有権を移します */
//------------------------------------------------------------------------------
fn submenu(
	menu: &Popup,
	label: &str,
	fill: impl FnOnce(&Popup) -> io::Result<()>,
) -> io::Result<()> {
	// SAFETY: UI スレッドで作成したメニューを成功時のみ所有する
	let handle = unsafe { wm::CreatePopupMenu() };
	// メニューを確保できなければ子項目を組み立てない
	if handle.is_null() {
		return Err(io::Error::last_os_error());
	}
	let child = Popup(handle);
	fill(&child)?;
	// SAFETY: 親と子は有効で、ラベルは同期呼び出し中に複製される
	frame::check(unsafe {
		wm::AppendMenuW(menu.0, wm::MF_POPUP, child.0 as usize, wide(label).as_ptr())
	})?;
	std::mem::forget(child);
	Ok(())
}

//------------------------------------------------------------------------------
/** 共有メニューに形式一覧を追加します。単一ストリームはファイル一件だけに表示し、追加失敗時は子を破棄します */
//------------------------------------------------------------------------------
fn compression(menu: &Popup, label: &str, protected: &str, one_file: bool) -> io::Result<()> {
	submenu(menu, label, |child| {
		let mut streams = false;
		// 作成可能な拡張子をコマンド番号に対応させる
		for (i, &ext) in archive::WRITABLE.iter().enumerate() {
			// 単一ストリームの形式だけに選択制限を適用する
			if archive::single(ext) {
				// 複数項目やフォルダでは選べない形式を省く
				if !one_file {
					continue;
				}
				// 単一ファイル用の先頭に一度だけ区切りを入れる
				if !streams {
					// SAFETY: 所有中のサブメニューに文字列なしの区切りを追加する
					frame::check(unsafe { wm::AppendMenuW(child.0, wm::MF_SEPARATOR, 0, null()) })?;
					streams = true;
				}
			}
			let title = match ext {
				"zip" => "&ZIP".into(),
				"7z" => "&7z".into(),
				"tar" => "&TAR".into(),
				"tgz" => "T&GZ".into(),
				"gz" => "GZIP (.gz)".into(),
				"bz2" => "BZIP2 (.bz2)".into(),
				"zst" => "Zstandard (.zst)".into(),
				_ => ext.to_ascii_uppercase(),
			};
			// SAFETY: UI スレッド上で同期的にラベルを複製する
			frame::check(unsafe {
				wm::AppendMenuW(
					child.0,
					wm::MF_STRING,
					file_job::COMPRESS + i,
					wide(&title).as_ptr(),
				)
			})?;
		}
		// 保護付き作成をサポートする二形式を並べる
		for (id, ext) in [(ZIP_PASSWORD, "ZIP (&P)"), (SEVEN_PASSWORD, "7z (&S)")] {
			let text = wide(&format!("{ext} ({protected})…"));
			// SAFETY: 子メニューの有効期間内に終端付き文字列を同期で複製させる
			frame::check(unsafe { wm::AppendMenuW(child.0, wm::MF_STRING, id, text.as_ptr()) })?;
		}
		Ok(())
	})
}

//------------------------------------------------------------------------------
/** 一覧の指定行または全行の選択を変更します。無効な行への変更は失敗します */
//------------------------------------------------------------------------------
pub(super) fn select(list: HWND, row: usize, state: u32) -> io::Result<()> {
	let item = cc::LVITEMW {
		state,
		stateMask: cc::LVIS_SELECTED
			// 選択だけを変える場合はフォーカスを維持する
			| if state == cc::LVIS_SELECTED {
				0
			} else {
				cc::LVIS_FOCUSED
			},
		..Default::default()
	};
	// SAFETY: 所有スレッドで一覧に同期送信し、借用した構造体は呼出し終了まで有効
	frame::check(unsafe {
		wm::SendMessageW(list, cc::LVM_SETITEMSTATE, row, &raw const item as isize)
	} as i32)
}

//------------------------------------------------------------------------------
/** マウスでは既存の複数選択を尊重し、空欄では解除します。キー操作では選択行付近の画面座標を返します */
//------------------------------------------------------------------------------
pub(super) fn locate(list: HWND, position: isize) -> io::Result<POINT> {
	// キーボード操作では対象行から表示位置を求める
	if position == -1 {
		let mut rect = RECT::default();
		// SAFETY: 同一スレッドの一覧とローカル矩形を同期照会する
		unsafe {
			let row = wm::SendMessageW(
				list,
				cc::LVM_GETNEXTITEM,
				usize::MAX,
				cc::LVNI_SELECTED as isize,
			);
			// 有効な行がある場合に限り位置を問い合わせる
			if row >= 0 {
				wm::SendMessageW(
					list,
					cc::LVM_GETITEMRECT,
					row as usize,
					&raw mut rect as isize,
				);
			}
			let mut point = POINT {
				x: 16,
				y: rect.bottom.max(28),
			};
			frame::check(Gdi::ClientToScreen(list, &mut point))?;
			return Ok(point);
		}
	}
	let point = POINT {
		x: position as i16 as i32,
		y: (position >> 16) as i16 as i32,
	};
	let mut hit = cc::LVHITTESTINFO {
		pt: point,
		..Default::default()
	};
	// SAFETY: 一覧クライアント座標に変換し、有効な構造体にヒット位置を受け取る
	unsafe {
		frame::check(Gdi::ScreenToClient(list, &mut hit.pt))?;
		let row = wm::SendMessageW(list, cc::LVM_SUBITEMHITTEST, 0, &raw mut hit as isize);
		// 空欄のメニューでは以前の選択を解除する
		if row < 0 {
			select(list, usize::MAX, 0)?;
		// 既に選択中の項目では複数選択を保つ
		} else if wm::SendMessageW(
			list,
			cc::LVM_GETITEMSTATE,
			row as usize,
			cc::LVIS_SELECTED as isize,
		) == 0
		{
			select(list, usize::MAX, 0)?;
			select(list, row as usize, cc::LVIS_SELECTED | cc::LVIS_FOCUSED)?;
		}
	}
	Ok(point)
}

//------------------------------------------------------------------------------
/**
 * 同じペインの選択二件を、与えられた順序で比較対象のパスに変換します
 *
 * # Arguments
 *
 * - `pane`: 選択行と現在のフォルダを持つペイン。本呼出し中だけ借用します
 * - `indices`: 表示順に並んだ、列挙結果に対する添字です
 *
 * # Returns
 *
 * ファイル同士かフォルダ同士なら左、右の順にパスを返します。
 * 添字が無効、件数が二件以外、または種類が異なる場合は `None` です
 *
 * # Notes
 *
 * 一覧を所有する UI スレッドで呼び出します。ファイルアクセスや選択変更は行いません
 */
//------------------------------------------------------------------------------
pub(super) fn comparison_paths(pane: &Pane, indices: &[usize]) -> Option<[PathBuf; 2]> {
	// 比較の左右は一覧で上に表示された項目から順に割り当てる
	let [left, right] = *indices else {
		return None;
	};
	let left = pane.entries.get(left)?;
	let right = pane.entries.get(right)?;
	// 同種の比較に限り、現在のフォルダから操作対象を確定する
	if left.is_dir != right.is_dir {
		return None;
	}
	let folder = &pane.tabs[pane.current].path;
	Some([folder.join(&left.name), folder.join(&right.name)])
}

//------------------------------------------------------------------------------
/**
 * 選択対象と現在のキー設定に応じてコンテキストメニューを表示します
 *
 * # Arguments
 *
 * - `ui`: メニューの所有ウィンドウ、表示言語、キー設定を持つ画面
 * - `point`: メニューを表示するスクリーン座標
 * - `pane`: 選択対象を含むペイン
 * - `indices`: ペインの有効な選択行の添字。空の場合は背景メニューを表示します
 * - `can_compare`: 選択対象で比較を開始できる場合は真です
 *
 * # Returns
 *
 * 選ばれた操作番号を返します。取消はゼロを返します
 *
 * # Errors
 *
 * メニューや項目を作成できない場合はエラーを返します
 *
 * # Notes
 *
 * 比較キューの解除は選択件数によらず表示し、登録や比較は単一選択時に限ります。
 * リモート接続は空欄またはファイルだけの選択時に提示します。
 * 背景メニューの FTP / SFTP 転送とお気に入りの追加は操作したペインの現在のフォルダを対象にします。
 * 対応画像を二件以上選択した場合にサムネイル表示を提示します。
 * 選択された項目がすべて読取対応の書庫の場合に解凍を提示します。
 * UI スレッドで呼び出します。対象ファイルを読み取ったり変更したりしません
 */
//------------------------------------------------------------------------------
fn choose(
	ui: &Screen,
	point: POINT,
	pane: &Pane,
	indices: &[usize],
	can_compare: bool,
) -> io::Result<usize> {
	let t = ui.layout.language.labels();
	// SAFETY: 戻り値が有効な場合だけ所有する
	let handle = unsafe { wm::CreatePopupMenu() };
	// 親メニューの作成に失敗したら組み立てを中断する
	if handle.is_null() {
		return Err(io::Error::last_os_error());
	}
	let menu = Popup(handle);
	let add = |id: usize, label: &str| {
		let text = match ui.bindings.get(id) {
			// フォルダ上の貼り付けは、現在地を宛先とするキー操作とは異なる
			_ if id == PASTE && !indices.is_empty() => label.to_owned(),
			Some(key) => format!("{label}\t{}", key.label()),
			None => label.to_owned(),
		};
		// 操作番号のない項目を区切りとして扱う
		let flags = if id == 0 {
			wm::MF_SEPARATOR
		} else {
			wm::MF_STRING
		};
		// SAFETY: Windows は同期呼び出し中に終端付きラベルをコピーする
		frame::check(unsafe { wm::AppendMenuW(menu.0, flags, id, wide(&text).as_ptr()) })
	};
	// 登録先の名前に含まれる & をメニューのアクセスキーとして扱わせない
	let clear_label = ui.compare_queue.as_ref().map(|left| {
		let name = left.path.file_name().unwrap_or_default().to_string_lossy();
		format!("{}  ({})", t.compare_queue_clear, name.replace('&', "&&"))
	});
	// 選択がない場合は、現在のフォルダーから開始できる操作を表示する
	if indices.is_empty() {
		add(PASTE, t.context_paste)?;
		add(SELECT_ALL, t.context_all)?;
		add(2, t.refresh)?;
		submenu(&menu, t.context_new, |child| {
			// 作成できる項目の種類に合わせて文言を設定する
			for (id, title) in [(NEW_FOLDER, t.create_folder), (NEW_TEXT, t.create_text)] {
				// SAFETY: 子メニューは構築中で、文字列は呼び出し中に複製される
				frame::check(unsafe {
					wm::AppendMenuW(child.0, wm::MF_STRING, id, wide(title).as_ptr())
				})?;
			}
			Ok(())
		})?;
		add(0, "")?;
		add(super::favorite_menu::ADD, t.context_favorite_add)?;
		// 空欄からも登録を解除できるようにする
		if let Some(label) = &clear_label {
			add(CLEAR_COMPARE, label)?;
		}
		frame::append_remote_menu(menu.0, t)?;
		add(file_job::BACKGROUND, t.context_native)?;
	} else {
		add(COPY, t.context_copy)?;
		add(COPY_PATH, t.context_copy_path)?;
		add(CUT, t.context_cut)?;
		// 一件にだけ使える操作を限定する
		if indices.len() == 1 {
			// フォルダを貼り付け先として指定できるようにする
			if pane.entries[indices[0]].is_dir {
				add(PASTE, t.context_paste)?;
				add(OFFLOAD, "フォルダを退避してリンクに置換…")?;
			}
			add(RENAME, t.rename)?;
			// 日付の付加を通常ファイルに限定する
			if !pane.entries[indices[0]].is_dir {
				add(ADD_DATE, t.context_add_date)?;
				// 起動可能な項目にだけ送るメニューを提示する
				if file_job::can_send(Path::new(&pane.entries[indices[0]].name)) {
					submenu(&menu, t.context_send_to, |child| {
						// デスクトップとスタートを別の操作として登録する
						for (id, title) in [
							(file_job::DESKTOP, t.context_desktop),
							(file_job::PIN_START, t.context_pin_start),
						] {
							// SAFETY: 構築中の子メニューが同期呼び出しで表示名を複製する
							frame::check(unsafe {
								wm::AppendMenuW(child.0, wm::MF_STRING, id, wide(title).as_ptr())
							})?;
						}
						Ok(())
					})?;
				}
			}
		} else {
			add(RENAME, t.batch_title)?;
		}
		// 復元可能な改名履歴があるときだけ取り消しを表示する
		if super::operation_history::can_undo(ui) {
			add(
				UNDO_BATCH,
				&format!("{}\tCtrl+Z", super::operation_history::undo_label(ui)),
			)?;
		}
		add(RECYCLE, t.context_recycle)?;
		add(0, "")?;
		compression(
			&menu,
			t.context_compress,
			t.archive_protected,
			indices.len() == 1 && !pane.entries[indices[0]].is_dir,
		)?;
		// 選択全体を解凍できる場合に限り、共通の解凍操作を表示する
		if indices.iter().all(|&i| {
			let entry = &pane.entries[i];
			let path = Path::new(&entry.name);
			!entry.is_dir && archive::readable(path)
		}) {
			add(file_job::EXTRACT, t.context_extract)?;
		}
		add(0, "")?;
		// 二件のファイルまたは二件のフォルダを確定済みの場合だけ提示する
		if indices
			.iter()
			.filter(|&&i| {
				let entry = &pane.entries[i];
				!entry.is_dir && super::viewer::supports(Path::new(&entry.name))
			})
			.nth(1)
			.is_some()
		{
			add(GALLERY, t.gallery_menu)?;
		}
		// 選択中の全項目が PDF の場合だけページ操作を提示する
		if !indices.is_empty()
			&& indices.iter().all(|&i| {
				let entry = &pane.entries[i];
				!entry.is_dir
					&& Path::new(&entry.name)
						.extension()
						.is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
			}) {
			let label = if indices.len() == 1 {
				t.pdf_split
			} else {
				t.pdf_merge
			};
			add(file_job::PDF_PAGES, &format!("{label} (&K)"))?;
		}
		// 比較可能な選択の組み合わせに限って案内する
		if can_compare {
			add(COMPARE, t.compare_title)?;
		}
		// 同じ項目や異種の組では比較を開始せず、解除だけを提示する
		if let Some(right) = compare::Target::single(pane, indices) {
			match &ui.compare_queue {
				None => add(QUEUE_COMPARE, t.compare_queue_add)?,
				Some(left) if left.accepts(&right) => add(QUEUE_COMPARE, t.compare_queue_run)?,
				Some(_) => {}
			}
		}
		// 直接二件を比較する場合も登録を取り消せる
		if let Some(label) = &clear_label {
			add(CLEAR_COMPARE, label)?;
		}
		// フォルダが含まれるときはハッシュ計算を提示しない
		if indices.iter().all(|&i| !pane.entries[i].is_dir) {
			let label = if indices.len() == 1 {
				t.parts_split
			} else {
				t.parts_merge
			};
			add(file_job::PARTS, &format!("{label} (&J)"))?;
			add(HASH, t.hash_menu)?;
			frame::append_remote_menu(menu.0, t)?;
		}
		add(file_job::PROPERTIES, t.context_properties)?;
		add(file_job::NATIVE, t.context_native)?;
	}
	// SAFETY: 選択番号を戻り値で受け取り、再入中は UI 状態をコールバックへ公開しない
	Ok(
		super::theme::menu::track(ui.frame.handle, menu.0, || unsafe {
			wm::TrackPopupMenuEx(
				menu.0,
				wm::TPM_RETURNCMD | wm::TPM_RIGHTBUTTON,
				point.x,
				point.y,
				ui.frame.handle,
				null(),
			)
		}) as usize,
	)
}

/// 一覧の操作を起動した入力と、その入力に必要な値です
pub(super) enum Invocation {
	/// コンテキストメニューを開いて操作を選択します
	Menu {
		/// `WM_CONTEXTMENU` が示す座標（スクリーン画素）。キーボードで開く場合は `-1`
		position: isize,
	},
	/// キー設定で照合済みのショートカットを実行します
	Shortcut {
		/// 照合で得た操作番号
		command: usize,
		/// 照合に使用した仮想キーと修飾状態
		key: Key,
	},
}

//------------------------------------------------------------------------------
/**
 * 一覧から対象を確定し、ショートカットまたはメニューの操作を処理します。
 * ごみ箱への移動では、修飾なしの Delete 以外でアプリの確認画面を表示します
 *
 * # Arguments
 *
 * - `ui`: 一覧、選択、表示言語を所有する画面
 * - `jobs`: 実行中のファイル操作と新規依頼を管理する状態
 * - `drive_jobs`: 変更処理中のプロパティを担当する状態
 * - `list`: 通知を受けた一覧のハンドル。呼出し中だけ借用します
 * - `invocation`: 操作を開始したメニューまたは照合済みのショートカット
 *
 * # Returns
 *
 * 操作や依頼を受け付けた場合、または開始できない理由を表示した場合は `Ok(())` を返します。
 * 取消時や選択が必要な操作で選択がない場合も `Ok(())` を返し、依頼を出しません
 *
 * # Errors
 *
 * メニュー、状態表示などの更新に失敗した場合はエラーを返します。
 * 依頼の受付後に状態表示が失敗した場合、受理した操作はそのまま実行されます
 *
 * # Notes
 *
 * UI スレッドで呼び出します。ファイル操作にはこの呼出しで確定したパスを渡します。
 * リモート接続の操作は、同じ一覧を対象にして転送画面または SSH ターミナルに渡します。
 * 比較キューは操作開始時の単一選択からパスを複製します。メニュー取消時は登録を維持します
 */
//------------------------------------------------------------------------------
pub(super) fn dispatch(
	ui: &mut Screen,
	jobs: &mut Jobs,
	drive_jobs: &mut Jobs,
	list: HWND,
	invocation: Invocation,
) -> io::Result<()> {
	// 非表示の一覧や別のコントロールを操作しない
	let Some(index) = ui.panes[..ui.layout.count]
		.iter()
		.position(|p| p.list == list)
	else {
		return Ok(());
	};
	let t = ui.layout.language.labels();
	jobs.poll(ui)?;
	// 通知先の一覧と表示中の操作先を揃える
	if ui.active != index {
		ui.active = index;
		ui.navigation.cancel();
		view::sync(ui)?;
	}
	status::clear_notice(ui);
	// SAFETY: 表示中の同じスレッドの一覧にフォーカスを戻す
	unsafe {
		kb::SetFocus(list);
	}
	// メニューは表示位置とクリック時の選択を取得し、修飾なしの Delete は操作元を区別する
	let (command, point, skip_recycle_confirmation) = match invocation {
		Invocation::Menu { position } => (None, locate(list, position)?, false),
		Invocation::Shortcut { command, key } => (
			Some(command),
			POINT::default(),
			key.code == kb::VK_DELETE && !(key.ctrl || key.shift || key.alt),
		),
	};
	let pane = &ui.panes[index];
	// 貼り付けや全選択のショートカットは一覧全体を基準にする
	let indices = if matches!(command, Some(PASTE | SELECT_ALL)) {
		Vec::new()
	} else {
		super::list::selected_indices(pane)
	};
	let comparison = match command {
		None | Some(COMPARE) => comparison_paths(pane, &indices),
		_ => None,
	};
	let id = match command {
		Some(id) => id,
		None => choose(ui, point, pane, &indices, comparison.is_some())?,
	};
	match id {
		0 => return Ok(()),
		SELECT_ALL => return select(list, usize::MAX, cc::LVIS_SELECTED),
		PASTE | file_job::BACKGROUND | NEW_FOLDER | NEW_TEXT => {}
		2 | super::favorite_menu::ADD => return super::command(ui, id).map(|_| ()),
		super::FTP => return super::ftp::open(ui),
		super::SSH_TERMINAL => return super::ftp::open_terminal(ui),
		CLEAR_COMPARE => {
			ui.compare_queue = None;
			return Ok(());
		}
		QUEUE_COMPARE => {
			// 操作開始時の選択以外から比較対象を補わない
			if let Some(target) = compare::Target::single(pane, &indices) {
				// 一件目はフォルダを移動した後も左側に保持する
				if ui.compare_queue.is_none() {
					let message = format!("{}  {}", t.compare_queued, target.path.display());
					ui.compare_queue = Some(target);
					return status::notice(ui, &message);
				}
				return compare::queued(ui, target);
			}
			return Ok(());
		}
		COMPARE => return comparison.map_or(Ok(()), |paths| compare::open(ui, paths)),
		_ if indices.is_empty() => return Ok(()),
		COPY_PATH => {
			let folder = &pane.tabs[pane.current].path;
			let text = indices
				.iter()
				.map(|&i| {
					folder
						.join(&pane.entries[i].name)
						.to_string_lossy()
						.into_owned()
				})
				.collect::<Vec<_>>()
				.join("\r\n");
			// パスの書き込み成否に応じて通知を選ぶ
			let message = if super::editor::copy_paths(ui.frame.handle, &text).is_ok() {
				t.context_path_copied
			} else {
				t.context_error
			};
			return status::notice(ui, message);
		}
		GALLERY => {
			let folder = &pane.tabs[pane.current].path;
			let paths = indices
				.iter()
				.map(|&i| &pane.entries[i])
				.filter(|entry| !entry.is_dir && super::viewer::supports(Path::new(&entry.name)))
				.map(|entry| folder.join(&entry.name))
				.collect();
			// 一覧に戻ってもサムネイルの失敗理由が分かるようにする
			if super::viewer::gallery::open(ui, paths).is_err() {
				status::notice(ui, t.gallery_failed)?;
			}
			return Ok(());
		}
		RENAME if Jobs::selection_busy(ui) => return status::notice(ui, t.context_busy),
		RENAME => return super::rename::start(ui),
		_ => {}
	}
	// 改名対象の重複と取り消し時の履歴の競合だけを抑止する
	if (super::rename::busy(ui)
		&& matches!(id, ADD_DATE | NEW_FOLDER | NEW_TEXT | UNDO_BATCH | PASTE))
		|| (id == UNDO_BATCH && jobs.history_busy())
		|| (id == ADD_DATE && Jobs::selection_busy(ui))
	{
		return status::notice(ui, t.context_busy);
	}
	let folder = &pane.tabs[pane.current].path;
	// 操作履歴から直前の変更を戻す
	if id == UNDO_BATCH {
		return super::operation_history::undo(ui);
	}
	// 対象の先頭に日付を付ける操作を改名処理に任せる
	if id == ADD_DATE {
		return super::rename::add_date(ui);
	}
	// 作成種別に応じて初期名を用意する
	if matches!(id, NEW_FOLDER | NEW_TEXT) {
		return super::rename::create(ui, id == NEW_FOLDER);
	}
	// 背景操作は表示中のフォルダを使い、選択操作はここで対象パスを確定する
	let source_size = indices.first().and_then(|&i| pane.entries[i].size);
	let paths: Vec<_> = if indices.is_empty() {
		vec![folder.clone()]
	} else {
		indices
			.into_iter()
			.map(|i| folder.join(&pane.entries[i].name))
			.collect()
	};
	// ダイアログで確定した並びと範囲をそのまま作業スレッドに渡す
	if id == OFFLOAD
		&& let [source] = paths.as_slice()
	{
		return jobs.offload(ui, source);
	}
	if id == file_job::PARTS {
		return match super::pdf_pages_dialog::choose_parts(ui, paths, source_size) {
			Ok(Some(request)) => status::notice(
				ui,
				if jobs.parts(request) {
					t.parts_busy
				} else {
					t.context_busy
				},
			),
			Ok(None) => Ok(()),
			Err(error) => status::notice(ui, file_job::parts_error(t, &error)),
		};
	}
	if id == file_job::PDF_PAGES {
		return match super::pdf_pages_dialog::choose(ui, paths) {
			Ok(Some((paths, ranges))) => {
				let message = if jobs.pages(paths, ranges) {
					t.pdf_pages_busy
				} else {
					t.context_busy
				};
				status::notice(ui, message)
			}
			Ok(None) => Ok(()),
			Err(_) => status::notice(ui, t.pdf_pages_failed),
		};
	}
	// 選択を確定したパスで計算画面を開く
	if id == HASH {
		return super::hash::open(ui, paths);
	}
	// 認証情報が必要な作成操作を先に処理する
	if matches!(id, ZIP_PASSWORD | SEVEN_PASSWORD) {
		let zip = id == ZIP_PASSWORD;
		// 選んだ形式に対応する拡張子を渡す
		let ext = if zip { "zip" } else { "7z" };
		// 入力を取り消したら出力を作らずに戻る
		let Some(secret) =
			super::workset_dialog::archive_password(ui, ui.frame.handle, ext, Some(zip), false)?
		else {
			return Ok(());
		};
		let format = archive::WRITABLE
			.iter()
			.position(|&name| name == ext)
			.ok_or(io::ErrorKind::InvalidInput)?;
		let request = Request {
			zip: ui.zip,
			members: Vec::new(),
			id: file_job::COMPRESS + format,
			paths,
			point,
			sequence: 0,
		};
		// 作成要求の受付結果をその場で知らせる
		let message = if jobs.protected(request, Some(secret)) {
			t.context_busy
		} else {
			t.context_error
		};
		return status::notice(ui, message);
	}
	// Del 単独の確認省略はローカル固定ドライブの場合だけワーカーが適用する
	let id = if id == RECYCLE && skip_recycle_confirmation {
		file_job::DELETE_KEY
	} else {
		id
	};
	// SAFETY: クリップボード本体を開かず、変更通番だけを取得する
	let sequence = unsafe { DataExchange::GetClipboardSequenceNumber() };
	jobs.submit_menu(
		ui,
		drive_jobs,
		Request {
			zip: ui.zip,
			members: Vec::new(),
			id,
			paths,
			point,
			sequence,
		},
	)
}

//------------------------------------------------------------------------------
/** UI スレッドで検索一覧の選択に対する操作を選びます。取消は 0、メニュー作成失敗はエラーです */
//------------------------------------------------------------------------------
pub(super) fn search_menu(
	owner: HWND,
	point: POINT,
	t: &crate::language::Labels,
	bindings: crate::shortcuts::Bindings,
) -> io::Result<usize> {
	let items = [(COPY, t.context_copy), (RECYCLE, t.context_recycle)].map(|(id, label)| {
		let text = bindings.get(id).map_or_else(
			|| label.to_owned(),
			|key| format!("{label}\t{}", key.label()),
		);
		(id, text)
	});
	item_menu(owner, point, &items)
}

//------------------------------------------------------------------------------
/**
 * ツリーで確定した path と画面座標 point に対し、UI スレッドで専用メニューを開きます。
 * ui の選択は開く操作だけで変え、変更処理中のプロパティ照会は drive_jobs、通常操作は jobs に渡します。
 * 取消では操作せず、メニュー生成や画面更新の失敗は呼び出し元へ返します
 */
//------------------------------------------------------------------------------
pub(super) fn tree_menu(
	ui: &mut Screen,
	jobs: &mut Jobs,
	drive_jobs: &mut Jobs,
	path: PathBuf,
	point: POINT,
) -> io::Result<()> {
	const OPEN_FOLDER: usize = 601;
	const OPEN_TAB: usize = 602;
	let t = ui.layout.language.labels();
	// PC とルートは専用 STA でシェルが提供する機器固有の操作も調べる
	let id = if path.as_os_str().is_empty() {
		file_job::COMPUTER_MENU
	} else if path.parent().is_none() && super::tree::drive_index(&path).is_some() {
		file_job::DRIVE_MENU
	} else {
		let mut choices = vec![
			(OPEN_FOLDER, t.context_open.into()),
			(OPEN_TAB, t.context_open_tab.into()),
			(0, String::new()),
			(COPY_PATH, t.context_copy_path.into()),
			(PASTE, t.context_paste.into()),
			(0, String::new()),
			(file_job::PROPERTIES, t.context_properties.into()),
			(file_job::NATIVE, t.context_native.into()),
		];
		// UNC 共有自体にはコピー元を特定できる親フォルダーがない
		if path.parent().is_some() {
			choices.insert(3, (COPY, t.context_copy.into()));
		}
		item_menu(ui.frame.handle, point, &choices)?
	};
	match id {
		0 => return Ok(()),
		OPEN_FOLDER | OPEN_TAB => {
			status::clear_notice(ui);
			super::tabs::open(
				&mut ui.panes[ui.active],
				path,
				id == OPEN_TAB,
				ui.layout.language,
			)?;
			return view::sync(ui);
		}
		COPY_PATH => {
			let message =
				if super::editor::copy_paths(ui.frame.handle, &path.to_string_lossy()).is_ok() {
					t.context_path_copied
				} else {
					t.context_error
				};
			return status::notice(ui, message);
		}
		_ => {}
	}
	// クリップボード操作でも右ペインの選択を参照せず、右クリック先だけを渡す
	let paths = if id == file_job::COMPUTER_MENU {
		Vec::new()
	} else {
		vec![path]
	};
	// SAFETY: クリップボードを開かず、現在の変更番号だけを取得します
	let sequence = unsafe { DataExchange::GetClipboardSequenceNumber() };
	jobs.submit_menu(
		ui,
		drive_jobs,
		Request {
			id,
			paths,
			zip: ui.zip,
			members: Vec::new(),
			point,
			sequence,
		},
	)
}

//------------------------------------------------------------------------------
/** 所有画面の UI スレッドで番号 0 を区切りとする操作一覧を表示し、選択した番号を返します。取消は 0、生成失敗はエラーです */
//------------------------------------------------------------------------------
pub(super) fn item_menu(owner: HWND, point: POINT, items: &[(usize, String)]) -> io::Result<usize> {
	// SAFETY: 独立したメニューを作り、表示終了まで Popup が唯一の所有者となる
	let menu = Popup(unsafe { wm::CreatePopupMenu() });
	// メニューを作れない場合は OS の失敗を返す
	if menu.0.is_null() {
		return Err(io::Error::last_os_error());
	}
	// 各表示名を対応するコマンドに割り当てる
	for (id, text) in items {
		let id = *id;
		let flags = if id == 0 {
			wm::MF_SEPARATOR
		} else {
			wm::MF_STRING
		};
		// SAFETY: UTF-16 文字列はメニューへの複製が終わるまで有効
		frame::check(unsafe { wm::AppendMenuW(menu.0, flags, id, wide(text).as_ptr()) })?;
	}
	// SAFETY: 同じ UI スレッドの一覧画面を所有者とし、選んだ番号だけを受け取る
	Ok(super::theme::menu::track(owner, menu.0, || unsafe {
		wm::TrackPopupMenuEx(
			menu.0,
			wm::TPM_RETURNCMD | wm::TPM_RIGHTBUTTON,
			point.x,
			point.y,
			owner,
			null(),
		)
	}) as usize)
}

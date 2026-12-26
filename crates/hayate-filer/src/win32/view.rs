//------------------------------------------------------------------------------
/*!
 * - ファイル: view.rs
 * - 概要: Win32 の標準部品を生成し、共通表示と配置を更新します
 * - バージョン: 01.52.00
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
 * 備考: Windows 版の基本表示用。
 */
//------------------------------------------------------------------------------

use std::io;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::{Controls as cc, WindowsAndMessaging as wm};
use windows_sys::core::w;

use super::frame::{check, child};
use super::split;
use super::{CLOSE, tabs as tab_actions};
use super::{DRIVE, DriveBar, Pane, Screen, frame, list, toolbar, tools, tree, wide};
use crate::listing::{Key, Scanner};
use crate::settings::{Layout, LockedTab, TAB_LIMIT};
use windows_sys::Win32::System::SystemServices::{SS_ENDELLIPSIS, SS_NOPREFIX};

//------------------------------------------------------------------------------
/**
 * 非表示の親に標準 ReBar、作業セットと同期セットの操作部、ツールボタン、ペインを作成します
 *
 * # Arguments
 *
 * path は開始先、mask はドライブ照会の受信端、layout は初期配置、can_save は保存可否です。
 * font はポイント数、keys はキー設定、locked はロックの復元内容で、読み取れなかった場合は None です
 *
 * # Returns
 *
 * UI スレッドが単独で保持する画面を返します。列挙結果は画面を作成したスレッドへ通知します。
 * 非表示分を含む全ペインの復元が接続待ちでも、別の一覧の読み込みを開始できます。
 * コピー直後の一時的な表示順は復元しません。
 * 比較キューは空、比較画面とテキスト編集画面は未作成で、編集画面の保存寸法は作成後に呼び出し元が設定します。
 * 同期セットの候補の読み込みを開始し、操作画面は要求を受けてから作成します
 *
 * # Errors
 *
 * 一部の作成に失敗した場合も親と作成済みの子を破棄します
 */
//------------------------------------------------------------------------------
pub(super) fn create(
	path: PathBuf,
	mask: Receiver<DriveBar>,
	layout: Layout,
	can_save: bool,
	locked: Option<&[LockedTab]>,
	keys: Option<super::Bindings>,
	font: Option<u8>,
) -> io::Result<Screen> {
	let frame = frame::create(font.unwrap_or(crate::settings::DEFAULT_FONT))?;
	set_main_title(&frame, layout.language)?;
	let accent = child(&frame, w!("STATIC"), "", 0, super::ACCENT)?;
	let bindings = keys.unwrap_or_default();
	let t = layout.language.labels();
	let bands = super::bands::create(&frame)?;
	let sets = super::workset_bar::Bar::create(&frame, bands.worksets, t)?;
	let set_icons = tools::set_icons(sets.buttons())?;
	let labels = [
		frame::child_of(&frame, bands.address, w!("STATIC"), t.address, 0, 23)?,
		frame::child_of(&frame, bands.drives, w!("STATIC"), t.drives, 0, 24)?,
		child(&frame, w!("STATIC"), t.folders, 0, 25)?,
	];
	let tools: Vec<_> = toolbar(layout.language)[4..]
		.iter()
		.chain(&[
			(super::toolbox::BASKET, t.basket_title),
			(super::toolbox::OPEN_NOTES, "Hayate Notes"),
		])
		.map(|&(id, _)| {
			// 全てアイコン表示とし、方向は選択状態を持つラジオボタンにする
			if id <= 6 {
				frame::child_of(
					&frame,
					bands.tools,
					w!("BUTTON"),
					"",
					(wm::BS_RADIOBUTTON | wm::BS_PUSHLIKE | wm::BS_ICON) as u32,
					id,
				)
			} else {
				frame::child_of(
					&frame,
					bands.tools,
					w!("BUTTON"),
					"",
					// 配色ボタンの押下状態を切替後も残す
					if id == super::DARK {
						(wm::BS_ICON | wm::BS_PUSHLIKE | wm::BS_CHECKBOX) as u32
					} else {
						wm::BS_ICON as u32
					},
					id,
				)
			}
		})
		.collect::<io::Result<_>>()?;
	let basket_hint = tools::hints(
		bands.tools,
		&[(tools[5], t.basket_title), (tools[6], "Hayate Notes")],
	);
	let base64 = frame::child_of(
		&frame,
		bands.tools,
		w!("BUTTON"),
		"Base64",
		wm::WS_TABSTOP,
		super::BASE64,
	)?;
	let tab_marker = child(&frame, w!("STATIC"), "", 0, super::TAB_MARKER)?;
	let close_button = child(&frame, w!("BUTTON"), "×", wm::BS_FLAT as u32, CLOSE)?;
	// SAFETY: 生成直後は閉じる対象がないため非表示にする
	unsafe {
		wm::ShowWindow(close_button, wm::SW_HIDE);
		wm::ShowWindow(tab_marker, wm::SW_HIDE);
	}
	let address = frame::child_of(
		&frame,
		bands.address,
		w!("EDIT"),
		"",
		wm::ES_AUTOHSCROLL as u32 | wm::WS_BORDER,
		20,
	)?;
	super::address::attach(address)?;
	let tree = child(
		&frame,
		cc::WC_TREEVIEWW,
		"",
		wm::WS_BORDER
			| cc::TVS_HASBUTTONS
			| cc::TVS_HASLINES
			| cc::TVS_LINESATROOT
			| cc::TVS_NONEVENHEIGHT
			| cc::TVS_SHOWSELALWAYS,
		21,
	)?;
	// ファイル名中の & をそのまま表示する
	let status = child(&frame, w!("STATIC"), "", SS_NOPREFIX | SS_ENDELLIPSIS, 22)?;
	let mut panes = Vec::new();
	// 最大三面を先に確保し、表示しない面の内容も保持する
	for index in 0..3 {
		let strip = child(&frame, cc::WC_TABCONTROLW, "", 0, 30 + index)?;
		let list = child(
			&frame,
			cc::WC_LISTVIEWW,
			"",
			wm::WS_BORDER
				| cc::LVS_REPORT
				| cc::LVS_OWNERDATA
				| cc::LVS_SHOWSELALWAYS
				| cc::LVS_SHAREIMAGELISTS,
			40 + index,
		)?;
		list::init(list, layout.language)?;
		list::scale_columns(list, frame.px);
		let (tabs, current) = tab_actions::restore(index, &path, locked.unwrap_or_default());
		panes.push(Pane {
			strip,
			list,
			tabs,
			current,
			key: Key {
				pane: index as u64,
				tab: 0,
				// 復元時の位置を使ったタブ ID と新規 ID の範囲を分ける
				generation: TAB_LIMIT as u64,
			},
			pending: false,
			request: None,
			copies: None,
			reveal_selection: false,
			return_folder: None,
			entries: Default::default(),
			order: Default::default(),
			sort: Default::default(),
			error: None,
		});
	}
	// SAFETY: 作成中の UI スレッドの ID を値として取得する
	let ui_thread = unsafe { GetCurrentThreadId() };
	let scanner = Scanner::with_notification(panes.len(), move || {
		// SAFETY: ハンドルや参照を共有せず、呼び出し元のキューへ到着だけを知らせる
		// 通知失敗やモーダル画面での取りこぼし時はタイマーから回収する
		unsafe {
			wm::PostThreadMessageW(ui_thread, super::LISTING_READY, 0, 0);
		}
	})?;
	// アイコンが作成できない環境でも文字で操作できる
	let tool_icons = tools::attach(&tools).ok();
	// 画像の生成・設定に失敗した場合も面数の変更を可能にする
	if tool_icons.is_none() {
		// SAFETY: 作成済みのボタンに静的な記号を複製する
		unsafe {
			// 画像専用スタイルを外して文字表示に切り替える
			for &button in &tools {
				wm::SetWindowLongW(
					button,
					wm::GWL_STYLE,
					wm::GetWindowLongW(button, wm::GWL_STYLE) & !wm::BS_ICON,
				);
			}
			check(wm::SetWindowTextW(tools[0], w!("↔")))?;
			check(wm::SetWindowTextW(tools[1], w!("↕")))?;
			check(wm::SetWindowTextW(tools[2], w!("＋")))?;
			check(wm::SetWindowTextW(tools[3], w!("−")))?;
			check(wm::SetWindowTextW(tools[4], w!("☾")))?;
			check(wm::SetWindowTextW(tools[5], w!("+")))?;
			check(wm::SetWindowTextW(tools[6], w!("N")))?;
		}
	}
	super::theme::sync(tools[4]);
	Ok(Screen {
		favorites: Default::default(),
		archive: None,
		gallery: None,
		media: None,
		markdown: None,
		pdf_job: None,
		pdf: None,
		html: None,
		editors: Vec::new(),
		hash: None,
		ftp: None,
		ssh: None,
		editor_size: None,
		comparison: None,
		compare_queue: None,
		zip: Default::default(),
		can_zip: false,
		start_path: path,
		sets,
		sync: None,
		sync_catalog: super::sync_set::Startup::new(),
		can_font: font.is_some(),
		can_limit: false,
		bands,
		info: Default::default(),
		rename: Default::default(),
		bindings,
		can_bind: keys.is_some(),
		split: Default::default(),
		navigation: Default::default(),
		accent,
		can_lock: locked.is_some(),
		close_button,
		hover: None,
		tab_marker,
		tab_drag: None,
		_tool_icons: tool_icons,
		_set_icons: set_icons,
		frame,
		icons: None,
		tab_images: false,
		labels,
		can_save,
		tools,
		basket_hint,
		base64,
		address,
		tree,
		paths: tree::Tree::default(),
		status,
		drives: Vec::new(),
		mask,
		panes,
		layout,
		active: 0,
		scanner,
	})
}

//------------------------------------------------------------------------------
/**
 * 先にドライブ文字でボタンとツリーを作り、後から同じボタンとタブへ画像を設定します
 *
 * # Arguments
 *
 * ui は表示先です。bar は割当変更ごとにドライブ番号、画像取得時に同順の種別と共用アイコンの所有権を渡します
 *
 * # Errors
 *
 * 子の作成失敗時は親が途中のボタンを保持し、画像がなければ文字表示を維持します
 */
//------------------------------------------------------------------------------
pub(super) fn drives(ui: &mut Screen, bar: DriveBar) -> io::Result<()> {
	// 同じワーカーから必ずボタンと同じ文字順で画像が届く
	if let Some(mut incoming) = bar.icons {
		// 既存画像の所有権を保持したまま各ボタンを新しい画像へ切り替える
		let icons = if let Some(icons) = ui.icons.as_mut() {
			icons.refresh_drives(&mut incoming, &bar.items);
			// SAFETY: 同じ UI スレッドで画像更新済みのツリーを再描画する
			unsafe {
				windows_sys::Win32::Graphics::Gdi::InvalidateRect(ui.tree, std::ptr::null(), 0)
			};
			icons
		} else {
			let icons = ui.icons.insert(incoming);
			let lists: Vec<_> = ui.panes.iter().map(|p| p.list).collect();
			let strips: Vec<_> = ui.panes.iter().map(|p| p.strip).collect();
			ui.tab_images = icons.attach(ui.tree, &lists, &strips).is_ok();
			// 既に開いている書庫でも共通の画像を利用する
			if let Some(dialog) = &ui.archive {
				dialog.attach_icons(ui.tree);
			}
			// 初回だけ起動直後のロック代替文字を置き換える
			for (index, pane) in ui.panes.iter().enumerate() {
				tabs(pane, index == ui.active, ui.tab_images)?;
			}
			icons
		};
		// 番号が飛んでも、今回の割当順で作ったボタンへ対応する画像を渡す
		for (&button, (index, kind)) in ui.drives.iter().zip(bar.items) {
			// SAFETY: 所有スレッドの既存ボタンに、親の破棄後まで保持する画像を借用させる
			unsafe {
				wm::SendMessageW(
					button,
					wm::BM_SETIMAGE,
					wm::IMAGE_ICON as usize,
					icons.drive(index, kind) as isize,
				);
			}
		}
		return arrange(ui);
	}
	// 以前のボタンをドライブの文字で照合し、変更のないボタンは再利用する
	let mut previous = [std::ptr::null_mut(); 26];
	let initial = ui.drives.is_empty();
	// 全てのボタンはこの画面で作成し、番号は A から Z に固定している
	for button in ui.drives.drain(..) {
		// SAFETY: 生存中のボタンの番号だけを所有スレッドで読み取る
		let id = unsafe { wm::GetDlgCtrlID(button) } as usize;
		previous[id - DRIVE] = button;
	}
	let mut changed = [false; 26];
	ui.paths.drives(ui.tree, &bar.items)?;
	// 未割当の文字を飛ばしても通知番号は実際のドライブと対応させる
	for (index, _) in bar.items {
		let existing = std::mem::replace(&mut previous[index], std::ptr::null_mut());
		// 表示位置が変わる場合もボタンの対象とアイコンを保持する
		if !existing.is_null() {
			ui.drives.push(existing);
			continue;
		}
		changed[index] = true;
		let name = char::from(b'A' + index as u8).to_string();
		let button = frame::child_of(
			&ui.frame,
			ui.bands.drives,
			w!("BUTTON"),
			&name,
			wm::BS_FLAT as u32,
			DRIVE + index,
		)?;
		ui.drives.push(button);
	}
	// 現在の割当に含まれないボタンだけを取り除く
	for (index, button) in previous.into_iter().enumerate() {
		// 再利用済みのボタンや未割当の文字には触れない
		if !button.is_null() {
			changed[index] = true;
			// SAFETY: ドライブバーが所有する不要な子を作成元のスレッドで一度だけ破棄する
			check(unsafe { wm::DestroyWindow(button) })?;
		}
	}
	// 起動時の一覧要求は既に登録されている。接続変更では対象のタブだけを更新する
	if !initial {
		// 非表示ペインも含め、現在のタブに割当変更があった場合だけ読み直す
		for pane in &mut ui.panes {
			let path = &pane.tabs[pane.current].path;
			// 同じ文字への再接続で古い内容を持ち越さず、他のドライブは再ソートしない
			if tree::drive_index(path).is_some_and(|index| changed[index]) {
				super::advance(pane)?;
			}
		}
	}
	arrange(ui)
}

//------------------------------------------------------------------------------
/**
 * 親のクライアント座標で子を配置します
 *
 * # Arguments
 *
 * control は親から借用した子、x、y は左上、width、height はピクセル数です
 *
 * # Errors
 *
 * 移動失敗時は直前までの位置を残します
 */
//------------------------------------------------------------------------------
pub(super) fn place(control: HWND, x: i32, y: i32, width: i32, height: i32) -> io::Result<()> {
	// SAFETY: 親の存続中に同じ UI スレッドから移動し、負の寸法を渡さない
	check(unsafe { wm::MoveWindow(control, x, y, width.max(0), height.max(0), 1) })
}

//------------------------------------------------------------------------------
/**
 * 上部バー、共通ツリー、右側の一覧、状態欄を再配置します
 *
 * # Arguments
 *
 * ui は親と子を保持する画面です
 *
 * # Errors
 *
 * 寸法取得または配置失敗時は残りの配置を中止します。配置予約中の失敗ではツリー、状態欄とペインを移動しません
 */
//------------------------------------------------------------------------------
pub(super) fn arrange(ui: &Screen) -> io::Result<()> {
	let mut rect = RECT::default();
	// SAFETY: 有効な親から RECT 一件に同期取得する
	check(unsafe { wm::GetClientRect(ui.frame.handle, &mut rect) })?;
	let width = rect.right;
	let px = ui.frame.px;
	let bottom = rect.bottom - px - 9;
	let top = super::bands::arrange(ui, width)?;
	let tab_height = 24.max(px + 11);
	// SAFETY: 子は UI スレッドの所有で、文字高を反映した行間を指定する
	unsafe {
		let height = (px + 5).max(17);
		// 行高が変わったときだけツリーの配置を更新する
		if wm::SendMessageW(ui.tree, cc::TVM_GETITEMHEIGHT, 0, 0) != height as isize {
			wm::SendMessageW(ui.tree, cc::TVM_SETITEMHEIGHT, height as usize, 0);
		}
	}
	// 方向は常に一方だけを選択状態にする
	for (i, &control) in ui.tools.iter().take(2).enumerate() {
		// SAFETY: ラジオボタンへ値だけを送る
		unsafe {
			wm::SendMessageW(
				control,
				wm::BM_SETCHECK,
				usize::from((i == 0) == ui.layout.columns),
				0,
			);
		}
	}
	let (side, cells) = split::areas(
		&ui.split,
		width,
		top,
		bottom,
		ui.layout.count,
		ui.layout.columns,
	);
	// ReBar の段数が変わると見出しの移動先が旧ツリーに重なるため、同じ予約で配置する
	let tree_y = top + tab_height - 2;
	let shared = [
		(ui.labels[2], 5, top + 3, side, px + 6),
		(ui.tree, 3, tree_y, side, bottom - tree_y),
		(ui.status, 5, bottom + 4, width - 10, px + 5),
	];
	let flags = wm::SWP_NOACTIVATE | wm::SWP_NOZORDER | wm::SWP_NOCOPYBITS;
	// SAFETY: 共通の子三つと最大三面のタブ・一覧を登録する
	let mut batch = unsafe { wm::BeginDeferWindowPos((shared.len() + ui.panes.len() * 2) as i32) };
	check(i32::from(!batch.is_null()))?;
	// 共通の部品をまとめて位置変更の対象にする
	for (control, x, y, w, h) in shared {
		// SAFETY: 親が所有する子だけを予約し、失敗時には OS が破棄した予約を再使用しない
		batch = unsafe {
			wm::DeferWindowPos(
				batch,
				control,
				std::ptr::null_mut(),
				x,
				y,
				w.max(0),
				h.max(0),
				flags,
			)
		};
		check(i32::from(!batch.is_null()))?;
	}
	// 各ペインの表示状態と位置をまとめて確定する
	for (i, pane) in ui.panes.iter().enumerate() {
		// タブと一覧の境界を同じ寸法から算出する
		for (control, strip) in [(pane.strip, true), (pane.list, false)] {
			// 分割領域が割り当てられていないペインは隠す
			let (x, y, w, h, mode) = if let Some(r) = cells.get(i) {
				let split = tab_height.min(r.height);
				// タブには上端を使い一覧には残りの高さを渡す
				let (y, h) = if strip {
					(r.y, split)
				} else {
					(r.y + split, r.height - split)
				};
				(r.x, y, r.width, h, wm::SWP_SHOWWINDOW)
			} else {
				(
					0,
					0,
					0,
					0,
					wm::SWP_HIDEWINDOW | wm::SWP_NOMOVE | wm::SWP_NOSIZE,
				)
			};
			// SAFETY: 全て同じ親の子。成功時は返された新しい予約を使い、失敗時は OS が予約を破棄する
			batch = unsafe {
				wm::DeferWindowPos(
					batch,
					control,
					std::ptr::null_mut(),
					x,
					y,
					w,
					h,
					flags | mode,
				)
			};
			check(i32::from(!batch.is_null()))?;
		}
	}
	// SAFETY: 最後に得た有効な予約を一度だけ確定する
	check(unsafe { wm::EndDeferWindowPos(batch) })?;
	// 表示ペインの実幅に合わせて列を調整する
	for (pane, cell) in ui.panes.iter().zip(&cells) {
		list::resize(pane.list, cell.width, px)?;
	}
	highlight(ui)
}

//------------------------------------------------------------------------------
/**
 * 画面の操作対象をタブ列下端の選択色で示します。一面なら帯を隠します
 *
 * # Errors
 *
 * 寸法取得または配置失敗時は画面更新を打ち切ります
 */
//------------------------------------------------------------------------------
fn highlight(ui: &Screen) -> io::Result<()> {
	// SAFETY: 親と子は UI スレッドで存続し、矩形と座標の出力先は各一件有効
	unsafe {
		// 一面のときは操作対象が一意で表示は不要
		if ui.layout.count == 1 {
			wm::ShowWindow(ui.accent, wm::SW_HIDE);
			return Ok(());
		}
		let mut bounds = RECT::default();
		check(wm::GetWindowRect(ui.panes[ui.active].strip, &mut bounds))?;
		let mut point = windows_sys::Win32::Foundation::POINT {
			x: bounds.left,
			y: bounds.bottom - 2,
		};
		check(windows_sys::Win32::Graphics::Gdi::ScreenToClient(
			ui.frame.handle,
			&mut point,
		))?;
		check(wm::SetWindowPos(
			ui.accent,
			wm::HWND_TOP,
			point.x,
			point.y,
			bounds.right - bounds.left,
			2,
			wm::SWP_NOACTIVATE | wm::SWP_SHOWWINDOW,
		))
	}
}

//------------------------------------------------------------------------------
/**
 * アクティブ面を明示し、タブ列を現在のパスと取得済みの固有画像に合わせます
 *
 * # Arguments
 *
 * pane は表示対象、active は操作対象、images は画像の使用可否を示します
 *
 * # Errors
 *
 * 項目更新失敗時は処理を打ち切ります
 */
//------------------------------------------------------------------------------
pub(super) fn tabs(pane: &Pane, active: bool, images: bool) -> io::Result<()> {
	// SAFETY: このスレッドで保持するタブの全項目を同期削除する
	check(unsafe { wm::SendMessageW(pane.strip, cc::TCM_DELETEALLITEMS, 0, 0) } as i32)?;
	// 固有画像を優先し、取得待ちの間もロック状態が分かる代替表示を使う
	for (index, tab) in pane.tabs.iter().enumerate() {
		let name = tab
			.path
			.file_name()
			.unwrap_or(tab.path.as_os_str())
			.to_string_lossy();
		let image = tab.image.index(tab.locked, active && index == pane.current);
		// 標準画像が取得できない環境でもロック状態を判別できるようにする
		let prefix = if tab.locked && !images { "[L] " } else { "" };
		let mut label = wide(&format!("{prefix}{}   ", name.replace('&', "&&")));
		let item = cc::TCITEMW {
			iImage: image,
			mask: cc::TCIF_TEXT | cc::TCIF_IMAGE,
			pszText: label.as_mut_ptr(),
			..Default::default()
		};
		// SAFETY: item と終端付きラベルは同一スレッドへの同期送信中有効。タブが文字列を複製する
		let result = unsafe {
			wm::SendMessageW(
				pane.strip,
				cc::TCM_INSERTITEMW,
				index,
				&raw const item as isize,
			)
		};
		// 欠落したタブの位置で別フォルダを選択させない
		if result < 0 {
			return Err(io::Error::other("タブの追加に失敗しました"));
		}
	}
	// SAFETY: 登録した項目を位置で指定する。戻り値は前回の選択位置
	unsafe {
		wm::SendMessageW(pane.strip, cc::TCM_SETCURSEL, pane.current, 0);
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 操作中のペインや場所の確定時に、編集中でないアドレス欄と共通部を更新します
 *
 * # Arguments
 *
 * ui は入力処理を終えた UI スレッドの画面です
 *
 * # Errors
 *
 * いずれかの表示に失敗した場合は処理を終了します
 */
//------------------------------------------------------------------------------
pub(super) fn sync(ui: &mut Screen) -> io::Result<()> {
	// タブの切り替えを表示する前に現在地を反映し、編集欄に残るフォーカスを尊重する
	// SAFETY: アドレス欄を所有する UI スレッドの入力先だけを照会する
	if unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus() } != ui.address {
		super::address::restore(ui)?;
	}
	sync_listing(ui)
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで ui の一覧に合わせて共通表示を更新し、表示に失敗したらエラーを返します。
 * 読み込み中に始まった編集や確認中の移動先を守るため、アドレス欄には触れません
 */
//------------------------------------------------------------------------------
pub(super) fn sync_listing(ui: &mut Screen) -> io::Result<()> {
	tab_actions::hide(ui);
	highlight(ui)?;
	// 操作対象が移った場合は元のペインの印も消す
	for (i, p) in ui.panes.iter().enumerate() {
		tabs(p, i == ui.active, ui.tab_images)?;
	}
	let p = &ui.panes[ui.active];
	let path = &p.tabs[p.current].path;
	ui.paths.sync(
		ui.tree,
		ui.scanner.limit,
		path,
		p.order.iter().map(|&i| &p.entries[i]),
		!p.pending && p.request.is_none() && p.error.is_none(),
	)?;
	super::status::sync(ui, true)
}
//------------------------------------------------------------------------------
/**
 * 指定画面のメニュー、ボタン、一覧を選択中の言語で再表示します
 *
 * # Errors
 *
 * 表示更新の失敗を返します。フォルダの再列挙は行いません
 */
//------------------------------------------------------------------------------
pub(super) fn translate(ui: &Screen) -> io::Result<()> {
	let language = ui.layout.language;
	set_main_title(&ui.frame, language)?;
	let t = language.labels();
	frame::menu(
		ui.frame.handle,
		language,
		ui.bindings,
		ui.favorites.items.as_ref(),
	)?;
	ui.sets.translate(t)?;
	tools::update_hints(
		ui.basket_hint,
		ui.bands.tools,
		&[(ui.tools[5], t.basket_title), (ui.tools[6], "Hayate Notes")],
	);
	// 既存の子に文字列だけを再設定し、画像を保持する
	for (control, label) in ui.labels.iter().zip([t.address, t.drives, t.folders]) {
		// SAFETY: 所有スレッドの子に、同期呼び出し中有効な表示文を渡す
		check(unsafe { wm::SetWindowTextW(*control, wide(label).as_ptr()) })?;
	}
	// 非表示のペインも復帰したときに同じ言語にする
	for p in &ui.panes {
		list::translate(p.list, language)?;
		list::fill(p, language)?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 現在のプロセスの昇格状態を照会します。取得できない場合は管理者と表示しません */
//------------------------------------------------------------------------------
pub(super) fn elevated() -> bool {
	use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
	use windows_sys::Win32::{Security as sec, System::Threading as thread};
	let mut raw = std::ptr::null_mut();
	let mut info = sec::TOKEN_ELEVATION::default();
	let mut length = 0;
	// SAFETY: 現在のプロセスの照会用トークンだけを取得し、成功時に所有権を一度だけ引き受ける
	unsafe {
		// 権限を確認できないときは管理者と表示しない
		if thread::OpenProcessToken(thread::GetCurrentProcess(), sec::TOKEN_QUERY, &mut raw) == 0 {
			return false;
		}
		let token = OwnedHandle::from_raw_handle(raw);
		// SAFETY: 同期照会の間、トークンと指定サイズの出力先を保持する
		sec::GetTokenInformation(
			token.as_raw_handle(),
			sec::TokenElevation,
			(&raw mut info).cast(),
			size_of::<sec::TOKEN_ELEVATION>() as u32,
			&mut length,
		) != 0
			&& info.TokenIsElevated != 0
	}
}

//------------------------------------------------------------------------------
/** 主画面のバージョンを保ち、昇格している場合だけ language の管理者表示を付けます */
//------------------------------------------------------------------------------
fn main_title(language: super::Language, admin: bool) -> String {
	// 昇格時だけバージョンの後に管理者表記を追加する
	if admin {
		format!(
			"{} {}",
			crate::TITLE,
			language.labels().administrator_suffix
		)
	} else {
		crate::TITLE.to_owned()
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで初期表示前と表示言語の変更時に frame のタイトルを更新し、失敗を返します */
//------------------------------------------------------------------------------
fn set_main_title(frame: &frame::Frame, language: super::Language) -> io::Result<()> {
	let title = wide(&main_title(language, elevated()));
	// SAFETY: 同期呼び出し中は親画面と終端付き文字列を保持する
	check(unsafe { wm::SetWindowTextW(frame.handle, title.as_ptr()) })
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: options.rs
 * - 概要: 表示・圧縮設定の編集とページの切り替えを管理します。
 * - バージョン: 01.03.01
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
//------------------------------------------------------------------------------

use std::io;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::{
	Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm,
};
use windows_sys::core::{PCWSTR, w};

use super::{
	Screen,
	frame::{self, check},
	wide,
};
use crate::listing::MAX_LIMIT;
use crate::zip_settings::{LEVELS, ZipSettings};

// 既存の設定画面と同じ通知番号。閉じる操作も frame から CANCEL が届く
const OK: usize = 1;
const CANCEL: usize = 2;
const HELP: usize = 1030;
const FIELD: usize = 1031;
/// 設定対象を選ぶツリーの操作番号です。
pub(super) const TREE: usize = 1040;
const FONT: usize = 1041;
const RESET: usize = 1042;
const GUIDE: usize = 1043;
const ZIP_LEVEL: usize = 1045;
const ZIP_INCLUDE_ROOT: usize = 1046;

/// 入力検証に成功した設定値です。
pub(super) struct Values {
	/// アプリ内フォントのポイント数。
	pub(super) points: u8,
	/// 一覧ごとの表示件数。
	pub(super) limit: usize,
	/// 次回の ZIP 圧縮で使用する設定。
	pub(super) zip: ZipSettings,
}

/// ツリー項目と、右側に表示するグループ内の各部品です。
struct Page {
	/// 上位カテゴリを選択したときに同時表示するページの所属先です。
	category: cc::HTREEITEM,
	/// 選択を判定するツリー項目です。
	node: cc::HTREEITEM,
	/// 画面が所有する子ウィンドウとグループ内の相対位置です。
	controls: Vec<(HWND, i32, i32)>,
}

//------------------------------------------------------------------------------
/** tree の parent 直下に label を追加します。失敗時は画面の破棄に任せます。 */
//------------------------------------------------------------------------------
fn node(tree: HWND, parent: cc::HTREEITEM, label: &str) -> io::Result<cc::HTREEITEM> {
	let mut name = wide(label);
	let item = cc::TVINSERTSTRUCTW {
		hParent: parent,
		hInsertAfter: cc::TVI_LAST,
		Anonymous: cc::TVINSERTSTRUCTW_0 {
			item: cc::TVITEMW {
				mask: cc::TVIF_TEXT,
				pszText: name.as_mut_ptr(),
				..Default::default()
			},
		},
	};
	// SAFETY: ツリーは UI スレッドの同期呼び出し中に項目名を複製する
	let handle =
		unsafe { wm::SendMessageW(tree, cc::TVM_INSERTITEMW, 0, &raw const item as isize) };
	// 選択できない設定項目を残さず作成を中断する
	if handle == 0 {
		return Err(io::Error::other("設定項目の追加に失敗しました。"));
	}
	Ok(handle)
}

//------------------------------------------------------------------------------
/** tree の選択項目に対応するページを表示し、選択した項目を返します。配置失敗時は設定を確定しません。 */
//------------------------------------------------------------------------------
fn show_pages(tree: HWND, pages: &[Page], units: i32) -> io::Result<cc::HTREEITEM> {
	// SAFETY: 所有スレッドで有効な選択項目を値で取得する
	let selected =
		unsafe { wm::SendMessageW(tree, cc::TVM_GETNEXTITEM, cc::TVGN_CARET as usize, 0) };
	let mut top = 24;
	// 指定した分類に属する設定ページを洗い出す
	for page in pages {
		let visible = selected == page.category || selected == page.node;
		// ページ内の各部品に選択状態を反映する
		for &(handle, x, y) in &page.controls {
			// SAFETY: 設定画面の子を移動して表示し、非選択の部品は値を保持したまま隠す
			unsafe {
				// 選択された部品の位置を表示前に確定する
				if visible {
					check(wm::SetWindowPos(
						handle,
						null_mut(),
						x * units / 12,
						(top + y) * units / 12,
						0,
						0,
						wm::SWP_NOSIZE | wm::SWP_NOZORDER | wm::SWP_NOACTIVATE | wm::SWP_SHOWWINDOW,
					))?;
				} else {
					wm::ShowWindow(handle, wm::SW_HIDE);
				}
			}
		}
		// 表示中のページだけ次の配置位置に加算する
		if visible {
			top += 100;
		}
	}
	Ok(selected)
}

//------------------------------------------------------------------------------
/**
 * 所有者の中央に表示・圧縮設定画面を開きます。
 *
 * # Arguments
 *
 * `ui` は現在の UI スレッドの画面です。子の破棄までフォントを借用します。
 *
 * # Returns
 *
 * 範囲内の確定値を `Some`、取消を `None` で返します。確定済みの設定は変更しません。
 *
 * # Errors
 *
 * 生成、メッセージ取得、画面更新の失敗時は子を破棄して所有者を有効に戻します。
 */
//------------------------------------------------------------------------------
pub(super) fn edit(ui: &Screen) -> io::Result<Option<Values>> {
	let owner = ui.frame.handle;
	let units = ui.frame.px.max(12);
	let mut bounds = RECT {
		right: 610 * units / 12,
		bottom: 314 * units / 12,
		..Default::default()
	};
	let mut parent = RECT::default();
	let style = wm::WS_POPUP | wm::WS_CAPTION | wm::WS_SYSMENU;
	let extended = wm::WS_EX_DLGMODALFRAME;
	let title = wide(&format!(
		"{} — {}",
		ui.layout.language.labels().options_title,
		crate::TITLE,
	));
	// SAFETY: 有効な所有者と登録済みクラスを使い、座標の書き込み領域と終端付きの名前を同期的に貸す
	let dialog = unsafe {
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
			owner,
			null_mut(),
			GetModuleHandleW(null()),
			null(),
		)
	};
	check(i32::from(!dialog.is_null()))?;
	// SAFETY: 同じ UI スレッドの所有者は設定画面が閉じるまで存続する
	unsafe { kb::EnableWindow(owner, 0) };
	let mut deferred = Vec::new();
	let result = run(ui, dialog, units, &mut deferred);
	// SAFETY: 設定画面と子の所有権を持ち、フォントの借用が続いている間に一度だけ破棄する
	let destroyed = unsafe {
		kb::EnableWindow(owner, 1);
		check(wm::DestroyWindow(dialog))
	};
	// 設定中に保留した通知を受け取り順に戻す
	for message in deferred {
		// SAFETY: メイン画面は存続中であり、保留した自前通知には数値だけを格納している。
		check(unsafe { wm::PostMessageW(owner, message.message, message.wParam, message.lParam) })?;
	}
	let selected = result?;
	destroyed?;
	Ok(selected)
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで `dialog` の子を配置し、確定、取消または失敗まで入力を処理します。
 *
 * `units` は配置の基準となる文字高です。エラー時に既存設定は変わりません。
 * 主画面への通知は `deferred` に退避し、生成した子のハンドルは `dialog` が所有します。
 */
//------------------------------------------------------------------------------
fn run(
	ui: &Screen,
	dialog: HWND,
	units: i32,
	deferred: &mut Vec<wm::MSG>,
) -> io::Result<Option<Values>> {
	let labels = ui.layout.language.labels();
	let maximum = MAX_LIMIT.to_string();
	let help = labels.limit_help.replace("{max}", &maximum);
	let invalid = wide(&labels.limit_invalid.replace("{max}", &maximum));
	let scale = |value| value * units / 12;
	let place = |class: PCWSTR, label: &str, style, id, (x, y, width, height)| {
		let control = frame::child_of(&ui.frame, dialog, class, label, style, id)?;
		// SAFETY: すべての子は設定画面が所有し、表示前に同じ UI スレッドで配置する
		check(unsafe {
			wm::MoveWindow(control, scale(x), scale(y), scale(width), scale(height), 0)
		})?;
		Ok::<_, io::Error>(control)
	};
	place(
		w!("STATIC"),
		labels.options_target,
		0,
		1050,
		(12, 10, 174, 18),
	)?;
	let tree = place(
		cc::WC_TREEVIEWW,
		"",
		wm::WS_TABSTOP
			| wm::WS_BORDER
			| cc::TVS_HASBUTTONS
			| cc::TVS_HASLINES
			| cc::TVS_LINESATROOT
			| cc::TVS_SHOWSELALWAYS,
		TREE,
		(12, 29, 172, 234),
	)?;
	let root = node(tree, cc::TVI_ROOT, labels.options_display)?;
	let page = |category, title: &str, group_id| -> io::Result<Page> {
		let group = place(
			w!("BUTTON"),
			title,
			wm::BS_GROUPBOX as u32,
			group_id,
			(0, 0, 398, 90),
		)?;
		Ok(Page {
			category,
			node: node(tree, category, title)?,
			controls: vec![(group, 200, 0)],
		})
	};
	let mut font = page(root, labels.options_font, 1051)?;
	let caption = place(w!("STATIC"), labels.font_size, 0, 1052, (0, 0, 146, 18))?;
	let combo = place(
		w!("COMBOBOX"),
		"",
		wm::WS_TABSTOP | wm::CBS_DROPDOWNLIST as u32 | wm::WS_VSCROLL,
		FONT,
		(0, 0, 140, 208),
	)?;
	let face = place(w!("STATIC"), "MS UI Gothic", 0, 1053, (0, 0, 240, 18))?;
	font.controls
		.extend([(caption, 218, 27), (combo, 372, 23), (face, 218, 55)]);
	let mut list = page(root, labels.options_list, 1054)?;
	let count = place(w!("STATIC"), labels.options_limit, 0, 1055, (0, 0, 146, 18))?;
	let field = place(
		w!("EDIT"),
		&ui.scanner.limit.to_string(),
		wm::WS_TABSTOP | wm::WS_BORDER | wm::ES_AUTOHSCROLL as u32,
		FIELD,
		(0, 0, 140, 21),
	)?;
	let hint = place(w!("STATIC"), &help, 0, HELP, (0, 0, 364, 26))?;
	list.controls
		.extend([(count, 218, 27), (field, 372, 23), (hint, 218, 55)]);
	let list_node = list.node;
	let mut zip = page(cc::TVI_ROOT, labels.options_zip, 1056)?;
	let level_caption = place(w!("STATIC"), labels.zip_level, 0, 1057, (0, 0, 146, 18))?;
	let level_combo = place(
		w!("COMBOBOX"),
		"",
		wm::WS_TABSTOP | wm::CBS_DROPDOWNLIST as u32 | wm::WS_VSCROLL,
		ZIP_LEVEL,
		(0, 0, 140, 100),
	)?;
	let include_root = place(
		w!("BUTTON"),
		labels.zip_include_root,
		wm::WS_TABSTOP | wm::BS_AUTOCHECKBOX as u32,
		ZIP_INCLUDE_ROOT,
		(0, 0, 364, 23),
	)?;
	zip.controls.extend([
		(level_caption, 218, 27),
		(level_combo, 372, 23),
		(include_root, 218, 55),
	]);
	let zip_node = zip.node;
	let pages = [font, list, zip];
	let guide = place(
		w!("STATIC"),
		labels.options_guide,
		0,
		1044,
		(200, 228, 398, 38),
	)?;
	let reset = place(
		w!("BUTTON"),
		labels.options_reset,
		wm::WS_TABSTOP,
		RESET,
		(200, 277, 90, 25),
	)?;
	place(
		w!("BUTTON"),
		labels.key_ok,
		wm::WS_TABSTOP | wm::BS_DEFPUSHBUTTON as u32,
		OK,
		(322, 277, 86, 25),
	)?;
	let cancel = place(
		w!("BUTTON"),
		labels.key_cancel,
		wm::WS_TABSTOP,
		CANCEL,
		(416, 277, 90, 25),
	)?;
	let guide_button = place(
		w!("BUTTON"),
		labels.options_help,
		wm::WS_TABSTOP,
		GUIDE,
		(514, 277, 84, 25),
	)?;
	let first = *crate::settings::FONT_RANGE.start();
	// SAFETY: 標準コントロールは同期処理中に選択肢を複製し、ツリー項目は親とともに破棄される
	unsafe {
		// 許容する文字サイズを単位付きで登録する
		for size in crate::settings::FONT_RANGE {
			let label = wide(&format!("{size} pt"));
			// 候補の欠落で選択番号がずれるのを防ぐ
			if wm::SendMessageW(combo, wm::CB_ADDSTRING, 0, label.as_ptr() as isize) < 0 {
				return Err(io::Error::other("文字サイズを登録できません。"));
			}
		}
		wm::SendMessageW(
			combo,
			wm::CB_SETCURSEL,
			usize::from(ui.frame.points - first),
			0,
		);
		wm::SendMessageW(tree, cc::TVM_SELECTITEM, cc::TVGN_CARET as usize, root);
		wm::SendMessageW(tree, cc::TVM_EXPAND, cc::TVE_EXPAND as usize, root);
		wm::ShowWindow(guide, wm::SW_HIDE);
	}
	// 設定ファイルと同じ番号順で、圧縮レベルを登録する
	for label in [
		labels.zip_level_none,
		labels.zip_level_fast,
		labels.zip_level_standard,
		labels.zip_level_high,
	] {
		// SAFETY: 有効なコンボボックスへ、同期呼び出しの間だけ終端付き文字列を貸す
		let result = unsafe {
			wm::SendMessageW(
				level_combo,
				wm::CB_ADDSTRING,
				0,
				wide(label).as_ptr() as isize,
			)
		};
		// 選択肢が欠けた状態で編集を開始しない
		if result < 0 {
			return Err(io::Error::other("圧縮レベルを登録できません。"));
		}
	}
	show_zip(level_combo, include_root, ui.zip)?;
	show_pages(tree, &pages, units)?;
	// SAFETY: 配置を終えた設定画面を表示し、ツリーに入力を渡す
	unsafe {
		wm::ShowWindow(dialog, wm::SW_SHOW);
		kb::SetFocus(tree);
	}
	let mut message = wm::MSG::default();
	// 候補一覧は独立したポップアップなので、スレッド全体の入力を取り出す
	loop {
		// SAFETY: 同じ UI スレッドの有効な設定画面と書き込み可能なメッセージ領域を渡す
		match unsafe { wm::GetMessageW(&raw mut message, null_mut(), 0, 0) } {
			-1 => return Err(io::Error::last_os_error()),
			0 => {
				// SAFETY: 現在の UI スレッドの外側のループにも同じ終了コードを渡す
				unsafe { wm::PostQuitMessage(message.wParam as i32) };
				return Ok(None);
			}
			_ => {}
		}
		// 設定の確定前に主画面の構成が変わらないよう通知を保留する
		if message.hwnd == ui.frame.handle
			&& matches!(
				message.message,
				frame::COMMAND | frame::RESIZE | frame::SORT | frame::EXPAND | frame::CONTEXT
			) {
			deferred.push(message);
			continue;
		}
		// SAFETY: 同じ UI スレッドで生成した設定画面と子の関係だけを照会する。
		if message.hwnd != dialog && unsafe { wm::IsChild(dialog, message.hwnd) } == 0 {
			// SAFETY: ポップアップや他のウィンドウ宛ての入力を元の宛先に配送する。
			unsafe {
				wm::TranslateMessage(&message);
				wm::DispatchMessageW(&message);
			}
			continue;
		}
		// 候補の選択中は Enter と Esc をコンボボックス自身で処理する
		if [combo, level_combo].contains(&message.hwnd) && message.message == wm::WM_KEYDOWN
			&& matches!(message.wParam as u16, kb::VK_ESCAPE | kb::VK_RETURN)
			// SAFETY: この画面の標準コンボボックスに展開状態を同期照会する
			&& unsafe { wm::SendMessageW(message.hwnd, wm::CB_GETDROPPEDSTATE, 0, 0) } != 0
		{
			// SAFETY: 現在の入力先と同じスレッドで受け取ったキーだけを渡す
			unsafe { wm::DispatchMessageW(&message) };
			continue;
		}
		// Enter と Esc は入力欄がフォーカスを持つ場合も同じ操作番号にまとめる
		let command = match (message.message, message.wParam) {
			(frame::COMMAND, command) => command,
			(wm::WM_KEYDOWN, key) if key == usize::from(kb::VK_ESCAPE) => CANCEL,
			(wm::WM_KEYDOWN, key) if key == usize::from(kb::VK_RETURN) => {
				// 取消ボタンにフォーカスがある場合は、そのボタンを実行する
				if message.hwnd == cancel {
					CANCEL
				// 初期値への復元を確定操作から分ける
				} else if message.hwnd == reset {
					RESET
				// ヘルプの表示だけを切り替える
				} else if message.hwnd == guide_button {
					GUIDE
				} else {
					OK
				}
			}
			_ => {
				// SAFETY: キューから受け取った通知を同じスレッドの設定画面と標準コントロールへ配送する
				unsafe {
					// 標準の移動キーに該当しない入力だけを配送する
					if wm::IsDialogMessageW(dialog, &message) == 0 {
						wm::TranslateMessage(&message);
						wm::DispatchMessageW(&message);
					}
				}
				continue;
			}
		};
		match command {
			TREE => {
				let active = show_pages(tree, &pages, units)?;
				// 表示する設定の説明だけをヘルプ欄に表示する
				let text = if active == zip_node {
					labels.zip_help
				} else {
					labels.options_guide
				};
				// SAFETY: この画面の説明欄へ、同期呼び出し中だけ終端付き文字列を貸す
				check(unsafe { wm::SetWindowTextW(guide, wide(text).as_ptr()) })?;
			}
			GUIDE => {
				// SAFETY: 設定画面に属する説明欄だけを切り替える
				unsafe {
					wm::ShowWindow(
						guide,
						// 説明が隠れていれば内容を表示する
						if wm::IsWindowVisible(guide) == 0 {
							wm::SW_SHOW
						} else {
							wm::SW_HIDE
						},
					);
				}
			}
			RESET => {
				show_zip(level_combo, include_root, ZipSettings::default())?;
				// SAFETY: 子コントロールの編集値だけを初期化し、OK まで本体の値は保持する
				unsafe {
					wm::SendMessageW(
						combo,
						wm::CB_SETCURSEL,
						usize::from(crate::settings::DEFAULT_FONT - first),
						0,
					);
					check(wm::SetWindowTextW(
						field,
						wide(&crate::listing::LIMIT.to_string()).as_ptr(),
					))?;
					check(wm::SetWindowTextW(hint, wide(&help).as_ptr()))?;
					wm::SendMessageW(tree, cc::TVM_SELECTITEM, cc::TVGN_CARET as usize, root);
				}
			}
			OK => {
				// 有効な値だけを返し、不正な入力では訂正できるよう入力欄に戻す
				if let Some(value) = input(field) {
					// SAFETY: 選択専用のコンボボックスから登録済みの位置だけを取得する
					let index = unsafe { wm::SendMessageW(combo, wm::CB_GETCURSEL, 0, 0) };
					let mut sizes = crate::settings::FONT_RANGE;
					// 未選択の番号で文字サイズを確定しない
					let Some(points) = sizes.nth(index as usize) else {
						continue;
					};
					// SAFETY: 選択専用のコンボボックスとチェックボックスの値を同期取得する
					let (index, checked) = unsafe {
						(
							wm::SendMessageW(level_combo, wm::CB_GETCURSEL, 0, 0),
							wm::SendMessageW(include_root, wm::BM_GETCHECK, 0, 0),
						)
					};
					// 選択が失われた場合は未確定のまま画面を維持する
					let Some(level) = u8::try_from(index)
						.ok()
						.filter(|level| LEVELS.contains(level))
					else {
						continue;
					};
					return Ok(Some(Values {
						points,
						limit: value,
						zip: ZipSettings {
							level,
							include_root: checked == cc::BST_CHECKED as isize,
						},
					}));
				}
				// SAFETY: 設定画面が所有する子へ終端付きの文字列と選択範囲を同期的に渡す
				unsafe {
					wm::SendMessageW(tree, cc::TVM_SELECTITEM, cc::TVGN_CARET as usize, list_node);
					show_pages(tree, &pages, units)?;
					check(wm::SetWindowTextW(hint, invalid.as_ptr()))?;
					kb::SetFocus(field);
					wm::SendMessageW(field, cc::EM_SETSEL, 0, -1);
				}
			}
			CANCEL => return Ok(None),
			_ => {}
		}
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドの圧縮レベル欄 `combo` と格納方法のチェック欄 `root` に編集中の値を表示します。
 * 圧縮レベルの選択に失敗した場合は確定済みの設定を保持してエラーを返します。
 */
//------------------------------------------------------------------------------
fn show_zip(combo: HWND, root: HWND, options: ZipSettings) -> io::Result<()> {
	// SAFETY: この画面のコンボボックスを選択状態にして結果を取得する
	let result =
		unsafe { wm::SendMessageW(combo, wm::CB_SETCURSEL, usize::from(options.level), 0) };
	// 選択肢が欠けている場合は設定の確定前に中止する
	if result < 0 {
		return Err(io::Error::other("圧縮レベルを選べません。"));
	}
	// 親フォルダを含める設定をチェック状態に写す
	let state = if options.include_root {
		cc::BST_CHECKED
	} else {
		cc::BST_UNCHECKED
	};
	// SAFETY: 設定画面が所有するチェック欄に有効なチェック状態を渡す
	unsafe { wm::SendMessageW(root, wm::BM_SETCHECK, state as usize, 0) };
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * UI スレッドの入力欄 `field` を読み、1 から `MAX_LIMIT` までの十進整数を返します。
 * 空欄、ASCII 数字以外、範囲外、読み取り失敗は `None` を返します。編集内容は変更しません。
 */
//------------------------------------------------------------------------------
fn input(field: HWND) -> Option<usize> {
	// usize の十進表記より長く取り、途中まで取得した入力を数値として採用しない
	let mut text = [0_u16; 32];
	// SAFETY: 有効な子のハンドルと UTF-16 コード単位数を合わせた書き込み領域を同期的に渡す
	let length = unsafe { wm::GetWindowTextW(field, text.as_mut_ptr(), text.len() as i32) };
	// 内容が空の場合やバッファに収まらない場合は訂正を求める
	if length <= 0 || length as usize == text.len() - 1 {
		return None;
	}
	let text = String::from_utf16(&text[..length as usize]).ok()?;
	// 符号、空白、全角数字などを補正せず、桁あふれも不正値として扱う
	if !text.bytes().all(|byte| byte.is_ascii_digit()) {
		return None;
	}
	text.parse()
		.ok()
		.filter(|value| (1..=MAX_LIMIT).contains(value))
}

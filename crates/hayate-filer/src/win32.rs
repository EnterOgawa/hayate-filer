//------------------------------------------------------------------------------
/*!
 * - ファイル: win32.rs
 * - 概要: 共有ツリーと各ペインの表示要求を UI スレッドで調停します
 * - バージョン: 01.85.00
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

mod activate;
mod address;
mod archive;
mod archive_dialog;
pub(crate) mod backup;
mod bands;
mod base64_dialog;
mod basket;
mod capture;
mod compare;
mod console;
mod context;
mod copy_dialog;
mod drag_copy;
mod drag_source;
mod editor;
mod file_icons;
mod file_job;
mod file_parts;
mod frame;
pub(crate) mod ftp;
mod hash;
mod hex;
mod html_editor;
mod keys;
mod markdown;
mod media;
pub(super) mod one_bridge;
mod operation_history;
mod pdf_pages;
mod pdf_pages_dialog;
mod pdf_viewer;
mod quick_index;
mod recycle;
mod rename;
mod search_dialog;
mod shell_menu;
mod split;
mod status;
mod sync_set;
pub(crate) mod terminal;
mod toolbox;
use crate::shortcuts::{Bindings, COMMAND_PROMPT, POWERSHELL};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
mod favorite_dialog;
mod favorite_menu;
mod icons;
mod list;
mod options;
mod tabs;
mod theme;
mod tools;
mod transfer;
mod tree;
mod updates;
mod view;
mod viewer;
pub(crate) mod viewer_size;
mod watch;
mod workset_bar;
mod workset_dialog;

use std::io;
use std::path::PathBuf;
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
use windows_sys::Win32::UI::{Controls as cc, WindowsAndMessaging as wm};

use crate::listing::{Entry, Key, Scanner};
use crate::settings::{Language, Layout, LockedTab, WindowSize};
use frame::Frame;

// 言語切り替えの通知番号は他の操作と分ける
const LANGUAGE: usize = 1000;
// UI スレッドに一覧の完了を知らせる。結果は列挙の受信箱に保持する
const LISTING_READY: u32 = wm::WM_APP + 7;

//------------------------------------------------------------------------------
/** 指定言語の操作番号・表示名をメニューと共有します */
//------------------------------------------------------------------------------
fn toolbar(language: Language) -> [(usize, &'static str); 9] {
	let t = language.labels();
	[
		(1, t.up),
		(2, t.refresh),
		(3, t.new_tab),
		(4, t.close_tab),
		(5, t.columns),
		(6, t.rows),
		(7, t.more),
		(8, t.less),
		(DARK, t.dark_mode),
	]
}
/// ツールバーと表示メニューで共有する配色切替です
const DARK: usize = 71;
/// ファイルメニューと選択項目の FTP 転送コマンドです
const FTP: usize = 72;
/// 転送を開始せずに SSH のシェルへ接続します
const SSH_TERMINAL: usize = 6120;
/// ツールバーから Base64 の変換画面を開くコマンドです
const BASE64: usize = 73;
const EXIT: usize = 9;
const LOCK: usize = 10;
const CLOSE: usize = 11;
const ACCENT: usize = 12;
/// タブの移動先を示す縦線の識別子
const TAB_MARKER: usize = 19;
/// キー割り当て画面を表示するメニュー番号
const KEYS: usize = 13;
/// 名前変更の操作番号
const RENAME: usize = 14;
/// 設定画面を開くコマンド
const OPTIONS: usize = 15;
/// 配布先を手動で確認するメニュー番号
const UPDATE_CHECK: usize = 85;
/// 製品情報を開くヘルプメニューの操作番号
const ABOUT: usize = 86;
const DRIVE: usize = 100;

/// タブの識別子は閉じても再利用しません
struct Tab {
	/// このタブだけの移動履歴です
	history: tabs::History,
	/// 非表示にした時点の列指定と名前順。タブ復帰後の照合で使い切ります
	previous: Option<(crate::sort::Sort, Vec<std::ffi::OsString>)>,
	/// 表示先の変化で失効し、タブの並べ替えで保持する画像です
	image: tabs::Image,
	/// ロック中は閉じず、別の場所は新規タブへ移す
	locked: bool,
	/// ペイン内の生成番号
	id: u64,
	/// 表示名への変換前の絶対パス
	path: PathBuf,
}

/// 常設ペインです。非表示中もタブと選択を残します
struct Pane {
	/// 親所有のタブ列
	strip: HWND,
	/// 親所有の一覧
	list: HWND,
	/// 最低一件のタブ
	tabs: Vec<Tab>,
	/// 現在のタブ位置
	current: usize,
	/// この一覧に適用できる唯一の要求
	key: Key,
	/// キューに余裕ができたら送る要求の有無
	pending: bool,
	/// 受理時の送信キーと宛先キー。同じ列挙を受ける面でも宛先キーは個別です
	request: Option<(Key, Key)>,
	/// 現行世代の列挙結果に一度だけ適用するコピー先の表示指定です
	copies: Option<Rc<transfer::Copies>>,
	/// 手動更新の結果に限り、単一の選択行を画面に収めます
	reveal_selection: bool,
	/// 親へ戻った世代の一覧で一度だけ選択する、移動元のフォルダ名です
	return_folder: Option<std::ffi::OsString>,
	/// 共有する列挙結果に対するペイン固有の表示順
	order: Rc<Vec<usize>>,
	/// 並べ替えの列と方向
	sort: crate::sort::Sort,
	/// ツリーとも共有する列挙位置ごとの操作対象。改名後も位置を保つ
	entries: Rc<Vec<Entry>>,
	/// 最後の読み込みで発生したエラー。再要求時に解除します
	error: Option<Rc<io::Error>>,
}

/// UI ループが単独所有し、コールバックへ渡さない表示状態です
struct Screen {
	/// 主画面より先に解放する書庫の内容一覧です
	archive: Option<archive_dialog::Dialog>,
	/// 主画面より先に破棄する縮小画像の一覧です
	gallery: Option<viewer::gallery::Gallery>,
	/// 所有者と COM の終了前に閉じるメディアプレーヤーです
	media: Option<media::Player>,
	/// 所有者より先に閉じる Markdown 閲覧画面です
	markdown: Option<markdown::Dialog>,
	/// 画面を閉じても PDF 出力の完了通知を回収します
	pdf_job: Option<markdown::Export>,
	/// OLE 初期化中だけ主画面が単独で所有する PDF 画面と編集状態です
	pdf: Option<pdf_viewer::Dialog>,
	/// ファイラーから開いたサイトの編集画面です
	html: Option<std::rc::Rc<html_editor::Dialog>>,
	/// 所有者より先に破棄するテキストエディターです
	editors: Vec<editor::Editor>,
	/// ファイルごとのハッシュ計算画面です
	hash: Option<hash::Dialog>,
	/// 画面と転送ワーカーの応答先をまとめて所有します
	ftp: Option<ftp::Dialog>,
	/// 独立した SSH 端末の接続設定と認証中の通知先です
	ssh: Option<ftp::Connection>,
	/// 最後に閉じたテキスト編集画面の通常時の外寸と最大化状態です
	editor_size: Option<WindowSize>,
	/// 所有者より先に破棄する読み取り専用の比較画面です
	comparison: Option<compare::Dialog>,
	/// 次の比較で左側に表示する項目です。終了時は保存しません
	compare_queue: Option<compare::Target>,
	/// ZIP の作成条件
	zip: crate::zip_settings::ZipSettings,
	/// 読み取りエラー時には ZIP 設定の上書きを避けます
	can_zip: bool,
	/// ロック済みタブがない面を開く初期パス
	start_path: PathBuf,
	/// 作業セットの選択と保存状態
	sets: workset_bar::Bar,
	/// 同期セットの管理・差分確認と実行中の処理です
	sync: Option<sync_set::Dialog>,
	/// 同期セットの初回読込とツールバーの確定済み登録です
	sync_catalog: sync_set::Startup,
	/// 確定済みのお気に入りと保存中の受信端
	favorites: favorite_menu::State,
	/// 移動可能な上部のグループ
	bands: bands::Bands,
	/// 選択項目の非同期照会
	info: status::Info,
	/// 名前変更の編集と実行状態
	rename: rename::Rename,
	/// 文字サイズを保存できるかどうか
	can_font: bool,
	/// 一覧の表示上限を保存できる設定状態かどうか
	can_limit: bool,
	/// 設定ダイアログで確定したキー
	bindings: Bindings,
	/// キー設定の保存先を保護するための読み込み状態
	can_bind: bool,
	/// ツリーとペインの境界位置
	split: split::Split,
	/// アドレス欄からの移動先の確認状態
	navigation: address::Navigation,
	/// 複数面のとき、操作中の面を示す細い帯
	accent: HWND,
	/// タブに重ねる閉じるボタン
	close_button: HWND,
	/// 閉じるボタンが指す面とタブの識別子
	hover: Option<(usize, u64)>,
	/// タブを押した時点の操作対象
	tab_drag: Option<tabs::Drag>,
	/// 移動先の挿入位置を示す縦線
	tab_marker: HWND,
	/// ロックの読み込み失敗時は既存の設定を保護する
	can_lock: bool,
	/// 子の所有者
	frame: Frame,
	/// ボタンが借用する画像を親の破棄後に解放します
	_tool_icons: Option<tools::Tools>,
	/// 作業・同期セットのボタンが借用する画像です
	_set_icons: tools::Tools<5>,
	/// フィールドの破棄順により親と子より長くアイコンを保持します
	icons: Option<icons::Icons>,
	/// シェル画像の取得とタブへの割り当てが両方成功した場合だけ真です
	tab_images: bool,
	/// 共通欄の見出し
	labels: [HWND; 3],
	/// 読み込めない設定への書き込みを防ぐ状態
	can_save: bool,
	/// 配置変更と配色切替のアイコンボタン群
	tools: Vec<HWND>,
	/// ツールバンドが所有するバスケットとノートのヒントです
	basket_hint: HWND,
	/// ツールバンドが所有する Base64 の文字ボタン
	base64: HWND,
	/// 移動先を入力するアドレス欄
	address: HWND,
	/// 共有ツリー
	tree: HWND,
	/// 共有ツリーの選択先
	paths: tree::Tree,
	/// 最下部の状態欄
	status: HWND,
	/// 列挙済みドライブのボタン
	drives: Vec<HWND>,
	/// 割当変更ごとにドライブ文字、次に取得できた画像を受信する経路
	mask: Receiver<DriveBar>,
	/// 非表示も含むペイン
	panes: Vec<Pane>,
	/// 保存対象の面数と配置方向
	layout: Layout,
	/// 操作対象の位置
	active: usize,
	/// 読み取り要求と結果の窓口
	scanner: Scanner,
}

/// 同じ割当順でワーカーから順に届くドライブ文字と画像です
struct DriveBar {
	/// ドライブ文字の番号と OS の種別。文字の通知時は未照会の 0 です
	items: Vec<(usize, u32)>,
	/// 初回は None で文字だけを表示し、画像を取得できた場合だけ再通知します
	icons: Option<icons::Icons>,
}

//------------------------------------------------------------------------------
/** ボタン番号 id をドライブ直下に変換します。未割り当て文字による表示順のずれを避け、範囲外は除外します */
//------------------------------------------------------------------------------
fn drive_root(id: usize) -> Option<PathBuf> {
	let offset = id.checked_sub(DRIVE).filter(|&n| n < 26)?;
	let letter = char::from(b'A' + offset as u8);
	Some(PathBuf::from(format!("{letter}:\\")))
}

//------------------------------------------------------------------------------
/**
 * ワーカーで割当済みのドライブ文字を先に通知し、その後で各ドライブの種類を調べます
 *
 * `mask` は一回の照会で取得した割当ビットです。A を 0 として `kind` に渡し、
 * `tx` に通知した順と同じ順で番号と種別を返します。画面の終了で通知できなければ照会せず None を返します
 */
//------------------------------------------------------------------------------
fn drive_types(
	mask: u32,
	tx: &mpsc::SyncSender<DriveBar>,
	mut kind: impl FnMut(usize) -> u32,
) -> Option<Vec<(usize, u32)>> {
	let mut items: Vec<_> = (0..26)
		.filter(|i| mask & (1 << i) != 0)
		.map(|i| (i, 0))
		.collect();
	// 個別のルート照会で応答が途切れても、他のドライブを選べるよう文字だけを先に渡す
	tx.send(DriveBar {
		items: items.clone(),
		icons: None,
	})
	.ok()?;
	// 途中の割当変更でボタンと画像がずれないよう、最初に渡した一覧だけを調べる
	for (index, drive_type) in &mut items {
		*drive_type = kind(*index);
	}
	Some(items)
}

//------------------------------------------------------------------------------
/**
 * 専用ワーカーで割当を確認し、変更時だけ文字と画像を tx へ順番に送ります。
 * wake は構成変更通知を一件にまとめ、取りこぼしは低頻度のビット照会で補います。
 * 照会失敗時は既存表示を保ち、画面終了でどちらかの経路が切れたら終了します
 */
//------------------------------------------------------------------------------
fn monitor_drives(tx: mpsc::SyncSender<DriveBar>, wake: Receiver<()>) {
	use std::time::Duration;
	let mut previous = 0;
	// 同時に複数のワーカーを起動せず、割当順と画像の対応を維持する
	loop {
		// SAFETY: OS のビットマスクを値で取得し、UI 資源には触れない
		let mask = unsafe { GetLogicalDrives() } & 0x03ff_ffff;
		// 失敗時のゼロを全ドライブの取り外しとして扱わない
		if mask != 0 && mask != previous {
			// 文字を先に渡してから種別を照会し、受信側が終了したら待機しない
			let Some(items) = drive_types(mask, &tx, |index| {
				let root = wide(&format!("{}:\\", char::from(b'A' + index as u8)));
				// SAFETY: 終端付きのドライブルートを同期照会中だけ渡す
				unsafe { GetDriveTypeW(root.as_ptr()) }
			}) else {
				return;
			};
			previous = mask;
			// 画像が取得できなければ文字の状態で使えるようにする
			if let Ok(icons) = icons::load(&items)
				&& tx
					.send(DriveBar {
						items,
						icons: Some(icons),
					})
					.is_err()
			{
				return;
			}
		}
		// 通知がない場合はドライブ文字の変化だけを確認する
		if let Err(mpsc::RecvTimeoutError::Disconnected) = wake.recv_timeout(Duration::from_secs(5))
		{
			return;
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 表示専用文字列を末尾 NUL 付き UTF-16 に変換します
 *
 * # Arguments
 *
 * text は呼び出し中だけ借用します
 *
 * # Returns
 *
 * 所有バッファを返します。操作対象の復元には使いません
 */
//------------------------------------------------------------------------------
fn wide(text: &str) -> Vec<u16> {
	text.encode_utf16().chain([0]).collect()
}

/// 起動スレッドで読み取った表示設定です
pub(super) struct Initial {
	/// 起動時に前回の Notes を開きます
	pub notes: bool,
	/// アプリケーション全体の初期配色です
	pub dark: bool,
	/// 起動時の ZIP 設定。読取失敗時は未指定です
	pub zip: Option<crate::zip_settings::ZipSettings>,
	/// 通常時の外寸と最大化状態
	pub size: WindowSize,
	/// テキスト編集画面の外寸と最大化状態。未作成または読取失敗時は未指定です
	pub editor_size: Option<WindowSize>,
	/// 一覧の上限。読取失敗時は未指定です
	pub limit: Option<usize>,
	/// 読み込んだお気に入り。破損時は変更を禁止します
	pub favorites: Option<crate::favorites::Favorites>,
	/// 読み込みに成功した作業セットと表示用の選択名です
	pub sets: Option<crate::worksets::Catalog>,
}

/// 起動側が終了後に保存する配置、タブ、キー、フォントと表示設定です
type Session = (
	Layout,
	Vec<LockedTab>,
	Bindings,
	u8,
	(
		WindowSize,
		Option<WindowSize>,
		usize,
		crate::zip_settings::ZipSettings,
		bool,
	),
	Option<updates::Installer>,
	Option<backup::Restore>,
);

//------------------------------------------------------------------------------
/**
 * 画面を開いて通知を配送し、終了時に所有資源を返します
 *
 * # Arguments
 *
 * path は開始フォルダの絶対パス、layout は開始時の配置、can_save は設定の保存可否です。
 * initial は主画面とテキスト編集画面の外寸、最大化状態、表示上限、作業セット、お気に入り、ZIP 設定です。
 * locked、keys と font は復元対象で、読み込み失敗時は None です
 *
 * # Returns
 *
 * 通常終了時に最終配置、ロック済みタブ、キー設定、文字サイズ、両画面の外寸と最大化状態、
 * 表示上限と ZIP 設定を返します。編集画面を開かなかった場合は起動時の指定を保ちます。
 * 更新の実行を承認した場合だけ、設定保存後に起動する検証済みインストーラーも返します。承認済みの設定復元は通常保存後に適用します
 *
 * # Errors
 *
 * 初期化やメッセージ処理の失敗時は画面を閉じます。列挙・ファイル操作のエラーは画面内に表示します。
 * 通常の終了要求では受理済みのファイル操作、作業セットの選択保存と
 * クリップボードの終了処理を非同期で監視します
 *
 * # Notes
 *
 * 一覧へのショートカットは、修飾キーを含む最初の押下だけを UI スレッドで配送します。
 * 進捗画面の入力はその依頼だけに渡し、主画面のフォルダ移動とタブの操作は継続します。
 * ツリーの標準メニューは表示中の一覧やタブを切り替えず、対象を確定して依頼します。
 * ドライブの接続変更、種別と画像は別スレッドで照会し、待機中も割当済みの文字から移動できます。
 * 比較画面は独立した読み取り要求を持ち、主画面終了時には完了を待たず中止します。
 * 編集画面の入力は一覧から隔離し、保存中や未保存変更の破棄取消時は主画面を維持します
 */
//------------------------------------------------------------------------------
pub(super) fn run(
	path: PathBuf,
	layout: Layout,
	can_save: bool,
	locked: Option<Vec<LockedTab>>,
	keys: Option<Bindings>,
	font: Option<u8>,
	initial: Initial,
) -> io::Result<Session> {
	let _ole = drag_copy::Apartment::open()?;
	let (tx, rx) = mpsc::sync_channel(1);
	theme::set(initial.dark);
	terminal::set_dark(initial.dark);
	let mut previews = archive_dialog::Previews::default();
	let mut ui = Box::new(view::create(
		path,
		rx,
		layout,
		can_save,
		locked.as_deref(),
		keys,
		font,
	)?);
	let Initial {
		notes: open_notes,
		dark: _,
		zip,
		size,
		editor_size,
		limit: initial_limit,
		favorites,
		sets,
	} = initial;
	ui.editor_size = editor_size;
	ui.favorites.items = favorites;
	frame::menu(
		ui.frame.handle,
		ui.layout.language,
		ui.bindings,
		ui.favorites.items.as_ref(),
	)?;
	ui.sets.load(sets)?;
	ui.zip = zip.unwrap_or_default();
	ui.can_zip = zip.is_some();
	ui.can_limit = initial_limit.is_some();
	ui.scanner.limit = initial_limit.unwrap_or(crate::listing::LIMIT);
	let mut closing = false;
	let file_images = file_icons::Loader::new().ok();
	let mut jobs = file_job::Jobs::new(ui.frame.handle);
	// 転送処理の完了を待たずにファイルや端末を開く。専用 STA は必要になった時点で生成する
	let mut opening = file_job::Jobs::new(ui.frame.handle);
	// 削除や転送中のプロパティ照会は関連付け起動とは別の STA に渡す
	let mut drive_jobs = file_job::Jobs::new(ui.frame.handle);
	let mut hex_editor = None;
	let mut notes = None;
	let mut basket = None;
	let mut backup = backup::Task::default();
	let mut viewer = None;
	// 起動後の接続変更も初回と同じワーカーへ集約する
	let (drive_wake, wake) = mpsc::sync_channel(1);
	std::thread::Builder::new()
		.name("drives".into())
		.spawn(move || monitor_drives(tx, wake))?;
	let window = ui.frame.handle;
	// 保存と復元に同じ作業領域座標を使い、タスクバーによる位置ずれを防ぐ
	if let Some((left, top)) = size.position {
		let placement = wm::WINDOWPLACEMENT {
			length: size_of::<wm::WINDOWPLACEMENT>() as u32,
			showCmd: wm::SW_HIDE as u32,
			rcNormalPosition: windows_sys::Win32::Foundation::RECT {
				left,
				top,
				right: left + size.width,
				bottom: top + size.height,
			},
			..Default::default()
		};
		// SAFETY: UI スレッドの未表示の主画面へ検証済みの矩形を渡す。画面外の位置は Windows が補正する
		frame::check(unsafe { wm::SetWindowPlacement(window, &raw const placement) })?;
	// 旧形式の位置は Windows に任せ、外寸だけを復元する
	} else if size != WindowSize::INITIAL {
		// SAFETY: UI スレッドが所有する未表示の親に検証済みの寸法を指定する
		frame::check(unsafe {
			wm::SetWindowPos(
				window,
				null_mut(),
				0,
				0,
				size.width,
				size.height,
				wm::SWP_NOMOVE | wm::SWP_NOZORDER | wm::SWP_NOACTIVATE,
			)
		})?;
	}
	let snapshot = |ui: &Screen, installer, restore| {
		let (layout, tabs) = tabs::snapshot(ui);
		(
			layout,
			tabs,
			ui.bindings,
			ui.frame.points,
			(
				window_placement(&ui.frame).unwrap_or(size),
				ui.editor_size,
				ui.scanner.limit,
				ui.zip,
				theme::dark(),
			),
			installer,
			restore,
		)
	};
	drag_copy::register(&ui);
	let mut live = list::live::Live::new();
	reload_all(&mut ui)?;
	view::arrange(&ui)?;
	view::sync(&mut ui)?;
	// SAFETY: 親は同一スレッドの UI ループが終了まで保持する
	unsafe {
		wm::ShowWindow(
			window,
			// 最大化の記録があれば通常寸法を保ったまま復帰する
			if size.maximized {
				wm::SW_SHOWMAXIMIZED
			} else {
				wm::SW_SHOW
			},
		);
		SetFocus(ui.panes[ui.active].list);
	}
	if open_notes {
		editor::notes::open(&mut notes, &ui, true)?;
	}
	let mut updates = if open_notes {
		updates::Session::default()
	} else {
		updates::Session::start()
	};
	let mut installer = None;
	let mut captures = capture::Session::register(&mut ui)?;
	let mut msg = wm::MSG::default();
	let mut history_menu = None;
	// WM_CLOSE が投入する終了通知または取得失敗で抜ける
	loop {
		toolbox::sync_history(&ui, &mut history_menu);
		DURING_DISPATCH.set(Some(ui));
		// SAFETY: 書き込み先は有効な MSG 一件で、スレッド全体の通知を取得する
		let result = unsafe { wm::GetMessageW(&mut msg, null_mut(), 0, 0) };
		ui = resume()?;
		// 取得失敗時には未確定の通知を配送しない
		if result < 0 {
			return Err(io::Error::last_os_error());
		}
		// 既に受信した終了要求に対して新たな作業を開始しない
		if result == 0 {
			// 閉じる操作では編集中の双方を維持できるよう、破棄前に確認する
			if msg.wParam == 0 && editor::notes::busy(&notes, &ui) {
				continue;
			}
			if msg.wParam == 0 && !begin_close(&mut ui, &mut jobs, &mut hex_editor) {
				installer = None;
				continue;
			}
			// 実行済みのファイル操作は完了まで非同期に監視する
			if msg.wParam == 0
				&& (ftp::closing(&mut ui.ftp)
					| viewer::closing(&mut viewer)
					| jobs.closing()
					| opening.closing()
					| drive_jobs.closing()
					|| rename::busy(&ui)
					|| ui.pdf_job.is_some()
					|| captures.saving()
					|| ui.favorites.busy()
					|| backup.busy()
					|| ui.sets.busy())
			{
				closing = true;
				continue;
			}
			return match msg.wParam {
				0 => Ok(snapshot(&ui, installer, backup.restore)),
				_ => Err(io::Error::other("画面通知の送信失敗")),
			};
		}
		// 画面取得側で処理した入力の二重配送を防ぐ
		if captures.input(&mut ui, &msg, closing)? {
			continue;
		}
		// ドロップされたパスを専用の受け取り処理へ渡す
		if basket::input(&mut basket, &mut ui, &mut jobs, &msg, closing)? {
			continue;
		}
		if msg.message == wm::WM_DROPFILES {
			drag_copy::receive(&mut ui, &mut jobs, &msg, closing)?;
			continue;
		}
		// 自前の値通知だけをループ側で処理し、他は標準手順に委ねる
		// 捕捉中は境界操作を優先し、入力欄では通常の文字入力を維持する
		if editor::native_loop(&ui, &msg) {
			DURING_DISPATCH.set(Some(ui));
			// SAFETY: 枠のドラッグ中に同期配送される WM_SIZE へ所有権を一時的に移す
			unsafe {
				wm::TranslateMessage(&msg);
				wm::DispatchMessageW(&msg);
			}
			ui = resume()?;
			continue;
		}
		// 補助画面の入力を主画面のコマンドと区別する
		if editor::notes::input(&mut notes, &msg)
			|| sync_set::input(&mut ui, &msg)
			|| archive_dialog::input(&mut ui, &mut jobs, &msg, closing)
			|| markdown::input(&mut ui, &msg, closing)
			|| html_editor::input(&mut ui, &msg)
			|| media::input(&mut ui.media, &msg)
			|| pdf_viewer::input(&mut ui, &msg)
			|| viewer::gallery::input(&mut ui, &msg, &mut viewer, &mut jobs, closing)
			|| editor::input(&mut ui, &msg)
			|| ftp::terminal_input(&mut ui.ssh, &msg, closing)
			|| ftp::input(&mut ui, &msg)
			|| hash::input(&mut ui.hash, &msg)
			|| compare::input(&mut ui.comparison, &msg)
			|| hex::input(&mut hex_editor, &ui, &msg)
			|| jobs.input(&msg)
			|| viewer::input(&mut viewer, &msg)
			|| quick_index::input(&mut ui, &mut opening, &mut basket, &msg, closing)
			|| search_dialog::input(&msg, &ui, &mut jobs, &mut basket, closing)
			|| rename::input(&mut ui, &msg)?
			|| (!closing && workset_bar::key(&mut ui, &msg)?)
			|| tabs::drag_input(&mut ui, &msg)?
			|| split::input(&mut ui, &msg)?
			|| address::input(&mut ui, &msg)?
			|| (msg.message == wm::WM_KEYDOWN
				&& msg.wParam == 27
				&& msg.hwnd == ui.panes[ui.active].list
				&& jobs.cancel_copy())
		{
			continue;
		}
		match msg.message {
			_ if !closing && let Some(id) = toolbox::action(&ui, &msg) => {
				if msg.message == frame::COMMAND || msg.lParam & (1 << 30) == 0 {
					let result = match id {
						toolbox::NOTES | toolbox::OPEN_NOTES => {
							editor::notes::open(&mut notes, &ui, id == toolbox::OPEN_NOTES)
						}
						toolbox::BASKET | toolbox::ADD => {
							basket::open(&mut basket, &mut ui, id == toolbox::ADD)
						}
						toolbox::EXPORT | toolbox::SECURE_EXPORT | toolbox::IMPORT => {
							backup.start(&mut ui, id)
						}
						_ => toolbox::execute(&mut ui, id, jobs.history_busy()),
					};
					if result.is_err() {
						let error = ui.layout.language.labels().context_error;
						status::notice(&mut ui, error)?;
					}
				}
			}
			file_job::PASTE_CHANGED if msg.hwnd == window => {
				jobs.poll(&mut ui)?;
				poll(&mut ui)?;
			}
			LISTING_READY if msg.hwnd.is_null() => {
				poll(&mut ui)?;
				// アドレス移動直後の保存を次のタイマーまで取りこぼさないよう監視を切り替える
				if !closing {
					live.poll(&mut ui, true)?;
				}
			}
			frame::DEVICES if msg.hwnd == window && !closing => {
				let _ = drive_wake.try_send(());
			}
			// 標準ツリーの右ドラッグ判定による入力の取り込みを避け、ボタンを離した位置を使う
			wm::WM_RBUTTONDOWN | wm::WM_RBUTTONDBLCLK if msg.hwnd == ui.tree => continue,
			_ if !closing
				&& ((msg.message == wm::WM_RBUTTONUP && msg.hwnd == ui.tree)
					|| (msg.message == frame::CONTEXT
						&& msg.hwnd == window
						&& msg.wParam as HWND == ui.tree)) =>
			{
				// 右クリック先を複製し、後から変化する選択や一覧を参照しない
				// 実項目のない位置では一覧のメニューにも転送しない
				if let Some((path, point)) =
					ui.paths
						.menu_target(ui.tree, msg.lParam, msg.message == wm::WM_RBUTTONUP)
				{
					context::tree_menu(&mut ui, &mut jobs, &mut drive_jobs, path, point)?;
				}
			}
			frame::CONTEXT if msg.hwnd == window && !closing => {
				// 右クリックでは作業ペインを移動せず、押されたボタンのルートだけを確定する
				if ui.drives.contains(&(msg.wParam as HWND)) {
					// SAFETY: 主画面が保持する同一スレッドのドライブボタンに限定して番号を読む
					let id = unsafe { wm::GetDlgCtrlID(msg.wParam as HWND) };
					// 破棄済みなどで番号が無効なら処理しない
					if let Some(root) = drive_root(id as usize) {
						let request = file_job::Request {
							id: file_job::DRIVE_MENU,
							paths: vec![root],
							zip: ui.zip,
							members: Vec::new(),
							point: windows_sys::Win32::Foundation::POINT {
								x: msg.lParam as i16 as i32,
								y: (msg.lParam >> 16) as i16 as i32,
							},
							sequence: 0,
						};
						jobs.submit_menu(&mut ui, &mut drive_jobs, request)?;
					}
					continue;
				}
				context::dispatch(
					&mut ui,
					&mut jobs,
					&mut drive_jobs,
					msg.wParam as HWND,
					context::Invocation::Menu {
						position: msg.lParam,
					},
				)?;
			}
			frame::COMMAND if msg.hwnd == window => {
				// 主画面の終了待ち中は新しい変換画面を開かない
				if closing && favorite_menu::handles(msg.wParam) {
					continue;
				}
				// 起動時の照会と同じ経路で再確認する
				if msg.wParam == UPDATE_CHECK && !closing {
					updates.check(&mut ui)?;
					continue;
				}
				// 変換操作をファイルの起動処理から切り離す
				if msg.wParam == BASE64 {
					// 起動失敗をステータス欄に表示し、主画面の操作を続ける
					if !closing && base64_dialog::open(&ui).is_err() {
						let message = ui.layout.language.labels().base64_open_failed;
						status::notice(&mut ui, message)?;
					}
					continue;
				}
				// 転送画面を独立して開く要求を扱う
				if matches!(msg.wParam, FTP | SSH_TERMINAL) {
					// 終了待ちに新しい転送画面を作らない
					if !closing {
						if msg.wParam == SSH_TERMINAL {
							ftp::open_terminal(&mut ui)?;
						} else {
							ftp::open(&mut ui)?;
						}
					}
					continue;
				}
				// ファイルメニューからも現在のタブの場所を起動時点で確定する
				if matches!(msg.wParam, COMMAND_PROMPT | POWERSHELL) {
					// 終了待ちの間は外部プロセスの起動を受け付けない
					if !closing {
						console::open(&mut ui, &mut opening, msg.wParam)?;
					}
					continue;
				}
				// テキスト編集の起動対象をこの時点の操作ペインで確定する
				if msg.wParam == crate::shortcuts::EDITOR {
					// 終了待ちの間は新しい編集を受け付けない
					if !closing {
						open_editor(&mut ui)?;
					}
					continue;
				}
				// 比較対象は現在の選択から確定する
				if msg.wParam == crate::shortcuts::COMPARE {
					// 終了開始後は新たな比較を受け付けない
					if !closing {
						compare::selected(&mut ui)?;
					}
					continue;
				}
				// バイナリ編集は専用ウィンドウに渡す
				if msg.wParam == crate::shortcuts::HEX {
					// 終了処理中に編集対象を増やさない
					if !closing {
						hex::open(&mut hex_editor, &mut ui)?;
					}
					continue;
				}
				// メニューからの終了もウィンドウを閉じる操作と同じ条件で受け付ける
				if msg.wParam == EXIT && !begin_close(&mut ui, &mut jobs, &mut hex_editor) {
					continue;
				}
				// 処理中のパスが変わらないよう改名を保留する
				if msg.wParam == RENAME && file_job::Jobs::selection_busy(&ui) {
					let message = ui.layout.language.labels().context_busy;
					status::notice(&mut ui, message)?;
					continue;
				}
				// 終了時は最後に確定した作業セットを保存し、後続の切り替えを開始しない
				if !closing && workset_bar::command(&mut ui, msg.wParam)? {
					continue;
				}
				// 編集欄からの変更通知をボタン操作と区別する
				if msg.wParam <= u16::MAX as usize && command(&mut ui, msg.wParam)? {
					// 各処理の終了を確認してから所有画面を解放する
					if ftp::closing(&mut ui.ftp)
						| jobs.closing()
						| opening.closing()
						| drive_jobs.closing()
						|| rename::busy(&ui)
						|| ui.pdf_job.is_some()
						|| ui.favorites.busy()
						|| backup.busy()
						|| ui.sets.busy()
					{
						closing = true;
					} else {
						return Ok(snapshot(&ui, installer, backup.restore));
					}
				}
			}
			frame::EXPAND if msg.hwnd == window => {
				ui.paths.expand(ui.tree, msg.lParam)?;
			}
			frame::SORT if msg.hwnd == window => {
				// 通知時の一覧だけを対象にし、非表示になったペインを操作しない
				if let Some(index) = msg.wParam.checked_sub(40).filter(|&i| i < ui.layout.count)
					&& (0..4).contains(&msg.lParam)
				{
					let pane = &mut ui.panes[index];
					list::sort_by_column(pane, msg.lParam as usize, ui.layout.language)?;
					ui.active = index;
					ui.navigation.cancel();
					status::clear_notice(&mut ui);
					view::sync(&mut ui)?;
				}
			}
			frame::RESIZE if msg.hwnd == window => {
				tabs::hide(&mut ui);
				view::arrange(&ui)?;
			}
			wm::WM_TIMER if msg.hwnd == window => {
				poll(&mut ui)?;
				// 非同期で取得した画像を表示中の一覧に反映する
				if let Some(loader) = &file_images {
					loader.poll(&ui.panes, ui.layout.count);
				}
				// 開いている比較画面で到着済みの結果を回収する
				if let Some(dialog) = &mut ui.comparison {
					dialog.poll();
				}
				let images = ui.icons.as_ref().filter(|_| ui.tab_images);
				ui.paths
					.poll(ui.tree, &mut ui.panes, ui.layout.count, images)?;
				rename::poll(&mut ui)?;
				favorite_menu::poll(&mut ui)?;
				workset_bar::poll(&mut ui)?;
				backup.poll(&mut ui)?;
				sync_set::poll(&mut ui)?;
				markdown::poll(&mut ui);
				pdf_viewer::poll(&mut ui);
				html_editor::poll(&mut ui);
				captures.poll(&mut ui, closing)?;
				// 終了中は書庫画面を新たに更新しない
				if !closing {
					archive_dialog::poll(&mut ui);
					previews.poll(&mut ui, &mut viewer, &mut opening);
					// 検証と確認を終えたら通常の終了経路で未保存の変更を確認する
					if let Some(verified) = updates.poll(&mut ui)? {
						installer = Some(verified);
						// SAFETY: 現在の UI スレッドに値だけの終了要求を投入する
						unsafe { wm::PostQuitMessage(0) };
					}
				}
				opening.poll(&mut ui)?;
				drive_jobs.poll(&mut ui)?;
				jobs.poll(&mut ui)?;
				// 終了中は監視通知からの再列挙を抑える
				if !closing {
					let defer = jobs.defer_listing(&mut live);
					live.poll(&mut ui, defer)?;
				}
				editor::poll(&mut ui);
				editor::notes::poll(&mut notes, &mut ui);
				hash::poll(&mut ui.hash);
				// 転送・削除の確認を処理し、変更されたローカル側を更新する
				if let Some(folder) = ftp::poll(&mut ui) {
					reconcile(&mut ui, Some(&folder), None)?;
				}
				// バイナリの保存先で属性を読み直す
				if let Some(folder) = hex_editor.as_mut().and_then(hex::Editor::poll) {
					reconcile(&mut ui, Some(&folder), None)?;
				}
				// 閉じる途中のビューアーに選択を追従させない
				if !closing {
					viewer::follow(&mut viewer, &ui);
				}
				// 補助画面と実行中の処理を回収してから終了する
				if closing
					&& viewer.is_none()
					&& ui.ftp.is_none()
					&& !jobs.closing()
					&& !opening.closing()
					&& !drive_jobs.closing()
					&& !rename::busy(&ui)
					&& ui.pdf_job.is_none()
					&& !captures.saving()
					&& !ui.favorites.busy()
					&& !backup.busy()
					&& !ui.sets.busy()
				{
					return Ok(snapshot(&ui, installer, backup.restore));
				}
				status::sync(&mut ui, false)?;
				tabs::hover(&mut ui)?;
			}
			wm::WM_RBUTTONUP if ui.can_lock && tabs::toggle_at(&mut ui, &msg) => {
				view::sync(&mut ui)?
			}
			wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN
				if msg.hwnd != ui.address
					&& msg.hwnd != ui.sets.combo
					&& let key = keys::pressed(msg.wParam)
					&& let Some(id) = ui
						.bindings
						.command(key)
						.or_else(|| file_job::permanent_key(key))
						.or_else(|| {
							(!closing)
								.then(|| favorite_menu::shortcut(ui.favorites.items.as_ref(), key))
								.flatten()
						})
					&& (!matches!(id, crate::shortcuts::EDITOR | COMMAND_PROMPT | POWERSHELL)
						|| msg.hwnd == ui.panes[ui.active].list) =>
			{
				// 長押しでタブが増えたり、一覧更新後に別の項目がごみ箱へ移動したりするのを防ぐ
				if msg.lParam & (1 << 30) == 0 {
					// 一覧の操作は通知先のペインに対して実行する
					if matches!(
						id,
						crate::shortcuts::COPY
							| crate::shortcuts::CUT
							| crate::shortcuts::PASTE
							| crate::shortcuts::RECYCLE
							| file_job::PERMANENT
							| crate::shortcuts::SELECT_ALL
					) {
						// 終了待ちに入ったら新たな一覧操作は受け付けない
						if !closing {
							context::dispatch(
								&mut ui,
								&mut jobs,
								&mut drive_jobs,
								msg.hwnd,
								context::Invocation::Shortcut { command: id, key },
							)?;
						}
					// 端末は現在の一覧を起点にする
					} else if matches!(id, COMMAND_PROMPT | POWERSHELL) {
						// 一覧にフォーカスがあるときだけ、メニューと同じ起動処理を使う
						if !closing {
							console::open(&mut ui, &mut opening, id)?;
						}
					// 文字入力中はエディター起動キーを横取りしない
					} else if id == crate::shortcuts::EDITOR {
						// 一覧での押下を受け付け、終了待ちの場合は起動しない
						if !closing {
							open_editor(&mut ui)?;
						}
					// 比較コマンドでは選択中の組を使う
					} else if id == crate::shortcuts::COMPARE {
						// 操作中の一覧以外から比較を開始しない
						if !closing && msg.hwnd == ui.panes[ui.active].list {
							compare::selected(&mut ui)?;
						}
					// バイナリの編集要求を通常の起動と分ける
					} else if id == crate::shortcuts::HEX {
						// 一覧に対する操作だけを編集開始とみなす
						if !closing && msg.hwnd == ui.panes[ui.active].list {
							hex::open(&mut hex_editor, &mut ui)?;
						}
					// ジョブ実行中の改名には待機を案内する
					} else if id == RENAME && file_job::Jobs::selection_busy(&ui) {
						let message = ui.layout.language.labels().context_busy;
						status::notice(&mut ui, message)?;
					} else {
						command(&mut ui, id)?;
					}
				}
			}
			_ => {
				DURING_DISPATCH.set(Some(ui));
				// SAFETY: 同じスレッドでメッセージを渡し、同期再配置中は UI の所有権を一時的に移す
				unsafe {
					wm::TranslateMessage(&msg);
					wm::DispatchMessageW(&msg);
				}
				ui = resume()?;
				// ネイティブコントロールが選択を更新してから新しい状態を読む
				if matches!(
					msg.message,
					wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK | wm::WM_KEYDOWN
				) {
					input(&mut ui, &msg)?;
					// 一覧での有効な操作だけを受け付ける
					if !closing
						&& msg.hwnd == ui.panes[ui.active].list
						&& (msg.message == wm::WM_LBUTTONDBLCLK
							|| (msg.message == wm::WM_KEYDOWN && msg.wParam == 13))
					{
						activate::file(&mut ui, &mut viewer, &mut jobs, &mut opening, &msg)?;
					}
					status::sync(&mut ui, false)?;
				}
			}
		}
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで現在のペインから編集対象を一件または二件確定し、表示順で渡します。
 * フォルダを含む選択や件数が範囲外の場合は案内を表示し、既存の編集を維持します。
 * UI の更新に失敗した場合はエラーを返します
 */
//------------------------------------------------------------------------------
fn open_editor(ui: &mut Screen) -> io::Result<()> {
	let pane = &ui.panes[ui.active];
	// SAFETY: UI スレッドが所有する一覧に対し、選択件数だけを同期照会する
	let count = unsafe { wm::SendMessageW(pane.list, cc::LVM_GETSELECTEDCOUNT, 0, 0) };
	let labels = ui.layout.language.labels();
	// 全選択などでは一覧の行を取得せずに案内する
	if !(1..=2).contains(&count) {
		return status::notice(ui, labels.editor_select);
	}
	let folder = &pane.tabs[pane.current].path;
	let indices = list::selected_indices(pane);
	let mut paths = Vec::with_capacity(indices.len());
	// すべての選択位置を確認してから、編集中のウィンドウへ起動要求を送る
	for index in indices {
		// フォルダや既に表示対象から消えた行を含む選択は受け付けない
		let Some(entry) = pane.entries.get(index).filter(|entry| !entry.is_dir) else {
			return status::notice(ui, labels.editor_select);
		};
		paths.push(folder.join(&entry.name));
	}
	// 件数と選択行が一致しない場合は不完全な対象を渡さない
	if paths.len() != count as usize {
		return status::notice(ui, labels.editor_select);
	}
	status::clear_notice(ui);
	// 起動に失敗しても一覧と既存の編集画面を操作できるようにする
	match editor::open(ui, paths) {
		Ok(()) => Ok(()),
		Err(error) => status::notice(ui, &format!("{} ({error})", labels.ed_bad)),
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで主画面と編集画面の終了可否を確定します。
 * jobs が転送中なら終了を予約せず、画面とワーカーを維持したまま偽を返します。
 * いずれかが保存中か、変更の破棄が取り消された場合は偽を返し、両方の編集状態を保持します
 */
//------------------------------------------------------------------------------
fn begin_close(
	ui: &mut Screen,
	jobs: &mut file_job::Jobs,
	hex_editor: &mut Option<hex::Editor>,
) -> bool {
	// 終了待ちに入るとファイルを開けなくなるため、転送中は通常の操作を継続する
	if jobs.transferring() {
		jobs.notify_exit_blocked(ui);
		return false;
	}
	// 両方の終了条件が成立するまでは編集状態を破棄しない
	if !sync_set::can_close(ui)
		|| !html_editor::can_close(ui)
		|| !pdf_viewer::can_close(ui)
		|| !editor::can_close(ui)
		|| !hex::can_close(hex_editor, ui)
	{
		return false;
	}
	ui.editors.clear();
	ui.pdf = None;
	ui.media = None;
	ui.html = None;
	*hex_editor = None;
	true
}

//------------------------------------------------------------------------------
/**
 * 表示先を更新し、古い一覧を操作できなくします
 *
 * # Arguments
 *
 * pane は UI スレッドの対象ペインです
 *
 * # Errors
 *
 * 世代枯渇または一覧更新失敗時は処理を中止し、画面を終了します
 */
//------------------------------------------------------------------------------
fn reload(pane: &mut Pane, language: Language) -> io::Result<()> {
	advance(pane)?;
	pane.entries = Rc::default();
	pane.order = Rc::default();
	list::fill(pane, language)
}

//------------------------------------------------------------------------------
/** UI スレッドで古い列挙要求と末尾・選択行表示の予約を破棄して再列挙します。世代枯渇時は更新せずエラーを返します */
//------------------------------------------------------------------------------
fn advance(pane: &mut Pane) -> io::Result<()> {
	pane.key.generation = pane
		.key
		.generation
		.checked_add(1)
		.ok_or_else(|| io::Error::other("世代上限"))?;
	pane.key.tab = pane.tabs[pane.current].id;
	pane.pending = true;
	pane.error = None;
	pane.request = None;
	pane.copies = None;
	pane.reveal_selection = false;
	pane.return_folder = None;
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * UI スレッドでコピー先 folder を開いている各ペインに、確定した copies の照合を予約します。
 * 列挙と出力名は共有し、貼り付け時は出力の最終行を選択し、書庫作成では元の選択を保ちます。世代枯渇時はエラーを返します
 */
//------------------------------------------------------------------------------
fn copied(
	panes: &mut [Pane],
	folder: &std::path::Path,
	copies: transfer::Copies,
) -> io::Result<()> {
	let copies = Rc::new(copies);
	// コピー中に移動したペインへは末尾表示を予約しない
	for pane in panes
		.iter_mut()
		.filter(|p| p.tabs[p.current].path == folder)
	{
		advance(pane)?;
		pane.copies = Some(Rc::clone(&copies));
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで保留中の列挙を投入し、今回受理した要求を同じパス・移動元のペインで共有します。
 * panes の各宛先には独自の世代を記録します。request が偽を返した要求は保留します
 */
//------------------------------------------------------------------------------
fn submit_listings(panes: &mut [Pane], mut request: impl FnMut(Key, PathBuf, &Pane) -> bool) {
	// 各ペインの未送信要求を調べ、受理された要求だけを同一パスへ割り当てる
	for index in 0..panes.len() {
		let (earlier, current_and_later) = panes.split_at_mut(index);
		let (current, later) = current_and_later.split_at_mut(1);
		let pane = &mut current[0];
		let path = &pane.tabs[pane.current].path;
		// 列挙が受理された場合は保留を解除して、結果を現在の世代に結び付ける
		if pane.pending && request(pane.key, path.clone(), pane) {
			pane.pending = false;
			pane.request = Some((pane.key, pane.key));
			// 表示上限に達したときの優先項目が異なるペインには別の列挙結果を使う
			for sibling in earlier.iter_mut().chain(later).filter(|other| {
				other.pending
					&& other.tabs[other.current].path == *path
					&& other.return_folder == pane.return_folder
			}) {
				sibling.pending = false;
				sibling.request = Some((pane.key, sibling.key));
			}
		}
	}
}

//------------------------------------------------------------------------------
/** UI の未送信要求を列挙ワーカーへ渡します。表示上限に達しても移動元やコピー結果を優先し、満杯時は次回に回します */
//------------------------------------------------------------------------------
fn queue_listings(ui: &mut Screen) {
	submit_listings(&mut ui.panes, |key, path, pane| {
		if let Some(name) = &pane.return_folder {
			return ui
				.scanner
				.request_outputs(key, path, &[name.clone()].into());
		}
		match pane.copies.as_deref() {
			Some(
				transfer::Copies::Names(names)
				| transfer::Copies::Archive(names)
				| transfer::Copies::ShellNames(names),
			) => ui.scanner.request_outputs(key, path, names),
			_ => ui.scanner.request(key, path),
		}
	});
}

//------------------------------------------------------------------------------
/**
 * 列挙を待たずに要求を送り、現行世代の結果と、コピー先または親への移動元の表示指定を反映します。
 * 通常の一覧更新ではアドレス欄の入力や移動要求を保持します
 *
 * # Arguments
 *
 * ui は列挙完了、ファイル操作完了またはタイマーの通知を受けた画面です
 *
 * # Errors
 *
 * コントロール更新失敗時は表示を中止します。読込失敗時は対象だけ空にします
 */
//------------------------------------------------------------------------------
fn poll(ui: &mut Screen) -> io::Result<()> {
	// ドライブ文字と画像のうち到着済みの通知だけを順に反映する
	while let Ok(bar) = ui.mask.try_recv() {
		view::drives(ui, bar)?;
	}
	queue_listings(ui);
	// 到着した結果だけを消費し、古い要求の結果は所有権ごと破棄する
	address::submit(ui);
	// 今回到着した列挙結果を待ち合わせずにすべて処理する
	while let Some((key, result)) = ui.scanner.poll() {
		// アドレスの確認は既存の一覧を置き換える前に照合する
		if key.pane == u64::MAX {
			address::finish(ui, key, result)?;
			continue;
		}
		let result = result.map(Rc::new).map_err(Rc::new);
		let mut refresh = false;
		let mut pasted = false;
		// 送信元と各宛先の世代を照合し、途中で移動した面には配送しない
		for (index, pane) in ui.panes.iter_mut().enumerate() {
			// 別要求への切り替え後や受け取り済みの面は更新しない
			if pane.request != Some((key, pane.key)) {
				continue;
			}
			pane.request = None;
			let copies = pane.copies.take();
			pasted |= index == ui.active && copies.is_some() && result.is_ok();
			let reveal = std::mem::take(&mut pane.reveal_selection);
			let returning = pane.return_folder.take();
			// 失敗した場所に直前のファイルを表示しない
			match &result {
				Ok(entries) => {
					// 空の一覧に一画面を超える件数をコピーしたときも最終行まで移動する
					if pane.order.is_empty()
						&& copies.is_none()
						&& pane.tabs[pane.current].previous.is_none()
					{
						pane.entries = Rc::clone(entries);
						list::refresh(pane, ui.layout.language)?;
						if let Some(name) = returning {
							reveal_folder(pane, &name)?;
						}
					} else {
						list::reconcile(
							pane,
							Rc::clone(entries),
							copies.as_deref(),
							reveal,
							ui.layout.language,
						)?;
					}
				}
				Err(err) => {
					pane.error = Some(Rc::clone(err));
					pane.entries = Rc::default();
					pane.order = Rc::default();
					list::fill(pane, ui.layout.language)?;
				}
			}
			refresh |= index == ui.active;
		}
		// 非アクティブペインの結果では共通ツリーを変えない
		if refresh {
			if pasted {
				status::retain_notice(ui);
			}
			view::sync_listing(ui)?;
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** UI スレッドで新しい一覧の name に対応するフォルダを選択します。消失時は未選択のまま、部品操作の失敗は返します */
//------------------------------------------------------------------------------
fn reveal_folder(pane: &Pane, name: &std::ffi::OsStr) -> io::Result<()> {
	let row = pane.order.iter().position(|&index| {
		let entry = &pane.entries[index];
		entry.is_dir && entry.name == name
	});
	let row = row.or_else(|| {
		pane.order.iter().position(|&index| {
			let entry = &pane.entries[index];
			entry.is_dir && entry.name.eq_ignore_ascii_case(name)
		})
	});
	let Some(row) = row else { return Ok(()) };
	context::select(pane.list, row, cc::LVIS_SELECTED | cc::LVIS_FOCUSED)?;
	// SAFETY: UI スレッドが所有する一覧へ、表示順を確定した有効な行番号を同期送信する
	unsafe {
		wm::SendMessageW(pane.list, cc::LVM_SETSELECTIONMARK, 0, row as isize);
		wm::SendMessageW(pane.list, cc::LVM_ENSUREVISIBLE, row, 0);
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * ボタンとメニューを同じ処理へ振り分けます
 *
 * # Arguments
 *
 * ui は操作開始時の画面、id は操作番号です
 *
 * # Returns
 *
 * 終了操作の場合だけ真です
 *
 * # Errors
 *
 * 表示変更に失敗した場合は UI ループへ報告します
 */
//------------------------------------------------------------------------------
fn command(ui: &mut Screen, id: usize) -> io::Result<bool> {
	// 情報を確認した後も選択中のタブと一覧をそのまま使う
	if id == ABOUT {
		workset_dialog::about(ui)?;
		return Ok(false);
	}
	// お気に入りが処理した番号を他の操作に転用しない
	if favorite_menu::command(ui, id)? {
		return Ok(false);
	}
	// 現在の配色を基準に全画面を切り替える
	if id == DARK {
		theme::set(!theme::dark());
		terminal::set_dark(theme::dark());
		// 新しい図柄を取得できたときだけ所有物を入れ替える
		if let Ok(icons) = tools::attach(&ui.tools) {
			ui._tool_icons = Some(icons);
		}
		// セット操作の図柄も配色に合わせて差し替える
		if let Ok(icons) = tools::set_icons(ui.sets.buttons()) {
			ui._set_icons = icons;
		}
		theme::refresh(ui.frame.handle, ui.tools[4]);
		// 閲覧中の文書を閉じずに配色を合わせる
		if let Some(pdf) = &ui.pdf {
			pdf.palette();
		}
		return Ok(false);
	}
	// 設定画面が確定したときだけ操作とメニューをまとめて切り替える
	if id == crate::shortcuts::SEARCH {
		let pane = &ui.panes[ui.active];
		let root = &pane.tabs[pane.current].path;
		// ダイアログを開けない場合も一覧から再試行できるようにする
		if search_dialog::open(ui, root).is_err() {
			status::notice(ui, ui.layout.language.labels().search_failed)?;
		}
		return Ok(false);
	}
	// 設定値はダイアログで確定後に一括適用する
	if id == OPTIONS {
		// 取り消した場合はレイアウトを維持する
		let Some(values) = options::edit(ui)? else {
			return Ok(false);
		};
		ui.zip = values.zip;
		// 文字寸法が変わる場合だけフォントを再生成する
		if values.points != ui.frame.points {
			frame::change_font(&mut ui.frame, values.points)?;
			// すべてのペインで新しい文字幅に列を合わせる
			for pane in &ui.panes {
				list::scale_columns(pane.list, ui.frame.px);
			}
			tabs::hide(ui);
			view::arrange(ui)?;
		}
		// 上限変更前に要求した結果の混入を防ぐ
		if values.limit != ui.scanner.limit {
			ui.navigation.cancel();
			ui.scanner.limit = values.limit;
			reload_all(ui)?;
			view::sync(ui)?;
		}
		return Ok(false);
	}
	// 割り当ての編集と通常のキー操作を分ける
	if id == KEYS {
		// 確定したキーだけをメニュー表記に反映する
		if let Some(bindings) = keys::edit(ui)? {
			frame::menu(
				ui.frame.handle,
				ui.layout.language,
				bindings,
				ui.favorites.items.as_ref(),
			)?;
			ui.bindings = bindings;
		}
		return Ok(false);
	}
	// 選択数に応じた改名操作へ移る
	if id == RENAME {
		rename::start(ui)?;
		return Ok(false);
	}
	status::clear_notice(ui);
	let capacity = ui.panes.len();
	// ホバー後に選択が変わっても、そのボタンが示したタブだけを閉じる
	if id == CLOSE {
		// すでに閉じたタブや非表示になったボタンへの通知は無視する
		if let Some((index, tab_id)) = ui.hover
			&& let Some(pane) = ui.panes.get_mut(index)
			&& let Some(position) = pane.tabs.iter().position(|t| t.id == tab_id)
		{
			tabs::close(pane, position, ui.layout.language)?;
			view::sync(ui)?;
		}
		return Ok(false);
	}
	let p = &mut ui.panes[ui.active];
	let path = p.tabs[p.current].path.clone();
	// 分割時は列挙済みの内容を残し、フォルダ変更時のみ再要求する
	match id {
		toolbox::BACK | toolbox::FORWARD => {
			tabs::travel(p, id == toolbox::FORWARD, ui.layout.language)?
		}
		1 => {
			// ルートとロックタブの枚数上限では、現在の選択に触れない
			let Some(parent) = path.parent() else {
				return Ok(false);
			};
			tabs::open(p, parent.to_owned(), false, ui.layout.language)?;
			if p.tabs[p.current].path == parent {
				p.return_folder = path.file_name().map(ToOwned::to_owned);
			}
		}
		// F5 の再列挙まで元の一覧を残し、結果との照合で選択を復元する
		2 => {
			advance(p)?;
			p.reveal_selection = true;
		}
		3 => tabs::open(p, path, true, ui.layout.language)?,
		4 => tabs::close(p, p.current, ui.layout.language)?,
		LOCK if ui.can_lock => p.tabs[p.current].locked ^= true,
		5 => ui.layout.columns = true,
		6 => ui.layout.columns = false,
		7 if ui.layout.count < capacity => ui.layout.count += 1,
		8 if ui.layout.count > 1 => {
			ui.layout.count -= 1;
			ui.active = ui.active.min(ui.layout.count - 1);
		}
		EXIT => return Ok(true),
		LANGUAGE.. => {
			// 未登録の通知番号で現在の言語を変更しない
			if let Some(language) = Language::all().nth(id - LANGUAGE) {
				ui.layout.language = language;
				view::translate(ui)?;
			}
		}
		_ => {
			// ドライブ以外の未処理通知では表示を変更しない
			let Some(root) = drive_root(id) else {
				return Ok(false);
			};
			tabs::open(p, root, false, ui.layout.language)?;
		}
	}
	ui.navigation.cancel();
	// 表示する一覧を確定してから入力先を移す
	view::arrange(ui)?;
	// SAFETY: 有効な子を指定し、ボタンの押下後に残るフォーカス表示を解消する
	unsafe {
		SetFocus(ui.panes[ui.active].list);
	}
	view::sync(ui)?;
	Ok(false)
}

//------------------------------------------------------------------------------
/**
 * ネイティブ選択を対応するペインまたはツリーへ反映します
 *
 * # Arguments
 *
 * ui は現在の画面、msg は配送済みの入力です
 *
 * # Errors
 *
 * 移動後の表示準備に失敗すると画面を終了します
 */
//------------------------------------------------------------------------------
fn input(ui: &mut Screen, msg: &wm::MSG) -> io::Result<()> {
	// 共通ツリーは操作中のペインだけに反映
	if msg.hwnd == ui.tree {
		// 項目の展開だけでは現在地を変えない
		if let Some(path) = ui.paths.changed(ui.tree, msg) {
			status::clear_notice(ui);
			let pane = &mut ui.panes[ui.active];
			tabs::open(pane, path, false, ui.layout.language)?;
			view::sync(ui)?;
		}
		return Ok(());
	}
	// 隠れたペインや操作バーは一覧操作に含めない
	let Some(index) = ui.panes[..ui.layout.count]
		.iter()
		.position(|p| msg.hwnd == p.list || msg.hwnd == p.strip)
	else {
		return Ok(());
	};
	// 同じペインの空欄を再度クリックしたときにも、直前の案内を解除する
	if msg.message == wm::WM_LBUTTONDOWN {
		status::clear_notice(ui);
	}
	let mut changed = ui.active != index;
	ui.active = index;
	let pane = &mut ui.panes[index];
	// タブは OS が確定した選択位置のみ使う
	if msg.hwnd == pane.strip {
		// SAFETY: UI が所有するタブへの同期照会でポインターを渡さない
		let selected = unsafe { wm::SendMessageW(pane.strip, cc::TCM_GETCURSEL, 0, 0) } as usize;
		// 選択なしや同じタブの再選択を無視
		if selected < pane.tabs.len() && selected != pane.current {
			list::remember_order(pane);
			pane.current = selected;
			reload(pane, ui.layout.language)?;
			changed = true;
		}
	// ダブルクリックと Enter を同じフォルダ移動として扱う
	} else if msg.message == wm::WM_LBUTTONDBLCLK
		|| (msg.message == wm::WM_KEYDOWN && msg.wParam == 13)
	{
		// フォルダを先に移動し、通常ファイルの処理は呼び出し側に委ねる
		if let Some(entry) = list::selected_entry(pane)
			.and_then(|(_, i)| pane.entries.get(i))
			.filter(|e| e.is_dir)
		{
			let target = pane.tabs[pane.current].path.join(&entry.name);
			tabs::open(pane, target, false, ui.layout.language)?;
			changed = true;
		}
	}
	// キーでの行移動時はツリーを作り直さない
	if changed {
		status::clear_notice(ui);
		ui.navigation.cancel();
		view::sync(ui)?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 更新時刻をローカル日時へ変換し、取得不能または範囲外なら空欄を返します */
//------------------------------------------------------------------------------
fn timestamp(time: Option<std::time::SystemTime>) -> String {
	use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
	use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
	// ファイルシステムが更新時刻を返せない場合は空欄にする
	let Some(time) = time else {
		return String::new();
	};
	// 1601年基準の100ナノ秒単位へ変換し、Unix起点以前も扱う
	let delta = match time.duration_since(std::time::UNIX_EPOCH) {
		Ok(d) => d.as_nanos() as i128,
		Err(e) => -(e.duration().as_nanos() as i128),
	};
	// FILETIME で表せない値を切り詰めない
	let Ok(ticks) = u64::try_from(delta / 100 + 116_444_736_000_000_000) else {
		return String::new();
	};
	let file = FILETIME {
		dwLowDateTime: ticks as u32,
		dwHighDateTime: (ticks >> 32) as u32,
	};
	let mut utc = SYSTEMTIME::default();
	let mut local = SYSTEMTIME::default();
	// SAFETY: 読み書きする各構造体は独立しており、NULL は現在のタイムゾーンを表す
	let valid = unsafe {
		FileTimeToSystemTime(&file, &mut utc) != 0
			&& SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0
	};
	// 変換に成功した場合だけ年月日と時分秒を表示する
	if !valid {
		return String::new();
	}
	format!(
		"{:04}/{:02}/{:02} {:02}:{:02}:{:02}",
		local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute, local.wSecond
	)
}

thread_local! {
	/// OS が独自の移動・サイズ変更ループに入っている間だけ画面の所有権を預けます
	static DURING_DISPATCH:std::cell::Cell<Option<Box<Screen>>>=const{std::cell::Cell::new(None)};
}

//------------------------------------------------------------------------------
/** UI スレッドで OS の通知処理から画面を回収します。所有権が失われた場合は処理を中止します */
//------------------------------------------------------------------------------
fn resume() -> io::Result<Box<Screen>> {
	DURING_DISPATCH
		.take()
		.ok_or_else(|| io::Error::other("画面の所有権を回収できません"))
}

//------------------------------------------------------------------------------
/** OS のサイズ変更ループでも所有画面を再配置します。再入時は通常のキューへ戻します */
//------------------------------------------------------------------------------
fn resize_now(window: HWND) -> bool {
	dispatch_layout(window, false)
}

//------------------------------------------------------------------------------
/** 編集画面のサイズまたはワーカー完了を同期処理します。画面の借用中は所有権を取り出せません */
//------------------------------------------------------------------------------
fn dispatch_layout(window: HWND, ready: bool) -> bool {
	// 再入時は配送中の画面を重ねて借用しない
	let Some(mut ui) = DURING_DISPATCH.take() else {
		return false;
	};
	let main = !ready && ui.frame.handle == window;
	let index = ui.editors.iter().position(|e| e.owns_frame(window));
	let handled = main || index.is_some();
	// ポインタや排他借用を共有せず、コールバックを越えた巻き戻しを防ぐ
	if handled {
		let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
			// 主画面の再配置中はタブの補助表示を隠す
			if main {
				tabs::hide(&mut ui);
				view::arrange(&ui)
			} else {
				// 通知元のエディターだけを処理する
				if let Some(i) = index {
					// 処理結果が届いたときに限り画面へ反映する
					if ready {
						editor::poll_one(&mut ui, i);
					} else {
						ui.editors[i].resize();
					}
				}
				Ok(())
			}
		}));
		// 通知処理の失敗をメッセージループに伝える
		if !matches!(result, Ok(Ok(()))) {
			// SAFETY: 現在の UI スレッドに終了コードを送る
			unsafe {
				wm::PostQuitMessage(1);
			}
		}
	}
	DURING_DISPATCH.set(Some(ui));
	handled
}

//------------------------------------------------------------------------------
/** 破棄前の frame から通常時の外寸を取得します。最小化は復元せず、取得失敗時は保存を見送ります */
//------------------------------------------------------------------------------
fn window_size(frame: &Frame) -> Option<WindowSize> {
	let mut size = window_placement(frame)?;
	size.position = None;
	Some(size)
}

//------------------------------------------------------------------------------
/** UI スレッドで破棄前の frame の通常位置、外寸、最大化状態を取得します。失敗時は保存を見送ります */
//------------------------------------------------------------------------------
fn window_placement(frame: &Frame) -> Option<WindowSize> {
	placement_of(frame.handle)
}

//------------------------------------------------------------------------------
/** UI スレッドで所有する window の通常位置と外寸を返し、破棄中など取得に失敗したら None を返します */
//------------------------------------------------------------------------------
fn placement_of(window: HWND) -> Option<WindowSize> {
	let mut placement = wm::WINDOWPLACEMENT {
		length: std::mem::size_of::<wm::WINDOWPLACEMENT>() as u32,
		..Default::default()
	};
	// SAFETY: 所有スレッドで有効な親とサイズ設定済みの書き込み領域を同期的に渡す
	if unsafe { wm::GetWindowPlacement(window, &raw mut placement) } == 0 {
		return None;
	}
	let rect = placement.rcNormalPosition;
	let size = WindowSize {
		width: rect.right.checked_sub(rect.left)?,
		height: rect.bottom.checked_sub(rect.top)?,
		maximized: placement.showCmd == wm::SW_SHOWMAXIMIZED as u32,
		position: Some((rect.left, rect.top)),
	};
	size.valid().then_some(size)
}

//------------------------------------------------------------------------------
/** 起動時と上限変更時に ui の全ペインの世代を更新し、同じパスの列挙を共有します。表示更新失敗時はエラーを返します */
//------------------------------------------------------------------------------
fn reload_all(ui: &mut Screen) -> io::Result<()> {
	// 列挙を全ペインで予約し、描画前にラベルを確定する
	for pane in &mut ui.panes {
		reload(pane, ui.layout.language)?;
	}
	queue_listings(ui);
	Ok(())
}

//------------------------------------------------------------------------------
/** 貼り付け先と切り取り元を表示中のペインだけを再照合します。対象不明の標準メニューでは全ペインを照合します */
//------------------------------------------------------------------------------
fn reconcile(
	ui: &mut Screen,
	folder: Option<&std::path::Path>,
	source: Option<&std::path::Path>,
) -> io::Result<()> {
	// ペインごとに現在地と変更先を照合する
	for pane in &mut ui.panes {
		let current = pane.tabs[pane.current].path.as_path();
		// 一括更新か変更元・変更先の場合だけ再列挙する
		if folder.is_none() || Some(current) == folder || Some(current) == source {
			advance(pane)?;
		}
	}
	Ok(())
}

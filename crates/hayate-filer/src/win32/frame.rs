//------------------------------------------------------------------------------
/*!
 * - ファイル: frame.rs
 * - 概要: 画面の生成と Win32 資源の寿命を管理します
 * - バージョン: 01.44.00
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
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
	ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{self as gdi, HFONT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::{Controls as cc, WindowsAndMessaging as wm};
use windows_sys::core::{PCWSTR, w};

use super::{EXIT, LANGUAGE, Language, UPDATE_CHECK, toolbar, wide};

// ポインターを持たない操作通知を、OS コールバックからメインループへ戻す
pub(super) const COMMAND: u32 = wm::WM_APP + 1;
pub(super) const RESIZE: u32 = wm::WM_APP + 2;
/// 一覧の識別番号とクリックされた列番号を配送する通知
pub(super) const SORT: u32 = wm::WM_APP + 3;
/// 展開項目の識別子を配送する通知
pub(super) const EXPAND: u32 = wm::WM_APP + 4;
/// 起点のツリーや一覧のハンドルとスクリーン座標だけを主ループに渡します
pub(super) const CONTEXT: u32 = wm::WM_APP + 5;
/// ドライブ割り当ての再確認を予約する通知です
pub(super) const DEVICES: u32 = wm::WM_APP + 8;

/// UI スレッドで親と全子ウィンドウを破棄してから共有フォントを解放します
pub(super) struct Frame {
	/// アプリで設定した文字サイズ
	pub(super) points: u8,
	/// 96 DPI 基準の文字高
	pub(super) px: i32,
	/// 作成前だけ NULL。生成後は本構造体が破棄を担当します
	pub(super) handle: HWND,
	/// 子が借用する所有フォントです
	font: HFONT,
}

thread_local! {
	/// 同一クラスを使う独立画面と区別するため、主画面の生存期間だけハンドルを記録します
	static MAIN_WINDOW: std::cell::Cell<HWND> = const { std::cell::Cell::new(null_mut()) };
}

impl Drop for Frame {
	//------------------------------------------------------------------------------
	/**
	 * UI スレッドで生成済みの資源だけを逆順に返します
	 *
	 * # Notes
	 *
	 * 親が破棄できない場合は子が使うフォントをプロセス終了まで保持します
	 */
	//------------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "規約の関数契約を rustfmt がタブで字下げするため"
	)]
	fn drop(&mut self) {
		// 独立した検索画面が主画面のアイコンを借用している間に閉じる
		if !self.handle.is_null() && self.handle == MAIN_WINDOW.get() {
			super::search_dialog::close();
			MAIN_WINDOW.set(null_mut());
		}
		// SAFETY: 同じ UI スレッドの所有資源だけを一度破棄する。メニューとタイマーも親に属する
		unsafe {
			// 生成途中は子も親もないのでフォントだけを返す
			if self.handle.is_null() || wm::DestroyWindow(self.handle) != 0 {
				gdi::DeleteObject(self.font);
			}
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 失敗を示すゼロを OS エラーへ変換します
 *
 * # Arguments
 *
 * value は直前の Win32 呼び出し結果です
 *
 * # Errors
 *
 * 失敗時は呼び出し元の資源を維持してエラーを返します
 */
//------------------------------------------------------------------------------
pub(super) fn check(value: i32) -> io::Result<()> {
	// エラー番号が他の API で変わる前に保存する
	if value == 0 {
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 実行ファイル内の共有アイコンをシステムの大小の寸法で借ります。取得失敗時は NULL を返します */
//------------------------------------------------------------------------------
pub(super) fn app_icon(small: bool) -> wm::HICON {
	// 表示先が必要とするシステムのアイコン寸法を選ぶ
	let (cx, cy) = if small {
		(wm::SM_CXSMICON, wm::SM_CYSMICON)
	} else {
		(wm::SM_CXICON, wm::SM_CYICON)
	};
	// SAFETY: 101 は HayateFiler.rc の整数リソース ID。LR_SHARED の戻り値は解放しない
	unsafe {
		wm::LoadImageW(
			GetModuleHandleW(null()),
			101usize as *const u16,
			wm::IMAGE_ICON,
			wm::GetSystemMetrics(cx),
			wm::GetSystemMetrics(cy),
			wm::LR_SHARED,
		)
	}
}

//------------------------------------------------------------------------------
/**
 * 主画面と同じ通知手順と製品アイコンを使うウィンドウクラス name を登録します。
 * 再表示時は既存の登録を使い、生成時に渡すモジュールと終端付きクラス名を返します。
 * 取得・登録失敗時はウィンドウを生成せず、登録の解放はプロセス終了に任せます
 */
//------------------------------------------------------------------------------
pub(super) fn register(name: &str) -> io::Result<(HINSTANCE, Vec<u16>)> {
	register_with_style(name, 0)
}

//------------------------------------------------------------------------------
/** register と同じ所有条件で、クラスごとに固定した通知スタイル style を初回登録時に指定します */
//------------------------------------------------------------------------------
pub(super) fn register_with_style(name: &str, style: u32) -> io::Result<(HINSTANCE, Vec<u16>)> {
	let name = wide(name);
	// SAFETY: プロセスの実行モジュールを借用し、解放しない
	let instance = unsafe { GetModuleHandleW(null()) };
	check(i32::from(!instance.is_null()))?;
	let class = wm::WNDCLASSEXW {
		style,
		cbSize: size_of::<wm::WNDCLASSEXW>() as u32,
		hIcon: app_icon(false),
		hIconSm: app_icon(true),
		lpfnWndProc: Some(procedure),
		hInstance: instance,
		lpszClassName: name.as_ptr(),
		// SAFETY: システム所有の共有カーソルとブラシを借用し、自前では解放しない
		hCursor: unsafe { wm::LoadCursorW(null_mut(), wm::IDC_ARROW) },
		// SAFETY: 固定色のシステムブラシを借用する
		hbrBackground: unsafe { gdi::GetSysColorBrush(gdi::COLOR_BTNFACE) },
		..Default::default()
	};
	// SAFETY: クラス名は登録時に複製され、コールバックはプロセス終了まで有効
	if unsafe { wm::RegisterClassExW(&class) } == 0 {
		let error = io::Error::last_os_error();
		// 同じクラスで別のウィンドウを開く場合だけ再登録は不要
		if error.raw_os_error() != Some(ERROR_CLASS_ALREADY_EXISTS as i32) {
			return Err(error);
		}
	}
	Ok((instance, name))
}

//------------------------------------------------------------------------------
/** points ポイントの専用フォントを所有する空の親を作ります。作成失敗時に既存画面は変更しません */
//------------------------------------------------------------------------------
pub(super) fn empty(points: u8) -> io::Result<Frame> {
	let (font, px) = make_font(points)?;
	Ok(Frame {
		points,
		px,
		handle: null_mut(),
		font,
	})
}

//------------------------------------------------------------------------------
/**
 * ウィンドウと子コントロールが共有する points ポイントの MS UI Gothicを用意します
 *
 * # Returns
 *
 * UI スレッド専用の非表示の親を返します
 *
 * # Errors
 *
 * 登録・生成失敗時は所有資源を破棄します。クラスはプロセス終了時に解放されます
 */
//------------------------------------------------------------------------------
pub(super) fn create(points: u8) -> io::Result<Frame> {
	let controls = cc::INITCOMMONCONTROLSEX {
		dwSize: size_of::<cc::INITCOMMONCONTROLSEX>() as u32,
		dwICC: cc::ICC_WIN95_CLASSES | cc::ICC_COOL_CLASSES,
	};
	// SAFETY: サイズを設定した構造体は初期化完了まで有効
	check(unsafe { cc::InitCommonControlsEx(&controls) })?;
	let (instance, name) = register("HayateFiler.Main")?;
	let mut frame = empty(points)?;
	// SAFETY: 文字列は生成中有効。状態ポインターを渡さず、生成中の再入でも状態を参照しない
	frame.handle = unsafe {
		wm::CreateWindowExW(
			0,
			name.as_ptr(),
			wide(crate::TITLE).as_ptr(),
			wm::WS_OVERLAPPEDWINDOW | wm::WS_CLIPCHILDREN,
			wm::CW_USEDEFAULT,
			wm::CW_USEDEFAULT,
			crate::settings::WindowSize::INITIAL.width,
			crate::settings::WindowSize::INITIAL.height,
			null_mut(),
			null_mut(),
			instance,
			null(),
		)
	};
	check(i32::from(!frame.handle.is_null()))?;
	MAIN_WINDOW.set(frame.handle);
	// SAFETY: 初回表示前の主画面に、モジュールと同じ寿命の共有画像を貸す
	unsafe {
		// タイトルバーとタスクバーの両方に初期画像を設定する
		for (kind, small) in [(wm::ICON_SMALL, true), (wm::ICON_BIG, false)] {
			wm::SendMessageW(
				frame.handle,
				wm::WM_SETICON,
				kind as usize,
				app_icon(small) as isize,
			);
		}
	}
	super::theme::attach(frame.handle);

	check(i32::from(
		// SAFETY: UI スレッドで作成済みの主画面にタイマーを登録し、コールバックは渡さない
		unsafe { wm::SetTimer(frame.handle, 1, 75, None) } != 0,
	))?;
	Ok(frame)
}

//------------------------------------------------------------------------------
/**
 * 同じ UI スレッドで owner を配置の基準にし、クラス name と表題 title の非表示画面を作ります。
 * 主画面から開く画面は前後を切り替えられる独立窓にし、機能内の補助画面だけ所有関係を保持します。
 * width と height はクライアント領域のピクセル数です。失敗時は取得済みの資源を返します。
 * 呼び出し元は所有者より先に画面を破棄します。所有者のフォント変更は影響しません
 */
//------------------------------------------------------------------------------
pub(super) fn popup(
	owner: &Frame,
	name: &str,
	title: &str,
	width: i32,
	height: i32,
) -> io::Result<Frame> {
	let cascade = matches!(
		name,
		"HayateFiler.CopyProgress" | "HayateFiler.ArchiveProgress" | "HayateFiler.Offload"
	);
	let (instance, name) = register(name)?;
	let mut frame = empty(owner.points)?;
	let style = wm::WS_POPUP | wm::WS_CAPTION | wm::WS_SYSMENU | wm::WS_MINIMIZEBOX;
	let mut bounds = RECT {
		right: width,
		bottom: height,
		..Default::default()
	};
	let mut parent = RECT::default();
	let mut monitor = gdi::MONITORINFO {
		cbSize: size_of::<gdi::MONITORINFO>() as u32,
		..Default::default()
	};
	// SAFETY: 同一スレッド所有の主画面と初期化済みの出力領域を同期呼び出し中だけ貸す
	unsafe {
		check(wm::AdjustWindowRect(&mut bounds, style, 0))?;
		check(wm::GetWindowRect(owner.handle, &mut parent))?;
		let display = gdi::MonitorFromWindow(owner.handle, gdi::MONITOR_DEFAULTTONEAREST);
		check(gdi::GetMonitorInfoW(display, &mut monitor))?;
	}
	// 一覧の先頭と主画面の状態欄を避け、画面外に出るときは作業領域に寄せる
	let area = monitor.rcWork;
	let width = bounds.right - bounds.left;
	let height = bounds.bottom - bounds.top;
	let x = (parent.right - width - frame.px * 2)
		.min(area.right - width)
		.max(area.left);
	let mut y = (parent.bottom - height - frame.px * 4)
		.min(area.bottom - height)
		.max(area.top);
	// 同じ種類の進捗画面が重なるときだけ、先行画面の表題を選択できる位置にずらす
	if cascade {
		let mut positions = Vec::new();
		let mut previous = null_mut();
		// SAFETY: 登録済みクラス名を保持し、同じスレッドの既存窓から矩形のみを取得する
		unsafe {
			let thread = windows_sys::Win32::System::Threading::GetCurrentThreadId();
			for _ in 0..64 {
				previous = wm::FindWindowExW(null_mut(), previous, name.as_ptr(), null());
				if previous.is_null() {
					break;
				}
				let mut rect = RECT::default();
				if wm::GetWindowThreadProcessId(previous, null_mut()) == thread
					&& wm::GetWindowRect(previous, &mut rect) != 0
					&& (rect.left - x).abs() < width
				{
					positions.push(rect.top);
				}
			}
		}
		let step = frame.px.max(12) * 3;
		if let Some(candidate) =
			(0..=positions.len() as i32)
				.map(|i| y - i * step)
				.find(|candidate| {
					*candidate >= area.top
						&& positions.iter().all(|pos| (pos - candidate).abs() >= step)
				}) {
			y = candidate;
		}
	}
	let parent = if owner.handle == MAIN_WINDOW.get() {
		null_mut()
	} else {
		owner.handle
	};
	// SAFETY: 生成完了まで所有者と終端付き文字列を保持する。再入時に状態を渡さない
	frame.handle = unsafe {
		wm::CreateWindowExW(
			0,
			name.as_ptr(),
			wide(title).as_ptr(),
			style,
			x,
			y,
			width,
			height,
			parent,
			null_mut(),
			instance,
			null(),
		)
	};
	check(i32::from(!frame.handle.is_null()))?;
	super::theme::attach(frame.handle);
	Ok(frame)
}

//------------------------------------------------------------------------------
/** UI スレッドでメニューバーに指定名の子を接続して借用ハンドルを返します。失敗時は未接続の子を破棄します */
//------------------------------------------------------------------------------
fn append_popup(bar: wm::HMENU, name: &str) -> io::Result<wm::HMENU> {
	// SAFETY: ポップアップは接続成功後に親メニューが所有する
	let popup = unsafe { wm::CreatePopupMenu() };
	check(i32::from(!popup.is_null()))?;
	// SAFETY: メニュー名は追加時にコピーされる。ハンドル幅を維持して渡す
	if unsafe { wm::AppendMenuW(bar, wm::MF_POPUP, popup as usize, wide(name).as_ptr()) } == 0 {
		let err = io::Error::last_os_error();
		// SAFETY: 未接続のポップアップのみを破棄
		unsafe {
			wm::DestroyMenu(popup);
		}
		return Err(err);
	}
	Ok(popup)
}

//------------------------------------------------------------------------------
/**
 * リモート接続の子メニューに転送と SSH ターミナルの操作番号を登録します
 *
 * # Arguments
 *
 * - `parent`: 呼び出し元が所有する有効なメニューハンドルです
 * - `t`: 呼び出し中だけ借用する翻訳済みの接続メニュー項目です
 *
 * # Returns
 *
 * 両方の操作を追加できた場合は `Ok(())` を返します
 *
 * # Errors
 *
 * 作成や追加の失敗を返します。接続済みの子メニューの解放は親に任せます
 *
 * # Notes
 *
 * 親メニューを所有する UI スレッドで呼び出します
 */
//------------------------------------------------------------------------------
pub(super) fn append_remote_menu(parent: wm::HMENU, t: &crate::language::Labels) -> io::Result<()> {
	let popup = append_popup(parent, t.menu_remote)?;
	// 転送と端末を選ぶ順序をファイルメニューと一覧で揃える
	for (id, label) in [
		(super::FTP, t.ftp_title),
		(super::SSH_TERMINAL, t.ssh_terminal),
	] {
		// SAFETY: 子は親が所有し、終端付きのラベルを同期呼び出し中に複製する
		check(unsafe { wm::AppendMenuW(popup, wm::MF_STRING, id, wide(label).as_ptr()) })?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 親に選択項目の比較、リモート接続、更新の確認、キー割り当てとヘルプを含むメニューを取り付けます
 *
 * # Arguments
 *
 * parent は UI スレッドで作成済みの親、language は表示言語、bindings はキー設定です。
 * favorites は保存済みの階層です。読み込めなかった場合は None を渡します
 *
 * # Errors
 *
 * 未接続のメニューを破棄し、接続済みのものは親に任せます
 */
//------------------------------------------------------------------------------
pub(super) fn menu(
	parent: HWND,
	language: Language,
	bindings: super::Bindings,
	favorites: Option<&crate::favorites::Favorites>,
) -> io::Result<()> {
	let t = language.labels();
	let buttons = toolbar(language);
	let caption = |id, label: &str| {
		bindings.get(id).map_or_else(
			|| label.to_owned(),
			|key| format!("{label}\t{}", key.label()),
		)
	};
	// SAFETY: 現在のメニューは入れ替え成功後まで親が所有する
	let previous = unsafe { wm::GetMenu(parent) };
	// SAFETY: 生成直後のメニューを一度だけ親に渡す
	let bar = unsafe { wm::CreateMenu() };
	check(i32::from(!bar.is_null()))?;
	// SAFETY: UI スレッドで有効な親と未接続のメニュー
	if unsafe { wm::SetMenu(parent, bar) } == 0 {
		let err = io::Error::last_os_error();
		// SAFETY: 接続失敗時は依然として呼び出し元が所有
		unsafe {
			wm::DestroyMenu(bar);
		}
		return Err(err);
	}
	// 前回のメニューがあれば親から外れた時点で破棄する
	if !previous.is_null() {
		// SAFETY: SetMenu 成功後で以前のメニューの利用者は残っていない
		check(unsafe { wm::DestroyMenu(previous) })?;
	}
	// 共通コマンドの並びをツールバーと揃える
	for (group, (name, items)) in [
		(t.menu_file, &buttons[..4]),
		(t.menu_view, &buttons[4..]),
		(t.menu_language, &buttons[..0]),
	]
	.into_iter()
	.enumerate()
	{
		let popup = append_popup(bar, name)?;
		// 同じ番号でボタンとメニューを処理する
		for &(id, label) in items {
			// 実際のキー割り当てを標準メニューの右端に表示する
			let text = caption(id, label);
			// SAFETY: 文字列は関数終了まで有効で番号は値渡し
			check(unsafe { wm::AppendMenuW(popup, 0, id, wide(&text).as_ptr()) })?;
		}
		// ファイルメニューにファイルとタブの操作、更新の確認、終了を追加する
		if group == 0 {
			// SAFETY: 同期呼び出し中有効な翻訳文をメニューに複製する
			check(unsafe {
				wm::AppendMenuW(
					popup,
					0,
					super::LOCK,
					wide(&caption(super::LOCK, t.lock_tab)).as_ptr(),
				)
			})?;
			// SAFETY: ラベルは同期追加時に複製され、操作番号と割り当てを共有する
			check(unsafe {
				wm::AppendMenuW(
					popup,
					0,
					super::RENAME,
					wide(&caption(super::RENAME, t.rename)).as_ptr(),
				)
			})?;
			// 一覧から開く画面の表示名とキー割り当てを並べる
			for (id, label) in [
				(crate::shortcuts::SEARCH, t.search_title),
				(crate::shortcuts::EDITOR, t.editor_title),
				(crate::shortcuts::HEX, t.hex_title),
				(crate::shortcuts::COMPARE, t.compare_title),
				(crate::shortcuts::COMMAND_PROMPT, t.command_prompt),
				(crate::shortcuts::POWERSHELL, t.powershell),
			] {
				// SAFETY: 翻訳済みのラベルと割り当てを有効なメニューへ同期転送する
				check(unsafe {
					wm::AppendMenuW(popup, 0, id, wide(&caption(id, label)).as_ptr())
				})?;
			}
			append_remote_menu(popup, t)?;
			// 画面取得方法ごとに割り当てキーをメニューに示す
			for (id, label, key) in [
				(super::capture::REGION, t.capture_region, "Ctrl+PrintScreen"),
				(
					super::capture::OBJECT,
					t.capture_object,
					"Ctrl+Shift+PrintScreen",
				),
			] {
				let item = wide(&format!("{label}\t{key}"));
				// SAFETY: 同期追加の完了まで文字列と主画面のメニューを保持する
				check(unsafe { wm::AppendMenuW(popup, 0, id, item.as_ptr()) })?;
			}
			let update_label = wide(t.update_check);
			// SAFETY: 同期追加の完了まで文字列と主画面のメニューを保持する
			check(unsafe { wm::AppendMenuW(popup, 0, UPDATE_CHECK, update_label.as_ptr()) })?;
			// SAFETY: 接続済みメニューと静的ラベルを使う
			check(unsafe { wm::AppendMenuW(popup, 0, EXIT, wide(t.exit).as_ptr()) })?;
		}

		// 組み込まれた翻訳を自称で列挙して、選択中の言語を示す
		if group == 2 {
			// 登録言語を列挙順のコマンド番号で追加する
			for (index, option) in Language::all().enumerate() {
				// 選択中の言語をチェックで識別する
				let flags = if option == language {
					wm::MF_CHECKED
				} else {
					0
				};
				// SAFETY: 静的な翻訳を同期追加中だけ渡し、通知番号はメニュー内で一意
				check(unsafe {
					wm::AppendMenuW(
						popup,
						flags,
						LANGUAGE + index,
						wide(option.labels().language).as_ptr(),
					)
				})?;
			}
		}
	}
	// SAFETY: 親のメニューに設定画面を開く単独の項目を追加する
	check(unsafe { wm::AppendMenuW(bar, 0, super::KEYS, wide(t.menu_keys).as_ptr()) })?;
	// SAFETY: バーが所有する単独の項目に設定画面の操作番号を割り当てる
	check(unsafe { wm::AppendMenuW(bar, 0, super::OPTIONS, wide(t.menu_settings).as_ptr()) })?;
	super::favorite_menu::append(bar, t, bindings, favorites)?;
	let tools = append_popup(bar, t.menu_tools)?;
	for (id, label, suffix) in super::toolbox::items(t, bindings) {
		// SAFETY: 接続済みのメニューに翻訳した項目と区切りを順に複製する
		check(unsafe {
			wm::AppendMenuW(
				tools,
				if id == 0 { wm::MF_SEPARATOR } else { 0 },
				id,
				wide(&format!("{label}{suffix}")).as_ptr(),
			)
		})?;
	}
	let help = append_popup(bar, t.menu_help)?;
	// 更新の確認はファイルメニューと同じ処理へ渡す
	for (id, label) in [(super::ABOUT, t.menu_about), (UPDATE_CHECK, t.update_check)] {
		// SAFETY: 接続済みの子に対し、同期追加が終わるまで表示文字列を保持する
		check(unsafe { wm::AppendMenuW(help, 0, id, wide(label).as_ptr()) })?;
	}
	// メニュー項目を追加した後の配色を反映し、表示前に非クライアント領域を再計算する
	super::theme::menu(parent);
	// SAFETY: メニューを接続した親ウィンドウを所有する UI スレッドで再描画する
	check(unsafe { wm::DrawMenuBar(parent) })
}

//------------------------------------------------------------------------------
/**
 * 子を作成し、共有フォントを設定します
 *
 * # Arguments
 *
 * frame は所有者、class は標準クラス、label は表示名、style は追加スタイル、id は通知番号です
 *
 * # Returns
 *
 * 親の存続中だけ使える UI スレッド専用の子を返します
 *
 * # Errors
 *
 * 作成失敗時は既存の子を親に残します
 */
//------------------------------------------------------------------------------
pub(super) fn child(
	frame: &Frame,
	class: PCWSTR,
	label: &str,
	style: u32,
	id: usize,
) -> io::Result<HWND> {
	child_of(frame, frame.handle, class, label, style, id)
}

//------------------------------------------------------------------------------
/** 同じ UI スレッドの parent に指定クラス・名前・スタイル・番号で子を作り、frame のフォントを借用します。失敗時は親が回収します */
//------------------------------------------------------------------------------
pub(super) fn child_of(
	frame: &Frame,
	parent: HWND,
	class: PCWSTR,
	label: &str,
	style: u32,
	id: usize,
) -> io::Result<HWND> {
	// SAFETY: このモジュールの呼び出しは全て静的な登録済みクラス名を渡す。ラベルは生成時にコピーされる
	let control = unsafe {
		wm::CreateWindowExW(
			0,
			class,
			wide(label).as_ptr(),
			wm::WS_CHILD | wm::WS_VISIBLE | style,
			0,
			0,
			0,
			0,
			parent,
			id as wm::HMENU,
			GetModuleHandleW(null()),
			null(),
		)
	};
	check(i32::from(!control.is_null()))?;
	super::theme::attach(parent);
	super::theme::attach(control);
	// SAFETY: 親が全ての子の破棄後までフォントを保持する
	unsafe {
		wm::SendMessageW(control, wm::WM_SETFONT, frame.font as usize, 0);
	}
	Ok(control)
}

//------------------------------------------------------------------------------
/**
 * デバイスの変更、ドライブの右クリックと操作番号を配送し、OS のサイズ変更ループ中は所有権を取得できる場合だけ再配置します
 *
 * # Arguments
 *
 * window は通知先、message は種別、word と param は OS 指定の値です
 *
 * # Returns
 *
 * 書庫一覧の `NM_CUSTOMDRAW` には描画フラグ、選択位置を示す子の `WM_CTLCOLORSTATIC`
 * にはシステム所有のブラシを返します。その他の処理済みメッセージには 0 を返し、
 * 未処理の場合は `DefWindowProcW` の結果を返します
 *
 * # Safety
 *
 * ウィンドウを所有する UI スレッドで、各メッセージに適合する引数で呼び出します。
 * `WM_NOTIFY` の通知構造体は通知元と種別に対応し、呼び出し中有効である必要があります。
 * 一覧の表示要求では、項目と指定された出力領域へ書き込めることも必要です
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn procedure(
	window: HWND,
	message: u32,
	word: WPARAM,
	param: LPARAM,
) -> LRESULT {
	// バンド内のボタンと編集欄の通知は値だけをメイン画面に転送する
	if matches!(message, wm::WM_COMMAND | wm::WM_SIZE)
		// SAFETY: 通知を受けたウィンドウのスタイル値だけを所有スレッドで照会する
		&& unsafe { wm::GetWindowLongW(window, wm::GWL_STYLE) } as u32 & wm::WS_CHILD != 0
	{
		// サイズが変わると入力欄の幅も変わるため、配置確定後に再計算する
		let event = if message == wm::WM_COMMAND {
			COMMAND
		} else {
			RESIZE
		};
		// SAFETY: 同一画面内の最上位に番号だけを通知する
		unsafe {
			// 親への通知が失われたら不整合のまま処理を続けない
			if wm::PostMessageW(wm::GetAncestor(window, wm::GA_ROOT), event, word, 0) == 0 {
				wm::PostQuitMessage(1);
			}
		}
		return 0;
	}
	let event = match message {
		// 構成の再確認だけを予約し、取り外しの可否を問う通知は OS に委ねる
		wm::WM_DEVICECHANGE if matches!(word as u32, wm::DBT_DEVICEARRIVAL | wm::DBT_DEVICEREMOVECOMPLETE | wm::DBT_DEVNODES_CHANGED) => DEVICES,
		wm::WM_NOTIFY if super::ftp::is_list(word) && param != 0 => {
			// SAFETY: FTP 一覧の同期表示要求の生存中だけ出力先を借用する
			unsafe {
				// 転送一覧の文字列要求だけに応答する
				if (*(param as *const cc::NMHDR)).code == cc::LVN_GETDISPINFOW {
					super::ftp::display(&mut *(param as *mut cc::NMLVDISPINFOW));
					return 0;
				}
				return wm::DefWindowProcW(window, message, word, param);
			}
		}
		wm::WM_NOTIFY if word == super::archive_dialog::LIST && param != 0 => {
			// SAFETY: 書庫一覧の同期通知の種別に従い、呼び出し中だけ対応する構造体を借用する
			unsafe {
				// 書庫ツリーの描画方法を通知元へ返す
				if (*(param as *const cc::NMHDR)).code == cc::NM_CUSTOMDRAW {
					return super::archive_dialog::draw(&*(param as *const cc::NMLVCUSTOMDRAW));
				}
				// 仮想行の内容は必要になった時点で取得する
				if (*(param as *const cc::NMHDR)).code == cc::LVN_GETDISPINFOW {
					super::archive_dialog::display(&mut (*(param as *mut cc::NMLVDISPINFOW)).item);
					return 0;
				}
				return wm::DefWindowProcW(window, message, word, param);
			}
		}
		// ドライブの親は ReBar 内の子なので主画面へ直接通知する
		wm::WM_CONTEXTMENU
			// SAFETY: 通知元のボタン番号を同じ UI スレッドで読み取る
			if (super::DRIVE..super::DRIVE + 26).contains(&(unsafe { wm::GetDlgCtrlID(word as HWND) } as usize)) =>
		{
			// SAFETY: ハンドル値のみを主画面へ渡し、配送先で所有するボタンと照合する
			unsafe { wm::PostMessageW(wm::GetAncestor(window, wm::GA_ROOT), CONTEXT, word, param) };
			return 0;
		}
		// ツリーや一覧からの標準通知を値だけで再配送し、再入中に選択を変更しない
		wm::WM_CONTEXTMENU
			if {
				// SAFETY: WM_CONTEXTMENU の wParam が示す通知元の ID だけを照会する
				let id = unsafe { wm::GetDlgCtrlID(word as HWND) };
				id == 21 || (40..43).contains(&id) || super::ftp::is_list(id as usize)
			} =>
		{
			// SAFETY: 通知元は同一スレッドの子画面。受信時にハンドルを再照合する
			unsafe { wm::PostMessageW(window, CONTEXT, word, param) };
			return 0;
		}
		// 主画面の同じメニューを連続で開いても、閉じた直後に再び表示しない
		wm::WM_COMMAND
			if word==super::KEYS && param==0
			&& window == MAIN_WINDOW.get() && !super::keys::request() =>
		{
			return 0;
		}
		wm::WM_COMMAND => COMMAND,
		// ツリーの選択位置は配送後に再取得する
		wm::WM_NOTIFY
			if matches!(word, super::options::TREE | super::favorite_dialog::TREE | super::editor::notes::TREE)
				&& param != 0
				// SAFETY: ツリーの同期通知中だけ、非 NULL の通知構造体の先頭にある NMHDR を読む
				&& unsafe { (*(param as *const cc::NMHDR)).code } == cc::TVN_SELCHANGEDW =>
		{
			COMMAND
		}
		wm::WM_NOTIFY if param != 0 && (word == 21 || (40..43).contains(&word)) => {
			// SAFETY: 子の同期通知中だけ型に応じた項目を読み、通知のポインターは保持しない
			unsafe {
				let code = (*(param as *const cc::NMHDR)).code;
				let (kind, value) = match (word, code) {
					(40..=42, cc::LVN_GETDISPINFOW) => {
						// SAFETY: 一覧の同期通知が所有する構造体と出力領域に、この呼出し中だけ書き込む
						super::list::display(&mut *(param as *mut cc::NMLVDISPINFOW));
						return 0;
					}
					(40..=42, cc::LVN_BEGINDRAG) => {
						let info = &*(param as *const cc::NMLISTVIEW);
						super::drag_copy::begin(info.hdr.hwndFrom, info.iItem);
						return 0;
					}
					(40..=42, cc::LVN_COLUMNCLICK) => {
						(SORT, (*(param as *const cc::NMLISTVIEW)).iSubItem as isize)
					}
					(21, cc::TVN_ITEMEXPANDINGW) if !super::tree::syncing() => {
						let info = &*(param as *const cc::NMTREEVIEWW);
						// 折り畳み操作で子の再取得を起こさない
						if info.action != cc::TVE_EXPAND {
							return 0;
						}
						(EXPAND, info.itemNew.hItem)
					}
					_ => return wm::DefWindowProcW(window, message, word, param),
				};
				// 通知の送信失敗を終了コードで伝える
				if wm::PostMessageW(window, kind, word, value) == 0 {
					wm::PostQuitMessage(1);
				}
			}
			return 0;
		}
		wm::WM_NOTIFY
			if word == super::bands::ID
				&& param != 0
				&& matches!(
					// SAFETY: ReBar の同期通知中だけ、非 NULL の通知構造体の先頭にある NMHDR を読む
					unsafe { (*(param as *const cc::NMHDR)).code },
					cc::RBN_HEIGHTCHANGE | cc::RBN_ENDDRAG | cc::RBN_LAYOUTCHANGED
				) =>
		{
			RESIZE
		}
		super::editor::READY if super::dispatch_layout(window, true) => return 0,
		wm::WM_SIZE if word == wm::SIZE_MINIMIZED as usize || super::resize_now(window) => {
			return 0;
		}
		wm::WM_SIZE | wm::WM_EXITSIZEMOVE => RESIZE,
		wm::WM_CTLCOLORSTATIC
			if matches!(
				// SAFETY: WM_CTLCOLORSTATIC の lParam が示す描画中の子の ID だけを照会する
				unsafe { wm::GetDlgCtrlID(param as HWND) } as usize,
				super::ACCENT | super::TAB_MARKER
			) =>
		{
			// SAFETY: システム所有の選択色ブラシを描画用に返し、自前では解放しない
			return unsafe { gdi::GetSysColorBrush(gdi::COLOR_HIGHLIGHT) } as LRESULT;
		}
		wm::WM_CLOSE => {
			// 機能画面の閉じる操作は、その画面だけの取消として配送する
			if window != MAIN_WINDOW.get() {
				// SAFETY: 値だけを同じウィンドウに渡す
				unsafe {
					wm::PostMessageW(window, COMMAND, 2, 0);
				}
				return 0;
			}
			// SAFETY: UI ループを抜けた後で Frame が一度だけ破棄する
			unsafe {
				wm::PostQuitMessage(0);
			}
			return 0;
		}
		// SAFETY: OS の引数をそのまま転送し、借用ポインターを保存しない
		_ => return unsafe { wm::DefWindowProcW(window, message, word, param) },
	};
	// SAFETY: 値のみを同じ親へ送る。キューが使えない場合は表示を安全に終了する
	unsafe {
		// 通知を欠落した状態で操作を続けない
		if wm::PostMessageW(window, event, word, 0) == 0 {
			wm::PostQuitMessage(1);
		}
	}
	0
}

//------------------------------------------------------------------------------
/** points ポイントの通常書体を生成し、所有フォントと文字高を返します。解放と失敗時の扱いは make_font_weight と同じです */
//------------------------------------------------------------------------------
pub(super) fn make_font(points: u8) -> io::Result<(HFONT, i32)> {
	make_font_weight(points, false)
}

//------------------------------------------------------------------------------
/**
 * points を固定の論理 DPI で文字高に変換し、bold が true の場合は太字の MS UI Gothic を生成します。
 * 呼び出し元は所有フォントと画素単位の文字高を受け取り、使用を終えたスレッドでフォントを解放します。
 * 生成に失敗したときは既存のフォントや画面を保ちます
 */
//------------------------------------------------------------------------------
pub(super) fn make_font_weight(points: u8, bold: bool) -> io::Result<(HFONT, i32)> {
	let px = (i32::from(points) * 96 + 36) / 72;
	// 強調の指定をフォント作成時の太さに変換する
	let weight = if bold { gdi::FW_BOLD } else { gdi::FW_NORMAL };
	// SAFETY: 終端付きの静的な書体名と負の文字高を指定する
	let font = unsafe {
		gdi::CreateFontW(
			-px,
			0,
			0,
			0,
			weight as i32,
			0,
			0,
			0,
			u32::from(gdi::DEFAULT_CHARSET),
			0,
			0,
			0,
			0,
			w!("MS UI Gothic"),
		)
	};
	check(i32::from(!font.is_null()))?;
	Ok((font, px))
}

//------------------------------------------------------------------------------
/** UI スレッドの親の子と ReBar 配下の操作部品を points に切り替えます。作成失敗時は旧設定を維持します */
//------------------------------------------------------------------------------
pub(super) fn change_font(frame: &mut Frame, points: u8) -> io::Result<()> {
	let (font, px) = make_font(points)?;
	// SAFETY: 同じ UI スレッド上の子を順に切り替え、全ての借用終了後に旧フォントを解放する
	unsafe {
		let mut child = wm::GetWindow(frame.handle, wm::GW_CHILD);
		// 直属の子を末尾までたどり新しい書体にそろえる
		while !child.is_null() {
			wm::SendMessageW(child, wm::WM_SETFONT, font as usize, 1);
			// 操作部品は ReBar 内の各コンテナが所有する
			if wm::GetDlgCtrlID(child) == super::bands::ID as i32 {
				let mut host = wm::GetWindow(child, wm::GW_CHILD);
				// ツールバーの各コンテナを兄弟順に調べる
				while !host.is_null() {
					let mut item = wm::GetWindow(host, wm::GW_CHILD);
					// コンテナ内の末尾まで更新し古い書体への参照を外す
					while !item.is_null() {
						wm::SendMessageW(item, wm::WM_SETFONT, font as usize, 1);
						item = wm::GetWindow(item, wm::GW_HWNDNEXT);
					}
					host = wm::GetWindow(host, wm::GW_HWNDNEXT);
				}
			}
			child = wm::GetWindow(child, wm::GW_HWNDNEXT);
		}
		gdi::DeleteObject(frame.font);
	}
	frame.font = font;
	frame.points = points;
	frame.px = px;
	Ok(())
}

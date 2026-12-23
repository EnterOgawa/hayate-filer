//------------------------------------------------------------------------------
/*!
 * - ファイル: tabs.rs
 * - 概要: タブの復元、ロック、閉じる操作とペイン内外への移動を管理します。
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
//------------------------------------------------------------------------------

use std::io;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{ClientToScreen, PtInRect, ScreenToClient};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
	EnableWindow, GetCapture, ReleaseCapture, SetCapture, SetFocus,
};
use windows_sys::Win32::UI::{Controls as cc, WindowsAndMessaging as wm};

use super::{Key, Pane, Screen, Tab, frame::check, icons, reload};
use crate::settings::{Language, Layout, LockedTab, TAB_LIMIT};

// タブ列に重ねる挿入位置の縦線の幅（ピクセル）。
const MARKER_WIDTH_PX: i32 = 3;

/// 現在のパスだけに有効な画像取得状態です。タブの並べ替えや別ペインへの移動に追従します。
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Image {
	/// パス変更直後または未照会です。
	#[default]
	New,
	/// UI 全体で一意な要求番号です。タブを閉じるかパスを変えると失効します。
	Pending(usize),
	/// 固有画像を取得しないか、取得できなかった場合です。
	Standard,
	/// 画面で共用するイメージリスト内の同じ場所の画像です。
	Custom {
		/// 錠なしの画像です。
		normal: i32,
		/// 濃い青の錠を重ねた画像です。
		locked: i32,
	},
}

impl Image {
	//------------------------------------------------------------------------------
	/** 現在のロックと操作対象に合う画像番号を返します。固有画像がない間も錠を維持します。 */
	//------------------------------------------------------------------------------
	pub(super) fn index(self, is_locked: bool, active: bool) -> i32 {
		// 固有画像には選択時も同じ図柄を使い、通常フォルダだけ開いた画像へ切り替える。
		match (self, is_locked) {
			(Self::Custom { locked, .. }, true) => locked,
			(Self::Custom { normal, .. }, false) => normal,
			(_, true) => icons::LOCKED_IMAGE,
			(_, false) if active => icons::OPEN_IMAGE,
			_ => 0,
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 指定ペインのロック済みタブを保存順で左詰めに復元します。
 *
 * # Arguments
 *
 * pane は面番号、start はロック済みタブがない場合の初期パス、saved は検証済みの位置順の設定です。
 *
 * # Returns
 *
 * 一件以上のタブと、選択する先頭の位置を返します。接続先にはアクセスせず、
 * 復元先の列挙が失敗してもタブのロックと元のパスを保存対象に残します。
 */
//------------------------------------------------------------------------------
pub(super) fn restore(pane: usize, start: &Path, saved: &[LockedTab]) -> (Vec<Tab>, usize) {
	let mut tabs: Vec<_> = saved
		.iter()
		.filter(|item| item.pane == pane)
		.enumerate()
		.map(|(index, item)| Tab {
			id: index as u64,
			path: item.path.clone(),
			locked: true,
			image: Image::New,
			history: Default::default(),
			previous: None,
		})
		.collect();
	// 旧版の保存位置に空きがあっても補完せず、空のペインだけに初期タブを用意する
	if tabs.is_empty() {
		tabs.push(Tab {
			id: 0,
			path: start.to_owned(),
			locked: false,
			image: Image::New,
			history: Default::default(),
			previous: None,
		});
	}
	(tabs, 0)
}

//------------------------------------------------------------------------------
/**
 * 正常終了する画面から配置と非表示面を含むロック済みタブを保存順で返します。
 */
//------------------------------------------------------------------------------
pub(super) fn snapshot(ui: &Screen) -> (Layout, Vec<LockedTab>) {
	let mut saved = Vec::new();
	// 各ペインでロック済みタブだけに連番を付ける
	for (pane, p) in ui.panes.iter().enumerate() {
		// 利用者が選んだ保存対象に限りパスを所有する
		for (position, tab) in p.tabs.iter().filter(|t| t.locked).enumerate() {
			saved.push(LockedTab {
				pane,
				position,
				path: tab.path.clone(),
			});
		}
	}
	(ui.layout, saved)
}

//------------------------------------------------------------------------------
/**
 * 指定ペインで path を開き、追加指定またはロック中は現在地を維持します。
 *
 * # Arguments
 *
 * pane は移動先、path は確定した元のパス、new_tab は常に追加する指定、language は表示言語です。
 *
 * # Errors
 *
 * 画面更新失敗時は終了を要求します。上限時は既存タブを保持します。
 */
//------------------------------------------------------------------------------
pub(super) fn open(
	pane: &mut Pane,
	path: PathBuf,
	new_tab: bool,
	language: Language,
) -> io::Result<()> {
	// 同じ場所への明示的な再移動ではロックタブを増やさない
	if new_tab || (pane.tabs[pane.current].locked && path != pane.tabs[pane.current].path) {
		// 保存形式で表せない位置を作らない
		if pane.tabs.len() >= TAB_LIMIT {
			return Ok(());
		}
		super::list::remember_order(pane);
		// ロックした場所から開いた場合も、元のタブを変更せず履歴で戻れるようにする。
		let mut history = History::default();
		if !new_tab {
			history.back.push(pane.tabs[pane.current].path.clone());
		}
		pane.tabs.push(Tab {
			id: pane.key.generation,
			path,
			locked: false,
			image: Image::New,
			history,
			previous: None,
		});
		pane.current = pane.tabs.len() - 1;
	} else {
		// 同じタブの前の場所へ要求した画像は、応答が遅れて届いても使わない。
		pane.tabs[pane.current].image = Image::New;
		pane.tabs[pane.current].previous = None;
		let tab = &mut pane.tabs[pane.current];
		tab.history.visit(&mut tab.path, path);
	}
	reload(pane, language)
}

//------------------------------------------------------------------------------
/**
 * 指定したタブだけを閉じます。
 *
 * # Arguments
 *
 * pane は対象面、index は対象位置、language は現在の表示言語です。
 *
 * # Errors
 *
 * 選択先を読み直せない場合は画面を終了します。最後の一枚とロック済みは残します。
 */
//------------------------------------------------------------------------------
pub(super) fn close(pane: &mut Pane, index: usize, language: Language) -> io::Result<()> {
	// マウス操作とメニュー操作で同じ保護条件を適用する
	if pane.tabs.len() == 1 || pane.tabs.get(index).is_none_or(|tab| tab.locked) {
		return Ok(());
	}
	pane.tabs.remove(index);
	// 選択より左が閉じた場合は位置だけを補正し、進行中の読込みを保つ
	match index.cmp(&pane.current) {
		std::cmp::Ordering::Less => pane.current -= 1,
		std::cmp::Ordering::Equal => {
			pane.current = index.min(pane.tabs.len() - 1);
			reload(pane, language)?;
		}
		std::cmp::Ordering::Greater => {}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * strip のクライアント座標 point に重なるタブの位置を返します。余白では None です。
 */
//------------------------------------------------------------------------------
pub(super) fn hit(pane: &Pane, point: POINT) -> Option<usize> {
	let mut hit = cc::TCHITTESTINFO {
		pt: point,
		..Default::default()
	};
	// SAFETY: 同一 UI スレッドのタブに構造体一件を同期呼び出しの間だけ渡す
	let index = unsafe { wm::SendMessageW(pane.strip, cc::TCM_HITTEST, 0, &raw mut hit as isize) };
	usize::try_from(index).ok().filter(|&i| i < pane.tabs.len())
}

//------------------------------------------------------------------------------
/**
 * 右クリック位置で指定したタブのロックを反転します。
 *
 * # Returns
 *
 * msg の対象が有効なタブなら true、選択位置は変更しません。
 */
//------------------------------------------------------------------------------
pub(super) fn toggle_at(ui: &mut Screen, msg: &wm::MSG) -> bool {
	let point = POINT {
		x: msg.lParam as i16 as i32,
		y: (msg.lParam >> 16) as i16 as i32,
	};
	// 別のペインの選択や非表示タブには影響させない
	if let Some(p) = ui.panes[..ui.layout.count]
		.iter_mut()
		.find(|p| p.strip == msg.hwnd)
		&& let Some(index) = hit(p, point)
	{
		p.tabs[index].locked ^= true;
		return true;
	}
	false
}

//------------------------------------------------------------------------------
/**
 * カーソルの下のタブ右端にだけ閉じるボタンを表示します。
 *
 * # Arguments
 *
 * ui は対象の画面で、閉じる対象をペインとタブ ID の組で保持します。
 *
 * # Errors
 *
 * ボタンを配置できない場合は更新を中断します。
 */
//------------------------------------------------------------------------------
pub(super) fn hover(ui: &mut Screen) -> io::Result<()> {
	// ドラッグの途中に閉じるボタンを重ねない
	if ui.tab_drag.is_some() {
		return Ok(());
	}
	let mut point = POINT::default();
	// SAFETY: 現在の画面座標を POINT 一件に取得し、位置にあるウィンドウを借用する
	let window = unsafe {
		// 座標が不明な場合は別のタブを誤って閉じない
		if wm::GetCursorPos(&mut point) == 0 {
			return Ok(());
		}
		wm::WindowFromPoint(point)
	};
	// ボタン自身に重なった場合も元のタブを検査し続ける
	for (index, pane) in ui.panes[..ui.layout.count].iter().enumerate() {
		// 別ウィンドウの背後にあるタブを候補に含めない
		if window != pane.strip && window != ui.close_button {
			continue;
		}
		let mut local = point;
		// SAFETY: 親の存続中に借用する子と有効な座標一件
		check(unsafe { ScreenToClient(pane.strip, &mut local) })?;
		// タブの余白には閉じるボタンを置かない
		let Some(pos) = hit(pane, local) else {
			continue;
		};
		let target = (index, pane.tabs[pos].id);
		// 移動中も同じボタンを再表示せず、押下状態を維持する
		if ui.hover == Some(target) {
			return Ok(());
		}
		let mut rect = RECT::default();
		// SAFETY: タブ位置を検証済みで、出力先は同期呼び出し中有効な RECT
		check(unsafe {
			wm::SendMessageW(pane.strip, cc::TCM_GETITEMRECT, pos, &raw mut rect as isize)
		} as i32)?;
		let mut at = POINT {
			x: rect.right - 18,
			y: (rect.top + rect.bottom - 16) / 2,
		};
		// SAFETY: 同じ親の子同士で座標を変換し、親所有のボタンを前面に置く
		unsafe {
			check(ClientToScreen(pane.strip, &mut at))?;
			check(ScreenToClient(ui.frame.handle, &mut at))?;
			EnableWindow(
				ui.close_button,
				i32::from(pane.tabs.len() > 1 && !pane.tabs[pos].locked),
			);
			check(wm::SetWindowPos(
				ui.close_button,
				wm::HWND_TOP,
				at.x,
				at.y,
				16,
				16,
				wm::SWP_NOACTIVATE | wm::SWP_SHOWWINDOW,
			))?;
		}
		ui.hover = Some(target);
		return Ok(());
	}
	hide(ui);
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 再配置やカーソル離脱時に閉じる対象を破棄し、表示中のボタンを隠します。
 */
//------------------------------------------------------------------------------
pub(super) fn hide(ui: &mut Screen) {
	// 同じ非表示操作を繰り返さない
	if ui.hover.take().is_some() {
		// SAFETY: UI 所有の子を非表示にする。戻り値は以前の表示状態
		unsafe {
			wm::ShowWindow(ui.close_button, wm::SW_HIDE);
		}
	}
}

/// 移動が確定するまで保持する押下時の情報です。
#[derive(Clone, Copy)]
pub(super) struct Drag {
	/// ドラッグ元のペイン番号。
	pane: usize,
	/// 押したタブの選択直後の識別子と読込世代。
	key: Key,
	/// クリックと移動を区別するタブ列内の起点。
	start: POINT,
}

/// ドラッグ先のタブ列と、挿入位置を示す縦線の配置です。
struct Destination {
	/// 表示中のペイン番号。
	pane: usize,
	/// 移動後に選択するタブの位置。
	index: usize,
	/// 移動先のタブ列を基準とした縦線の左上（ピクセル）。
	marker: POINT,
	/// 縦線の高さ（ピクセル）。
	height: i32,
}

//------------------------------------------------------------------------------
/**
 * 表示中のタブ列から挿入位置と縦線の座標を求めます。
 *
 * # Arguments
 *
 * UI スレッドで `ui` の各タブ列を参照します。`point` は `drag` の捕捉元のクライアント座標です。
 *
 * # Returns
 *
 * 列外、移動なし、別ペインの上限到達、座標取得失敗の場合は状態を変更せず `None` を返します。
 */
//------------------------------------------------------------------------------
fn destination(ui: &Screen, drag: Drag, point: POINT) -> Option<Destination> {
	let mut screen = point;
	// SAFETY: 捕捉元は親が所有する子で、変換先は呼び出し中有効な座標一件
	if unsafe { ClientToScreen(ui.panes[drag.pane].strip, &mut screen) } == 0 {
		return None;
	}
	// 非表示のタブ列は古い矩形を保持するため、表示中の面だけを調べる
	let (pane_index, local, area) =
		ui.panes[..ui.layout.count]
			.iter()
			.enumerate()
			.find_map(|(index, pane)| {
				let mut local = screen;
				let mut area = RECT::default();
				// SAFETY: UI 所有の子ごとにローカルの座標と矩形を一件ずつ同期照会する
				let inside = unsafe {
					ScreenToClient(pane.strip, &mut local) != 0
						&& wm::GetClientRect(pane.strip, &mut area) != 0
						&& PtInRect(&area, local) != 0
				};
				inside.then_some((index, local, area))
			})?;
	let pane = &ui.panes[pane_index];
	let same = pane_index == drag.pane;
	// SAFETY: システムのドラッグ開始幅と高さを取得する。座標は符号付き16ビットから拡張済み
	let moved = unsafe {
		(point.x - drag.start.x).abs() >= wm::GetSystemMetrics(wm::SM_CXDRAG).max(1)
			|| (!same
				&& (point.y - drag.start.y).abs() >= wm::GetSystemMetrics(wm::SM_CYDRAG).max(1))
	};
	// 単純なクリックや、受け入れられないペインには縦線を出さない
	if !moved || (!same && pane.tabs.len() >= TAB_LIMIT) {
		return None;
	}

	let mut rect = RECT::default();
	let target = hit(pane, local);
	// 余白では末尾タブの右端を基準にする
	let index = target.unwrap_or(pane.tabs.len() - 1);
	// SAFETY: 有効なタブの位置を同期照会し、出力先は呼び出し中だけ貸し出す
	if unsafe {
		wm::SendMessageW(
			pane.strip,
			cc::TCM_GETITEMRECT,
			index,
			&raw mut rect as isize,
		)
	} == 0
		|| (same && (index == pane.current || (target.is_none() && local.x < rect.right)))
	{
		return None;
	}
	// 同じ列では元のタブを抜く分を考慮し、従来どおり移動方向の側に挿入する
	let after = if same {
		index > pane.current
	} else {
		target.is_none() || local.x >= rect.left.midpoint(rect.right)
	};
	// 端のタブが一部だけ見えるときも縦線を移動先の列に収める
	let edge = if after { rect.right } else { rect.left };
	Some(Destination {
		pane: pane_index,
		index: index + usize::from(!same && after),
		marker: POINT {
			x: (edge - MARKER_WIDTH_PX / 2).clamp(0, (area.right - MARKER_WIDTH_PX).max(0)),
			y: rect.top,
		},
		height: rect.bottom - rect.top,
	})
}

//------------------------------------------------------------------------------
/**
 * 押下時のタブを指定位置へ移し、移動先を操作対象にします。
 *
 * # Arguments
 *
 * UI スレッドで `ui` の選択中のタブと `drag` の一致を確認し、解放位置から求めた `target` を渡します。
 *
 * # Errors
 *
 * 再表示に失敗した場合は移動後の状態で画面処理を中止します。列挙は非同期で再要求します。
 */
//------------------------------------------------------------------------------
fn move_tab(ui: &mut Screen, drag: Drag, target: Destination) -> io::Result<()> {
	let source = &mut ui.panes[drag.pane];
	if drag.pane != target.pane {
		super::list::remember_order(source);
	}
	let mut tab = source.tabs.remove(source.current);
	// 同じ列の並べ替えでは一覧・タブ ID・読み込み世代をそのまま維持する
	if drag.pane == target.pane {
		source.tabs.insert(target.index, tab);
		source.current = target.index;
		return super::view::tabs(source, true, ui.tab_images);
	}

	// 最後の一枚も移せるよう、空いたペインだけに未ロックの開始タブを補う
	if source.tabs.is_empty() {
		source.tabs.push(Tab {
			id: source.key.generation,
			path: ui.start_path.clone(),
			locked: false,
			image: Image::New,
			history: Default::default(),
			previous: None,
		});
	}
	source.current = source.current.min(source.tabs.len() - 1);
	let destination = &mut ui.panes[target.pane];
	// ID はペインごとに採番する。新規タブと同様、次の再読込前の未使用世代を使う
	tab.id = destination.key.generation;
	super::list::remember_order(destination);
	destination.tabs.insert(target.index, tab);
	destination.current = target.index;
	ui.active = target.pane;
	ui.navigation.cancel();
	super::status::clear_notice(ui);
	// 両面の旧要求を無効にし、移動後の選択に対応する一覧だけを受け取る
	reload(&mut ui.panes[drag.pane], ui.layout.language)?;
	reload(&mut ui.panes[target.pane], ui.layout.language)?;
	// SAFETY: 移動先は同じ UI スレッドで所有する表示中の一覧
	unsafe { SetFocus(ui.panes[target.pane].list) };
	super::view::sync(ui)
}

//------------------------------------------------------------------------------
/** 捕捉と縦線を解除します。他のウィンドウへ捕捉が移った場合は解放しません。 */
//------------------------------------------------------------------------------
fn cancel_drag(ui: &mut Screen) {
	// 取消と確定で同じ後始末を一度だけ行う
	if let Some(drag) = ui.tab_drag.take() {
		// SAFETY: 画面が所有する子だけを操作し、捕捉が移った場合は新しい所有者に任せる
		unsafe {
			wm::ShowWindow(ui.tab_marker, wm::SW_HIDE);
			// 他の操作が新たに取得した捕捉は解除しない
			if GetCapture() == ui.panes[drag.pane].strip {
				ReleaseCapture();
			}
		}
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドでタブの選択とドラッグ操作を処理します。
 * 表示中のタブ列で左ボタンを離した時だけ移動を確定します。取消・捕捉喪失時は順序を保ちます。
 *
 * # Arguments
 *
 * `ui` は捕捉状態を保持する画面、`msg` は配送前のメッセージです。
 *
 * # Returns
 *
 * 入力を消費した場合は真、通常の配送を続ける場合は偽を返します。
 *
 * # Errors
 *
 * 縦線の配置や確定後の再表示に失敗した場合は UI ループへエラーを返します。
 */
//------------------------------------------------------------------------------
pub(super) fn drag_input(ui: &mut Screen, msg: &wm::MSG) -> io::Result<bool> {
	let point = POINT {
		x: msg.lParam as i16 as i32,
		y: (msg.lParam >> 16) as i16 as i32,
	};
	// 移動中は別のペイン上でも捕捉元へ届くマウス入力を使用する
	if let Some(drag) = ui.tab_drag {
		let pane = &ui.panes[drag.pane];
		// SAFETY: 同一スレッドの捕捉先を比較するだけで、外部のハンドルを操作しない
		let lost = unsafe { GetCapture() } != pane.strip;
		// 捕捉元や対象の変更、別操作の開始時には移動を取り消す
		if lost
			|| ui.active != drag.pane
			|| pane.key != drag.key
			// タブ選択に伴うアドレス欄の自動更新通知では取り消さない
			|| (msg.message == super::frame::COMMAND && msg.wParam <= u16::MAX as usize)
			|| matches!(
				msg.message,
				wm::WM_KEYDOWN
					| wm::WM_SYSKEYDOWN
					| wm::WM_CANCELMODE
					| wm::WM_RBUTTONDOWN
					| wm::WM_LBUTTONDOWN
			) {
			cancel_drag(ui);
			return Ok(!lost && msg.message == wm::WM_KEYDOWN && msg.wParam == 27);
		}
		// タイマーや他の子の通知は通常のループへ戻す
		if msg.hwnd != pane.strip || !matches!(msg.message, wm::WM_MOUSEMOVE | wm::WM_LBUTTONUP) {
			return Ok(false);
		}
		let target = destination(ui, drag, point);
		// 最後に表示した縦線と異なる場所で解放されても、実際の解放位置を使う
		if msg.message == wm::WM_LBUTTONUP {
			cancel_drag(ui);
			// 有効な移動先がなければ押下時の選択だけを残す
			if let Some(target) = target {
				move_tab(ui, drag, target)?;
			}
			return Ok(true);
		}
		// 移動中は候補のタブ列にだけ縦線を重ねる
		if let Some(target) = target {
			let mut at = target.marker;
			// SAFETY: UI 所有のタブ列から親へ座標を変換し、縦線を非アクティブのまま重ねる
			unsafe {
				check(ClientToScreen(ui.panes[target.pane].strip, &mut at))?;
				check(ScreenToClient(ui.frame.handle, &mut at))?;
				check(wm::SetWindowPos(
					ui.tab_marker,
					wm::HWND_TOP,
					at.x,
					at.y,
					MARKER_WIDTH_PX,
					target.height,
					wm::SWP_NOACTIVATE | wm::SWP_SHOWWINDOW,
				))?;
			}
		} else {
			// SAFETY: 同じ画面の縦線だけを非表示にする
			unsafe { wm::ShowWindow(ui.tab_marker, wm::SW_HIDE) };
		}
		return Ok(true);
	}
	// 左ボタンの押下だけをドラッグの開始候補にする
	if msg.message != wm::WM_LBUTTONDOWN {
		return Ok(false);
	}
	// 複数面を表示していれば、一枚だけのペインからも移動を開始できる
	let Some(index) = ui.panes[..ui.layout.count]
		.iter()
		.position(|pane| pane.strip == msg.hwnd && (ui.layout.count > 1 || pane.tabs.len() > 1))
	else {
		return Ok(false);
	};
	let pane = &ui.panes[index];
	// 余白を押した場合は通常のタブ列の処理に任せる
	let Some(source) = hit(pane, point) else {
		return Ok(false);
	};
	let id = pane.tabs[source].id;
	hide(ui);
	// SAFETY: 選択可能なタブを所有スレッドで指定し、通常のクリックと同じ選択処理へ渡す
	unsafe {
		SetFocus(msg.hwnd);
		wm::SendMessageW(msg.hwnd, cc::TCM_SETCURSEL, source, 0);
	}
	super::input(ui, msg)?;
	let key = ui.panes[index].key;
	// 選択できなかった場合、押下前のタブを誤って移動しない
	if key.tab != id {
		return Ok(true);
	}
	// SAFETY: 有効なタブ列で捕捉に成功した場合だけ、その後の外側の操作も追跡する
	unsafe {
		SetCapture(msg.hwnd);
		// 所有権を取得できた場合だけ、押下時の対象と世代を記録する
		if GetCapture() == msg.hwnd {
			ui.tab_drag = Some(Drag {
				pane: index,
				key,
				start: point,
			});
		}
	}
	Ok(true)
}

/// タブと一緒に移動する直近のパス。再起動時には破棄します。
#[derive(Default)]
pub(super) struct History {
	/// 古いものを先頭にした戻り先。
	back: Vec<PathBuf>,
	/// 戻る操作で退避した進み先。
	forward: Vec<PathBuf>,
}
impl History {
	/** 通常の移動時に現在地を保存し、同じ場所の再表示では進み先を残します。 */
	fn visit(&mut self, current: &mut PathBuf, next: PathBuf) {
		if *current != next {
			if self.back.len() >= 100 {
				self.back.remove(0);
			}
			self.back.push(std::mem::replace(current, next));
			self.forward.clear();
		}
	}
	/** forward 方向に履歴があれば現在地と交換し、端では何も変更せず偽を返します。 */
	fn step(&mut self, current: &mut PathBuf, forward: bool) -> bool {
		let (from, to) = if forward {
			(&mut self.forward, &mut self.back)
		} else {
			(&mut self.back, &mut self.forward)
		};
		let Some(path) = from.pop() else { return false };
		to.push(std::mem::replace(current, path));
		true
	}
}
//------------------------------------------------------------------------------
/** 操作中のタブで、戻る・進むをそれぞれ実行できるかを順に返します。 */
//------------------------------------------------------------------------------
pub(super) fn travel_state(pane: &Pane) -> [bool; 2] {
	let tab = &pane.tabs[pane.current];
	[
		!tab.locked && !tab.history.back.is_empty(),
		!tab.locked && !tab.history.forward.is_empty(),
	]
}

/** ロックしていない表示中のタブだけ履歴を移動し、移動後の一覧とアイコンを再要求します。 */
pub(super) fn travel(pane: &mut Pane, forward: bool, language: Language) -> io::Result<()> {
	let tab = &mut pane.tabs[pane.current];
	if !tab.locked && tab.history.step(&mut tab.path, forward) {
		tab.image = Image::New;
		tab.previous = None;
		reload(pane, language)?;
	}
	Ok(())
}

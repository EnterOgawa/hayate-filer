//------------------------------------------------------------------------------
/*!
 * - ファイル: viewer.rs
 * - 概要: 選択した画像を別画面で表示し、回転、拡大縮小と印刷を提供します。
 * - バージョン: 01.05.01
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

pub(super) mod gallery;
mod image;
mod layout;
mod print;
mod transform;

use std::{
	io,
	path::Path,
	sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
};

use windows_sys::{
	Win32::{
		Foundation::HWND,
		Graphics::Gdi as gdi,
		System::SystemServices::{SS_BITMAP, SS_CENTERIMAGE, SS_NOPREFIX, SS_NOTIFY},
		UI::{Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
	},
	core::w,
};

use super::{
	Screen,
	frame::{self, check},
	keys, wide,
	workset_dialog::{self, Modal},
};
use crate::language::Labels;
use image::{Image, Preview};
use print::Printer;
use transform::View;

// 所有者付き画面の WM_CLOSE も共通の取り消し番号で受け付ける。
const CLOSE: usize = 2;
const CANVAS: usize = 1080;
const STATUS: usize = 1081;
const LEFT: usize = 1082;
const RIGHT: usize = 1083;
const SMALLER: usize = 1084;
const LARGER: usize = 1085;
const FIT: usize = 1086;
const ACTUAL: usize = 1087;
const PRINT: usize = 1088;
const POLL: usize = 1;

//------------------------------------------------------------------------------
/** 対応形式の拡張子だけを大文字小文字を区別せず判定します。ファイルにはアクセスしません。 */
//------------------------------------------------------------------------------
pub(super) fn supports(path: &Path) -> bool {
	path.extension().is_some_and(|extension| {
		[
			"jpg", "jpeg", "jpe", "jfif", "png", "bmp", "gif", "tif", "tiff",
		]
		.iter()
		.any(|kind| extension.eq_ignore_ascii_case(kind))
	})
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで開始時に選択した画像の専用画面を開きます。
 *
 * # Arguments
 *
 * - slot は主画面のループが所有する画像画面の格納先です。
 * - ui は所有者、フォント、表示言語と、追従を開始する前の選択を提供します。
 * - path は表示対象の絶対パスです。ワーカーは開始時の値を所有します。
 *
 * # Errors
 *
 * 画面生成に失敗しても主画面の操作は維持します。読み込みと印刷の失敗は
 * 画面内で通知します。閉じた後も元画像と一覧は変更しません。
 */
//------------------------------------------------------------------------------
pub(super) fn open(slot: &mut Option<Viewer>, ui: &Screen, path: &Path) -> io::Result<()> {
	// 表示中の画面を再利用して画像だけを切り替える
	if let Some(v) = slot {
		v.change(path)?;
		v.initial_selection = selected_image(ui).filter(|p| p != path);
		// SAFETY: UI スレッドが所有する既存の画面を再利用する。
		unsafe {
			wm::SetForegroundWindow(v.owner);
		}
		return Ok(());
	}
	let labels = ui.layout.language.labels();
	let bounds = dialog_size(ui);
	let modal = workset_dialog::create(ui, labels.viewer_title, bounds)?;
	let owner = modal.handle;
	let result = (|| -> io::Result<Viewer> {
		let controls = Controls::new(&modal, labels, bounds)?;
		layout::install(owner, modal.units)?;
		let worker = Worker::start(path)?;
		let (font, _) = frame::make_font(ui.frame.points)?;
		// 主画面のフォント交換に備え、全ての子を専用フォントへ切り替える。
		for child in controls.buttons.iter().copied().chain([
			controls.close,
			controls.status,
			controls.canvas,
		]) {
			// SAFETY: 同一画面の子だけに貸し、全ての子の破棄後に Viewer が解放する。
			unsafe {
				wm::SendMessageW(child, wm::WM_SETFONT, font as usize, 0);
			}
		}
		Ok(Viewer {
			owner,
			font,
			controls,
			worker,
			labels,
			path: path.to_owned(),
			view: View::default(),
			shown: View::default(),
			source: None,
			mouse: Mouse::default(),
			phase: Phase::Idle,
			resize_after_print: false,
			print_requested: false,
			closing: false,
			initial_selection: selected_image(ui).filter(|p| p != path),
			pending: None,
		})
	})();
	let mut viewer = match result {
		Ok(v) => v,
		Err(error) => {
			// SAFETY: 所有権を移せなかった非表示画面と生成済みの子だけを破棄する。
			unsafe {
				wm::DestroyWindow(owner);
			}
			return Err(error);
		}
	};
	viewer.load()?;
	// SAFETY: 画像の生成に成功した同一スレッドの画面と閉じるボタンを使用する。
	unsafe {
		wm::ShowWindow(owner, super::viewer_size::Kind::Image.prepare(owner));
		kb::SetFocus(viewer.controls.close);
	}
	*slot = Some(viewer);
	Ok(())
}

//------------------------------------------------------------------------------
/** フォントの拡大時にも操作部を残し、所有者側モニターの作業領域に合わせて初期寸法を返します。 */
//------------------------------------------------------------------------------
pub(super) fn dialog_size(ui: &Screen) -> (i32, i32) {
	dialog_size_with_limit(ui, 880, 620)
}

//------------------------------------------------------------------------------
/** UI スレッドで主画面の作業領域を調べ、指定の上限内で初期寸法を返します。取得できなければ標準寸法を使います。 */
//------------------------------------------------------------------------------
pub(super) fn dialog_size_with_limit(ui: &Screen, width: i32, height: i32) -> (i32, i32) {
	let mut info = gdi::MONITORINFO {
		cbSize: size_of::<gdi::MONITORINFO>() as u32,
		..Default::default()
	};
	// SAFETY: 親画面からシステム所有のモニターを取得し、サイズを初期化した出力先を貸す。
	let ok = unsafe {
		let monitor = gdi::MonitorFromWindow(ui.frame.handle, gdi::MONITOR_DEFAULTTONEAREST);
		gdi::GetMonitorInfoW(monitor, &mut info)
	};
	// モニター情報が使えないときにも操作可能な寸法で開く。
	if ok == 0 {
		return (720, 480);
	}
	let work = info.rcWork;
	let unit = ui.frame.px.max(12);
	(
		((work.right - work.left - 48) * 12 / unit).clamp(584, width.max(584)),
		((work.bottom - work.top - 96) * 12 / unit).clamp(240, height.max(240)),
	)
}

/// UI スレッドでの監視中にワーカーへ渡す一件分の要求です。
enum Request {
	/// 画面の表示枠だけを生成します。
	Draw(View, (i32, i32)),
	/// 選択されたプリンターと操作時点の表示方向を固定します。
	Print(Printer, View),
}

/// 一件分の処理結果です。切断された場合、未表示の画像は自動解放されます。
enum Reply {
	/// 元の画像寸法と画面用の画像です。
	Ready((i32, i32), Preview),
	/// 印刷ジョブを送信済みです。
	Printed,
}

/// 一つの画面に固有の上限付き経路です。要求側の切断で作業ループを終了します。
struct Worker {
	/// 未完了の要求は一つだけにし、連続操作は UI 上でまとめます。
	requests: SyncSender<Request>,
	/// 受信時は待たず、閉じる際には読み込み中の結果も破棄します。
	replies: Receiver<io::Result<Reply>>,
}

impl Worker {
	//------------------------------------------------------------------------------
	/** 対象のパスを固定し、一枚のデコードから始めます。起動失敗時は経路を閉じます。 */
	//------------------------------------------------------------------------------
	fn start(path: &Path) -> io::Result<Self> {
		let (requests, rx) = mpsc::sync_channel(1);
		let (tx, replies) = mpsc::sync_channel(1);
		let name = path.to_owned();
		std::thread::Builder::new()
			.name("image-viewer".to_owned())
			.spawn(move || {
				// 最初の要求を受け取ってから読み込む。失敗も同じ受信経路へ返す。
				let Ok(mut request) = rx.recv() else {
					return;
				};
				let source = match Image::load(&name) {
					Ok(image) => image,
					Err(error) => {
						// 読み込み中に閉じた画面へは結果を通知する必要がない。
						let _ = tx.send(Err(error));
						return;
					}
				};
				// 画面ごとの送信側が閉じたら画像と GDI+ を所有スレッドで解放する。
				loop {
					// 表示と印刷は同じデコード結果を順番に参照し、元ファイルを開き直さない。
					let result = match request {
						Request::Draw(view, area) => source
							.preview(area, view)
							.map(|bmp| Reply::Ready(source.size, bmp)),
						Request::Print(printer, view) => {
							source.print(printer, view).map(|()| Reply::Printed)
						}
					};
					// UI が終了したときは未表示のビットマップもここで回収する。
					if tx.send(result).is_err() {
						break;
					}
					// 閉じる操作は要求経路の閉鎖で通知される。
					let Ok(next) = rx.recv() else {
						break;
					};
					request = next;
				}
			})?;
		Ok(Self { requests, replies })
	}

	//------------------------------------------------------------------------------
	/** 同時に一件だけ受け付けます。監視を開始できない場合、印刷を含めた処理を実行しません。 */
	//------------------------------------------------------------------------------
	fn submit(&self, owner: HWND, request: Request) -> io::Result<()> {
		check(i32::from(
			// SAFETY: UI 所有の画面に登録し、コールバックやポインターを渡さない。
			unsafe { wm::SetTimer(owner, POLL, 25, None) } != 0,
		))?;
		self.requests
			.try_send(request)
			.map_err(|_| io::ErrorKind::BrokenPipe.into())
	}
}

/// UI スレッドが画面の生存中に借用するコントロールと、表示中の画像です。
struct Controls {
	/// 親が所有する画像用 STATIC です。
	canvas: HWND,
	/// 画面に設定した元の画像です。STATIC が複製した場合は両方を回収します。
	displayed: Option<Preview>,
	/// 画面用の描画寸法です。
	area: (i32, i32),
	/// 読み込み・表示・印刷状態を表示します。
	status: HWND,
	/// 読み込み前と印刷中は操作を制限します。
	buttons: Vec<HWND>,
	/// 読み込み中でも閉じることができるボタンです。
	close: HWND,
}

impl Controls {
	//------------------------------------------------------------------------------
	/** 共通の画面で指定寸法に子を作り、生成途中の失敗時は親に回収を任せます。 */
	//------------------------------------------------------------------------------
	fn new(modal: &Modal<'_>, t: &Labels, (width, height): (i32, i32)) -> io::Result<Self> {
		let mut buttons = Vec::new();
		let mut x = 10;
		let button_width = ((width - 20 - 7 * 5) / 8).min(90);
		// 操作を上端、画像を中央、状態欄を下端に配置する。
		for (id, label) in [
			(LEFT, t.viewer_left),
			(RIGHT, t.viewer_right),
			(SMALLER, t.viewer_out),
			(LARGER, t.viewer_in),
			(FIT, t.viewer_fit),
			(ACTUAL, "100%"),
			(PRINT, t.viewer_print),
		] {
			let button = modal.place(
				w!("BUTTON"),
				label,
				wm::WS_TABSTOP,
				id,
				(x, 8, button_width, 26),
			)?;
			buttons.push(button);
			x += button_width + 5;
		}
		let close = modal.place(
			w!("BUTTON"),
			t.viewer_close,
			wm::WS_TABSTOP,
			CLOSE,
			(width - button_width - 10, 8, button_width, 26),
		)?;
		let canvas = modal.place(
			w!("STATIC"),
			"",
			SS_BITMAP | SS_CENTERIMAGE | SS_NOTIFY,
			CANVAS,
			(10, 42, width - 20, height - 72),
		)?;
		let status = modal.place(
			w!("STATIC"),
			t.viewer_loading,
			SS_NOPREFIX,
			STATUS,
			(10, height - 23, width - 20, 20),
		)?;
		let controls = Self {
			canvas,
			displayed: None,
			area: (
				(width - 20) * modal.units / 12,
				(height - 72) * modal.units / 12,
			),
			status,
			buttons,
			close,
		};
		controls.enable(false);
		Ok(controls)
	}

	//------------------------------------------------------------------------------
	/** 表示と印刷の各ボタンを同時に切り替えます。閉じる操作は別管理です。 */
	//------------------------------------------------------------------------------
	fn enable(&self, enabled: bool) {
		// UI 所有の各ボタンを同じ状態へそろえる。
		for &button in &self.buttons {
			// SAFETY: 共通画面の子を生成したスレッド上だけで変更する。
			unsafe { kb::EnableWindow(button, i32::from(enabled)) };
		}
	}

	//------------------------------------------------------------------------------
	/** 同期的に画像を付け替え、STATIC がアルファ付き画像を複製した場合も旧画像を回収します。 */
	//------------------------------------------------------------------------------
	fn replace(&mut self, next: Option<Preview>) {
		let raw = next.as_ref().map_or(0, |bmp| bmp.0 as isize);
		// SAFETY: UI 所有の STATIC に借用させ、次の入れ替え時まで元のハンドルを保持する。
		let previous = unsafe {
			wm::SendMessageW(
				self.canvas,
				wm::STM_SETIMAGE,
				wm::IMAGE_BITMAP as usize,
				raw,
			)
		};
		// OS が複製した画像は元と異なるため、取り外した側で別途破棄する。
		if previous != 0
			&& self
				.displayed
				.as_ref()
				.is_none_or(|old| old.0 as isize != previous)
		{
			drop(Preview(previous as gdi::HBITMAP));
		}
		self.displayed = next;
	}

	//------------------------------------------------------------------------------
	/** 状態を MS UI Gothic の子に反映します。失敗しても画像とファイルは変更しません。 */
	//------------------------------------------------------------------------------
	fn notice(&self, message: &str) -> io::Result<()> {
		// SAFETY: 終端済み UTF-16 を同期中だけ貸し、子が内容を複製する。
		check(unsafe { wm::SetWindowTextW(self.status, wide(message).as_ptr()) })
	}
}

/// 処理中の描画条件と、印刷の完了待ちを別々に管理します。
#[derive(Clone, Copy, PartialEq)]
enum Phase {
	/// 直近の結果を表示済みです。
	Idle,
	/// 要求時に確定した条件です。後続の操作があれば描画結果を更新します。
	Drawing(View, (i32, i32)),
	/// 確定した印刷は画面終了要求でも破棄しません。
	Printing,
}

//------------------------------------------------------------------------------
/** 操作ボタンとキーボードを共通の番号に変換します。対象外は標準処理へ渡します。 */
//------------------------------------------------------------------------------
fn command(msg: &wm::MSG) -> Option<usize> {
	// 親クラスがコピーしたボタン通知と WM_CLOSE は同じ番号で受け付ける。
	if msg.message == frame::COMMAND {
		return Some(msg.wParam & 0xffff);
	}
	// 編集欄のない画面でキーを押した時だけ割り当てを判定する。
	if msg.message != wm::WM_KEYDOWN {
		return None;
	}
	let key = keys::pressed(msg.wParam);
	// キー長押しで不用意に印刷を繰り返さない。
	match key.code {
		kb::VK_ESCAPE => Some(CLOSE),
		kb::VK_ADD | kb::VK_OEM_PLUS => Some(LARGER),
		kb::VK_SUBTRACT | kb::VK_OEM_MINUS => Some(SMALLER),
		kb::VK_0 | kb::VK_NUMPAD0 => Some(FIT),
		kb::VK_R if key.shift => Some(LEFT),
		kb::VK_R => Some(RIGHT),
		kb::VK_P if key.ctrl && msg.lParam & (1 << 30) == 0 => Some(PRINT),
		_ => None,
	}
}

/// 一枚の表示中だけ蓄積するマウスの移動とホイールの端数です。
#[derive(Default)]
struct Mouse {
	/// マウス捕捉開始後の直近の座標です。
	drag: Option<(i32, i32)>,
	/// ホイール一目盛りに達しない回転量です。
	wheel: i32,
}

impl Mouse {
	//------------------------------------------------------------------------------
	/** キャンバスの捕捉とホイール操作だけを処理し、表示範囲内で移動または拡大縮小します。 */
	//------------------------------------------------------------------------------
	fn update(
		&mut self,
		msg: &wm::MSG,
		ui: &Controls,
		source: (i32, i32),
		view: &mut View,
	) -> bool {
		// ホイールはボタンにフォーカスがあってもこの画面の倍率に反映する。
		if msg.message == wm::WM_MOUSEWHEEL {
			self.wheel += i32::from((msg.wParam >> 16) as i16);
			// 高精度ホイールの端数は保持し、一目盛りごとに一段階だけ変える。
			while self.wheel.abs() >= wm::WHEEL_DELTA as i32 {
				view.zoom(source, ui.area, self.wheel > 0);
				self.wheel -= self.wheel.signum() * wm::WHEEL_DELTA as i32;
			}
			return true;
		}
		// 他の子のボタン操作を奪わない。
		if msg.hwnd != ui.canvas {
			return false;
		}
		let point = (msg.pt.x, msg.pt.y);
		// 捕捉が失われた後の移動はスクロールに使用しない。
		match msg.message {
			wm::WM_LBUTTONDOWN => {
				// SAFETY: UI が所有する子に限り一時的に捕捉する。子の破棄でも解除される。
				unsafe { kb::SetCapture(ui.canvas) };
				self.drag = Some(point);
			}
			// SAFETY: 現スレッドの借用中の捕捉先を比較するだけである。
			wm::WM_MOUSEMOVE if unsafe { kb::GetCapture() } == ui.canvas => {
				// 捕捉開始後の差分だけを表示原点に加算する。
				if let Some((x, y)) = self.drag.replace(point) {
					view.pan(source, ui.area, (point.0 - x, point.1 - y));
				}
			}
			wm::WM_LBUTTONUP => {
				self.drag = None;
				// SAFETY: 自分のキャンバスを捕捉しているときに限り解除する。
				unsafe {
					// 描画領域自身のマウス捕捉だけを解除する
					if kb::GetCapture() == ui.canvas {
						kb::ReleaseCapture();
					}
				}
			}
			_ => return false,
		}
		true
	}
}

//------------------------------------------------------------------------------
/// 主画面とメッセージループを共有する画像画面です。UI スレッドでのみ保持します。
pub(super) struct Viewer {
	/// 自身が所有する画面です。
	owner: HWND,
	/// 主画面の設定変更から独立したフォントです。
	font: gdi::HFONT,
	/// 操作ボタンと表示領域です。
	controls: Controls,
	/// 現在の画像に対応する専用通信路です。
	worker: Worker,
	/// 表示開始時の言語です。
	labels: &'static Labels,
	/// 読み込みを開始した画像の絶対パスです。
	path: std::path::PathBuf,
	/// 処理中に選択された最後の画像です。
	pending: Option<std::path::PathBuf>,
	/// 次に表示する条件です。
	view: View,
	/// 表示済みの条件です。
	shown: View,
	/// 読み込み成功時の画像寸法です。
	source: Option<(i32, i32)>,
	/// ホイールとドラッグの状態です。
	mouse: Mouse,
	/// ワーカーの処理段階です。
	phase: Phase,
	/// 印刷処理と重なった寸法変更を終了後に一度だけ描画します。
	resize_after_print: bool,
	/// 最新の描画後に印刷します。
	print_requested: bool,
	/// 印刷終了後に閉じます。
	closing: bool,
	/// 書庫などから明示的に開いた時点で、主画面に残っていた別の選択です。
	initial_selection: Option<std::path::PathBuf>,
}

impl Drop for Viewer {
	//------------------------------------------------------------------------------
	/** 表示中のビットマップを切り離し、画面と専用フォントを順に解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		self.controls.replace(None);
		// SAFETY: 専用フォントの借用は全子の破棄まで。ワーカーは HWND を保持しない。
		unsafe {
			wm::DestroyWindow(self.owner);
			gdi::DeleteObject(self.font);
		}
	}
}

//------------------------------------------------------------------------------
/** 主画面の終了時に受理済みの印刷だけを非同期で待ちます。待機中は真です。 */
//------------------------------------------------------------------------------
pub(super) fn closing(slot: &mut Option<Viewer>) -> bool {
	// 印刷中は印刷結果を回収するまで画面を保持する
	if let Some(v) = slot
		&& v.phase == Phase::Printing
	{
		v.closing = true;
		return true;
	}
	slot.take();
	false
}

//------------------------------------------------------------------------------
/** 主画面のタイマーで単一選択の変更を追跡します。開く前の選択や画像以外では表示を維持します。 */
//------------------------------------------------------------------------------
pub(super) fn follow(slot: &mut Option<Viewer>, ui: &Screen) {
	// 閉じた画面の描画結果を待たない
	let Some(v) = slot else { return };
	// 処理中の画像を再読込せず、直前の描画または印刷が終わった時点で更新する。
	if !v.closing
		&& v.phase == Phase::Idle
		&& v.source.is_some()
		&& v.view.dark != super::theme::dark()
	{
		let mut next = v.view;
		next.dark = super::theme::dark();
		// 描画要求が受理された場合だけ処理中に移る
		if v.worker
			.submit(v.owner, Request::Draw(next, v.controls.area))
			.is_ok()
		{
			v.view = next;
			v.phase = Phase::Drawing(next, v.controls.area);
		}
	}
	if v.closing {
		return;
	}
	let selected = selected_image(ui);
	if v.initial_selection == selected {
		return;
	}
	v.initial_selection = None;
	if let Some(path) = selected
		&& v.change(&path).is_err()
	{
		let _ = v.controls.notice(v.labels.viewer_failed);
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで主画面の単一選択を調べ、表示できる画像のパスだけを返します。 */
//------------------------------------------------------------------------------
fn selected_image(ui: &Screen) -> Option<std::path::PathBuf> {
	let pane = &ui.panes[ui.active];
	let (_, index) = super::list::selected_entry(pane)?;
	let entry = &pane.entries[index];
	if entry.is_dir
		// SAFETY: UI スレッドが所有する一覧へポインターを渡さず選択数だけを照会する。
		|| unsafe {
			wm::SendMessageW(
				pane.list,
				windows_sys::Win32::UI::Controls::LVM_GETSELECTEDCOUNT,
				0,
				0,
			)
		} != 1
	{
		return None;
	}
	let path = pane.tabs[pane.current].path.join(&entry.name);
	supports(&path).then_some(path)
}

//------------------------------------------------------------------------------
/** ビューアーとその子のメッセージのみ配送し、終了または配送エラー時には画像画面だけを閉じます。 */
//------------------------------------------------------------------------------
pub(super) fn input(slot: &mut Option<Viewer>, msg: &wm::MSG) -> bool {
	// 閲覧画面のないときは呼び出し元で入力を処理する
	let Some(v) = slot else { return false };
	// SAFETY: UI スレッド所有の画面と宛先の親子関係だけを調べる。
	if msg.hwnd != v.owner && unsafe { wm::IsChild(v.owner, msg.hwnd) } == 0 {
		return false;
	}
	// 終了または処理失敗で閲覧資源を回収する
	if !matches!(v.process(msg), Ok(true)) {
		slot.take();
	}
	true
}

impl Viewer {
	//------------------------------------------------------------------------------
	/** 最新の表示条件と表示枠を一組で渡し、失敗時は処理中の状態に移行しません。 */
	//------------------------------------------------------------------------------
	fn draw(&mut self) -> io::Result<()> {
		let area = self.controls.area;
		self.worker
			.submit(self.owner, Request::Draw(self.view, area))?;
		self.phase = Phase::Drawing(self.view, area);
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** UI スレッドで表示を初期化して読み込みを依頼します。失敗時は画像を表示しません。 */
	//------------------------------------------------------------------------------
	fn load(&mut self) -> io::Result<()> {
		let name = self.path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
		let title = format!(
			"{} — {} — {}",
			self.labels.viewer_title,
			name.to_string_lossy(),
			crate::TITLE
		);
		// SAFETY: この画面が所有する HWND に終端付きタイトルを同期で設定する。
		check(unsafe { wm::SetWindowTextW(self.owner, wide(&title).as_ptr()) })?;
		self.controls.enable(false);
		self.controls.replace(None);
		self.controls.notice(self.labels.viewer_loading)?;
		self.view = View::default();
		self.view.dark = super::theme::dark();
		self.shown = self.view;
		self.mouse = Mouse::default();
		self.source = None;
		self.draw()?;
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 描画と印刷を並行させず、最新の選択だけに切り替えます。開始失敗時は既存のワーカーを保持します。 */
	//------------------------------------------------------------------------------
	fn change(&mut self, path: &Path) -> io::Result<()> {
		// 元の画像を選び直した場合は遅延切替を取り消す
		if self.path == path {
			self.pending = None;
			return Ok(());
		}
		// 印刷対象と描画中の画像を途中で差し替えない
		if self.phase != Phase::Idle || self.print_requested {
			// 最新の選択先だけを保留して重複読込を防ぐ
			if self.pending.as_deref() != Some(path) {
				self.pending = Some(path.to_owned())
			}
			return Ok(());
		}
		self.worker = Worker::start(path)?;
		self.path = path.to_owned();
		self.pending = None;
		self.load()
	}

	//------------------------------------------------------------------------------
	/** 最新の描画後に印刷先を選び、確認済みの内容だけを送ります。取消時は表示を維持します。 */
	//------------------------------------------------------------------------------
	fn print_if_ready(&mut self) -> io::Result<()> {
		// 回転直後の印刷でも、要求時に固定した条件の描画を終えてから印刷先を選ぶ。
		if self.print_requested && self.phase == Phase::Idle {
			self.print_requested = false;
			// 印刷先の選択を取り消した場合は表示中の内容をすべて維持する。
			match Printer::select(self.owner) {
				Ok(Some(printer)) => {
					self.controls.notice(self.labels.viewer_printing)?;
					self.controls.enable(false);
					self.worker
						.submit(self.owner, Request::Print(printer, self.shown))?;
					self.phase = Phase::Printing;
				}
				Ok(None) => {}
				Err(_) => self.controls.notice(self.labels.viewer_print_failed)?,
			}
		}

		Ok(())
	}
	//------------------------------------------------------------------------------
	/** UI スレッドで一件を処理します。閉じる場合は偽、配送失敗時はエラーを返します。 */
	//------------------------------------------------------------------------------
	fn process(&mut self, msg: &wm::MSG) -> io::Result<bool> {
		// 同期レイアウトで確定した最新の枠だけを描画対象とする。
		if msg.message == frame::RESIZE && msg.hwnd == self.owner {
			let mut rect = Default::default();
			// SAFETY: UI 所有の表示領域を、同期再配置の完了後に読み取る。
			check(unsafe { wm::GetClientRect(self.controls.canvas, &mut rect) })?;
			let area = (rect.right, rect.bottom);
			// 最小化による空の寸法で表示領域を上書きしない
			if area != self.controls.area && area.0 > 0 && area.1 > 0 {
				self.controls.area = area;
				// 元の寸法から拡縮後の表示位置を範囲内に戻す
				if let Some(size) = self.source {
					self.view.pan(size, area, (0, 0));
					match self.phase {
						Phase::Printing => self.resize_after_print = true,
						Phase::Idle => self.draw()?,
						Phase::Drawing(..) => {}
					}
				}
			}
			return Ok(true);
		}
		// 処理中の一件の結果だけを取り出し、終了したら監視も止める。
		if msg.message == wm::WM_TIMER
			&& msg.hwnd == self.owner
			&& msg.wParam == POLL
			&& self.phase != Phase::Idle
		{
			let result = match self.worker.replies.try_recv() {
				Ok(result) => result,
				Err(TryRecvError::Empty) => return Ok(true),
				Err(TryRecvError::Disconnected) => Err(io::ErrorKind::BrokenPipe.into()),
			};
			// SAFETY: 所有画面の完了監視タイマーだけを解除する。
			unsafe { wm::KillTimer(self.owner, POLL) };
			// 印刷や終了の待機中に追加の表示要求を出さない
			if !self.print_requested
				&& !self.closing
				&& self.phase != Phase::Printing
				&& let Some(path) = self.pending.take()
			{
				self.phase = Phase::Idle;
				self.change(&path)?;
				return Ok(true);
			}
			// 入力が先行したなら古い画像を表示せず、最新の条件だけで描画を要求する。
			if let Phase::Drawing(requested, area) = self.phase
				&& result.is_ok()
				&& (requested != self.view || area != self.controls.area)
			{
				self.draw()?;
				return Ok(true);
			}
			// 失敗時は既に表示された画像を維持し、読み込めていないときは操作を許可しない。
			match result {
				Ok(Reply::Ready(size, picture)) => {
					self.source = Some(size);
					self.shown = self.view;
					self.controls.replace(Some(picture));
					self.controls
						.notice(&self.view.description(size, self.controls.area))?;
				}
				Ok(Reply::Printed) => self.controls.notice(self.labels.viewer_printed)?,
				Err(_) if self.phase == Phase::Printing => {
					self.controls.notice(self.labels.viewer_print_failed)?
				}
				Err(_) => {
					self.view = self.shown;
					self.print_requested = false;
					self.controls.notice(self.labels.viewer_failed)?;
				}
			}
			// 印刷確定後の終了要求は受理済みジョブの処理が終わった時点で反映する。
			if self.closing {
				return Ok(false);
			}
			self.controls.enable(self.source.is_some());
			self.phase = Phase::Idle;
			self.print_if_ready()?;
			// 印刷中に変わった寸法を一度だけ反映する
			if self.phase == Phase::Idle && std::mem::take(&mut self.resize_after_print) {
				self.draw()?;
			}
			// 前の処理が終わった時点で最後の選択に追従する
			if self.phase == Phase::Idle
				&& let Some(path) = self.pending.take()
			{
				self.change(&path)?;
			}
			return Ok(true);
		}

		let action = command(msg);
		// 読み込みと描画は待たずに受信側を閉じ、印刷だけは終了前に結果を受け取る。
		if action == Some(CLOSE) {
			// 印刷確認後は終了要求を記録してタイマーで完了を監視する。
			if self.phase == Phase::Printing {
				self.closing = true;
				return Ok(true);
			}
			return Ok(false);
		}
		// 空画面と印刷中は表示条件を固定する。
		if let Some(size) = self.source
			&& self.phase != Phase::Printing
			&& !self.print_requested
		{
			let before = self.view;
			// キーとボタンに同じ表示変更を行う。
			match action {
				Some(LEFT | RIGHT) => self.view.rotate(action == Some(RIGHT)),
				Some(SMALLER | LARGER) => {
					self.view
						.zoom(size, self.controls.area, action == Some(LARGER))
				}
				Some(FIT | ACTUAL) => self.view.reset(action == Some(ACTUAL)),
				Some(PRINT) => {
					self.print_requested = true;
					self.print_if_ready()?;
				}
				_ => {
					// 標準の操作や描画だけを OS に渡す。
					if !self.mouse.update(msg, &self.controls, size, &mut self.view) {
						dispatch(self.owner, msg);
					}
				}
			};
			// 連続入力中は一件の完成を待ち、未送信の変更をまとめる。
			if self.view != before && self.phase == Phase::Idle {
				self.draw()?;
			}
			return Ok(true);
		}
		dispatch(self.owner, msg);
		Ok(true)
	}
}

//------------------------------------------------------------------------------
/** このダイアログと子向けの未処理通知を標準のキーボード操作と描画処理へ渡します。 */
//------------------------------------------------------------------------------
fn dispatch(owner: HWND, msg: &wm::MSG) {
	// SAFETY: 同じ UI スレッドが取得した通知を、所有する有効なダイアログへ同期配送する。
	unsafe {
		// 標準ナビゲーションで使わない入力を通常配送する
		if wm::IsDialogMessageW(owner, msg) == 0 {
			wm::TranslateMessage(msg);
			wm::DispatchMessageW(msg);
		}
	}
}

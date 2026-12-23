//------------------------------------------------------------------------------
/*!
 * - ファイル: screen.rs
 * - 概要: 専用の SSH 端末とドラッグ送信の確認画面を管理します。
 * - バージョン: 01.04.00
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

use super::{DARK, Input, Transfer, Upload, directory::Directory, keys, view::View};
use crate::language::Labels;
use crate::win32::{drag_copy, editor, frame, theme, view::place, viewer_size, wide};
use std::{
	io,
	path::PathBuf,
	ptr::{null, null_mut},
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
		mpsc as sync,
	},
};
use tokio::sync::mpsc;
use windows_sys::{
	Win32::{
		Foundation::{HWND, RECT, SIZE},
		Graphics::Gdi as gdi,
		UI::{
			Controls::BCM_GETIDEALSIZE, Input::KeyboardAndMouse as kb, Shell,
			WindowsAndMessaging as wm,
		},
	},
	core::w,
};

const ACCEPT: usize = 2501;
const CANCEL: usize = 2502;
const STATUS: usize = 2503;

/**
 * 端末の最小寸法を保証し、IME などから同期送信された文字も専用ループに渡します。
 *
 * # Safety
 * 作成スレッドで自画面にだけ登録し、Windows が提供する引数をコールバック中だけ参照します。
 */
unsafe extern "system" fn procedure(
	h: HWND,
	m: u32,
	w: usize,
	l: isize,
	id: usize,
	_data: usize,
) -> isize {
	// SAFETY: 入力の数値だけを自画面へ再通知し、ポインターをキューに残さない。
	unsafe {
		match m {
			wm::WM_GETMINMAXINFO if l != 0 => {
				let info = &mut *(l as *mut wm::MINMAXINFO);
				info.ptMinTrackSize.x = 440;
				info.ptMinTrackSize.y = 180;
				return 0;
			}
			wm::WM_DROPFILES => {
				// 同期配送の場合も同じスレッドのループで一度だけ消費する。
				if wm::PostMessageW(h, m, w, l) == 0 {
					Shell::DragFinish(w as Shell::HDROP);
				}
				return 0;
			}
			wm::WM_UNICHAR if w == wm::UNICODE_NOCHAR as usize => return 1,
			wm::WM_CHAR | wm::WM_IME_CHAR | wm::WM_UNICHAR | wm::WM_PASTE => {
				wm::PostMessageW(h, m, w, l);
				return 0;
			}
			wm::WM_NCDESTROY => {
				Shell::RemoveWindowSubclass(h, Some(procedure), id);
			}
			_ => {}
		}
		Shell::DefSubclassProc(h, m, w, l)
	}
}

/// 一回のドロップだけに対応する通知と確認待ち状態です。
struct Batch {
	/// 進捗表示の分母です。
	count: usize,
	/// 同意済みの送信先も後から変更しません。
	home: bool,
	/// 切断や終了時に送信処理へ中止を伝えます。
	stop: Arc<AtomicBool>,
	/// 確認と進捗の受信口です。
	events: sync::Receiver<Transfer>,
	/// 現在表示している質問だけに答えます。
	answer: Option<sync::Sender<bool>>,
}

impl Drop for Batch {
	//------------------------------------------------------------------------------
	/** 応答前の終了も拒否として扱います。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		self.stop.store(true, Ordering::Relaxed);
	}
}

/// SSH セッションごとに一つの専用 UI スレッドで管理する画面です。
pub(super) struct Screen {
	/// 端末を開いた画面の表示言語です。シェルの入出力は翻訳しません。
	t: &'static Labels,
	/// 終了時は端末より先に送信を取り消します。
	batch: Option<Batch>,
	/// 端末の描画と選択です。
	view: View,
	/// 端末より先に破棄する送信エラーの通知画面です。
	notice: Option<frame::Frame>,
	/// 初回押下時と表示が一致した場合だけ移動します。
	candidate: Option<Vec<u8>>,
	/// 送ったキーがまだ画面に反映されていない間は自動入力しません。
	pending: bool,
	/// 端末と下端の確認欄を所有します。
	frame: frame::Frame,
	/// ドロップ終了まで STA を保持します。
	_apartment: drag_copy::Apartment,
	/// サロゲート等の入力状態です。
	keys: keys::Keys,
	/// 受信済みの作業場所です。
	directory: Directory,
	/// 対話用の入力です。
	input: mpsc::Sender<Input>,
	/// 受信バイト列です。
	output: mpsc::Receiver<Vec<u8>>,
	/// 同じ SSH 接続の送信ワーカーです。
	send: sync::Sender<Upload>,
	/// マウスによる文字選択中です。
	selecting: bool,
	/// フォーカスの変化による再描画を制御します。
	focused: bool,
	/// 最新の送信結果です。
	result: String,
	/// 同寸法での重複通知を防ぎます。
	size: (u16, u16),
}

impl Screen {
	//------------------------------------------------------------------------------
	/** 専用スレッドで host の端末に言語 t と共通の書体、配色、ドロップを設定します。失敗時は途中の資源を破棄します。 */
	//------------------------------------------------------------------------------
	pub(super) fn new(
		host: &str,
		input: mpsc::Sender<Input>,
		output: mpsc::Receiver<Vec<u8>>,
		send: sync::Sender<Upload>,
		t: &'static Labels,
	) -> io::Result<Self> {
		let apartment = drag_copy::Apartment::open()?;
		theme::set(DARK.load(Ordering::Relaxed));
		let (instance, class) = frame::register_with_style("HayateFiler.Terminal", wm::CS_DBLCLKS)?;
		let mut frame = frame::empty(9)?;
		let title = wide(&format!("{} — {host} — {}", t.ssh_terminal, crate::TITLE));
		// SAFETY: クラス名とタイトルは生成中保持し、作成した画面は同じスレッドの Frame が破棄する。
		frame.handle = unsafe {
			wm::CreateWindowExW(
				0,
				class.as_ptr(),
				title.as_ptr(),
				wm::WS_OVERLAPPEDWINDOW | wm::WS_CLIPCHILDREN,
				wm::CW_USEDEFAULT,
				wm::CW_USEDEFAULT,
				880,
				580,
				null_mut(),
				null_mut(),
				instance,
				null(),
			)
		};
		frame::check(i32::from(!frame.handle.is_null()))?;
		let hwnd = frame.handle;
		frame::child(
			&frame,
			w!("EDIT"),
			"",
			(wm::ES_READONLY | wm::ES_AUTOHSCROLL) as u32,
			STATUS,
		)?;
		for (id, text) in [(ACCEPT, t.ssh_send), (CANCEL, t.ftp_cancel)] {
			frame::child(&frame, w!("BUTTON"), text, 0, id)?;
		}
		let mut screen = Self {
			t,
			frame,
			_apartment: apartment,
			view: View::new(hwnd)?,
			keys: keys::Keys::default(),
			input,
			output,
			send,
			directory: Directory::default(),
			batch: None,
			selecting: false,
			notice: None,
			candidate: None,
			pending: false,
			focused: false,
			result: String::new(),
			size: (0, 0),
		};
		screen.idle();
		screen.layout()?;
		// SAFETY: 所有する画面が生存している間だけドロップと駆動タイマーを有効にする。
		unsafe {
			frame::check(Shell::SetWindowSubclass(hwnd, Some(procedure), 1, 0))?;
			Shell::DragAcceptFiles(hwnd, 1);
			frame::check(i32::from(wm::SetTimer(hwnd, 1, 25, None) != 0))?;
		}
		Ok(screen)
	}

	//------------------------------------------------------------------------------
	/** 同じ画面で作成済みの子を借ります。 */
	//------------------------------------------------------------------------------
	fn child(&self, id: usize) -> HWND {
		// SAFETY: 親は呼び出し中有効で、子は親とともに破棄する。
		unsafe { wm::GetDlgItem(self.frame.handle, id as i32) }
	}

	//------------------------------------------------------------------------------
	/** 下端の欄を更新します。表示値を制御列として端末へ渡しません。 */
	//------------------------------------------------------------------------------
	fn label(&self, id: usize, text: &str) {
		// SAFETY: 終端付き文字列は同期的に複製される。
		unsafe {
			wm::SetWindowTextW(self.child(id), wide(text).as_ptr());
		}
	}

	//------------------------------------------------------------------------------
	/** 送信待ちのときだけ現在の候補を表示します。 */
	//------------------------------------------------------------------------------
	fn idle(&self) {
		let path = self.directory.path.as_deref().unwrap_or(self.t.ssh_home);
		let hint = self.t.ssh_drop_hint.replace("{name}", path);
		// エラーの通知窓には操作案内や区切りの空白を含めない。
		if self.result.is_empty() {
			self.label(STATUS, &hint);
		} else {
			self.label(STATUS, &format!("{}  {hint}", self.result));
		}
	}

	//------------------------------------------------------------------------------
	/** 画面の下端を転送操作用に確保し、実際の列数と行数をサーバーへ通知します。 */
	//------------------------------------------------------------------------------
	fn layout(&mut self) -> io::Result<()> {
		let mut r = RECT::default();
		// SAFETY: 親と出力先は呼び出し中だけ借りる。
		unsafe {
			frame::check(wm::GetClientRect(self.frame.handle, &mut r))?;
		}
		let h = self.frame.px + 14;
		if r.bottom <= h || r.right < 1 {
			return Ok(());
		}
		let y = r.bottom - h;
		let busy = self.batch.is_some();
		let asking = self.batch.as_ref().is_some_and(|b| b.answer.is_some());
		let mut edge = r.right;
		for (id, show) in [(CANCEL, busy), (ACCEPT, asking)] {
			let child = self.child(id);
			// 上書き確認などで文言が変わるため、現在のボタン名とフォントで必要な幅を求める。
			if show {
				let mut ideal = SIZE::default();
				// SAFETY: 同一スレッドで所有するボタンに、呼び出し中だけ有効な出力先を渡す。
				unsafe {
					wm::SendMessageW(
						child,
						BCM_GETIDEALSIZE,
						0,
						(&mut ideal as *mut SIZE) as isize,
					);
				}
				// 取得失敗時も従来の最小幅を使い、狭い端末でも状態欄を残す。
				let width = (7 * self.frame.px).max(ideal.cx + 8).min(r.right * 2 / 5);
				edge -= width;
				place(child, edge, y, width, h)?;
			}
			// SAFETY: 変更対象は自画面のボタンだけである。
			unsafe {
				wm::ShowWindow(child, if show { wm::SW_SHOWNA } else { wm::SW_HIDE });
			}
		}
		place(self.child(STATUS), 0, y, edge.max(1), h)?;
		let size = self.view.resize(r.right, y);
		if self.size != size {
			self.send_input(Input::Resize(size.0.into(), size.1.into()))?;
			self.size = size;
		}
		self.invalidate();
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** ブロックせず入力を渡します。入力の欠落が後続コマンドを変えないよう飽和時は切断します。 */
	//------------------------------------------------------------------------------
	fn send_input(&self, event: Input) -> io::Result<()> {
		self.input
			.try_send(event)
			.map_err(|_| io::ErrorKind::BrokenPipe.into())
	}

	//------------------------------------------------------------------------------
	/** 再描画の要求は Windows にまとめさせます。 */
	//------------------------------------------------------------------------------
	fn invalidate(&self) {
		// SAFETY: 生存する端末だけを無効化し、次の描画前に消去しない。
		unsafe {
			gdi::InvalidateRect(self.frame.handle, null(), 0);
		}
	}

	//------------------------------------------------------------------------------
	/** ドロップ時点の送信先を確定します。送信中の追加や別端末への転送は行いません。 */
	//------------------------------------------------------------------------------
	fn upload(&mut self, files: Vec<PathBuf>) -> io::Result<()> {
		if self.batch.is_some() || files.is_empty() {
			return Ok(());
		}
		let (events, rx) = sync::channel();
		let directory = self.directory.path.clone();
		let stop = Arc::new(AtomicBool::new(false));
		let batch = Batch {
			count: files.len(),
			home: directory.is_none(),
			stop: stop.clone(),
			events: rx,
			answer: None,
		};
		self.result.clear();
		if self
			.send
			.send(Upload {
				directory,
				files,
				events,
				stop,
			})
			.is_err()
		{
			self.label(STATUS, self.t.ssh_upload_failed);
			return Ok(());
		}
		self.batch = Some(batch);
		self.label(STATUS, self.t.ssh_checking);
		self.layout()
	}

	//------------------------------------------------------------------------------
	/** 表示した問いだけに応答します。送信中は中止を通知し、処理終了を待たずに画面へ戻ります。 */
	//------------------------------------------------------------------------------
	fn answer(&mut self, yes: bool) -> io::Result<()> {
		if let Some(batch) = &mut self.batch {
			if !yes {
				batch.stop.store(true, Ordering::Relaxed);
			}
			if let Some(reply) = batch.answer.take() {
				let _ = reply.send(yes);
			}
			self.label(
				STATUS,
				if yes {
					self.t.ssh_sending
				} else {
					self.t.ftp_stopping
				},
			);
			self.layout()?;
		}
		// SAFETY: ボタンを隠した後は自画面に入力を戻す。
		unsafe {
			kb::SetFocus(self.frame.handle);
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 端末の受信を継続できる通知窓を作ります。生成失敗時も下端の結果表示は保持します。 */
	//------------------------------------------------------------------------------
	fn show_error(&mut self) -> io::Result<()> {
		let unit = self.frame.px;
		let width = unit * 36;
		let popup = frame::popup(
			&self.frame,
			"HayateFiler.TerminalError",
			&format!("{} — {}", self.t.ssh_send_error, crate::TITLE),
			width,
			unit * 11,
		)?;
		let body = frame::child(
			&popup,
			w!("EDIT"),
			&self.result,
			(wm::ES_MULTILINE | wm::ES_READONLY) as u32 | wm::WS_VSCROLL,
			3,
		)?;
		let ok = frame::child(
			&popup,
			w!("BUTTON"),
			self.t.key_ok,
			wm::BS_DEFPUSHBUTTON as u32,
			1,
		)?;
		place(body, unit, unit, width - 2 * unit, unit * 6)?;
		place(ok, width - 8 * unit, unit * 8, unit * 7, unit * 2)?;
		// SAFETY: 生成した通知とそのボタンを同一端末スレッドで表示する。
		unsafe {
			wm::ShowWindow(popup.handle, wm::SW_SHOW);
			kb::SetFocus(ok);
		}
		self.notice = Some(popup);
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 通知窓の OK、閉じる、Enter、Esc を処理し、端末にはキーを渡しません。 */
	//------------------------------------------------------------------------------
	fn dismiss(&mut self, msg: &wm::MSG) -> bool {
		let Some(popup) = &self.notice else {
			return false;
		};
		let close = msg.hwnd == popup.handle
			&& msg.message == frame::COMMAND
			&& matches!(msg.wParam, 1 | 2);
		let key = msg.message==wm::WM_KEYDOWN && matches!(msg.wParam,13|27)
			// SAFETY: 通知窓と同じスレッドで受け取った子の所属だけを照会する。
			&& (msg.hwnd==popup.handle || unsafe{wm::IsChild(popup.handle,msg.hwnd)}!=0);
		if close || key {
			self.notice = None;
			return true;
		}
		false
	}

	//------------------------------------------------------------------------------
	/** 別チャネルの通知だけを処理し、送信先と上書きの確認を独立して表示します。 */
	//------------------------------------------------------------------------------
	fn transfers(&mut self) -> io::Result<()> {
		while let Some(batch) = &mut self.batch {
			let count = batch.count;
			let event = match batch.events.try_recv() {
				Ok(value) => value,
				Err(sync::TryRecvError::Empty) => break,
				Err(sync::TryRecvError::Disconnected) => {
					Transfer::Finished(Err(self.t.ssh_upload_ended.into()))
				}
			};
			match event {
				Transfer::Destination(path, reply) => {
					let place = if batch.home {
						self.t.ssh_home
					} else {
						self.t.ssh_working_dir
					};
					batch.answer = Some(reply);
					let question = self
						.t
						.ssh_confirm_send
						.replace("{count}", &count.to_string());
					self.label(STATUS, &format!("{question}  {place}  {path}"));
					self.label(ACCEPT, self.t.ssh_send);
					self.layout()?;
				}
				Transfer::Overwrite(name, reply) => {
					batch.answer = Some(reply);
					self.label(STATUS, &format!("{}  {name}", self.t.ftp_overwrite));
					self.label(ACCEPT, self.t.ssh_overwrite);
					self.layout()?;
				}
				Transfer::Progress(n, bytes) => {
					self.label(
						STATUS,
						&format!("{}  {n} / {count}  {bytes} B", self.t.ssh_sending),
					);
				}
				Transfer::Cancelled(text) => {
					self.result = text;
					self.batch = None;
					self.idle();
					self.layout()?;
				}
				Transfer::Finished(result) => {
					let failed = result.is_err();
					self.result = match result {
						Ok(n) => {
							format!(
								"{}  {}",
								self.t.ftp_done,
								self.t.ssh_sent_count.replace("{count}", &n.to_string())
							)
						}
						Err(message) => message,
					};
					self.batch = None;
					self.idle();
					self.layout()?;
					if failed {
						let _ = self.show_error();
					}
				}
			}
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 端末表示と転送の通知をまとめて反映し、通信終了時は偽を返します。 */
	//------------------------------------------------------------------------------
	fn poll(&mut self) -> io::Result<bool> {
		let dark = DARK.load(Ordering::Relaxed);
		if theme::dark() != dark {
			theme::set(dark);
			theme::refresh_windows();
			self.invalidate();
		}
		let mut updated = false;
		for _ in 0..32 {
			let data = match self.output.try_recv() {
				Ok(data) => data,
				Err(mpsc::error::TryRecvError::Empty) => break,
				Err(mpsc::error::TryRecvError::Disconnected) => return Ok(false),
			};
			if data.contains(&27) || self.directory.receiving() {
				let before = self.directory.path.clone();
				self.directory.feed(&data);
				if self.batch.is_none() && before != self.directory.path {
					self.idle();
				}
			}
			self.pending = false;
			let response = self.view.process(&data);
			if !response.is_empty() {
				self.send_input(Input::Data(response))?;
			}
			updated = true;
		}
		// SAFETY: フォーカスの参照はこのスレッドに限定される。
		let focused = unsafe { kb::GetFocus() } == self.frame.handle;
		if updated || focused != self.focused {
			self.focused = focused;
			self.invalidate();
			if focused {
				let p = self.view.cursor_point();
				keys::ime_position(self.frame.handle, p.x, p.y, self.view.cell_height());
			}
		}
		self.transfers()?;
		Ok(true)
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで選択中は copy を実行し、成功後に選択を解除します。未選択時だけ paste で取得した入力を送ります。 */
	//------------------------------------------------------------------------------
	fn right_click(
		&mut self,
		copy: impl FnOnce(HWND, &str) -> io::Result<()>,
		paste: impl FnOnce(HWND, bool) -> Vec<u8>,
	) -> io::Result<()> {
		let h = self.frame.handle;
		// 空白だけを選択したときも貼り付けには切り替えない。コピー失敗時は再試行できるよう選択を残す。
		if self.view.has_selection() {
			if let Some(text) = self.view.selected_text()
				&& copy(h, &text).is_err()
			{
				if self.batch.is_none() {
					self.label(STATUS, self.t.ssh_copy_retry);
				}
				return Ok(());
			}
			self.view.clear_selection();
			if self.batch.is_none() {
				self.idle();
			}
			self.invalidate();
		} else {
			let bytes = paste(h, self.view.bracketed_paste());
			if !bytes.is_empty() {
				self.send_input(Input::Data(bytes))?;
				self.pending = true;
				self.candidate = None;
				self.view.bottom();
				self.invalidate();
			}
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 文字入力をキー操作と区別し、消費したキーに対応する文字メッセージの二重発行を防ぎます。 */
	//------------------------------------------------------------------------------
	fn event(&mut self, msg: &wm::MSG) -> io::Result<bool> {
		let h = self.frame.handle;
		let (m, w, l) = (msg.message, msg.wParam, msg.lParam);
		let x = l as i16 as i32;
		let y = (l >> 16) as i16 as i32;
		// SAFETY: 現在のスレッドの修飾キーの押下状態を読み取る。
		let chord = m == wm::WM_KEYDOWN
			&& unsafe {
				kb::GetKeyState(kb::VK_CONTROL.into()) < 0
					&& kb::GetKeyState(kb::VK_SHIFT.into()) < 0
			};
		match m {
			wm::WM_PAINT => self.view.paint(h, self.focused),
			frame::RESIZE => self.layout()?,
			wm::WM_TIMER => return self.poll(),
			frame::COMMAND if w == 2 => return Ok(false),
			frame::COMMAND if w == ACCEPT || w == CANCEL => self.answer(w == ACCEPT)?,
			wm::WM_DROPFILES => {
				let drop = drag_copy::Files(w as Shell::HDROP);
				if let Some(paths) = drop.paths() {
					self.upload(paths)?;
				}
			}
			wm::WM_RBUTTONDOWN => {
				// SAFETY: 端末本文にフォーカスを戻し、カーソル位置はシェル側に任せる。
				unsafe {
					kb::SetFocus(h);
				}
				self.right_click(editor::write_clipboard_text, keys::paste)?;
			}
			// 押下時に一度だけ処理し、解放時の標準メニューは表示しない。
			wm::WM_RBUTTONUP => {}
			wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK => {
				let target = if self.pending || !self.output.is_empty() {
					None
				} else {
					self.view.directory_command(x, y)
				};
				if m == wm::WM_LBUTTONDBLCLK
					&& let Some(command) = target.as_ref()
					&& self.candidate.take().as_ref() == Some(command)
				{
					self.send_input(Input::Data(command.clone()))?;
					self.pending = true;
					self.view.bottom();
					self.invalidate();
					return Ok(true);
				}
				self.candidate = target;
				// SAFETY: 入力を受けた自画面だけにフォーカスとマウス捕捉を移す。
				unsafe {
					kb::SetFocus(h);
					kb::SetCapture(h);
				}
				self.selecting = true;
				self.view.begin_selection(x, y);
				self.invalidate();
			}
			wm::WM_MOUSEMOVE if self.selecting && w & 1 != 0 => {
				self.view.extend_selection(x, y);
				self.invalidate();
			}
			wm::WM_LBUTTONUP if self.selecting => {
				self.selecting = false;
				self.view.extend_selection(x, y);
				if self.view.has_selection() {
					self.candidate = None;
				}
				self.invalidate();
				// SAFETY: 他の画面が取得済みの場合は捕捉を解除しない。
				unsafe {
					if kb::GetCapture() == h {
						kb::ReleaseCapture();
					}
				}
			}
			wm::WM_MOUSEWHEEL => {
				self.candidate = None;
				self.view.scroll(((w >> 16) as i16 as i32) * 3 / 120);
				self.invalidate();
			}
			wm::WM_KEYDOWN if chord && w == kb::VK_C as usize => {
				if let Some(text) = self.view.selected_text() {
					let _ = editor::write_clipboard_text(h, &text);
				}
			}
			_ => {
				let bytes = if chord && w == kb::VK_V as usize {
					Some(keys::paste(h, self.view.bracketed_paste()))
				} else {
					self.keys.input(
						h,
						m,
						w,
						l,
						self.view.application_cursor(),
						self.view.bracketed_paste(),
					)
				};
				if let Some(bytes) = bytes {
					if !bytes.is_empty() {
						self.view.bottom();
						self.send_input(Input::Data(bytes))?;
						self.pending = true;
						self.candidate = None;
						self.invalidate();
					}
				} else {
					dispatch(msg);
				}
			}
		}
		Ok(true)
	}

	//------------------------------------------------------------------------------
	/** 専用 UI スレッドで最後の寸法を復元して端末を表示し、終了時や失敗時は呼び出し元が画面を破棄して寸法を記録します。 */
	//------------------------------------------------------------------------------
	pub(super) fn run(&mut self) -> io::Result<()> {
		let h = self.frame.handle;
		let show = viewer_size::Kind::Terminal.prepare(h);
		// SAFETY: 生成済みの端末を表示し、キーボード入力を受け付ける。
		unsafe {
			wm::ShowWindow(h, show);
			wm::SetForegroundWindow(h);
			kb::SetFocus(h);
		}
		self.layout()?;
		loop {
			let mut msg = wm::MSG::default();
			// SAFETY: 専用 UI スレッド内のメッセージだけを一件取得する。
			match unsafe { wm::GetMessageW(&mut msg, null_mut(), 0, 0) } {
				-1 => return Err(io::Error::last_os_error()),
				0 => break,
				_ => {}
			}
			if self.dismiss(&msg) {
				continue;
			}
			if msg.hwnd != h {
				dispatch(&msg);
			} else if !self.event(&msg)? {
				break;
			}
		}
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** 処理しなかったメッセージだけを通常の Win32 処理に一度渡します。 */
//------------------------------------------------------------------------------
fn dispatch(msg: &wm::MSG) {
	// SAFETY: GetMessageW で取得したメッセージを同じスレッドで配送する。
	unsafe {
		wm::TranslateMessage(msg);
		wm::DispatchMessageW(msg);
	}
}

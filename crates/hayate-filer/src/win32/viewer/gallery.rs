//------------------------------------------------------------------------------
/*!
 * - ファイル: gallery.rs
 * - 概要: 一覧で選んだ画像の縮小画面を開き、表示中のカードだけを非同期で読み込みます。
 * - バージョン: 01.03.00
 * - 作成日: 2026/12/19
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

mod actions;
mod cards;

pub(in crate::win32) use actions::{Origin, removed, renamed};

use std::io;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};

use windows_sys::Win32::{
	Foundation::{HWND, RECT},
	Graphics::Gdi as gdi,
	System::SystemServices::{SS_CENTERIMAGE, SS_ENDELLIPSIS, SS_NOPREFIX},
	UI::{Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
};
use windows_sys::core::w;

use super::{Image, Preview, Screen, View, Viewer, frame, wide};
use crate::win32::{file_job::Identity, theme};
use cards::{Cards, Thumbnail};

// 親画面に属する一覧、状態欄、結果監視タイマーの識別子
const LIST: usize = 1980;
const STATUS: usize = 1981;
const POLL: usize = 1;

/// 復号中に表示領域や配色が変わっても識別できる一枚分の依頼です。
struct Request {
	/// 開始時に確定した一覧の位置です。
	index: usize,
	/// OS の元のパスを所有します。
	path: PathBuf,
	/// UI スレッドで決めた余白の配色です。
	dark: bool,
}

/// 一件の失敗はそのカードにだけ表示し、残りの処理を続けます。
struct Reply {
	/// 位置の再利用を判別する依頼時のパスです。
	path: PathBuf,
	/// 依頼元の項目位置です。
	index: usize,
	/// 依頼時の配色です。
	dark: bool,
	/// UI に所有権を渡す縮小画像と、同じ読み込みで識別した実体です。
	thumbnail: Thumbnail,
}

/// 一つのウィンドウと子、縮小画像、専用ワーカーの通信路を UI スレッドで所有します。
pub(in crate::win32) struct Gallery {
	/// 確認と通知を発行元だけに返すための識別子です。
	token: Rc<()>,
	/// 画像の読み込みが進んでも選択変更まで保持する操作結果です。
	notice: Option<&'static str>,
	/// カードや通信路より先に破棄し、描画通知とタイマーを停止します。
	frame: frame::Frame,
	/// 一行ずつスクロールする子ウィンドウを借用します。
	list: HWND,
	/// 選択位置、総数と名前を表示する子ウィンドウです。
	status: HWND,
	/// 同期描画の間だけ参照を共有します。
	cards: Rc<Cards>,
	/// 画面を閉じると切断し、処理中の一件を最後にワーカーを終了させます。
	requests: SyncSender<Request>,
	/// 受信後に表示対象外と分かった画像はここで破棄します。
	replies: Receiver<Reply>,
	/// 同時に一枚だけを復号し、スクロール中の古い要求を蓄積しません。
	pending: bool,
	/// 一目盛りに満たないホイールの回転量です。
	wheel: i32,
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで paths を選択順に所有する独立した画面を開きます。
 * ui は所有者と現在の一覧の格納先です。初期化失敗時は既存の画面を保ちます。
 * 初期化後に読み込みに失敗した場合は当該画像のカードに案内します。
 */
//------------------------------------------------------------------------------
pub(in crate::win32) fn open(ui: &mut Screen, paths: Vec<PathBuf>) -> io::Result<()> {
	// 空の選択や標準リストで扱えない件数では既存の画面を維持する
	if paths.is_empty() || paths.len() > i32::MAX as usize {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let labels = ui.layout.language.labels();
	let title = format!("{} — {}", labels.gallery_title, crate::TITLE);
	let (width, height) = super::dialog_size(ui);
	let scale = ui.frame.px.max(12);
	let frame = frame::popup(
		&ui.frame,
		"HayateFiler.Gallery",
		&title,
		width * scale / 12,
		height * scale / 12,
	)?;
	let owner = frame.handle;
	// SAFETY: 表示前の自画面にリサイズ枠を追加し、アイコンは主画面の所有中だけ借用する。
	unsafe {
		let style = wm::GetWindowLongW(owner, wm::GWL_STYLE) as u32;
		frame::check(wm::SetWindowLongW(
			owner,
			wm::GWL_STYLE,
			(style | wm::WS_THICKFRAME | wm::WS_MAXIMIZEBOX | wm::WS_CLIPCHILDREN) as i32,
		))?;
		frame::check(wm::SetWindowPos(
			owner,
			null_mut(),
			0,
			0,
			0,
			0,
			wm::SWP_NOMOVE
				| wm::SWP_NOSIZE
				| wm::SWP_NOACTIVATE
				| wm::SWP_NOZORDER
				| wm::SWP_FRAMECHANGED,
		))?;
		// 主画面にもアイコンがある場合だけ同じものを表示する
		if let Some(icons) = &ui.icons {
			wm::SendMessageW(
				owner,
				wm::WM_SETICON,
				wm::ICON_SMALL as usize,
				icons.title() as isize,
			);
		}
	}
	let list = frame::child(
		&frame,
		w!("LISTBOX"),
		"",
		wm::WS_TABSTOP
			| wm::WS_VSCROLL
			| (wm::LBS_NODATA
				| wm::LBS_OWNERDRAWFIXED
				| wm::LBS_NOINTEGRALHEIGHT
				| wm::LBS_DISABLENOSCROLL) as u32,
		LIST,
	)?;
	let status = frame::child(
		&frame,
		w!("STATIC"),
		labels.gallery_loading,
		SS_CENTERIMAGE | SS_NOPREFIX | SS_ENDELLIPSIS,
		STATUS,
	)?;
	let cards = Rc::new(Cards::new(paths, labels, scale));
	cards.arrange(owner, list, status)?;
	let area = cards.area();
	let (requests, rx) = mpsc::sync_channel::<Request>(1);
	let (tx, replies) = mpsc::sync_channel(1);
	std::thread::Builder::new()
		.name("image-thumbnails".into())
		.spawn(move || {
			// ウィンドウ固有の送信端が閉じるまで一枚ずつ処理し、元画像は送信前に解放する
			while let Ok(request) = rx.recv() {
				let mut view = View::default();
				view.dark = request.dark;
				// 復号中だけ実体の差し替えを防ぎ、識別できない画像は表示だけに使う。
				let guard = Identity::for_thumbnail(&request.path).ok();
				let image = Image::load(&request.path)
					.and_then(|source| source.preview(area, view))
					.ok();
				let identity = guard.map(|(_file, identity)| identity);
				let reply = Reply {
					path: request.path,
					index: request.index,
					dark: request.dark,
					thumbnail: Thumbnail { image, identity },
				};
				// 閉じた一覧の画像を別の画面へ渡さず、このスレッドで回収する
				if tx.send(reply).is_err() {
					break;
				}
			}
		})?;
	frame::check(i32::from(
		// SAFETY: 所有する画面の破棄で停止するタイマー。コールバックやポインターを渡さない。
		unsafe { wm::SetTimer(owner, POLL, 25, None) } != 0,
	))?;
	cards::install(owner, list, &cards)?;
	let mut gallery = Gallery {
		token: Rc::new(()),
		notice: None,
		frame,
		list,
		status,
		cards,
		requests,
		replies,
		pending: false,
		wheel: 0,
	};
	gallery.poll();
	ui.gallery = Some(gallery);
	// SAFETY: 所有権の移動後に画面を表示し、直接の子へ入力を渡す。
	unsafe {
		wm::ShowWindow(
			owner,
			crate::win32::viewer_size::Kind::Gallery.prepare(owner),
		);
		kb::SetFocus(list);
	}
	Ok(())
}

impl Gallery {
	//------------------------------------------------------------------------------
	/** 現在の先頭行を返します。初回に位置が未確定の場合は先頭とします。 */
	//------------------------------------------------------------------------------
	fn top(&self) -> usize {
		// SAFETY: UI が保有する一覧の位置だけを同期取得する。
		unsafe { wm::SendMessageW(self.list, wm::LB_GETTOPINDEX, 0, 0).max(0) as usize }
	}

	//------------------------------------------------------------------------------
	/** 画面に一部だけ見えている行も含む件数を返します。最小化中は 0 です。 */
	//------------------------------------------------------------------------------
	fn rows(&self) -> usize {
		let mut rect = RECT::default();
		// SAFETY: UI スレッドの画面と子の状態を照会し、同期中だけ矩形を貸す。
		if unsafe {
			wm::IsIconic(self.frame.handle) != 0 || wm::GetClientRect(self.list, &mut rect) == 0
		} {
			return 0;
		}
		(rect.bottom.max(0) as usize).div_ceil(self.cards.height() as usize)
	}

	//------------------------------------------------------------------------------
	/** 表示外の画像を解放し、現在の配色と表示範囲に一致する結果だけを受け取ります。 */
	//------------------------------------------------------------------------------
	fn poll(&mut self) {
		let columns = self.cards.columns.get();
		let start = self.top() * columns;
		let visible = start..(start + self.rows() * columns).min(self.cards.paths.borrow().len());
		let dark = theme::dark();
		let mut changed = self.cards.dark.replace(dark) != dark;
		let mut cache = self.cards.cache.borrow_mut();
		// 旧配色の余白を残さず、スクロールした範囲の外の画像も手放す
		if changed {
			cache.clear();
		}
		cache.retain(|index, _| visible.contains(index));
		// 削除や改名によって同じ位置が別のパスになった場合は破棄する
		if self.pending {
			// 受信を待たず、通信路が切れた場合は未表示の項目にエラーを表示する
			match self.replies.try_recv() {
				Ok(reply) => {
					self.pending = false;
					changed = true;
					// 読み込み中に範囲と配色が変化した結果はその場で解放する
					if visible.contains(&reply.index)
						&& reply.dark == dark
						&& self.cards.paths.borrow().get(reply.index) == Some(&reply.path)
					{
						cache.insert(reply.index, reply.thumbnail);
					}
				}
				Err(TryRecvError::Disconnected) => self.pending = false,
				Err(TryRecvError::Empty) => {}
			}
		}
		// 可視範囲の読み込みが済むまで同時に一枚だけ送る
		if !self.pending
			&& let Some(index) = visible.clone().find(|i| !cache.contains_key(i))
		{
			let request = Request {
				index,
				path: self.cards.paths.borrow()[index].clone(),
				dark,
			};
			self.pending = self.requests.try_send(request).is_ok();
			// ワーカー終了後は未処理分を失敗表示にし、既に表示済みの画像を保持する
			if !self.pending {
				// 残りの全表示位置を一度だけ失敗として記録する
				for index in visible {
					cache.entry(index).or_default();
				}
			}
			changed = true;
		}
		drop(cache);
		// 受信待ちや表示完了後は不要な再描画を行わない
		if changed {
			self.refresh();
		}
	}

	//------------------------------------------------------------------------------
	/** 選択位置、総数、ファイル名を更新し、改名直後も選択画像の再読込中は操作結果に併記します。 */
	//------------------------------------------------------------------------------
	fn refresh(&self) {
		let index = self.cards.selected.get();
		let path = &self.cards.paths.borrow()[index];
		let name = path
			.file_name()
			.unwrap_or(path.as_os_str())
			.to_string_lossy();
		// 復号に失敗したカードにも名前を残す
		let cache = self.cards.cache.borrow();
		let state = match cache.get(&index) {
			Some(thumbnail) if thumbnail.image.is_none() => self.cards.labels.gallery_failed,
			None => self.cards.labels.gallery_loading,
			_ if self.pending => self.cards.labels.gallery_loading,
			_ => "",
		};
		drop(cache);
		let mut caption = format!(
			"{} / {}    {name}",
			index + 1,
			self.cards.paths.borrow().len()
		);
		// 操作完了と再読込は独立しているため、片方の通知で他方を隠さない。
		for message in [self.notice.unwrap_or_default(), state] {
			if !message.is_empty() {
				caption.push_str("    ");
				caption.push_str(message);
			}
		}
		// SAFETY: 表示文字列は子が同期中に複製し、再描画にはポインターを渡さない。
		unsafe {
			wm::SetWindowTextW(self.status, wide(caption.trim_end()).as_ptr());
			gdi::InvalidateRect(self.list, null(), 0);
		}
	}

	//------------------------------------------------------------------------------
	/** index を実件数の範囲に収めて選択し、必要に応じて該当行へスクロールします。 */
	//------------------------------------------------------------------------------
	fn select(&mut self, index: usize) {
		let index = index.min(self.cards.paths.borrow().len() - 1);
		self.notice = None;
		self.cards.selected.set(index);
		// SAFETY: UI 所有の固定行リストに有効な行番号だけを渡す。
		unsafe {
			wm::SendMessageW(
				self.list,
				wm::LB_SETCURSEL,
				index / self.cards.columns.get(),
				0,
			);
			kb::SetFocus(self.list);
		}
		self.poll();
		self.refresh();
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで縮小画像画面宛ての msg を処理した場合は真を返します。
 * 終了中は新規の操作を止め、通常時は jobs にファイル操作を渡します。
 * ダブルクリックと Enter で選択した一枚を viewer で開きます。
 * 失敗時は画面を維持し、閉じるときは ui が所有する一覧と通信路だけを破棄します。
 */
//------------------------------------------------------------------------------
pub(in crate::win32) fn input(
	ui: &mut Screen,
	msg: &wm::MSG,
	viewer: &mut Option<Viewer>,
	jobs: &mut crate::win32::file_job::Jobs,
	closing: bool,
) -> bool {
	// 縮小画像を開いていないときと他画面の通知は通常の配送に任せる
	let Some(gallery) = &mut ui.gallery else {
		return false;
	};
	let owner = gallery.frame.handle;
	// 他の画面への操作を取り込まない
	if msg.hwnd != owner && msg.hwnd != gallery.list && msg.hwnd != gallery.status {
		return false;
	}
	// 所有者付き画面の閉じる通知と Esc を同じ経路で扱う
	if (msg.message == frame::COMMAND && msg.wParam & 0xffff == super::CLOSE)
		|| (msg.message == wm::WM_KEYDOWN && msg.wParam == usize::from(kb::VK_ESCAPE))
	{
		ui.gallery.take();
		return true;
	}
	if !closing && let Some(id) = actions::command(gallery, msg, ui.bindings) {
		actions::run(ui, jobs, id);
		return true;
	}
	let columns = gallery.cards.columns.get();
	let current = gallery.cards.selected.get();
	// 画面からの操作だけを選択と表示に変換し、その他は標準のスクロールや描画へ配送する
	let open_image = match msg.message {
		frame::RESIZE => {
			// 配置済みの列数を使い、連続したサイズ変更の後に最新範囲の読み込みを始める
			gallery.poll();
			false
		}
		wm::WM_TIMER if msg.hwnd == owner && msg.wParam == POLL => {
			gallery.poll();
			false
		}
		wm::WM_MOUSEWHEEL => {
			gallery.wheel += i32::from((msg.wParam >> 16) as i16);
			let rows = gallery.wheel / wm::WHEEL_DELTA as i32;
			gallery.wheel %= wm::WHEEL_DELTA as i32;
			let last = gallery.cards.paths.borrow().len().div_ceil(columns) - 1;
			let top = gallery
				.top()
				.saturating_add_signed(-rows as isize)
				.min(last);
			// SAFETY: UI 所有の一覧へ表示可能な行番号だけを渡す。
			unsafe { wm::SendMessageW(gallery.list, wm::LB_SETTOPINDEX, top, 0) };
			gallery.poll();
			false
		}
		wm::WM_KEYDOWN => {
			let step = columns * gallery.rows().saturating_sub(1).max(1);
			// 端では選択が一周しないよう移動する。長押しでは画像を再度開かない
			match msg.wParam as u16 {
				kb::VK_LEFT => gallery.select(current.saturating_sub(1)),
				kb::VK_RIGHT => gallery.select(current + 1),
				kb::VK_UP => gallery.select(current.saturating_sub(columns)),
				kb::VK_DOWN => gallery.select(current + columns),
				kb::VK_PRIOR => gallery.select(current.saturating_sub(step)),
				kb::VK_NEXT => gallery.select(current + step),
				kb::VK_HOME => gallery.select(0),
				kb::VK_END => {
					let last = gallery.cards.paths.borrow().len() - 1;
					gallery.select(last);
				}
				_ => {}
			}
			msg.wParam == usize::from(kb::VK_RETURN) && msg.lParam & (1 << 30) == 0
		}
		wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK if msg.hwnd == gallery.list => {
			let x = i32::from(msg.lParam as i16);
			let y = i32::from((msg.lParam >> 16) as i16);
			// 最終行の空きと余白をクリックしても選択中の画像を開かない
			let Some(index) = gallery.cards.hit(gallery.top(), x, y) else {
				return true;
			};
			gallery.select(index);
			msg.message == wm::WM_LBUTTONDBLCLK
		}
		_ => {
			super::dispatch(owner, msg);
			false
		}
	};
	// 画像を開く間は UI 内の一覧を可変借用せず、対象の OS パスを固定する
	if open_image {
		let path = gallery.cards.paths.borrow()[gallery.cards.selected.get()].clone();
		let status = gallery.status;
		let failed = gallery.cards.labels.gallery_failed;
		// 別画面を作れなかった場合も元の選択と縮小画像は残す
		if super::open(viewer, ui, &path).is_err() {
			// SAFETY: 同じ UI スレッドの状態欄へ同期送信し、子が文字列を複製する。
			unsafe { wm::SetWindowTextW(status, wide(failed).as_ptr()) };
		}
	}
	true
}

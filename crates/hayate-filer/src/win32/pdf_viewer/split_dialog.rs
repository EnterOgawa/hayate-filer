//------------------------------------------------------------------------------
/*!
 * - ファイル: split_dialog.rs
 * - 概要: 安全分割の位置と対象ページをプレビューで確認
 * - バージョン: 01.01.00
 * - 作成日: 2026/12/25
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

use super::{
	super::{
		Screen, frame, wide,
		workset_dialog::{Modal, with_modal_owner},
	},
	bitmap::Bitmap,
	split::{self, Cuts, Request, Update},
};
use std::{io, path::PathBuf, sync::mpsc};
use windows_sys::{
	Win32::{
		Foundation::{HWND, RECT},
		Graphics::Gdi as g,
		System::SystemServices::{SS_BITMAP, SS_CENTERIMAGE},
		UI::{Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
	},
	core::w,
};

/// プレビュー画像を STATIC から取り外してから破棄します
struct Picture(HWND);

impl Drop for Picture {
	//------------------------------------------------------------------------------
	/** 同じ UI スレッドで最後の画像を解放します */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		self.replace(std::ptr::null_mut())
	}
}

impl Picture {
	//------------------------------------------------------------------------------
	/** アルファなしの画像を交換し、親の破棄前に旧画像を解放します */
	//------------------------------------------------------------------------------
	fn replace(&self, new: g::HBITMAP) {
		// SAFETY: STATIC が保持するビットマップはこの画面だけが所有する
		unsafe {
			let old = wm::SendMessageW(
				self.0,
				wm::STM_SETIMAGE,
				wm::IMAGE_BITMAP as usize,
				new as isize,
			);
			if old != 0 {
				g::DeleteObject(old as _);
			}
		}
	}
	//------------------------------------------------------------------------------
	/** 原本の画素には触れず、プレビュー用複製にだけ赤い境界を描きます */
	//------------------------------------------------------------------------------
	fn draw(&self, img: &Bitmap, cut: Cuts) -> io::Result<()> {
		let mut data = img.pixels.clone();
		let width = img.width as usize;
		let x = cut.x.map(|p| split::boundary(width, p));
		let y = cut.y.map(|p| split::boundary(img.height as usize, p));
		for (i, pixel) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
			if Some(i % width) == x || Some(i / width) == y {
				pixel.copy_from_slice(&[32, 32, 235, 0]);
			}
			pixel[3] = 0;
		}
		// SAFETY: 直前に検証した幅×高さ×4 バイトを同期コピーさせる
		let bmp = unsafe { g::CreateBitmap(img.width, img.height, 1, 32, data.as_ptr().cast()) };
		if bmp.is_null() {
			return Err(io::Error::last_os_error());
		}
		self.replace(bmp);
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** 所有する子の表示文字列を同期更新します */
//------------------------------------------------------------------------------
fn set(h: HWND, s: &str) {
	// SAFETY: 呼び出し中だけ終端付き文字列を貸す
	unsafe {
		wm::SetWindowTextW(h, wide(s).as_ptr());
	}
}

//------------------------------------------------------------------------------
/** 所有する子の操作可否を切り替えます */
//------------------------------------------------------------------------------
fn enable(h: HWND, on: bool) {
	// SAFETY: ダイアログが生存期間を保証する子だけを操作する
	unsafe {
		kb::EnableWindow(h, on.into());
	}
}

//------------------------------------------------------------------------------
/** 入力欄の文字列を読み、過長入力は切り捨てず拒否します */
//------------------------------------------------------------------------------
fn text(h: HWND) -> String {
	let mut buf = [0u16; 1025];
	// SAFETY: 同じ UI スレッドでバッファ長以内の文字列を受け取る
	let n = unsafe { wm::GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32) } as usize;
	if n >= 1024 {
		return "…".into();
	}
	String::from_utf16_lossy(&buf[..n])
}

//------------------------------------------------------------------------------
/** 選択専用リストの現在位置を読みます */
//------------------------------------------------------------------------------
fn index(h: HWND) -> isize {
	// SAFETY: 同じ画面のコンボボックスに数値だけを問い合わせる
	unsafe { wm::SendMessageW(h, wm::CB_GETCURSEL, 0, 0) }
}

//------------------------------------------------------------------------------
/** 分割線の位置を百分率から千分率に変換し、端や小数第2位以下を拒否します */
//------------------------------------------------------------------------------
fn cut(h: HWND) -> Option<usize> {
	let n = text(h).trim().parse::<f64>().ok()? * 10.0;
	((1.0..=999.0).contains(&n) && (n.round() - n).abs() < 0.00001).then(|| n.round() as usize)
}

//------------------------------------------------------------------------------
/** 確認と保存を一つの作業スレッドに依頼します。確定前の取消では一切書き込みません */
//------------------------------------------------------------------------------
pub(super) fn show(ui: &Screen, owner: HWND, path: PathBuf) -> io::Result<usize> {
	with_modal_owner(ui, owner, "PDF の安全分割", (730, 446), |m| {
		dialog(m, path)
	})
}

//------------------------------------------------------------------------------
/** 境界と出力範囲を確認します。保存中の取消では作業スレッドの停止報告まで画面を保ちます */
//------------------------------------------------------------------------------
fn dialog(m: &Modal<'_>, path: PathBuf) -> io::Result<usize> {
	let controls = std::cell::RefCell::new(Vec::new());
	let add = |class, label: &str, style, id, rect| {
		let h = m.place(class, label, style, id, rect)?;
		controls.borrow_mut().push((h, rect));
		Ok::<_, io::Error>(h)
	};
	let label = |s: &str, x, y, w, h| add(w!("STATIC"), s, 0, 0, (x, y, w, h));
	let button = |s: &str, id, x, y, w| add(w!("BUTTON"), s, wm::WS_TABSTOP, id, (x, y, w, 24));
	let edit = |s: &str, id, x, y, w| {
		add(
			w!("EDIT"),
			s,
			wm::WS_BORDER | wm::WS_TABSTOP | wm::ES_AUTOHSCROLL as u32,
			id,
			(x, y + 2, w, 18),
		)
	};
	let combo = |values: &[&str], id, y| -> io::Result<HWND> {
		let h = add(
			w!("COMBOBOX"),
			"",
			wm::WS_TABSTOP | wm::CBS_DROPDOWNLIST as u32,
			id,
			(460, y, 252, 120),
		)?;
		// SAFETY: 各文字列は同期呼び出し中にリストが複製する
		unsafe {
			for s in values {
				if wm::SendMessageW(h, wm::CB_ADDSTRING, 0, wide(s).as_ptr() as isize) < 0 {
					return Err(io::Error::last_os_error());
				}
			}
			wm::SendMessageW(h, wm::CB_SETCURSEL, 0, 0);
		}
		Ok(h)
	};
	let picture = Picture(add(
		w!("STATIC"),
		"",
		SS_BITMAP | SS_CENTERIMAGE,
		2330,
		(12, 12, 432, 344),
	)?);
	let prev = button("前へ", 2331, 100, 366, 70)?;
	let page = label("", 190, 372, 86, 20)?;
	let next = button("次へ", 2332, 280, 366, 70)?;
	label("分割方法", 460, 14, 252, 18)?;
	let mode = combo(
		&["左右 2 分割", "上下 2 分割", "4 分割（左上から右、下へ）"],
		2333,
		34,
	)?;
	label("左から（%）", 460, 70, 110, 18)?;
	label("上から（%）", 590, 70, 116, 18)?;
	let x = edit("50", 2334, 460, 88, 116)?;
	let y = edit("50", 2335, 590, 88, 122)?;
	label("対象ページ（空欄ですべて）", 460, 126, 252, 18)?;
	let ranges = edit("", 2336, 460, 144, 252)?;
	label("例　1,3-5　　全ページに同じ境界を適用", 460, 170, 255, 30)?;
	label("解像度", 460, 204, 252, 18)?;
	let dpi = combo(&["300 dpi", "600 dpi"], 2337, 224)?;
	label(
		"元のフォルダに領域ごとに別の PDF を保存します。文字の検索や選択はできません。",
		460,
		264,
		252,
		54,
	)?;
	label(
		"赤線は保存されません。個人情報が境界をまたがないか各ページを確認してください。",
		460,
		322,
		252,
		70,
	)?;
	let status = add(
		w!("STATIC"),
		"プレビューを準備しています…",
		0,
		2338,
		(12, 402, 458, 40),
	)?;
	let ok = button("安全分割を実行", 1, 480, 403, 122)?;
	let cancel = button("キャンセル", 2, 610, 403, 102)?;
	let controls = controls.into_inner();
	let mut extent = (0, 0);
	let mut rendered = (0, 0);
	// SAFETY: 同一スレッドの生成直後のウィンドウに枠を加え、最小寸法を値渡しする
	unsafe {
		let style = wm::GetWindowLongW(m.handle, wm::GWL_STYLE) as u32
			| wm::WS_THICKFRAME
			| wm::WS_MAXIMIZEBOX
			| wm::WS_CLIPCHILDREN;
		frame::check(wm::SetWindowLongW(m.handle, wm::GWL_STYLE, style as i32))?;
		let mut outer = RECT {
			right: 730 * m.units / 12,
			bottom: 446 * m.units / 12,
			..Default::default()
		};
		frame::check(wm::AdjustWindowRectEx(
			&mut outer,
			style,
			0,
			wm::WS_EX_DLGMODALFRAME,
		))?;
		let (width, height) = (outer.right - outer.left, outer.bottom - outer.top);
		frame::check(windows_sys::Win32::UI::Shell::SetWindowSubclass(
			m.handle,
			Some(minimum),
			2339,
			((width as usize) << 16) | height as usize,
		))?;
		frame::check(wm::SetWindowPos(
			m.handle,
			std::ptr::null_mut(),
			0,
			0,
			width,
			height,
			wm::SWP_NOMOVE | wm::SWP_NOZORDER | wm::SWP_FRAMECHANGED,
		))?;
	}
	let mut bounds = RECT::default();
	// SAFETY: 自画面を所有する UI スレッドで領域を取得し、画面破棄とともに消えるタイマーを登録する
	unsafe {
		if wm::SetTimer(m.handle, 2339, 60, None) == 0 {
			return Err(io::Error::last_os_error());
		}
	}
	let (send, commands) = mpsc::channel();
	let (updates, receive) = mpsc::channel();
	std::thread::Builder::new()
		.name("pdf-split".into())
		.spawn(move || {
			let result = split::run(&path, commands, &updates);
			let _ = updates.send(Update::Done(result));
		})?;
	let mut sender = Some(send);
	let mut n = 1u32;
	let mut count = 0;
	let mut image = None;
	let mut saving = false;
	let mut redraw = true;
	let mut request = true;
	m.show(mode);
	loop {
		// SAFETY: 生存中のモーダル画面の寸法を UI スレッドで読み取る
		frame::check(unsafe { wm::GetClientRect(m.handle, &mut bounds) })?;
		let size = (bounds.right, bounds.bottom);
		if size != extent && size.0 > 0 && size.1 > 0 {
			// 配置を変える前に、古い画像のまま確定やページ移動を受け付けないようにする
			for h in [ok, prev, next] {
				enable(h, false);
			}
			extent = size;
			let unit = |n: i32| n * m.units / 12;
			let dx = size.0 - unit(730);
			let dy = size.1 - unit(446);
			for &(h, (left, top, width, height)) in &controls {
				let preview = h == picture.0;
				let shift = if left >= 460 {
					dx
				} else if (366..400).contains(&top) {
					dx / 2
				} else {
					0
				};
				super::super::view::place(
					h,
					unit(left) + shift,
					unit(top) + if top >= 366 { dy } else { 0 },
					unit(width) + if preview || h == status { dx } else { 0 },
					unit(height) + if preview { dy } else { 0 },
				)?;
			}
		}
		if request || (!saving && image.is_some() && extent != rendered) {
			rendered = extent;
			// SAFETY: 配置済みの画像欄の実寸だけをワーカーへ送る
			frame::check(unsafe { wm::GetClientRect(picture.0, &mut bounds) })?;
			request = false;
			redraw = true;
			set(status, "プレビューを準備しています…");
			image = None;
			picture.replace(std::ptr::null_mut());
			if let Some(tx) = &sender {
				let _ = tx.send(Request::View(n, bounds.right as u32, bounds.bottom as u32));
			}
		}
		if redraw {
			redraw = false;
			let horizontal = index(mode) != 1;
			let vertical = index(mode) != 0;
			enable(x, horizontal);
			enable(y, vertical);
			enable(prev, image.is_some() && n > 1);
			enable(next, image.is_some() && n < count);
			let cuts = Cuts {
				x: if horizontal { cut(x) } else { None },
				y: if vertical { cut(y) } else { None },
			};
			let valid = (!horizontal || cuts.x.is_some()) && (!vertical || cuts.y.is_some());
			enable(ok, valid && image.is_some());
			if let Some(img) = &image {
				picture.draw(img, cuts)?;
				set(page, &format!("{n} / {count}"));
				set(
					status,
					if valid {
						"← → で縦線、↑ ↓ で横線を 0.1 % ずつ移動できます。"
					} else {
						"0.1 ～ 99.9 % を入力してください。"
					},
				);
			}
		}
		let action = m.next_filtered(
			cancel,
			&[x, y, ranges],
			Some(mode),
			&[1, 2331, 2332],
			|msg| {
				if !saving
					&& msg.message == wm::WM_KEYDOWN
					&& (37..=40).contains(&msg.wParam)
					&& msg.hwnd != ranges
				{
					// SAFETY: 展開中の選択肢では標準の矢印操作を優先する
					let open = unsafe {
						[mode, dpi]
							.into_iter()
							.any(|h| wm::SendMessageW(h, wm::CB_GETDROPPEDSTATE, 0, 0) != 0)
					};
					if !open {
						let field = if matches!(msg.wParam, 37 | 39) { x } else { y };
						// SAFETY: 所有する位置入力欄が有効な場合だけ数値を更新する
						if unsafe { kb::IsWindowEnabled(field) } != 0
							&& let Some(value) = cut(field)
						{
							let next = if msg.wParam <= 38 {
								value - 1
							} else {
								value + 1
							}
							.clamp(1, 999);
							set(field, &format!("{:.1}", next as f64 / 10.0));
							return Some(4);
						}
						return Some(0);
					}
				}
				if msg.hwnd == dpi && msg.message == wm::WM_KEYDOWN && matches!(msg.wParam, 13 | 27)
				{
					// SAFETY: ドロップダウンを開いている間の確定と取消はコンボ自身に渡す
					unsafe {
						if wm::SendMessageW(dpi, wm::CB_GETDROPPEDSTATE, 0, 0) != 0 {
							wm::DispatchMessageW(msg);
							return Some(0);
						}
					}
				}
				if msg.hwnd == m.handle && msg.message == wm::WM_TIMER && msg.wParam == 2339 {
					return Some(3);
				}
				if msg.hwnd == m.handle
					&& msg.message == frame::COMMAND
					&& matches!(msg.wParam & 65535, 2333..=2335)
				{
					return Some(4);
				}
				None
			},
		)?;
		match action {
			2 if !saving => return Ok(0),
			2 => {
				sender.take();
				set(status, "処理中の領域を終えて中止します…");
				enable(cancel, false);
			}
			3 => loop {
				match receive.try_recv() {
					Ok(Update::Preview(img, total)) => {
						image = Some(img);
						count = total;
						redraw = true;
					}
					Ok(Update::Progress(done, total)) => {
						set(status, &format!("保存中　{done} / {total} 件"))
					}
					Ok(Update::Done(result)) => return result,
					Err(mpsc::TryRecvError::Empty) => break,
					Err(_) => return Err(io::ErrorKind::BrokenPipe.into()),
				}
			},
			_ if saving => {}
			2331 | 2332 if image.is_some() => {
				n = if action == 2331 {
					n.saturating_sub(1).max(1)
				} else {
					(n + 1).min(count)
				};
				request = true;
				redraw = true;
			}
			4 => redraw = true,
			1 if image.is_some() => {
				let cuts = Cuts {
					x: (index(mode) != 1).then(|| cut(x)).flatten(),
					y: (index(mode) != 0).then(|| cut(y)).flatten(),
				};
				if (index(mode) != 1 && cuts.x.is_none()) || (index(mode) != 0 && cuts.y.is_none())
				{
					continue;
				}
				let range = text(ranges);
				if let Err(err) = super::super::pdf_pages::intervals(&range, count as usize) {
					set(status, &err.to_string());
					continue;
				}
				if let Some(tx) = &sender {
					tx.send(Request::Save(
						range,
						cuts,
						if index(dpi) == 1 { 600 } else { 300 },
					))
					.map_err(|_| io::ErrorKind::BrokenPipe)?;
				}
				saving = true;
				for h in [mode, x, y, dpi, ranges, prev, next, ok] {
					enable(h, false)
				}
				set(cancel, "中止");
				set(status, "分割して保存しています…");
			}
			_ => {}
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 初期サイズを下限にし、設定欄とプレビューの重なりを防ぎます
 *
 * # Safety
 *
 * 作成元で登録した画面に限り、OS がメッセージ中に貸す構造体を参照します
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn minimum(
	h: HWND,
	msg: u32,
	word: usize,
	param: isize,
	id: usize,
	size: usize,
) -> isize {
	use windows_sys::Win32::UI::Shell;
	// SAFETY: WM_GETMINMAXINFO の有効期間内だけ下限を書き換え、破棄時に同じ手続きを解除する
	unsafe {
		if msg == wm::WM_GETMINMAXINFO && param != 0 {
			let min = &mut (*(param as *mut wm::MINMAXINFO)).ptMinTrackSize;
			min.x = (size >> 16) as i32;
			min.y = (size & 65535) as i32;
			return 0;
		}
		if msg == wm::WM_NCDESTROY {
			Shell::RemoveWindowSubclass(h, Some(minimum), id);
		}
		Shell::DefSubclassProc(h, msg, word, param)
	}
}

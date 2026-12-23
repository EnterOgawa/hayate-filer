//------------------------------------------------------------------------------
/*!
 * - ファイル: layout.rs
 * - 概要: 動画と音声の再生画面を配置し、映像枠の描画と全画面表示を管理します。
 * - バージョン: 01.02.00
 * - 作成日: 2026/12/20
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
	CLOSE, Engine, FULL, Labels, MUTE, PLAY, POLL, RANGE, SEEK, SLIDER, STATUS, STOP, Screen,
	VOLUME, icons::Icons,
};
use crate::win32::{
	frame::{self, check},
	view::place,
	viewer, workset_dialog,
};
use std::{
	cell::RefCell,
	io,
	path::Path,
	ptr::null_mut,
	rc::{Rc, Weak},
};
use windows_sys::{
	Win32::{
		Foundation::{HWND, RECT},
		Graphics::Gdi as gdi,
		System::SystemServices::{SS_BLACKRECT, SS_CENTERIMAGE, SS_NOPREFIX, SS_NOTIFY},
		UI::{Controls as cc, Input::KeyboardAndMouse as kb, Shell, WindowsAndMessaging as wm},
	},
	core::w,
};

const CANVAS: usize = 1951;
const TIME: usize = 1952;
const LEVEL: usize = 1953;
const NAME: usize = 1954;
const TBM_GETPOS: u32 = wm::WM_USER;

thread_local! {
	/// 同一スレッドで描画中のみプレーヤーを借り、ウィンドウの寿命は延ばしません。
	static VIDEO: RefCell<(HWND,Weak<RefCell<Engine>>)> = const {RefCell::new((null_mut(),Weak::new()))};
}

//------------------------------------------------------------------------------
/** 同じ UI スレッドで所有する映像枠と再生機を関連付けます。 */
//------------------------------------------------------------------------------
pub(super) fn attach(canvas: HWND, engine: &Rc<RefCell<Engine>>) {
	VIDEO.replace((canvas, Rc::downgrade(engine)));
}

/// 再生画面と各コントロールです。
pub(super) struct Window {
	/// プレーヤーのトップレベル画面です。
	pub owner: HWND,
	/// 子ボタンの破棄まで保持する再生アイコンです。
	pub(super) icons: Icons,
	/// 映像を描画する子です。
	pub canvas: HWND,
	/// 再生または一時停止です。
	pub play: HWND,
	/// 再生位置の指定欄です。
	pub seek: HWND,
	/// 音量の指定欄です。
	pub volume: HWND,
	/// 消音を切り替えます。
	pub mute: HWND,
	/// 音量の百分率です。
	pub level: HWND,
	/// 操作案内またはエラーです。
	pub status: HWND,
	/// 現在位置と全体の長さです。
	pub time: HWND,
	/// 閉じるまで各子が借用するフォントです。
	font: gdi::HFONT,
	/// 画面を全体表示する前の位置とスタイルです。
	normal: Option<(wm::WINDOWPLACEMENT, i32)>,
	/// 開いた時点で決めた動画または音声の寸法保存先です。
	kind: crate::win32::viewer_size::Kind,
	/// 映像枠が有効なら真です。
	video: bool,
	/// レイアウト単位です。
	unit: i32,
}

impl Drop for Window {
	//------------------------------------------------------------------------------
	/** 再生機の終了後、専用のタイマー、子画面、フォントを解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		VIDEO.with_borrow_mut(|(child, reference)| {
			// 別の再生画面に切り替わっていれば関連を残す
			if *child == self.canvas {
				*child = null_mut();
				*reference = Weak::new();
			}
		});
		// SAFETY: 所有スレッドが閉じる順序を保証し、各ハンドルを一度だけ解放する。
		unsafe {
			wm::KillTimer(self.owner, POLL);
			wm::DestroyWindow(self.owner);
			gdi::DeleteObject(self.font);
		}
	}
}

impl Window {
	//------------------------------------------------------------------------------
	/** 所有者のフォントに合わせた独立画面を生成します。失敗時は生成済みの子も破棄します。 */
	//------------------------------------------------------------------------------
	pub(super) fn create(ui: &Screen, path: &Path, video: bool) -> io::Result<Self> {
		let t = ui.layout.language.labels();
		let name = path
			.file_name()
			.ok_or(io::ErrorKind::InvalidInput)?
			.to_string_lossy();
		// 動画では映像領域を確保し音声は操作部に絞る
		let size = if video {
			viewer::dialog_size_with_limit(ui, 900, 608)
		} else {
			(658, 138)
		};
		let modal = workset_dialog::create(ui, &format!("{} — {name}", t.media_title), size)?;
		let owner = modal.handle;
		let unit = modal.units;
		let create = || -> io::Result<Self> {
			let add = |class, caption: &str, style, id| {
				modal.place(class, caption, style, id, (0, 0, 1, 1))
			};
			let button =
				|text: &str, id| add(w!("BUTTON"), text, wm::WS_TABSTOP | wm::BS_ICON as u32, id);
			let text = |value: &str, id| add(w!("STATIC"), value, SS_CENTERIMAGE | SS_NOPREFIX, id);
			let track = |id, max: i32| -> io::Result<HWND> {
				let field = add(
					cc::TRACKBAR_CLASSW,
					"",
					cc::TBS_NOTICKS | wm::WS_TABSTOP,
					id,
				)?;
				// SAFETY: 所有するトラックバーへ整数の上限とページ幅だけを指定する。
				unsafe {
					wm::SendMessageW(field, cc::TBM_SETRANGEMAX, 1, max as isize);
					wm::SendMessageW(field, cc::TBM_SETPAGESIZE, 0, (max / 20) as isize);
				}
				Ok(field)
			};
			let canvas = add(w!("STATIC"), "", SS_BLACKRECT | SS_NOTIFY, CANVAS)?;
			let title = text(&name, NAME)?;
			let play = button(t.media_play, PLAY)?;
			let stop = button(t.media_stop, STOP)?;
			let mute = button(t.media_mute, MUTE)?;
			let full = button(t.media_full, FULL)?;
			let close = button(t.viewer_close, CLOSE)?;
			let seek = track(SEEK, RANGE as i32)?;
			let volume = track(VOLUME, 100)?;
			let status = text(t.media_loading, STATUS)?;
			let level = text("", LEVEL)?;
			let time = text("00:00:00 / 00:00:00", TIME)?;
			// SAFETY: 親子の構築完了後に数値だけを通知手続きへ渡す。後始末は子の破棄で行う。
			unsafe {
				let style = wm::GetWindowLongW(owner, wm::GWL_STYLE) as u32
					| wm::WS_CLIPCHILDREN
					| wm::WS_THICKFRAME
					| wm::WS_MAXIMIZEBOX;
				check(wm::SetWindowLongW(owner, wm::GWL_STYLE, style as i32))?;
				check(Shell::SetWindowSubclass(
					owner,
					Some(resize),
					POLL,
					unit as usize,
				))?;
				check(Shell::SetWindowSubclass(canvas, Some(paint), CANVAS, 0))?;
				check(wm::SetWindowPos(
					owner,
					null_mut(),
					0,
					0,
					0,
					0,
					wm::SWP_FRAMECHANGED
						| wm::SWP_NOSIZE
						| wm::SWP_NOMOVE
						| wm::SWP_NOZORDER
						| wm::SWP_NOACTIVATE,
				))?;
				check(i32::from(wm::SetTimer(owner, POLL, 100, None) != 0))?;
				// 音声だけの初期画面には映像枠を出さない
				wm::ShowWindow(canvas, if video { wm::SW_SHOW } else { wm::SW_HIDE });
			}
			arrange(owner, unit)?;
			let icons = Icons::new(owner)?;
			let (font, _) = frame::make_font(ui.frame.points)?;
			// 文字を持つ部品に共通フォントを貸す
			for child in [title, play, stop, mute, full, close, status, level, time] {
				// SAFETY: フォントは個々の子の破棄まで所有する。
				unsafe {
					wm::SendMessageW(child, wm::WM_SETFONT, font as usize, 0);
				}
			}
			icons.attach(owner);
			Ok(Self {
				icons,
				owner,
				canvas,
				play,
				seek,
				volume,
				mute,
				level,
				status,
				time,
				font,
				video,
				unit,
				normal: None,
				// 読み込み後の映像判定で保存先が変わらないように固定する。
				kind: if video {
					crate::win32::viewer_size::Kind::Video
				} else {
					crate::win32::viewer_size::Kind::Audio
				},
			})
		};
		create().inspect_err(|_| {
			// SAFETY: 所有権を返せなかった未表示画面のみをここで破棄する。
			unsafe {
				wm::DestroyWindow(owner);
			}
		})
	}

	//------------------------------------------------------------------------------
	/** 所有者は操作可能なまま再生画面を前面へ出します。 */
	//------------------------------------------------------------------------------
	pub(super) fn show(&self) {
		// SAFETY: UI 所有の有効な親と子にだけ表示・入力を要求する。
		unsafe {
			wm::ShowWindow(self.owner, self.kind.prepare(self.owner));
			wm::SetForegroundWindow(self.owner);
			kb::SetFocus(self.owner);
		}
	}

	//------------------------------------------------------------------------------
	/** 読み込み前やエラー時には閉じる操作だけを残します。 */
	//------------------------------------------------------------------------------
	pub(super) fn enable(&self, value: bool) {
		// SAFETY: 同じスレッドで生成した子だけを操作する。シークは時間取得後に許可する。
		unsafe {
			// 読込状態に応じて操作部の有効性を一括変更する
			for id in [PLAY, STOP, MUTE, FULL, VOLUME] {
				kb::EnableWindow(child(self.owner, id), value.into());
			}
			kb::EnableWindow(self.seek, 0);
		}
	}

	//------------------------------------------------------------------------------
	/** 音声だけなら映像枠を隠して曲名を表示します。 */
	//------------------------------------------------------------------------------
	pub(super) fn video(&mut self, video: bool) -> io::Result<()> {
		// 実際の映像の有無が想定と異なるときだけ再配置する
		if video != self.video {
			self.video = video;
			// SAFETY: 所有する子の表示を切り替える。
			unsafe {
				// 再生可能な映像の有無に表示を合わせる
				wm::ShowWindow(self.canvas, if video { wm::SW_SHOW } else { wm::SW_HIDE });
			}
			arrange(self.owner, self.unit)?;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 全画面解除時の復帰情報を保持中なら真です。 */
	//------------------------------------------------------------------------------
	pub(super) fn is_full(&self) -> bool {
		self.normal.is_some()
	}

	//------------------------------------------------------------------------------
	/** 現在のモニターに広げるか、直前の通常・最大化状態に戻します。 */
	//------------------------------------------------------------------------------
	pub(super) fn fullscreen(&mut self, t: &Labels) -> io::Result<()> {
		// 音声のみでの全画面化を防ぐ
		if !self.video {
			return Ok(());
		}
		let hwnd = self.owner;
		// SAFETY: 自画面の配置を値で退避し、モニターの借用中だけ書き込み先を貸す。
		unsafe {
			// 退避した位置と枠があれば通常表示に戻す
			if let Some((position, style)) = self.normal.take() {
				wm::SetWindowLongW(hwnd, wm::GWL_STYLE, style);
				check(wm::SetWindowPlacement(hwnd, &position))?;
				check(wm::SetWindowPos(
					hwnd,
					null_mut(),
					0,
					0,
					0,
					0,
					wm::SWP_FRAMECHANGED | wm::SWP_NOZORDER | wm::SWP_NOMOVE | wm::SWP_NOSIZE,
				))?;
				self.icons.update(child(hwnd, FULL), false, t.media_full);
			} else {
				let mut position = wm::WINDOWPLACEMENT {
					length: size_of::<wm::WINDOWPLACEMENT>() as u32,
					..Default::default()
				};
				check(wm::GetWindowPlacement(hwnd, &mut position))?;
				let mut info = gdi::MONITORINFO {
					cbSize: size_of::<gdi::MONITORINFO>() as u32,
					..Default::default()
				};
				check(gdi::GetMonitorInfoW(
					gdi::MonitorFromWindow(hwnd, gdi::MONITOR_DEFAULTTONEAREST),
					&mut info,
				))?;
				self.kind.before_fullscreen(hwnd);
				// 最大化を一度解除してモニターの全域に合わせる
				if wm::IsZoomed(hwnd) != 0 {
					wm::ShowWindow(hwnd, wm::SW_RESTORE);
				}
				let style = wm::GetWindowLongW(hwnd, wm::GWL_STYLE);
				self.normal = Some((position, style));
				wm::SetWindowLongW(
					hwnd,
					wm::GWL_STYLE,
					style & !((wm::WS_CAPTION | wm::WS_THICKFRAME) as i32),
				);
				let r = info.rcMonitor;
				check(wm::SetWindowPos(
					hwnd,
					wm::HWND_TOP,
					r.left,
					r.top,
					r.right - r.left,
					r.bottom - r.top,
					wm::SWP_FRAMECHANGED,
				))?;
				self.icons
					.update(child(hwnd, FULL), true, t.media_exit_full);
			}
		}
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** 構築済みの再生画面から、指定した子を所有権を変えずに取得します。 */
//------------------------------------------------------------------------------
fn child(owner: HWND, id: usize) -> HWND {
	// SAFETY: 仮想 ID は同じスレッドで生成済みの子に対応する。
	unsafe { wm::GetDlgItem(owner, id as i32) }
}

//------------------------------------------------------------------------------
/** 映像枠と操作部を実寸に合わせます。失敗時は再生元ファイルを変更しません。 */
//------------------------------------------------------------------------------
fn arrange(owner: HWND, unit: i32) -> io::Result<()> {
	let mut r = RECT::default();
	let scale = |n: i32| n * unit / 12;
	let canvas = child(owner, CANVAS);
	// SAFETY: 所有する親のクライアント座標と、親の表示前でも子の表示指定を読み取る。
	let video = unsafe {
		check(wm::GetClientRect(owner, &mut r))?;
		wm::GetWindowLongW(canvas, wm::GWL_STYLE) as u32 & wm::WS_VISIBLE != 0
	};
	let w = r.right;
	let base = r.bottom - scale(96);
	let gap = scale(10);
	let row = base + scale(34);
	// SAFETY: 表示先に合わせ、ファイル名と全画面ボタンを表示または非表示にする。
	unsafe {
		wm::ShowWindow(
			child(owner, NAME),
			// 映像がない場合だけファイル名欄を見せる
			if video { wm::SW_HIDE } else { wm::SW_SHOW },
		);
		wm::ShowWindow(
			child(owner, FULL),
			// 全画面ボタンは映像がある場合だけ表示する
			if video { wm::SW_SHOW } else { wm::SW_HIDE },
		);
	}
	// 操作部を除いた領域を映像に割り当てる
	if video {
		place(canvas, 0, 0, w, base)?;
	} else {
		place(child(owner, NAME), gap, 0, w - 2 * gap, base)?;
	}
	place(
		child(owner, SEEK),
		gap,
		base + scale(5),
		w - scale(163),
		scale(24),
	)?;
	place(
		child(owner, TIME),
		w - scale(144),
		base + scale(5),
		scale(138),
		scale(24),
	)?;
	// 再生と音量の各部品を同じ基準線に並べる
	for (id, x, width) in [
		(PLAY, 10, 36),
		(STOP, 50, 36),
		(MUTE, 100, 36),
		(VOLUME, 141, 130),
		(LEVEL, 275, 43),
	] {
		place(child(owner, id), scale(x), row, scale(width), scale(26))?;
	}
	// 動画のときだけ右端に全画面操作を配置する
	if video {
		place(child(owner, FULL), w - scale(86), row, scale(36), scale(26))?;
	}
	place(
		child(owner, CLOSE),
		w - scale(46),
		row,
		scale(36),
		scale(26),
	)?;
	place(
		child(owner, STATUS),
		gap,
		base + scale(66),
		w - 2 * gap,
		scale(23),
	)
}

//------------------------------------------------------------------------------
/**
 * 操作中のスライダー通知を整数に変換し、親の入力ループで処理します。
 * # Safety
 * 生成した画面の所有スレッドだけで呼び、通知のポインターを外に持ち出しません。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn resize(
	hwnd: HWND,
	msg: u32,
	wp: usize,
	lp: isize,
	id: usize,
	data: usize,
) -> isize {
	// SAFETY: このサブクラスを登録した画面の子と通知だけを使用する。
	unsafe {
		match msg {
			wm::WM_NOTIFY
				if lp != 0 && (*(lp as *const cc::NMHDR)).code == cc::TTN_GETDISPINFOW =>
			{
				let tip = &mut *(lp as *mut cc::NMTTDISPINFOW);
				wm::GetWindowTextW(
					tip.hdr.idFrom as HWND,
					tip.szText.as_mut_ptr(),
					tip.szText.len() as i32,
				);
				return 0;
			}
			wm::WM_GETMINMAXINFO if lp != 0 => {
				let min = &mut (*(lp as *mut wm::MINMAXINFO)).ptMinTrackSize;
				min.x = 640 * data as i32 / 12;
				min.y = 168 * data as i32 / 12;
				return 0;
			}
			wm::WM_SIZE if wp != wm::SIZE_MINIMIZED as usize => {
				let _ = arrange(hwnd, data as i32);
			}
			wm::WM_HSCROLL if lp != 0 => {
				// 二つのスライダーのどちらが通知したか調べる
				for field in [VOLUME, SEEK] {
					// 操作した部品から現在位置を直接取得する
					if child(hwnd, field) as isize == lp {
						let value = wm::SendMessageW(lp as HWND, TBM_GETPOS, 0, 0) + 1;
						let code = wp as u32 & 0xffff;
						// 最終位置の重複通知を一度にまとめる
						if code != cc::TB_THUMBPOSITION {
							wm::PostMessageW(
								hwnd,
								SLIDER,
								field,
								// ドラッグ中の予告と確定を符号で区別する
								if code == cc::TB_THUMBTRACK {
									-value
								} else {
									value
								},
							);
						}
						return 0;
					}
				}
			}
			wm::WM_NCDESTROY => {
				Shell::RemoveWindowSubclass(hwnd, Some(resize), id);
			}
			_ => {}
		}
		Shell::DefSubclassProc(hwnd, msg, wp, lp)
	}
}

//------------------------------------------------------------------------------
/**
 * 再描画要求中だけ対応するエンジンを借用し、映像を更新します。
 * # Safety
 * 親が UI スレッドで生成した静的コントロールに対する呼び出しだけを扱います。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn paint(
	hwnd: HWND,
	msg: u32,
	wp: usize,
	lp: isize,
	id: usize,
	_data: usize,
) -> isize {
	// SAFETY: BeginPaint の取得先と対になる EndPaint を同じ呼び出しで使う。
	unsafe {
		match msg {
			wm::WM_PAINT => {
				let mut ps = gdi::PAINTSTRUCT::default();
				let dc = gdi::BeginPaint(hwnd, &mut ps);
				let engine = VIDEO.with_borrow(
					// 現在の映像枠からの再描画だけを受け付ける
					|(child, weak)| if hwnd == *child { weak.upgrade() } else { None },
				);
				// 再入中に再生機を重ねて借りず描画可能な場合だけ更新する
				if let Some(engine) = engine
					&& let Ok(engine) = engine.try_borrow()
				{
					engine.repaint();
				} else {
					gdi::FillRect(dc, &ps.rcPaint, gdi::GetStockObject(gdi::BLACK_BRUSH) as _);
				}
				gdi::EndPaint(hwnd, &ps);
				return 0;
			}
			wm::WM_ERASEBKGND => return 1,
			wm::WM_SIZE => {
				gdi::InvalidateRect(hwnd, std::ptr::null(), 0);
			}
			wm::WM_LBUTTONDBLCLK => {
				wm::PostMessageW(wm::GetParent(hwnd), frame::COMMAND, FULL, 0);
				return 0;
			}
			wm::WM_NCDESTROY => {
				Shell::RemoveWindowSubclass(hwnd, Some(paint), id);
			}
			_ => {}
		}
		Shell::DefSubclassProc(hwnd, msg, wp, lp)
	}
}

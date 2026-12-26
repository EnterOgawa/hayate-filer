//------------------------------------------------------------------------------
/*!
 * - ファイル: copy_dialog.rs
 * - 概要: 通常コピーの進捗を表示し、主画面の操作を妨げずに中止を受け付けます
 * - バージョン: 01.06.00
 * - 作成日: 2026/12/18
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
 * 備考: 画面は UI スレッドが所有します。作業スレッドとは進捗情報だけを共有します。
 */
//------------------------------------------------------------------------------

use std::{cell::Cell, io, path::Path, sync::Arc};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::SystemServices::{SS_CENTERIMAGE, SS_NOPREFIX, SS_PATHELLIPSIS};
use windows_sys::Win32::UI::{
	Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm,
};
use windows_sys::core::w;

use super::{Language, Screen, frame, frame::check, transfer, view::place, wide};

// 閉じる操作を共通の取消番号と同じ扱いにする
const CANCEL: usize = 2;
const BAR: usize = 1200;
const DETAILS: usize = 1201;
const DESTINATION: usize = 1202;
const FILES: usize = 1203;

/// 貼り付け一件の UI 側の所有物です。完了回収時に画面とハンドルをまとめて破棄します
#[derive(Default)]
pub(super) struct Display {
	/// 依頼ごとに新しく割り当て、表示先のタブが変わっても転送側と共有する進捗です
	pub(super) shared: Arc<transfer::Progress>,
	/// 表示前は None。生成・更新失敗後は同じ依頼では再生成せず、状態欄で案内します
	window: Option<io::Result<Window>>,
}

impl Display {
	//------------------------------------------------------------------------------
	/** UI で宛先 path と残り件数 count とサイズ・更新日時の一致数 same を表示し、明示的な選択だけを返します。閉じた場合は取り消します */
	//------------------------------------------------------------------------------
	pub(super) fn confirm(
		&mut self,
		ui: &Screen,
		path: &std::path::Path,
		count: usize,
		same: usize,
	) -> io::Result<transfer::Decision> {
		use transfer::Decision;
		use windows_sys::{Win32::UI::WindowsAndMessaging as wm, core::w};
		self.window.take();
		let t = ui.layout.language.labels();
		super::workset_dialog::with_modal(
			ui,
			t.copy_title,
			(536, if same > 0 { 260 } else { 220 }),
			|m| {
				let text = format!("{}   ({count})", t.ftp_overwrite);
				m.place(w!("STATIC"), &text, 0, 1062, (12, 10, 512, 46))?;
				m.place(
					w!("EDIT"),
					&path.to_string_lossy(),
					wm::WS_TABSTOP | wm::WS_VSCROLL | (wm::ES_MULTILINE | wm::ES_READONLY) as u32,
					1065,
					(12, 58, 512, 66),
				)?;
				for (id, label, x, y) in [
					(1, t.ssh_overwrite, 12, 138),
					(3, t.sync_skipped, 186, 138),
					(4, t.sync_overwrite_all, 12, 176),
					(5, t.sync_skip_all, 186, 176),
				] {
					if count > 1 || id < 4 {
						m.place(w!("BUTTON"), label, wm::WS_TABSTOP, id, (x, y, 164, 30))?;
					}
				}
				if same > 0 {
					m.place(
						w!("BUTTON"),
						&format!("{}  ({same})", t.copy_resume),
						wm::WS_TABSTOP,
						6,
						(12, 214, 512, 32),
					)?;
				}
				let cancel = m.place(
					w!("BUTTON"),
					t.key_cancel,
					wm::WS_TABSTOP | wm::BS_DEFPUSHBUTTON as u32,
					2,
					(360, 138, 164, 30),
				)?;
				m.show(cancel);
				Ok(
					match m.next_action_fields(cancel, &[], None, &[1, 3, 4, 5, 6])? {
						1 => Decision::Replace,
						3 => Decision::Skip,
						4 if count > 1 => Decision::ReplaceAll,
						5 if count > 1 => Decision::SkipAll,
						6 if same > 0 => Decision::Resume,
						_ => Decision::Cancel,
					},
				)
			},
		)
	}

	//------------------------------------------------------------------------------
	/** ui で開始時の destination と進捗を表示します。状態欄の案内が不要な間だけ None を返します */
	//------------------------------------------------------------------------------
	pub(super) fn refresh(
		&mut self,
		ui: &Screen,
		destination: &Path,
		parts: bool,
	) -> Option<String> {
		// 列挙中に画面を開いた後で競合が見つかり、シェルに引き継ぐ場合もある
		let Some(snapshot) = self.shared.snapshot() else {
			if let Some(reason) = self.shared.fallback.get() {
				self.window.take();
				let t = ui.layout.language.labels();
				let reason = match reason {
					transfer::Fallback::Conflict => t.shell_conflict,
					transfer::Fallback::Limit => t.shell_limit,
					transfer::Fallback::Special => t.shell_special,
				};
				return Some(format!("Windows ({reason})"));
			}
			// 引き継ぎ後は一覧の Esc を案内し続けず、受付時の表示に戻す
			return self
				.window
				.take()
				.map(|_| ui.layout.language.labels().context_busy.to_owned());
		};
		// 作成と更新は一つの画面だけを対象とし、失敗時も状態欄と一覧の Esc を残す
		match &self.window {
			None => self.window = Some(Window::open(ui, destination, &snapshot, parts)),
			Some(Ok(window)) => {
				// 進捗が止まったように見える古い画面を残さない
				if let Err(error) = window.update(ui.layout.language, destination, &snapshot) {
					self.window = Some(Err(error));
				}
			}
			Some(Err(_)) => {}
		}
		let labels = ui.layout.language.labels();
		Some(if parts {
			labels.parts_busy.to_owned()
		} else {
			snapshot.message(labels, None)
		})
	}

	//------------------------------------------------------------------------------
	/** 主ループの msg が進捗画面宛てなら配送して真を返します。停止要求後も画面を保ちます */
	//------------------------------------------------------------------------------
	pub(super) fn input(&self, msg: &wm::MSG) -> bool {
		// 生成前と表示失敗後は主画面の入力をそのまま受け付ける
		let Some(Ok(window)) = &self.window else {
			return false;
		};
		let handle = window.frame.handle;
		// SAFETY: UI スレッド所有の進捗画面とメッセージの宛先の親子関係だけを調べる
		if msg.hwnd != handle && unsafe { wm::IsChild(handle, msg.hwnd) } == 0 {
			return false;
		}
		// 主画面のショートカットへ流さず、キャンセルボタンと同じ停止要求へまとめる
		if (msg.message == frame::COMMAND && msg.wParam == CANCEL)
			|| (msg.message == wm::WM_KEYDOWN
				&& (msg.wParam == usize::from(kb::VK_ESCAPE)
					|| (msg.hwnd == window.cancel && msg.wParam == usize::from(kb::VK_RETURN))))
		{
			self.shared.cancel();
			return true;
		}
		// SAFETY: 取得した UI スレッドで、この画面の未処理メッセージだけを元の宛先へ配送する
		unsafe {
			// Tab による子への移動だけはダイアログの標準手順を使う
			if msg.message != wm::WM_KEYDOWN
				|| msg.wParam != usize::from(kb::VK_TAB)
				|| wm::IsDialogMessageW(handle, msg) == 0
			{
				wm::TranslateMessage(msg);
				wm::DispatchMessageW(msg);
			}
		}
		true
	}
}

/// 主画面の表示言語に追従し、専用フォントをコピーの完了まで維持します
struct Window {
	/// 分割・結合ではコピー専用の案内を表示しません
	parts: bool,
	/// 子と専用フォントの所有者です
	frame: frame::Frame,
	/// 表題と固定ラベルを最後に更新した言語です
	language: Cell<Language>,
	/// 開始時のコピー先を表示します
	target: HWND,
	/// 転送済みの割合を表示する標準コントロールです
	bar: HWND,
	/// 割合、転送量、平均速度または処理段階を表示します
	details: HWND,
	/// 確定済みのファイル数と総数を表示します
	files: HWND,
	/// 停止要求の後には操作を無効にします
	cancel: HWND,
}

impl Window {
	//------------------------------------------------------------------------------
	/** ui の入力先を維持して destination と snapshot を表示します。失敗時は画面を破棄します */
	//------------------------------------------------------------------------------
	fn open(
		ui: &Screen,
		destination: &Path,
		snapshot: &transfer::Snapshot,
		parts: bool,
	) -> io::Result<Self> {
		let language = ui.layout.language;
		let labels = language.labels();
		let title = format!(
			"{} — {}",
			if parts {
				labels.parts_title
			} else {
				labels.copy_title
			},
			crate::TITLE
		);
		let unit = ui.frame.px.max(12);
		let width = 34 * unit;
		let button = 7 * unit;
		let frame = frame::popup(
			&ui.frame,
			"HayateFiler.CopyProgress",
			&title,
			width + 2 * unit,
			11 * unit,
		)?;
		// 取得済みの場合だけ、主画面と同じアイコンを表示する
		if let Some(icons) = &ui.icons {
			// SAFETY: 所有者である主画面のアイコンは、進捗画面を破棄した後まで有効
			unsafe {
				wm::SendMessageW(
					frame.handle,
					wm::WM_SETICON,
					wm::ICON_SMALL as usize,
					icons.title() as isize,
				);
			}
		}
		let label = |text: &str, style, id| {
			frame::child(
				&frame,
				w!("STATIC"),
				text,
				SS_CENTERIMAGE | SS_NOPREFIX | style,
				id,
			)
		};
		let path = format!(
			"{}   {}",
			if parts {
				labels.folder
			} else {
				labels.copy_destination
			},
			destination.display()
		);
		let target = label(&path, SS_PATHELLIPSIS, DESTINATION)?;
		let bar = frame::child(&frame, cc::PROGRESS_CLASSW, "", cc::PBS_SMOOTH, BAR)?;
		let details = label("", 0, DETAILS)?;
		let files = label("", 0, FILES)?;
		let cancel = frame::child(
			&frame,
			w!("BUTTON"),
			labels.key_cancel,
			wm::WS_TABSTOP,
			CANCEL,
		)?;
		place(target, unit, unit / 2, width, 2 * unit)?;
		place(bar, unit, 3 * unit, width, unit * 3 / 2)?;
		place(details, unit, 5 * unit, width, 2 * unit)?;
		place(files, unit, 8 * unit, width - button - unit, 2 * unit)?;
		place(cancel, unit + width - button, 8 * unit, button, 2 * unit)?;
		// SAFETY: 同じ UI スレッドで生成した標準進捗バーに数値だけを同期送信する
		unsafe { wm::SendMessageW(bar, cc::PBM_SETRANGE32, 0, 100) };
		let window = Self {
			frame,
			parts,
			language: Cell::new(language),
			target,
			bar,
			details,
			files,
			cancel,
		};
		window.update(language, destination, snapshot)?;
		// SAFETY: 所有者のフォーカスを奪わず、すべての子の設定を終えた画面を表示する
		unsafe { wm::ShowWindow(window.frame.handle, wm::SW_SHOWNOACTIVATE) };
		Ok(window)
	}

	//------------------------------------------------------------------------------
	/** UI で言語、開始時の宛先と進捗を反映します。表示失敗時は呼び出し側が画面を閉じます */
	//------------------------------------------------------------------------------
	fn update(
		&self,
		language: Language,
		destination: &Path,
		snapshot: &transfer::Snapshot,
	) -> io::Result<()> {
		let labels = language.labels();
		// 主画面で言語を切り替えたら画面の位置を保ったまま固定ラベルも切り替える
		if self.language.get() != language {
			let title = format!(
				"{} — {}",
				if self.parts {
					labels.parts_title
				} else {
					labels.copy_title
				},
				crate::TITLE
			);
			let path = format!(
				"{}   {}",
				if self.parts {
					labels.folder
				} else {
					labels.copy_destination
				},
				destination.display()
			);
			// SAFETY: 同一スレッドの所有画面に終端付きの文字列を同期更新中だけ渡す
			unsafe {
				check(wm::SetWindowTextW(self.frame.handle, wide(&title).as_ptr()))?;
				check(wm::SetWindowTextW(self.target, wide(&path).as_ptr()))?;
				check(wm::SetWindowTextW(
					self.cancel,
					wide(labels.key_cancel).as_ptr(),
				))?;
			}
			self.language.set(language);
		}
		let percent = snapshot.percent();
		let preparation = snapshot.preparation(labels);
		// 列挙中や停止要求中は不確かな完了見込みを示さず、処理段階を示す
		let details = match percent {
			_ if snapshot.stopping && self.parts => labels.sync_stopping.to_owned(),
			_ if snapshot.stopping => labels.copy_stopping.to_owned(),
			_ if snapshot.retrying > 0 => format!("{}  ({})", labels.copy_retry, snapshot.retrying),
			_ if !self.parts && preparation.is_some() => preparation.unwrap_or_default(),
			Some(value) => format!(
				"{value}%      {} / {}      {:.1} MiB/s",
				amount(snapshot.bytes),
				amount(snapshot.totals.map_or(0, |total| total.bytes)),
				snapshot.speed
			),
			None if self.parts => labels.parts_busy.to_owned(),
			None => labels.copy_preparing.to_owned(),
		};
		let files = snapshot.totals.map_or_else(String::new, |total| {
			format!(
				"{}   {} / {}",
				labels.search_files, snapshot.done, total.files
			)
		});
		// SAFETY: 子はこの画面が所有し、終端付きの文字列は同期呼び出し中だけ貸す
		unsafe {
			check(wm::SetWindowTextW(self.details, wide(&details).as_ptr()))?;
			check(wm::SetWindowTextW(self.files, wide(&files).as_ptr()))?;
			wm::SendMessageW(self.bar, cc::PBM_SETPOS, percent.unwrap_or(0), 0);
			// 停止後は完了通知を待ち、重ねて中止を指示する必要がないことを示す
			if snapshot.stopping {
				kb::EnableWindow(self.cancel, 0);
			}
		}
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** コピーと同期セットの進捗用に bytes を二進単位付きで返します。1 KiB 未満は整数で示します */
//------------------------------------------------------------------------------
pub(super) fn amount(bytes: u64) -> String {
	// バイト単位では小数を付けずに正確な数を表示する
	if bytes < 1024 {
		return format!("{bytes} B");
	}
	let mut value = bytes as f64 / 1024.0;
	// 単位を一段ずつ上げ、整数部が四桁未満になった時点で返す
	for unit in ["KiB", "MiB", "GiB", "TiB", "PiB"] {
		// 単位変更で失われる小数部は小数点以下二桁まで表示する
		if value < 1024.0 {
			return format!("{value:.2} {unit}");
		}
		value /= 1024.0;
	}
	format!("{value:.2} EiB")
}

//------------------------------------------------------------------------------
/** UI で完了時の message と対象別の failures を読み取り専用で表示します。閉じても再実行しません */
//------------------------------------------------------------------------------
pub(super) fn failure(ui: &Screen, message: &str, failures: &str) -> io::Result<()> {
	let labels = ui.layout.language.labels();
	super::workset_dialog::with_modal(ui, labels.copy_failed, (600, 330), |m| {
		let text = if failures.is_empty() {
			message.to_owned()
		} else {
			format!(
				"{}\r\n\r\n{failures}",
				message.lines().next().unwrap_or_default()
			)
		};
		let details = m.place(
			w!("EDIT"),
			&text,
			wm::WS_TABSTOP | wm::WS_VSCROLL | (wm::ES_MULTILINE | wm::ES_READONLY) as u32,
			1065,
			(12, 12, 576, 262),
		)?;
		let close = m.place(
			w!("BUTTON"),
			labels.key_ok,
			wm::WS_TABSTOP | wm::BS_DEFPUSHBUTTON as u32,
			2,
			(432, 286, 156, 30),
		)?;
		m.show(close);
		m.next_action(close, Some(details), &[])?;
		Ok(())
	})
}

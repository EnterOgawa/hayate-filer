//------------------------------------------------------------------------------
/*!
 * - ファイル: archive_progress.rs
 * - 概要: 圧縮・解凍・完全削除の状況と、総量を必要としない進捗バーを表示します
 * - バージョン: 01.01.00
 * - 作成日: 2026/12/21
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

use std::{
	io,
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
	time::Instant,
};

use windows_sys::Win32::System::SystemServices::{SS_CENTERIMAGE, SS_ENDELLIPSIS, SS_NOPREFIX};
use windows_sys::Win32::UI::{Controls as cc, WindowsAndMessaging as wm};
use windows_sys::core::w;

use super::super::{Language, Screen, frame, view::place, wide};
use super::{COMPRESS, EXTRACT, Task};

// 進捗バーと対象の表示欄
const BAR: usize = 1200;
const DETAILS: usize = 1201;

/// 総数の事前走査を必要としない操作です
enum Operation {
	/// 書庫の圧縮です
	Compress,
	/// 書庫の解凍です
	Extract,
	/// 完全削除の成功件数と表示間隔を測る起点です
	Delete(Arc<AtomicUsize>, Instant),
}

/// 操作の進捗を示し、完了回収時に画面と子のタイマーをまとめて破棄します
pub(super) struct Display {
	/// 操作開始時に確定した種類です
	operation: Operation,
	/// 単一対象の表示名です。複数のときは選択件数を表示します
	name: Option<String>,
	/// 書庫操作の対象数または画面に反映した削除件数です
	count: usize,
	/// 表示を試みた言語です。初回表示前だけ None です
	language: Option<Language>,
	/// UI スレッドが所有し、表示失敗時や利用者が閉じた後は再生成しません
	window: Option<frame::Frame>,
}

impl Display {
	//------------------------------------------------------------------------------
	/** 完全削除の成功件数 completed を共有し、短い操作での画面の点滅を防ぎます */
	//------------------------------------------------------------------------------
	pub(super) fn deletion(completed: Arc<AtomicUsize>) -> Self {
		Self {
			operation: Operation::Delete(completed, Instant::now()),
			name: None,
			count: 0,
			language: None,
			window: None,
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで確認の前後に show に従い表示を切り替えます。閉じた画面は復元しません */
	//------------------------------------------------------------------------------
	pub(super) fn visible(&self, show: bool) {
		if let Some(window) = &self.window {
			// SAFETY: 同じスレッドが保持する進捗画面の表示だけを変更する
			unsafe {
				wm::ShowWindow(
					window.handle,
					if show {
						wm::SW_SHOWNOACTIVATE
					} else {
						wm::SW_HIDE
					},
				);
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 依頼 task が圧縮または解凍の場合だけ、入力したパスワードを含まない表示情報を返します */
	//------------------------------------------------------------------------------
	pub(super) fn prepare(task: &Task) -> Option<Self> {
		// 書庫内の選択コピーを含め、圧縮・解凍以外の依頼には画面を用意しない
		let Task::Start(job, _, _) = task else {
			return None;
		};
		// 形式別の圧縮は同じ案内にまとめ、その他の操作を除外する
		let operation = match job.id {
			EXTRACT => Operation::Extract,
			COMPRESS.. => Operation::Compress,
			_ => return None,
		};
		// 複数書庫の途中でも先頭の書庫だけを処理中と誤認させない
		let name = match job.paths.as_slice() {
			[path] => path
				.file_name()
				.map(|name| name.to_string_lossy().into_owned()),
			_ => None,
		};
		Some(Self {
			operation,
			name,
			count: job.paths.len(),
			language: None,
			window: None,
		})
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで初回と件数または ui の言語変更時に画面を更新し、表示失敗時も状態欄用の案内を返します */
	//------------------------------------------------------------------------------
	pub(super) fn refresh(&mut self, ui: &Screen) -> Option<String> {
		let language = ui.layout.language;
		let labels = language.labels();
		let changed = self.language != Some(language);
		// 画面の更新頻度を抑え、削除側では件数以外のデータを同期しない
		if let Operation::Delete(completed, at) = &mut self.operation {
			if at.elapsed().as_millis() < 300 {
				return None;
			}
			*at = Instant::now();
			let count = completed.load(Ordering::Relaxed);
			if !changed && self.count == count {
				return None;
			}
			self.count = count;
		} else if !changed {
			return None;
		}
		let action = match self.operation {
			Operation::Extract => labels.archive_extracting,
			Operation::Compress => labels.archive_compressing,
			Operation::Delete(..) => labels.deleting,
		};
		let title = format!("{action} — {}", crate::TITLE);
		// 名前は翻訳せず、件数の場合だけ言語に合わせて単位を付ける
		let text = match &self.name {
			Some(name) => format!("{action}   {name}"),
			None => {
				let items = (if matches!(self.operation, Operation::Delete(..)) {
					labels.delete_completed
				} else {
					labels.archive_items
				})
				.replace("{count}", &self.count.to_string());
				format!("{action}   {items}")
			}
		};
		// 表示できない場合は画面だけを破棄し、状態欄と処理結果の回収を維持する
		if self.language.replace(language).is_none() {
			self.window = open(ui, &title, &text).ok();
		// 件数や言語の変更時は開いたままの画面だけを更新する
		} else if let Some(window) = &self.window
			&& update(window, &title, &text).is_err()
		{
			self.window = None;
		}
		Some(text)
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで進捗画面宛ての msg だけを処理して真を返します。閉じても処理は続けます */
	//------------------------------------------------------------------------------
	pub(super) fn input(&mut self, msg: &wm::MSG) -> bool {
		// 開いていないときは他の画面の入力に関与しない
		let Some(window) = &self.window else {
			return false;
		};
		let handle = window.handle;
		// SAFETY: 同じ UI スレッドの画面とメッセージ宛先の親子関係だけを照会する
		if msg.hwnd != handle && unsafe { wm::IsChild(handle, msg.hwnd) } == 0 {
			return false;
		}
		// 共通フレームの閉じる通知では進捗画面だけを破棄する
		if msg.message == frame::COMMAND && msg.wParam == wm::IDCANCEL as usize {
			self.window = None;
			return true;
		}
		// SAFETY: 同じ UI スレッドで取得したこの画面の未処理メッセージを元の宛先へ配送する
		unsafe {
			wm::TranslateMessage(msg);
			wm::DispatchMessageW(msg);
		}
		true
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで ui の入力先を保ち、title と text を表示します。失敗時は生成済みの資源を返します */
//------------------------------------------------------------------------------
fn open(ui: &Screen, title: &str, text: &str) -> io::Result<frame::Frame> {
	let unit = ui.frame.px.max(12);
	let width = 34 * unit;
	let window = frame::popup(
		&ui.frame,
		"HayateFiler.ArchiveProgress",
		title,
		width + 2 * unit,
		6 * unit,
	)?;
	let details = frame::child(
		&window,
		w!("STATIC"),
		text,
		SS_CENTERIMAGE | SS_NOPREFIX | SS_ENDELLIPSIS,
		DETAILS,
	)?;
	let bar = frame::child(&window, cc::PROGRESS_CLASSW, "", cc::PBS_MARQUEE, BAR)?;
	place(details, unit, unit / 2, width, 2 * unit)?;
	place(bar, unit, 3 * unit, width, unit * 3 / 2)?;
	// SAFETY: 新規作成した標準部品のタイマーを開始し、フォーカスを奪わずに表示する
	unsafe {
		wm::SendMessageW(bar, cc::PBM_SETMARQUEE, 1, 50);
		wm::ShowWindow(window.handle, wm::SW_SHOWNOACTIVATE);
	}
	Ok(window)
}

//------------------------------------------------------------------------------
/** UI スレッドで window の表題 title と対象 text を更新します。失敗時は呼び出し元で画面を破棄します */
//------------------------------------------------------------------------------
fn update(window: &frame::Frame, title: &str, text: &str) -> io::Result<()> {
	// SAFETY: 所有画面とその子に終端付き文字列を同期呼び出し中だけ貸す
	unsafe {
		let details = wm::GetDlgItem(window.handle, DETAILS as i32);
		frame::check(wm::SetWindowTextW(window.handle, wide(title).as_ptr()))?;
		frame::check(wm::SetWindowTextW(details, wide(text).as_ptr()))
	}
}

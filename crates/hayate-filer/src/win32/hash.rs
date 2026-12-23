//------------------------------------------------------------------------------
/*!
 * - ファイル: hash.rs
 * - 概要: 選択ファイルの SHA-256 を非同期に求め、コピー可能な専用画面に表示します。
 * - バージョン: 01.02.01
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
 */
//------------------------------------------------------------------------------

mod sha256;

use super::{Screen, frame, keys, status, view::place, wide};
use crate::language::Labels;
pub(super) use sha256::Sha256;
use std::{
	fs::File,
	io,
	os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
	path::PathBuf,
	sync::{
		Arc,
		atomic::{AtomicBool, AtomicUsize, Ordering},
		mpsc::{self, Receiver, TryRecvError},
	},
};
use windows_sys::{
	Win32::{
		Foundation::HWND,
		Storage::FileSystem::{FILE_FLAG_SEQUENTIAL_SCAN, FILE_SHARE_DELETE, FILE_SHARE_READ},
		UI::{Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
	},
	core::w,
};

/// 全結果をクリップボードへ送るボタンです。
const COPY: usize = 1602;

/// 計算の結果を表示用の UTF-16 でワーカーから UI へ渡します。
#[derive(Default)]
struct Report {
	/// 成功値を計算順に改行で区切った、NUL 終端の文字列です。
	values: Vec<u16>,
	/// 失敗の原因と対象名を改行で区切った、NUL 終端の文字列です。
	failures: Vec<u16>,
}

/// 一回の計算中だけワーカーと画面が共有する通知です。
#[derive(Default)]
struct Progress {
	/// 画面を閉じたときに読み取りを中止します。
	stop: AtomicBool,
	/// 読み取りエラーを含めて処理が終わったファイル数です。
	done: AtomicUsize,
}

/// 一回の選択に対応する読み取り専用の画面です。UI スレッドでのみ扱います。
pub(super) struct Dialog {
	/// 結果欄、ボタン、フォントを所有し、主画面より先に破棄します。
	frame: frame::Frame,
	/// ハッシュ値の選択・コピーが可能な複数行欄です。
	text: HWND,
	/// 失敗した対象の診断だけを表示する複数行欄です。
	failures: HWND,
	/// 結果と個別の診断を配置する領域の幅と高さです。
	result_size: (i32, i32),
	/// 成功値を表示した場合だけ操作できるボタンです。
	copy: HWND,
	/// 表示開始時の翻訳です。
	labels: &'static Labels,
	/// この画面の要求にだけ応答する受信端です。
	result: Option<Receiver<io::Result<Report>>>,
	/// 画面を閉じるとワーカーだけが保持します。
	progress: Arc<Progress>,
	/// 前回表示した処理件数です。
	displayed: usize,
	/// 開始時に確定した対象数です。
	total: usize,
}

impl Drop for Dialog {
	//------------------------------------------------------------------------------
	/** 個別終了、再計算、全体終了のいずれでも処理の中止を求め、完了を待ちません。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		self.progress.stop.store(true, Ordering::Relaxed);
	}
}

//------------------------------------------------------------------------------
/**
 * ワーカーで paths の各原本を読み、選択順の値と対象別の失敗を別々に返します。
 *
 * # Arguments
 *
 * - `paths`: 操作開始時に確定したパス。所有権を受け取ります。
 * - `progress`: 画面と共有する中止要求と完了件数です。
 * - `failed`: 個別の読み取り失敗に付ける文言です。
 *
 * # Returns
 *
 * 成功値と診断をそれぞれ CRLF で区切った NUL 終端の UTF-16 文字列を返します。
 *
 * # Errors
 *
 * SHA-256 の初期化失敗または中止時は `Err` を返し、途中の結果を破棄します。原本は変更しません。
 */
//------------------------------------------------------------------------------
fn calculate(paths: Vec<PathBuf>, progress: &Progress, failed: &str) -> io::Result<Report> {
	let mut sha = Sha256::new()?;
	let mut report = Report::default();
	// 確定済みの各パスを一件ずつ開き、前の対象を閉じてから次へ進む。
	for path in paths {
		// 閉じた画面のために新しいファイルを開かない。
		if progress.stop.load(Ordering::Relaxed) {
			return Err(io::ErrorKind::Interrupted.into());
		}
		let digest = File::options()
			.read(true)
			.share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
			.custom_flags(FILE_FLAG_SEQUENTIAL_SCAN)
			.open(&path)
			.and_then(|file| sha.digest(file, &progress.stop));
		// 計算中の中止は、個別の読取エラーとして報告しない。
		if progress.stop.load(Ordering::Relaxed) {
			return Err(io::ErrorKind::Interrupted.into());
		}
		// 成功した項目だけを 64 桁の小文字で記録し、失敗を他の結果と区別する。
		match digest {
			Ok(bytes) => {
				// 結果同士の間にだけ改行を挿入する。
				if !report.values.is_empty() {
					report.values.extend("\r\n".encode_utf16());
				}
				// ハッシュの先頭のゼロも含め、バイトごとに上位・下位の順に二桁出力する。
				for byte in bytes {
					let digits = b"0123456789abcdef";
					report
						.values
						.push(u16::from(digits[usize::from(byte >> 4)]));
					report
						.values
						.push(u16::from(digits[usize::from(byte & 15)]));
				}
			}
			Err(error) => {
				// 診断にも末尾改行を付けず、失敗が複数あれば改行で区切る。
				if !report.failures.is_empty() {
					report.failures.extend("\r\n".encode_utf16());
				}
				let name = path.file_name().unwrap_or(path.as_os_str());
				report.failures.extend(name.encode_wide());
				report
					.failures
					.extend(format!("  {failed} ({error})").encode_utf16());
			}
		}
		progress.done.fetch_add(1, Ordering::Relaxed);
	}
	report.values.push(0);
	report.failures.push(0);
	Ok(report)
}

//------------------------------------------------------------------------------
/**
 * 主画面 ui から確定済みの paths に対する計算を開始します。空の選択では何も変更しません。
 * 画面作成・ワーカー起動に失敗した場合は旧画面を保持し、主画面への通知結果を返します。
 */
//------------------------------------------------------------------------------
pub(super) fn open(ui: &mut Screen, paths: Vec<PathBuf>) -> io::Result<()> {
	// 対象がない要求では現在の結果を失わせない。
	if paths.is_empty() {
		return Ok(());
	}
	// 旧画面を閉じるのは新しい結果の受信先が確保できてからにする。
	let dialog = match Dialog::new(ui, paths) {
		Ok(dialog) => dialog,
		Err(error) => {
			let failed = ui.layout.language.labels().hash_failed;
			return status::notice(ui, &format!("{failed} ({error})"));
		}
	};
	// SAFETY: UI スレッドで正常に作成した親と所属する結果欄を表示します。
	unsafe {
		wm::ShowWindow(dialog.frame.handle, wm::SW_SHOW);
		wm::SetForegroundWindow(dialog.frame.handle);
		kb::SetFocus(dialog.text);
	}
	ui.hash = Some(dialog);
	Ok(())
}

impl Dialog {
	//------------------------------------------------------------------------------
	/** UI スレッドで ui 所有の非表示画面を作り、確定済み paths をワーカーに渡します。失敗時は作成済みの資源を解放します。 */
	//------------------------------------------------------------------------------
	fn new(ui: &Screen, paths: Vec<PathBuf>) -> io::Result<Self> {
		let labels = ui.layout.language.labels();
		let title = format!("{} — {}", labels.hash_title, crate::TITLE);
		let u = ui.frame.px.max(12);
		let total = paths.len();
		// SAFETY: 画面の表示範囲を値として取得し、狭い場合は結果欄のスクロールを使います。
		let (width, height) = unsafe {
			(
				(72 * u).min((wm::GetSystemMetrics(wm::SM_CXSCREEN) - 48).max(420)),
				((total.min(10) as i32 * 2 + 7) * u)
					.min((wm::GetSystemMetrics(wm::SM_CYSCREEN) - 100).max(180)),
			)
		};
		let frame = frame::popup(&ui.frame, "HayateFiler.Hash", &title, width, height)?;
		let result_style = wm::WS_BORDER
			| wm::WS_TABSTOP
			| wm::WS_HSCROLL
			| wm::WS_VSCROLL
			| (wm::ES_MULTILINE | wm::ES_READONLY | wm::ES_AUTOHSCROLL) as u32;
		let text = frame::child(
			&frame,
			w!("EDIT"),
			&format!("{}  0/{total}", labels.hash_busy),
			result_style,
			1601,
		)?;
		let failures = frame::child(&frame, w!("EDIT"), "", result_style, 1603)?;
		let copy = frame::child(
			&frame,
			w!("BUTTON"),
			labels.hash_copy,
			wm::WS_TABSTOP | wm::WS_DISABLED,
			COPY,
		)?;
		let close = frame::child(&frame, w!("BUTTON"), labels.search_close, wm::WS_TABSTOP, 2)?;
		let button = (10 * u).min((width - 3 * u) / 2);
		let result_size = (width - 2 * u, height - 5 * u);
		place(text, u, u, result_size.0, result_size.1)?;
		place(
			copy,
			width - 2 * u - 2 * button,
			height - 3 * u,
			button,
			2 * u,
		)?;
		place(close, width - u - button, height - 3 * u, button, 2 * u)?;
		// SAFETY: UI 所有の複数行欄に大きな選択結果も収まるよう上限を解除し、失敗欄は表示前に隠します。
		unsafe {
			wm::SendMessageW(text, cc::EM_SETLIMITTEXT, 0, 0);
			wm::SendMessageW(failures, cc::EM_SETLIMITTEXT, 0, 0);
			wm::ShowWindow(failures, wm::SW_HIDE);
		}
		let progress = Arc::new(Progress::default());
		let worker = progress.clone();
		let (tx, rx) = mpsc::sync_channel(1);
		std::thread::Builder::new()
			.name("hayate-sha256".into())
			.spawn(move || {
				let result = calculate(paths, &worker, labels.hash_failed);
				// 画面が閉じられている場合は送信失敗時にワーカーで結果を解放する。
				let _ = tx.send(result);
			})?;
		Ok(Self {
			frame,
			text,
			failures,
			result_size,
			copy,
			labels,
			result: Some(rx),
			progress,
			displayed: 0,
			total,
		})
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで完了した `report` の値と診断を表示し、表示できた値があるときだけコピーを有効にします。 */
	//------------------------------------------------------------------------------
	fn show_report(&self, report: Report) {
		// SAFETY: 所有する結果欄への同期設定が済むまで終端付き文字列を保持します。
		let shown = unsafe { wm::SetWindowTextW(self.text, report.values.as_ptr()) } != 0;
		let has_values = shown && report.values.len() > 1;
		// 結果欄の更新に失敗した場合は診断欄で表示できなかったことを知らせる。
		let failures = if shown {
			report.failures
		} else {
			wide(self.labels.hash_failed)
		};
		// SAFETY: UI スレッドで所有するボタンを、完了状態に合わせて更新します。
		unsafe { kb::EnableWindow(self.copy, i32::from(has_values)) };
		// 全件成功なら従来どおり結果欄に表示領域全体を使う。
		if failures.len() <= 1 {
			return;
		}
		let u = self.frame.px.max(12);
		let (width, height) = self.result_size;
		// 失敗だけなら全域を使い、成功値もあれば下半分に失敗を並べる。
		let offset = if has_values { (height + u) / 2 } else { 0 };
		// 配置できない場合は表示済みの結果と選択を維持する。
		if place(self.failures, u, u + offset, width, height - offset).is_err()
			|| (has_values && place(self.text, u, u, width, offset - u).is_err())
		{
			return;
		}
		// SAFETY: 終端付きの診断を同期設定した後に子を表示し、値が空なら診断欄を選択可能にします。
		unsafe {
			wm::SetWindowTextW(self.failures, failures.as_ptr());
			wm::ShowWindow(self.failures, wm::SW_SHOW);
			// 失敗のみの場合は空の結果欄を隠し、診断欄へフォーカスを移す。
			if !has_values {
				let focused = kb::GetFocus() == self.text;
				wm::ShowWindow(self.text, wm::SW_HIDE);
				// 操作中の結果欄を切り替えたら失敗一覧にフォーカスを移す
				if focused {
					kb::SetFocus(self.failures);
				}
			}
		}
	}
}

//------------------------------------------------------------------------------
/** UI タイマーで slot の計算状況を回収します。完了後は一度だけ結果または失敗を掲示します。 */
//------------------------------------------------------------------------------
pub(super) fn poll(slot: &mut Option<Dialog>) {
	// 終了済みの画面に遅延した結果を配送しない。
	let Some(dialog) = slot else { return };
	// 完了後は表示内容を再設定せず、利用者の選択を維持する。
	let Some(rx) = &dialog.result else { return };
	let failed = dialog.labels.hash_failed;
	// 読み取り中は完了件数だけを表示し、ワーカーの終了は待たない。
	let report = match rx.try_recv() {
		Ok(Ok(report)) => report,
		Ok(Err(error)) => Report {
			values: vec![0],
			failures: wide(&format!("{failed} ({error})")),
		},
		Err(TryRecvError::Disconnected) => Report {
			values: vec![0],
			failures: wide(failed),
		},
		Err(TryRecvError::Empty) => {
			let done = dialog.progress.done.load(Ordering::Relaxed);
			// 件数が変わらない間は再描画を発生させない。
			if done != dialog.displayed {
				dialog.displayed = done;
				let busy = format!("{}  {done}/{}", dialog.labels.hash_busy, dialog.total);
				// SAFETY: 結果欄が存続する間に終端付きの進捗表示を同期設定します。
				unsafe { wm::SetWindowTextW(dialog.text, wide(&busy).as_ptr()) };
			}
			return;
		}
	};
	dialog.result = None;
	dialog.show_report(report);
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで slot に属する msg のみを配送し、処理したら真を返します。
 * 閉じる操作は計算も中止し、主画面や他の専用画面には影響しません。
 */
//------------------------------------------------------------------------------
pub(super) fn input(slot: &mut Option<Dialog>, msg: &wm::MSG) -> bool {
	// 閉じた画面の入力を引き取らない。
	let Some(dialog) = slot else { return false };
	let hwnd = dialog.frame.handle;
	// SAFETY: 同じ UI スレッドで所有する画面の親子関係だけを照会します。
	if msg.hwnd != hwnd && unsafe { wm::IsChild(hwnd, msg.hwnd) } == 0 {
		return false;
	}
	let down = msg.message == wm::WM_KEYDOWN;
	let key = msg.wParam as u16;
	// タイトルバー、閉じるボタン、Esc キーを同じ終了経路に集める。
	if (msg.message == frame::COMMAND && msg.wParam == 2) || (down && key == kb::VK_ESCAPE) {
		*slot = None;
		return true;
	}
	let copy = msg.message == frame::COMMAND && msg.wParam == COPY;
	// 編集禁止でも Ctrl+A で範囲を選べるようにし、コピーは標準の複数行欄に任せる。
	if copy || (down && msg.hwnd == dialog.text && key == 0x41 && keys::pressed(msg.wParam).ctrl) {
		// SAFETY: 有効な結果欄の表示文字列にだけ同期操作を行います。
		unsafe {
			wm::SendMessageW(dialog.text, cc::EM_SETSEL, 0, -1);
			// 選択操作だけでクリップボードを書き換えない。
			if copy && kb::IsWindowEnabled(dialog.copy) != 0 {
				wm::SendMessageW(dialog.text, wm::WM_COPY, 0, 0);
			}
		}
	} else {
		// SAFETY: 所有画面に属する入力だけを、標準の移動・コピー・表示処理へ一度渡します。
		unsafe {
			// ボタンへの移動と実行をキーボードからも可能にする。
			if !(down
				&& matches!(key, kb::VK_TAB | kb::VK_RETURN)
				&& wm::IsDialogMessageW(hwnd, msg) != 0)
			{
				wm::TranslateMessage(msg);
				wm::DispatchMessageW(msg);
			}
		}
	}
	true
}

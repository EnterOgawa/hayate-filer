//------------------------------------------------------------------------------
/*!
 * - ファイル: controls.rs
 * - 概要: 比較画面のコントロールを作成し、左右の表示と入力欄を配置します。
 * - バージョン: 01.01.01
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

use super::super::view::place;
use super::{
	Labels, Screen, frame,
	report::{ENCODINGS, Kind},
	table, wide,
};
use std::{io, path::PathBuf};
use windows_sys::{
	Win32::{
		Foundation::{HWND, RECT},
		System::SystemServices::{SS_CENTERIMAGE, SS_NOPREFIX, SS_PATHELLIPSIS},
		UI::{Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
	},
	core::w,
};

pub(super) const RUN: usize = 1404;
pub(super) const PREV: usize = 1405;
pub(super) const NEXT: usize = 1406;
pub(super) const ONLY: usize = 1407;
pub(super) const BACK: usize = 1408;

/// UI スレッドの比較画面。フォントと子の寿命は Frame が管理します。
pub(super) struct Controls {
	/// 全コントロールの所有者です。
	pub frame: frame::Frame,
	/// 同期する左右の内容を表示する仮想一覧です。
	pub list: HWND,
	/// フォルダー比較の階層を表示する親所有のツリーです。
	pub tree: HWND,
	/// 結果表示とエラーの通知欄です。
	pub status: HWND,
	/// 上部の比較方法です。
	pub mode: HWND,
	/// 左右の文字コード選択です。
	pub enc: [HWND; 2],
	/// 再比較、前、次、差分のみ、戻る、閉じるの順です。
	pub buttons: [HWND; 6],
	/// 比較開始時に確定した左右の対象パスです。
	paths: [HWND; 2],
	/// 選択した行を横スクロールできる読み取り専用欄です。
	pub detail: [HWND; 2],
	/// 比較方法の見出しです。
	label: HWND,
	/// 画面を開いた時点の表示言語です。
	pub t: &'static Labels,
}

//------------------------------------------------------------------------------
/** UI スレッドで親所有の子へ表示文字列を複製します。 */
//------------------------------------------------------------------------------
pub(super) fn set(h: HWND, text: &str) {
	// SAFETY: 有効な子へ同期送信し、終端付きの文字列を呼出し中保持する。
	unsafe {
		wm::SetWindowTextW(h, wide(text).as_ptr());
	}
}

//------------------------------------------------------------------------------
/** 親所有の選択専用コンボを作成します。登録失敗時は画面作成を中止します。 */
//------------------------------------------------------------------------------
fn combo(frame: &frame::Frame, id: usize, names: &[&str]) -> io::Result<HWND> {
	let h = frame::child(
		frame,
		w!("COMBOBOX"),
		"",
		wm::WS_TABSTOP | wm::WS_VSCROLL | wm::CBS_DROPDOWNLIST as u32,
		id,
	)?;
	// SAFETY: 同期送信でのみ文字列を貸し、項目データにはポインターを使わない。
	unsafe {
		// メニューの選択番号が比較設定に対応するよう候補順に登録する。
		for name in names {
			frame::check(i32::from(
				wm::SendMessageW(h, wm::CB_ADDSTRING, 0, wide(name).as_ptr() as isize) >= 0,
			))?;
		}
		wm::SendMessageW(h, wm::CB_SETCURSEL, 0, 0);
	}
	Ok(h)
}

//------------------------------------------------------------------------------
/** 選択中の番号を取得し、未選択なら自動判定を返します。 */
//------------------------------------------------------------------------------
pub(super) fn choice(h: HWND) -> usize {
	// SAFETY: 自画面のコンボから整数だけを取得する。
	unsafe { wm::SendMessageW(h, wm::CB_GETCURSEL, 0, 0).max(0) as usize }
}

impl Controls {
	//------------------------------------------------------------------------------
	/** 処理中は多重実行を防ぎ、閉じる操作とフォルダへの復帰は維持します。 */
	//------------------------------------------------------------------------------
	pub fn busy(&self, running: bool) {
		// SAFETY: 同じ画面が保持する子の操作可否だけを変更する。
		unsafe {
			// 実行中の条件を固定しつつ、閉じる操作と元の結果への復帰は許す。
			for control in [self.buttons[0], self.mode, self.enc[0], self.enc[1]] {
				kb::EnableWindow(control, i32::from(!running));
			}
		}
	}
	//------------------------------------------------------------------------------
	/** 主画面を操作可能なまま比較画面を作ります。失敗時は作成途中の資源を親とともに破棄します。 */
	//------------------------------------------------------------------------------
	pub fn new(ui: &Screen) -> io::Result<Self> {
		let t = ui.layout.language.labels();
		let title = format!("{} — {}", t.compare_title, crate::TITLE);
		let u = ui.frame.px.max(12);
		// SAFETY: 画面寸法を数値で取得し、初期サイズを表示範囲に制限する。
		let (width, height) = unsafe {
			(
				(96 * u).min((wm::GetSystemMetrics(wm::SM_CXSCREEN) - 48).max(500)),
				(50 * u).min((wm::GetSystemMetrics(wm::SM_CYSCREEN) - 100).max(340)),
			)
		};
		let frame = frame::popup(&ui.frame, "HayateFiler.Compare", &title, width, height)?;
		let hwnd = frame.handle;
		// SAFETY: 非表示の親だけにサイズ変更可能な枠を設定する。アイコンは主画面が所有する。
		unsafe {
			let style = wm::GetWindowLongW(hwnd, wm::GWL_STYLE) as u32;
			wm::SetWindowLongW(
				hwnd,
				wm::GWL_STYLE,
				(style | wm::WS_THICKFRAME | wm::WS_MAXIMIZEBOX | wm::WS_CLIPCHILDREN) as i32,
			);
			frame::check(wm::SetWindowPos(
				hwnd,
				std::ptr::null_mut(),
				0,
				0,
				0,
				0,
				wm::SWP_NOMOVE
					| wm::SWP_NOSIZE
					| wm::SWP_NOZORDER
					| wm::SWP_NOACTIVATE
					| wm::SWP_FRAMECHANGED,
			))?;
			// 主画面の共有アイコンが使える場合だけ同じ図柄を表示する。
			if let Some(icons) = &ui.icons {
				wm::SendMessageW(
					hwnd,
					wm::WM_SETICON,
					wm::ICON_SMALL as usize,
					icons.title() as isize,
				);
			}
		}
		let label = |id, text: &str| {
			frame::child(
				&frame,
				w!("STATIC"),
				text,
				SS_CENTERIMAGE | SS_NOPREFIX | SS_PATHELLIPSIS,
				id,
			)
		};
		let button = |id, text: &str| {
			frame::child(
				&frame,
				w!("BUTTON"),
				text,
				wm::WS_TABSTOP
					// 差分絞り込みだけは押すたびに有効・無効を切り替える。
					| if id == ONLY {
						wm::BS_AUTOCHECKBOX as u32
					} else {
						0
					},
				id,
			)
		};
		let edit = |id| {
			frame::child(
				&frame,
				w!("EDIT"),
				"",
				wm::WS_TABSTOP
					| wm::WS_BORDER
					| wm::WS_HSCROLL
					| wm::ES_MULTILINE as u32
					| wm::ES_AUTOHSCROLL as u32
					| wm::ES_NOHIDESEL as u32
					| wm::ES_READONLY as u32,
				id,
			)
		};
		let mut names = ENCODINGS;
		names[0] = t.compare_auto;
		let mode = combo(
			&frame,
			1401,
			&[t.compare_auto, t.compare_text, t.compare_binary],
		)?;
		let enc = [combo(&frame, 1402, &names)?, combo(&frame, 1403, &names)?];
		let buttons = [
			button(RUN, t.compare_run)?,
			button(PREV, t.compare_prev)?,
			button(NEXT, t.compare_next)?,
			button(ONLY, t.compare_only)?,
			button(BACK, t.compare_back)?,
			button(2, t.search_close)?,
		];
		let tree = frame::child(
			&frame,
			w!("SysTreeView32"),
			"",
			wm::WS_BORDER
				| wm::WS_TABSTOP
				| cc::TVS_HASBUTTONS
				| cc::TVS_HASLINES
				| cc::TVS_LINESATROOT
				| cc::TVS_SHOWSELALWAYS,
			super::tree::ID,
		)?;
		// 画像が取得できない環境でも名前で階層をたどれるようにする。
		if let Some(icons) = &ui.icons {
			icons.attach(tree, &[], &[])?;
		}
		let list = frame::child(
			&frame,
			w!("SysListView32"),
			"",
			wm::WS_BORDER
				| wm::WS_TABSTOP
				| cc::LVS_REPORT
				| cc::LVS_SINGLESEL
				| cc::LVS_OWNERDATA
				| cc::LVS_NOSORTHEADER
				| cc::LVS_SHOWSELALWAYS,
			table::LIST,
		)?;
		table::init(hwnd, list)?;
		let controls = Self {
			tree,
			list,
			mode,
			enc,
			buttons,
			status: label(1409, "")?,
			paths: [label(1412, "")?, label(1413, "")?],
			label: label(1414, t.compare_mode)?,
			detail: [edit(1410)?, edit(1411)?],
			frame,
			t,
		};
		controls.arrange(Kind::Text)?;
		Ok(controls)
	}

	//------------------------------------------------------------------------------
	/** 左右の幅をそろえ、狭いときは一覧に横スクロールを許します。配置失敗時は既存の内容を保持します。 */
	//------------------------------------------------------------------------------
	pub fn arrange(&self, kind: Kind) -> io::Result<()> {
		let mut r = RECT::default();
		// SAFETY: 所有する比較画面の内寸を有効な出力先へ取得する。
		frame::check(unsafe { wm::GetClientRect(self.frame.handle, &mut r) })?;
		let u = self.frame.px.max(12);
		let pad = u / 2;
		let w = r.right - 2 * pad;
		let half = (w - pad) / 2;
		let h = r.bottom;
		let compact = w < 71 * u;
		// 幅が狭い場合は操作部を二段にし、その下からパスを表示する。
		let y = if compact { 6 * u } else { 3 * u };
		place(self.label, pad, pad, 7 * u, 2 * u)?;
		place(self.mode, pad + 7 * u, pad, 10 * u, 12 * u)?;
		let mut x = pad + 18 * u;
		// 終了ボタンを除く五つの操作を左から順に配置する。
		for (i, btn) in self.buttons[..5].iter().enumerate() {
			// 狭い画面では三番目の操作から次の段に折り返す。
			if compact && i == 2 {
				x = pad
			}
			let width = [10, 10, 10, 11, 12][i] * u;
			place(
				*btn,
				x,
				// 折り返したボタンは一段目と重ならない高さに置く。
				if compact && i >= 2 { 3 * u } else { pad },
				width - pad,
				2 * u,
			)?;
			x += width;
		}
		// 左右のパス、文字コード、詳細欄を同じ列幅に揃える。
		for i in 0..2 {
			let x = pad + i as i32 * (half + pad);
			let combo = (13 * u).min(half / 2);
			place(self.paths[i], x, y, half - combo - pad, 2 * u)?;
			place(self.enc[i], x + half - combo, y, combo, 20 * u)?;
			place(self.detail[i], x, h - 7 * u, half, 4 * u)?;
		}
		let top = y + 2 * u + pad;
		let height = h - y - 10 * u;
		let folder = kind == Kind::Folder;
		// フォルダ比較のときだけ左端に階層ツリーの幅を確保する。
		let offset = if folder {
			let width = (w / 4).min(32 * u).max(0);
			place(self.tree, pad, top, width, height)?;
			width + pad
		} else {
			0
		};
		// SAFETY: UI スレッドで親所有のツリーを切り替え、フォーカスは移動しない。
		unsafe {
			// 表示種別の変更ではツリーにフォーカスを移さない。
			wm::ShowWindow(self.tree, if folder { wm::SW_SHOWNA } else { wm::SW_HIDE });
		}
		place(self.list, pad + offset, top, w - offset, height)?;
		place(self.status, pad, h - 2 * u - pad, w - 8 * u, 2 * u)?;
		place(
			self.buttons[5],
			r.right - 8 * u,
			h - 2 * u - pad,
			8 * u - pad,
			2 * u,
		)?;
		table::columns(self.list, kind, self.t, w - offset, u);
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 比較対象の左右を明示します。再比較時に古い内容は表示しません。 */
	//------------------------------------------------------------------------------
	pub fn paths(&self, paths: &[PathBuf; 2], child: bool) {
		// 左右の対象名を更新し、前の比較で残った両方の詳細を消す。
		for (i, p) in paths.iter().enumerate() {
			let side = [self.t.compare_left, self.t.compare_right][i];
			set(self.paths[i], &format!("{side}   {}", p.display()));
			set(self.detail[i], "");
		}
		// SAFETY: 所有する戻るボタンだけの操作可否を切り替える。
		unsafe {
			kb::EnableWindow(self.buttons[4], i32::from(child));
		}
	}
}

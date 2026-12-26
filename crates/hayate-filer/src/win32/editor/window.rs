//------------------------------------------------------------------------------
/*!
 * - ファイル: window.rs
 * - 概要: 独自テキスト編集画面、検索・置換欄と関数一覧を配置します
 * - バージョン: 01.13.00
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

use super::super::{tools, view::place};
use super::{
	Screen, frame, grid, menu,
	session::{Hit, ListKind, Phase, Reading, View},
	wide,
};
use crate::language::Labels;
use std::{cell::Cell, io, path::PathBuf, rc::Rc};
use windows_sys::{
	Win32::{
		Foundation::{HWND, RECT},
		Graphics::Gdi as gdi,
		System::SystemServices::{SS_CENTERIMAGE, SS_NOPREFIX, SS_NOTIFY, SS_PATHELLIPSIS},
		UI::{Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
	},
	core::w,
};

/// コントロールの先頭です。ID は比較画面や主画面と共有しません
pub(super) const BASE: usize = 1500;
/// 編集画面の文字コード指定です。先頭だけは実行時の表示言語に合わせます
pub(super) const ENCODINGS: [&str; 7] = [
	"",
	"UTF-8",
	"UTF-16 LE",
	"UTF-16 BE",
	"Shift_JIS",
	"EUC-JP",
	"Windows-1252",
];

//------------------------------------------------------------------------------
/** 有効な子の文字列を複製します */
//------------------------------------------------------------------------------
pub(super) fn text(h: HWND) -> String {
	// SAFETY: 同一スレッドの編集欄の文字数と終端一つ分を確保して同期的に取得する
	unsafe {
		let mut data = vec![0; wm::GetWindowTextLengthW(h).max(0) as usize + 1];
		let n = wm::GetWindowTextW(h, data.as_mut_ptr(), data.len() as i32);
		String::from_utf16_lossy(&data[..n.max(0) as usize])
	}
}

//------------------------------------------------------------------------------
/** UI スレッドの親または子へ同期的に表示文字列を設定します */
//------------------------------------------------------------------------------
pub(super) fn set(h: HWND, s: &str) {
	// SAFETY: 終端付き文字列は同期呼び出し中に複製される
	unsafe {
		wm::SetWindowTextW(h, wide(s).as_ptr());
	}
}

//------------------------------------------------------------------------------
/** UI 所有のコンボの選択番号です。未選択は既定値とします */
//------------------------------------------------------------------------------
pub(super) fn choice(h: HWND) -> usize {
	// SAFETY: 整数だけを受け取る
	unsafe { wm::SendMessageW(h, wm::CB_GETCURSEL, 0, 0).max(0) as usize }
}

//------------------------------------------------------------------------------
/** 入力対象を変更します。編集欄は入力し直せるよう全選択します */
//------------------------------------------------------------------------------
pub(super) fn focus(h: HWND, select: bool) {
	// SAFETY: 所有中の子だけを指定し、編集欄にのみ選択を送信する
	unsafe {
		kb::SetFocus(h);
		// 再入力を促すときだけ欄全体を選択し、通常の移動では選択を保つ
		if select {
			wm::SendMessageW(h, cc::EM_SETSEL, 0, -1);
		}
	}
}

//------------------------------------------------------------------------------
/** コントロールの値を同期照会します */
//------------------------------------------------------------------------------
pub(super) fn checked(h: HWND) -> bool {
	// SAFETY: チェックボックスの値を整数で取得する
	unsafe { wm::SendMessageW(h, wm::BM_GETCHECK, 0, 0) == 1 }
}

/// 主画面と別の編集ウィンドウです
pub(super) struct Window {
	/// ノートの画面だけが保持する左ペインです
	pub notes: Option<super::notes::Sidebar>,
	/// 検索条件を閉じた後も保持します
	pub find: frame::Frame,
	/// 行番号入力用の画面です
	pub jump: frame::Frame,
	/// 子とフォントの所有者です
	pub frame: frame::Frame,
	/// 本文の破棄後にフォントを解放します
	pub font: super::font::Font,
	/// 入力欄・ボタン・本文の順序を番号に対応させます
	controls: Vec<HWND>,
	/// 上部のパス欄を置き換えている処理を保持します
	loading: Cell<Option<Phase>>,
	/// 開いたファイル数です
	pub count: usize,
	/// 画面を開いた言語です
	pub t: &'static Labels,
	/// 再読込に失敗しても表題に残すファイル名です
	pub paths: Vec<PathBuf>,
}

impl Window {
	//------------------------------------------------------------------------------
	/** 画面を初期化し、子の作成に失敗した場合は全体を返却前に破棄します */
	//------------------------------------------------------------------------------
	pub fn new(ui: &Screen, paths: Vec<PathBuf>) -> io::Result<Self> {
		let t = ui.layout.language.labels();
		let u = ui.frame.px.max(12);
		let frame = frame::popup(
			&ui.frame,
			"HayateFiler.Editor",
			&format!("{} — {}", t.editor_title, crate::TITLE),
			100 * u,
			54 * u,
		)?;
		let hwnd = frame.handle;
		// SAFETY: UI スレッドで作成した未表示の親だけを変更し、アイコンを主画面から借りる
		unsafe {
			let style = wm::GetWindowLongW(hwnd, wm::GWL_STYLE) as u32;
			wm::SetWindowLongW(
				hwnd,
				wm::GWL_STYLE,
				(style | wm::WS_THICKFRAME | wm::WS_MAXIMIZEBOX | wm::WS_CLIPCHILDREN) as i32,
			);
			wm::SetWindowPos(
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
			);
			// 主画面で取得したアイコンがあれば編集画面にも同じ図柄を使う
			if let Some(icons) = &ui.icons {
				wm::SendMessageW(
					hwnd,
					wm::WM_SETICON,
					wm::ICON_SMALL as usize,
					icons.title() as isize,
				);
			}
		}
		let count = paths.len();
		menu::install(hwnd, t, count == 2)?;
		let mut controls = vec![std::ptr::null_mut(); 40];
		// 文書の数に合わせて本文とパスの表示欄を組で作る
		for i in 0..count {
			let h = frame::child(
				&frame,
				w!("STATIC"),
				"",
				wm::WS_CLIPCHILDREN
					| wm::WS_TABSTOP
					| wm::WS_BORDER
					| wm::WS_VSCROLL
					| wm::WS_HSCROLL
					| SS_NOTIFY,
				BASE + i,
			)?;
			grid::init(h)?;
			controls[i] = h;
			controls[21 + i] = frame::child(
				&frame,
				w!("STATIC"),
				"",
				SS_CENTERIMAGE | SS_NOPREFIX | SS_PATHELLIPSIS,
				BASE + 21 + i,
			)?;
		}
		controls[12] = frame::child(&frame, w!("STATIC"), "", SS_NOPREFIX, BASE + 12)?;
		controls[13] = frame::child(&frame, cc::PROGRESS_CLASSW, "", cc::PBS_SMOOTH, BASE + 13)?;
		controls[15] = frame::child(
			&frame,
			w!("STATIC"),
			"",
			SS_NOPREFIX | SS_CENTERIMAGE | SS_PATHELLIPSIS,
			BASE + 15,
		)?;
		controls[23] = frame::child(&frame, w!("BUTTON"), t.ed_cancel, wm::WS_TABSTOP, BASE + 23)?;
		// 下部の操作ボタンをメニューと同じファンクションキーの順に並べる
		for (i, id) in menu::KEYS.into_iter().enumerate() {
			// 空白表示と矩形選択では押下状態でモードの有効・無効を示す
			let style = if matches!(id, 14 | 28) {
				(wm::BS_PUSHLIKE | wm::BS_CHECKBOX) as u32
			} else {
				0
			};
			controls[id] = frame::child(
				&frame,
				w!("BUTTON"),
				&format!("F{}  {}", i + 1, menu::label(t, id)),
				style | wm::WS_TABSTOP,
				BASE + id,
			)?;
		}
		let find = frame::popup(
			&frame,
			"HayateFiler.Editor.Find",
			&format!("{} — {}", t.ed_search, crate::TITLE),
			43 * u,
			11 * u,
		)?;
		let jump = frame::popup(
			&frame,
			"HayateFiler.Editor.Jump",
			&format!("{} — {}", t.ed_line, crate::TITLE),
			29 * u,
			4 * u,
		)?;
		super::queries::install(find.handle)?;
		// 検索語、置換先、行番号を見出しと組にして各入力画面に配置する
		for (id, label, y) in [
			(2, t.search_word, 1),
			(3, t.ed_replacement, 4),
			(8, t.ed_jump, 1),
		] {
			// 行番号だけは検索と独立した画面で扱う
			let owner = if id == 8 { &jump } else { &find };
			let caption = frame::child(
				owner,
				w!("STATIC"),
				label,
				SS_CENTERIMAGE | SS_NOPREFIX,
				BASE + 70 + id,
			)?;
			place(caption, u, y * u, 8 * u, 2 * u)?;
			// 検索語には入力と候補選択ができる専用コンボボックスを使う
			if id == 2 {
				controls[id] = super::queries::create(&find, u)?;
				continue;
			}
			let style = wm::WS_TABSTOP
				| wm::WS_BORDER
				| wm::ES_AUTOHSCROLL as u32
				// 数字への入力制限は行番号欄だけに適用する
				| if id == 8 { wm::ES_NUMBER as u32 } else { 0 };
			controls[id] = frame::child(owner, w!("EDIT"), "", style, BASE + id)?;
			let height = owner.px + 5;
			place(
				controls[id],
				9 * u,
				y * u + (2 * u - height) / 2,
				// 行番号欄の右側には移動ボタンを置く幅を残す
				if id == 8 { 11 * u } else { 21 * u },
				height,
			)?;
		}
		let go = frame::child(&jump, w!("BUTTON"), t.ed_line, wm::WS_TABSTOP, 1)?;
		place(go, 21 * u, u, 7 * u, 2 * u)?;
		let color = frame::child(
			&find,
			w!("COMBOBOX"),
			"",
			wm::WS_TABSTOP | wm::WS_VSCROLL | wm::CBS_DROPDOWNLIST as u32,
			BASE + 16,
		)?;
		controls[16] = color;
		// SAFETY: 作成済みのコンボが同期呼出中に文字列を複製する
		unsafe {
			// 自動配色を先頭に置き、検索側の色番号と同じ順で候補を追加する
			for name in [
				t.ed_color,
				t.ed_yellow,
				t.ed_green,
				t.ed_blue,
				t.ed_pink,
				t.ed_orange,
			] {
				wm::SendMessageW(color, wm::CB_ADDSTRING, 0, wide(name).as_ptr() as isize);
			}
			wm::SendMessageW(color, wm::CB_SETCURSEL, 0, 0);
		}
		place(color, 31 * u, u, 11 * u, 13 * u)?;
		// 検索、置換、強調解除などの操作を指定位置と幅で配置する
		for (id, label, x, y, width) in [
			(17, t.ed_clear, 31, 4, 11),
			(36, t.ed_previous, 1, 8, 8),
			(4, t.ed_find, 9, 8, 8),
			(5, t.ed_replace, 17, 8, 7),
			(6, t.ed_all, 24, 8, 8),
			(11, t.ed_grep, 32, 8, 10),
		] {
			let b = frame::child(&find, w!("BUTTON"), label, wm::WS_TABSTOP, BASE + id)?;
			place(b, x * u, y * u, width * u, 2 * u)?;
		}
		let font = super::font::Font::new(frame.px)?;
		let win = Self {
			notes: None,
			find,
			jump,
			frame,
			font,
			controls,
			loading: Cell::new(Some(Phase::Load)),
			count,
			t,
			paths,
		};
		win.reading(None);
		win.font.attach(&win.controls[..count]);
		win.arrange()?;
		win.refresh(&Rc::new(View::default()), t.hex_loading);
		Ok(win)
	}
	//------------------------------------------------------------------------------
	/** 編集画面に割り当てた子を番号で返します */
	//------------------------------------------------------------------------------
	pub fn h(&self, index: usize) -> HWND {
		self.controls[index]
	}
	//------------------------------------------------------------------------------
	/** 本文に設定済みの書体を選択し、確定した変更を左右に反映します。取消時は保持します */
	//------------------------------------------------------------------------------
	pub fn choose_font(&mut self) -> io::Result<bool> {
		self.font
			.choose(self.frame.handle, &self.controls[..self.count])
	}
	//------------------------------------------------------------------------------
	/** 非同期の復元結果を回収します。失敗時は元の書体で編集を続けます */
	//------------------------------------------------------------------------------
	pub fn poll_font(&mut self) -> io::Result<bool> {
		self.font.poll(&self.controls[..self.count])
	}
	//------------------------------------------------------------------------------
	/** 現在の入力先がこの編集画面またはその所有する補助画面か調べます */
	//------------------------------------------------------------------------------
	pub fn active(&self) -> bool {
		// SAFETY: UI スレッドのアクティブ画面と所有者を値で照合する
		unsafe {
			let h = kb::GetActiveWindow();
			h == self.frame.handle || wm::GetWindow(h, wm::GW_OWNER) == self.frame.handle
		}
	}
	//------------------------------------------------------------------------------
	/** 入力画面を再表示し、指定した入力欄に移動します */
	//------------------------------------------------------------------------------
	pub fn prompt(&self, id: usize) {
		// 移動先の入力欄に合わせて行移動か検索の画面を表示する
		let owner = if id == 8 {
			self.jump.handle
		} else {
			self.find.handle
		};
		// SAFETY: 同じ編集画面が所有する入力画面を表示する
		unsafe {
			// 検索語を準備する間に別の画面へ移った場合は入力を奪わない
			if !self.active() {
				wm::ShowWindow(owner, wm::SW_SHOWNOACTIVATE);
				return;
			}
			wm::ShowWindow(owner, wm::SW_RESTORE);
			wm::SetForegroundWindow(owner);
		}
		// 検索語欄ではコンボボックスの編集部分を選択する
		if id == 2 {
			super::queries::focus(self.h(id));
		} else {
			focus(self.h(id), true);
		}
	}
	//------------------------------------------------------------------------------
	/** ボタンとメニューを同じ状態にし、変更後の値を返します */
	//------------------------------------------------------------------------------
	pub fn toggle(&self, id: usize) -> bool {
		let on = !checked(self.h(id));
		// SAFETY: 自画面のチェックボタンと対応する操作番号を同期更新する
		unsafe {
			wm::SendMessageW(self.h(id), wm::BM_SETCHECK, on as usize, 0);
			wm::CheckMenuItem(
				wm::GetMenu(self.frame.handle),
				(BASE + id) as u32,
				// メニューの印をボタンの押下状態に合わせ、どちらでも確認できるようにする
				if on { wm::MF_CHECKED } else { wm::MF_UNCHECKED },
			);
		}
		on
	}
	//------------------------------------------------------------------------------
	/** 状態欄の書体と幅から案内に必要な高さを求めます。測定失敗時は標準の高さを返します */
	//------------------------------------------------------------------------------
	fn status_height(&self, width: i32, unit: i32) -> i32 {
		let status = self.h(12);
		// 行数や文字コードによって本文の高さが変化しないように幅を予約します
		let mut sample = wide(&format!(
			"Ln 000000 / 000000    Col 00000    Windows-1252      {}",
			self.t.ed_hint
		));
		let mut bounds = RECT {
			right: width.max(1),
			..Default::default()
		};
		// SAFETY: 同じスレッドが所有する状態欄の DC に書体を借り、復元してから解放します
		unsafe {
			let dc = gdi::GetDC(status);
			// 文字高を測れない場合も状態欄に表示用の高さを確保する
			if dc.is_null() {
				return 2 * unit;
			}
			let font = wm::SendMessageW(status, wm::WM_GETFONT, 0, 0);
			let old = gdi::SelectObject(dc, font as _);
			gdi::DrawTextW(
				dc,
				sample.as_mut_ptr(),
				-1,
				&mut bounds,
				gdi::DT_WORDBREAK | gdi::DT_NOPREFIX | gdi::DT_CALCRECT,
			);
			gdi::SelectObject(dc, old);
			gdi::ReleaseDC(status, dc);
		}
		(bounds.bottom + unit).max(2 * unit)
	}
	//------------------------------------------------------------------------------
	/** 下部キーを幅に応じて折り返し、本文の表示可能範囲を返します */
	//------------------------------------------------------------------------------
	pub fn arrange(&self) -> io::Result<(usize, usize)> {
		let mut r = RECT::default();
		// SAFETY: 作成済みの親に有効な書き込み領域を渡す
		frame::check(unsafe { wm::GetClientRect(self.frame.handle, &mut r) })?;
		let u = self.frame.px.max(12);
		let pad = u / 3;
		let count = menu::KEYS.len() as i32;
		// 狭い画面では四列に折り返し、ボタンの文字幅を確保する
		let columns = if r.right < 50 * u {
			4
		// 一列に収まらない中間の幅では五個ずつ二段に並べる
		} else if r.right < 90 * u {
			5
		} else {
			count
		};
		let bottom = r.bottom - (count + columns - 1) / columns * (2 * u + pad) - pad;
		// 折り返し後も全ボタンをキーの順に同じ列幅で配置する
		for (i, id) in menu::KEYS.into_iter().enumerate() {
			let i = i as i32;
			let x = (r.right - pad) * (i % columns) / columns;
			place(
				self.h(id),
				pad + x,
				bottom + i / columns * (2 * u + pad),
				(r.right - pad) / columns - pad,
				2 * u,
			)?;
		}
		let status = self
			.status_height(r.right - 2 * pad, u)
			.min((bottom - 4 * u).max(2 * u));
		let left = if let Some(notes) = &self.notes {
			notes.arrange(r.right, bottom - status, u)?
		} else {
			0
		};
		let w = (r.right - pad - left) / self.count as i32;
		// 各文書のパス欄と本文を同じ幅にそろえ、下部の状態欄を空ける
		for i in 0..self.count {
			let x = left + pad + w * i as i32;
			place(self.h(21 + i), x, 0, w - pad, 2 * u)?;
			place(self.h(i), x, 2 * u, w - pad, bottom - status - 2 * u)?;
		}
		place(
			self.h(12),
			pad,
			bottom - status + u / 2,
			r.right - 2 * pad,
			status - u / 2,
		)?;
		let bar = ((r.right - left) / 4).min(22 * u);
		let button = (r.right / 5).min(8 * u);
		let y = 0;
		place(self.h(13), left + pad, y + u / 2, bar, u)?;
		place(
			self.h(15),
			left + bar + 3 * pad,
			y,
			r.right - left - bar - button - 5 * pad,
			2 * u,
		)?;
		place(self.h(23), r.right - button - pad, y, button, 2 * u)?;
		Ok(grid::dimensions(self.h(0), self.frame.px))
	}
	//------------------------------------------------------------------------------
	/** UI スレッドで最新の進捗を表示し、完了・中止・失敗時は元のパス欄に戻します */
	//------------------------------------------------------------------------------
	pub fn reading(&self, state: Option<&Reading>) {
		let phase = state.map(|progress| progress.phase);
		// 進捗が届いたら処理の種類に応じて行数または容量と割合を示す
		if let Some(progress) = state {
			let percent =
				(u128::from(progress.done) * 100 / u128::from(progress.total.max(1))).min(100);
			let mib = |n: u64| n as f64 / 1_048_576.0;
			let text = match progress.phase {
				Phase::Load => format!(
					"{}  {percent}%    {:.1} / {:.1} MiB    {}",
					self.t.loading,
					mib(progress.done),
					mib(progress.total),
					progress.name
				),
				Phase::Syntax => format!(
					"{}  {percent}%    {} / {}    {}",
					self.t.ed_analyzing, progress.done, progress.total, progress.name
				),
			};
			set(self.h(15), &text);
			// SAFETY: 自画面が所有する標準プログレスバーに既定範囲内の整数だけを渡す
			unsafe {
				wm::SendMessageW(self.h(13), cc::PBM_SETPOS, percent as usize, 0);
			}
		}
		// 進捗値だけの更新で表示部品を何度も切り替えない
		if self.loading.replace(phase) != phase {
			// SAFETY: 作成済みの子だけを同じスレッドで表示し、他画面からフォーカスを奪わない
			unsafe {
				// 進捗、停止ボタン、各パス欄を同じ段階の表示にそろえる
				for id in [13, 15, 23].into_iter().chain(21..21 + self.count) {
					let show = match id {
						23 => phase == Some(Phase::Load),
						13 | 15 => phase.is_some(),
						_ => phase.is_none(),
					};
					// 進捗のために表示した部品が本文から入力を奪わないようにする
					wm::ShowWindow(self.h(id), if show { wm::SW_SHOWNA } else { wm::SW_HIDE });
				}
			}
		}
	}
	//------------------------------------------------------------------------------
	/** 表示位置を確定した左右の本文だけを再描画し、状態欄の通知や入力先は保持します */
	//------------------------------------------------------------------------------
	pub fn redraw(&self, view: &Rc<View>) {
		// 単独表示と左右比較で同じ応答の描画データを各編集面に渡す
		for i in 0..self.count {
			grid::show(
				self.h(i),
				view.clone(),
				i,
				self.frame.px,
				checked(self.h(14)),
				self.font.bold(),
			);
		}
	}
	//------------------------------------------------------------------------------
	/** 表題、現在行、未保存表示、左右の描画データを同じ応答から更新します */
	//------------------------------------------------------------------------------
	pub fn refresh(&self, view: &Rc<View>, notice: &str) {
		let mut names = vec![];
		// 起動時の順で各文書の表題を組み立て、読込済みなら現在のパスを優先する
		for (i, path) in self.paths.iter().enumerate() {
			let page = view.pages.get(i);
			let path = page.map_or(path, |p| &p.path);
			// 未保存の印を該当文書の表題とパスの両方に付ける
			let mark = if page.is_some_and(|p| p.dirty) {
				"*"
			} else {
				""
			};
			let name = format!(
				"{mark}{}",
				path.file_name().unwrap_or_default().to_string_lossy()
			);
			names.push(name);
			let encoding = page.map_or("", |p| ENCODINGS[p.encoding]);
			// 書き込み可否の判明した文書に限って読み取り専用と表示する
			let ro = if page.is_some_and(|p| !p.writable) {
				self.t.hex_readonly
			} else {
				""
			};
			// 比較時の操作先に矢印を付け、反対側にも同じ幅の余白を取る
			let arrow = if i == view.active { "▶" } else { "  " };
			set(
				self.h(21 + i),
				&format!("{arrow} {mark}{}    {encoding}   {ro}", path.display()),
			);
		}
		self.redraw(view);
		set(
			self.frame.handle,
			&format!(
				"{} — {} — {}",
				if self.notes.is_some() {
					"Hayate Notes"
				} else {
					self.t.editor_title
				},
				crate::TITLE,
				names.join("  ↔  ")
			),
		);
		let info = view.pages.get(view.active).map_or(String::new(), |p| {
			format!(
				"Ln {} / {}    Col {}    {}      ",
				p.pos.0 + 1,
				p.total,
				p.pos.1 + 1,
				ENCODINGS[p.encoding]
			)
		});
		set(
			self.h(12),
			&format!(
				"{info}{}",
				if notice.is_empty() {
					self.t.ed_hint
				} else {
					notice
				}
			),
		);
	}
}

/// 検索または構文解析結果の独立ウィンドウです
pub(super) struct Results {
	/// ジャンプ後の継続表示と別文書への移動を判定する一覧種別です
	pub kind: ListKind,
	/// 画面の所有者です
	pub frame: frame::Frame,
	/// frame の子ボタンが破棄されるまで貸し出す左右の矢印です
	_page_icons: tools::Tools<2>,
	/// 表示件数をページごとに制限する一覧です
	pub list: HWND,
	/// 移動先です
	pub hits: Vec<Hit>,
	/// 表示中のページです
	pub start: usize,
	/// 表題の固定部分です
	title: String,
}

impl Results {
	//------------------------------------------------------------------------------
	/** 新規の結果画面を作成します。一覧への追加失敗時は親の編集状態を保持します */
	//------------------------------------------------------------------------------
	pub fn new(win: &Window, kind: ListKind, hits: Vec<Hit>) -> io::Result<Self> {
		let u = win.frame.px.max(12);
		let name = match kind {
			ListKind::Outline => win.t.ed_outline,
			ListKind::Grep => win.t.ed_grep,
			ListKind::Definition => win.t.ed_definition,
			ListKind::References => win.t.ed_references,
		};
		let title = format!(
			"{name} — {}  ({} {})",
			crate::TITLE,
			hits.len(),
			win.t.ed_result
		);
		let frame = frame::popup(
			&win.frame,
			"HayateFiler.Editor.Results",
			&title,
			u * 65,
			u * 32,
		)?;
		let list = frame::child(
			&frame,
			w!("LISTBOX"),
			"",
			wm::LBS_NOTIFY as u32
				| wm::LBS_NOINTEGRALHEIGHT as u32
				| wm::WS_TABSTOP
				| wm::WS_VSCROLL
				| wm::WS_HSCROLL
				| wm::WS_BORDER,
			1550,
		)?;
		place(list, u / 2, u / 2, 64 * u, 28 * u)?;
		let mut arrows = [std::ptr::null_mut(); 2];
		// 前後のページ移動と候補の確定、終了のボタンを一覧の下に並べる
		for (i, label) in ["", "", win.t.hex_jump, win.t.search_close]
			.into_iter()
			.enumerate()
		{
			// ページ移動の矢印はフォントに依存しないアイコンで示す
			let style = if i < 2 { wm::BS_ICON as u32 } else { 0 };
			let button = frame::child(
				&frame,
				w!("BUTTON"),
				label,
				wm::WS_TABSTOP | style,
				1551 + i,
			)?;
			// ページ送り用の二つだけを後からアイコンを設定するために控える
			if let Some(slot) = arrows.get_mut(i) {
				*slot = button;
			}
			place(button, (25 + 10 * i as i32) * u, 29 * u, 9 * u, 2 * u)?;
		}
		let mut res = Self {
			_page_icons: tools::page_icons(arrows)?,
			kind,
			frame,
			list,
			hits,
			start: 0,
			title,
		};
		res.page(0);
		let active = win.active();
		// SAFETY: 作成済みの結果一覧を所有する UI スレッドで表示する
		unsafe {
			wm::ShowWindow(
				res.frame.handle,
				// 検索中に別の画面へ切り替えた場合は一覧を表示しても前面に出さない
				if active {
					wm::SW_SHOW
				} else {
					wm::SW_SHOWNOACTIVATE
				},
			);
		}
		// 編集画面から操作を続けている場合だけ一覧の候補をすぐに選べるようにする
		if active {
			focus(list, false);
		}
		Ok(res)
	}
	//------------------------------------------------------------------------------
	/** 指定先頭の最大千件を表示します。表示文字列はコントロールへ複製します */
	//------------------------------------------------------------------------------
	pub fn page(&mut self, start: usize) {
		// 最後のページから先への要求では現在の結果と選択を保つ
		if start >= self.hits.len() {
			return;
		}
		self.start = start;
		let end = (start + 1000).min(self.hits.len());
		set(
			self.frame.handle,
			&format!("{}   {}–{end}", self.title, start + 1),
		);
		// SAFETY: 画面が所有するリストに複製用の終端付き文字列を順番に送信する
		unsafe {
			wm::SendMessageW(self.list, wm::WM_SETREDRAW, 0, 0);
			wm::SendMessageW(self.list, wm::LB_RESETCONTENT, 0, 0);
			// 現在のページの範囲だけを検索順に並べて移動先と対応させる
			for hit in &self.hits[start..end] {
				// 一件でも追加に失敗したら、表示行と移動先のずれを防ぐため打ち切る
				if wm::SendMessageW(
					self.list,
					wm::LB_ADDSTRING,
					0,
					wide(&hit.label).as_ptr() as isize,
				) < 0
				{
					break;
				}
			}
			wm::SendMessageW(self.list, wm::LB_SETHORIZONTALEXTENT, 3000, 0);
			wm::SendMessageW(self.list, wm::LB_SETCURSEL, 0, 0);
			wm::SendMessageW(self.list, wm::WM_SETREDRAW, 1, 0);
			windows_sys::Win32::Graphics::Gdi::InvalidateRect(self.list, std::ptr::null(), 1);
		}
	}
}

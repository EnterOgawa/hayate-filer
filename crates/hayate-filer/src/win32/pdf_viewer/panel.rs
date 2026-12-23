//------------------------------------------------------------------------------
/*!
 * - ファイル: panel.rs
 * - 概要: PDF 本文の選択、変更履歴と非同期の別名保存を管理します。
 * - バージョン: 01.05.01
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

use super::document::{self, Addition, Change, Changes, Source};
use super::format::{self, Style};
use super::{Browser, Frame, Labels, check, frame, kb, place, sys::HWND, w, wide, wm};
use std::{
	io,
	path::PathBuf,
	sync::Arc,
	thread::{self, JoinHandle},
};
use windows_sys::Win32::Graphics::Gdi as gdi;

pub(super) const EDIT: usize = 2307;
const LIST: usize = 2308;
pub(super) const FIELD: usize = 2309;
const APPLY: usize = 2310;
/// 保存先の選択を UI ループへ委ねるボタンです。
pub(super) const SAVE: usize = 2311;
const UNDO: usize = 2312;
const ADD: usize = 2315;
const PREV: usize = 2316;
const NEXT: usize = 2318;
const SIZE: usize = 2319;
const SIZES: [u16; 21] = [
	6, 7, 8, 9, 10, 11, 12, 14, 16, 18, 20, 22, 24, 26, 28, 32, 36, 48, 60, 72, 96,
];
const HEADING: usize = 2313;

/// PDF 編集用コントロールと未保存の文字列。親の UI スレッドだけが所有します。
pub(super) struct Panel {
	/// 閲覧中も表示する切替ボタンです。
	pub(super) toggle: HWND,
	/// 見出しと編集操作の子です。
	children: [HWND; 6],
	/// 解析時点の原文です。
	source: Option<Arc<Source>>,
	/// 別スレッドで処理中の読み込みです。
	reader: Option<JoinHandle<io::Result<Arc<Source>>>>,
	/// 保存中は編集や終了を受け付けません。
	writer: Option<JoinHandle<io::Result<PathBuf>>>,
	/// 現在の選択です。
	selected: Option<usize>,
	/// 原本と異なる文字列です。
	changes: Changes,
	/// 最後に別名保存した変更です。
	saved: Changes,
	/// 行番号と反映直前の値です。
	undo: Vec<Before>,
	/// 用紙の表示と座標変換です。
	canvas: super::canvas::Canvas,
	/// 追加、前ページ、現在位置、次ページの順です。
	tools: [HWND; 4],
	/// 表示倍率と書式を操作するバーです。
	bar: format::Bar,
	/// 本文の未反映の書式です。
	pending_style: Option<Style>,
	/// 追加待ちで設定した書式です。
	defaults: Style,
	/// ポイント数の入力欄です。
	size_box: HWND,
	/// 単位付きのサイズ見出しです。
	size_label: HWND,
	/// 次に置く追加行のポイント数です。
	default_size: f32,
	/// 本文入力中に仮指定した大きさです。
	proposed: Option<f32>,
	/// ポイント数を手入力している間だけ真です。
	typing_size: bool,
	/// 表示中のページ番号です。
	page: u32,
	/// 追加位置を待っている間だけ真です。
	placing: bool,
	/// 反映済みの追加行です。
	added: Vec<Addition>,
	/// 保存済みの追加行です。
	saved_added: Vec<Addition>,
	/// 入力中の追加行。新規の場合は番号がありません。
	draft: Option<(Option<usize>, Addition)>,
	/// 直接編集中の矩形です。
	inline: Option<[f32; 4]>,
	/// 通常位置の余白、上端、横幅です。
	home: (i32, i32, i32),
	/// 選択した追加行です。
	chosen: Option<usize>,
	/// 用紙上で押し始めた画素座標です。
	drag: Option<(i32, i32)>,
	/// 取り消した操作をやり直すための逆操作です。
	redo: Vec<Before>,
	/// リストへの追加を分割するための次行です。
	next: usize,
}

//------------------------------------------------------------------------------
/** 同じ UI スレッド上で所有するコントロールの文字列を更新します。 */
//------------------------------------------------------------------------------
fn set(window: HWND, text: &str) {
	// SAFETY: 文字列は同期呼び出し中有効です。
	unsafe {
		wm::SetWindowTextW(window, wide(text).as_ptr());
	}
}

//------------------------------------------------------------------------------
/** 追加文字の行をページ座標に戻し、再編集の対象を求めます。 */
//------------------------------------------------------------------------------
fn bounds(a: &Addition) -> [f32; 4] {
	let width = a
		.text
		.chars()
		// 追記の当たり判定では半角英数を全角より狭く見積もる。
		.map(|c| if c.is_ascii() { 0.56 } else { 1.0 })
		.sum::<f32>()
		.max(1.);
	[a.x, a.y - a.size, a.x + width * a.size, a.y + a.size * 0.25]
}

/// 直前に反映した本文または追加行の状態です。
enum Before {
	/// 元の本文と置換前の値です。
	Text(usize, Option<Change>),
	/// 指定位置に行を追加しました。
	New(usize),
	/// 既存の追記を再編集しました。
	Added(usize, Addition),
	/// 削除前の追記とその位置です。
	Deleted(usize, Addition),
}

impl Panel {
	//------------------------------------------------------------------------------
	/** 現在の編集対象に対する書式だけを取得します。 */
	//------------------------------------------------------------------------------
	fn style(&self) -> Style {
		// 追記の位置を選ぶ間は次に置く文字用の書式を見せる。
		if self.placing {
			return self.defaults;
		}
		// 確定前の入力欄には編集中の書式を優先する。
		if let Some((_, a)) = &self.draft {
			return Style {
				bold: a.bold,
				color: a.color,
			};
		}
		// 用紙上で選んだ追記の書式を一覧の選択より優先する。
		if let Some(i) = self.chosen {
			let a = &self.added[i];
			return Style {
				bold: a.bold,
				color: a.color,
			};
		}
		// 本文行では仮指定を優先し、変更がなければ原稿の書式を使う。
		if let Some(i) = self.selected {
			return self.pending_style.unwrap_or_else(|| {
				self.changes.get(&i).map_or(Style::default(), |c| Style {
					bold: c.bold,
					color: c.color,
				})
			});
		}
		self.defaults
	}

	//------------------------------------------------------------------------------
	/** 追記と既存本文の書式を更新し、入力中の変更は確定まで原稿に反映しません。 */
	//------------------------------------------------------------------------------
	fn format(&mut self, style: Style) -> io::Result<()> {
		// 同じ書式の再選択で取り消し履歴を増やさない。
		if self.style() == style {
			return Ok(());
		}
		// 配置待ちの書式は次の追記だけに使う。
		if self.placing {
			self.defaults = style;
		// 下書き中の変更は文字の確定とまとめて履歴に残す。
		} else if let Some((_, a)) = &mut self.draft {
			a.bold = style.bold;
			a.color = style.color;
		// 反映済みの追記は書式だけを一段で元に戻せるようにする。
		} else if let Some(i) = self.chosen {
			let a = &mut self.added[i];
			self.undo.push(Before::Added(i, a.clone()));
			self.redo.clear();
			a.bold = style.bold;
			a.color = style.color;
			self.canvas.update(false);
		// 本文の書式変更を直接入力の確定まで仮置きする。
		} else if self.selected.is_some() {
			self.pending_style = Some(style);
			// 一覧から操作した書式は即座に原稿へ反映する。
			if self.inline.is_none() {
				self.apply()?;
			}
		} else {
			self.defaults = style;
		}
		self.enable();
		// 入力中の書体が変わっても基準線が動かないよう再配置する。
		if self.inline.is_some() {
			self.position()?;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 表示だけを変更し、入力欄にある文字・選択と原稿の用紙座標は維持します。 */
	//------------------------------------------------------------------------------
	fn zoom(&mut self, id: usize) -> io::Result<()> {
		self.stop_drag();
		let percent = match id {
			format::IN => (self.bar.percent + 25).min(400),
			format::OUT => (self.bar.percent - 25).max(50),
			_ => 100,
		};
		let focus = self
			.inline
			.or_else(|| self.chosen.map(|i| bounds(&self.added[i])))
			.or_else(|| self.selected.and_then(|i| self.row_area(i)));
		self.bar.percent = percent;
		set(self.bar.controls[1], &format!("{percent}%"));
		self.canvas.zoom(percent, focus);
		self.bar
			.sync(self.style(), true, self.children[1], self.inline.is_some());
		// 倍率変更後も同じ行で入力を続けられるよう位置とフォーカスを戻す。
		if self.inline.is_some() {
			self.position()?;
			// SAFETY: 倍率ボタンを押したあとも同じ編集欄で入力を継続します。
			unsafe {
				kb::SetFocus(self.children[1]);
			}
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 拡大縮小と横スクロールを処理し、本文入力を確定せずに視点を変えます。 */
	//------------------------------------------------------------------------------
	fn viewport(&mut self, msg: &wm::MSG) -> io::Result<bool> {
		// キーとホイール以外は用紙の操作対象から外す。
		if !matches!(
			msg.message,
			wm::WM_KEYDOWN | wm::WM_MOUSEWHEEL | wm::WM_MOUSEHWHEEL
		) {
			return Ok(false);
		}
		let ctrl = super::control_pressed();
		// キーによる倍率操作とホイールの移動量計算を分ける。
		if msg.message == wm::WM_KEYDOWN {
			// 修飾なしの文字入力をショートカットとして扱わない。
			if !ctrl {
				return Ok(false);
			}
			match msg.wParam as u16 {
				kb::VK_ADD | kb::VK_OEM_PLUS => self.zoom(format::IN)?,
				kb::VK_SUBTRACT | kb::VK_OEM_MINUS => self.zoom(format::OUT)?,
				kb::VK_NUMPAD0 | kb::VK_0 => self.zoom(format::FIT)?,
				kb::VK_B => self.format(Style {
					bold: !self.style().bold,
					..self.style()
				})?,
				_ => return Ok(false),
			}
		} else {
			let delta = (msg.wParam >> 16) as i16 as i32;
			// ホイール通知に記録された Ctrl 状態も倍率操作に反映する。
			if ctrl || msg.wParam & 8 != 0 {
				// 回転方向に応じてボタンと同じ一段分の倍率変更を行う。
				self.zoom(if delta > 0 { format::IN } else { format::OUT })?;
			// 一覧やコンボのスクロールは各コントロールへ任せる。
			} else if msg.hwnd == self.canvas.handle
				|| msg.hwnd == self.children[1] && self.inline.is_some()
			{
				// 入力欄や移動候補の位置と用紙がずれないようスクロールを抑える。
				if self.inline.is_some() || self.drag.is_some() {
					return Ok(true);
				}
				let amount = delta * self.home.0 / 24;
				// 水平ホイールの横方向は通知の符号を保つ。
				if msg.message == wm::WM_MOUSEHWHEEL {
					self.canvas.scroll_x(amount);
				// Shift と縦ホイールの組合せを横移動に読み替える。
				} else if msg.wParam & 4 != 0 {
					self.canvas.scroll_x(-amount);
				} else {
					self.canvas.scroll(-amount);
				}
			} else {
				return Ok(false);
			}
		}
		Ok(true)
	}

	//------------------------------------------------------------------------------
	/** 本文の設定値を元のサイズと区別し、未反映の入力を優先します。 */
	//------------------------------------------------------------------------------
	fn row_size(&self, i: usize) -> Option<f32> {
		let original = self.source.as_ref()?.rows.get(i)?.baseline?.1;
		Some(
			self.proposed
				.filter(|_| self.selected == Some(i))
				.or_else(|| self.changes.get(&i)?.size)
				.unwrap_or(original),
		)
	}

	//------------------------------------------------------------------------------
	/** 基準線を保ったまま変更後の文字サイズに合わせて選択範囲を伸縮します。 */
	//------------------------------------------------------------------------------
	fn row_area(&self, i: usize) -> Option<[f32; 4]> {
		let row = self.source.as_ref()?.rows.get(i)?;
		let [l, t, r, b] = row.area?;
		// 基準線のない文字は元の選択領域を維持する。
		let Some((y, em)) = row.baseline else {
			return row.area;
		};
		let ratio = self.row_size(i)? / em;
		Some([
			l,
			y + (t - y) * ratio,
			l + (r - l) * ratio,
			y + (b - y) * ratio,
		])
	}

	//------------------------------------------------------------------------------
	/** 追加待ち、入力中、追記選択、本文選択の状態に対応するポイント数を返します。 */
	//------------------------------------------------------------------------------
	fn current_size(&self) -> Option<f32> {
		// 配置前のサイズ操作は次に追加する行の既定値を対象とする。
		if self.placing {
			return Some(self.default_size);
		}
		// 入力中の追記には未確定の大きさを表示する。
		if let Some((_, a)) = &self.draft {
			return Some(a.size);
		}
		// 移動対象を選択中ならその行の文字高を表示する。
		if let Some(i) = self.chosen {
			return Some(self.added[i].size);
		}
		self.selected
			.map_or(Some(self.default_size), |i| self.row_size(i))
	}

	//------------------------------------------------------------------------------
	/** ポイント数を最大小数二桁で表示します。原稿の値は丸めません。 */
	//------------------------------------------------------------------------------
	fn show_size(&self) {
		self.bar.sync(
			self.style(),
			!self.saving(),
			self.children[1],
			self.inline.is_some(),
		);
		let size = self.current_size();
		let label = size.map_or_else(String::new, |n| {
			format!("{n:.2}")
				.trim_end_matches('0')
				.trim_end_matches('.')
				.to_owned()
		});
		set(self.size_box, &label);
		// SAFETY: 所有するコンボだけを有効化し、保存中や方向不明の文字では変更を防ぎます。
		unsafe {
			kb::EnableWindow(self.size_box, i32::from(size.is_some() && !self.saving()));
		}
	}

	//------------------------------------------------------------------------------
	/** 既存の本文または選択した追記のサイズを変更します。入力中は確定まで履歴を保留します。 */
	//------------------------------------------------------------------------------
	fn resize_text(&mut self, size: f32) -> io::Result<()> {
		// 指定範囲外や文字高を求められない行には変更を適用しない。
		if !(1.0..=300.).contains(&size) || self.current_size().is_none() {
			self.show_size();
			return Ok(());
		}
		// 配置待ちの変更を既存の行に波及させない。
		if self.placing {
			self.default_size = size;
		// 下書きの文字高に合わせて入力矩形も更新する。
		} else if let Some((_, a)) = &mut self.draft {
			a.size = size;
			self.inline = Some(bounds(a));
			self.position()?;
		// 追記のサイズ変更では位置と他の行の内容を保持する。
		} else if let Some(i) = self.chosen {
			// 実際に大きさが変わるときだけ履歴を記録する。
			if self.added[i].size != size {
				self.undo.push(Before::Added(i, self.added[i].clone()));
				self.redo.clear();
				self.added[i].size = size;
				self.canvas.update(false);
				self.canvas.highlight(Some(bounds(&self.added[i])), true);
				self.enable();
			}
		// 既存本文は元の基準線に対するサイズを仮指定する。
		} else if let Some(i) = self.selected {
			self.proposed = Some(size);
			// 直接入力中は入力欄の大きさだけを変えて確定を待つ。
			if self.inline.is_some() {
				self.inline = self.row_area(i);
				self.position()?;
			} else {
				self.apply()?;
			}
		} else {
			self.default_size = size;
		}
		self.show_size();
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 手入力の数値を検証し、範囲外や数値以外の場合は直前の表示に戻します。 */
	//------------------------------------------------------------------------------
	fn accept_size(&mut self) -> io::Result<()> {
		let mut text = [0u16; 32];
		// SAFETY: 自画面のコンボから固定長のバッファに終端を含めて読み取ります。
		let n = unsafe { wm::GetWindowTextW(self.size_box, text.as_mut_ptr(), text.len() as i32) };
		let value = String::from_utf16_lossy(&text[..n as usize]);
		// 小数点の表記を揃えてから検証し、解釈できない入力は適用中のサイズに戻す。
		match value.trim().replace(',', ".").parse::<f32>() {
			Ok(size) => self.resize_text(size)?,
			Err(_) => self.show_size(),
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** ページ数と移動可否を現在の用紙に合わせます。 */
	//------------------------------------------------------------------------------
	fn page_info(&self) {
		let total = self.source.as_ref().map_or(0, |s| s.pages.len());
		set(self.tools[2], &format!("{} / {total}", self.page));
		self.enable();
	}

	//------------------------------------------------------------------------------
	/** 入力欄を一覧下またはページ上へ移し、同じ子ウィンドウを前面に保ちます。 */
	//------------------------------------------------------------------------------
	fn position(&mut self) -> io::Result<()> {
		let (px, top, w) = self.home;
		let field = self.children[1];
		// 用紙上で直接編集するときだけ本文の基準線を使う。
		if let Some(area) = self.inline {
			let row = self
				.selected
				.and_then(|i| self.source.as_ref()?.rows.get(i));
			// 追記には埋め込み用書体に対応する字形と独自の基準線を使う。
			let (metrics, name) = if let Some((_, a)) = &self.draft {
				((a.y, a.size), "MS Gothic")
			} else {
				let h = area[3] - area[1];
				(
					row.and_then(|r| r.baseline)
						.map(|(y, em)| {
							(
								y,
								self.selected.and_then(|i| self.row_size(i)).unwrap_or(em),
							)
						})
						.unwrap_or((area[1] + h * 0.8, h)),
					row.filter(|_| {
						!self.selected.is_some_and(|i| {
							self.changes.contains_key(&i) && !self.value(i).is_ascii()
						})
					})
					.map_or("MS Gothic", |r| r.base_font.as_str()),
				)
			};
			let bold = self.style().bold || name.contains("Bold");
			let r = self.canvas.input_rect(field, area, metrics, name, bold)?;
			// SAFETY: 同じ親に属する入力欄だけを前に出します。
			unsafe {
				check(wm::SetWindowPos(
					field,
					wm::HWND_TOP,
					r.left,
					r.top,
					r.right - r.left,
					r.bottom - r.top,
					wm::SWP_NOACTIVATE | wm::SWP_NOCOPYBITS,
				))?;
			}
		} else {
			// SAFETY: 一覧と入力欄の所有者は同じで、通常の UI 書体は親の存続中有効です。
			unsafe {
				let normal = wm::SendMessageW(self.children[0], wm::WM_GETFONT, 0, 0);
				wm::SendMessageW(field, wm::WM_SETFONT, normal as usize, 1);
			}
			// SAFETY: ページ上の画素を一覧下へ持ち込まず、通常位置で再描画します。
			unsafe {
				check(wm::SetWindowPos(
					field,
					wm::HWND_TOP,
					px,
					top,
					w,
					px * 2,
					wm::SWP_NOACTIVATE | wm::SWP_NOCOPYBITS,
				))?;
			}
		}
		// SAFETY: 移動後の入力欄と隣接する操作欄の枠を含めて無効化します。
		// 用紙や親全体の消去は行いません。
		unsafe {
			// 入力欄の旧位置に枠が残らないよう周囲の操作部品まで更新する。
			for h in self.tools.into_iter().chain([field]) {
				gdi::RedrawWindow(
					h,
					std::ptr::null(),
					std::ptr::null_mut(),
					gdi::RDW_INVALIDATE | gdi::RDW_FRAME | gdi::RDW_ERASE,
				);
			}
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 反映前の行を閉じ、一覧で選んだ値を復元します。 */
	//------------------------------------------------------------------------------
	fn restore(&mut self) -> io::Result<()> {
		self.inline = None;
		self.proposed = None;
		self.pending_style = None;
		self.draft = None;
		set(
			self.children[1],
			self.selected.map_or("", |i| self.value(i)),
		);
		self.enable();
		self.position()
	}

	//------------------------------------------------------------------------------
	/** 追加待ちの表示を切り替え、次の一回だけ位置を受け付けます。 */
	//------------------------------------------------------------------------------
	fn adding(&mut self, pdf: &Browser, on: bool) {
		self.placing = on;
		self.show_size();
		// SAFETY: プッシュ型チェックボタンに選択状態を渡します。
		unsafe {
			wm::SendMessageW(self.tools[0], wm::BM_SETCHECK, usize::from(on), 0);
		}
		// 追加待ちの間は用紙上の配置位置を案内する。
		if on {
			set(pdf.status, pdf.labels.pdf_position)
		} else {
			self.notice(pdf)
		}
	}

	//------------------------------------------------------------------------------
	/** 選択中のページを変更します。前のページの入力は呼び出し元で確定します。 */
	//------------------------------------------------------------------------------
	fn navigate(&mut self, page: u32) {
		// ページをまたぐときだけ旧ページの選択とプレビューを破棄する。
		if page != self.page {
			self.page = page;
			self.canvas.update(true);
			self.selected = None;
			// SAFETY: 一覧の選択だけを解除します。
			unsafe {
				wm::SendMessageW(self.children[0], wm::LB_SETCURSEL, usize::MAX, 0);
			}
			set(self.children[1], "");
			self.page_info();
		}
	}

	//------------------------------------------------------------------------------
	/** 同じ場所では最後に追加した文字を優先します。 */
	//------------------------------------------------------------------------------
	fn added_at(&self, x: f32, y: f32) -> Option<usize> {
		self.added.iter().rposition(|a| {
			let [l, t, r, b] = bounds(a);
			a.page == self.page && x >= l - 1. && x <= r + 1. && y >= t - 1. && y <= b + 1.
		})
	}

	//------------------------------------------------------------------------------
	/** 捕捉中の移動を終了し、最後に確定した位置に枠を戻します。 */
	//------------------------------------------------------------------------------
	fn stop_drag(&mut self) {
		// ドラッグを終えた最初の通知だけで仮表示を消す。
		if self.drag.take().is_some() {
			self.canvas.ghost("");
			// SAFETY: この用紙で開始した捕捉だけを解放します。
			unsafe {
				// 他の子へ移ったマウスの捕捉を解除しない。
				if kb::GetCapture() == self.canvas.handle {
					kb::ReleaseCapture();
				}
			}
			self.canvas
				.highlight(self.chosen.map(|i| bounds(&self.added[i])), false);
		}
	}

	//------------------------------------------------------------------------------
	/** 追記の選択を解除します。入力欄の選択には影響しません。 */
	//------------------------------------------------------------------------------
	fn deselect(&mut self) {
		self.stop_drag();
		// 追記の選択解除時に文字高と選択枠を本文の操作に戻す。
		if self.chosen.take().is_some() {
			self.show_size();
			self.canvas.highlight(None, false);
		}
	}

	//------------------------------------------------------------------------------
	/** 選択した行の左上を指定座標に合わせ、移動一回分の履歴を追加します。 */
	//------------------------------------------------------------------------------
	fn relocate(&mut self, i: usize, area: [f32; 4]) {
		let a = &mut self.added[i];
		let y = area[1] + a.size;
		// 端に達して動かなかった操作を履歴に残さない。
		if a.x == area[0] && a.y == y {
			return;
		}
		self.redo.clear();
		self.undo.push(Before::Added(i, a.clone()));
		a.x = area[0];
		a.y = y;
		self.canvas.update(false);
		self.canvas.highlight(Some(area), true);
		self.enable();
	}

	//------------------------------------------------------------------------------
	/** 選択した追記だけを移動します。ドラッグ中の候補位置はボタンを離すまで原稿に反映しません。 */
	//------------------------------------------------------------------------------
	fn move_input(&mut self, msg: &wm::MSG) -> bool {
		// 追記が未選択なら矢印キーなどを通常操作に使う。
		let Some(i) = self.chosen else { return false };
		// 追記の操作中は画面を閉じる前にその操作を解除する。
		if msg.message == wm::WM_KEYDOWN && msg.wParam == usize::from(kb::VK_ESCAPE) {
			// 移動の取消では追記自体の選択を維持する。
			if self.drag.is_some() {
				self.stop_drag();
			} else {
				self.deselect();
			}
			return true;
		}
		// 入力欄でのカーソル移動を追記の移動に使わない。
		if msg.hwnd != self.canvas.handle {
			return false;
		}
		// ドラッグ中は開始点からの移動量で候補を求める。
		if let Some((start_x, start_y)) = self.drag {
			// SAFETY: 同じ UI スレッドの捕捉先とシステムのドラッグしきい値を照会します。
			let (captured, cx, cy) = unsafe {
				(
					kb::GetCapture() == self.canvas.handle,
					wm::GetSystemMetrics(wm::SM_CXDRAG),
					wm::GetSystemMetrics(wm::SM_CYDRAG),
				)
			};
			// 捕捉を失った後のマウス座標では位置を確定しない。
			if !captured {
				self.stop_drag();
				return false;
			}
			// 移動中の仮表示と解放時の確定で同じ移動量を使う。
			if matches!(msg.message, wm::WM_MOUSEMOVE | wm::WM_LBUTTONUP) {
				let dx = msg.lParam as i16 as i32 - start_x;
				let dy = (msg.lParam >> 16) as i16 as i32 - start_y;
				let moving = dx.abs() >= cx.max(1) || dy.abs() >= cy.max(1);
				let area = bounds(&self.added[i]);
				// 操作のぶれがしきい値内なら元の領域を保つ。
				let next = if moving {
					self.canvas.shifted(area, dx as f32, dy as f32, true)
				} else {
					area
				};
				// 解放時に仮表示を消し、ドラッグ一回を一操作にまとめる。
				if msg.message == wm::WM_LBUTTONUP {
					self.stop_drag();
					// 選択だけのクリックでは原稿を変更しない。
					if moving {
						self.relocate(i, next);
					}
				} else {
					self.canvas.highlight(Some(next), false);
				}
				return true;
			}
			return matches!(msg.message, wm::WM_MOUSEWHEEL | wm::WM_KEYDOWN);
		}
		// ドラッグ中を除き、矢印キーで選択中の追記を用紙上で 1 ポイントずつ移動する。
		if msg.message == wm::WM_KEYDOWN {
			let (dx, dy) = match msg.wParam as u16 {
				kb::VK_LEFT => (-1., 0.),
				kb::VK_RIGHT => (1., 0.),
				kb::VK_UP => (0., -1.),
				kb::VK_DOWN => (0., 1.),
				_ => return false,
			};
			let area = self.canvas.shifted(bounds(&self.added[i]), dx, dy, false);
			self.relocate(i, area);
			return true;
		}
		false
	}

	//------------------------------------------------------------------------------
	/** 用紙の指定点にある追加行または本文を選び、入力欄を重ねます。 */
	//------------------------------------------------------------------------------
	fn edit_at(&mut self, pdf: &Browser, x: f32, y: f32) -> io::Result<()> {
		let hit = |[l, t, r, b]: [f32; 4]| x >= l - 1. && x <= r + 1. && y >= t - 1. && y <= b + 1.;
		// 新規配置を優先し、入力を確定するまでは下書きとして保持する。
		if self.placing {
			self.adding(pdf, false);
			let height = self
				.source
				.as_ref()
				.and_then(|s| s.pages[self.page as usize - 1].as_ref())
				.ok_or(io::ErrorKind::InvalidData)?
				.height;
			let a = Addition {
				page: self.page,
				x,
				y: (y + self.default_size * 0.86).min(height - 1.),
				size: self.default_size,
				bold: self.defaults.bold,
				color: self.defaults.color,
				text: String::new(),
			};
			self.draft = Some((None, a));
		// 既存の追記は位置と書式を含めて再編集する。
		} else if let Some(i) = self.added_at(x, y) {
			self.draft = Some((Some(i), self.added[i].clone()));
		// 追記に当たらない場合は、一覧に登録済みの同じページの本文から探す。
		} else if let Some(i) = self.source.as_ref().and_then(|s| {
			s.rows
				.iter()
				.take(self.next)
				.enumerate()
				.position(|(i, r)| r.page == self.page && self.row_area(i).is_some_and(hit))
		}) {
			self.select(i);
			self.inline = self.row_area(i);
		} else {
			return Ok(());
		}
		// 追記と既存本文が重なる場合も追記用の入力内容を表示する。
		if let Some((_, a)) = &self.draft {
			set(self.children[1], &a.text);
			self.inline = Some(bounds(a));
		}
		// 入力中は EDIT の枠だけを表示し、用紙上の短い選択枠は消します。
		self.canvas.highlight(None, false);
		self.enable();
		self.position()?;
		// SAFETY: 同一スレッドで、表示済みの入力欄の全範囲を選びます。
		unsafe {
			kb::SetFocus(self.children[1]);
			wm::SendMessageW(self.children[1], 0x00b1, 0, -1);
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで未配送の `msg` が本文欄の変換確定・取消キーなら真を返します。キーは消費しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn ime_key(&self, msg: &wm::MSG) -> bool {
		msg.message == wm::WM_KEYDOWN
			&& msg.hwnd == self.children[1]
			&& matches!(msg.wParam as u16, kb::VK_ESCAPE | kb::VK_RETURN)
			&& crate::win32::rename::composing(msg.hwnd)
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで IME に渡すキーを除いた `msg` を処理し、`pdf` の編集で消費した場合に真を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn input_message(&mut self, pdf: &Browser, msg: &wm::MSG) -> io::Result<bool> {
		// 非表示中や保存中には原稿と履歴の変更を受け付けない。
		if !pdf.editing.get() || self.saving() {
			return Ok(false);
		}
		// 他の画面のキー入力やマウス操作では編集内容を変えない。
		if !super::owns_input(pdf.frame.handle, msg.hwnd) {
			return Ok(false);
		}
		// 倍率や書式に使ったキーを本文へ重複配送しない。
		if self.viewport(msg)? {
			return Ok(true);
		}
		// サイズ指定用コンボの内部にある EDIT もサイズ欄として扱う。
		if msg.message == wm::WM_KEYDOWN
			&& super::owns_input(self.size_box, msg.hwnd)
			&& matches!(msg.wParam as u16, kb::VK_RETURN | kb::VK_ESCAPE)
		{
			self.typing_size = false;
			// SAFETY: 開いた候補一覧を閉じてから適用または取消を行います。
			unsafe {
				wm::SendMessageW(self.size_box, wm::CB_SHOWDROPDOWN, 0, 0);
			}
			// 手入力のポイント数は Enter でだけ検証して反映する。
			if msg.wParam == usize::from(kb::VK_RETURN) {
				self.accept_size()?
			} else {
				self.show_size()
			}
			// SAFETY: 直接入力中ならその欄に、他の場合は用紙に戻します。
			unsafe {
				// 直接入力中のフォーカスをサイズ欄に残さない。
				kb::SetFocus(if self.inline.is_some() {
					self.children[1]
				} else {
					self.canvas.handle
				});
			}
			return Ok(true);
		}
		// Ctrl+Y と Ctrl+Z は文字通知なら制御文字、キー通知なら仮想キーから履歴の方向を決める。
		let key = match msg.message {
			wm::WM_CHAR if matches!(msg.wParam, 25 | 26) => Some(msg.wParam == 25),
			// Ctrl の組合せだけを履歴操作として受け付ける。
			wm::WM_KEYDOWN if matches!(msg.wParam, 89 | 90) && super::control_pressed() => {
				Some(msg.wParam == 89)
			}
			_ => None,
		};
		// 文字通知とキー通知から共通の取り消し・やり直し処理へ進む。
		if let Some(redo) = key {
			// 未確定の変換文字列は IME 側の編集を優先する。
			if msg.hwnd == self.children[1] && crate::win32::rename::composing(msg.hwnd) {
				return Ok(false);
			}
			self.history(pdf, redo)?;
			return Ok(true);
		}
		// 選択した追記の移動を新規配置より先に処理する。
		if self.move_input(msg) {
			return Ok(true);
		}
		// 他の子をクリックしても用紙上の選択位置には使わない。
		if msg.hwnd == self.canvas.handle {
			match msg.message {
				wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK => {
					self.deselect();
					self.apply()?;
					// SAFETY: 編集画面内の用紙にキーボード操作を移します。
					unsafe {
						kb::SetFocus(self.canvas.handle);
					}
					let (px, py) = (msg.lParam as i16 as i32, (msg.lParam >> 16) as i16 as i32);
					// 用紙外のクリックは本文の位置に変換しない。
					if let Some((x, y)) = self.canvas.point(px, py) {
						// 追記の配置待ち、または既存行の再編集では入力欄を開く。
						if self.placing || msg.message == wm::WM_LBUTTONDBLCLK {
							self.edit_at(pdf, x, y)?;
						// 通常の一回押下では追記を選び、移動の起点だけを記録する。
						} else if let Some(i) = self.added_at(x, y) {
							self.chosen = Some(i);
							self.show_size();
							self.drag = Some((px, py));
							self.canvas.highlight(Some(bounds(&self.added[i])), false);
							self.canvas.ghost(&self.added[i].text);
							// SAFETY: この画面の用紙で押したボタンの解放を画面外でも受け取ります。
							unsafe {
								kb::SetCapture(self.canvas.handle);
							}
						}
					}
					return Ok(true);
				}
				_ => (),
			}
		}
		// キーを離したときに確定や取消を重ねて行わない。
		if msg.message == wm::WM_KEYDOWN {
			// 追記の配置待ちだけを取り消して編集画面は残す。
			if self.placing && msg.wParam == usize::from(kb::VK_ESCAPE) {
				self.adding(pdf, false);
				return Ok(true);
			}
			// 本文欄以外の Esc は画面側の処理に任せる。
			if msg.hwnd == self.children[1]
				&& matches!(msg.wParam as u16, kb::VK_ESCAPE | kb::VK_RETURN)
			{
				// Enter では入力を確定し、Esc では反映前の行を復元する。
				if msg.wParam == usize::from(kb::VK_RETURN) {
					self.apply()?
				} else {
					self.restore()?
				}
				// SAFETY: フォーカスを親の所有する用紙へ戻します。
				unsafe {
					kb::SetFocus(self.canvas.handle);
				}
				return Ok(true);
			}
		}
		Ok(false)
	}

	//------------------------------------------------------------------------------
	/** 親 frame に子を作り、編集開始まではボタン以外を非表示にします。 */
	//------------------------------------------------------------------------------
	pub(super) fn create(frame: &Frame, t: &Labels) -> io::Result<Self> {
		let button = |label, id| frame::child(frame, w!("BUTTON"), label, wm::WS_TABSTOP, id);
		let toggle = button(t.pdf_edit, EDIT)?;
		let children = [
			frame::child(
				frame,
				w!("LISTBOX"),
				"",
				wm::WS_TABSTOP
					| wm::WS_BORDER
					| wm::WS_VSCROLL
					| (wm::LBS_NOTIFY | wm::LBS_NOINTEGRALHEIGHT) as u32,
				LIST,
			)?,
			frame::child(
				frame,
				w!("EDIT"),
				"",
				wm::WS_BORDER | wm::WS_CLIPSIBLINGS | wm::WS_TABSTOP | wm::ES_AUTOHSCROLL as u32,
				FIELD,
			)?,
			button(t.pdf_apply, APPLY)?,
			button(t.pdf_undo, UNDO)?,
			button(t.pdf_save, SAVE)?,
			frame::child(frame, w!("STATIC"), t.pdf_hint, 0, HEADING)?,
		];
		let canvas = super::canvas::Canvas::create(frame)?;
		let bar = format::Bar::create(frame, t)?;
		let tools = [
			frame::child(
				frame,
				w!("BUTTON"),
				t.pdf_add,
				wm::WS_TABSTOP | (wm::BS_CHECKBOX | wm::BS_PUSHLIKE) as u32,
				ADD,
			)?,
			button(t.pdf_prev, PREV)?,
			frame::child(frame, w!("STATIC"), "", 0, 2317)?,
			button(t.pdf_next, NEXT)?,
		];
		let size_label = frame::child(frame, w!("STATIC"), t.pdf_size, 0, SIZE + 1)?;
		let size_box = frame::child(
			frame,
			w!("COMBOBOX"),
			"",
			wm::WS_TABSTOP | wm::WS_VSCROLL | (wm::CBS_DROPDOWN | wm::CBS_AUTOHSCROLL) as u32,
			SIZE,
		)?;
		// SAFETY: 文字列を同期呼び出し中にコンボへ複製し、入力長を制限します。
		unsafe {
			// ポイント数の選択番号と候補配列の添字を合わせる。
			for n in SIZES {
				wm::SendMessageW(
					size_box,
					wm::CB_ADDSTRING,
					0,
					wide(&n.to_string()).as_ptr() as isize,
				);
			}
			wm::SendMessageW(size_box, wm::CB_LIMITTEXT, 8, 0);
		}
		// 初回は原本を表示するため編集専用の子を全て隠す。
		for h in children
			.into_iter()
			.chain(tools)
			.chain(bar.controls)
			.chain([canvas.handle, size_box, size_label])
		{
			// SAFETY: 親が保持する子だけを隠します。
			unsafe {
				wm::ShowWindow(h, wm::SW_HIDE);
			}
		}
		Ok(Self {
			toggle,
			children,
			source: None,
			reader: None,
			writer: None,
			selected: None,
			changes: Changes::new(),
			saved: Changes::new(),
			undo: Vec::new(),
			next: 0,
			canvas,
			tools,
			size_box,
			size_label,
			bar,
			defaults: Style::default(),
			pending_style: None,
			default_size: 14.,
			proposed: None,
			typing_size: false,
			page: 1,
			placing: false,
			added: vec![],
			saved_added: vec![],
			draft: None,
			inline: None,
			home: (12, 0, 1),
			chosen: None,
			drag: None,
			redo: vec![],
		})
	}

	//------------------------------------------------------------------------------
	/** 親の幅と操作欄の上端から一覧と用紙を配置します。 */
	//------------------------------------------------------------------------------
	pub(super) fn layout(&mut self, width: i32, height: i32, px: i32) -> io::Result<()> {
		self.stop_drag();
		let [list, _, apply, undo, save, heading] = self.children;
		let side = (width / 3).min(42 * px).max((24 * px).min(width / 2));
		let w = (side - 2 * px).max(3);
		let line = px * 2;
		let bottom = (height - line).max(0);
		let edit = (bottom - 3 * px).max(0);
		place(heading, px, px / 2, w, line - px / 2)?;
		place(list, px, line, w, (edit - 3 * px).max(1))?;
		self.home = (px, edit, w);
		let available = (width - side - px).max(6);
		let size = (available / 6).clamp(1, 7 * px);
		let label_width = (available - 4 * size)
			.saturating_sub(5 * px)
			.clamp(0, 8 * px);
		place(self.size_label, side + 4 * size, px - 2, label_width, line)?;
		place(
			self.size_box,
			side + 4 * size + label_width,
			px / 2,
			(available - 4 * size - label_width).clamp(1, 6 * px),
			px * 18,
		)?;
		// 追記ボタンから次ページボタンまでを一列に収める。
		for (i, h) in self.tools.iter().enumerate() {
			place(
				*h,
				side + i as i32 * size,
				// ページ番号の文字位置を両隣のボタン内の文字に合わせる。
				if i == 2 { px - 2 } else { px / 2 },
				(size - 3).max(1),
				line,
			)?;
		}
		self.bar.layout(side, available, px)?;
		self.canvas.layout(
			side,
			6 * px,
			(width - side - px).max(1),
			(height - 6 * px).max(1),
		)?;
		self.position()?;
		// 反映と取り消しより保存を広くし、一覧下の幅を三分割する。
		for (h, x, len) in [(apply, 0, 3), (undo, 3, 3), (save, 6, 4)] {
			place(h, px + x * w / 10, bottom, (len * w / 10 - 3).max(1), line)?;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 非同期操作の完了と編集内容に応じて操作可否を再設定します。 */
	//------------------------------------------------------------------------------
	fn enable(&self) {
		self.show_size();
		let [list, field, apply, undo, save, _] = self.children;
		let idle = self.writer.is_none();
		let editable = idle && (self.selected.is_some() || self.draft.is_some());
		let pages = self.source.as_ref().map_or(&[][..], |s| s.pages.as_slice());
		// SAFETY: 親と同じスレッドで子の有効状態のみ切り替えます。
		unsafe {
			// 保存の進行とページ境界に応じて各ボタンや入力欄を制限する。
			for (h, on) in [
				(self.toggle, idle),
				(list, idle && self.next > 0),
				(
					self.tools[0],
					idle && pages
						.get(self.page as usize - 1)
						.is_some_and(Option::is_some),
				),
				(self.tools[1], idle && self.page > 1),
				(self.tools[3], idle && (self.page as usize) < pages.len()),
				(field, editable),
				(apply, editable),
				(undo, idle && !self.undo.is_empty()),
				(
					save,
					idle && (editable || !self.added.is_empty() || !self.changes.is_empty()),
				),
			] {
				kb::EnableWindow(h, i32::from(on));
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 表示対象の行が存在する間だけ元の本文または反映済みテキストを借ります。 */
	//------------------------------------------------------------------------------
	fn value(&self, i: usize) -> &str {
		self.changes.get(&i).map_or_else(
			|| self.source.as_ref().map_or("", |s| s.rows[i].text.as_str()),
			|change| change.text.as_str(),
		)
	}

	//------------------------------------------------------------------------------
	/** 一行の入力を取得します。終端は本文に含めません。 */
	//------------------------------------------------------------------------------
	fn input(&self) -> String {
		let field = self.children[1];
		// SAFETY: 同一スレッドの EDIT の現在長と終端の容量を用意します。
		unsafe {
			let mut buf = vec![0u16; wm::GetWindowTextLengthW(field) as usize + 1];
			let size = wm::GetWindowTextW(field, buf.as_mut_ptr(), buf.len() as i32);
			String::from_utf16_lossy(&buf[..size as usize])
		}
	}

	//------------------------------------------------------------------------------
	/** 変更を破棄する操作では入力中の未反映分も調べます。 */
	//------------------------------------------------------------------------------
	pub(super) fn dirty(&self) -> bool {
		self.changes != self.saved || self.saved_added != self.added || self.pending()
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで、追記の下書きか本文に未反映の文字・書式・サイズがあれば真を返します。入力は確定しません。 */
	//------------------------------------------------------------------------------
	fn pending(&self) -> bool {
		// 追記の再編集中は一覧の本文でなく、変更前の同じ追記と照合する。
		if let Some((index, a)) = &self.draft {
			a.text != self.input() || index.is_some_and(|i| self.added[i] != *a)
		} else {
			self.pending_style.is_some()
				|| self.proposed.is_some()
				|| self.selected.is_some_and(|i| self.value(i) != self.input())
		}
	}

	//------------------------------------------------------------------------------
	/** 実行中の保存は破棄せず UI ループで回収します。 */
	//------------------------------------------------------------------------------
	pub(super) fn saving(&self) -> bool {
		self.writer.is_some()
	}

	//------------------------------------------------------------------------------
	/** 指定行の短い見出しを表示します。置換ではリスト上の位置を保ちます。 */
	//------------------------------------------------------------------------------
	fn show_row(&self, i: usize, replace: bool) -> io::Result<()> {
		let list = self.children[0];
		let source = self.source.as_ref().ok_or(io::ErrorKind::InvalidData)?;
		// 原本から変更済みの行を一覧で識別できるようにする。
		let mark = if self.changes.contains_key(&i) {
			"*"
		} else {
			""
		};
		let label = format!("{}   {mark}{:.180}", source.rows[i].page, self.value(i));
		// SAFETY: LBS_SORT を付けず、同期呼び出し中だけ見出しのバッファを渡します。
		unsafe {
			// 元の見出しだけを取り除き、同じ位置へ挿入できるようにする。
			if replace {
				wm::SendMessageW(list, wm::LB_DELETESTRING, i, 0);
			}
			let index =
				wm::SendMessageW(list, wm::LB_INSERTSTRING, i, wide(&label).as_ptr() as isize);
			check(i32::from(index == i as isize))
		}
	}

	//------------------------------------------------------------------------------
	/** 登録済みの行 `i` を一覧と用紙で選び、反映済みの変更を含む本文を入力欄に表示します。未登録の位置は無視します。 */
	//------------------------------------------------------------------------------
	fn select(&mut self, i: usize) {
		// 分割登録がまだ到達していない行には移動しない。
		if i >= self.next {
			return;
		}
		// 現在の原稿に対応する用紙と選択範囲を先に同期する。
		if let Some(source) = &self.source {
			let (page, area) = (source.rows[i].page, self.row_area(i));
			self.navigate(page);
			self.canvas.highlight(area, true);
		}
		self.selected = Some(i);
		// SAFETY: 追加済みの行を同期選択します。
		unsafe {
			wm::SendMessageW(self.children[0], wm::LB_SETCURSEL, i, 0);
		}
		set(self.children[1], self.value(i));
		self.enable();
	}

	//------------------------------------------------------------------------------
	/** 一つの変更を戻し、反対方向の履歴に移します。選択位置も同じページへ戻します。 */
	//------------------------------------------------------------------------------
	fn history(&mut self, pdf: &Browser, redo: bool) -> io::Result<()> {
		self.deselect();
		self.adding(pdf, false);
		// 未確定の入力は直前の履歴より先に取り消せるようにする。
		if self.pending() {
			// 新しい入力を古いやり直し操作で上書きしない。
			if redo {
				return Ok(());
			}
			self.apply()?;
		// 変更していない入力欄は閉じるだけで以前の履歴を消費しない。
		} else if self.draft.is_some() || self.inline.is_some() {
			self.restore()?;
			return Ok(());
		}
		// 操作方向に対応する履歴が尽きたら原稿を保持する。
		let Some(step) = (if redo {
			self.redo.pop()
		} else {
			self.undo.pop()
		}) else {
			return Ok(());
		};
		self.canvas.highlight(None, false);
		// 直前の内容を復元すると同時に、今の内容へ戻すための操作を組み立てる。
		let inverse = match step {
			Before::New(i) => Before::Deleted(i, self.added.remove(i)),
			Before::Deleted(i, a) => {
				self.added.insert(i, a);
				self.chosen = Some(i);
				Before::New(i)
			}
			Before::Added(i, a) => {
				self.chosen = Some(i);
				Before::Added(i, std::mem::replace(&mut self.added[i], a))
			}
			Before::Text(i, old) => {
				// 変更済みの値に戻すか原本の値に戻すかで差分を復元する。
				let value = if let Some(text) = old {
					self.changes.insert(i, text)
				} else {
					self.changes.remove(&i)
				};
				self.show_row(i, true)?;
				self.select(i);
				Before::Text(i, value)
			}
		};
		// 逆操作を反対側の履歴に移して繰り返し往復できるようにする。
		if redo {
			self.undo.push(inverse)
		} else {
			self.redo.push(inverse)
		}
		// 復元した追記が選択された場合は所在ページと位置を明示する。
		if let Some(i) = self.chosen {
			self.navigate(self.added[i].page);
			self.canvas.highlight(Some(bounds(&self.added[i])), true);
		}
		self.canvas.update(false);
		self.enable();
		Ok(())
	}

	//------------------------------------------------------------------------------
	/**
	 * UI スレッドで本文または追記の入力を確定します。文字や書式が変わった場合だけ履歴を更新します。
	 * 既存の追記を空白だけにすると削除として記録します。表示更新に失敗しても反映済みの変更と履歴は残ります。
	 */
	//------------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "複数行の関数契約もタブで字下げするため"
	)]
	fn apply(&mut self) -> io::Result<()> {
		// 追記の下書きは一覧の本文行と別に確定する。
		if let Some((index, mut a)) = self.draft.take() {
			let text = self.input();
			// 空白だけの追記を新しい行として記録しない。
			if text.trim().is_empty() {
				// 既存の追記が空になった場合は取り消せる削除として記録する。
				if let Some(i) = index {
					self.redo.clear();
					self.undo.push(Before::Deleted(i, self.added.remove(i)));
					self.canvas.update(false);
				}
			// 文字列が同じでも文字サイズや書式を変更した追記は反映する。
			} else if text != a.text || index.is_some_and(|i| self.added[i] != a) {
				a.text = text;
				// 既存の追記は更新前の内容を保存し、新規の場合は挿入位置を記録する。
				if let Some(i) = index {
					self.redo.clear();
					self.undo
						.push(Before::Added(i, std::mem::replace(&mut self.added[i], a)));
				} else {
					self.added.push(a);
					self.redo.clear();
					self.undo.push(Before::New(self.added.len() - 1));
				}
				self.canvas.update(false);
			}
			self.canvas.highlight(None, false);
			return self.restore();
		}
		// 直接入力の終了後は同じ入力欄を一覧の下に戻す。
		if self.inline.take().is_some() {
			self.position()?;
		}
		// 本文の選択がないときは入力欄の内容を原稿に適用しない。
		let Some(i) = self.selected else {
			return Ok(());
		};
		let value = self.input();
		let style = self.style();
		self.pending_style = None;
		let size = self.proposed.take().or_else(|| self.changes.get(&i)?.size);
		let row = &self.source.as_ref().ok_or(io::ErrorKind::InvalidData)?.rows[i];
		let size = size.filter(|n| row.baseline.is_some_and(|(_, em)| (em - n).abs() > 0.001));
		// 原文と既定の書式に戻った行は差分から外す。
		let change = if row.text == value && size.is_none() && style == Style::default() {
			None
		} else {
			Some(Change {
				text: value,
				size,
				bold: style.bold,
				color: style.color,
			})
		};
		// 実質的に同じ内容の確定でやり直し履歴を消さない。
		if change.as_ref() == self.changes.get(&i) {
			return Ok(());
		}
		// 原文への復帰でも変更前の値を取り消し用に保持する。
		let old = if let Some(c) = change {
			self.changes.insert(i, c)
		} else {
			self.changes.remove(&i)
		};
		self.redo.clear();
		self.undo.push(Before::Text(i, old));
		self.canvas.update(false);
		self.show_row(i, true)?;
		self.select(i);
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで `pdf` の閲覧部と編集欄を切り替えます。読込開始や入力の確定に失敗した場合は切り替えません。 */
	//------------------------------------------------------------------------------
	fn toggle_panel(&mut self, pdf: &Browser) -> io::Result<()> {
		let t = pdf.labels;
		let show = !pdf.editing.get();
		// 読み込み中に再表示した場合は同じ要求を継続する。
		if show && self.source.is_none() && self.reader.is_none() {
			let path = pdf.path.clone();
			self.reader = Some(
				thread::Builder::new()
					.name("pdf-read".into())
					.spawn(move || document::load(&path))?,
			);
		}
		// 閲覧へ戻るときに未反映の本文を確定できなければ編集画面を維持する。
		if !show {
			self.apply()?;
			self.adding(pdf, false);
		}
		// 子の表示変更中に閲覧側の通知が届いても同じ表示状態を参照させる。
		pdf.editing.set(show);
		pdf.refresh();
		// 同じ切替ボタンに次に実行できる操作名を表示する。
		set(self.toggle, if show { t.pdf_done } else { t.pdf_edit });
		// 閲覧中のメッセージは読込結果を反映したままにする。
		if show {
			self.notice(pdf)
		}
		// 本文の一覧、用紙、書式欄をまとめて同じ表示状態に揃える。
		for h in self
			.children
			.into_iter()
			.chain(self.tools)
			.chain(self.bar.controls)
			.chain([self.canvas.handle, self.size_label, self.size_box])
		{
			// SAFETY: 親の所有する編集欄だけを表示または非表示にします。
			unsafe {
				// 表示に切り替えるだけで別の入力欄からフォーカスを奪わない。
				wm::ShowWindow(h, if show { wm::SW_SHOWNA } else { wm::SW_HIDE });
			}
		}
		self.enable();
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 編集対象がない場合は画像 PDF などの制限を明示します。 */
	//------------------------------------------------------------------------------
	fn notice(&self, pdf: &Browser) {
		let t = pdf.labels;
		// 読込中はまだ行がなくても空の原稿と案内しない。
		let text = if self.reader.is_some() {
			t.loading
		// 処理終了後に原稿を取得できていなければ読込失敗を知らせる。
		} else if self.source.is_none() {
			t.pdf_read_error
		// 原稿が読めても編集対象の行が表示されていない場合を区別する。
		} else if self.next == 0 {
			t.pdf_empty
		} else {
			t.pdf_original
		};
		set(pdf.status, text);
	}

	//------------------------------------------------------------------------------
	/** 原稿の読込が済み、前回の保存を回収していれば真を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn can_save(&self) -> bool {
		self.source.is_some() && !self.saving()
	}

	//------------------------------------------------------------------------------
	/**
	 * UI スレッドで入力を確定し、`pdf` の編集結果を新規の `target` に出力する作業を開始します。
	 * 開始できない場合も確定済みの変更は残ります。開始後の成否は `poll` で回収します。
	 */
	//------------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "複数行の関数契約もタブで字下げするため"
	)]
	pub(super) fn save(&mut self, pdf: &Browser, target: PathBuf) -> io::Result<()> {
		// 確定済みの宛先がある場合に限って選択解除と原稿への反映を行う。
		let source = self.source.clone().ok_or(io::ErrorKind::InvalidData)?;
		self.deselect();
		self.apply()?;
		let changes = self.changes.clone();
		let added = self.added.clone();
		self.writer = Some(
			thread::Builder::new()
				.name("pdf-save".into())
				.spawn(move || {
					document::save(&source, &changes, &added, &target)?;
					Ok(target)
				})?,
		);
		self.enable();
		set(pdf.status, pdf.labels.pdf_saving);
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** コントロールからの通知を受け取り、選択変更時には入力中の文字を保持します。 */
	//------------------------------------------------------------------------------
	pub(super) fn command(&mut self, pdf: &Browser, word: usize) -> io::Result<()> {
		// 保存結果の回収までは保存した版と画面の内容を一致させる。
		if self.saving() {
			return Ok(());
		}
		// 編集対象が切り替わる操作の前に移動中の追記を解除する。
		if matches!(word, EDIT | ADD | APPLY | PREV | NEXT | UNDO) || word & 0xffff == LIST {
			self.deselect();
		}
		// 閲覧中も利用できる編集開始ボタンを先に扱う。
		if word == EDIT {
			return self.toggle_panel(pdf);
		}
		// 非表示にした子から遅れて届いた通知では原稿を変えない。
		if !pdf.editing.get() {
			return Ok(());
		}
		// サイズ欄の候補選択と直接入力を異なる時点で確定する。
		if word & 0xffff == SIZE {
			match (word >> 16) as u32 {
				wm::CBN_SELCHANGE => {
					self.typing_size = false;
					// SAFETY: 候補を並べた順序は固定で、未選択なら候補範囲外となります。
					let index = unsafe { wm::SendMessageW(self.size_box, wm::CB_GETCURSEL, 0, 0) };
					// 候補の取得失敗や範囲外の番号では現在の文字高を保つ。
					if let Some(size) = SIZES.get(index as usize) {
						self.resize_text(f32::from(*size))?;
					}
				}
				wm::CBN_EDITCHANGE => self.typing_size = true,
				wm::CBN_KILLFOCUS if self.typing_size => {
					self.typing_size = false;
					self.accept_size()?;
				}
				_ => (),
			}
			return Ok(());
		}
		// ボタンは操作番号、コンボと行一覧は選択変更の通知番号も合わせて識別する。
		match word {
			format::OUT | format::IN | format::FIT => self.zoom(word)?,
			format::BOLD => self.format(Style {
				bold: !self.style().bold,
				..self.style()
			})?,
			n if n == format::COLOR | ((wm::CBN_SELCHANGE as usize) << 16) => {
				self.format(Style {
					color: self.bar.color(),
					..self.style()
				})?
			}
			n if n == LIST | ((wm::LBN_SELCHANGE as usize) << 16) => {
				// SAFETY: 同一 UI スレッドで一覧の現在位置を数値として取得します。
				let i = unsafe { wm::SendMessageW(self.children[0], wm::LB_GETCURSEL, 0, 0) };
				// 選択が存在する場合だけ現在の入力を確定して次の行に移る。
				if i >= 0 {
					self.apply()?;
					self.select(i as usize);
				}
			}
			APPLY => {
				self.apply()?;
				self.notice(pdf);
			}
			ADD => {
				self.apply()?;
				self.adding(pdf, !self.placing);
			}
			PREV | NEXT => {
				self.apply()?;
				self.adding(pdf, false);
				// 先頭で前ページを要求してもページ番号を桁あふれさせない。
				let page = if word == PREV {
					self.page.saturating_sub(1)
				} else {
					self.page + 1
				};
				// 用紙番号が読み込んだページの範囲にあるときだけ移動する。
				if page > 0
					&& self
						.source
						.as_ref()
						.is_some_and(|s| page as usize <= s.pages.len())
				{
					self.navigate(page);
				}
			}
			UNDO => self.history(pdf, false)?,
			_ => (),
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 完了済み作業だけを回収し、保存成功時は一覧更新用に保存先を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn poll(&mut self, pdf: &Browser) -> io::Result<Option<PathBuf>> {
		// SAFETY: 別の画面へ捕捉が移った場合に未確定の移動を破棄します。
		if self.drag.is_some() && unsafe { kb::GetCapture() != self.canvas.handle } {
			self.stop_drag();
		}
		// 完了済みの保存だけを一度回収し、成功した版を破棄確認の基準にする。
		if let Some(job) = self.writer.take_if(|job| job.is_finished()) {
			let result = job
				.join()
				.map_err(|_| io::ErrorKind::Other)
				.and_then(|v| v.map_err(|e| e.kind()));
			self.enable();
			// 失敗時は変更を未保存のまま残し、別名で再試行できる競合を区別する。
			match result {
				Ok(path) => {
					self.saved_added.clone_from(&self.added);
					self.saved.clone_from(&self.changes);
					set(pdf.status, &path.to_string_lossy());
					return Ok(Some(path));
				}
				Err(io::ErrorKind::AlreadyExists) => set(pdf.status, pdf.labels.pdf_exists),
				Err(_) => set(pdf.status, pdf.labels.pdf_write_error),
			}
		}
		// 読込終了を待たず、結果を受け取れる時点で用紙と一覧の準備を始める。
		if let Some(job) = self.reader.take_if(|job| job.is_finished()) {
			self.source = job.join().ok().and_then(Result::ok);
			self.canvas.update(true);
			self.page_info();
			// 編集を閉じた後に到着した結果で原本の状態欄を上書きしない。
			if pdf.editing.get() {
				self.notice(pdf)
			}
		}
		let end = self
			.source
			.as_ref()
			.map_or(0, |s| s.rows.len().min(self.next + 512));
		let first = self.next == 0;
		// 表示の応答を保つため一回の更新で追加する行を最大 512 件に制限する。
		while self.next < end {
			self.show_row(self.next, false)?;
			self.next += 1;
		}
		// 最初の行を追加できたときだけ既定の選択を決める。
		if first && self.next > 0 {
			// 先頭ページに本文がない場合は勝手に後ろのページへ移動しない。
			if self.source.as_ref().is_some_and(|s| s.rows[0].page == 1) {
				self.select(0);
			} else {
				self.enable();
			}
			// 最初の編集対象が表示された時点で空の原稿という案内を更新する。
			if pdf.editing.get() {
				self.notice(pdf)
			}
		}
		// 編集中で原稿が存在する間だけプレビューの結果を回収し、失敗を案内する。
		if pdf.editing.get()
			&& let Some(source) = &self.source
			&& self
				.canvas
				.poll(source, self.page, &self.changes, &self.added)
				.is_err()
		{
			set(pdf.status, pdf.labels.pdf_write_error);
		}
		Ok(None)
	}
}

//------------------------------------------------------------------------------
/** 印刷と閉じる通知を除く本文編集のボタン・入力欄通知を識別します。 */
//------------------------------------------------------------------------------
pub(super) fn handles(word: usize) -> bool {
	(EDIT..=format::COLOR).contains(&(word & 0xffff))
}

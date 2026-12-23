//------------------------------------------------------------------------------
/*!
 * - ファイル: viewport.rs
 * - 概要: 編集画像を原寸のまま保持して、表示倍率と表示位置だけを変更します。
 * - バージョン: 01.01.01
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

use super::{Editor, Point, RECT, Shot, client, fit, kb, wm};
use std::ptr;

/// 原寸表示へ切り替えるボタンです。
pub(super) const ACTUAL: usize = 8460;
/// 表示領域に合わせるボタンです。
pub(super) const FIT: usize = 8461;
/// 表示倍率を一段上げます。
pub(super) const IN: usize = 8462;
/// 表示倍率を一段下げます。
pub(super) const OUT: usize = 8463;

/// 各画像の表示状態。倍率を指定しなければ初回と同じ全体表示です。
#[derive(Default, Debug, Clone, Copy)]
pub(super) struct Viewport {
	/// 指定倍率。0 は全体表示です。
	scale: f64,
	/// 閲覧中に利用者が拡大・縮小を明示した場合だけ寸法を確定します。
	pub(super) resize_pending: bool,
	/// 拡大した画像の左上のキャンバス座標です。
	origin: Point,
	/// 中ボタンを押して移動している間だけ記録する前回位置です。
	pub(super) pan: Option<Point>,
}

impl Viewport {
	//------------------------------------------------------------------------------
	/** 寸法変更後の画像を原寸に戻し、拡大時の表示位置を維持します。 */
	//------------------------------------------------------------------------------
	pub(super) fn resized(&mut self, rect: RECT) {
		*self = Self {
			scale: 1.0,
			origin: (rect.left, rect.top),
			..Default::default()
		};
	}

	//------------------------------------------------------------------------------
	/** キャンバスより小さい方向は中央に、大きい方向は画像端からはみ出さないように表示します。 */
	//------------------------------------------------------------------------------
	pub(super) fn area(self, image: &Shot, client: RECT) -> RECT {
		// 倍率を固定していない間はウィンドウの寸法に自動で合わせる。
		if self.scale == 0.0 {
			return fit(image, client);
		}
		let axis = |length: i32, space: i32, start: i32| {
			let span = (f64::from(length) * self.scale).round().max(1.0) as i32;
			let extra = space - span;
			// 余白があれば中央に置き、はみ出すときは画像の端まで移動を許す。
			let origin = if extra >= 0 {
				extra / 2
			} else {
				start.clamp(extra, 0)
			};
			(origin, origin + span)
		};
		let (left, right) = axis(image.width, client.right, self.origin.0);
		let (top, bottom) = axis(image.height, client.bottom, self.origin.1);
		RECT {
			left,
			top,
			right,
			bottom,
		}
	}

	//------------------------------------------------------------------------------
	/** 現在の矩形 old で指した位置をできるだけ保ち、倍率を変更します。 */
	//------------------------------------------------------------------------------
	fn zoom(&mut self, image: &Shot, old: RECT, anchor: Point, id: usize) {
		// 全体表示では手動の倍率と移動量を同時にリセットする。
		if id == FIT {
			*self = Self::default();
			return;
		}
		// 自動表示から拡縮を始めるときは実際に表示中の幅を基準にする。
		let current = if self.scale == 0.0 {
			f64::from(old.right - old.left) / f64::from(image.width)
		} else {
			self.scale
		};
		let next = match id {
			IN => current * 1.25,
			OUT => current / 1.25,
			_ => 1.0,
		};
		self.scale = next.clamp(current.min(0.05), 16.0);
		let axis = |point: i32, start: i32, end: i32, span: i32| {
			let p = point.clamp(start, end);
			p - (f64::from(p - start) * f64::from(span) * self.scale / f64::from(end - start))
				.round() as i32
		};
		self.origin = (
			axis(anchor.0, old.left, old.right, image.width),
			axis(anchor.1, old.top, old.bottom, image.height),
		);
	}

	//------------------------------------------------------------------------------
	/** 画像の端を越える移動を蓄積しないよう、現在の描画位置から平行移動します。 */
	//------------------------------------------------------------------------------
	fn translate(&mut self, rect: RECT, delta: Point) {
		self.origin = (rect.left + delta.0, rect.top + delta.1);
	}
}

impl Editor {
	//------------------------------------------------------------------------------
	/** 描画中以外はマウス位置または中央を基準に表示倍率を変え、原寸の履歴は維持します。 */
	//------------------------------------------------------------------------------
	pub(super) fn zoom(&self, id: usize, point: Option<Point>) {
		let area = client(self.canvas);
		{
			let mut doc = self.active_mut();
			// 描画や画像変換の途中で座標の基準を変えない。
			if doc.drag.is_some() || doc.resizing() {
				return;
			}
			doc.viewport.resize_pending = !doc.editing && matches!(id, IN | OUT);
			let image = doc.image.clone();
			let rect = doc.viewport.area(&image, area);
			doc.viewport.zoom(
				&image,
				rect,
				point.unwrap_or((area.right / 2, area.bottom / 2)),
				id,
			);
		}
		self.refresh("");
	}

	//------------------------------------------------------------------------------
	/** Ctrl+ホイールで拡縮し、中ボタンのドラッグまたはホイールで拡大画像を移動します。 */
	//------------------------------------------------------------------------------
	pub(super) fn navigate(&self, msg: &wm::MSG) -> bool {
		let wheel = msg.message == wm::WM_MOUSEWHEEL;
		// ホイール以外はキャンバス上の移動操作に対象を絞る。
		if !wheel
			&& (msg.hwnd != self.canvas
				|| !matches!(
					msg.message,
					wm::WM_MBUTTONDOWN | wm::WM_MBUTTONUP | wm::WM_MOUSEMOVE
				)) {
			return false;
		}
		// 中ボタンで移動していないときのマウス移動は編集操作に任せる。
		if msg.message == wm::WM_MOUSEMOVE && self.active().viewport.pan.is_none() {
			return false;
		}
		// 注釈のドラッグ中は移動通知だけを描画側に渡し、倍率の変更を抑える。
		if self.active().drag.is_some() {
			return msg.message != wm::WM_MOUSEMOVE;
		}
		let mut point = windows_sys::Win32::Foundation::POINT {
			x: i32::from(msg.lParam as i16),
			y: i32::from((msg.lParam >> 16) as i16),
		};
		let area = client(self.canvas);
		// ホイールの位置は画面座標で届くので、画像上の基準点に換算する。
		let delta = if wheel {
			// SAFETY: 呼び出し元が所有するキャンバスと一件の座標を同期的に使用する。
			if unsafe { windows_sys::Win32::Graphics::Gdi::ScreenToClient(self.canvas, &mut point) }
				== 0
				|| !(0..area.right).contains(&point.x)
				|| !(0..area.bottom).contains(&point.y)
			{
				return false;
			}
			let amount = i32::from((msg.wParam >> 16) as i16);
			// Ctrl を押しているときはスクロールを倍率変更に切り替える。
			if msg.wParam & 8 != 0 {
				// 回転の向きに応じてポインターを基準に拡大または縮小する。
				self.zoom(if amount > 0 { IN } else { OUT }, Some((point.x, point.y)));
				return true;
			}
			// Shift を押しているときは横長の画像を左右に移動する。
			if msg.wParam & 4 != 0 {
				(amount, 0)
			} else {
				(0, amount)
			}
		} else {
			let pos = (point.x, point.y);
			match msg.message {
				wm::WM_MBUTTONDOWN => {
					// SAFETY: 同一スレッドの画像領域で捕捉し、ボタン解放または捕捉喪失で終える。
					unsafe {
						kb::SetCapture(self.canvas);
					}
					self.active_mut().viewport.pan = Some(pos);
					return true;
				}
				wm::WM_MBUTTONUP => {
					self.active_mut().viewport.pan = None;
					self.release();
					return true;
				}
				_ => {
					// 前回の位置がなければ最初の点を基準にし、画像は動かさない。
					let Some(last) = self.active_mut().viewport.pan.replace(pos) else {
						return false;
					};
					(pos.0 - last.0, pos.1 - last.1)
				}
			}
		};
		let mut doc = self.active_mut();
		let rect = doc.viewport.area(&doc.image, area);
		doc.viewport.translate(rect, delta);
		drop(doc);
		// SAFETY: 表示位置の更新だけを要求し、編集内容への参照は渡さない。
		unsafe {
			windows_sys::Win32::Graphics::Gdi::InvalidateRect(self.canvas, ptr::null(), 0);
		}
		true
	}
}

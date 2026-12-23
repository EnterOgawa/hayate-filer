//------------------------------------------------------------------------------
/*!
 * - ファイル: inline.rs
 * - 概要: 文字と吹き出しの本文をキャンバス上で直接編集します。
 * - バージョン: 01.07.01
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
use super::{
	Album, Editor, HWND, Point, RECT, Shot, Style, Tool, cc, child, client, frame, gdi, kb, keys,
	points, wide, wm,
};
use std::{collections::VecDeque, io, ptr, rc::Rc};
use windows_sys::core::w;

/// 標準の複数行入力欄です。キャンバスの子として画像と重ねます。
pub(super) const FIELD: usize = 8478;

/// 入力欄の変更だけを保持し、確定・取消で破棄する履歴です。
#[derive(Default)]
struct History {
	/// 変更前の本文を新しい順に末尾から取り出します。
	undo: VecDeque<(String, bool)>,
	/// 取り消した本文です。別の入力で破棄します。
	redo: VecDeque<(String, bool)>,
}

impl History {
	//------------------------------------------------------------------------------
	/** 新規入力時は直前の本文と太字指定を記録し、履歴移動時は逆方向に戻れるようにします。 */
	//------------------------------------------------------------------------------
	fn record(&mut self, previous: (String, bool), command: Option<usize>) {
		let target = match command {
			Some(super::UNDO) => {
				self.undo.pop_back();
				&mut self.redo
			}
			Some(super::REDO) => {
				self.redo.pop_back();
				&mut self.undo
			}
			_ => {
				self.redo.clear();
				&mut self.undo
			}
		};
		// 直近の入力を優先し、上限に達した側の古い履歴から捨てる。
		if target.len() >= 64 {
			target.pop_front();
		}
		target.push_back(previous);
	}

	//------------------------------------------------------------------------------
	/** 対象の履歴がない場合は何も取り出さず、入力欄の状態を保ちます。 */
	//------------------------------------------------------------------------------
	fn next(&self, command: usize) -> Option<&(String, bool)> {
		// 適用が成功するまでは指定された側の履歴を取り出さずに参照する。
		if command == super::UNDO {
			self.undo.back()
		} else {
			self.redo.back()
		}
	}
}

/// 空の本文を入力中に寸法を変更する一操作です。取消時は元の仮画像へ戻します。
struct Sizing {
	/// つかんだ角です。
	index: usize,
	/// 押下した原寸座標です。
	start: Point,
	/// 操作開始時点の下書きです。
	image: Rc<Shot>,
	/// 元の本体です。
	rect: RECT,
	/// 元の入力位置です。
	content: RECT,
	/// 自動サイズの場合は None です。
	requested: Option<Point>,
}

/// 確定するまでタブの履歴に含めない入力内容です。
pub(super) struct Draft {
	/// 通常の文字の場合だけ入力枠を画面に重ねます。
	pub(super) plain: bool,
	/// 本文を確定する前だけのサイズ変更です。
	sizing: Option<Sizing>,
	/// 編集中だけ文字を抜いた吹き出しを表示します。
	pub(super) image: Rc<Shot>,
	/// 確定時と同じ文字色・背景色を使います。
	pub(super) style: Style,
	/// 本文を配置する原寸座標です。
	rect: RECT,
	/// 確定時と同じ文字領域です。
	content: RECT,
	/// 新規配置時の幅と高さです。再編集時は既存の注釈から復元します。
	requested: Option<Point>,
	/// 新規時の指定位置です。既存の本文を直す場合は None です。
	at: Option<Point>,
	/// 入力欄に最後に反映した値です。
	value: String,
	/// 現在の本文以外の編集履歴です。
	history: History,
	/// 倍率に応じて入力欄に貸しているフォントです。
	font: gdi::HFONT,
	/// フォントを再生成する必要があるかの判定に使います。
	size: (u8, bool),
}

impl Draft {
	//------------------------------------------------------------------------------
	/** 通常の文字には入力中だけ枠を表示し、画像には書き込みません。 */
	//------------------------------------------------------------------------------
	pub(super) fn outline(&self) -> Option<RECT> {
		self.plain.then_some(self.rect)
	}

	//------------------------------------------------------------------------------
	/** 新規で本文が空の間に限り、画像上の四隅を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn grips(&self) -> Vec<Point> {
		// 本文の入力開始後は四隅の操作が文字選択を妨げないようにする。
		if self.at.is_some() && self.value.is_empty() {
			super::model::resize::corners(self.rect).to_vec()
		} else {
			Vec::new()
		}
	}

	//------------------------------------------------------------------------------
	/** 捕捉解除や取消で、入力履歴には触れずに押下前の下書きを復元します。 */
	//------------------------------------------------------------------------------
	pub(super) fn cancel_resize(&mut self) -> bool {
		// サイズ変更中でなければ取消をほかの操作に譲る。
		let Some(old) = self.sizing.take() else {
			return false;
		};
		self.image = old.image;
		self.rect = old.rect;
		self.content = old.content;
		self.at = Some((old.rect.left, old.rect.top));
		self.requested = old.requested;
		true
	}
}

impl Drop for Draft {
	//------------------------------------------------------------------------------
	/** 入力終了時に入力欄から外したフォント、または親子の破棄後に残ったフォントを返します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// 入力開始前に失敗して専用フォントがない場合は解放を省く。
		if !self.font.is_null() {
			// SAFETY: 入力欄での使用を終えた専用フォントの所有分です。
			unsafe {
				gdi::DeleteObject(self.font);
			}
		}
	}
}

//------------------------------------------------------------------------------
/** 所有するキャンバスの内側に入力欄を一つ作り、本文入力を始めるまで隠します。 */
//------------------------------------------------------------------------------
pub(super) fn create(owner: &frame::Frame, canvas: HWND) -> io::Result<()> {
	let field = frame::child_of(
		owner,
		canvas,
		w!("EDIT"),
		"",
		(wm::ES_MULTILINE | wm::ES_WANTRETURN | wm::ES_AUTOVSCROLL) as u32,
		FIELD,
	)?;
	// SAFETY: 同一スレッドで生成した入力欄に表示前の入力欄を隠します。
	unsafe {
		wm::ShowWindow(field, wm::SW_HIDE);
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 入力中の文字と背景に注釈の色を適用します。ブラシは OS が所有します。
 *
 * # Safety
 *
 * dc は WM_CTLCOLOREDIT の同期通知中に入力欄から借りている描画先に限ります。
 */
//------------------------------------------------------------------------------
pub(super) unsafe fn color(dc: gdi::HDC, style: Style) -> isize {
	let rgb = |[b, g, r, _]: [u8; 4]| u32::from_le_bytes([r, g, b, 0]);
	let background = rgb(style.fill_color);
	// SAFETY: 有効な描画先に色を設定し、通知への応答として共有ブラシを返します。
	unsafe {
		gdi::SetTextColor(dc, rgb(style.text_color));
		gdi::SetBkColor(dc, background);
		gdi::SetDCBrushColor(dc, background);
		gdi::GetStockObject(gdi::DC_BRUSH) as isize
	}
}

//------------------------------------------------------------------------------
/** 同じスレッドの入力欄から改行を含む本文を取得し、不完全な文字列は確定しません。 */
//------------------------------------------------------------------------------
fn read(field: HWND) -> io::Result<String> {
	// SAFETY: 長さを測って終端分を加えたバッファを用意し、実際に読み取れた長さだけを使います。
	unsafe {
		let len = wm::GetWindowTextLengthW(field);
		let mut text = vec![0u16; len as usize + 1];
		let count = wm::GetWindowTextW(field, text.as_mut_ptr(), len + 1);
		// 途中まで読み取った文字列で入力内容を上書きしない。
		if count != len {
			return Err(io::ErrorKind::InvalidData.into());
		}
		String::from_utf16(&text[..count as usize]).map_err(|_| io::ErrorKind::InvalidData.into())
	}
}

//------------------------------------------------------------------------------
/** 表示倍率に合わせて入力欄を本文に重ねる位置と文字の大きさを求めます。 */
//------------------------------------------------------------------------------
fn layout(album: &Album, area: RECT) -> Option<(RECT, u8)> {
	let draft = album.draft.as_ref()?;
	let doc = album.pages.get(album.current)?;
	let view = doc.viewport.area(&doc.image, area);
	let scale = f64::from(view.right - view.left) / f64::from(doc.image.width);
	let size = points(draft.style.width);
	let content = draft.content;
	let scaled = |x: i32| (scale * f64::from(x)).round() as i32;
	let pt = (f64::from(size) * scale).round().clamp(1.0, 255.0) as u8;
	// 右下の角丸を覆わない範囲でカーソル用の余白を残します。
	let left = view.left + scaled(content.left);
	let top = view.top + scaled(content.top);
	// 文字だけの入力欄では吹き出しの角丸用の余白を省く。
	if draft.plain {
		// 四隅のハンドルと白黒枠を避け、本文の編集に使える幅を確保します。
		return Some((
			RECT {
				left: left + 3,
				top: top + 3,
				right: (view.left + scaled(content.right) - 3).max(left + 7),
				bottom: (view.top + scaled(content.bottom) - 3)
					.max(top + 5 + ((i32::from(pt) * 4 + 1) / 3)),
			},
			pt,
		));
	}
	Some((
		RECT {
			left,
			top,
			right: (view.left + scaled((draft.rect.right - 9).max(content.right + 2)))
				.max(left + 4),
			bottom: (view.top + scaled((draft.rect.bottom - 9).max(content.bottom + 2)))
				.max(top + ((i32::from(pt) * 4 + 1) / 3) + 2),
		},
		pt,
	))
}

impl Editor {
	//------------------------------------------------------------------------------
	/** 本文 value と太字指定 bold で確定前の画像を差し替え、再配置します。測定に失敗しても元画像と履歴は維持します。 */
	//------------------------------------------------------------------------------
	fn preview_inline(
		&self,
		at: Option<Point>,
		value: String,
		requested: Option<Point>,
		bold: bool,
		history_command: Option<usize>,
	) -> io::Result<()> {
		// 日本語の変換中も候補の先頭が見えるよう、空の本文には全角四字分を確保します。
		let measured = if requested.is_none()
			&& at.is_some()
			&& !value.contains(['\r', '\n'])
			&& value.chars().count() < 4
		{
			"ああああ"
		} else {
			value.as_str()
		};
		let (image, rect, content) = self.active().input_preview(at, measured, requested, bold)?;
		// 太字だけを戻したときは本文を再設定せず、入力位置を保つ。
		if history_command.is_some()
			&& self
				.album
				.borrow()
				.draft
				.as_ref()
				.is_some_and(|d| d.value != value)
		{
			let field = child(self.canvas, FIELD);
			// SAFETY: 同じスレッドの標準入力欄へ、同期呼び出し中だけ終端付き本文を貸します。
			unsafe {
				// 履歴の本文を表示できなければ下書きと履歴を以前の状態に保つ。
				if wm::SetWindowTextW(field, wide(&value).as_ptr()) == 0 {
					return Err(io::Error::last_os_error());
				}
				wm::SendMessageW(field, cc::EM_SETSEL, value.encode_utf16().count(), -1);
			}
		}
		let mut album = self.album.borrow_mut();
		// 入力を続ける間は同じ下書きに更新前の本文と太字指定を記録する。
		if let Some(draft) = album.draft.as_mut() {
			draft.image = Rc::new(image);
			draft.rect = rect;
			draft.content = content;
			draft.history.record(
				(std::mem::replace(&mut draft.value, value), draft.style.bold),
				history_command,
			);
			draft.style.bold = bold;
		} else {
			let plain = album.pages[album.current].target_tool() == Tool::Text;
			let mut style = album.pages[album.current].style();
			// 単独の文字には選択したインク色を使い、入力欄の背景を別に決める。
			if plain {
				style.text_color = style.color;
				let [b, g, r, _] = style.color;
				// 明るいインクには暗い背景を使い、中間色のときは現在の配色を優先します。
				let brightness = u16::from(b) + 2 * u16::from(g) + u16::from(r);
				let dark = brightness > 540 || (super::theme::dark() && brightness > 270);
				// 暗い入力欄では共通の背景色を不透明な画像用の色に変換する。
				style.fill_color = if dark {
					let [_, b, g, r] = super::theme::BASE.to_be_bytes();
					[b, g, r, 255]
				} else {
					[255; 4]
				};
			}
			album.draft = Some(Draft {
				plain,
				sizing: None,
				image: Rc::new(image),
				style,
				rect,
				content,
				requested,
				at,
				value,
				history: History::default(),
				font: ptr::null_mut(),
				size: (0, false),
			});
		}
		drop(album);
		self.position_inline()?;
		// SAFETY: 親が描く吹き出しと文字入力欄を新しい範囲で更新します。
		unsafe {
			gdi::InvalidateRect(self.canvas, ptr::null(), 0);
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 指定寸法 requested があれば配置位置を保ち、キャンバス内で直接入力を開始します。準備に失敗した場合は元の表示に戻します。 */
	//------------------------------------------------------------------------------
	pub(super) fn begin_inline(
		&self,
		at: Option<Point>,
		value: &str,
		requested: Option<Point>,
	) -> io::Result<()> {
		let field = child(self.canvas, FIELD);
		// 右端や下端をクリックしても、新しい吹き出しの入力欄を画像内に収めます。
		let at = at.map(|(x, y)| {
			// ドラッグで決めた矩形の始点は自動調整で動かさない。
			if requested.is_some() {
				return (x, y);
			}
			let doc = self.active();
			let size = i32::from(points(doc.style().width));
			// 単独の文字は最低一行分を画像内に収める。
			if doc.target_tool() == Tool::Text {
				let line = super::bubble::line_height(points(doc.style().width)) + 8;
				return (
					x.min((doc.image.width - line).max(0)),
					y.min((doc.image.height - line).max(0)),
				);
			}
			(
				x.min((doc.image.width - 140.max(6 * size)).max(0)),
				y.min((doc.image.height - 46 - (size * 4 + 1) / 3).max(0)),
			)
		});
		let bold = self.active().style().bold;
		// 初回の描画や配置に失敗したら下書きを破棄し、元の画像に戻す。
		if let Err(error) = self.preview_inline(at, value.to_owned(), requested, bold, None) {
			self.finish_inline(false)?;
			return Err(error);
		}
		// SAFETY: 同じスレッドで所有する標準入力欄に同期呼び出し中だけ文字列を貸します。
		unsafe {
			// 初期値の設定に失敗したら入力を取り消し、設定時の原因を返す。
			if wm::SetWindowTextW(field, wide(value).as_ptr()) == 0 {
				let error = io::Error::last_os_error();
				self.finish_inline(false)?;
				return Err(error);
			}
			wm::ShowWindow(field, wm::SW_SHOWNA);
			kb::SetFocus(field);
			wm::SendMessageW(field, cc::EM_SETSEL, 0, -1);
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** フォントを表示倍率または太字指定が変わった場合だけ交換し、標準の変換中の文字列を保持します。 */
	//------------------------------------------------------------------------------
	fn position_inline(&self) -> io::Result<()> {
		let field = child(self.canvas, FIELD);
		// 入力欄を置ける下書きがなければ、フォントも作成しない。
		let Some((rect, pt)) = layout(&self.album.borrow(), client(self.canvas)) else {
			return Ok(());
		};
		let change = self
			.album
			.borrow()
			.draft
			.as_ref()
			.and_then(|d| (d.size != (pt, d.style.bold)).then_some(d.style.bold));
		// 倍率や太字の変化で表示に使うフォントが変わるときだけ作り直す。
		if let Some(bold) = change {
			let (font, _) = frame::make_font_weight(pt, bold)?;
			let old = {
				let mut a = self.album.borrow_mut();
				// 交換前に入力が終了した場合は新しいフォントをその場で回収する。
				let Some(d) = a.draft.as_mut() else {
					// SAFETY: 入力の終了により参照されなかった作成直後のフォントです。
					unsafe {
						gdi::DeleteObject(font);
					}
					return Ok(());
				};
				d.size = (pt, bold);
				std::mem::replace(&mut d.font, font)
			};
			// SAFETY: 入力欄での参照先を新しい専用フォントに切り替えてから旧フォントを返します。
			unsafe {
				wm::SendMessageW(field, wm::WM_SETFONT, font as usize, 0);
				// WM_SETFONT が左右の余白を再設定するので、必ず書体を選んだ後で解除します。
				wm::SendMessageW(
					field,
					cc::EM_SETMARGINS,
					(wm::EC_LEFTMARGIN | wm::EC_RIGHTMARGIN) as usize,
					0,
				);
				// 入力欄を新しいフォントに切り替えてから旧フォントの所有分を返す。
				if !old.is_null() {
					gdi::DeleteObject(old);
				}
			}
		}
		crate::win32::view::place(
			field,
			rect.left,
			rect.top,
			rect.right - rect.left,
			rect.bottom - rect.top,
		)?;
		// SAFETY: 入力中の改行でスクロールした標準入力欄を、拡張後のカーソル位置に追従させます。
		unsafe {
			let first = wm::SendMessageW(field, cc::EM_GETFIRSTVISIBLELINE, 0, 0);
			// 欄を広げた後は先頭の行から表示し、続けてカーソルを見える位置に戻す。
			if first > 0 {
				wm::SendMessageW(field, cc::EM_LINESCROLL, 0, -first);
			}
			wm::SendMessageW(field, cc::EM_SCROLLCARET, 0, 0);
			// キャンバスは子を描画対象から除外するため、移動前の文字を入力欄側でも消します。
			gdi::InvalidateRect(field, ptr::null(), 1);
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 確定時に一操作だけを履歴へ追加します。空欄と取消時は元画像を保持し、失敗時は入力を継続します。 */
	//------------------------------------------------------------------------------
	pub(super) fn finish_inline(&self, commit: bool) -> io::Result<()> {
		// 入力の終了通知が重なっても同じ本文を二度確定しない。
		let Some((at, requested, bold)) = self
			.album
			.borrow()
			.draft
			.as_ref()
			.map(|d| (d.at, d.requested, d.style.bold))
		else {
			return Ok(());
		};
		let field = child(self.canvas, FIELD);
		// 取消時は入力欄の読み取りを省いて元の画像に戻す。
		if commit {
			let value = read(field)?;
			// 空白だけの入力で新しい注釈を作ったり、既存の本文を消したりしない。
			if !value.trim().is_empty() {
				// 新規配置時だけ指定位置に追加し、再編集時は選択中の本文を更新する。
				if let Some(point) = at {
					self.active_mut()
						.place_text(point, value, requested, bold)?;
					// 吹き出しを置いた直後にそのまま先端を追加できるようにする。
					if self.active().target_tool() == Tool::Bubble {
						self.select(Tool::Select);
						self.adding_tips.set(true);
					}
				} else {
					self.active_mut().replace_text(value, bold)?;
				}
			}
		}
		// SAFETY: 非表示にし、フォントを既定値に切り替えてから専用の所有分を解放します。
		unsafe {
			wm::ShowWindow(field, wm::SW_HIDE);
			wm::SendMessageW(field, wm::WM_SETFONT, 0, 0);
			// 他の部品へ移ったフォーカスは入力終了時に奪わない。
			if kb::GetFocus() == field {
				kb::SetFocus(self.canvas);
			}
		}
		self.album.borrow_mut().draft = None;
		self.release();
		self.refresh("");
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 空の下書きの押下位置からサイズを再計算します。失敗時に確定済み画像は変更しません。 */
	//------------------------------------------------------------------------------
	fn size_blank(&self, point: Point) -> io::Result<()> {
		let (at, requested, bold) = {
			let album = self.album.borrow();
			// 入力終了後に届いた移動通知では新しい下書きを作らない。
			let Some(d) = album.draft.as_ref() else {
				return Ok(());
			};
			// 押下時の矩形が残っている間だけ大きさを計算し直す。
			let Some(old) = &d.sizing else { return Ok(()) };
			let delta = (point.0 - old.start.0, point.1 - old.start.1);
			let minimum = super::bubble::line_height(points(d.style.width)) + 8;
			let next =
				super::model::resize::resized_rect(old.rect, old.index, delta, &old.image, minimum);
			let r = next.unwrap_or(old.rect);
			// 変更できなければ自動調整を含む押下時の寸法指定を保つ。
			let requested = if next.is_some() {
				Some((r.right - r.left, r.bottom - r.top))
			} else {
				old.requested
			};
			// 画素単位で位置も寸法も同じなら画像の再生成を省く。
			if d.at == Some((r.left, r.top)) && d.requested == requested {
				return Ok(());
			}
			((r.left, r.top), requested, d.style.bold)
		};
		// 寸法が未指定の空欄には入力開始時と同じ全角四字分を確保する。
		let measured = if requested.is_some() {
			""
		} else {
			"ああああ"
		};
		let (image, rect, content) =
			self.active()
				.input_preview(Some(at), measured, requested, bold)?;
		// 画像と入力領域を一緒に更新し、終了した下書きを再作成しない。
		if let Some(d) = self.album.borrow_mut().draft.as_mut() {
			d.image = Rc::new(image);
			d.rect = rect;
			d.content = content;
			d.at = Some(at);
			d.requested = requested;
		}
		self.position_inline()?;
		// SAFETY: 同じスレッドのキャンバスだけを更新します。
		unsafe {
			gdi::InvalidateRect(self.canvas, ptr::null(), 0);
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 下書きのハンドル操作だけを消費します。確定や取消の後も入力欄のフォーカスを保ちます。 */
	//------------------------------------------------------------------------------
	fn sizing_input(&self, msg: &wm::MSG, field: HWND) -> io::Result<bool> {
		let dragging = self
			.album
			.borrow()
			.draft
			.as_ref()
			.is_some_and(|d| d.sizing.is_some());
		// 右クリックと Esc では本文を残し、進行中のサイズ変更だけを取り消す。
		if dragging
			&& (msg.message == wm::WM_RBUTTONDOWN
				|| (msg.message == wm::WM_KEYDOWN && msg.wParam == usize::from(kb::VK_ESCAPE)))
		{
			// 押下時の枠とプレビューを復元してからマウスの捕捉を解除する。
			if let Some(d) = self.album.borrow_mut().draft.as_mut() {
				d.cancel_resize();
			}
			self.release();
			self.position_inline()?;
			self.refresh("");
			return Ok(true);
		}
		// ドラッグ途中で入力が始まった場合はその時点の寸法を採用し、本文と仮画像を同期します。
		if dragging
			&& msg.hwnd == field
			&& matches!(
				msg.message,
				wm::WM_CHAR | wm::WM_KEYDOWN | wm::WM_IME_STARTCOMPOSITION
			) {
			// 文字入力が始まれば現在の寸法を採用してドラッグの記録を外す。
			if let Some(d) = self.album.borrow_mut().draft.as_mut() {
				d.sizing = None;
			}
			self.release();
			return Ok(false);
		}
		// 下書きのサイズ変更に使わない入力は通常の編集処理に渡す。
		if msg.hwnd != self.canvas
			|| !matches!(
				msg.message,
				wm::WM_LBUTTONDOWN | wm::WM_MOUSEMOVE | wm::WM_LBUTTONUP
			)
			|| (!dragging && msg.message != wm::WM_LBUTTONDOWN)
		{
			return Ok(false);
		}
		let pos = (
			i32::from(msg.lParam as i16),
			i32::from((msg.lParam >> 16) as i16),
		);
		let area = client(self.canvas);
		let (point, index) = {
			let album = self.album.borrow();
			let doc = &album.pages[album.current];
			let view = doc.viewport.area(&doc.image, area);
			// 原寸座標を求められなければ枠の変更を始めない。
			let Some(p) = super::map_point(&doc.image, view, pos, true) else {
				return Ok(false);
			};
			(p, super::grip_at(doc, area, pos, album.draft.as_ref()))
		};
		// 押下時だけハンドルを判定し、移動中は同じ角を操作する。
		if !dragging {
			// 四隅から外れた押下は入力欄やキャンバスの通常操作に任せる。
			let Some(index) = index else { return Ok(false) };
			// 変更通知が届く前の本文や IME の未確定文字も保護する。
			if !read(field)?.is_empty() || crate::win32::rename::composing(field) {
				return Ok(false);
			}
			// SAFETY: 同じ画面で所有する子だけを捕捉します。フォーカスは本文に残します。
			unsafe {
				kb::SetCapture(self.canvas);
				// 捕捉できなければ移動や解放を追跡できないため開始しない。
				if kb::GetCapture() != self.canvas {
					return Ok(true);
				}
			}
			// 取消時に戻せるよう、押下時の画像と枠を対にして保存する。
			if let Some(d) = self.album.borrow_mut().draft.as_mut() {
				d.sizing = Some(Sizing {
					index,
					start: point,
					image: d.image.clone(),
					rect: d.rect,
					content: d.content,
					requested: d.requested,
				});
			}
		} else {
			// 再描画に失敗しても以後のマウス入力を拘束しない。
			if let Err(error) = self.size_blank(point) {
				self.release();
				return Err(error);
			}
			// ボタンを離した位置で枠を確定し、捕捉を終了する。
			if msg.message == wm::WM_LBUTTONUP {
				// 捕捉解除の通知で確定済みの寸法が元に戻らないようにする。
				if let Some(d) = self.album.borrow_mut().draft.as_mut() {
					d.sizing = None;
				}
				self.release();
			}
		}
		Ok(true)
	}

	//------------------------------------------------------------------------------
	/** 文字入力と確定・取消を画像操作より先に扱います。IME 変換中は標準の入力欄に渡します。 */
	//------------------------------------------------------------------------------
	pub(super) fn inline_input(&self, msg: &wm::MSG) -> io::Result<bool> {
		let changed =
			msg.hwnd == self.frame.handle && msg.message == frame::COMMAND && msg.wParam == FIELD;
		// 入力終了後に届いた変更通知を消費し、別の操作に転用しない。
		if self.album.borrow().draft.is_none() {
			return Ok(changed);
		}
		let field = child(self.canvas, FIELD);
		// ハンドル操作を入力欄の外へのクリックとして確定しない。
		if self.sizing_input(msg, field)? {
			return Ok(true);
		}
		// 破棄ボタンの押下だけでは編集を終了せず、クリック成立時に入力欄を閉じます。
		if msg.hwnd == child(self.frame.handle, super::DISCARD) && msg.message == wm::WM_LBUTTONDOWN
		{
			return Ok(false);
		}
		// 破棄の確定時は本文を保存せず、画像の復元を親に任せる。
		if matches!(msg.message, frame::COMMAND | wm::WM_COMMAND) && msg.wParam == super::DISCARD {
			self.finish_inline(false)?;
			return Ok(false);
		}
		// 太字ボタンを押しても入力を確定せず、選択範囲を保ったまま同じ欄に戻します。
		if msg.hwnd == child(self.frame.handle, super::BOLD) && msg.message == wm::WM_LBUTTONDOWN {
			return Ok(false);
		}
		let toggle = super::command(msg) == Some(super::BOLD)
			&& (matches!(msg.message, frame::COMMAND | wm::WM_COMMAND)
				|| (msg.hwnd == field
					&& !crate::win32::rename::composing(field)
					&& msg.lParam & (1 << 30) == 0));
		// ボタンとキーのどちらでも、入力を続けたまま太字を変更する。
		if toggle {
			let current = self
				.album
				.borrow()
				.draft
				.as_ref()
				.map(|d| (d.at, d.requested, d.style.bold));
			// 下書きの位置と寸法は変えず、文字の太さをプレビューに反映する。
			if let Some((at, requested, bold)) = current {
				self.preview_inline(at, read(field)?, requested, !bold, None)?;
				// SAFETY: 同一スレッドの入力中の標準欄にフォーカスを戻します。
				unsafe {
					kb::SetFocus(field);
				}
				self.refresh("");
			}
			return Ok(true);
		}
		// 入力欄で変換中のキーを本文の取り消しややり直しに使わない。
		let history = if msg.hwnd == field
			&& matches!(msg.message, wm::WM_KEYDOWN | wm::WM_CHAR)
			&& !crate::win32::rename::composing(field)
		{
			super::command(msg).filter(|id| matches!(*id, super::UNDO | super::REDO))
		} else {
			None
		};
		// 変更通知と履歴操作はどちらも現在の入力に合わせてから処理する。
		if changed || history.is_some() {
			// 入力直後にキーが続いた場合は、未処理の変更通知より先に現在値を履歴に反映します。
			let value = read(field)?;
			let pending = self
				.album
				.borrow()
				.draft
				.as_ref()
				.filter(|d| d.value != value)
				.map(|d| (d.at, d.requested, d.style.bold));
			// まだ反映していない入力だけを履歴に追加し、重複を防ぐ。
			if let Some((at, requested, bold)) = pending {
				self.preview_inline(at, value, requested, bold, None)?;
			}
			// 本文の履歴操作を画像全体の取り消しと分ける。
			if let Some(command) = history {
				let next = self
					.album
					.borrow()
					.draft
					.as_ref()
					.and_then(|d| Some((d.at, d.requested, d.history.next(command)?.clone())));
				// 対応する履歴があるときだけ本文と太字指定を一緒に戻す。
				if let Some((at, requested, (text, bold))) = next {
					self.preview_inline(at, text, requested, bold, Some(command))?;
					self.refresh("");
				}
			}
			return Ok(true);
		}
		// 入力欄宛ての文字やキーを画像編集の操作に流さない。
		if msg.hwnd == field {
			// IME の候補確定や取消が終わるまで入力欄の操作を優先する。
			if msg.message == wm::WM_KEYDOWN && !crate::win32::rename::composing(field) {
				let key = keys::pressed(msg.wParam);
				match key.code {
					kb::VK_ESCAPE => {
						self.finish_inline(false)?;
						return Ok(true);
					}
					kb::VK_RETURN if key.ctrl => {
						self.finish_inline(true)?;
						return Ok(true);
					}
					kb::VK_A if key.ctrl => {
						// SAFETY: 標準入力欄の選択範囲を同期変更します。
						unsafe {
							wm::SendMessageW(field, cc::EM_SETSEL, 0, -1);
						}
						return Ok(true);
					}
					kb::VK_S | kb::VK_TAB if key.ctrl => {
						self.finish_inline(true)?;
						return Ok(false);
					}
					_ => {}
				}
			}
			// SAFETY: 現在の入力欄を宛先とするキュー上のメッセージを一度だけ配送します。
			unsafe {
				wm::TranslateMessage(msg);
				wm::DispatchMessageW(msg);
			}
			return Ok(true);
		}
		// 画面の大きさに合わせて画像上の入力位置を調整する。
		if msg.message == frame::RESIZE {
			self.position_inline()?;
		// 入力欄外の押下では位置に応じて本文確定後の操作も受け付ける。
		} else if msg.message == wm::WM_LBUTTONDOWN {
			// 本文欄の外側の余白から、同じ押下で先端を引き出せるようにします。
			if msg.hwnd == self.canvas {
				let pos = (
					i32::from(msg.lParam as i16),
					i32::from((msg.lParam >> 16) as i16),
				);
				let area = client(self.canvas);
				let album = self.album.borrow();
				let doc = &album.pages[album.current];
				// 表示倍率を考慮して、下書きの枠内を押したか判定する。
				if let Some(draft) = album.draft.as_ref()
					&& let Some((x, y)) = super::map_point(
						&doc.image,
						doc.viewport.area(&doc.image, area),
						pos,
						false,
					)
					&& (draft.rect.left..draft.rect.right).contains(&x)
					&& (draft.rect.top..draft.rect.bottom).contains(&y)
				{
					// 文字だけの枠では余白を押しても先端の追加に移らない。
					if draft.plain {
						return Ok(true);
					}
					drop(album);
					// 本文のある吹き出しは配置を確定し、その押下から先端を伸ばす。
					if !read(field)?.trim().is_empty() {
						self.finish_inline(true)?;
						self.adding_tips.set(true);
						return Ok(false);
					}
					return Ok(true);
				}
			}
			self.finish_inline(true)?;
			return Ok(msg.hwnd == self.canvas);
		// 道具を切り替える前に本文を確定し、子の変更通知では入力を続ける。
		} else if matches!(msg.message, frame::COMMAND | wm::WM_COMMAND)
			&& msg.wParam <= 0xffff
			&& msg.wParam != super::CANVAS
		{
			self.finish_inline(true)?;
		// 入力中は画像の移動や拡縮で本文の位置がずれないようにする。
		} else if matches!(msg.message, wm::WM_MBUTTONDOWN | wm::WM_MOUSEWHEEL) {
			return Ok(true);
		}
		Ok(false)
	}
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: canvas.rs
 * - 概要: PDF の編集ページを非同期で描画し、用紙と入力欄の座標を変換します。
 * - バージョン: 01.03.01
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
	Frame,
	bitmap::{self, Bitmap},
	document::{self, Addition, Changes, Source},
	frame, place, theme, wide,
};
use std::{
	cell::RefCell,
	io, ptr,
	rc::Rc,
	sync::Arc,
	thread::{self, JoinHandle},
};
use windows_sys::{
	Win32::{
		Foundation::{HWND, RECT},
		Graphics::Gdi as gdi,
		System::SystemServices::SS_NOTIFY,
		UI::{Shell, WindowsAndMessaging as wm},
	},
	core::w,
};

/// 編集ページの描画領域です。
const CANVAS: usize = 2314;

/// 同じ UI スレッドで描画時だけ借りる表示内容です。
struct Picture {
	/// 上から並ぶ画素列です。
	image: Option<Bitmap>,
	/// 用紙の幅と高さです。
	paper: (f32, f32),
	/// 表示領域の幅と高さ（画素）です。
	view: (i32, i32),
	/// 幅合わせを 100 とする表示倍率（パーセント）です。
	zoom_percent: i32,
	/// 左端と上端からのスクロール量（画素）です。
	scroll: (i32, i32),
	/// 同じ行を連続で拡縮するときに保持する、用紙上の基点と最初の画面上の位置です。
	anchor: Option<((f32, f32), (i32, i32))>,
	/// 選択された本文の位置です。
	outline: Option<[f32; 4]>,
	/// ドラッグする行の文字列です。用紙の画像自体は変更しません。
	ghost: Vec<u16>,
}

impl Default for Picture {
	//------------------------------------------------------------------------------
	/** ページが届く前の幅合わせ表示を作ります。 */
	//------------------------------------------------------------------------------
	fn default() -> Self {
		Self {
			image: None,
			paper: (0.0, 0.0),
			view: (0, 0),
			zoom_percent: 100,
			scroll: (0, 0),
			anchor: None,
			outline: None,
			ghost: Vec::new(),
		}
	}
}

impl Picture {
	//------------------------------------------------------------------------------
	/** 幅合わせと現在の表示倍率から、用紙一ポイントに対応する画素数を返します。 */
	//------------------------------------------------------------------------------
	fn scale(&self) -> f32 {
		self.view.0.max(1) as f32 / self.paper.0.max(1.0) * (self.zoom_percent as f32 / 100.0)
	}

	//------------------------------------------------------------------------------
	/** 倍率を反映した用紙の幅と高さを画素単位で返します。 */
	//------------------------------------------------------------------------------
	fn paper_size(&self) -> (i32, i32) {
		let scale = self.scale();
		(
			(self.paper.0 * scale).round() as i32,
			(self.paper.1 * scale).round() as i32,
		)
	}

	//------------------------------------------------------------------------------
	/** 中央寄せとスクロールを反映した用紙の左上を画素単位で返します。 */
	//------------------------------------------------------------------------------
	fn paper_origin(&self) -> (i32, i32) {
		let (width, height) = self.paper_size();
		(
			(self.view.0 - width).max(0) / 2 - self.scroll.0,
			(self.view.1 - height).max(0) / 2 - self.scroll.1,
		)
	}

	//------------------------------------------------------------------------------
	/** `dx` と `dy` の画素数だけスクロールし、表示領域を用紙の端までに収めます。表示領域に収まる方向のスクロール量はゼロになります。 */
	//------------------------------------------------------------------------------
	fn scroll_by(&mut self, dx: i32, dy: i32) {
		self.anchor = None;
		let (width, height) = self.paper_size();
		self.scroll.0 = self
			.scroll
			.0
			.saturating_add(dx)
			.clamp(0, (width - self.view.0).max(0));
		self.scroll.1 = self
			.scroll
			.1
			.saturating_add(dy)
			.clamp(0, (height - self.view.1).max(0));
	}

	//------------------------------------------------------------------------------
	/** `x` と `y` の画素位置を用紙のポイントへ変換します。欄外の値も変換します。 */
	//------------------------------------------------------------------------------
	fn paper_point(&self, x: i32, y: i32) -> (f32, f32) {
		let (left, top) = self.paper_origin();
		let scale = self.scale();
		(
			(x as f32 - left as f32) / scale,
			(y as f32 - top as f32) / scale,
		)
	}

	//------------------------------------------------------------------------------
	/** `percent` を 50～400% に収め、選択範囲か表示領域の中央を基点に倍率を更新します。`focus` は用紙上の左・上・右・下の順のポイントです。欄外の選択は表示中央へ移します。倍率が変わった場合に真を返します。画像や編集内容は変更しません。 */
	//------------------------------------------------------------------------------
	fn zoom(&mut self, percent: i32, focus: Option<[f32; 4]>) -> bool {
		let percent = percent.clamp(50, 400);
		// 上限または下限で操作を繰り返しても表示位置を動かしません。
		if percent == self.zoom_percent {
			return false;
		}
		let center = (self.view.0 / 2, self.view.1 / 2);
		let at = focus.map_or_else(
			|| self.paper_point(center.0, center.1),
			|[left, top, right, bottom]| ((left + right) * 0.5, (top + bottom) * 0.5),
		);
		let old = self.rect([at.0, at.1, at.0, at.1]);
		// 縮小時に用紙が表示領域より小さくなると、スクロールだけでは元の位置を維持できません。
		let anchor = if let Some((_, pixel)) = self.anchor.filter(|(point, _)| *point == at) {
			pixel
		// 新しい基点が見えていれば拡縮前と同じ画面位置に固定する。
		} else if (0..self.view.0).contains(&old.left) && (0..self.view.1).contains(&old.top) {
			(old.left, old.top)
		} else {
			center
		};
		self.zoom_percent = percent;
		let new = self.rect([at.0, at.1, at.0, at.1]);
		self.scroll_by(
			new.left.saturating_sub(anchor.0),
			new.top.saturating_sub(anchor.1),
		);
		self.anchor = focus.map(|_| (at, anchor));
		true
	}

	//------------------------------------------------------------------------------
	/** 現在の表示倍率のまま、横は用紙中央、縦は用紙上端を表示します。 */
	//------------------------------------------------------------------------------
	fn reset_scroll(&mut self) {
		self.scroll = ((self.paper_size().0 - self.view.0).max(0) / 2, 0);
	}

	//------------------------------------------------------------------------------
	/** `area` の用紙上の矩形が欄外にはみ出す方向だけ、枠が見えるまで移動します。 */
	//------------------------------------------------------------------------------
	fn reveal(&mut self, area: [f32; 4]) {
		let r = self.rect(area);
		let delta = |start: i32, end: i32, span: i32| {
			// 見えている方向のスクロール量は維持します。
			if start < 0 || end > span {
				start.saturating_sub(span / 3)
			} else {
				0
			}
		};
		self.scroll_by(
			delta(r.left, r.right, self.view.0),
			delta(r.top, r.bottom, self.view.1),
		);
	}

	//------------------------------------------------------------------------------
	/** 表示時の用紙幅に応じた描画要求幅を返します。実際の描画は両辺 4096 画素以内です。 */
	//------------------------------------------------------------------------------
	fn render_width(&self) -> u32 {
		self.paper_size().0.saturating_mul(2).clamp(1200, 4096) as u32
	}

	//------------------------------------------------------------------------------
	/** ページ上の矩形をスクロール後のクライアント座標へ変換します。 */
	//------------------------------------------------------------------------------
	fn rect(&self, [l, t, r, b]: [f32; 4]) -> RECT {
		let (left, top) = self.paper_origin();
		let scale = self.scale();
		let screen = |n: f32, origin: i32| ((n * scale).round() as i32).saturating_add(origin);
		RECT {
			left: screen(l, left),
			top: screen(t, top),
			right: screen(r, left),
			bottom: screen(b, top),
		}
	}

	//------------------------------------------------------------------------------
	/** 枠線を含めた再描画対象をクライアント座標で返します。 */
	//------------------------------------------------------------------------------
	fn damage(&self, area: [f32; 4]) -> RECT {
		let r = self.rect(area);
		RECT {
			left: r.left.saturating_sub(2),
			top: r.top.saturating_sub(2),
			right: r.right.saturating_add(2),
			bottom: r.bottom.saturating_add(2),
		}
	}

	//------------------------------------------------------------------------------
	/** 更新領域の背景、用紙、移動中の表示を画面外で合成し、一度の転送で表示します。 */
	//------------------------------------------------------------------------------
	fn present(&self, dc: gdi::HDC, dirty: RECT) {
		let width = dirty.right - dirty.left;
		let height = dirty.bottom - dirty.top;
		// 無効領域が空の通知では合成用ビットマップを確保しない。
		if width <= 0 || height <= 0 {
			return;
		}
		// SAFETY: BeginPaint の DC と互換の一時描画先をこの呼び出し内で所有します。
		// ビットマップを選択解除し、作成できたハンドルだけを解放します。
		unsafe {
			let buffer = gdi::CreateCompatibleDC(dc);
			// メモリー DC がなければ直接描画で更新を完了する。
			if buffer.is_null() {
				self.paint(dc);
				return;
			}
			let bitmap = gdi::CreateCompatibleBitmap(dc, width, height);
			let mut copied = false;
			// 確保できた領域だけを一時描画に使い、最後にビットマップを解放する。
			if !bitmap.is_null() {
				let previous = gdi::SelectObject(buffer, bitmap);
				// 元の選択を復元できる場合だけ一時 DC に描く。
				if !previous.is_null() {
					// 無効領域の左上を原点に合わせ、ページ全体と同じ座標で描画する。
					if gdi::SetViewportOrgEx(buffer, -dirty.left, -dirty.top, ptr::null_mut()) != 0
					{
						self.paint(buffer);
						copied = gdi::BitBlt(
							dc,
							dirty.left,
							dirty.top,
							width,
							height,
							buffer,
							dirty.left,
							dirty.top,
							gdi::SRCCOPY,
						) != 0;
					}
					gdi::SelectObject(buffer, previous);
				}
				gdi::DeleteObject(bitmap);
			}
			gdi::DeleteDC(buffer);
			// 一時描画や転送に失敗しても更新範囲を空白のまま残さない。
			if !copied {
				self.paint(dc);
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 指定した DC の表示範囲にページを描き、画面だけに編集位置を表示します。 */
	//------------------------------------------------------------------------------
	fn paint(&self, dc: gdi::HDC) {
		let (width, height) = self.view;
		// SAFETY: 呼び出し元が保持する描画先だけを使用し、画素・矩形の借用は同期呼び出し内に限定します。
		unsafe {
			// 用紙の外だけ共通テーマに合わせて背景を塗る。
			let background = if theme::dark() { theme::BASE } else { 0xe0e0e0 };
			gdi::SetDCBrushColor(dc, background);
			let brush = gdi::GetStockObject(gdi::DC_BRUSH);
			gdi::FillRect(
				dc,
				&RECT {
					left: 0,
					top: 0,
					right: width,
					bottom: height,
				},
				brush,
			);
			// ページを待つ間は前のページの選択枠を描かない。
			let Some(image) = &self.image else { return };
			let info = gdi::BITMAPINFO {
				bmiHeader: gdi::BITMAPINFOHEADER {
					biSize: size_of::<gdi::BITMAPINFOHEADER>() as u32,
					biWidth: image.width,
					biHeight: -image.height,
					biPlanes: 1,
					biBitCount: 32,
					biCompression: gdi::BI_RGB,
					..Default::default()
				},
				..Default::default()
			};
			gdi::SetStretchBltMode(dc, gdi::HALFTONE);
			gdi::SetBrushOrgEx(dc, 0, 0, ptr::null_mut());
			let (left, top) = self.paper_origin();
			let (paper_width, paper_height) = self.paper_size();
			gdi::StretchDIBits(
				dc,
				left,
				top,
				paper_width,
				paper_height,
				0,
				0,
				image.width,
				image.height,
				image.pixels.as_ptr().cast(),
				&info,
				gdi::DIB_RGB_COLORS,
				gdi::SRCCOPY,
			);
			// 選択位置が定まっていれば用紙の上に範囲を重ねる。
			if let Some(area) = self.outline {
				let r = self.rect(area);
				// 追記の移動中だけ文字を枠の候補位置に仮表示する。
				if !self.ghost.is_empty() {
					let points = ((r.bottom - r.top) as f32 * 0.6).clamp(6., 96.) as u8;
					// 仮表示用の書体を作れない場合も移動先の枠は描く。
					if let Ok((font, _)) = frame::make_font(points) {
						let saved = gdi::SaveDC(dc);
						// 元の描画設定を復元できる場合だけ一時書体に切り替える。
						if saved != 0 {
							gdi::SelectObject(dc, font);
							gdi::SetTextColor(dc, 0x83380a);
							gdi::SetBkColor(dc, 0xfff4e6);
							gdi::ExtTextOutW(
								dc,
								r.left,
								r.top,
								gdi::ETO_CLIPPED | gdi::ETO_OPAQUE,
								&r,
								self.ghost.as_ptr(),
								self.ghost.len().min(8192) as u32,
								ptr::null(),
							);
							gdi::RestoreDC(dc, saved);
						}
						gdi::DeleteObject(font);
					}
				}
				gdi::SetDCBrushColor(dc, 0xd68324);
				gdi::FrameRect(dc, &self.damage(area), brush);
			}
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 用紙の再描画と破棄を処理します。背景消去では 1、描画では 0、それ以外では後続処理の結果を返します。
 *
 * # Safety
 *
 * `h` の作成スレッドで登録済みの `id` と、`msg` に対応する `word`、`param` を渡してください。
 * `WM_PRINTCLIENT` の非ゼロの `word` は同期描画中に使用できる DC とします。
 * `data` は登録時に `Rc::into_raw` で移した `RefCell<Picture>` の所有参照一つです。
 * `WM_NCDESTROY` で一度だけ回収するまで、登録値とその参照を有効に保ってください。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn procedure(
	h: HWND,
	msg: u32,
	word: usize,
	param: isize,
	id: usize,
	data: usize,
) -> isize {
	let raw = data as *const RefCell<Picture>;
	// 画素の更新中に再入した描画は見送り、更新後の再描画で反映する。
	match msg {
		wm::WM_ERASEBKGND => return 1,
		wm::WM_PRINTCLIENT if word != 0 => {
			// SAFETY: 登録時の所有参照は破棄通知まで有効。送信者が同期中だけ DC を貸す。
			if let Ok(picture) = unsafe { &*raw }.try_borrow() {
				picture.paint(word as gdi::HDC);
			}
			return 0;
		}
		wm::WM_PAINT => {
			let mut ps = gdi::PAINTSTRUCT::default();
			// SAFETY: 同期描画中の子と専用の出力領域を渡す。再入前に登録済みの描画対象を参照する。
			let picture = unsafe { &*raw };
			// SAFETY: この子の描画通知に対し、同じスレッドで EndPaint まで領域を保持する。
			let dc = unsafe { gdi::BeginPaint(h, &mut ps) };
			// 描画先の取得に失敗した場合も、所有する描画通知はここで終える。
			if !dc.is_null()
				&& let Ok(picture) = picture.try_borrow()
			{
				picture.present(dc, ps.rcPaint);
			}
			// SAFETY: 直前の BeginPaint と同じ HWND、描画構造体の組を一度だけ返す。
			unsafe { gdi::EndPaint(h, &ps) };
			return 0;
		}
		wm::WM_NCDESTROY => {
			// SAFETY: 登録時と同じ子、関数、番号を外し、移譲済みの所有参照一つだけを回収する。
			unsafe {
				Shell::RemoveWindowSubclass(h, Some(procedure), id);
				drop(Rc::from_raw(raw));
			}
		}
		_ => (),
	}
	// SAFETY: 登録中の呼び出し引数をそのまま次の処理に渡し、復帰後は子の状態を読まない。
	unsafe { Shell::DefSubclassProc(h, msg, word, param) }
}

/// ページの描画要求を一つずつ処理し、操作後に届いた古い画素を破棄します。
pub(super) struct Canvas {
	/// 親と同じスレッドが所有する描画用の子です。
	pub(super) handle: HWND,
	/// 現在表示している一ページの情報です。
	picture: Rc<RefCell<Picture>>,
	/// 編集を反映するたびに更新する世代です。
	generation: u64,
	/// 次の描画が必要なときに真です。
	pending: bool,
	/// 処理中の世代と画像を返す作業スレッドです。
	worker: Option<(u64, JoinHandle<io::Result<Bitmap>>)>,
	/// 最後に作業スレッドへ指定した画像幅（画素）です。
	render_width: u32,
	/// 親内での描画領域の左上です。
	origin: (i32, i32),
	/// ページ上の入力欄だけが借りるフォントです。
	input_font: gdi::HFONT,
}

impl Drop for Canvas {
	//------------------------------------------------------------------------------
	/** 親フレームの破棄で入力欄が閉じられた後に専用のフォントを解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// 直接編集を使わなかった画面では専用のフォントを作っていない。
		if !self.input_font.is_null() {
			// SAFETY: この表示領域が作成したフォントだけを一度解放します。
			unsafe {
				gdi::DeleteObject(self.input_font);
			}
		}
	}
}

//------------------------------------------------------------------------------
/** 標準 PDF 書体と Windows の代表的な書体の対応を求めます。 */
//------------------------------------------------------------------------------
fn face(name: &str) -> &str {
	let name = name.rsplit('+').next().unwrap_or_default();
	// 書体名のない行と埋め込み代替書体には日本語対応の等幅書体を使う。
	if name.is_empty() || name.contains("MSGothic") || name.contains("Hayate") {
		return "MS Gothic";
	}
	// 欧文サンセリフの標準書体を Windows の対応名に揃える。
	if name.contains("Helvetica") || name.contains("Arial") {
		return "Arial";
	}
	// Times 系の字形と幅を近いセリフ体で表示する。
	if name.contains("Times") {
		return "Times New Roman";
	}
	// Courier 系の入力は等幅を保つ。
	if name.contains("Courier") {
		return "Courier New";
	}
	// 日本語の明朝体をゴシック体に置き換えない。
	if name.contains("Mincho") {
		return "MS Mincho";
	}
	// 英字の書体名から日本語版のメイリオを選ぶ。
	if name.contains("Meiryo") {
		return "Meiryo";
	}
	// 遊ゴシックの PDF 名を Windows のファミリー名へ対応させる。
	if name.contains("YuGoth") {
		return "Yu Gothic";
	}
	name.split('-').next().unwrap_or(name)
}

impl Canvas {
	//------------------------------------------------------------------------------
	/** 親の UI スレッドで描画領域を生成し、登録失敗時は専用参照を解放します。 */
	//------------------------------------------------------------------------------
	pub(super) fn create(owner: &Frame) -> io::Result<Self> {
		let handle = frame::child(
			owner,
			w!("STATIC"),
			"",
			SS_NOTIFY | wm::WS_CLIPSIBLINGS,
			CANVAS,
		)?;
		let picture = Rc::new(RefCell::new(Picture::default()));
		let raw = Rc::into_raw(picture.clone());
		// SAFETY: 登録時に一つの所有参照を渡し、失敗時だけここで回収します。
		unsafe {
			wm::ShowWindow(handle, wm::SW_HIDE);
			// 登録失敗時は破棄通知が来ないため、渡す予定の参照をここで回収する。
			if Shell::SetWindowSubclass(handle, Some(procedure), CANVAS, raw as usize) == 0 {
				drop(Rc::from_raw(raw));
				return Err(io::Error::last_os_error());
			}
		}
		Ok(Self {
			handle,
			picture,
			generation: 0,
			pending: false,
			worker: None,
			render_width: 0,
			origin: (0, 0),
			input_font: ptr::null_mut(),
		})
	}

	//------------------------------------------------------------------------------
	/** 画面の更新を要求します。 */
	//------------------------------------------------------------------------------
	fn redraw(&self) {
		// SAFETY: 親が所有する子だけを再描画します。
		unsafe {
			gdi::InvalidateRect(self.handle, ptr::null(), 0);
		}
	}

	//------------------------------------------------------------------------------
	/** 親内の `left`・`top` と表示領域の `width`・`height` を画素単位で更新します。端に達するまで、拡縮前と同じ用紙上の位置までスクロールします。 子の配置に失敗した場合は、画面上の配置と描画座標を更新せずにエラーを返します。親を所有する UI スレッドから呼び出します。 */
	//------------------------------------------------------------------------------
	pub(super) fn layout(
		&mut self,
		left: i32,
		top: i32,
		width: i32,
		height: i32,
	) -> io::Result<()> {
		place(self.handle, left, top, width, height)?;
		self.origin = (left, top);
		let mut p = self.picture.borrow_mut();
		let width_ratio = width as f32 / p.view.0.max(1) as f32;
		p.scroll.0 = (p.scroll.0 as f32 * width_ratio).round() as i32;
		p.scroll.1 = (p.scroll.1 as f32 * width_ratio).round() as i32;
		p.view = (width, height);
		p.scroll_by(0, 0);
		drop(p);
		self.redraw();
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** ページの再描画を予約します。`reset` が真なら直前の画像・用紙寸法・選択を消します。表示倍率は維持し、同じページの更新ではスクロール量も維持します。親を所有する UI スレッドから呼び出します。 */
	//------------------------------------------------------------------------------
	pub(super) fn update(&mut self, reset: bool) {
		self.generation = self.generation.wrapping_add(1);
		self.pending = true;
		// 別ページの画像や選択範囲を新しいページに残さない。
		if reset {
			let mut p = self.picture.borrow_mut();
			p.anchor = None;
			p.image = None;
			p.paper = (0.0, 0.0);
			p.scroll = (0, 0);
			p.outline = None;
			drop(p);
			self.redraw();
		}
	}

	//------------------------------------------------------------------------------
	/** 用紙上の選択範囲を `area` に更新し、`None` で選択を消します。`reveal` が真の場合、用紙寸法が確定していれば必要な方向だけスクロールします。UI スレッドから呼び出します。 */
	//------------------------------------------------------------------------------
	pub(super) fn highlight(&self, area: Option<[f32; 4]>, reveal: bool) {
		let mut p = self.picture.borrow_mut();
		let old_scroll = p.scroll;
		let old = p.outline;
		p.outline = area;
		// 新規ページでは、寸法を受け取ってから選択位置へ移動します。
		if reveal
			&& p.paper.0 > 0.0
			&& let Some(area) = area
		{
			p.reveal(area);
		}
		// スクロール後は全体、それ以外は選択の旧位置と新位置を更新します。
		if old_scroll != p.scroll {
			drop(p);
			self.redraw();
		} else {
			let damage = [old.map(|r| p.damage(r)), area.map(|r| p.damage(r))];
			drop(p);
			// 離れた矩形の間を書き換えずに済むよう、選択前後の範囲を個別に無効化する。
			for rect in damage.into_iter().flatten() {
				// SAFETY: 同じ UI スレッドの描画領域へ同期処理中だけ矩形を貸す。
				unsafe {
					gdi::InvalidateRect(self.handle, &rect, 0);
				}
			}
		}
	}

	//------------------------------------------------------------------------------
	/** ドラッグの開始と終了時だけ一時表示用の文字列を切り替えます。 */
	//------------------------------------------------------------------------------
	pub(super) fn ghost(&self, text: &str) {
		self.picture.borrow_mut().ghost = text.encode_utf16().take(8192).collect();
	}

	//------------------------------------------------------------------------------
	/** 移動量を pixels が真なら画素、偽ならポイントとして扱い、用紙内に収めます。 */
	//------------------------------------------------------------------------------
	pub(super) fn shifted(&self, area: [f32; 4], dx: f32, dy: f32, pixels: bool) -> [f32; 4] {
		let p = self.picture.borrow();
		let [l, t, r, b] = area;
		// マウスの画素差だけを用紙単位に変換し、キーによる移動量は保つ。
		let scale = if pixels { p.scale() } else { 1. };
		let x = (l + dx / scale).clamp(0., (p.paper.0 - (r - l)).max(0.));
		let y = (t + dy / scale).clamp(0., (p.paper.1 - (b - t)).max(0.));
		[x, y, x + (r - l), y + (b - t)]
	}

	//------------------------------------------------------------------------------
	/** `dy` 画素分だけページを縦にスクロールします。正値は下です。UI スレッドで呼び出します。 */
	//------------------------------------------------------------------------------
	pub(super) fn scroll(&self, dy: i32) {
		self.picture.borrow_mut().scroll_by(0, dy);
		self.redraw();
	}

	//------------------------------------------------------------------------------
	/** `dx` 画素分だけページを横にスクロールします。正値は右です。UI スレッドで呼び出します。 */
	//------------------------------------------------------------------------------
	pub(super) fn scroll_x(&self, dx: i32) {
		self.picture.borrow_mut().scroll_by(dx, 0);
		self.redraw();
	}

	//------------------------------------------------------------------------------
	/** `percent` を幅合わせからのパーセントとして適用します。`focus` は基点とする用紙上の行の矩形（ポイント）です。`None` なら表示中央を基点にします。UI スレッドで直前の画像を拡縮し、不足する解像度の描画は次のポーリングが要求します。 */
	//------------------------------------------------------------------------------
	pub(super) fn zoom(&mut self, percent: i32, focus: Option<[f32; 4]>) {
		let changed = self.picture.borrow_mut().zoom(percent, focus);
		// 倍率が範囲の端ですでに止まっている場合は再描画も不要です。
		if changed {
			self.redraw();
		}
	}

	//------------------------------------------------------------------------------
	/** 表示済みの用紙内だけをポイントに戻し、欄外の操作を除外します。 */
	//------------------------------------------------------------------------------
	pub(super) fn point(&self, x: i32, y: i32) -> Option<(f32, f32)> {
		let p = self.picture.borrow();
		p.image.as_ref()?;
		// キャプチャ中に表示領域の外から届いた座標は、用紙上の位置として扱いません。
		if !(0..p.view.0).contains(&x) || !(0..p.view.1).contains(&y) {
			return None;
		}
		let at = p.paper_point(x, y);
		((0.0..p.paper.0).contains(&at.0) && (0.0..p.paper.1).contains(&at.1)).then_some(at)
	}

	//------------------------------------------------------------------------------
	/** 倍率を反映した入力欄の親クライアント座標を返し、PDF の基準線に揃えます。# Arguments- `field`: 親と同じ UI スレッドが所有する入力欄。- `area`: 左・上・右・下の順の用紙上の入力範囲（ポイント）。- `metrics`: 用紙上の基準線位置と文字サイズ（ポイント）。- `name`: 使用する書体名。呼び出し中だけ借用します。- `bold`: 太字で表示する場合に真。 書体の作成または測定に失敗した場合は作成した書体を解放し、従来の書体を維持します。成功時は次回の書体変更か画面破棄までこのキャンバスが書体を所有します。 */
	//------------------------------------------------------------------------------
	pub(super) fn input_rect(
		&mut self,
		field: HWND,
		area: [f32; 4],
		metrics: (f32, f32),
		name: &str,
		bold: bool,
	) -> io::Result<RECT> {
		let p = self.picture.borrow();
		let scale = p.scale();
		let r = p.rect(area);
		let (base, em) = metrics;
		let baseline = p.rect([0.0, base, 0.0, base]).top;
		let (width, height) = p.view;
		drop(p);
		let pixels = (em * scale).round().clamp(1., 1024.) as i32;
		let mut info = gdi::TEXTMETRICW::default();
		// SAFETY: 同じスレッドの入力欄へ新しい書体を設定し、古い書体は参照解除後に解放します。
		// 測定用の DC には元のフォントを戻し、すべての経路で解放します。
		unsafe {
			let font = gdi::CreateFontW(
				-pixels,
				0,
				0,
				0,
				// 本文の太字と通常のウェイトを入力欄でも区別する。
				if bold { 700 } else { 400 },
				u32::from(name.contains("Italic") || name.contains("Oblique")),
				0,
				0,
				u32::from(gdi::DEFAULT_CHARSET),
				0,
				0,
				0,
				0,
				wide(face(name)).as_ptr(),
			);
			// 書体を作れない場合は現在の入力欄の設定を保持する。
			if font.is_null() {
				return Err(io::Error::last_os_error());
			}
			let dc = gdi::GetDC(field);
			// 測定先がなければ新しい書体の所有権を移さずに解放する。
			if dc.is_null() {
				gdi::DeleteObject(font);
				return Err(io::Error::other("GetDC"));
			}
			let old = gdi::SelectObject(dc, font);
			// フォントが選択されなければ DC の既定書体で測定しません。
			if old.is_null() {
				gdi::ReleaseDC(field, dc);
				gdi::DeleteObject(font);
				return Err(io::Error::other("SelectObject"));
			}
			let ok = gdi::GetTextMetricsW(dc, &mut info);
			gdi::SelectObject(dc, old);
			gdi::ReleaseDC(field, dc);
			// 測定不能の書体では入力欄の基準線を計算しない。
			if ok == 0 {
				gdi::DeleteObject(font);
				return Err(io::Error::other("GetTextMetricsW"));
			}
			wm::SendMessageW(field, wm::WM_SETFONT, font as usize, 0);
			wm::SendMessageW(
				field,
				windows_sys::Win32::UI::Controls::EM_SETMARGINS,
				(wm::EC_LEFTMARGIN | wm::EC_RIGHTMARGIN) as usize,
				0,
			);
			// 入力欄が新しい書体に切り替わった後で前回分を解放する。
			if !self.input_font.is_null() {
				gdi::DeleteObject(self.input_font);
			}
			self.input_font = font;
		}
		let left = r.left.saturating_sub(1).clamp(0, (width - 1).max(0));
		// EDIT の上下の境界線と内部の余白が文字行に重ならない高さを確保します。
		let input_height = (info.tmHeight + 4).min(height.max(1));
		let top = baseline
			.saturating_sub(info.tmAscent + 1)
			.clamp(0, (height - input_height).max(0));
		let w = (r.right - r.left + pixels * 2)
			.max(6 * pixels)
			.min((width - left).max(1));
		Ok(RECT {
			left: self.origin.0 + left,
			top: self.origin.1 + top,
			right: self.origin.0 + left + w,
			bottom: self.origin.1 + top + input_height,
		})
	}

	//------------------------------------------------------------------------------
	/** 完了した最新の用紙を受け取り、編集の変更または解像度の増加に応じて描画を要求します。`source` の 1 始まりの `page` と、`changes` および `added` の複製を作業へ渡します。親を所有する UI スレッドで呼び出し、作業の完了は待ちません。 スレッドの起動、プレビューの生成、画素の取得が失敗した場合はエラーを返します。同じページの更新に失敗しても最後に表示した画像を保持します。 */
	//------------------------------------------------------------------------------
	pub(super) fn poll(
		&mut self,
		source: &Arc<Source>,
		page: u32,
		changes: &Changes,
		added: &[Addition],
	) -> io::Result<()> {
		// 寸法を持たないページでは編集用の描画を要求しません。
		let Some(paper) = page
			.checked_sub(1)
			.and_then(|index| source.pages.get(index as usize))
			.and_then(Option::as_ref)
		else {
			return Ok(());
		};
		let mut picture = self.picture.borrow_mut();
		let dimensions = (paper.width, paper.height);
		// 新規ページの初期位置を設定し、読み込み前に選択された行があれば表示します。
		if picture.paper != dimensions {
			picture.paper = dimensions;
			picture.reset_scroll();
			// ページ上の行がすでに指定されている場合は、その行を表示します。
			if let Some(area) = picture.outline {
				picture.reveal(area);
			}
		}
		let width = picture.render_width();
		drop(picture);
		// 完了していない作業は回収せず、同じ世代の画像だけを表示します。
		if let Some((generation, job)) = self.worker.take_if(|(_, job)| job.is_finished())
			&& generation == self.generation
		{
			let result = job.join().map_err(|_| io::ErrorKind::Other)?;
			self.picture.borrow_mut().image = Some(result?);
			// ページ画像自体が更新されたため、選択範囲の外も描き直します。
			self.redraw();
		}
		// 拡大で要求幅が増えたときは再描画し、縮小では取得済みの画像を使います。
		if (self.pending || width > self.render_width) && self.worker.is_none() {
			let source = source.clone();
			let changes = changes.clone();
			let added = added.to_vec();
			self.pending = false;
			self.render_width = width;
			let job = thread::Builder::new()
				.name("pdf-preview".into())
				.spawn(move || {
					let bytes = document::preview(&source, &changes, &added)?;
					bitmap::render(&bytes, page, width)
				})?;
			self.worker = Some((self.generation, job));
		}
		Ok(())
	}
}

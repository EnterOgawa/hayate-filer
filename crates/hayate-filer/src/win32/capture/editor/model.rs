//------------------------------------------------------------------------------
/*!
 * - ファイル: model.rs
 * - 概要: 取得画像ごとの注釈、選択、ドラッグと編集履歴を管理します。
 * - バージョン: 01.16.00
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

use std::{collections::VecDeque, io, rc::Rc};

use windows_sys::Win32::Foundation::RECT;

use super::{
	ArrowHead, MAX_UNDO, Point, Shot, Style, Tool, UNDO_BYTES, YELLOW, bounds, bubble, crop,
	draw_text, render, shadow,
};

pub(super) mod resize;

/// 再描画用の形状です。長い自由線と文字列は履歴間で共有します。
#[derive(Clone)]
enum Shape {
	/// 直線、四角形、矢印など、起点と終点の二点で定まる道具と終点です。
	Figure(Tool, Point),
	/// ペンの道具と、起点に対する相対位置の列です。
	Stroke(Tool, Rc<[Point]>),
	/// 入力済みの文字とドラッグで指定した入力寸法です。
	Text(Rc<str>, Option<Point>),
	/// 本文だけを移動できる吹き出しです。履歴間では未変更の文字と先端の列を共有します。
	Bubble {
		/// 再入力時に復元する本文です。
		value: Rc<str>,
		/// 追加順に並んだ先端の絶対位置と本文上の付け根です。
		tips: Rc<Vec<bubble::Tip>>,
		/// ドラッグで指定した本体の幅と高さです。クリック配置では自動調整します。
		requested: Option<Point>,
	},
	/// 削除や移動で変わらない番号です。
	Number(usize),
}

/// 原寸で保持する一つの注釈です。選択表示は画像へ書き込みません。
#[derive(Clone)]
struct Mark {
	/// 図形や線の始点、文字の左上、番号の中心です。
	at: Point,
	/// 線は中心線、文字と番号は描画領域、吹き出しは本文だけを囲む半開矩形です。
	rect: RECT,
	/// 作成時または選択中の変更で確定した色と太さです。
	style: Style,
	/// 起点と組み合わせて元の外観を再現する情報です。
	shape: Shape,
}

//------------------------------------------------------------------------------
/** 点から両端を含む線分までの最短距離を求めます。長さゼロの線も一点として扱います。 */
//------------------------------------------------------------------------------
fn distance((x, y): Point, (ax, ay): Point, (bx, by): Point) -> f64 {
	let (x, y) = (f64::from(x - ax), f64::from(y - ay));
	let (dx, dy) = (f64::from(bx - ax), f64::from(by - ay));
	let t = ((x * dx + y * dy) / (dx * dx + dy * dy).max(1.0)).clamp(0.0, 1.0);
	(x - dx * t).hypot(y - dy * t)
}

//------------------------------------------------------------------------------
/** 相対位置を起点から画像内の絶対位置に戻します。移動時にも自由線の点列は複製しません。 */
//------------------------------------------------------------------------------
fn offset((x, y): Point, (dx, dy): Point) -> Point {
	(x + dx, y + dy)
}

impl Mark {
	//------------------------------------------------------------------------------
	/** 選択時の色と太さの変更に使う、元の描画道具を返します。 */
	//------------------------------------------------------------------------------
	fn tool(&self) -> Tool {
		// 個々の図形と自由線は作成時の道具を保持する。
		match self.shape {
			Shape::Figure(tool, _) | Shape::Stroke(tool, _) => tool,
			Shape::Text(..) => Tool::Text,
			Shape::Bubble { .. } => Tool::Bubble,
			Shape::Number(_) => Tool::Number,
		}
	}

	//------------------------------------------------------------------------------
	/** 線の半幅と吹き出しの影を含む注釈の外接矩形です。画像の端では表示側で矩形を制限します。 */
	//------------------------------------------------------------------------------
	fn frame(&self) -> RECT {
		// 塗りつぶし、文字と番号の矩形には、既に描画全体が含まれる。
		let padding = match self.tool() {
			Tool::Bubble => bubble::SHADOW_MARGIN,
			tool if tool.has_stroke() => self.style.width / 2,
			_ => 0,
		};
		let mut rect = self.rect;
		let mut include = |(x, y): Point| {
			rect.left = rect.left.min(x);
			rect.top = rect.top.min(y);
			rect.right = rect.right.max(x + 1);
			rect.bottom = rect.bottom.max(y + 1);
		};
		// 主体から張り出す線まで下地を復元し、移動中に古い輪郭を残さない。
		match &self.shape {
			Shape::Figure(Tool::Arrow, end) => {
				render::wings(self.at, *end, self.style)
					.into_iter()
					.for_each(&mut include);
				// 両端矢印では始点側の羽根まで描画範囲に含める。
				if self.style.double_arrow {
					render::wings(*end, self.at, self.style)
						.into_iter()
						.for_each(include);
				}
			}
			Shape::Bubble { tips, .. } => tips.iter().map(|tip| tip.point).for_each(include),
			_ => {}
		}
		RECT {
			left: rect.left - padding,
			top: rect.top - padding,
			right: rect.right + padding,
			bottom: rect.bottom + padding,
		}
	}

	//------------------------------------------------------------------------------
	/** ドラッグ中に下地へ戻す範囲です。通常の注釈では右下の影を復元範囲にだけ加えます。 */
	//------------------------------------------------------------------------------
	fn restore_area(&self) -> RECT {
		let mut rect = self.frame();
		// 吹き出しの影は先端を含めた外接矩形に既に含まれる。
		if !matches!(self.tool(), Tool::Bubble | Tool::Highlight | Tool::Mosaic) {
			// 連番は数字と枠の影が欠けないよう専用の余白を確保する。
			let margin = if self.tool() == Tool::Number {
				shadow::NUMBER_MARGIN
			} else {
				shadow::MARGIN
			};
			rect.right += margin;
			rect.bottom += margin;
		}
		rect
	}

	//------------------------------------------------------------------------------
	/** 原寸の位置が注釈に当たるとき真を返します。空洞の図形の内側からは背面の注釈を選べます。 */
	//------------------------------------------------------------------------------
	fn hit(&self, p: Point) -> bool {
		let r = self.frame();
		let (x, y) = p;
		// 細い線は数画素外からも選べるようにし、離れた長い自由線の走査を省く。
		if x < r.left - 3 || y < r.top - 3 || x >= r.right + 3 || y >= r.bottom + 3 {
			return false;
		}
		let tolerance = f64::from(self.style.width / 2 + 3);
		let rect = self.rect;
		// 線と囲みは実際の軌跡を、塗りつぶしと文字は面を検査する。
		match &self.shape {
			Shape::Stroke(_, points) => points
				.array_windows()
				.any(|&[a, b]| distance(p, offset(self.at, a), offset(self.at, b)) <= tolerance),
			Shape::Figure(Tool::Line, end) => distance(p, self.at, *end) <= tolerance,
			Shape::Figure(Tool::Arrow, end) => {
				let [a, b] = render::arrow_shaft(self.at, *end, self.style);
				let head_hit = |from, to| {
					let [l, r] = render::wings(from, to, self.style);
					distance(p, to, l) <= tolerance
						|| distance(p, to, r) <= tolerance
						|| (self.style.head != ArrowHead::Open && distance(p, l, r) <= tolerance)
						|| (self.style.head == ArrowHead::Filled
							&& render::in_triangle(p, [to, l, r]))
				};
				distance(p, a, b) <= tolerance
					|| head_hit(self.at, *end)
					|| (self.style.double_arrow && head_hit(*end, self.at))
			}
			Shape::Figure(Tool::RoundedRectangle, end) => {
				let radius = render::corner_radius(self.at, *end);
				let dx = radius - (x - rect.left).min(rect.right - 1 - x);
				let dy = radius - (y - rect.top).min(rect.bottom - 1 - y);
				// 角では円弧まで、直線部分では最寄りの辺までの距離を使う。
				let outside = f64::from(dx.max(0)).hypot(f64::from(dy.max(0)));
				(outside + f64::from(dx.max(dy).min(0) - radius)).abs() <= tolerance
			}
			Shape::Figure(Tool::Rectangle, _) => {
				f64::from(
					(x - rect.left)
						.min(rect.right - 1 - x)
						.min(y - rect.top)
						.min(rect.bottom - 1 - y),
				) <= tolerance
			}
			Shape::Figure(Tool::Ellipse, _) => {
				let rx = f64::from(rect.right - rect.left - 1) / 2.0;
				let ry = f64::from(rect.bottom - rect.top - 1) / 2.0;
				let dx = (f64::from(x - rect.left) - rx) / rx.max(0.5);
				let dy = (f64::from(y - rect.top) - ry) / ry.max(0.5);
				(dx.hypot(dy) - 1.0).abs() * rx.min(ry) <= tolerance
			}
			Shape::Number(_) => {
				distance(p, self.at, self.at) <= f64::from(render::radius(self.style) + 1)
			}
			Shape::Bubble { tips, .. } => bubble::hit(rect, tips, p),
			Shape::Figure(_, _) | Shape::Text(..) => {
				(r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y)
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 吹き出しの先端を残して注釈を画像の端まで移動します。端にかかる番号はさらに外へ動かしません。 */
	//------------------------------------------------------------------------------
	fn moved(&self, (dx, dy): Point, image: &Shot) -> Self {
		let mut next = self.clone();
		let r = &mut next.rect;
		let dx = dx.clamp((-r.left).min(0), (image.width - r.right).max(0));
		let dy = dy.clamp((-r.top).min(0), (image.height - r.bottom).max(0));
		r.left += dx;
		r.right += dx;
		r.top += dy;
		r.bottom += dy;
		next.at = offset(self.at, (dx, dy));
		// 自由線の相対位置としっぽの絶対位置は変えず、二点指定の図形だけは終点も移動する。
		if let Shape::Figure(_, end) = &mut next.shape {
			*end = offset(*end, (dx, dy));
		}
		next
	}

	//------------------------------------------------------------------------------
	/** ペンと図形の影を注釈外に合成します。下地を直接加工するモザイクと蛍光ペンには影を付けません。 */
	//------------------------------------------------------------------------------
	fn stroke_shadow(&self, image: &mut Shot) {
		// 一筆の軌跡と、二点で指定する図形は、同じ描画処理で輪郭を再現する。
		match &self.shape {
			Shape::Figure(tool, end) if !matches!(tool, Tool::Mosaic | Tool::Highlight) => {
				shadow::stroke(image, *tool, self.style, [(self.at, *end)]);
			}
			Shape::Stroke(Tool::Pen, points) => {
				let segments = points
					.array_windows()
					.map(|&[a, b]| (offset(self.at, a), offset(self.at, b)));
				shadow::stroke(image, Tool::Pen, self.style, segments);
			}
			_ => {}
		}
	}

	//------------------------------------------------------------------------------
	/** 一つの注釈を描き、更新した外接矩形を返します。文字描画の失敗時は呼び出し元で作業画像を捨てます。 */
	//------------------------------------------------------------------------------
	fn draw(&self, image: &mut Shot, before: &Shot) -> io::Result<RECT> {
		self.stroke_shadow(image);
		// 蛍光ペンの矩形は合成前の下地に対して一度だけ着色する。
		match &self.shape {
			Shape::Figure(tool, end) => {
				render::annotate(image, before, *tool, self.at, *end, self.style, false)
			}
			Shape::Stroke(_, points) => {
				let mut phase = render::Phase::default();
				// 作成時と同じ順に起点から終点まで再生する。
				for &[a, b] in points.array_windows() {
					render::pen_segment(
						image,
						offset(self.at, a),
						offset(self.at, b),
						self.style,
						&mut phase,
					);
				}
			}
			Shape::Text(value, requested) => {
				let wrap = requested.map(|r| r.0);
				shadow::text(image, self.at, value, self.style, wrap)?;
				return draw_text(image, self.at, value, self.style, wrap);
			}
			Shape::Bubble {
				value,
				tips,
				requested,
			} => {
				return bubble::draw_sized(image, self.at, value, self.style, tips, *requested)
					.map(|(body, _)| body);
			}
			Shape::Number(number) => {
				let r = render::radius(self.style);
				shadow::number(image, self.at, r);
				render::number(image, self.at, self.style, *number)?;
				return Ok(bounds(offset(self.at, (-r, -r)), offset(self.at, (r, r))));
			}
		}
		Ok(self.rect)
	}
}

/// 一度の変更を巻き戻したときに必要な編集状態です。
#[derive(Clone)]
struct Layers {
	/// 取得直後または切り抜き直後の下地です。
	base: Rc<Shot>,
	/// 背面から前面の順に並んだ、確定済みの注釈です。
	marks: Vec<Mark>,
	/// 選択した注釈の位置です。単なる選択変更では履歴を作りません。
	selected: Option<usize>,
	/// 次に打つ番号です。取り消しで戻り、切り抜きでは連番を維持します。
	next_number: usize,
}

/// 合成画像と再編集用の状態を一組で戻します。取り消し時に文字の再描画は不要です。
#[derive(Clone)]
pub(super) struct Snapshot {
	/// 利用者が見ていた原寸画像です。
	image: Rc<Shot>,
	/// 当時の注釈と下地です。
	layers: Layers,
}

/// マウス捕捉中の一操作です。確定するまで履歴を変更しません。
pub(super) struct Drag {
	/// ペンを動かしたときに線種の周期を引き継ぐ位置です。
	phase: render::Phase,
	/// 取り消しと蛍光ペンの合成元に使う、操作開始時の画像です。
	before: Rc<Shot>,
	/// ドラッグの始点です。
	pub(super) start: Point,
	/// 直前の線の終点です。
	pub(super) end: Point,
	/// ペンの始点からの軌跡です。
	points: Vec<Point>,
	/// 移動中に変化しない、選択した注釈より下の合成画像です。
	under: Option<Rc<Shot>>,
	/// プレビュー中だけ表示する移動先または新しいしっぽを含む注釈です。
	moving: Option<Mark>,
	/// 選択中の本文を動かさず、追加する一本の先端だけを仮表示します。
	adding_tip: bool,
	/// 操作開始時に決定したサイズ変更ハンドルの番号です。
	grip: Option<usize>,
	/// 描画に失敗した操作は解放まで捕捉を保ち、履歴には積みません。
	failed: bool,
}

//------------------------------------------------------------------------------
/** 始点と終点を含む原寸矩形を返します。小さな手ぶれや一方向だけの移動はクリックとして扱います。 */
//------------------------------------------------------------------------------
pub(super) fn placement(start: Point, end: Point) -> Option<RECT> {
	let rect = bounds(start, end);
	(rect.right - rect.left >= 8 && rect.bottom - rect.top >= 8).then_some(rect)
}

/// 操作履歴の上限を超えても復元可能な編集開始時の状態です。画素は共有します。
struct Checkpoint {
	/// 寸法変更前の画像と注釈、次の連番です。
	before: Snapshot,
	/// 閲覧時の倍率と位置です。
	view: super::Viewport,
	/// 確定済みの取り消し履歴です。
	undo: VecDeque<Snapshot>,
	/// 編集開始前にやり直せた操作です。
	redo: VecDeque<Snapshot>,
}

/// 一枚の取得画像と独立した編集履歴です。呼び出し元が閲覧中の入力を制限します。
pub(super) struct Document {
	/// 閲覧時は描画と履歴変更を受け付けません。
	pub(super) editing: bool,
	/// 編集を確定または取り消すまで保持する復帰先です。
	checkpoint: Option<Checkpoint>,
	/// この画像の寸法変更を行う作業と、確定後に表示する位置です。
	resizing: Option<(RECT, std::thread::JoinHandle<io::Result<Shot>>)>,
	/// タブごとの表示倍率と移動位置です。画像の寸法変更時に全体表示に戻します。
	pub(super) viewport: super::Viewport,
	/// ドラッグ中はプレビューを含む原寸の画像です。
	pub(super) image: Rc<Shot>,
	/// 最も新しい操作の直前の状態を末尾に置きます。
	pub(super) undo: VecDeque<Snapshot>,
	/// 次にやり直せる状態を末尾に置きます。
	pub(super) redo: VecDeque<Snapshot>,
	/// 操作中は道具を変更しません。
	pub(super) tool: Tool,
	/// 確定または中止時に解放します。
	pub(super) drag: Option<Drag>,
	/// 描画失敗を UI が一度回収します。失敗時は直前の状態を保持します。
	pub(super) error: Option<io::Error>,
	/// 画像ごとの原画と再編集可能な注釈です。
	layers: Layers,
	/// 線、塗り、文字で共用する色と線の設定です。
	ink: Style,
	/// 線幅の変更から独立した文字サイズです。
	text_width: i32,
	/// 線幅の変更から独立したモザイクの区画サイズです。
	mosaic_width: i32,
	/// 新規矢印の線幅、色と両端の形状です。
	arrow: Style,
	/// 連番の枠、数字、内部の色とサイズです。
	stamp: Style,
	/// 吹き出しの枠、本文、背景の色とサイズです。
	bubble: Style,
	/// 連番と吹き出しの色見本で変更する部位です。
	pub(super) part: super::palette::Part,
	/// 蛍光ペンは通常のペンと色を分けて保持します。
	highlight: Style,
}

//------------------------------------------------------------------------------
/**
 * 指定順に注釈を合成します。半透明の矩形とモザイクだけは直前の画像を参照します。
 * 失敗時は作業用の合成画像を呼び出し元が破棄します。
 */
//------------------------------------------------------------------------------
fn overlay(image: &mut Rc<Shot>, base: &Rc<Shot>, marks: &[Mark]) -> io::Result<()> {
	// 不透明な注釈同士は同じ作業領域を使い、下地に依存する注釈だけを描画前に分離する。
	for mark in marks {
		let source = match mark.tool() {
			Tool::Highlight | Tool::Mosaic => image.clone(),
			_ => base.clone(),
		};
		mark.draw(Rc::make_mut(image), &source)?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 移動前の注釈に対応する領域を下地へ戻します。画像外にかかる線や番号の外側は読みません。 */
//------------------------------------------------------------------------------
fn restore(image: &mut Shot, base: &Shot, rect: RECT) {
	let stride = image.width as usize * 4;
	let left = rect.left.max(0) as usize * 4;
	let right = rect.right.min(image.width) as usize * 4;
	// 不透明な線の間にある元の模様も、同じ位置の下地からそのまま戻す。
	for y in rect.top.max(0)..rect.bottom.min(image.height) {
		let row = y as usize * stride;
		let range = row + left..row + right;
		image.pixels[range.clone()].copy_from_slice(&base.pixels[range]);
	}
}

impl Document {
	//------------------------------------------------------------------------------
	/** UI スレッドで画像変換や描画を反映する直前の状態を保持します。 */
	//------------------------------------------------------------------------------
	fn checkpoint(&mut self) {
		self.checkpoint = Some(Checkpoint {
			before: Snapshot {
				image: self.image.clone(),
				layers: self.layers.clone(),
			},
			view: self.viewport,
			undo: self.undo.clone(),
			redo: self.redo.clone(),
		});
	}

	//------------------------------------------------------------------------------
	/** 閲覧に戻ります。破棄時は今回の変更だけを戻し、保存済みのファイルやクリップボードには触れません。 */
	//------------------------------------------------------------------------------
	pub(super) fn end_edit(&mut self, discard: bool) {
		self.cancel();
		// 編集の破棄を指定したときだけ開始時の画像や履歴に戻す。
		if let Some(saved) = self.checkpoint.take()
			&& discard
		{
			self.image = saved.before.image;
			self.layers = saved.before.layers;
			self.viewport = saved.view;
			self.undo = saved.undo;
			self.redo = saved.redo;
			self.error = None;
		}
		self.editing = false;
	}

	//------------------------------------------------------------------------------
	/** 変換結果を待つ間は元の画像での編集と出力を保留します。 */
	//------------------------------------------------------------------------------
	pub(super) fn resizing(&self) -> bool {
		self.resizing.is_some()
	}

	//------------------------------------------------------------------------------
	/** 終了した処理のみを回収し、成功時に元の注釈と画像を一操作で戻せるようにします。 */
	//------------------------------------------------------------------------------
	pub(super) fn finish_resize(&mut self) -> io::Result<bool> {
		// 変換が終わるまで待たず、次回の確認に処理を残す。
		let Some((rect, job)) = self.resizing.take_if(|(_, job)| job.is_finished()) else {
			return Ok(false);
		};
		let image = Rc::new(job.join().map_err(|_| io::ErrorKind::Other)??);
		self.checkpoint();
		self.remember(self.image.clone());
		self.image = image.clone();
		self.layers.base = image;
		self.layers.marks.clear();
		self.layers.selected = None;
		self.viewport.resized(rect);
		self.editing = true;
		Ok(true)
	}

	//------------------------------------------------------------------------------
	/** 閲覧中に明示した表示寸法で編集を始めます。変換失敗時は原画と履歴を維持します。 */
	//------------------------------------------------------------------------------
	pub(super) fn start_edit(&mut self, client: RECT) -> io::Result<()> {
		// 閲覧中に手動で倍率を変えた場合だけ、表示寸法を編集に引き継ぐ。
		if self.viewport.resize_pending {
			let rect = self.viewport.area(&self.image, client);
			let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
			// 原寸に戻っていれば再変換を省き、注釈の統合を避ける。
			if (width, height) != (self.image.width, self.image.height) {
				let source = (*self.image).clone();
				let job = std::thread::Builder::new()
					.name("capture-resize".into())
					.spawn(move || super::resample::resize(&source, width, height))?;
				self.resizing = Some((rect, job));
				return Ok(());
			}
			self.checkpoint();
			self.viewport.resized(rect);
		} else {
			self.checkpoint();
		}
		self.editing = true;
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 上から下の順に並ぶ 32 ビット画像を受け取り、寸法とバイト数が合わなければ編集を開始しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn new(shot: Shot) -> io::Result<Self> {
		let pixels = i64::from(shot.width) * i64::from(shot.height);
		// 描画 API に不正な長さや符号の画像を渡さない。
		if shot.width <= 0
			|| shot.height <= 0
			|| pixels.checked_mul(4) != Some(shot.pixels.len() as i64)
		{
			return Err(io::ErrorKind::InvalidData.into());
		}
		let image = Rc::new(shot);
		Ok(Self {
			editing: false,
			checkpoint: None,
			resizing: None,
			viewport: Default::default(),
			layers: Layers {
				base: image.clone(),
				marks: Vec::new(),
				selected: None,
				next_number: 1,
			},
			image,
			undo: VecDeque::new(),
			redo: VecDeque::new(),
			tool: Tool::Rectangle,
			drag: None,
			error: None,
			ink: Style::default(),
			text_width: Style::default().width,
			mosaic_width: Style::default().width,
			arrow: Style::default(),
			stamp: Style::default(),
			bubble: Style {
				color: [96, 96, 96, 255],
				text_color: [24, 24, 24, 255],
				fill_color: [187, 255, 255, 255],
				width: 1,
				..Style::default()
			},
			part: super::palette::Part::Border,
			highlight: Style {
				color: YELLOW,
				..Style::default()
			},
		})
	}

	//------------------------------------------------------------------------------
	/** 道具を切り替えます。進行中の操作は取り消し、別の道具で以前の選択対象を書き換えません。 */
	//------------------------------------------------------------------------------
	pub(super) fn choose(&mut self, tool: Tool) {
		self.cancel();
		// 表示モード切り替えで同じ道具が再指定されたときは選択を保つ。
		if self.tool != tool {
			self.layers.selected = None;
			self.tool = tool;
		}
	}

	//------------------------------------------------------------------------------
	/** 選択中の注釈を返します。移動中は確定前の位置を優先します。 */
	//------------------------------------------------------------------------------
	fn selected(&self) -> Option<&Mark> {
		// 他の道具を使っている間は履歴中の選択を操作対象にしない。
		if self.tool != Tool::Select {
			return None;
		}
		self.drag
			.as_ref()
			.filter(|drag| !drag.adding_tip)
			.and_then(|drag| drag.moving.as_ref())
			.or_else(|| self.layers.marks.get(self.layers.selected?))
	}

	//------------------------------------------------------------------------------
	/** 選択中の注釈のサイズ変更ハンドルを原寸座標で返します。閲覧中は表示しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn grips(&self) -> Vec<Point> {
		// 編集中に選択した注釈だけにサイズ変更用の点を表示する。
		if self.editing
			&& let Some(mark) = self.selected()
		{
			return mark.grips();
		}
		Vec::new()
	}

	//------------------------------------------------------------------------------
	/** 選択中の注釈のハンドル index を押した点 start からサイズ変更します。選択なしでは開始しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn begin_resize(&mut self, start: Point, index: usize) {
		// ドラッグの重複を防ぎ、現在の選択に対応する点からだけ開始する。
		if self.drag.is_none() && index < self.grips().len() {
			self.start_drag(start, false, Some(index));
		}
	}

	//------------------------------------------------------------------------------
	/** 画面に重ねる補助枠だけを返します。吹き出しは選択状態と操作対象を保ったまま枠を省きます。 */
	//------------------------------------------------------------------------------
	pub(super) fn outline(&self) -> Option<RECT> {
		// 範囲指定中は既存の選択よりドラッグ中の矩形を優先して示す。
		if let Some(drag) = &self.drag
			&& (matches!(self.tool, Tool::Crop | Tool::Text)
				|| (matches!(self.tool, Tool::Mosaic | Tool::Fill | Tool::Highlight)
					&& drag.start != drag.end))
		{
			return Some(bounds(drag.start, drag.end));
		}
		// 吹き出しの選択では輪郭に補助枠を重ねず、操作点だけを残す。
		if self.editing && self.target_tool() != Tool::Bubble {
			self.selection()
		} else {
			None
		}
	}

	//------------------------------------------------------------------------------
	/** 原寸での選択枠を画像内に制限して返します。選択なしでは枠を返しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn selection(&self) -> Option<RECT> {
		let mark = self.selected()?;
		// 吹き出しでは、固定される先端を除いて移動できる本文だけを囲む。
		let r = match mark.shape {
			Shape::Bubble { .. } => mark.rect,
			_ => mark.frame(),
		};
		Some(RECT {
			left: r.left.max(0),
			top: r.top.max(0),
			right: r.right.min(self.image.width),
			bottom: r.bottom.min(self.image.height),
		})
	}

	//------------------------------------------------------------------------------
	/** 選択中は注釈の種類、それ以外は現在の道具を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn target_tool(&self) -> Tool {
		self.selected().map_or(self.tool, Mark::tool)
	}

	//------------------------------------------------------------------------------
	/** 現在のタブで次に配置する番号を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn next_number(&self) -> usize {
		self.layers.next_number
	}

	//------------------------------------------------------------------------------
	/** 次の番号だけを変更します。入力不正、加算不能、ドラッグ中は画像・履歴・番号を維持します。 */
	//------------------------------------------------------------------------------
	pub(super) fn set_number(&mut self, value: &str) -> bool {
		// 配置途中に番号を変えず、符号や空白を含む入力も受け付けない。
		if self.drag.is_some() || !value.bytes().all(|b| b.is_ascii_digit()) {
			return false;
		}
		// 空欄や数値の範囲外では前の番号を維持する。
		let Ok(number) = value.parse::<usize>() else {
			return false;
		};
		// 正の番号に限定し、配置後に 1 を足せる余地を残す。
		if number == 0 || number == usize::MAX {
			return false;
		}
		self.layers.next_number = number;
		true
	}

	//------------------------------------------------------------------------------
	/** 選択した注釈または新規描画時の色と幅を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn style(&self) -> Style {
		// 選択済みの設定を取り出すときに新規描画の既定値は変更しない。
		match self.selected() {
			Some(mark) => mark.style,
			None if self.tool == Tool::Arrow => self.arrow,
			None if self.tool == Tool::Highlight => self.highlight,
			None if self.tool == Tool::Number => self.stamp,
			None if self.tool == Tool::Bubble => self.bubble,
			None if self.tool == Tool::Text => Style {
				width: self.text_width,
				..self.ink
			},
			None if self.tool == Tool::Mosaic => Style {
				width: self.mosaic_width,
				..self.ink
			},
			None => self.ink,
		}
	}

	//------------------------------------------------------------------------------
	/** 選択した注釈を設定変更し、未選択時は新規描画の設定だけを保持します。失敗時は変更しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn set_style(&mut self, style: Style) {
		// 途中で太さが変わると、移動前の仮線を復元できなくなる。
		if self.drag.is_some() || self.style() == style {
			return;
		}
		// 再編集では新しい色と幅を選択中の注釈にだけ適用する。
		match self.tool {
			Tool::Select => {
				// 選択がないときは履歴や次の描画色を変更しない。
				if let Some(mut mark) = self.selected().cloned() {
					mark.style = style;
					self.error = self.replace(Some(mark)).err();
				}
			}
			Tool::Crop => {}
			Tool::Arrow => self.arrow = style,
			Tool::Highlight => self.highlight = style,
			Tool::Number => self.stamp = style,
			Tool::Bubble => self.bubble = style,
			Tool::Text => {
				self.text_width = style.width;
				self.ink.bold = style.bold;
				self.ink.color = style.color;
			}
			Tool::Mosaic => self.mosaic_width = style.width,
			_ => self.ink = style,
		}
	}

	//------------------------------------------------------------------------------
	/** 選択中の注釈を画像内で指定画素だけ移動します。端や選択なしでは履歴を作りません。 */
	//------------------------------------------------------------------------------
	pub(super) fn nudge(&mut self, delta: Point) {
		// 既にドラッグしている間の別操作を避ける。
		if self.drag.is_none()
			&& let Some(selected) = self.selected()
		{
			let next = selected.moved(delta, &self.image);
			// 制限後も実際に位置が変わる場合だけ合成する。
			if next.at != selected.at {
				self.error = self.replace(Some(next)).err();
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 選択した注釈だけを削除します。失敗時は画像、選択と履歴を保ち、通知用のエラーを残します。 */
	//------------------------------------------------------------------------------
	pub(super) fn delete(&mut self) {
		// 移動の途中や選択がないときには削除しない。
		if self.drag.is_none() && self.selected().is_some() {
			self.error = self.replace(None).err();
		}
	}

	//------------------------------------------------------------------------------
	/** 選択中の文字または吹き出しの本文を入力欄用に複製します。ほかの注釈や未選択なら None です。 */
	//------------------------------------------------------------------------------
	pub(super) fn selected_text(&self) -> Option<String> {
		// 入力欄を開いている間は編集状態の借用を残さない。
		match &self.selected()?.shape {
			Shape::Text(value, _) | Shape::Bubble { value, .. } => Some(value.to_string()),
			_ => None,
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで at または選択中の文字・吹き出しに value を仮配置し、指定寸法 requested と太字指定 bold を使い下地、本体矩形、文字領域を返します。成否とも履歴は保ちます。 */
	//------------------------------------------------------------------------------
	pub(super) fn input_preview(
		&self,
		at: Option<Point>,
		value: &str,
		requested: Option<Point>,
		bold: bool,
	) -> io::Result<(Shot, RECT, RECT)> {
		// 移動先や描画途中の線が未確定のときは別のプレビューを重ねない。
		if self.drag.is_some() {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		// 既存の本文を短くしたときにも、以前の文字や影が下地に残らないようにする。
		let (mut image, at, mut style, tips, requested) = match at {
			Some((x, y))
				if (0..self.image.width).contains(&x) && (0..self.image.height).contains(&y) =>
			{
				(
					(*self.image).clone(),
					(x, y),
					self.style(),
					&[][..],
					requested,
				)
			}
			Some(_) => return Err(io::ErrorKind::InvalidInput.into()),
			None => {
				let index = self.layers.selected.ok_or(io::ErrorKind::InvalidInput)?;
				let mark = self.selected().ok_or(io::ErrorKind::InvalidInput)?;
				// 再入力中は元の文字や吹き出しを下地から取り除きます。
				let (tips, requested) = match &mark.shape {
					Shape::Bubble {
						tips, requested, ..
					} => (tips.as_slice(), *requested),
					Shape::Text(_, requested) => (&[][..], *requested),
					_ => return Err(io::ErrorKind::InvalidInput.into()),
				};
				let mut under = self.layers.base.clone();
				let marks = &self.layers.marks;
				overlay(&mut under, &self.layers.base, &marks[..index])?;
				overlay(&mut under, &self.layers.base, &marks[index + 1..])?;
				(
					Rc::unwrap_or_clone(under),
					mark.at,
					mark.style,
					tips,
					requested,
				)
			}
		};
		// 文字は入力欄に任せる。空の最終行にもカーソル一文字分の高さと幅を確保する。
		style.bold = bold;
		style.text_color = style.fill_color;
		let measured;
		// 空の最終行にも入力カーソル一行分の高さを確保する。
		let value = if value.trim().is_empty() || value.ends_with(['\r', '\n']) {
			measured = format!("{value}Ｍ");
			&measured
		} else {
			value
		};
		// 単独の文字には吹き出しの余白を加えず、画像の残り幅を使う。
		if self.target_tool() == Tool::Text {
			// 通常の文字では入力欄自体を表示し、確定時だけ文字と影を描きます。
			let available = (image.width - at.0, image.height - at.1);
			let (w, h) = requested.unwrap_or((160, 32));
			let wrap = requested.map_or(available.0, |size| size.0.min(available.0));
			let (tw, th) =
				super::super::note::measure(value, super::points(style.width), wrap, bold)?;
			let rect = RECT {
				left: at.0,
				top: at.1,
				right: at.0 + w.max(tw + 8).min(available.0),
				bottom: at.1 + h.max(th + 8).min(available.1),
			};
			return Ok((image, rect, rect));
		}
		let (rect, content) = bubble::draw_sized(&mut image, at, value, style, tips, requested)?;
		Ok((image, rect, content))
	}

	//------------------------------------------------------------------------------
	/** 文字または吹き出しの本文 value と太字指定 bold を一緒に更新します。同じ入力と描画失敗では注釈も履歴も保ちます。 */
	//------------------------------------------------------------------------------
	pub(super) fn replace_text(&mut self, value: String, bold: bool) -> io::Result<()> {
		// 入力取消や同じ値での確定で履歴を消費しない。
		if self.drag.is_none()
			&& !value.is_empty()
			&& let Some(mut mark) = self.selected().cloned()
			&& let Shape::Text(old, _) | Shape::Bubble { value: old, .. } = &mut mark.shape
			&& (old.as_ref() != value || mark.style.bold != bold)
		{
			*old = value.into();
			mark.style.bold = bold;
			self.replace(Some(mark))?;
		}
		Ok(())
	}


	//------------------------------------------------------------------------------
	/** 太字指定 bold と指定寸法 requested を持つ文字と吹き出しは移動・再編集でも寸法を保ち、失敗時は履歴を残しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn place_text(
		&mut self,
		at: Point,
		value: String,
		requested: Option<Point>,
		bold: bool,
	) -> io::Result<()> {
		// 空の入力を履歴に含めない。
		if self.drag.is_some() || value.is_empty() {
			return Ok(());
		}
		// 本文が画像の端を越える場合も、起点は画像内の有効な座標に限る。
		if !(0..self.image.width).contains(&at.0) || !(0..self.image.height).contains(&at.1) {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		// 本文の入力を終えるまではしっぽを持たず、描画に成功してから選択を切り替える。
		let shape = if self.tool == Tool::Bubble {
			Shape::Bubble {
				value: value.into(),
				tips: Rc::default(),
				requested,
			}
		} else {
			Shape::Text(value.into(), requested)
		};
		let mut mark = Mark {
			at,
			rect: RECT::default(),
			style: Style {
				bold,
				..self.style()
			},
			shape,
		};
		let mut image = (*self.image).clone();
		mark.rect = mark.draw(&mut image, &self.image)?;
		self.remember(self.image.clone());
		self.image = Rc::new(image);
		// 配置直後から、同じ吹き出しに続けてしっぽを追加できるようにする。
		if self.tool == Tool::Bubble {
			self.tool = Tool::Select;
			self.layers.selected = Some(self.layers.marks.len());
		}
		self.layers.marks.push(mark);
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 選択中の吹き出しで確定したしっぽの本数です。ほかの注釈や未選択なら None です。 */
	//------------------------------------------------------------------------------
	pub(super) fn tip_count(&self) -> Option<usize> {
		// しっぽがない吹き出しも追加操作の対象になる。
		match &self.selected()?.shape {
			Shape::Bubble { tips, .. } => Some(tips.len()),
			_ => None,
		}
	}

	//------------------------------------------------------------------------------
	/** 画像端で切り取る前の本文を使い、押した点が実際の吹き出しの縁にあるか判定します。 */
	//------------------------------------------------------------------------------
	pub(super) fn on_bubble_border(&self, point: Point) -> bool {
		self.selected().is_some_and(|mark| {
			matches!(mark.shape, Shape::Bubble { .. }) && bubble::on_border(mark.rect, point)
		})
	}

	//------------------------------------------------------------------------------
	/** 選択した吹き出しに始点 start から先端 point を仮追加した複製を返します。描けない位置なら None です。 */
	//------------------------------------------------------------------------------
	fn with_tip(&self, start: Point, point: Point) -> Option<Mark> {
		let (x, y) = point;
		let mut mark = self.selected()?.clone();
		// 画像外と本文の矩形内では新しい線を残さない。
		if !(0..self.image.width).contains(&x)
			|| !(0..self.image.height).contains(&y)
			|| (mark.rect.left..mark.rect.right).contains(&x)
				&& (mark.rect.top..mark.rect.bottom).contains(&y)
		{
			return None;
		}
		// 選択を変更せず、先端の列を追加時にだけ切り離す。
		let Shape::Bubble { tips, .. } = &mut mark.shape else {
			return None;
		};
		// 同じ先端を重ねる操作は履歴に残さない。
		if tips.iter().any(|tip| tip.point == point) {
			return None;
		}
		Rc::make_mut(tips).push(bubble::Tip::new(mark.rect, start, point));
		Some(mark)
	}

	//------------------------------------------------------------------------------
	/** クリックで指定した point にしっぽを一本追加します。描画失敗時は元の注釈と履歴を保ちます。 */
	//------------------------------------------------------------------------------
	pub(super) fn add_tip(&mut self, point: Point) -> io::Result<()> {
		// 別のドラッグ中に先端を確定しない。
		if self.drag.is_none()
			&& let Some(mark) = self.with_tip(point, point)
		{
			self.replace(Some(mark))?;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 選択した吹き出しから最後のしっぽを一本削除します。空または描画失敗時は画像と履歴を保ちます。 */
	//------------------------------------------------------------------------------
	pub(super) fn remove_tip(&mut self) -> io::Result<()> {
		// 有効な一本があるときだけ先端の列を更新する。
		if self.drag.is_none()
			&& let Some(mut mark) = self.selected().cloned()
			&& let Shape::Bubble { tips, .. } = &mut mark.shape
			&& !tips.is_empty()
		{
			Rc::make_mut(tips).pop();
			self.replace(Some(mark))?;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 同じ重なり順で選択対象を更新し、None は削除します。再描画失敗時は画像と履歴を保ちます。 */
	//------------------------------------------------------------------------------
	fn replace(&mut self, mut replacement: Option<Mark>) -> io::Result<()> {
		// 既に選択が解除されていた場合は編集を開始しない。
		let Some(index) = self.layers.selected else {
			return Ok(());
		};
		let mut image = self.layers.base.clone();
		overlay(&mut image, &self.layers.base, &self.layers.marks[..index])?;
		// 新しい形がある場合だけ差し替え後の下地を作る。
		if let Some(new) = &mut replacement {
			let before = image.clone();
			new.rect = new.draw(Rc::make_mut(&mut image), &before)?;
		}
		overlay(
			&mut image,
			&self.layers.base,
			&self.layers.marks[index + 1..],
		)?;
		self.remember(self.image.clone());
		self.image = image;
		// 削除した場合は、同じ添字に移動した別の注釈を選ばない。
		if let Some(new) = replacement {
			self.layers.marks[index] = new;
		} else {
			self.layers.marks.remove(index);
			self.layers.selected = None;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 切り抜き以外の描画道具で押した位置に既存の注釈があれば、選択操作を優先します。 */
	//------------------------------------------------------------------------------
	pub(super) fn prefer_selection(&self, point: Point) -> bool {
		!matches!(self.tool, Tool::Select | Tool::Crop)
			&& self.layers.marks.iter().rev().any(|mark| mark.hit(point))
	}

	//------------------------------------------------------------------------------
	/** 画像内の点で一操作を開始します。選択では最前面の該当注釈を固定し、ペンでは始点も描きます。 */
	//------------------------------------------------------------------------------
	pub(super) fn begin(&mut self, start: Point) {
		self.cancel();
		// 空白部分のクリックで選択を解除し、新規描画中には前の選択を残さない。
		self.layers.selected = match self.tool {
			Tool::Select => self.layers.marks.iter().rposition(|mark| mark.hit(start)),
			_ => None,
		};
		self.start_drag(start, false, None);
	}

	//------------------------------------------------------------------------------
	/** 選択中の吹き出しを保ったまま point でしっぽの追加を開始します。対象がない場合は何も変更しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn begin_tip(&mut self, point: Point) {
		// 先端を置く位置は本文から離れていてもよいため、開始位置で注釈を再選択しない。
		if self.drag.is_none() && self.tip_count().is_some() {
			self.start_drag(point, true, None);
		}
	}

	//------------------------------------------------------------------------------
	/** 操作開始時の画像と始点を保存し、しっぽの追加・サイズ変更・通常操作の種類をボタン解放まで固定します。 */
	//------------------------------------------------------------------------------
	fn start_drag(&mut self, start: Point, adding_tip: bool, grip: Option<usize>) {
		self.drag = Some(Drag {
			phase: render::Phase::default(),
			before: self.image.clone(),
			start,
			end: start,
			points: Vec::new(),
			under: None,
			moving: None,
			adding_tip,
			grip,
			failed: false,
		});
		self.preview(start);
	}

	//------------------------------------------------------------------------------
	/** 画像内の終点へ移動します。描画に失敗したときは操作前の画像を復元し、確定を防ぎます。 */
	//------------------------------------------------------------------------------
	pub(super) fn preview(&mut self, point: Point) {
		// 未捕捉の移動では画素や履歴を変えない。
		let Some(mut drag) = self.drag.take() else {
			return;
		};
		// 失敗時は一回だけ通知し、ボタン解放時に途中の画像を確定させない。
		if !drag.failed
			&& let Err(error) = self.track(&mut drag, point)
		{
			self.image = drag.before.clone();
			drag.failed = true;
			drag.moving = None;
			self.error = Some(error);
		}
		self.drag = Some(drag);
	}

	//------------------------------------------------------------------------------
	/** 始点と直前の終点から新しいプレビューを作ります。描画失敗時は呼び出し元で元に戻します。 */
	//------------------------------------------------------------------------------
	fn track(&mut self, drag: &mut Drag, point: Point) -> io::Result<()> {
		let last = std::mem::replace(&mut drag.end, point);
		let style = self.style();
		// 自由線は新しい区間だけを追加し、図形は直前の軌跡だけを下地から復元する。
		match self.tool {
			Tool::Select => {
				// 最初のクリックや変化のない終点では再合成しない。
				if last != point
					&& let Some(index) = self.layers.selected
				{
					self.move_preview(drag, index)?;
				}
			}
			Tool::Crop | Tool::Text => {}
			Tool::Bubble => {
				// マウスが同じ画素に留まる間は画像の複製と描き直しを省く。
				if last != point {
					let image = Rc::make_mut(&mut self.image);
					// 前のプレビューが残らないよう、影の範囲まで原画に戻す。
					if let Some(mut old) = placement(drag.start, last) {
						let margin = bubble::SHADOW_MARGIN;
						old.left -= margin;
						old.top -= margin;
						old.right += margin;
						old.bottom += margin;
						restore(image, &drag.before, old);
					}
					// 新しい矩形が成立したときだけ吹き出しを仮描画する。
					if let Some(rect) = placement(drag.start, point) {
						bubble::preview(image, rect, style);
					}
				}
			}
			Tool::Number => {
				// クリックでも一度だけ番号を描き、ドラッグ中は同じ番号を移動する。
				if last != point || drag.moving.is_none() {
					let image = Rc::make_mut(&mut self.image);
					// 前回の番号を復元してから新しい位置に重ねる。
					if let Some(previous) = &drag.moving {
						restore(image, &drag.before, previous.restore_area());
					}
					let mut mark = Mark {
						at: point,
						rect: bounds(point, point),
						style,
						shape: Shape::Number(self.layers.next_number),
					};
					mark.rect = mark.draw(image, &drag.before)?;
					drag.moving = Some(mark);
				}
			}
			Tool::Pen => {
				// クリックだけの線もゼロ長の線分として再描画できるようにする。
				if last != point || drag.points.is_empty() {
					// 始点を基準にしておけば移動の際に全ての点を更新する必要がない。
					if drag.points.is_empty() {
						drag.points.push((0, 0));
					}
					drag.points
						.push((point.0 - drag.start.0, point.1 - drag.start.1));
					render::pen_segment(
						Rc::make_mut(&mut self.image),
						last,
						point,
						style,
						&mut drag.phase,
					);
				}
			}
			Tool::Line
			| Tool::Arrow
			| Tool::Rectangle
			| Tool::RoundedRectangle
			| Tool::Ellipse
			| Tool::Fill
			| Tool::Highlight
			| Tool::Mosaic => {
				// 同じ終点でのボタン解放では広い塗りとモザイクを再計算しない。
				if last != point {
					let image = Rc::make_mut(&mut self.image);
					render::annotate(
						image,
						&drag.before,
						self.tool,
						drag.start,
						last,
						style,
						true,
					);
					render::annotate(
						image,
						&drag.before,
						self.tool,
						drag.start,
						point,
						style,
						false,
					);
				}
			}
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 対象より下の注釈を最初の一回だけ合成し、重なり順を変えずに移動・サイズ変更・しっぽの追加を仮表示します。 */
	//------------------------------------------------------------------------------
	fn move_preview(&mut self, drag: &mut Drag, index: usize) -> io::Result<()> {
		// 確定済みの吹き出しから毎回一本だけ伸ばし、途中の先端は引き継がない。
		let next = if drag.adding_tip {
			self.with_tip(drag.start, drag.end)
		// ハンドルの変位は押下時から測り、途中の変形による誤差を累積させない。
		} else if let Some(grip) = drag.grip {
			let delta = (drag.end.0 - drag.start.0, drag.end.1 - drag.start.1);
			self.layers.marks[index].resized(grip, delta, &drag.before)
		} else {
			let original = &self.layers.marks[index];
			let delta = (drag.end.0 - drag.start.0, drag.end.1 - drag.start.1);
			let moved = original.moved(delta, &drag.before);
			// 辺で止まったままのドラッグでは同じ画像を作り直さない。
			if drag.moving.as_ref().is_some_and(|old| old.at == moved.at) {
				return Ok(());
			}
			(moved.at != original.at).then_some(moved)
		};
		// 移動を始点に戻したときや、先端を本文内へ戻したときは開始時の画像を使う。
		let Some(mut moved) = next else {
			self.image = drag.before.clone();
			drag.moving = None;
			return Ok(());
		};
		// 移動を開始して初めて下地が必要になる。単なる選択にはこの複製が不要。
		if drag.under.is_none() {
			let mut under = self.layers.base.clone();
			overlay(&mut under, &self.layers.base, &self.layers.marks[..index])?;
			drag.under = Some(under);
		}
		// 同じドラッグの間だけ前回の下地を再利用する。
		let Some(under) = &drag.under else {
			return Ok(());
		};
		let above = &self.layers.marks[index + 1..];
		// 最前面の移動なら画像全体の再合成を避け、前回の枠だけを戻す。
		if let Some(previous) = &drag.moving
			&& above.is_empty()
		{
			restore(
				Rc::make_mut(&mut self.image),
				under,
				previous.restore_area(),
			);
		} else {
			self.image = under.clone();
		}
		moved.rect = moved.draw(Rc::make_mut(&mut self.image), under)?;
		overlay(&mut self.image, &self.layers.base, above)?;
		drag.moving = Some(moved);
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 未確定の操作があれば元画像へ戻して真を返します。取り消しとやり直しの履歴は消費しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn cancel(&mut self) -> bool {
		// 通常の捕捉解除通知では直前に確定した画像を維持する。
		let Some(drag) = self.drag.take() else {
			return false;
		};
		self.image = drag.before;
		true
	}

	//------------------------------------------------------------------------------
	/** 最終位置を反映して一操作を確定します。切り抜きは見えている画像を新しい下地にします。 */
	//------------------------------------------------------------------------------
	pub(super) fn finish(&mut self, end: Point) {
		self.preview(end);
		// 捕捉を失った後や失敗した操作では履歴を変更しない。
		let Some(drag) = self.drag.take().filter(|drag| !drag.failed) else {
			return;
		};
		// マウス移動を伴わないクリックも、ボタンを離すまでは履歴に追加しない。
		if drag.adding_tip && drag.start == end && drag.moving.is_none() {
			self.error = self.add_tip(end).err();
			return;
		}
		let start = drag.start;
		let mut rect = bounds(start, end);
		let style = self.style();
		// 切り抜きと移動は既存の注釈を置き換え、描画だけが新たな注釈を追加する。
		let shape = match self.tool {
			Tool::Select => {
				// 仮表示した移動・サイズ変更またはしっぽ一本分だけを一操作で確定する。
				if let (Some(index), Some(moved)) = (self.layers.selected, drag.moving) {
					self.remember(drag.before);
					self.layers.marks[index] = moved;
				}
				return;
			}
			Tool::Crop => {
				// 一点の誤クリックと全域の選択は無視する。
				if start == end
					|| (rect.right - rect.left == self.image.width
						&& rect.bottom - rect.top == self.image.height)
				{
					return;
				}
				let cropped = Rc::new(crop(&self.image, rect));
				self.remember(drag.before);
				self.image = cropped.clone();
				self.layers.base = cropped;
				self.layers.marks.clear();
				self.layers.selected = None;
				self.viewport = Default::default();
				return;
			}
			Tool::Text | Tool::Bubble => {
				// 本文確定前の仮画像を通常の描画として残さない。
				self.image = drag.before;
				return;
			}
			Tool::Number => {
				// 次の番号は貼り付けが確定したときに限り進める。
				if let Some(mark) = drag.moving {
					self.remember(drag.before);
					self.layers.marks.push(mark);
					self.layers.next_number = self.layers.next_number.saturating_add(1);
				}
				return;
			}
			Tool::Pen => {
				// 曲がった線や折り返しの途中の点も移動の限界と選択枠に反映する。
				for &point in &drag.points {
					let (x, y) = offset(start, point);
					rect.left = rect.left.min(x);
					rect.right = rect.right.max(x + 1);
					rect.top = rect.top.min(y);
					rect.bottom = rect.bottom.max(y + 1);
				}
				Shape::Stroke(self.tool, drag.points.into())
			}
			Tool::Line
			| Tool::Arrow
			| Tool::Rectangle
			| Tool::RoundedRectangle
			| Tool::Ellipse
			| Tool::Fill
			| Tool::Highlight
			| Tool::Mosaic => {
				// 図形の終点を始点まで戻したときはプレビューを捨てる。
				if start == end {
					self.image = drag.before;
					return;
				}
				Shape::Figure(self.tool, end)
			}
		};
		let mark = Mark {
			at: start,
			rect,
			style,
			shape,
		};
		// 仮描画で確定した不透明な画素を保ち、線や図形の外側だけに影を付ける。
		mark.stroke_shadow(Rc::make_mut(&mut self.image));
		self.remember(drag.before);
		self.layers.marks.push(mark);
	}

	//------------------------------------------------------------------------------
	/** 変更前の状態を一回だけ履歴へ積み、新しい操作の確定時だけやり直しを無効にします。 */
	//------------------------------------------------------------------------------
	fn remember(&mut self, image: Rc<Shot>) {
		self.redo.clear();
		self.undo.push_back(Snapshot {
			image,
			layers: self.layers.clone(),
		});
		let mut bytes: usize = self.undo.iter().map(|state| state.image.pixels.len()).sum();
		// 大きな画面でも直前の一操作は必ず残し、それ以外は件数と画像容量で制限する。
		while self.undo.len() > 1 && (self.undo.len() > MAX_UNDO || bytes > UNDO_BYTES) {
			// 同じ下地や自由線は残りの履歴が引き続き共有する。
			if let Some(old) = self.undo.pop_front() {
				bytes -= old.image.pixels.len();
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 画像と注釈を一組で交換し、反対側の履歴に置く以前の状態を返します。 */
	//------------------------------------------------------------------------------
	fn swap(&mut self, snapshot: Snapshot) -> Snapshot {
		// 切り抜きや拡縮で寸法が変わるときだけ表示位置と倍率を初期化する。
		if self.image.width != snapshot.image.width || self.image.height != snapshot.image.height {
			self.viewport = Default::default();
		}
		Snapshot {
			image: std::mem::replace(&mut self.image, snapshot.image),
			layers: std::mem::replace(&mut self.layers, snapshot.layers),
		}
	}

	//------------------------------------------------------------------------------
	/** 進行中の操作か最後の一操作を戻します。空の履歴では画像を保ちます。 */
	//------------------------------------------------------------------------------
	pub(super) fn undo(&mut self) {
		// ドラッグ取消と直前の編集の取り消しを一度に行わない。
		if !self.cancel()
			&& let Some(snapshot) = self.undo.pop_back()
		{
			let current = self.swap(snapshot);
			self.redo.push_back(current);
		}
	}

	//------------------------------------------------------------------------------
	/** 取り消した一操作を戻します。進行中の操作や空の履歴ではやり直しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn redo(&mut self) {
		// 復元時は既に確定した画像を戻すだけで、文字や番号の再描画に依存しない。
		if self.drag.is_none()
			&& let Some(snapshot) = self.redo.pop_back()
		{
			let current = self.swap(snapshot);
			self.undo.push_back(current);
		}
	}
}

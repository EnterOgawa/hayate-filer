//------------------------------------------------------------------------------
/*!
 * - ファイル: geometry.rs
 * - 概要: PDF の表示ページと本文描画命令の位置を求め、追記用の文字行列を作ります。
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

use lopdf::{Dictionary, Document, Object, ObjectId, content::Operation};
use std::collections::BTreeMap;

/// PDF の順序で並べたアフィン変換の係数です。
type Matrix = [f32; 6];

// 文字オブジェクト先頭の文字行列と行頭行列。
const IDENTITY: Matrix = [1., 0., 0., 1., 0., 0.];

// 破損したページで親の探索と描画状態の退避が増え続けるのを防ぐ。
const MAX_DEPTH: usize = 256;

/// 回転・切り抜き済みページの左上を原点とする表示座標系です。
#[derive(Clone, Copy, Debug)]
pub(super) struct Page {
	/// 表示幅（ポイント）。
	pub(super) width: f32,
	/// 表示高（ポイント）。
	pub(super) height: f32,
	/// PDF の既定のユーザー空間を表示座標へ移す行列です。
	view: Matrix,
}

/// 一つの描画命令について、選択範囲と入力欄を合わせる位置を保持します。
pub(super) struct Placement {
	/// 表示矩形の左・上・右・下（pt）です。
	pub(super) area: [f32; 4],
	/// 正立した横書きの基準線の Y 座標と 1 em の高さ（pt）です。
	pub(super) baseline: Option<(f32, f32)>,
}

//------------------------------------------------------------------------------
/** `outer` の座標系で `inner` を適用する合成行列を返します。 */
//------------------------------------------------------------------------------
fn compose([a, b, c, d, e, f]: Matrix, [u, v, w, z, x, y]: Matrix) -> Matrix {
	[
		a * u + c * v,
		b * u + d * v,
		a * w + c * z,
		b * w + d * z,
		a * x + c * y + e,
		b * x + d * y + f,
	]
}

//------------------------------------------------------------------------------
/** `matrix` の局所座標で原点を `x`, `y` だけ移動した行列を返します。 */
//------------------------------------------------------------------------------
fn shift(matrix: Matrix, x: f32, y: f32) -> Matrix {
	compose(matrix, [1., 0., 0., 1., x, y])
}

//------------------------------------------------------------------------------
/** `doc` の `values` から有限な数を順に読み、個数違いや参照切れでは `None` を返します。 */
//------------------------------------------------------------------------------
fn numbers<const N: usize>(doc: &Document, values: &[Object]) -> Option<[f32; N]> {
	let values: &[Object; N] = values.try_into().ok()?;
	let mut result = [0.; N];
	// ページ枠では配列内の数値自体も間接参照にできる。
	for (out, object) in result.iter_mut().zip(values) {
		*out = doc.dereference(object).ok()?.1.as_float().ok()?;
	}
	result.iter().all(|n| n.is_finite()).then_some(result)
}

impl Page {
	//------------------------------------------------------------------------------
	/** `doc` のページ `id` の表示枠を継承し、親の循環や不正な寸法・回転時は `None` を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn new(doc: &Document, id: ObjectId) -> Option<Self> {
		let mut node = doc.get_dictionary(id).ok()?;
		// UserUnit はページ固有で、親の指定を継承しない。
		let unit = if node.has(b"UserUnit") {
			node.get_deref(b"UserUnit", doc).ok()?.as_float().ok()?
		} else {
			1.
		};
		let (mut media, mut crop, mut rotation) = (None, None, None);
		let mut depth = 0;
		// 親をたどり切るか、破損した循環参照の探索上限に達するまで継承する。
		loop {
			depth += 1;
			// ページツリーの深さを制限し、同じ辞書の無限走査を防ぐ。
			if depth > MAX_DEPTH {
				return None;
			}
			// ページ枠の対角二点を正規化し、子で上書き済みの枠は維持する。
			for (key, target) in [
				(b"MediaBox".as_slice(), &mut media),
				(b"CropBox", &mut crop),
			] {
				// 不正な数値を別の枠で補って誤った位置へ追記しない。
				if target.is_none() && node.has(key) {
					let values = node.get_deref(key, doc).ok()?.as_array().ok()?;
					let [x, y, u, v] = numbers(doc, values)?;
					*target = Some([x.min(u), y.min(v), x.max(u), y.max(v)]);
				}
			}
			// 負の回転角も時計回りの一周以内に揃える。
			if rotation.is_none() && node.has(b"Rotate") {
				rotation = Some(
					node.get_deref(b"Rotate", doc)
						.ok()?
						.as_i64()
						.ok()?
						.rem_euclid(360),
				);
			}
			// 最上位の辞書で探索を終える。
			if !node.has(b"Parent") {
				break;
			}
			node = node.get_deref(b"Parent", doc).ok()?.as_dict().ok()?;
		}

		let [x, y, u, v] = media?;
		let [l, b, r, t] = crop.unwrap_or([x, y, u, v]);
		let (left, bottom, right, top) = (x.max(l), y.max(b), u.min(r), v.min(t));
		let (w, h) = ((right - left) * unit, (top - bottom) * unit);
		// 入力位置から逆変換できないページを編集に使わない。
		if ![unit, w, h].iter().all(|&n| n.is_finite() && n > 0.) || !(unit * unit).is_normal() {
			return None;
		}
		// 回転後の左上を原点とし、表示時の下方向を正とする。
		let (width, height, view) = match rotation.unwrap_or(0) {
			0 => (w, h, [1., 0., 0., -1., -left, top]),
			90 => (h, w, [0., 1., 1., 0., -bottom, -left]),
			180 => (w, h, [-1., 0., 0., 1., right, -bottom]),
			270 => (h, w, [0., -1., -1., 0., top, right]),
			_ => return None,
		};
		let view = view.map(|n| n * unit);
		view.iter().all(|n| n.is_finite()).then_some(Self {
			width,
			height,
			view,
		})
	}

	//------------------------------------------------------------------------------
	/** 左上から有限の `x`, `y` ポイントをベースライン始点とする初期描画状態用の横書き `Tm` を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn matrix(&self, x: f32, y: f32) -> [f32; 6] {
		let [a, b, c, d, e, f] = self.view;
		// 直交する二軸の逆変換に、文字の上方向を正に戻す反転を加える。
		let scale = a * a + b * b;
		[
			a / scale,
			c / scale,
			-b / scale,
			-d / scale,
			(a * (x - e) + b * (y - f)) / scale,
			(c * (x - e) + d * (y - f)) / scale,
		]
	}

	//------------------------------------------------------------------------------
	/** `doc` のページ `id` の `ops` から可視本文の添字と選択範囲・横書き基準線を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn areas(
		&self,
		doc: &Document,
		id: ObjectId,
		ops: &[Operation],
	) -> BTreeMap<usize, Placement> {
		let fonts = doc.get_page_fonts(id).unwrap_or_default();
		let mut metrics = BTreeMap::new();
		let mut areas = BTreeMap::new();
		let mut stack = Vec::new();
		let mut state = Graphics {
			transform: self.view,
			scale: 1.,
			..Default::default()
		};
		// 文字行列と行頭行列は q/Q の保存対象外。次の行は文字送り前の行頭を基準にする。
		let (mut text, mut line) = (None, IDENTITY);
		// 元の命令番号を変えず、文字の位置を動かすすべての命令を先頭から適用する。
		for (index, op) in ops.iter().enumerate() {
			let args = op.operands.as_slice();
			let value = || args.first().and_then(|o| o.as_float().ok()).unwrap_or(0.);
			// 描画状態、文字状態、文字列の描画を PDF の命令ごとに更新する。
			match op.operator.as_str() {
				"q" if stack.len() >= MAX_DEPTH => break,
				"q" => stack.push(state),
				"Q" => state = stack.pop().unwrap_or(state),
				"cm" => {
					// 不完全な座標変換の先に選択範囲を作らない。
					let Some(matrix) = numbers(doc, args) else {
						break;
					};
					state.transform = compose(state.transform, matrix);
				}
				"BT" => {
					line = IDENTITY;
					text = Some(line);
				}
				"ET" => text = None,
				"Tf" => {
					state.font = args
						.first()
						.and_then(|o| o.as_name().ok())
						.unwrap_or_default();
					state.size = args.get(1).and_then(|o| o.as_float().ok()).unwrap_or(0.);
				}
				"Tc" => state.spacing = value(),
				"Tw" => state.word = value(),
				"Tz" => state.scale = value() / 100.,
				"Ts" => state.rise = value(),
				"TL" => state.leading = value(),
				"Tr" => state.hidden = matches!(args.first(), Some(Object::Integer(3 | 7))),
				"Tm" if text.is_some() => {
					text = numbers(doc, args);
					line = text.unwrap_or(IDENTITY);
				}
				"Td" | "TD" if text.is_some() => {
					// 不明な行頭から後続の本文位置を推測しない。
					let Some([x, y]) = numbers(doc, args) else {
						text = None;
						continue;
					};
					// TD は以後の改行幅も設定する。
					if op.operator == "TD" {
						state.leading = -y;
					}
					line = shift(line, x, y);
					text = Some(line);
				}
				"T*" | "'" | "\"" | "Tj" | "TJ" => {
					// 文字オブジェクト外の断片は選択させない。
					let Some(position) = &mut text else { continue };
					// 引用符による描画は改行を先に反映する。
					if matches!(op.operator.as_str(), "T*" | "'" | "\"") {
						line = shift(line, 0., -state.leading);
						*position = line;
					}
					// 二重引用符では単語間隔・字間も次の命令へ引き継ぐ。
					if let ("\"", [word, spacing, _]) = (op.operator.as_str(), args) {
						state.word = word.as_float().unwrap_or(0.);
						state.spacing = spacing.as_float().unwrap_or(0.);
					}
					// T* は改行だけで文字を持たない。
					let Some(body) = args.last() else { continue };
					let font = metrics
						.entry(state.font)
						.or_insert_with(|| Metrics::new(doc, fonts.get(state.font).copied()));
					// 不可視文字にも送りを適用した後で、表示できる部分だけを記録する。
					if let Some(mut placement) = state.show(font, position, body) {
						let [l, t, r, b] = placement.area;
						let area = [l.max(0.), t.max(0.), r.min(self.width), b.min(self.height)];
						// 切り抜きの外側にある本文をページ端で選択させない。
						if area[0] < area[2] && area[1] < area[3] {
							placement.area = area;
							areas.insert(index, placement);
						}
					}
				}
				_ => (),
			}
		}
		areas
	}
}

/// q/Q で保存・復元する座標変換と文字の表示状態です。
#[derive(Clone, Copy, Default)]
struct Graphics<'a> {
	/// 現在のユーザー空間から表示ページへの変換です。
	transform: Matrix,
	/// 命令列から借用した書体の資源名です。
	font: &'a [u8],
	/// 文字サイズ（文字空間の単位）。
	size: f32,
	/// 水平方向の伸縮率です。
	scale: f32,
	/// 字間に追加する距離です。
	spacing: f32,
	/// 1 バイトの空白に追加する距離です。
	word: f32,
	/// ベースラインから上方向の補正値です。
	rise: f32,
	/// 改行で下へ移動する距離です。
	leading: f32,
	/// 不可視またはクリッピングだけの描画を表します。
	hidden: bool,
}

impl Graphics<'_> {
	//------------------------------------------------------------------------------
	/** `font` と `body` で `position` を進め、矩形と基準線を返します。空や非表示では `None` です。 */
	//------------------------------------------------------------------------------
	fn show(&self, font: &Metrics<'_>, position: &mut Matrix, body: &Object) -> Option<Placement> {
		// Tj と TJ を共通の要素列として扱う。TJ の数値は描画領域には含めない。
		let parts = match body {
			Object::Array(parts) => parts.as_slice(),
			_ => std::slice::from_ref(body),
		};
		let mut pen = 0_f32;
		let mut start = f32::INFINITY;
		let mut end = f32::NEG_INFINITY;
		// 配列途中の送り戻しを考慮し、実際に文字を置いた範囲を集める。
		for part in parts {
			// 数値は 1/1000 em 単位で書字方向の座標から減算する。
			if let Ok(amount) = part.as_float() {
				pen -= amount * self.size / 1000.;
				continue;
			}
			// 単純フォントは 1 バイト、Identity 等の複合フォントは 2 バイトずつ数える。
			for bytes in part.as_str().ok()?.chunks(font.code_len) {
				// 末尾で分断された CID を別の文字として扱わない。
				let code = match *bytes {
					[byte] if font.code_len == 1 => u16::from(byte),
					[hi, lo] => u16::from_be_bytes([hi, lo]),
					_ => return None,
				};
				let next = pen + self.size * font.advance(code) / 1000.;
				start = start.min(pen).min(next);
				end = end.max(pen).max(next);
				pen = next + self.spacing;
				// 2 バイト符号中の 0x20 には単語間隔を付けない。
				if bytes == b" " {
					pen += self.word;
				}
			}
		}
		let [a, b, c, d, x, y] = compose(self.transform, *position);
		// 縦書きは行の中心を通る縦軸を基準とし、横書きでは高さに書体の上下端を使う。
		let (x0, y0, x1, y1) = if font.direction == Direction::Vertical {
			*position = shift(*position, 0., pen);
			let half = self.size * self.scale * 0.5;
			(-half, start + self.rise, half, end + self.rise)
		} else {
			*position = shift(*position, pen * self.scale, 0.);
			(
				start * self.scale,
				font.descent * self.size + self.rise,
				end * self.scale,
				font.ascent * self.size + self.rise,
			)
		};
		// 空文字と非表示の文字には選択矩形を作らない。
		if self.hidden || start >= end {
			return None;
		}
		// 回転・斜体・鏡映で対角二点が矩形の端に来なくても、四隅すべてを囲む。
		let area = [
			x + (a * x0).min(a * x1) + (c * y0).min(c * y1),
			y + (b * x0).min(b * x1) + (d * y0).min(d * y1),
			x + (a * x0).max(a * x1) + (c * y0).max(c * y1),
			y + (b * x0).max(b * x1) + (d * y0).max(d * y1),
		];
		// 字形の上下端や用紙による切り抜きとは独立に、描画時の原点と縦の倍率を使う。
		let baseline_y = y + d * self.rise;
		let em = -d * self.size;
		// 左から右へ水平に進む正立した本文だけを入力欄に合わせる。回転の丸め誤差は許容する。
		let baseline = (font.direction == Direction::Horizontal
			&& b.abs() <= a.abs() * f32::EPSILON * 8.
			&& a * self.scale * self.size > 0.
			&& baseline_y.is_finite()
			&& em.is_finite()
			&& em > 0.)
			.then_some((baseline_y, em));
		area.iter()
			.all(|n| n.is_finite())
			.then_some(Placement { area, baseline })
	}
}

/// 横書きの基準線を確定できるか判断するための書字方向です。
#[derive(PartialEq, Eq)]
enum Direction {
	/// 単純書体または横書き用 CMap です。
	Horizontal,
	/// 縦書き用 CMap です。
	Vertical,
	/// 独自の CMap など、方向を確定できない書体です。
	Unknown,
}

/// ページで使う書体の寸法です。幅の列は PDF の配列を借用し、範囲を展開しません。
struct Metrics<'a> {
	/// 一符号のバイト数です。
	code_len: usize,
	/// 符号化方式から判定した書字方向です。
	direction: Direction,
	/// ベースラインから上端までの em 比です。
	ascent: f32,
	/// ベースラインから下端までの符号付き em 比です。
	descent: f32,
	/// 符号範囲の先頭に対する終端と、共通幅または幅の配列です。
	widths: BTreeMap<u16, (u16, &'a Object)>,
	/// 幅の指定がない符号の送り（1/1000 em）。
	default_width: f32,
	/// 幅表を省略した標準欧文書体で字種による幅の差を見積もります。
	proportional: bool,
}

impl<'a> Metrics<'a> {
	//------------------------------------------------------------------------------
	/** `doc` 内の `font` の幅表を借用し、未指定の寸法を近似値で補って返します。 */
	//------------------------------------------------------------------------------
	fn new(doc: &'a Document, font: Option<&'a Dictionary>) -> Self {
		let get = |key: &[u8]| font?.get_deref(key, doc).ok();
		let composite = get(b"Subtype").and_then(|o| o.as_name().ok()) == Some(b"Type0");
		let encoding = get(b"Encoding")
			.and_then(|o| o.as_name().ok())
			.unwrap_or_default();
		// 複合書体は子の CIDFont に寸法を持つ。
		let source = if composite {
			get(b"DescendantFonts")
				.and_then(|o| o.as_array().ok()?.first())
				.and_then(|o| doc.dereference(o).ok()?.1.as_dict().ok())
		} else {
			font
		};
		let entry = |key: &[u8]| source?.get_deref(key, doc).ok();
		let descriptor = entry(b"FontDescriptor").and_then(|o| o.as_dict().ok());
		let metric = |key: &[u8]| descriptor?.get_deref(key, doc).ok()?.as_float().ok();
		let mut widths = BTreeMap::new();
		// W の二形式を範囲のまま登録し、幅が一定の大きな範囲の展開を避ける。
		if composite && encoding == b"Identity-H" {
			let mut rest = entry(b"W")
				.and_then(|o| o.as_array().ok())
				.map_or(&[][..], Vec::as_slice);
			// 一組ずつ終端まで読み、不完全な組以降には既定幅を用いる。
			while let [first, second, tail @ ..] = rest {
				// CID の範囲外の数値は切り詰めない。
				let Some(first) = first.as_i64().ok().and_then(|n| u16::try_from(n).ok()) else {
					break;
				};
				// 個別の幅配列か終端と共通幅の組かを判定する。
				match doc.dereference(second).map(|(_, o)| o) {
					Ok(array @ Object::Array(_)) => {
						widths.insert(first, (u16::MAX, array));
						rest = tail;
					}
					Ok(Object::Integer(last)) => {
						// 共通幅を欠く不正な範囲は使用しない。
						let (Ok(last), [width, remaining @ ..]) = (u16::try_from(*last), tail)
						else {
							break;
						};
						widths.insert(first, (last, width));
						rest = remaining;
					}
					_ => break,
				}
			}
		// 単純書体は最初の文字コードから始まる一つの配列を使う。
		} else if !composite && let Some(values) = entry(b"Widths") {
			let first = entry(b"FirstChar")
				.and_then(|o| u16::try_from(o.as_i64().ok()?).ok())
				.unwrap_or(0);
			widths.insert(first, (255, values));
		}
		let name = get(b"BaseFont")
			.and_then(|o| o.as_name().ok())
			.unwrap_or_default();
		// 単純書体は半角程度、CIDFont は全角を既定の近似幅にする。Courier は固定幅。
		let default_width = if composite {
			entry(b"DW")
				.and_then(|o| o.as_float().ok())
				.unwrap_or(1000.)
		// Courier 系の既定幅には等幅書体の 600 単位を使う。
		} else if name.starts_with(b"Courier") {
			600.
		} else {
			metric(b"MissingWidth").filter(|n| *n > 0.).unwrap_or(550.)
		};
		Self {
			// CID の符号を 2 バイト単位で近似し、単純書体は 1 バイトで処理する。
			code_len: if composite { 2 } else { 1 },
			// 書字方向を特定できない複合書体は選択範囲だけを推定する。
			direction: match encoding {
				_ if !composite || encoding.ends_with(b"-H") => Direction::Horizontal,
				_ if encoding.ends_with(b"-V") => Direction::Vertical,
				_ => Direction::Unknown,
			},
			ascent: metric(b"Ascent").filter(|n| *n > 0.).unwrap_or(800.) / 1000.,
			descent: metric(b"Descent").unwrap_or(-200.).abs() / -1000.,
			proportional: !composite
				&& widths.is_empty()
				&& (name.starts_with(b"Helvetica") || name.starts_with(b"Times-")),
			widths,
			default_width,
		}
	}

	//------------------------------------------------------------------------------
	/** `code` の送りを 1/1000 em 単位で返します。未登録時は既定幅、縦書きでは下向き一文字分です。 */
	//------------------------------------------------------------------------------
	fn advance(&self, code: u16) -> f32 {
		// 縦書きの原点は上にあり、次の文字へは負の方向に進む。
		if self.direction == Direction::Vertical {
			return -1000.;
		}
		// 省略可能な欧文の幅表がなければ、幅の狭い文字や大文字の連続による位置ずれを抑える。
		if self.proportional
			&& let Ok(byte) = u8::try_from(code)
		{
			// 字形の幅が近い半角英数と記号をまとめ、未分類の字は平均幅で扱う。
			return match byte {
				b'i' | b'j' | b'l' => 222.,
				b' ' | b'.' | b',' | b':' | b';' | b'!' | b'f' | b't' | b'I' => 278.,
				b'r' | b'(' | b')' | b'-' => 333.,
				b'c' | b's' | b'v' | b'x' | b'y' | b'z' => 500.,
				b'm' | b'M' => 833.,
				b'W' => 944.,
				b'w' | b'H' | b'N' | b'U' => 722.,
				b'G' | b'O' | b'Q' => 778.,
				letter if letter.is_ascii_uppercase() => 667.,
				_ => self.default_width,
			};
		}
		// 符号を超えない最後の開始位置を引き、範囲外の符号には既定幅を使う。
		let Some((&first, &(last, value))) = self.widths.range(..=code).next_back() else {
			return self.default_width;
		};
		// 固定幅と符号順の配列を共通の単位で読む。
		let width = match value {
			Object::Array(values) => values.get(usize::from(code - first)),
			_ => (code <= last).then_some(value),
		};
		width
			.and_then(|o| o.as_float().ok())
			.unwrap_or(self.default_width)
	}
}

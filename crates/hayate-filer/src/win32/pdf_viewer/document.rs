//------------------------------------------------------------------------------
/*!
 * - ファイル: document.rs
 * - 概要: PDF 本文の行単位の抽出、置換、書式変更、追加、プレビューと別名保存を行います。
 * - バージョン: 01.04.01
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
	codec::{Codec, MAX_TEXT_BYTES},
	font::Font,
	geometry::Page,
};
use lopdf::{
	Dictionary, Document, LoadOptions, Object, ObjectId, Stream,
	content::{Content, Operation},
};
use std::{
	collections::BTreeMap,
	fs::{self, File},
	io::{self, Read, Write},
	path::Path,
	sync::Arc,
};

/// 読み込み時点のページと描画命令に対応する一つの本文です。
pub(super) struct Row {
	/// 1 から始まるページ番号です。
	pub(super) page: u32,
	/// 元の文字列です。
	pub(super) text: String,
	/// ページ左上からの表示範囲（左・上・右・下、pt）。位置不明の場合は `None` です。
	pub(super) area: Option<[f32; 4]>,
	/// 用紙上端からの基準線と変換後の 1 em の高さ（pt）。正立した横書きのみ取得します。
	pub(super) baseline: Option<(f32, f32)>,
	/// 入力欄の書体を選ぶための BaseFont 名です。取得できない場合は空文字です。
	pub(super) base_font: String,
	/// 表示順に依存しないページ識別子です。
	id: ObjectId,
	/// ページの内容ストリーム中の先頭の描画命令位置です。
	index: usize,
	/// 同じ行の後続の描画命令位置です。途中の座標変換・書体指定は含めません。
	continuations: Vec<usize>,
	/// 置換範囲で使用中のフォント名です。
	font: Vec<u8>,
	/// 原文の `Tf` の文字サイズです。一時的に書体やサイズを切り替えた後に復帰します。
	size: Object,
}

/// 変更前の文書と表示する文字列を共有し、元ファイルを再度読みません。
pub(super) struct Source {
	/// 原文の構造を保持します。
	doc: Document,
	/// ページ順、描画順の本文です。
	pub(super) rows: Vec<Row>,
	/// 各ページの座標系です。0 番目は第 1 ページで、解析不能なページは `None` です。
	pub(super) pages: Vec<Option<Page>>,
}

/// 編集パネルから保存スレッドへ渡す行別の変更です。
pub(super) type Changes = BTreeMap<usize, Change>;

/// 既存の本文行に適用する変更です。
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Change {
	/// 編集後の UTF-8 文字列です。文字とサイズを保つ場合は元の描画命令を使用します。
	pub(super) text: String,
	/// 横書き本文の用紙上での 1 em の高さ（1～300 pt）。`None` のときは元のサイズを使います。
	pub(super) size: Option<f32>,
	/// 塗りと輪郭の重ね描きで太字にします。無効のときは元の描画方法を使います。
	pub(super) bold: bool,
	/// 文字色（0xRRGGBB）です。`None` のときは原文の色を使います。
	pub(super) color: Option<u32>,
}

/// ページ上に新しく配置する横書きの本文です。
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Addition {
	/// 1 から始まるページ番号です。
	pub(super) page: u32,
	/// ページ左端からの文字の開始位置（pt）です。
	pub(super) x: f32,
	/// ページ上端からのベースライン位置（pt）です。
	pub(super) y: f32,
	/// 文字の大きさ（pt）です。
	pub(super) size: f32,
	/// 追加する一行分の UTF-8 文字列です。
	pub(super) text: String,
	/// 塗りと輪郭の重ね描きで太字にします。
	pub(super) bold: bool,
	/// 文字色（0xRRGGBB）です。`None` のときは黒を使います。
	pub(super) color: Option<u32>,
}

/// 既存の表示命令に適用する文字と書式の変更です。
struct Replacement<'a> {
	/// 置換対象を指定する元の行です。
	row: &'a Row,
	/// 文字の描画命令に適用する変更です。
	text: TextEdit<'a>,
	/// 変換後の `Tf` の文字サイズです。変更しないときは `None` です。
	size: Option<Object>,
	/// 変更行の太字指定です。
	bold: bool,
	/// 変更行の文字色（0xRRGGBB）です。
	color: Option<u32>,
}

/// 既存の文字の描画命令をどう更新するかを表します。
enum TextEdit<'a> {
	/// 文字の描画命令とオペランドを保持します。
	Keep,
	/// 元の書体で表示する文字コードです。
	Encoded(Vec<u8>),
	/// 代替書体で符号化する文字列です。
	Fallback(&'a str),
}

/// 一つのページに反映する置換と追加の組です。
#[derive(Default)]
struct PageEdits<'a> {
	/// 内容ストリームの命令順に保持する置換です。
	replacements: Vec<Replacement<'a>>,
	/// 同じページに配置する文字列と対応する座標系です。
	additions: Vec<(&'a Addition, &'a Page)>,
}

//------------------------------------------------------------------------------
/** PDF の構造異常を呼び出し元で扱えるエラーに変換します。 */
//------------------------------------------------------------------------------
fn invalid(_: lopdf::Error) -> io::Error {
	io::ErrorKind::InvalidData.into()
}

//------------------------------------------------------------------------------
/** 不完全な展開結果でページを置換しないよう、全ストリームを検査して命令を読みます。 */
//------------------------------------------------------------------------------
fn content(doc: &Document, id: ObjectId) -> lopdf::Result<Content> {
	let mut data = Vec::new();
	// ページに属する描画ストリームを記載順に連結する。
	for key in doc.get_page_contents(id) {
		let stream = doc.get_object(key)?.as_stream()?;
		let remaining = (16_usize * 1024 * 1024).saturating_sub(data.len());
		let bytes = stream.get_plain_content_with_limit(remaining)?;
		// 圧縮解除後の合計がページ単位の上限を超えたら編集を止める。
		if bytes.len() > remaining {
			return Err(lopdf::Error::IO(io::ErrorKind::FileTooLarge.into()));
		}
		data.extend_from_slice(&bytes);
		data.push(b'\n');
	}
	Content::decode_strict(&data)
}

//------------------------------------------------------------------------------
/** 表示文字列を復号します。TJ の字間調整値は文字として扱いません。 */
//------------------------------------------------------------------------------
fn body(op: &Operation, codec: &Codec<'_>) -> Option<String> {
	let value = op.operands.last()?;
	match op.operator.as_str() {
		"Tj" | "'" | "\"" => codec.decode(value.as_str().ok()?),
		"TJ" => {
			let mut text = String::new();
			// 文字列と間隔指定が混在する TJ 配列から文字部分を順に集める。
			for part in value.as_array().ok()? {
				match part {
					Object::Integer(_) | Object::Real(_) => (),
					Object::String(bytes, _) => {
						text.push_str(&codec.decode(bytes)?);
						// 連結後も一行の上限を適用し、大きすぎる命令を編集候補から外す。
						if text.len() > super::codec::MAX_TEXT_BYTES {
							return None;
						}
					}
					_ => return None,
				}
			}
			Some(text)
		}
		_ => None,
	}
}

//------------------------------------------------------------------------------
/**
 * 同一ページの直前の `row` に、`index` 番目の横書きの `text` を結合できた場合だけ真を返します。
 * `placement` の基準線と表示範囲を比較し、行間、列間、重ね描きや不明な位置をまたぎません。
 * `operations` に別の本文や図形が介在する場合と編集欄の上限を超える場合も元の行を保ちます。
 */
//------------------------------------------------------------------------------
fn join_line(
	row: &mut Row,
	index: usize,
	text: &str,
	placement: &super::geometry::Placement,
	operations: &[Operation],
) -> bool {
	// 横書きと判断できる可視本文だけをまとめる。
	let (Some(area), Some((y, em)), Some((next_y, height))) =
		(row.area, row.baseline, placement.baseline)
	else {
		return false;
	};
	let [left, top, right, bottom] = placement.area;
	let gap = (left - area[2]) / em;
	let previous = row.continuations.last().copied().unwrap_or(row.index);
	// 幅表の近似誤差を許しながら、大きな余白や重なる別項目を一つの入力欄にしない。
	if (next_y - y).abs() > em * 0.08
		|| (height - em).abs() > em * 0.1
		|| !(-0.25..=0.65).contains(&gap)
		|| right <= area[2]
		|| operations[previous + 1..index].iter().any(|op| {
			!matches!(
				op.operator.as_str(),
				"BT" | "ET"
					| "Tf"
					| "Tm"
					| "Td"
					| "TD"
					| "Tc"
					| "Tw"
					| "Tz"
					| "TL"
					| "Ts"
					| "Tr"
					| "q"
					| "Q"
					| "cm"
					| "g"
					| "G"
					| "rg"
					| "RG"
					| "k"
					| "K"
					| "cs"
					| "CS"
					| "sc"
					| "SC"
					| "scn"
					| "SCN"
					| "w"
					| "BMC"
					| "BDC"
					| "EMC"
			)
		}) {
		return false;
	}
	// 欧文の単語間隔だけを空白で補い、和文と英数字の切り替わりに空白を増やさない。
	let space = gap >= 0.2
		&& row.text.ends_with(|c: char| c.is_ascii_alphanumeric())
		&& text.starts_with(|c: char| c.is_ascii_alphanumeric());
	// 分割前の命令単位で検査した長さを、結合した行にも適用する。
	if row.text.len() + text.len() + usize::from(space) > MAX_TEXT_BYTES {
		return false;
	}
	// 原文中の明示的な空白はそのまま保持する。
	if space {
		row.text.push(' ');
	}
	row.text.push_str(text);
	row.area = Some([
		area[0].min(left),
		area[1].min(top),
		right,
		area[3].max(bottom),
	]);
	row.continuations.push(index);
	true
}

//------------------------------------------------------------------------------
/**
 * `doc` のページ番号 `page`、オブジェクト `id` について、編集可能な本文を `rows` に追加します。
 * 入力欄の書体名を取得し、`geometry` がある場合は同じ基準線上で隣接する横書き本文をまとめます。
 *
 * # Errors
 *
 * 行数の上限を超えた場合はエラーを返します。呼び出し元は前後のページを含め収集した行を破棄します。
 */
//------------------------------------------------------------------------------
fn scan(
	doc: &Document,
	page: u32,
	id: ObjectId,
	geometry: Option<&Page>,
	rows: &mut Vec<Row>,
) -> io::Result<()> {
	// 内容や書体を解釈できないページを飛ばし、他ページの抽出は続ける。
	let (Ok(data), Ok(fonts)) = (content(doc, id), doc.get_page_fonts(id)) else {
		return Ok(());
	};
	// インライン画像と代替テキストは再符号化で内容が変わり得るためページ単位で保護する。
	if data.operations.iter().any(|op| {
		op.operator == "BI"
			|| op
				.operands
				.iter()
				.any(|o| o.as_dict().is_ok_and(|d| d.has(b"ActualText")))
	}) {
		return Ok(());
	}
	let areas = geometry.map(|page| page.areas(doc, id, &data.operations));
	let mut codecs = BTreeMap::new();
	let mut state = (None, false);
	let mut stack = Vec::new();
	let mut inside = false;
	// 元の描画順に各命令の書体と表示状態を追い、隣り合う行の境界を判定する。
	for (index, op) in data.operations.iter().enumerate() {
		match op.operator.as_str() {
			"BT" => inside = true,
			"ET" => inside = false,
			"q" => stack.push(state.clone()),
			"Q" => state = stack.pop().unwrap_or_default(),
			// 不可視文字とクリッピング用の文字は置換対象から除く。
			"Tr" => state.1 = !matches!(op.operands.first(), Some(Object::Integer(0..=2))),
			// 外部のグラフィックス状態で書体が変わり得るため、次の Tf で特定し直す。
			"gs" => state.0 = None,
			"Tf" => {
				// 不正な書体指定を直前の書体のまま復号しない。
				state.0 = match op.operands.as_slice() {
					[Object::Name(name), size] if size.as_float().is_ok() => {
						Some((name.clone(), size.clone()))
					}
					_ => None,
				}
			}
			"Tj" | "TJ" | "'" | "\"" if inside && !state.1 => {
				// 使用中の書体が分からない文字列は誤変換を避けて除外する。
				let Some((name, size)) = &state.0 else {
					continue;
				};
				// 同じ書体の辞書を繰り返し解析せず、表示用の名前を保存時の資源名と区別する。
				let Some((codec, base_font)) = codecs.entry(name.clone()).or_insert_with(|| {
					let font = fonts.get(name)?;
					let base_font = font
						.get_deref(b"BaseFont", doc)
						.and_then(Object::as_name)
						.ok()
						.and_then(|bytes| std::str::from_utf8(bytes).ok())
						.unwrap_or_default();
					Some((Codec::new(doc, font)?, base_font))
				}) else {
					continue;
				};
				// 完全に復号できる本文だけを一覧に出す。
				let Some(text) = body(op, codec) else {
					continue;
				};
				// 文字列単独でも編集できない命令は結合しない。
				if text.is_empty()
					|| text.chars().any(char::is_control)
					|| text.len() > MAX_TEXT_BYTES
				{
					continue;
				}
				let placement = areas.as_ref().and_then(|ranges| ranges.get(&index));
				// 文字単位に分割された文も行頭の命令に対応付け、独立した空白命令を取り込む。
				if let (Some(row), Some(placement)) = (rows.last_mut(), placement)
					&& row.page == page
					&& row.id == id
					&& join_line(row, index, &text, placement, &data.operations)
				{
					continue;
				}
				// 空白だけの独立行は選択対象にしない。
				if text.trim().is_empty() {
					continue;
				}
				// 編集欄数の上限を超えたページでは部分結果を使わない。
				if rows.len() >= 100_000 {
					return Err(io::ErrorKind::FileTooLarge.into());
				}
				rows.push(Row {
					page,
					text,
					area: placement.map(|p| p.area),
					baseline: placement.and_then(|p| p.baseline),
					base_font: (*base_font).to_owned(),
					id,
					index,
					continuations: Vec::new(),
					font: name.clone(),
					size: size.clone(),
				});
			}
			_ => (),
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 作業スレッドで `path` の原文を読み込み、本文とページ座標系を共有できる状態で返します。
 *
 * # Errors
 *
 * 署名・暗号化文書、上限超過、読み込みや解析の失敗時は元ファイルを保ち、部分結果を返しません。
 */
//------------------------------------------------------------------------------
pub(super) fn load(path: &Path) -> io::Result<Arc<Source>> {
	const MAX: u64 = 128 * 1024 * 1024;
	let mut bytes = Vec::new();
	File::open(path)?.take(MAX + 1).read_to_end(&mut bytes)?;
	// 上限を超える入力は文書構造の解析に渡さない。
	if bytes.len() as u64 > MAX {
		return Err(io::ErrorKind::FileTooLarge.into());
	}
	let doc = Document::load_mem_with_options(
		&bytes,
		LoadOptions {
			strict: true,
			..Default::default()
		},
	)
	.map_err(invalid)?;
	// 暗号化または署名済みの原本は別名保存で保護や署名を失わないよう編集を禁止する。
	if doc.was_encrypted()
		|| doc.is_encrypted()
		|| doc.objects.values().any(|o| {
			o.as_dict().is_ok_and(|d| {
				d.has(b"ByteRange")
					|| d.get(b"FT")
						.and_then(Object::as_name)
						.is_ok_and(|n| n == b"Sig")
			})
		}) {
		return Err(io::ErrorKind::PermissionDenied.into());
	}
	let mut rows = Vec::new();
	let ids = doc.get_pages();
	let mut pages = Vec::with_capacity(ids.len());
	// ページ順に座標系と本文を確定し、表示時と保存時に同じ位置を使用する。
	for (page, id) in ids {
		let geometry = Page::new(&doc, id);
		scan(&doc, page, id, geometry.as_ref(), &mut rows)?;
		pages.push(geometry);
	}
	Ok(Arc::new(Source { doc, rows, pages }))
}

//------------------------------------------------------------------------------
/** 共有・継承リソースを複製し、変更するページだけに代替フォントを登録します。 */
//------------------------------------------------------------------------------
fn add_font(doc: &mut Document, id: ObjectId, font: ObjectId) -> lopdf::Result<Vec<u8>> {
	let (local, parents) = doc.get_page_resources(id)?;
	// ページ自身の資源を優先し、継承していたページでは親の資源をすべて引き継ぐ。
	let mut resources = match (local, parents.first()) {
		(Some(dict), _) => dict.clone(),
		(_, Some(key)) => doc.get_dictionary(*key)?.clone(),
		_ => Dictionary::new(),
	};
	// 書体辞書が間接参照でも共有先を変更しないよう、参照を解決してから複製する。
	let mut fonts = match resources.get(b"Font") {
		Ok(object) => doc.dereference(object)?.1.as_dict()?.clone(),
		Err(_) => Dictionary::new(),
	};
	let mut name = b"HayateJP".to_vec();
	// 既存の資源名を再利用せず、未使用のフォント名が得られるまで末尾を延ばす。
	while fonts.has(&name) {
		name.push(b'X');
	}
	fonts.set(name.clone(), font);
	resources.set("Font", fonts);
	doc.get_dictionary_mut(id)?.set("Resources", resources);
	Ok(name)
}

/// 色空間指定と直近の色指定を借用し、独自色空間も元どおりに戻します。
#[derive(Clone, Copy, Default)]
struct Ink<'a> {
	/// 色空間の指定、または色と色空間を同時に設定する命令です。
	space: Option<&'a Operation>,
	/// 色空間を維持して色成分だけを変更する命令です。
	value: Option<&'a Operation>,
}

impl Ink<'_> {
	//------------------------------------------------------------------------------
	/** `operations` に元の色を再現します。`stroke` が真なら輪郭、それ以外は塗りに使います。 */
	//------------------------------------------------------------------------------
	fn emit(self, operations: &mut Vec<Operation>, stroke: bool) {
		// 指定がない場合の初期色は DeviceGray の黒。
		if self.space.is_none() {
			operations.push(Operation::new(
				// 黒の初期値を輪郭または塗りのどちらか対象の側だけへ戻す。
				if stroke { "G" } else { "g" },
				vec![0.into()],
			));
		}
		// 色空間を先に設定し、塗りと輪郭の命令名を対応させる。
		for source in [self.space, self.value].into_iter().flatten() {
			let mut op = source.clone();
			// 輪郭の色指定は大文字の演算子で表す。
			if stroke {
				op.operator.make_ascii_uppercase();
			} else {
				op.operator.make_ascii_lowercase();
			}
			operations.push(op);
		}
	}
}

/// 編集した描画命令の直後に復元するページの描画状態です。
#[derive(Clone, Copy, Default)]
struct Paint<'a> {
	/// 塗りの色です。
	fill: Ink<'a>,
	/// 輪郭の色です。
	stroke: Ink<'a>,
	/// 線幅の指定です。未指定は 1 です。
	width: Option<&'a Operation>,
	/// 文字の描画方法です。未指定は塗りだけです。
	mode: Option<&'a Operation>,
	/// 直近の書体の文字サイズです。
	size: f32,
}

impl<'a> Paint<'a> {
	//------------------------------------------------------------------------------
	/** 原文の `op` を追跡し、別の文字列や図形に書式の変更が残らないようにします。 */
	//------------------------------------------------------------------------------
	fn observe(&mut self, op: &'a Operation) {
		// 色空間の切り替え時には以前の色成分を引き継がない。
		match op.operator.as_str() {
			"cs" | "rg" | "g" | "k" => {
				self.fill = Ink {
					space: Some(op),
					value: None,
				}
			}
			"CS" | "RG" | "G" | "K" => {
				self.stroke = Ink {
					space: Some(op),
					value: None,
				}
			}
			"sc" | "scn" => self.fill.value = Some(op),
			"SC" | "SCN" => self.stroke.value = Some(op),
			"w" => self.width = Some(op),
			"Tr" => self.mode = Some(op),
			"Tf" => {
				self.size = op
					.operands
					.get(1)
					.and_then(|v| v.as_float().ok())
					.unwrap_or(0.)
			}
			_ => (),
		}
	}

	//------------------------------------------------------------------------------
	/** `operations` に文字描画命令 `op` を加え、太字 `bold` と文字色 `color` をこの命令だけに適用します。`em` は線幅の基準となるユーザー空間での文字高です。文字行列と行頭行列は変更しません。 */
	//------------------------------------------------------------------------------
	fn draw(
		self,
		operations: &mut Vec<Operation>,
		op: Operation,
		bold: bool,
		color: Option<u32>,
		em: f32,
	) {
		// 明示色は輪郭だけを描く原文にも反映する。
		if let Some(rgb) = color {
			let [_, r, g, b] = rgb.to_be_bytes();
			let components = [r, g, b].map(|n| Object::Real(f64::from(n) / 255.));
			operations.push(Operation::new("rg", components.to_vec()));
			operations.push(Operation::new("RG", components.into()));
		// 色指定を伴わない太字は元の文字色を引き継ぐ。
		} else if bold {
			// 輪郭だけの原文では線の色、それ以外は塗りの色で太字にする。
			if self
				.mode
				.is_some_and(|op| matches!(op.operands.first(), Some(Object::Integer(1))))
			{
				self.stroke.emit(operations, false);
			} else {
				self.fill.emit(operations, true);
			}
		}
		// 文字高に比例した細い輪郭を重ね、元の字形と検索用の文字列を保つ。
		if bold {
			operations.push(Operation::new("w", vec![(em.abs() * 0.035).into()]));
			operations.push(Operation::new("Tr", vec![2.into()]));
		}
		operations.push(op);
		// テキストオブジェクトを閉じずに元の描画状態を戻す。
		if bold {
			operations.push(
				self.mode
					.cloned()
					.unwrap_or_else(|| Operation::new("Tr", vec![0.into()])),
			);
			operations.push(
				self.width
					.cloned()
					.unwrap_or_else(|| Operation::new("w", vec![1.into()])),
			);
		}
		// 後続の図形も参照するため、塗りと輪郭の両方を復元する。
		if bold || color.is_some() {
			self.fill.emit(operations, false);
			self.stroke.emit(operations, true);
		}
	}
}

//------------------------------------------------------------------------------
/**
 * `doc` のページ `id` に属する `edits` の文字列と書式を反映します。
 * `fallback` は元の書体で符号化できない行に使用し、行を描画した後は原文の書体とサイズに戻します。
 *
 * # Errors
 *
 * 内容ストリームまたは代替フォントに問題がある場合、呼び出し元は変更中の文書を破棄します。
 */
//------------------------------------------------------------------------------
fn replace(
	doc: &mut Document,
	id: ObjectId,
	edits: Vec<Replacement<'_>>,
	fallback: Option<(&Font, &[u8])>,
) -> io::Result<()> {
	let original = content(doc, id).map_err(invalid)?;
	let mut operations = Vec::with_capacity(original.operations.len());
	let mut paint = Paint::default();
	let mut stack = Vec::new();
	let mut scale = 1.0;
	let mut cursor = 0;
	// 元の命令列を一度だけ順にたどり、置換しない描画と状態の切り替えを保持する。
	for Replacement {
		row,
		text,
		size,
		bold,
		color,
	} in edits
	{
		// 原文の符号を残せる変更と、代替書体への切替が必要な置換を区別する。
		let (mut encoded, switch_to) = match text {
			TextEdit::Keep => (None, None),
			TextEdit::Encoded(bytes) => (Some(bytes), None),
			TextEdit::Fallback(text) => {
				let (font, name) = fallback.ok_or(io::ErrorKind::Unsupported)?;
				(Some(font.encode(text)?), Some(name))
			}
		};
		let combine = encoded.is_some();
		// 文字の変更時は行頭だけで全体を描き、装飾だけなら各断片の書体と位置を残す。
		for index in std::iter::once(row.index).chain(row.continuations.iter().copied()) {
			let preceding = original
				.operations
				.get(cursor..index)
				.ok_or(io::ErrorKind::InvalidData)?;
			// 書式変更前の状態と文字行列の縦倍率を記録し、変換を二重に適用しない。
			for op in preceding {
				match op.operator.as_str() {
					"q" => stack.push(paint),
					"Q" => paint = stack.pop().unwrap_or_default(),
					"BT" => scale = 1.0,
					"Tm" => {
						// 文字サイズが 1 で行列に文字高を持たせた原文にも線幅を合わせる。
						if let [_, _, c, d, _, _] = op.operands.as_slice() {
							scale = c
								.as_float()
								.map_err(invalid)?
								.hypot(d.as_float().map_err(invalid)?);
						}
					}
					_ => paint.observe(op),
				}
				operations.push(op.clone());
			}
			let mut op = original
				.operations
				.get(index)
				.ok_or(io::ErrorKind::InvalidData)?
				.clone();
			cursor = index + 1;
			// 途中の位置指定や改行は残し、置換された元の文字列だけを除く。
			if combine {
				// 先頭以外の通常表示命令は副作用がないので取り除ける。
				if index != row.index && matches!(op.operator.as_str(), "Tj" | "TJ") {
					continue;
				}
				// 字間配列は置換後の文字列に対応しないため単独の文字列に変更する。
				if op.operator == "TJ" {
					op.operator = "Tj".to_owned();
				}
				*op.operands.last_mut().ok_or(io::ErrorKind::InvalidData)? = Object::String(
					encoded.take().unwrap_or_default(),
					lopdf::StringFormat::Hexadecimal,
				);
			}
			let switch = |font: &[u8], size: Object| {
				Operation::new("Tf", vec![Object::Name(font.to_vec()), size])
			};
			// サイズや書体を切り替える行は行頭の一命令だけに集約済み。
			if index == row.index && (size.is_some() || switch_to.is_some()) {
				let tf = size.clone().unwrap_or_else(|| row.size.clone());
				let em = tf.as_float().map_err(invalid)? * scale;
				operations.push(switch(switch_to.unwrap_or(&row.font), tf));
				paint.draw(&mut operations, op, bold, color, em);
				operations.push(switch(&row.font, row.size.clone()));
			} else {
				paint.draw(&mut operations, op, bold, color, paint.size * scale);
			}
		}
	}
	operations.extend(original.operations.into_iter().skip(cursor));
	let data = Content { operations };
	// 同じストリームを複数ページが参照していても他ページを書き換えない。
	let stream = doc.add_object(Stream::new(
		Dictionary::new(),
		data.encode().map_err(invalid)?,
	));
	doc.get_dictionary_mut(id)
		.map_err(invalid)?
		.set("Contents", stream);
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * `doc` のページ `id` に、埋め込んだ `font` を登録名 `name` で参照する描画命令を加えます。
 * `additions` の座標は対応するページの座標系で変換します。元の内容ストリームをそのまま保持します。
 *
 * # Errors
 *
 * 文字の符号化、描画命令の生成、ページ構造の検証に失敗するとエラーを返し、呼び出し元は作業文書を破棄します。
 */
//------------------------------------------------------------------------------
fn append(
	doc: &mut Document,
	id: ObjectId,
	additions: &[(&Addition, &Page)],
	font: &Font,
	name: &[u8],
) -> io::Result<()> {
	let page = doc.get_dictionary(id).map_err(invalid)?;
	// 原文を再圧縮せず追記できるよう、ページの既存内容を描画順の参照列に揃える。
	let mut streams = match page.get(b"Contents") {
		Ok(value) => {
			let (reference, contents) = doc.dereference(value).map_err(invalid)?;
			// 単独のストリームは元の参照を残し、不明な形式は空ページとして上書きしない。
			match contents {
				Object::Array(entries) => entries.clone(),
				Object::Stream(_) => vec![reference.ok_or(io::ErrorKind::InvalidData)?.into()],
				Object::Null => Vec::new(),
				_ => return Err(io::ErrorKind::InvalidData.into()),
			}
		}
		Err(_) => Vec::new(),
	};
	let mut operations = Vec::new();
	// 原文の座標変換とクリッピングが追加文字に残らないよう、再符号化せず原文の前後で状態を保存・復元する。
	if !streams.is_empty() {
		let prefix = doc.add_object(Stream::new(Dictionary::new(), b"q\n".to_vec()));
		streams.insert(0, prefix.into());
		operations.push(Operation::new("Q", Vec::new()));
	}
	operations.extend([
		Operation::new("q", Vec::new()),
		Operation::new("g", vec![0.into()]),
		Operation::new("BT", Vec::new()),
	]);
	// 配置順を保ち、各文字列にフォントサイズと独立した基準線を設定する。
	for (addition, geometry) in additions {
		let matrix = geometry.matrix(addition.x, addition.y);
		// 異常なページ座標に起因する無効な PDF 数値を文書に書き込まない。
		if matrix.iter().any(|value| !value.is_finite()) {
			return Err(io::ErrorKind::InvalidData.into());
		}
		let text = font.encode(&addition.text)?;
		operations.extend([
			Operation::new(
				"Tf",
				vec![Object::Name(name.to_vec()), addition.size.into()],
			),
			Operation::new("Tm", matrix.into_iter().map(Object::from).collect()),
		]);
		Paint::default().draw(
			&mut operations,
			Operation::new(
				"Tj",
				vec![Object::String(text, lopdf::StringFormat::Hexadecimal)],
			),
			addition.bold,
			addition.color,
			addition.size,
		);
	}
	operations.extend([
		Operation::new("ET", Vec::new()),
		Operation::new("Q", Vec::new()),
	]);
	// ストリームの境界で直前の原文命令と追加命令が連結されないよう、区切りを明示する。
	let mut contents = Content { operations }.encode().map_err(invalid)?;
	contents.insert(0, b'\n');
	streams.push(
		doc.add_object(Stream::new(Dictionary::new(), contents))
			.into(),
	);
	doc.get_dictionary_mut(id)
		.map_err(invalid)?
		.set("Contents", streams);
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * `size` に指定された用紙上のポイント数を、原文の `row` の座標変換に対応する `Tf` 値へ変換します。
 * `None` または原文と同じサイズのときは `Ok(None)` を返します。
 *
 * # Errors
 *
 * 1～300 pt の範囲外、正立した横書きの寸法が不明、または変換結果が無効な場合は
 * `InvalidInput` を返します。行や文書は変更しません。
 */
//------------------------------------------------------------------------------
fn resized(row: &Row, size: Option<f32>) -> io::Result<Option<Object>> {
	// サイズが指定されていない行では元の値を使う。
	let Some(size) = size else {
		return Ok(None);
	};
	let (_, original) = row.baseline.ok_or(io::ErrorKind::InvalidInput)?;
	// 非有限値を含む範囲外のサイズは PDF に書き込まない。
	if !(1.0..=300.0).contains(&size) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	// 用紙上のサイズが等しければ描画状態の変更は不要。
	if size == original {
		return Ok(None);
	}
	let tf = f64::from(row.size.as_float().map_err(invalid)?);
	let scaled = (tf * f64::from(size) / f64::from(original)) as f32;
	// 拡大率が極端なページでも、無効な値やゼロに丸まった値を保存しない。
	if !scaled.is_finite() || scaled == 0.0 {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	Ok(Some(scaled.into()))
}

//------------------------------------------------------------------------------
/**
 * 原本 `source` から、`changes` の本文置換・書式変更と `added` の新規本文を反映した文書を組み立てます。
 *
 * # Returns
 *
 * 呼び出し元が所有する作業文書を返します。空の編集を渡すと原本と同じ内容を返します。
 *
 * # Errors
 *
 * 指定した行・ページ・位置が無効な場合や、本文の書き換え・埋め込みに失敗した場合は
 * 作業文書を破棄します。入力と元ファイルは保持します。
 */
//------------------------------------------------------------------------------
fn revised(source: &Source, changes: &Changes, added: &[Addition]) -> io::Result<Document> {
	let mut pages = BTreeMap::<_, PageEdits<'_>>::new();
	// 原本の命令順に置換を集め、元の書体で表現できる文字列はその符号を使用する。
	for (&index, change) in changes {
		let row = source.rows.get(index).ok_or(io::ErrorKind::InvalidInput)?;
		let size = resized(row, change.size)?;
		// 位置が個別指定された断片はサイズ変更で重なるため、行頭から一続きで描き直す。
		let text = if change.text == row.text && (size.is_none() || row.continuations.is_empty()) {
			// 文字と書式に変更がなければ元の内容ストリームを保つ。
			if size.is_none() && !change.bold && change.color.is_none() {
				continue;
			}
			TextEdit::Keep
		} else {
			source
				.doc
				.get_page_fonts(row.id)
				.ok()
				.and_then(|fonts| {
					Codec::new(&source.doc, fonts.get(&row.font)?)?.encode(&change.text)
				})
				.map_or(TextEdit::Fallback(&change.text), TextEdit::Encoded)
		};
		pages
			.entry(row.id)
			.or_default()
			.replacements
			.push(Replacement {
				row,
				text,
				size,
				bold: change.bold,
				color: change.color,
			});
	}
	let ids = source.doc.get_pages();
	// 追加先を元のページに解決してから、座標と本文を検査する。
	for addition in added {
		let input = io::ErrorKind::InvalidInput;
		let index = addition.page.checked_sub(1).ok_or(input)? as usize;
		let id = *ids.get(&addition.page).ok_or(input)?;
		let geometry = source
			.pages
			.get(index)
			.and_then(Option::as_ref)
			.ok_or(input)?;
		// ページ外の基準線、無効な文字サイズ、空白だけの本文と制御文字を拒否する。
		if !(0.0..=geometry.width).contains(&addition.x)
			|| !(0.0..=geometry.height).contains(&addition.y)
			|| !addition.size.is_finite()
			|| addition.size <= 0.0
			|| addition.text.len() > MAX_TEXT_BYTES
			|| addition.text.trim().is_empty()
			|| addition
				.text
				.chars()
				.any(|ch| ch.is_control() || ch == char::REPLACEMENT_CHARACTER)
		{
			return Err(input.into());
		}
		pages
			.entry(id)
			.or_default()
			.additions
			.push((addition, geometry));
	}
	let mut doc = source.doc.clone();
	// 原文の書体で表せる置換を除き、代替書体が必要な本文と追記から字形を集める。
	let mut missing = pages
		.values()
		.flat_map(|page| &page.replacements)
		.filter_map(|edit| match edit.text {
			TextEdit::Fallback(text) => Some(text),
			_ => None,
		})
		.flat_map(str::chars)
		.chain(added.iter().flat_map(|addition| addition.text.chars()))
		.peekable();
	// 全ページで使う字形をまとめて一度だけ文書へ埋め込む。
	let font = if missing.peek().is_some() {
		Some(Font::build(&mut doc, missing)?)
	} else {
		None
	};
	let edited = !pages.is_empty();
	// 各ページの代替書体は一度だけ登録し、元の命令を置換した後に新しい描画を重ねる。
	for (
		id,
		PageEdits {
			replacements,
			additions,
		},
	) in pages
	{
		let needs_font = !additions.is_empty()
			|| replacements
				.iter()
				.any(|edit| matches!(edit.text, TextEdit::Fallback(_)));
		let fallback = font.as_ref().filter(|_| needs_font);
		let name = fallback
			.map(|font| add_font(&mut doc, id, font.id))
			.transpose()
			.map_err(invalid)?;
		let registered = fallback.zip(name.as_deref());
		// 置換のないページでは元の描画命令を解析し直さない。
		if !replacements.is_empty() {
			replace(&mut doc, id, replacements, registered)?;
		}
		// 追加文字は必ず埋め込んだ書体で符号化する。
		if !additions.is_empty() {
			let (font, name) = registered.ok_or(io::ErrorKind::Unsupported)?;
			append(&mut doc, id, &additions, font, name)?;
		}
	}
	// 原本だけを表示する場合は未参照のオブジェクトも含めて保持する。
	if edited {
		doc.prune_objects();
	}
	Ok(doc)
}

//------------------------------------------------------------------------------
/**
 * 作業スレッドで `source` に `changes` と `added` を反映し、プレビュー用の PDF をバイト列で返します。
 * 失敗時は部分結果を破棄し、元の文書、編集内容、ファイルを保持します。
 */
//------------------------------------------------------------------------------
pub(super) fn preview(
	source: &Source,
	changes: &Changes,
	added: &[Addition],
) -> io::Result<Vec<u8>> {
	let mut bytes = Vec::new();
	revised(source, changes, added)?.save_to(&mut bytes)?;
	Ok(bytes)
}

//------------------------------------------------------------------------------
/**
 * 作業スレッドで `source` に `changes` と `added` を反映し、新規 `path` へ公開します。
 *
 * # Errors
 *
 * 編集、書き込み、または公開の失敗時には原本と既存の宛先を保ち、一時ファイルを除去します。
 * 除去も失敗した場合はそのエラーを返し、一時ファイルが残ることがあります。
 */
//------------------------------------------------------------------------------
pub(super) fn save(
	source: &Source,
	changes: &Changes,
	added: &[Addition],
	path: &Path,
) -> io::Result<()> {
	// 既存の出力先は触らず、ファイルの公開時にも競合を確認する。
	if path.try_exists()? {
		return Err(io::ErrorKind::AlreadyExists.into());
	}
	let mut doc = revised(source, changes, added)?;
	let temp = path.with_added_extension(format!("{}.part", std::process::id()));
	let mut file = File::create_new(&temp)?;
	let result = (|| {
		let mut writer = io::BufWriter::new(&mut file);
		doc.save_to(&mut writer)?;
		writer.flush()?;
		drop(writer);
		file.sync_all()?;
		drop(file);
		use std::os::windows::ffi::OsStrExt;
		let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
		// SAFETY: 同期中は終端付き両パスを保持し、競合先を置換しない API を使います。
		super::frame::check(unsafe {
			windows_sys::Win32::Storage::FileSystem::MoveFileW(
				wide(&temp).as_ptr(),
				wide(path).as_ptr(),
			)
		})
	})();
	// 公開に失敗した場合だけ作業名を回収し、削除できなければその失敗を返す。
	if result.is_err() {
		fs::remove_file(&temp)?;
	}
	result
}

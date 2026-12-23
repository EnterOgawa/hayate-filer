//------------------------------------------------------------------------------
/*!
 * - ファイル: font.rs
 * - 概要: 差し替えに必要な字形と文字対応表を PDF に埋め込みます。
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

use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use std::{
	collections::BTreeMap,
	fs,
	io::{self, Write},
	path::PathBuf,
};
use subsetter::GlyphRemapper;
use ttf_parser::{Face, Permissions};

/// 元のフォントにない文字だけを収録する PDF 用フォントです。
pub(super) struct Font {
	/// 各ページから参照するフォント辞書です。
	pub(super) id: ObjectId,
	/// 文字から PDF 内の二バイトの文字コードへの対応です。
	codes: BTreeMap<char, u16>,
}

//------------------------------------------------------------------------------
/** 保存ワーカーで Windows の日本語フォントを選び、編集用の埋め込みと部分収録が可能な書体に限定します。 */
//------------------------------------------------------------------------------
fn system_font() -> io::Result<Vec<u8>> {
	let dir =
		PathBuf::from(std::env::var_os("SystemRoot").ok_or(io::ErrorKind::NotFound)?).join("Fonts");
	// 候補順に日本語書体を調べ、埋め込み可能な最初のものを採用する。
	for name in ["msgothic.ttc", "YuGothR.ttc", "meiryo.ttc"] {
		// 未導入または読取不能の候補は飛ばす。
		let Ok(bytes) = fs::read(dir.join(name)) else {
			continue;
		};
		// 編集用の埋め込みと必要な字形だけの取り出しを許す書体に限る。
		if let Ok(face) = Face::parse(&bytes, 0)
			&& matches!(
				face.permissions(),
				Some(Permissions::Editable | Permissions::Installable)
			)
			&& face.is_subsetting_allowed()
			&& face.is_outline_embedding_allowed()
		{
			return Ok(bytes);
		}
	}
	Err(io::ErrorKind::Unsupported.into())
}

//------------------------------------------------------------------------------
/** 検索・コピー用に文書内の文字コードと Unicode を対応させます。書き込み失敗時は未完成の表を破棄します。 */
//------------------------------------------------------------------------------
fn unicode(codes: &BTreeMap<char, u16>) -> io::Result<Vec<u8>> {
	let mut cmap=b"/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /HayateUnicode def\n/CMapType 2 def\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n".to_vec();
	// 一つの文字対応表を最大 100 件ずつに分けて記録する。
	for chunk in codes.iter().collect::<Vec<_>>().chunks(100) {
		writeln!(cmap, "{} beginbfchar", chunk.len())?;
		// 各コードに元の Unicode 文字を割り当て、保存後の検索とコピーに備える。
		for &(ch, code) in chunk {
			write!(cmap, "<{code:04X}> <")?;
			// 補助文字もサロゲートペアの順に UTF-16 で出力する。
			for unit in ch.encode_utf16(&mut [0; 2]) {
				write!(cmap, "{unit:04X}")?;
			}
			writeln!(cmap, ">")?;
		}
		writeln!(cmap, "endbfchar")?;
	}
	cmap.extend_from_slice(b"endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
	Ok(cmap)
}

impl Font {
	//------------------------------------------------------------------------------
	/** 保存中の doc に必要な文字 chars のみを埋め込みます。字形欠落時はエラーを返し、作業文書を破棄します。 */
	//------------------------------------------------------------------------------
	pub(super) fn build(doc: &mut Document, chars: impl Iterator<Item = char>) -> io::Result<Self> {
		let data = system_font()?;
		let unsupported = io::ErrorKind::Unsupported;
		let face = Face::parse(&data, 0).map_err(|_| unsupported)?;
		let units =
			|n: i32| (f64::from(n) * 1000.0 / f64::from(face.units_per_em())).round() as i32;
		let mut codes = BTreeMap::new();
		let mut glyphs = GlyphRemapper::new();
		let mut map = vec![0; 2];
		let mut widths = Vec::<Object>::new();
		// 使用する全ての文字について字形と文字幅を集める。
		for ch in chars {
			// 同じ文字には先に割り当てたコードを再利用する。
			if codes.contains_key(&ch) {
				continue;
			}
			let id = u16::try_from(codes.len() + 1).map_err(|_| unsupported)?;
			let gid = face
				.glyph_index(ch)
				.filter(|g| g.0 != 0)
				.ok_or(unsupported)?;
			map.extend_from_slice(&glyphs.remap(gid.0).to_be_bytes());
			widths.push(units(i32::from(face.glyph_hor_advance(gid).ok_or(unsupported)?)).into());
			codes.insert(ch, id);
		}
		let bytes = subsetter::subset(&data, 0, &glyphs).map_err(|_| unsupported)?;
		let mut program = Stream::new(dictionary! {"Length1"=>bytes.len() as i64}, bytes);
		program.compress().map_err(io::Error::other)?;
		let file = doc.add_object(program);
		let bbox = face.global_bounding_box();
		let bounds = [bbox.x_min, bbox.y_min, bbox.x_max, bbox.y_max]
			.map(|n| Object::Integer(i64::from(units(n.into()))));
		let family = face
			.names()
			.into_iter()
			.find(|name| name.name_id == ttf_parser::name_id::POST_SCRIPT_NAME && name.is_unicode())
			.and_then(|n| n.to_string())
			.unwrap_or_else(|| "HayateJP".into());
		let name = Object::Name(format!("HAYATE+{family}").into_bytes());
		let descriptor=doc.add_object(dictionary!{
			"Type"=>"FontDescriptor","FontName"=>name.clone(),"Flags"=>4,"FontBBox"=>bounds.to_vec(),
			"ItalicAngle"=>0,"Ascent"=>units(face.ascender().into()),"Descent"=>units(face.descender().into()),
			"CapHeight"=>units(face.capital_height().unwrap_or(face.ascender()).into()),"StemV"=>80,"FontFile2"=>file,
		});
		let mapping = doc.add_object(Stream::new(Dictionary::new(), map));
		let to_unicode = doc.add_object(Stream::new(Dictionary::new(), unicode(&codes)?));
		let cid=doc.add_object(dictionary!{
			"Type"=>"Font","Subtype"=>"CIDFontType2","BaseFont"=>name.clone(),
			"CIDSystemInfo"=>dictionary!{"Registry"=>Object::string_literal("Adobe"),"Ordering"=>Object::string_literal("Identity"),"Supplement"=>0},
			"FontDescriptor"=>descriptor,"CIDToGIDMap"=>mapping,"W"=>vec![1.into(),Object::Array(widths)],
		});
		let id = doc.add_object(dictionary! {
			"Type"=>"Font","Subtype"=>"Type0","BaseFont"=>name,"Encoding"=>"Identity-H",
			"DescendantFonts"=>vec![cid.into()],"ToUnicode"=>to_unicode,
		});
		Ok(Self { id, codes })
	}

	//------------------------------------------------------------------------------
	/** 埋め込み済みのコードだけを使い、未登録文字を含む場合は保存を失敗させます。 */
	//------------------------------------------------------------------------------
	pub(super) fn encode(&self, text: &str) -> io::Result<Vec<u8>> {
		let mut bytes = Vec::new();
		// 表示文字の順に埋め込み書体のコードを並べる。
		for ch in text.chars() {
			bytes.extend_from_slice(
				&self
					.codes
					.get(&ch)
					.ok_or(io::ErrorKind::Unsupported)?
					.to_be_bytes(),
			);
		}
		Ok(bytes)
	}
}

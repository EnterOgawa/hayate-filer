//------------------------------------------------------------------------------
/*!
 * - ファイル: codec.rs
 * - 概要: PDF 本文の文字コードと編集用の Unicode 文字列をフォントごとに変換します。
 * - バージョン: 01.00.00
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

use lopdf::{Dictionary, Document, Encoding, Object, dictionary};
use std::ops::RangeInclusive;

/// 表示命令一つから編集欄へ渡す本文の上限です（UTF-8 バイト数）。
pub(super) const MAX_TEXT_BYTES: usize = 32_767;

// 文字対応表の展開上限。2 バイト符号の全文字を個別に記載した表も収める。
const MAX_CMAP_BYTES: usize = 4 * 1024 * 1024;

/// 表示命令の文字列をどの単位で取り出すかを表します。
enum Codes {
	/// 単純フォントの有効な 1 バイト符号の範囲です。
	Single(RangeInclusive<u8>),
	/// Identity-H と Identity-V は常に 2 バイトごとに CID を指定します。
	Identity,
	/// 複合フォントの文字境界は CMap に従います。
	Composite,
}

/// PDF とフォント辞書の借用中に同じ変換表を複数の表示命令で共有します。
pub(super) struct Codec<'a> {
	/// フォントの符号体系と有効範囲です。
	codes: Codes,
	/// 展開した ToUnicode またはフォント指定の符号化方式です。
	encoding: Encoding<'a>,
}

impl<'a> Codec<'a> {
	//------------------------------------------------------------------------------
	/** 作業スレッドで `doc` 内の `font` を借用して変換表を構築し、展開失敗や未対応時は `None` を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn new(doc: &'a Document, font: &'a Dictionary) -> Option<Self> {
		let subtype = font.get_deref(b"Subtype", doc).ok()?.as_name().ok()?;
		// 単純フォントで ToUnicode が未定義の符号を Encoding で自動補完させない。
		let encoding = if subtype != b"Type0" && font.has(b"ToUnicode") && font.has(b"Encoding") {
			let source = dictionary! {
				"Type" => "Font", "Subtype" => Object::Name(subtype.to_vec()),
				"ToUnicode" => font.get(b"ToUnicode").ok()?.as_reference().ok()?,
			};
			// 対応表だけを所有し、一時辞書を借用する符号化方式を持ち出さない。
			let Encoding::UnicodeMapEncoding(map) = source
				.get_font_encoding_with_limit(doc, MAX_CMAP_BYTES)
				.ok()?
			else {
				return None;
			};
			Encoding::UnicodeMapEncoding(map)
		} else {
			font.get_font_encoding_with_limit(doc, MAX_CMAP_BYTES)
				.ok()?
		};
		// lopdf が読めない ToUnicode を別の符号化で補った場合は編集に使わない。
		if font.has(b"ToUnicode") && !matches!(encoding, Encoding::UnicodeMapEncoding(_)) {
			return None;
		}
		// 複合フォントの CID を欧文の文字コードや Unicode と取り違えない。
		let codes = match subtype {
			b"Type0" => {
				let name = font.get_deref(b"Encoding", doc).ok()?.as_name().ok();
				match (&encoding, name) {
					(Encoding::UnicodeMapEncoding(_), Some(b"Identity-H" | b"Identity-V")) => {
						Codes::Identity
					}
					(Encoding::UnicodeMapEncoding(_), _) => Codes::Composite,
					(Encoding::SimpleEncoding(name), _) if is_unicode_cmap(name) => {
						Codes::Composite
					}
					_ => return None,
				}
			}
			b"Type1" | b"MMType1" | b"TrueType" | b"Type3" => {
				// 変換表がなければ明示された欧文符号か、既知の標準書体だけを使う。
				if !font.has(b"ToUnicode") && !is_latin_encoding(doc, font, &encoding) {
					return None;
				}
				let bound = |key: &[u8], default| {
					// 範囲の記載が不正なら、埋め込み書体の対象外の字を補わず失敗させる。
					if font.has(key) {
						u8::try_from(font.get_deref(key, doc).ok()?.as_i64().ok()?).ok()
					} else {
						Some(default)
					}
				};
				Codes::Single(bound(b"FirstChar", 0)?..=bound(b"LastChar", u8::MAX)?)
			}
			_ => return None,
		};
		Some(Self { codes, encoding })
	}

	//------------------------------------------------------------------------------
	/** 表示命令の `bytes` を復号し、未定義符号や制御文字があれば部分結果を破棄して `None` を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn decode(&self, bytes: &[u8]) -> Option<String> {
		// 最長 4 バイトの全符号が ASCII 1 文字になっても上限を超える入力は展開しない。
		if bytes.len() > MAX_TEXT_BYTES * 4 {
			return None;
		}
		// フォントの文字範囲を超えた符号を同じ番号の別の字に読み替えない。
		if let Codes::Single(range) = &self.codes
			&& bytes.iter().any(|byte| !range.contains(byte))
		{
			return None;
		}
		// 固定長の符号は一文字ずつ対応表を引き、未定義や空の対応を検出する。
		let text = match (&self.encoding, &self.codes) {
			(Encoding::UnicodeMapEncoding(map), Codes::Single(_) | Codes::Identity) => {
				// Identity は 2 バイトの CID、それ以外の単純フォントは 1 バイトを用いる。
				let width = if matches!(self.codes, Codes::Identity) {
					2_u8
				} else {
					1_u8
				};
				let mut text = String::new();
				// 各符号に対応する UTF-16 列を独立に検証し、分割されたサロゲートを拒否する。
				for chunk in bytes.chunks(usize::from(width)) {
					// 末尾に 1 バイト残った CID を別の文字と見なさない。
					let code = match chunk {
						[byte] if width == 1 => u32::from(*byte),
						[hi, lo] => u32::from(u16::from_be_bytes([*hi, *lo])),
						_ => return None,
					};
					let units = map.get(code, width)?;
					// 空の対応による本文の消失を防ぐ。
					if units.is_empty() {
						return None;
					}
					// 1 符号から複数の文字に展開される合字も欠落させずに読み出す。
					for ch in char::decode_utf16(units) {
						text.push(ch.ok()?);
					}
					// 長い合字が反復していても、編集できない部分まで展開しない。
					if text.len() > MAX_TEXT_BYTES {
						return None;
					}
				}
				text
			}
			(Encoding::SimpleEncoding(name), _) => {
				// Unicode の定義済み CMap は BOM を付けず UTF-16BE の符号を直接読む。
				let (pairs, []) = bytes.as_chunks::<2>() else {
					return None;
				};
				let units = pairs.iter().copied().map(u16::from_be_bytes);
				let text = char::decode_utf16(units)
					.collect::<Result<String, _>>()
					.ok()?;
				// UCS-2 の符号領域にサロゲート対はない。
				if !name.starts_with(b"UniJIS-UTF16") && text.chars().any(|c| c.len_utf16() > 1) {
					return None;
				}
				text
			}
			_ => {
				let text = self.encoding.bytes_to_string(bytes).ok()?;
				// 欧文変換で未定義符号が読み飛ばされた結果を採用しない。
				if matches!(self.codes, Codes::Single(_)) && text.chars().count() != bytes.len() {
					return None;
				}
				text
			}
		};
		let valid = text.len() <= MAX_TEXT_BYTES
			&& !text
				.chars()
				.any(|c| c.is_control() || c == char::REPLACEMENT_CHARACTER);
		valid.then_some(text)
	}

	//------------------------------------------------------------------------------
	/** `text` と往復一致する符号列を返します。逆引きが曖昧な場合や文字欠け時は文書を保ち `None` を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn encode(&self, text: &str) -> Option<Vec<u8>> {
		// ToUnicode は同じ文字に複数の字形がある場合に任意の字形を選ばない。
		let bytes = match &self.encoding {
			Encoding::UnicodeMapEncoding(map) => {
				let mut bytes = Vec::new();
				// 全文字について元の文字コードが一意に決まる場合だけ連結する。
				for ch in text.chars() {
					// 未登録の文字や候補が複数の文字を含む場合は列全体の代替を呼び出し元に委ねる。
					let [entry] = map.get_source_codes_for_unicode(ch.encode_utf16(&mut [0; 2]))?
					else {
						return None;
					};
					let code = entry.source_code.to_be_bytes();
					let start = code.len().checked_sub(usize::from(entry.code_len))?;
					bytes.extend_from_slice(&code[start..]);
				}
				bytes
			}
			Encoding::SimpleEncoding(_) => text.encode_utf16().flat_map(u16::to_be_bytes).collect(),
			Encoding::OneByteEncoding(_) | Encoding::Differences(_) => {
				self.encoding.string_to_bytes(text)
			}
		};
		(self.decode(&bytes)?.as_str() == text).then_some(bytes)
	}
}

//------------------------------------------------------------------------------
/**
 * 複合フォントの `name` が日本語の Unicode 直接指定 CMap なら真を返します。
 */
//------------------------------------------------------------------------------
fn is_unicode_cmap(name: &[u8]) -> bool {
	matches!(
		name,
		b"UniJIS-UCS2-H"
			| b"UniJIS-UCS2-V"
			| b"UniJIS-UCS2-HW-H"
			| b"UniJIS-UCS2-HW-V"
			| b"UniJIS-UTF16-H"
			| b"UniJIS-UTF16-V"
	)
}

//------------------------------------------------------------------------------
/**
 * `doc` の単純フォント `font` に対する `encoding` が既知の欧文符号と一致するかを返します。
 * 標準欧文書体以外で符号が不明な場合や Differences の解析失敗時は偽を返します。
 */
//------------------------------------------------------------------------------
fn is_latin_encoding(doc: &Document, font: &Dictionary, encoding: &Encoding<'_>) -> bool {
	let is_standard = matches!(
		font.get_deref(b"BaseFont", doc).and_then(Object::as_name),
		Ok(b"Helvetica"
			| b"Helvetica-Bold"
			| b"Helvetica-Oblique"
			| b"Helvetica-BoldOblique"
			| b"Times-Roman"
			| b"Times-Bold"
			| b"Times-Italic"
			| b"Times-BoldItalic"
			| b"Courier"
			| b"Courier-Bold"
			| b"Courier-Oblique"
			| b"Courier-BoldOblique")
	);
	let known = |name: &[u8]| {
		matches!(
			name,
			b"StandardEncoding" | b"WinAnsiEncoding" | b"MacRomanEncoding"
		)
	};
	// 存在しない指定だけを既定書体で補い、参照切れや未知の Encoding を拒否する。
	match font.get_deref(b"Encoding", doc) {
		Ok(Object::Name(name)) => known(name),
		Ok(Object::Dictionary(dict)) => {
			let base = dict.get(b"BaseEncoding").and_then(Object::as_name);
			(!dict.has(b"Type") || dict.has_type(b"Encoding"))
				&& (base.is_ok_and(known) || (!dict.has(b"BaseEncoding") && is_standard))
				&& dict.has(b"Differences") == matches!(encoding, Encoding::Differences(_))
		}
		_ => !font.has(b"Encoding") && is_standard,
	}
}

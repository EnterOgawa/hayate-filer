//------------------------------------------------------------------------------
/*!
 * - ファイル: pdf.rs
 * - 概要: 編集済みの画面画像を一枚一ページの PDF に書き出します。
 * - バージョン: 01.01.00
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

use std::io::{self, Write};

use flate2::{Compression, write::ZlibEncoder};

use super::Shot;

// PDF の既定単位は 1/72 インチ。標準の出力寸法は 96 dpi 相当とする。
const POINTS_PER_PIXEL: f64 = 72.0 / 96.0;
// Adobe PDF Reference 1.7 Appendix C に記載された Acrobat のページ寸法上限（pt）。
const MAX_PAGE_POINTS: f64 = 14_400.0;
// カタログとページツリーに続け、各ページに本体・描画命令・画像・圧縮長を割り当てる。
const FIRST_PAGE: usize = 3;
const PAGE_OBJECTS: usize = 4;
// PDF 1.4 の相互参照表が保持できる 10 桁のバイト位置。
const MAX_OFFSET: u64 = 9_999_999_999;
const BUFFER_PIXELS: usize = 4096;

//------------------------------------------------------------------------------
/**
 * 編集済みの画面画像を指定順に一枚ずつ余白のないページとして出力します。
 *
 * # Arguments
 *
 * - `out`: PDF の先頭から書き込める出力先。存続期間中の排他借用は本呼出し中だけです。
 * - `shots`: 上の行から BGRA で並んだ画面画像の列。所有権を移さず、画素を変更しません。
 *
 * # Returns
 *
 * 画素数を保持した RGB 画像、ページ、相互参照表を書き終えたときに `Ok(())` を返します。
 *
 * # Errors
 *
 * 画像の未指定、寸法とデータ長の不一致は書き込み前に拒否します。圧縮や書き込みの失敗、
 * 相互参照表の桁数超過を返した場合、途中まで書いたデータは呼び出し元が破棄してください。
 *
 * # Notes
 *
 * 圧縮と書き込みを行うため、保存ワーカーで呼び出します。
 */
//------------------------------------------------------------------------------
pub(super) fn encode(out: &mut impl Write, shots: &[Shot]) -> io::Result<()> {
	// 空の文書は作らない。
	if shots.is_empty() {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	// 後続ページの不正も最初の書き込み前に検出する。
	for shot in shots {
		super::stride(shot)?;
	}
	let size = shots
		.len()
		.checked_mul(PAGE_OBJECTS)
		.and_then(|count| count.checked_add(FIRST_PAGE))
		.ok_or(io::ErrorKind::InvalidInput)?;
	let mut offsets = Vec::with_capacity(size - 1);
	let mut header = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
	offsets.push(header.len() as u64);
	header.write_all(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n")?;
	offsets.push(header.len() as u64);
	header.write_all(b"2 0 obj\n<< /Type /Pages /Kids [")?;
	// 総数を検査した範囲で、各ページの先頭オブジェクトを画像の並び順に列挙する。
	for page in (FIRST_PAGE..size).step_by(PAGE_OBJECTS) {
		// 参照の間だけ空白を挿入し、一ページの場合も従来の書式を維持する。
		if page != FIRST_PAGE {
			header.push(b' ');
		}
		write!(header, "{page} 0 R")?;
	}
	writeln!(header, "] /Count {} >>\nendobj", shots.len())?;
	let mut position = 0_u64;
	// 圧縮データは直接出力し、未出力の見出しとオブジェクト位置だけを保持する。
	for shot in shots {
		page_header(&mut header, position, &mut offsets, shot)?;
		out.write_all(&header)?;
		let compressed = write_rgb(out, &shot.pixels)?;
		position += header.len() as u64 + compressed;
		header.clear();
		header.write_all(b"\nendstream\nendobj\n")?;
		offsets.push(position + header.len() as u64);
		writeln!(header, "{} 0 obj\n{compressed}\nendobj", offsets.len())?;
		// 次のページを処理する前に、固定幅の参照位置が表現できるか検査する。
		if position + header.len() as u64 > MAX_OFFSET {
			return Err(io::ErrorKind::FileTooLarge.into());
		}
	}
	let xref = position + header.len() as u64;
	writeln!(header, "xref\n0 {size}\n0000000000 65535 f ")?;
	// 各間接オブジェクトの先頭からのバイト位置を番号順に書く。
	for offset in offsets {
		writeln!(header, "{offset:010} 00000 n ")?;
	}
	writeln!(
		header,
		"trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
	)?;
	out.write_all(&header)
}

//------------------------------------------------------------------------------
/**
 * 検証済みの `shot` のページ本体、描画命令、画像の見出しを `header` に追記します。
 * 出力済みのバイト数 `position` を基準に `offsets` に各位置を記録します。
 * 書式化に失敗した場合は呼び出し側で両バッファを破棄します。
 */
//------------------------------------------------------------------------------
fn page_header(
	header: &mut Vec<u8>,
	position: u64,
	offsets: &mut Vec<u64>,
	shot: &Shot,
) -> io::Result<()> {
	let (width, height) = (f64::from(shot.width), f64::from(shot.height));
	let scale = POINTS_PER_PIXEL.min(MAX_PAGE_POINTS / width.max(height));
	let page_width = format!("{:.9}", width * scale);
	let page_height = format!("{:.9}", height * scale);
	// 画像は上端から並ぶ。正の拡大行列で PDF の画像単位正方形をページ全体に配置する。
	let content = format!("q\n{page_width} 0 0 {page_height} 0 0 cm\n/Screen Do\nQ\n");
	let page = offsets.len() + 1;
	let (contents, image, length) = (page + 1, page + 2, page + 3);
	offsets.push(position + header.len() as u64);
	writeln!(
		header,
		"{page} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {page_width} {page_height}]\n\
		 /Resources << /XObject << /Screen {image} 0 R >> >> /Contents {contents} 0 R >>\nendobj"
	)?;
	offsets.push(position + header.len() as u64);
	writeln!(
		header,
		"{contents} 0 obj\n<< /Length {} >>\nstream\n{content}\nendstream\nendobj",
		content.len()
	)?;
	offsets.push(position + header.len() as u64);
	writeln!(
		header,
		"{image} 0 obj\n<< /Type /XObject /Subtype /Image /Width {} /Height {}\n\
		 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length {length} 0 R >>\nstream",
		shot.width, shot.height
	)
}

//------------------------------------------------------------------------------
/**
 * 検証済みの `pixels` を先頭から RGB に変換して `out` へ可逆圧縮します。
 *
 * # Returns
 *
 * 完成した zlib ストリームのバイト数を返します。
 *
 * # Errors
 *
 * 圧縮または出力に失敗した場合はエラーを返し、書き込み済みのバイトは出力先に残ります。
 */
//------------------------------------------------------------------------------
fn write_rgb(out: &mut impl Write, pixels: &[u8]) -> io::Result<u64> {
	let mut stream = ZlibEncoder::new(out, Compression::fast());
	let mut rgb = [[0_u8; 3]; BUFFER_PIXELS];
	// 画素順を維持し、小さな共通バッファで順次圧縮する。
	for group in pixels.as_chunks::<4>().0.chunks(BUFFER_PIXELS) {
		// 不透明な BGRA の先頭三成分を RGB 順で詰める。
		for (target, source) in rgb.iter_mut().zip(group) {
			*target = [source[2], source[1], source[0]];
		}
		stream.write_all(rgb[..group.len()].as_flattened())?;
	}
	stream.try_finish()?;
	Ok(stream.total_out())
}

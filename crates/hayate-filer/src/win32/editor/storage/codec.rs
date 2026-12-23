//------------------------------------------------------------------------------
/*!
 * - ファイル: codec.rs
 * - 概要: 文書の文字コードと BOM を判定し、再読込して元に戻せる編集文字を符号化します。
 * - バージョン: 01.00.00
 * - 作成日: 2026/12/18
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
use std::ptr::null;
use windows_sys::Win32::Globalization::{WC_NO_BEST_FIT_CHARS, WideCharToMultiByte};

use super::LINE_BYTES;
use crate::win32::compare::text;

// 文字コード選択欄の添字。0 は最初の非 ASCII 文字を含む区間まで判定を保留する。
const AUTO: usize = 0;
const UTF8: usize = 1;
const UTF16_LE: usize = 2;
const UTF16_BE: usize = 3;
const SHIFT_JIS: usize = 4;
const EUC_JP: usize = 5;
const WINDOWS_1252: usize = 6;

/// 作業ファイルにも引き継ぐ本文の符号化と先頭の署名です。
#[derive(Clone, Copy)]
pub(super) struct Format {
	/// 自動判定中だけ 0 を許す選択欄の番号です。
	encoding: usize,
	/// 一度だけ取り除き、保存時にそのまま戻す署名です。
	pub(super) bom: &'static [u8],
}

impl Format {
	//------------------------------------------------------------------------------
	/** 先頭の標本と指定番号を検査します。未指定の単バイト系は完全な行が揃ってから判定します。 */
	//------------------------------------------------------------------------------
	pub(super) fn probe(sample: &[u8], requested: usize, complete: bool) -> io::Result<Self> {
		// 未知の番号での保存、異なる文字コードの署名の誤除去を防ぐ。
		if requested > WINDOWS_1252 {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		// 手動指定でも同じ形式の署名だけをファイル本文から除く。
		let (encoding, bom): (usize, &[u8]) = match (requested, sample) {
			(AUTO | UTF8, [0xef, 0xbb, 0xbf, ..]) => (UTF8, b"\xef\xbb\xbf"),
			(AUTO | UTF16_LE, [0xff, 0xfe, ..]) => (UTF16_LE, b"\xff\xfe"),
			(AUTO | UTF16_BE, [0xfe, 0xff, ..]) => (UTF16_BE, b"\xfe\xff"),
			(AUTO, _) if sample.contains(&0) => {
				// 標本末尾でサロゲート対が切れたときだけ末尾の 1 単位を除いて再判定する。
				let guess = text::decode(sample, AUTO).or_else(|| {
					(!complete && sample.len() >= 2)
						.then(|| text::decode(&sample[..sample.len() - 2], AUTO))?
				});
				let (_, order) = guess.ok_or(io::ErrorKind::InvalidData)?;
				(order, &[])
			}
			_ => (requested, &[]),
		};
		Ok(Self { encoding, bom })
	}

	//------------------------------------------------------------------------------
	/** ASCII だけの場合の既定を UTF-8 として、読み書き用の選択番号を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn encoding(self) -> usize {
		self.encoding.max(UTF8)
	}

	//------------------------------------------------------------------------------
	/** UTF-16 のときだけ改行判定の単位が 2 バイトになります。 */
	//------------------------------------------------------------------------------
	pub(super) fn unit_bytes(self) -> usize {
		// UTF-16 だけは常にコード単位の先頭で改行を探す。
		match self.encoding {
			UTF16_LE | UTF16_BE => 2,
			_ => 1,
		}
	}

	//------------------------------------------------------------------------------
	/** ASCII 文字 1 個の符号列を返します。返り値の先頭から単位幅までが有効です。 */
	//------------------------------------------------------------------------------
	pub(super) fn ascii(self, ch: u8) -> [u8; 2] {
		// ビッグエンディアンの場合だけ先頭にゼロが来る。
		match self.encoding {
			UTF16_BE => [0, ch],
			_ => [ch, 0],
		}
	}

	//------------------------------------------------------------------------------
	/** 行の境界で切った本文を検証します。判定できない文字や不正な制御文字では索引作成を止めます。 */
	//------------------------------------------------------------------------------
	pub(super) fn validate(&mut self, bytes: &[u8]) -> io::Result<()> {
		// 最初の標本以降で NUL が現れても、途中から行境界を UTF-16 として解釈し直さない。
		if self.encoding == AUTO && bytes.contains(&0) {
			return Err(io::ErrorKind::InvalidData.into());
		}
		// ASCII の先頭行だけで UTF-8 に決めず、後方の日本語も判定に使う。
		if self.encoding == AUTO && !bytes.is_ascii() {
			self.encoding = text::decode(bytes, AUTO)
				.ok_or(io::ErrorKind::InvalidData)?
				.1;
			// 途中の UTF-16 署名も同様に、単一の文書の途中で符号化を変更する根拠としない。
			if self.unit_bytes() != 1 {
				return Err(io::ErrorKind::InvalidData.into());
			}
		} else {
			text::decode_body(bytes, self.encoding()).ok_or(io::ErrorKind::InvalidData)?;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 署名を含まない行本体を復号し、変換失敗時は置換文字で隠さず呼び出し元へ返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn decode(self, bytes: &[u8]) -> io::Result<String> {
		text::decode_body(bytes, self.encoding()).ok_or(io::ErrorKind::InvalidData.into())
	}

	//------------------------------------------------------------------------------
	/** 編集確定前に元の符号化での長さを調べ、長すぎて再読込できない行の追加を防ぎます。 */
	//------------------------------------------------------------------------------
	pub(super) fn check_size(self, text: &str) -> io::Result<()> {
		// 対応形式では ASCII を UTF-16 に変換した場合でも元の UTF-8 長の 2 倍以内。
		if text.len() <= LINE_BYTES / 2 {
			return Ok(());
		}
		// 旧来のコードページでは復号後の UTF-8 は元の 3 倍以内。超過が確実なら変換しない。
		let fits = match self.encoding() {
			UTF8 => text.len() <= LINE_BYTES,
			UTF16_LE | UTF16_BE => text.encode_utf16().count() <= LINE_BYTES / 2,
			_ if text.is_ascii() => text.len() <= LINE_BYTES,
			_ if text.len() > LINE_BYTES * 3 => false,
			encoding => legacy(text, encoding)?.len() <= LINE_BYTES,
		};
		// 再読込できない長さなら編集中の状態へ取り込まない。
		if !fits {
			return Err(io::ErrorKind::FileTooLarge.into());
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 編集した行の本文だけを出力します。代替文字や近似変換が必要なら作業ファイルを確定させません。 */
	//------------------------------------------------------------------------------
	pub(super) fn write(self, text: &str, writer: &mut impl Write) -> io::Result<()> {
		// Unicode は可逆な標準変換を使い、旧来の文字コードでは近似変換も拒否する。
		match self.encoding() {
			UTF8 => writer.write_all(text.as_bytes()),
			UTF16_LE | UTF16_BE => {
				// BOM を持たない文書でも、開いたときと同じ順序で書き戻す。
				let bytes = match self.encoding {
					UTF16_LE => u16::to_le_bytes,
					_ => u16::to_be_bytes,
				};
				// 作業用バッファにコード単位ごとに送り、長い行全体を複製しない。
				for unit in text.encode_utf16() {
					writer.write_all(&bytes(unit))?;
				}
				Ok(())
			}
			// 旧来の符号化でも改行などの ASCII は同じ 1 バイト表現になる。
			_ if text.is_ascii() => writer.write_all(text.as_bytes()),
			encoding => {
				let bytes = legacy(text, encoding)?;
				// コードページ固有の対応が不可逆な場合も保存前に検出する。
				if self.decode(&bytes)? != text {
					return Err(io::ErrorKind::InvalidData.into());
				}
				writer.write_all(&bytes)
			}
		}
	}
}

//------------------------------------------------------------------------------
/** 指定した Windows の表で変換し、未対応文字や入力長超過時は途中のデータを捨てます。 */
//------------------------------------------------------------------------------
fn legacy(text: &str, encoding: usize) -> io::Result<Vec<u8>> {
	// 復号側の変換表と対応させ、システムの既定コードページに依存しない。
	let page = match encoding {
		SHIFT_JIS => 932,
		EUC_JP => 20932,
		WINDOWS_1252 => 1252,
		_ => return Err(io::ErrorKind::InvalidInput.into()),
	};
	let wide = text.encode_utf16().collect::<Vec<_>>();
	let count = i32::try_from(wide.len()).map_err(|_| io::ErrorKind::FileTooLarge)?;
	let capacity = count.checked_mul(2).ok_or(io::ErrorKind::FileTooLarge)?;
	let mut bytes = vec![0; capacity as usize];
	let mut replaced = 0;
	// SAFETY: count 個の UTF-16 入力と capacity バイトの独立した出力、置換有無の格納先は
	// 同期呼び出し中だけ貸し出す。既定の代替文字を使用し、その使用時は必ず失敗にする。
	let used = unsafe {
		WideCharToMultiByte(
			page,
			WC_NO_BEST_FIT_CHARS,
			wide.as_ptr(),
			count,
			bytes.as_mut_ptr(),
			capacity,
			null(),
			&mut replaced,
		)
	};
	// 変換表がない場合などは Windows の原因を維持する。
	if used == 0 {
		return Err(io::Error::last_os_error());
	}
	// 保存先に疑問符などの代替表示を書き込まない。
	if replaced != 0 {
		return Err(io::ErrorKind::InvalidData.into());
	}
	bytes.truncate(used as usize);
	// 比較機能の復号時と逆の変換で JIS X 0212 を SS3 付きに戻す。
	if encoding == EUC_JP {
		return euc_jp(&bytes);
	}
	Ok(bytes)
}

//------------------------------------------------------------------------------
/** CP20932 のバイト対を EUC-JP の標準形式へ戻し、不完全な列は失敗とします。 */
//------------------------------------------------------------------------------
fn euc_jp(mut bytes: &[u8]) -> io::Result<Vec<u8>> {
	let mut out = Vec::with_capacity(bytes.len());
	// ASCII と仮名をそのまま通し、補助漢字の点の上位ビットだけを補う。
	while !bytes.is_empty() {
		// 単一バイトと 2 種類のバイト対を区別し、不完全な末尾は受理しない。
		match bytes {
			[ch @ 0..=127, rest @ ..] => {
				out.push(*ch);
				bytes = rest;
			}
			[row @ 0xa1..=0xfe, cell @ 0x21..=0x7e, rest @ ..] => {
				out.extend_from_slice(&[0x8f, *row, cell | 0x80]);
				bytes = rest;
			}
			[first, second, rest @ ..] => {
				out.extend_from_slice(&[*first, *second]);
				bytes = rest;
			}
			_ => return Err(io::ErrorKind::InvalidData.into()),
		}
	}
	Ok(out)
}

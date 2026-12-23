//------------------------------------------------------------------------------
/*!
 * - ファイル: equation.rs
 * - 概要: 数式を組版し、外部参照のないベクトル画像として RTF に埋め込みます。
 * - バージョン: 01.00.01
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

use super::{Rtf, math::Expr};
use crate::win32::theme;
use std::{
	io::{self, Write},
	ptr::{null, null_mut},
};
use windows_sys::{
	Win32::{Foundation::SIZE, Graphics::Gdi as g},
	core::w,
};

/// 基準線を原点とする数式の寸法と描画命令です。
#[derive(Default)]
struct Boxed {
	/// 横幅です。
	width: i32,
	/// 基準線から上方向の高さです。
	up: i32,
	/// 基準線から下方向の高さです。
	down: i32,
	/// 横位置、基準線からの縦位置、文字または水平線です。
	parts: Vec<(i32, i32, Ink)>,
}

/// 入力から作れる命令を制限し、外部ファイルの取り込みを防ぎます。
enum Ink {
	/// フォントの高さと UTF-16 文字列です。
	Text(i32, Vec<u16>),
	/// 分数線・根号の横線の長さです。
	Rule(i32),
}

impl Boxed {
	//------------------------------------------------------------------------------
	/** 子 child を相対位置 x、y に配置し、上下のはみ出しも含む寸法に広げます。 */
	//------------------------------------------------------------------------------
	fn place(&mut self, child: Self, x: i32, y: i32) {
		self.width = self.width.max(x + child.width);
		self.up = self.up.max(child.up - y);
		self.down = self.down.max(child.down + y);
		self.parts.extend(
			child
				.parts
				.into_iter()
				.map(|(a, b, ink)| (a + x, b + y, ink)),
		);
	}
}

/// 同じ作業スレッドだけで使用するメモリ上の拡張メタファイル記録先です。
struct Canvas(g::HDC);

impl Drop for Canvas {
	//------------------------------------------------------------------------------
	/** 失敗時にも未完了の記録を閉じ、生成された画像を破棄します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// 記録を中断したときだけ、閉じていないメタファイルを回収する。
		if !self.0.is_null() {
			// SAFETY: 自身が所有し、まだ閉じていない記録先だけを解放する。
			unsafe {
				g::DeleteEnhMetaFile(g::CloseEnhMetaFile(self.0));
			}
		}
	}
}

impl Canvas {
	//------------------------------------------------------------------------------
	/** 高さ size の数式用書体で run を実行し、失敗時も元の書体を復元します。 */
	//------------------------------------------------------------------------------
	fn font<T>(&self, size: i32, run: impl FnOnce() -> Option<T>) -> Option<T> {
		// SAFETY: 固定書体名を使用し、同じスレッドで選択を解除してから破棄する。
		unsafe {
			let font = g::CreateFontW(
				-size,
				0,
				0,
				0,
				400,
				0,
				0,
				0,
				g::DEFAULT_CHARSET.into(),
				0,
				0,
				0,
				0,
				w!("Times New Roman"),
			);
			// 代替フォントで計測すると描画寸法がずれるため数式の画像化を中止する。
			if font.is_null() {
				return None;
			}
			let old = g::SelectObject(self.0, font);
			// フォントを選択できた場合だけ処理し、削除前に元の選択を復元する。
			let result = if old.is_null() {
				None
			} else {
				let value = run();
				g::SelectObject(self.0, old);
				value
			};
			g::DeleteObject(font);
			result
		}
	}

	//------------------------------------------------------------------------------
	/** 表示文字 value の幅を同じ記録先で計測します。取得失敗時は None を返します。 */
	//------------------------------------------------------------------------------
	fn text(&self, value: &str, size: i32) -> Option<Boxed> {
		let units: Vec<_> = value.encode_utf16().collect();
		// 空文字列には字幅や行の高さを割り当てない。
		if units.is_empty() {
			return Some(Boxed::default());
		}
		let mut extent = SIZE::default();
		self.font(size, || {
			// SAFETY: 同期呼出しの間、指定個数の UTF-16 配列と寸法の出力領域を保持する。
			(unsafe {
				g::GetTextExtentPoint32W(self.0, units.as_ptr(), units.len() as i32, &mut extent)
			} != 0)
				.then_some(())
		})?;
		Some(Boxed {
			width: extent.cx,
			up: size * 4 / 5,
			down: size / 4,
			parts: vec![(0, 0, Ink::Text(size, units))],
		})
	}

	//------------------------------------------------------------------------------
	/** 解析済みの深さ制限内で expr を size に合わせて組み、計測失敗時は原文表示に戻します。 */
	//------------------------------------------------------------------------------
	fn layout(&self, expr: &Expr, size: i32) -> Option<Boxed> {
		let mut line = Boxed::default();
		let small = (size * 7 / 10).max(14);
		match expr {
			Expr::Text(s) => return self.text(s, size),
			Expr::Row(items) => {
				// 直前までの幅を次の開始位置とし、各要素の基準線を揃える。
				for item in items {
					line.place(self.layout(item, size)?, line.width, 0);
				}
			}
			Expr::Fraction(top, bottom) => {
				let a = self.layout(top, (size * 9 / 10).max(14))?;
				let b = self.layout(bottom, (size * 9 / 10).max(14))?;
				let width = a.width.max(b.width) + size / 3;
				let axis = -size / 4;
				let gap = (size / 9).max(2);
				let left = (width - a.width) / 2;
				let y = axis - gap - a.down;
				line.place(a, left, y);
				let left = (width - b.width) / 2;
				let y = axis + gap + b.up;
				line.place(b, left, y);
				line.width = width;
				line.parts.push((0, axis, Ink::Rule(width)));
			}
			Expr::Script { base, sub, sup } => {
				line = self.layout(base, size)?;
				let x = line.width + 1;
				let shift = (line.up * 2 / 3).max(size / 2);
				// 上付き部分の下端が本文の基準線に近づき過ぎないように持ち上げる。
				if let Some(part) = sup {
					let part = self.layout(part, small)?;
					let y = -(shift.max(part.down + size / 4));
					line.place(part, x, y);
				}
				// 上下の添字が両方あっても同じ横位置から下付き部分を配置する。
				if let Some(part) = sub {
					let part = self.layout(part, small)?;
					let y = (size / 4).max(part.up - size / 3);
					line.place(part, x, y);
				}
			}
			Expr::Root(body) => {
				let body = self.layout(body, size)?;
				let height = body.up + body.down + 4;
				let sign = self.text("√", height)?;
				let left = sign.width;
				let y = body.down - sign.down;
				line.place(sign, 0, y);
				line.parts.push((left, -body.up - 2, Ink::Rule(body.width)));
				line.up = line.up.max(height - body.down);
				line.place(body, left, 0);
			}
		}
		Some(line)
	}

	//------------------------------------------------------------------------------
	/** 組版結果 line を単色で記録します。GDI の失敗時に部分画像を使用しません。 */
	//------------------------------------------------------------------------------
	fn draw(&self, line: &Boxed, color: u32) -> Option<()> {
		// SAFETY: 作業スレッド専用の記録先にシステム所有のペンを選択し、そのまま閉じる。
		unsafe {
			g::SetTextColor(self.0, color);
			g::SetBkMode(self.0, g::TRANSPARENT as i32);
			g::SetTextAlign(self.0, g::TA_BASELINE);
			g::SelectObject(self.0, g::GetStockObject(g::DC_PEN));
			g::SetDCPenColor(self.0, color);
		}
		// 基準線からの相対位置を画像上端からの描画位置に直す。
		for (x, y, ink) in &line.parts {
			let y = y + line.up;
			match ink {
				Ink::Text(size, units) => self.font(*size, || {
					// SAFETY: 文字列は指定長を保持し、同期描画の終了まで借用する。
					(unsafe { g::TextOutW(self.0, *x, y, units.as_ptr(), units.len() as i32) } != 0)
						.then_some(())
				})?,
				Ink::Rule(length) => {
					// SAFETY: 有効な記録先へ検証済みの座標を渡し、以前の座標は要求しない。
					unsafe {
						// 分数線や根号の横線に太さを持たせるため隣り合う二本の線を引く。
						for offset in 0..2 {
							// 一部の罫線だけを欠く数式は表示せず原文表示に戻す。
							if g::MoveToEx(self.0, *x, y + offset, null_mut()) == 0
								|| g::LineTo(self.0, x + length, y + offset) == 0
							{
								return None;
							}
						}
					}
				}
			}
		}
		Some(())
	}

	//------------------------------------------------------------------------------
	/** 記録を閉じ、上限内の画像だけを複製します。成否にかかわらず画像の所有権を解放します。 */
	//------------------------------------------------------------------------------
	fn finish(mut self) -> Option<Vec<u8>> {
		// SAFETY: 閉じた記録先を無効化し、照会した長さのバッファにだけ書き込ませる。
		unsafe {
			let image = g::CloseEnhMetaFile(std::mem::replace(&mut self.0, null_mut()));
			// 記録を確定できなければ画像のバイト数を問い合わせない。
			if image.is_null() {
				return None;
			}
			let len = g::GetEnhMetaFileBits(image, 0, null_mut());
			// 一つの式によるメモリ使用を抑え、空の画像も除外する。
			let bytes = if (1..=1024 * 1024).contains(&len) {
				let mut bytes = vec![0; len as usize];
				(g::GetEnhMetaFileBits(image, len, bytes.as_mut_ptr()) == len).then_some(bytes)
			} else {
				None
			};
			g::DeleteEnhMetaFile(image);
			bytes
		}
	}
}

//------------------------------------------------------------------------------
/** 数式を固定解像度で組み、成功時に限って整形結果と画像を返します。 */
//------------------------------------------------------------------------------
fn compose(source: &str, dark: bool) -> Option<(Boxed, Vec<u8>)> {
	let expr = super::math::parse(source)?;
	// SAFETY: 全引数を省略してメモリにだけ記録する。返された DC は Canvas が回収する。
	let canvas = Canvas(unsafe { g::CreateEnhMetaFileW(null_mut(), null(), null(), null()) });
	// メモリ上の記録先を作れなければ GDI での計測を行わない。
	if canvas.0.is_null() {
		return None;
	}
	let line = canvas.layout(&expr, 48)?;
	// 空の画像や極端に大きい式は記録せず、原文のまま表示する。
	if !(1..=8192).contains(&line.width) || !(1..=2048).contains(&(line.up + line.down)) {
		return None;
	}
	// 背景を透明にするため数式の線と文字を本文の配色に合わせる。
	canvas.draw(&line, if dark { theme::TEXT } else { 0x2a211a })?;
	Some((line, canvas.finish()?))
}

//------------------------------------------------------------------------------
/** 数式 source を out に埋め込みます。未対応時は区切りを含む原文を残し、容量超過は呼び出し側に返します。 */
//------------------------------------------------------------------------------
pub(super) fn write_formula(
	out: &mut Rtf,
	source: &str,
	display: bool,
	dark: bool,
	points: u8,
) -> io::Result<()> {
	// 解析や描画で失敗した式も利用者が入力内容を確認できるようにする。
	let Some((line, bytes)) = compose(source, dark) else {
		// 別行と文中の区別が残るように原文の前後に区切りを補う。
		let delim = if display { "$$" } else { "$" };
		out.text(delim)?;
		out.text(source)?;
		return out.text(delim);
	};
	// 別行の数式は文中より大きくし、RTF の表示寸法を twip で求める。
	let scale = (i32::from(points) + if display { 4 } else { 2 }) * 20;
	let w = line.width * scale / 48;
	let h = (line.up + line.down) * scale / 48;
	// 文中の式だけ画像の下端を下げて周囲の文字の基準線に合わせる。
	let lower = if display { 0 } else { line.down * scale / 480 };
	write!(
		out,
		r"{{\dn{lower}{{\pict\emfblip\picw{}\pich{}\picwgoal{w}\pichgoal{h} ",
		w * 127 / 72,
		h * 127 / 72
	)?;
	let hex = b"0123456789abcdef";
	// RTF の画像データとして各バイトを上位桁から二桁の十六進数で書く。
	for byte in bytes {
		out.write_all(&[hex[(byte >> 4) as usize], hex[(byte & 15) as usize]])?;
	}
	out.write_all(b"}}")
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: format.rs
 * - 概要: Markdown を外部参照のない Rich Edit 表示用 RTF に変換します。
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

mod equation;
mod math;

use std::io::{self, Write};

use pulldown_cmark::{
	Alignment, CowStr, Event, HeadingLevel, LinkType, Options, Parser, Tag, TagEnd,
};

use crate::win32::theme;

// 参照リンクの反復展開や表の罫線による出力の肥大化を抑える
const MAX_RTF_BYTES: usize = 16 * 1024 * 1024;
// Rich Edit へ渡す書式グループの入れ子を制限する
const MAX_DEPTH: usize = 64;
// この列数を超えると各セルが細すぎるため、折り返せる区切り付きの段落にする
const MAX_GRID_COLUMNS: usize = 8;

/// 終端を含めて長さを制限する、変換中だけの ASCII 出力先です。
#[derive(Default)]
struct Rtf {
	/// 成功時だけ表示側に所有権を移すバイト列です。
	bytes: Vec<u8>,
}

impl Write for Rtf {
	//------------------------------------------------------------------------------
	/** 上限を超える追記は全体を拒否し、呼出側で変換途中の出力を破棄します。 */
	//------------------------------------------------------------------------------
	fn write(&mut self, input: &[u8]) -> io::Result<usize> {
		// 割り当て前に残量と比べ、URL の再利用で上限を越える場合も停止する
		if input.len() > MAX_RTF_BYTES - self.bytes.len() {
			return Err(io::ErrorKind::InvalidData.into());
		}
		self.bytes.extend_from_slice(input);
		Ok(input.len())
	}

	//------------------------------------------------------------------------------
	/** メモリ内へ直接追記するため、未反映の出力はありません。 */
	//------------------------------------------------------------------------------
	fn flush(&mut self) -> io::Result<()> {
		Ok(())
	}
}

impl Rtf {
	//------------------------------------------------------------------------------
	/** 固定の書体と指定配色の色表を出力します。上限超過時は呼出側で文書を破棄します。 */
	//------------------------------------------------------------------------------
	fn header(&mut self, dark: bool) -> io::Result<()> {
		self.write_all(br"{\rtf1\ansi\ansicpg1252\deff0\uc1{\fonttbl")?;
		self.write_all(br"{\f0\fswiss\fcharset128 MS UI Gothic;}")?;
		self.write_all(br"{\f1\fmodern\fcharset128 MS Gothic;}}{\colortbl ;")?;
		// 本文、見出しとリンク、引用、コード、コード背景、罫線、セル背景の順。本文背景は表示側で設定する
		let colors = if dark {
			[
				theme::TEXT,
				0xffc48c,
				0xdbc4ac,
				0x9feccb,
				theme::PANEL,
				0x736255,
				theme::BASE,
			]
		} else {
			[
				0x2a211a, 0x9e5514, 0x735f4c, 0x58318b, 0xf8f3ee, 0xc9b8ab, 0xffffff,
			]
		};
		// Win32 COLORREF の各成分を RTF が要求する十進数で列挙する
		for color in colors {
			let [red, green, blue, _] = color.to_le_bytes();
			write!(self, r"\red{red}\green{green}\blue{blue};")?;
		}
		self.write_all(b"}")
	}

	//------------------------------------------------------------------------------
	/** 入力を表示文字として追加します。出力上限を超えた場合は呼出側で文書全体を破棄します。 */
	//------------------------------------------------------------------------------
	fn text(&mut self, value: &str) -> io::Result<()> {
		// 補助平面の文字もサロゲート対の順で RTF の符号付き 16 ビット値へ変換する
		for unit in value.encode_utf16() {
			// 予約文字を必ずエスケープし、入力由来の制御語や終端を作らせない
			match u8::try_from(unit) {
				Ok(byte @ (b'\\' | b'{' | b'}')) => self.write_all(&[b'\\', byte])?,
				Ok(b'\n') => self.write_all(br"\line ")?,
				Ok(b'\t') => self.write_all(br"\tab ")?,
				Ok(b'\r') => {}
				Ok(byte @ b' '..=b'~') => self.write_all(&[byte])?,
				Ok(0..=31 | 127) => self.write_all(br"\u-3?")?,
				_ => write!(self, r"\u{}?", unit.cast_signed())?,
			}
		}
		Ok(())
	}
}

/// 各リストの次の番号と、現在表示中の段落・表の情報です。
#[derive(Default)]
struct Layout<'a> {
	/// 本文の文字サイズ。RTF の半ポイント単位です。
	size: u16,
	/// 開いている引用の段数です。
	quotes: usize,
	/// 外側から順に次の項目番号を保存します。箇条書きでは番号を持ちません。
	lists: Vec<Option<u64>>,
	/// タスク記号の有無が判明するまで項目先頭の出力を保留します。
	pending_item: bool,
	/// リスト項目内で段落の二重開始・二重終了を防ぎます。
	paragraph: bool,
	/// 入れ子の画像やリンクのラベル出力後に付加する参照先です。
	links: Vec<CowStr<'a>>,
	/// 表の各列に指定された文字揃えです。
	columns: Vec<Alignment>,
	/// 表の次の列番号です。行ごとに 0 に戻します。
	column: usize,
	/// 表の見出し行だけ背景色と太字を使います。
	header: bool,
}

impl<'a> Layout<'a> {
	//------------------------------------------------------------------------------
	/** 新しい段落の余白、行間、引用・リストの字下げを決めます。失敗時は文書を破棄します。 */
	//------------------------------------------------------------------------------
	fn begin(&mut self, out: &mut Rtf) -> io::Result<()> {
		// 空行を挟むリストでは項目直後に段落開始が届くため、既存の字下げを維持する
		if self.paragraph {
			return Ok(());
		}
		self.paragraph = true;
		// 段数を制限した上で、深い引用でも本文の表示領域が残るようにする
		let left = 240 + 360 * (self.lists.len() + self.quotes).min(10);
		write!(
			out,
			r"\pard\plain\f0\fs{}\cf1\li{left}\ri240\sb60\sa100\sl288\slmult1 ",
			self.size
		)?;
		// Rich Edit で描画されない段落罫の代わりに、引用の先頭を縦線で示す
		if self.quotes > 0 {
			out.write_all(br"\cf3 ")?;
			// 箇条書きの行頭は項目記号を優先し、右にずれないようにする
			if !self.pending_item {
				write!(out, r"\fi-240\tx{left}{{\cf2 \u9474?}}\tab ")?;
			}
		}
		// 折り返した文字が番号の下に入り込まないよう、本文位置をタブでそろえる
		if self.pending_item {
			write!(out, r"\fi-360\tx{left}\sb20\sa40 ")?;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 開いている段落だけを閉じます。出力失敗時は変換を中止します。 */
	//------------------------------------------------------------------------------
	fn finish(&mut self, out: &mut Rtf) -> io::Result<()> {
		// リストの末尾に段落終了と項目終了が続いても、空段落を追加しない
		if self.paragraph {
			out.write_all(br"\par ")?;
			self.paragraph = false;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 項目の先頭に応じて番号と黒丸を置きます。出力上限を超えた場合は変換を中止します。 */
	//------------------------------------------------------------------------------
	fn marker(&mut self, out: &mut Rtf, first: &Event<'_>) -> io::Result<()> {
		self.pending_item = false;
		// 番号付きタスクでは番号とチェック欄を併記し、通常タスクでは黒丸を省く
		match self.lists.last_mut() {
			Some(Some(number)) => {
				write!(out, r"{{\cf2\b {number}.}}\tab ")?;
				// Markdown の開始番号は最大 9 桁で、入力上限内の全項目を加えても u64 に収まる
				*number += 1;
			}
			_ if !matches!(first, Event::TaskListMarker(_)) => {
				out.write_all(br"{\cf2\bullet}\tab ")?
			}
			_ => {}
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 見出し行かどうかと列数に応じて行の書式を選びます。出力失敗時は文書を破棄します。 */
	//------------------------------------------------------------------------------
	fn row(&mut self, out: &mut Rtf, header: bool) -> io::Result<()> {
		self.column = 0;
		self.header = header;
		let count = self.columns.len();
		// 多列の表も、セルの内容を落とさずウィンドウ幅で折り返せるようにする
		if count > MAX_GRID_COLUMNS {
			return self.begin(out);
		}
		out.write_all(br"\trowd\trgaph90\trleft240")?;
		// 見出し行にだけコードと共通の淡い背景を付ける
		let background = if header { 5 } else { 7 };
		// 420 ポイント（8400 twip）の幅に各列を配置する。列数は上限内で、空の表では反復しない
		for column in 1..=count {
			// 全セルに四辺の罫線を付け、空欄でも位置を明確にする
			for side in ["t", "l", "b", "r"] {
				write!(out, r"\clbrdr{side}\brdrs\brdrw10\brdrcf6")?;
			}
			let right = 240 + 8400 * column / count;
			write!(out, r"\clcbpat{background}\cellx{right}")?;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 現在のセルの文字揃えと強調を設定します。出力失敗時は変換を中止します。 */
	//------------------------------------------------------------------------------
	fn cell(&mut self, out: &mut Rtf) -> io::Result<()> {
		// 罫線のある表では列の配置指定を反映し、文字区切りの表では列間だけを区切る
		if self.columns.len() <= MAX_GRID_COLUMNS {
			write!(out, r"\pard\plain\intbl\f0\fs{}\cf1\sb70\sa70", self.size)?;
			// 配置省略時の既定は本文と同じ左揃えとする
			match self.columns.get(self.column) {
				Some(Alignment::Right) => out.write_all(br"\qr ")?,
				Some(Alignment::Center) => out.write_all(br"\qc ")?,
				_ => out.write_all(br"\ql ")?,
			}
		// 文字区切りは先頭の列を除いて入れる
		} else if self.column > 0 {
			out.write_all(br"  {\cf3 |}  ")?;
		}
		self.column += 1;
		// 見出しに続くデータ行では段落の初期化により通常の書式へ戻る
		if self.header {
			out.write_all(br"\b\cf2 ")?;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 開始タグに対応する固定の書式を出力します。出力失敗時は文書とレイアウトを破棄します。 */
	//------------------------------------------------------------------------------
	fn start(&mut self, out: &mut Rtf, tag: Tag<'a>) -> io::Result<()> {
		// ブロック単位の書式は段落で、文字単位の書式はグループで区切る
		match tag {
			Tag::Paragraph => self.begin(out)?,
			Tag::Heading { level, .. } => {
				self.begin(out)?;
				// 文字サイズを本文に対する半ポイント単位の加算値で区別する
				let extra = match level {
					HeadingLevel::H1 => 18,
					HeadingLevel::H2 => 12,
					HeadingLevel::H3 => 8,
					HeadingLevel::H4 => 5,
					HeadingLevel::H5 => 2,
					HeadingLevel::H6 => 0,
				};
				write!(out, r"\sb240\sa140\b\cf2\fs{} ", self.size + extra)?;
			}
			Tag::BlockQuote(_) => {
				self.finish(out)?;
				self.quotes += 1;
			}
			Tag::List(number) => {
				self.finish(out)?;
				self.lists.push(number);
			}
			Tag::Item => {
				self.pending_item = true;
				self.begin(out)?;
			}
			Tag::CodeBlock(_) | Tag::HtmlBlock => {
				self.begin(out)?;
				out.write_all(br"\f1\cf4\highlight5\sb120\sa140 ")?;
			}
			Tag::Table(columns) => {
				self.finish(out)?;
				self.columns = columns;
			}
			Tag::TableHead => self.row(out, true)?,
			Tag::TableRow => self.row(out, false)?,
			Tag::TableCell => self.cell(out)?,
			Tag::Strong => out.write_all(br"{\b ")?,
			Tag::Emphasis => out.write_all(br"{\i ")?,
			Tag::Strikethrough => out.write_all(br"{\strike ")?,
			Tag::Link {
				link_type,
				dest_url,
				..
			} => {
				out.write_all(br"{\cf2\ul ")?;
				// 自動リンクはラベルに URL 自体が現れるため、参照先の重複を省く
				self.links.push(match link_type {
					LinkType::Autolink | LinkType::Email => CowStr::Borrowed(""),
					_ => dest_url,
				});
			}
			Tag::Image { dest_url, .. } => {
				out.write_all(br"{\cf3\i \u9635? ")?;
				self.links.push(dest_url);
			}
			// 有効にしていない拡張のタグでは書式グループを作らない
			_ => {}
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 終了タグで書式を解除し、参照先は文字で表示します。出力失敗時は変換を中止します。 */
	//------------------------------------------------------------------------------
	fn end(&mut self, out: &mut Rtf, tag: TagEnd) -> io::Result<()> {
		// タグの対応はパーサーが保証し、開始時に保存した状態を内側から順に戻す
		match tag {
			TagEnd::Paragraph
			| TagEnd::Heading(_)
			| TagEnd::Item
			| TagEnd::CodeBlock
			| TagEnd::HtmlBlock => self.finish(out)?,
			TagEnd::BlockQuote(_) => self.quotes -= 1,
			TagEnd::List(_) => {
				self.lists.pop();
			}
			TagEnd::TableCell if self.columns.len() <= MAX_GRID_COLUMNS => {
				out.write_all(br"\cell ")?
			}
			TagEnd::TableHead | TagEnd::TableRow => {
				// 文字区切りの行は通常の段落として閉じる
				if self.columns.len() > MAX_GRID_COLUMNS {
					self.finish(out)?;
				} else {
					out.write_all(br"\row ")?;
				}
			}
			TagEnd::Table => out.write_all(br"\pard\plain ")?,
			TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough => out.write_all(b"}")?,
			TagEnd::Link | TagEnd::Image => {
				out.write_all(b"}")?;
				// 代替文字列と URL でも本文と同じエスケープを通す
				if let Some(url) = self.links.pop().filter(|url| !url.is_empty()) {
					out.write_all(br" {\cf3 (")?;
					out.text(&url)?;
					out.write_all(b")}")?;
				}
			}
			_ => {}
		}
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** 独立した数式内の単独の等号などを見出しと誤認しないよう、解析時だけ同じバイト数の仮文字に置換します。コードブロックには触れません。 */
//------------------------------------------------------------------------------
fn protect(source: &str, options: Options) -> std::borrow::Cow<'_, str> {
	let mut copy = std::borrow::Cow::Borrowed(source);
	// 別行数式の区切りがなければ保護対象を探すための解析を省く。
	if !source.contains("$$") {
		return copy;
	}
	let mut until = 0;
	// 原文中のバイト位置を使い、整形前に複数行の数式だけを保護する。
	for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
		// 保護済みの範囲と、見出しや段落の開始位置以外を除外する。
		if range.start < until
			|| !matches!(event, Event::Start(Tag::Heading { .. } | Tag::Paragraph))
		{
			continue;
		}
		// 途中に現れる区切りは通常の文中数式の解析に任せる。
		let Some(rest) = source[range.start..].strip_prefix("$$") else {
			continue;
		};
		// 本文の上限 8192 バイトと閉じ区切りの分だけを探索し、未閉鎖なら原文を残す。
		let Some(len) = rest.as_bytes()[..rest.len().min(8194)]
			.windows(2)
			.position(|pair| pair == b"$$")
		else {
			continue;
		};
		let body = &rest[..len];
		// 単一行や別の数式、コードフェンスを巻き込む候補は置き換えない。
		if !body.contains('\n')
			|| body.contains('$')
			|| body
				.lines()
				.any(|l| l.trim_start().starts_with("~~~") || l.trim_start().starts_with("```"))
		{
			continue;
		}
		until = range.start + 2 + len;
		copy.to_mut()
			.replace_range(range.start + 2..until, &"x".repeat(len));
	}
	copy
}

//------------------------------------------------------------------------------
/**
 * Markdown 本文を Rich Edit のストリーム入力に渡す RTF に整形します。
 *
 * # Arguments
 *
 * - `source`: 読み込み側でサイズを制限し、文字コードを変換した本文です。
 * - `dark`: 読み込み開始時に確定した共通テーマの暗色指定です。
 * - `points`: 本文のポイント数です。
 *
 * # Returns
 *
 * 末尾 NUL を含まない ASCII のバイト列を返します。入力の参照を保持しません。
 *
 * # Errors
 *
 * 入れ子が 64 段、または出力が 16 MiB を超える場合は途中の結果を破棄します。
 *
 * # Thread Safety
 *
 * 共有状態を持たず、ワーカー内で実行できます。ファイルやネットワークへアクセスしません。
 */
//------------------------------------------------------------------------------
pub(super) fn render(source: &str, dark: bool, points: u8) -> io::Result<Vec<u8>> {
	let options = Options::ENABLE_TABLES
		| Options::ENABLE_STRIKETHROUGH
		| Options::ENABLE_TASKLISTS
		| Options::ENABLE_MATH;
	let protected = protect(source, options);
	let mut events = Parser::new_ext(&protected, options)
		.into_offset_iter()
		.peekable();
	let mut layout = Layout {
		size: u16::from(points) * 2,
		..Layout::default()
	};
	let mut out = Rtf::default();
	out.header(dark)?;
	let mut depth = 0;
	// イベントを先頭から順に処理し、深い入力でも再帰呼び出しを行わない
	while let Some((event, range)) = events.next() {
		// リストの先頭段落が明示される場合も、タスク記号の有無はその直後で調べる
		if layout.pending_item && !matches!(event, Event::Start(Tag::Paragraph)) {
			layout.marker(&mut out, &event)?;
		}
		// 書式は固定の制御語に限定し、HTML やコードを含む任意の入力文字列を隔離する
		match event {
			Event::Start(tag) => {
				// タグごとの状態や出力グループを増やす前に上限を調べる
				if depth >= MAX_DEPTH {
					return Err(io::ErrorKind::InvalidData.into());
				}
				depth += 1;
				layout.start(&mut out, tag)?;
			}
			Event::End(tag) => {
				depth -= 1;
				layout.end(&mut out, tag)?;
			}
			Event::Text(value) | Event::Html(value) => {
				let mut text = value.as_ref();
				// コード末尾の改行を段落区切りと重複させない
				if text.ends_with('\n')
					&& matches!(
						events.peek().map(|(e, _)| e),
						Some(Event::End(TagEnd::CodeBlock | TagEnd::HtmlBlock))
					) {
					text = &text[..text.len() - 1];
				}
				out.text(text)?;
			}
			Event::Code(value) | Event::InlineHtml(value) => {
				out.write_all(br"{\f1\cf4\highlight5 ")?;
				out.text(&value)?;
				out.write_all(b"}")?;
			}
			Event::DisplayMath(_) => {
				let raw = &source[range];
				let value = raw
					.strip_prefix("$$")
					.and_then(|s| s.strip_suffix("$$"))
					.unwrap_or(raw);
				equation::write_formula(&mut out, value, true, dark, points)?;
			}
			Event::InlineMath(value) => {
				equation::write_formula(&mut out, &value, false, dark, points)?
			}
			Event::SoftBreak => out.write_all(b" ")?,
			Event::HardBreak => out.write_all(br"\line ")?,
			Event::TaskListMarker(true) => out.write_all(br"{\cf2 \u9745?}\tab ")?,
			Event::TaskListMarker(false) => out.write_all(br"{\cf3 \u9744?}\tab ")?,
			Event::Rule => {
				layout.begin(&mut out)?;
				// 最小幅の画面でも折り返さない長さの罫線文字で区切る
				out.write_all(br"\cf6\fs16 ")?;
				out.text("──────────────────────────────")?;
				layout.finish(&mut out)?;
			}
			_ => {}
		}
	}
	out.write_all(b"}")?;
	Ok(out.bytes)
}

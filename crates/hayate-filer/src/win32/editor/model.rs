//------------------------------------------------------------------------------
/*!
 * - ファイル: model.rs
 * - 概要: 行と表示桁を対応付けて通常編集・矩形編集・検索置換を処理します
 * - バージョン: 01.08.00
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

use super::storage::{Document, Ending};
use std::sync::atomic::AtomicBool;
use std::{
	io,
	ops::Range,
	path::{Path, PathBuf},
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse as kb;

// 検索欄へ自動入力する文字列の上限。UTF-16 の符号単位で数え、超えた場合は全体を見送る
const MAX_QUERY_UNITS: usize = 32_767;

// 1 回の編集で変更前後の本文と履歴用の配列に割り当てる作業量の上限（バイト）
const EDIT_BYTES: usize = 128 * 1024 * 1024;

/// 表示桁を基準にした位置です。行と桁の内部表現は 0 始まりです
pub(super) type Point = (usize, usize);

/// 一件の一致に対する検索方向と置換の指定です
#[derive(Clone, Copy)]
pub(super) enum Search<'a> {
	/// カーソル以降の一致を選択します
	Next,
	/// 選択済みの一致またはカーソルより前の一致を選択します
	Previous,
	/// 選択済みの一致または次の一致を、借用した文字列で置換します
	Replace(&'a str),
}

//------------------------------------------------------------------------------
/** 等幅格子でタブ位置と全角文字の幅を加えた次の桁を返します */
//------------------------------------------------------------------------------
pub(super) fn next(x: usize, ch: char, tab: usize) -> usize {
	match ch {
		'\t' => x + tab - x % tab,
		'\u{1100}'..='\u{115f}'
		| '\u{2e80}'..='\u{a4cf}'
		| '\u{ac00}'..='\u{d7a3}'
		| '\u{f900}'..='\u{faff}'
		| '\u{fe10}'..='\u{fe6f}'
		| '\u{ff01}'..='\u{ff60}'
		| '\u{ffe0}'..='\u{ffe6}'
		| '\u{1f300}'..='\u{1faff}'
		| '\u{20000}'..='\u{3ffff}' => x + 2,
		_ => x + 1,
	}
}

//------------------------------------------------------------------------------
/** 行頭からの表示桁数です */
//------------------------------------------------------------------------------
pub(super) fn width(line: &str, tab: usize) -> usize {
	line.chars().fold(0, |x, ch| next(x, ch, tab))
}

//------------------------------------------------------------------------------
/** タブ幅 tab で行内の指定桁 col を越えない UTF-8 バイト位置と、そこまでの表示桁数を返します */
//------------------------------------------------------------------------------
fn boundary(line: &str, col: usize, tab: usize) -> (usize, usize) {
	let mut x = 0;
	// タブや全角文字の途中を指すときも、その文字の先頭で止める
	for (i, ch) in line.char_indices() {
		let end = next(x, ch, tab);
		// 次の文字境界まで届かなければ、実際に到達できた桁を返す
		if end > col {
			return (i, x);
		}
		x = end;
	}
	(line.len(), x)
}

//------------------------------------------------------------------------------
/** 指定桁を越えない UTF-8 境界を行頭からのバイト数で返します */
//------------------------------------------------------------------------------
pub(super) fn offset(line: &str, col: usize, tab: usize) -> usize {
	boundary(line, col, tab).0
}

//------------------------------------------------------------------------------
/**
 * タブ幅 tab で表示した line の col 桁目を含む単語または空白の範囲を表示桁で返します。
 * 日本語を含む英数字と `_` を同じ単語とし、記号は一文字、行末以降は行末の空範囲とします
 */
//------------------------------------------------------------------------------
fn word_range(line: &str, col: usize, tab: usize) -> Range<usize> {
	let identifier = |ch: char| ch == '_' || ch.is_alphanumeric();
	let mut chars = line.chars().peekable();
	let mut start = 0;
	// 行頭から文字のまとまりを順に調べ、クリック位置を含むものだけを返す
	while let Some(first) = chars.next() {
		// 区切り記号は隣接していてもまとめず、押した一文字だけを選ぶ
		let belongs: fn(char) -> bool = match first {
			ch if identifier(ch) => identifier,
			ch if ch.is_whitespace() => char::is_whitespace,
			_ => |_| false,
		};
		let mut end = next(start, first, tab);
		// タブの表示幅は行頭からの位置に依存するため、前の桁を引き継ぐ
		while let Some(ch) = chars.next_if(|ch| belongs(*ch)) {
			end = next(end, ch, tab);
		}
		// 右端は次の文字の先頭として扱う
		if col < end {
			return start..end;
		}
		start = end;
	}
	start..start
}

//------------------------------------------------------------------------------
/** 一括編集や転送の作業領域を見積もり、超過時は元の内容を変えずに中断します */
//------------------------------------------------------------------------------
fn reserve(budget: &mut usize, n: usize) -> io::Result<()> {
	*budget = budget.checked_sub(n).ok_or(io::ErrorKind::FileTooLarge)?;
	Ok(())
}

/// 一回の編集で交換する行です
struct Patch {
	/// 行の結合で失われる元の改行形式です
	endings: Vec<Ending>,
	/// 先頭行です
	start: usize,
	/// 変更前後の本文です
	lines: [Vec<String>; 2],
}

/// 行単位でまとめて取り消す操作です
struct Change {
	/// 順序を保った変更です
	patches: Vec<Patch>,
	/// 元のカーソルと完了時の位置です
	pos: [Point; 2],
	/// 行頭のタブを増減する前後の選択起点です。通常の置換では選択を解除します
	anchor: [Option<Point>; 2],
	/// 行頭を編集しても維持する矩形選択の指定です
	rect: bool,
}

/// 同じ行での通常入力、削除または選択範囲の置換です。行末の改行は変わりません
struct InlineChange {
	/// 行頭から置換開始位置までの UTF-8 バイト数です。表示上のタブ幅には依存しません
	byte: usize,
	/// 置換される部分と置換後の文字列です。前後の共通部分は文書が所有します
	text: [String; 2],
	/// 変更前後のカーソル位置です。両方とも同じ行を指します
	pos: [Point; 2],
}

/// 取り消しとやり直しの一操作に対応する履歴です
enum History {
	/// 複数行、矩形、字下げ、全置換などの行単位の操作です
	Rows(Change),
	/// 改行を含まない通常の行内編集です
	Inline(InlineChange),
}

/// 専用ワーカーだけが扱う一つの文書です
pub(super) struct Buffer {
	/// 保存対象の絶対パスです
	pub path: PathBuf,
	/// 部分読み込みする原本と変更です
	pub doc: Document,
	/// 現在の行と表示桁です
	pub pos: Point,
	/// 選択開始位置です
	pub anchor: Option<Point>,
	/// 矩形選択の有無です
	pub rect: bool,
	/// タブ間隔です
	pub tab: usize,
	/// 保存時の履歴位置。分岐で失われた場合は None です
	saved_depth: Option<usize>,
	/// 適用済み操作です
	undo: Vec<History>,
	/// 取り消した操作です
	redo: Vec<History>,
}

impl Buffer {

	//------------------------------------------------------------------------------
	/** 読み込みが完了した文書とタブ幅を引き取り、履歴と選択を初期化します */
	//------------------------------------------------------------------------------
	pub fn from_document(path: &Path, doc: Document, tab: usize) -> Self {
		Self {
			path: path.into(),
			doc,
			pos: (0, 0),
			anchor: None,
			rect: false,
			tab,
			saved_depth: Some(0),
			undo: vec![],
			redo: vec![],
		}
	}
	//------------------------------------------------------------------------------
	/** 保存されていない変更の有無を返します */
	//------------------------------------------------------------------------------
	pub fn dirty(&self) -> bool {
		self.saved_depth != Some(self.undo.len())
	}
	//------------------------------------------------------------------------------
	/** 保存に成功した場合だけ編集履歴を確定します */
	//------------------------------------------------------------------------------
	pub fn save(&mut self) -> io::Result<()> {
		// 変更のない文書は書き直さず、保存に失敗したときは両方の履歴を残す
		if self.dirty() {
			self.doc.save()?;
			self.saved_depth = Some(0);
			self.undo.clear();
			self.redo.clear();
		}
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** ノートのみ保存位置を更新し、失敗時は履歴と保存位置を維持します */
	//------------------------------------------------------------------------------
	pub fn save_note(&mut self) -> io::Result<()> {
		if self.dirty() {
			self.doc.save()?;
			self.saved_depth = Some(self.undo.len());
		}
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** 新しい編集を記録し、破棄するやり直し履歴に保存位置があれば無効にします */
	//------------------------------------------------------------------------------
	fn push_history(&mut self, change: History) {
		if self
			.saved_depth
			.is_some_and(|depth| depth > self.undo.len())
		{
			self.saved_depth = None;
		}
		self.undo.push(change);
		self.redo.clear();
	}
	//------------------------------------------------------------------------------
	/** 表示桁の変更では文字境界を維持します */
	//------------------------------------------------------------------------------
	pub fn tabs(&mut self, tab: usize) -> io::Result<()> {
		let s = self.doc.line(self.pos.0)?;
		self.pos.1 = width(&s[..offset(&s, self.pos.1, self.tab)], tab);
		self.tab = tab;
		self.anchor = None;
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** 選択されている表示桁の範囲です。複数行の通常選択では改行を含めます */
	//------------------------------------------------------------------------------
	pub fn selection(&self, row: usize) -> Option<Range<usize>> {
		let a = self.anchor?;
		let (lo, hi) = (a.min(self.pos), a.max(self.pos));
		// 始点と終点が同じ場合や選択行の外側ではコピーや描画の対象を作らない
		if row < lo.0 || row > hi.0 || lo == hi {
			return None;
		}
		// 矩形選択ではドラッグの向きにかかわらず各行を同じ桁で区切る
		Some(if self.rect {
			lo.1.min(hi.1)..lo.1.max(hi.1)
		} else {
			// 通常選択は先頭行と末尾行だけを指定桁で区切り、途中の行を丸ごと含める
			(if row == lo.0 { lo.1 } else { 0 })..(if row == hi.0 { hi.1 } else { usize::MAX })
		})
	}
	//------------------------------------------------------------------------------
	/** p の単語、whole_line が真なら改行を除く行を通常選択します。読取失敗時は位置と選択を保ちます */
	//------------------------------------------------------------------------------
	pub fn select(&mut self, p: Point, whole_line: bool) -> io::Result<()> {
		let row = p.0.min(self.doc.len() - 1);
		let line = self.doc.line(row)?;
		// 行選択はクリックした桁にかかわらず、行頭と行末の空白も含める
		let range = if whole_line {
			0..width(&line, self.tab)
		} else {
			word_range(&line, p.1, self.tab)
		};
		self.anchor = (!range.is_empty()).then_some((row, range.start));
		self.pos = (row, range.end);
		self.rect = false;
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** 単一行の選択本文を検索用に返します。転記対象外は空文字、読取失敗時は選択を保ってエラーを返します */
	//------------------------------------------------------------------------------
	pub fn query(&mut self) -> io::Result<String> {
		// 選択がない場合は行を読まずに検索画面を開けるようにする
		let Some((row, col)) = self.anchor else {
			return Ok(String::new());
		};
		// 改行を含む選択や幅のない選択で検索欄を書き換えない
		if row != self.pos.0 || col == self.pos.1 {
			return Ok(String::new());
		}
		let left = col.min(self.pos.1);
		let right = col.max(self.pos.1);
		// 一文字が占める最大桁数から確実に上限を超える選択を除き、巨大な行の読取を避ける
		if right - left > MAX_QUERY_UNITS.saturating_mul(self.tab.max(2)) {
			return Ok(String::new());
		}
		let line = self.doc.line(row)?;
		let (start, actual_left) = boundary(&line, left, self.tab);
		let (end, actual_right) = boundary(&line, right, self.tab);
		// 矩形が文字の途中や行末の外に掛かる場合、本文に存在しない空白を検索語にしない
		if actual_left != left || actual_right != right {
			return Ok(String::new());
		}
		let text = &line[start..end];
		// 上限より長い選択は途中で切らず、画面への転送用に複製しない
		if text.encode_utf16().nth(MAX_QUERY_UNITS).is_some() {
			return Ok(String::new());
		}
		Ok(text.to_owned())
	}
	//------------------------------------------------------------------------------
	/** 矩形では行末以降も指定桁へ移動します。読込失敗時は位置と選択を保持します */
	//------------------------------------------------------------------------------
	pub fn locate(&mut self, p: Point, extend: bool, rect: bool) -> io::Result<()> {
		let row = p.0.min(self.doc.len() - 1);
		let s = self.doc.line(row)?;
		// 延長中は起点を動かさず、起点を横切ったときも選択方向だけを変える
		if extend {
			self.anchor.get_or_insert(self.pos);
		} else {
			self.anchor = None;
		}
		self.rect = rect;
		self.pos = (
			row,
			// End キーの行末指定は矩形でも通常選択と同じ実在する桁へ移す
			if rect && p.1 != usize::MAX {
				p.1
			} else {
				width(&s[..offset(&s, p.1, self.tab)], self.tab)
			},
		);
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** Shift または矩形指定で選択を延長します。行の取得に失敗したときは移動しません */
	//------------------------------------------------------------------------------
	pub fn navigate(
		&mut self,
		key: u16,
		ctrl: bool,
		shift: bool,
		block: bool,
		rows: usize,
	) -> io::Result<()> {
		let (r, c) = self.pos;
		let s = self.doc.line(r)?;
		let i = offset(&s, c, self.tab);
		let last = self.doc.len() - 1;
		// 矩形だけはタブや全角文字の途中を含む表示桁を一桁ずつ指定できる
		let p = match key {
			kb::VK_LEFT if block => (r, c.saturating_sub(1)),
			kb::VK_RIGHT if block => (r, c + 1),
			kb::VK_LEFT if i > 0 => (
				r,
				width(&s[..s[..i].char_indices().next_back().unwrap().0], self.tab),
			),
			kb::VK_LEFT if r > 0 => (r - 1, usize::MAX),
			kb::VK_RIGHT if i < s.len() => (r, next(c, s[i..].chars().next().unwrap(), self.tab)),
			kb::VK_RIGHT if r < last => (r + 1, 0),
			kb::VK_UP => (r.saturating_sub(1), c),
			kb::VK_DOWN => (r + 1, c),
			kb::VK_PRIOR => (r.saturating_sub(rows), c),
			kb::VK_NEXT => (r + rows, c),
			// Ctrl 併用時は文書の先頭、それ以外は現在行の先頭を選ぶ
			kb::VK_HOME => (if ctrl { 0 } else { r }, 0),
			// Ctrl 併用時は最終行へ移り、行末の桁は本文の長さから決める
			kb::VK_END => (if ctrl { last } else { r }, usize::MAX),
			_ => (r, c),
		};
		self.locate(p, shift || block, block)
	}
	//------------------------------------------------------------------------------
	/** 選択を CRLF で結合し、本文と矩形指定を返します。読込失敗や容量超過時も選択を保持します */
	//------------------------------------------------------------------------------
	pub fn copy(&mut self) -> io::Result<Option<(String, bool)>> {
		// 選択開始前はクリップボードを更新しない
		let Some(a) = self.anchor else {
			return Ok(None);
		};
		// 垂直に移動しただけの矩形で改行だけをコピーしない
		if a == self.pos || self.rect && a.1 == self.pos.1 {
			return Ok(None);
		}
		let mut parts = String::new();
		let mut budget = 32 * 1024 * 1024 - 1;
		// 選択方向によらず上の行から順にコピー用の文字列を組み立てる
		for r in a.0.min(self.pos.0)..=a.0.max(self.pos.0) {
			let s = self.doc.line(r)?;
			// 対象の行にある選択範囲だけをクリップボードに含める
			if let Some(sel) = self.selection(r) {
				// 先頭行の前や最終行の後には区切りの改行を加えない
				if r != a.0.min(self.pos.0) {
					reserve(&mut budget, 2)?;
					parts.push_str("\r\n");
				}
				// 矩形の幅が貼り付け先のタブ位置に左右されないよう表示桁で切り出す
				if self.rect {
					let mut out = String::new();
					let mut x = 0;
					// 各文字が占める表示桁を数え、矩形の右端までたどる
					for ch in s.chars() {
						let end = next(x, ch, self.tab);
						// 残りの文字が矩形外なら長い行の末尾まで走査しない
						if x >= sel.end {
							break;
						}
						// 左端に少しでもかかる文字から出力する
						if end > sel.start {
							// タブや一部だけ選んだ文字は矩形と重なる桁数の空白に置き換える
							if ch == '\t' || x < sel.start || end > sel.end {
								out.push_str(&" ".repeat(end.min(sel.end) - x.max(sel.start)));
							} else {
								out.push(ch);
							}
						}
						x = end;
					}
					// 行末以降の余白もクリップボードの容量を確認してから確保する
					let spaces = sel.len().saturating_sub(width(&out, self.tab));
					reserve(&mut budget, out.encode_utf16().count())?;
					reserve(&mut budget, spaces)?;
					parts.push_str(&out);
					parts.extend(std::iter::repeat_n(' ', spaces));
				} else {
					let slice = &s[offset(&s, sel.start, self.tab)..offset(&s, sel.end, self.tab)];
					reserve(&mut budget, slice.encode_utf16().count())?;
					parts.push_str(slice);
				}
			}
		}
		Ok(Some((parts, self.rect)))
	}
	//------------------------------------------------------------------------------
	/** 選択範囲または前後一文字を削除します */
	//------------------------------------------------------------------------------
	pub fn delete(&mut self, back: bool) -> io::Result<()> {
		// 既存の選択がなければ隣接する文字を一時的な削除範囲にする
		if self.anchor.is_none_or(|a| a == self.pos) {
			self.navigate(
				// Backspace は直前、Delete は直後へ選択を伸ばす
				if back { kb::VK_LEFT } else { kb::VK_RIGHT },
				false,
				true,
				false,
				1,
			)?;
		}
		self.insert("", false)
	}
	//------------------------------------------------------------------------------
	/**
	 * 選択した各行の行頭にタブを 1 つ挿入するか、先頭のタブを 1 つ削除します。
	 * 通常選択の終端が次の行頭ならその行を除き、BOX 選択は両端の行を含めます
	 *
	 * # Arguments
	 *
	 * - `remove`: 真なら Shift+Tab として未選択時も現在行を処理します。
	 *   偽なら未選択時と単一行の通常選択時は従来どおり文字としてタブを入力します
	 *
	 * # Returns
	 *
	 * 行頭の変更を一括で履歴に記録し、選択の向きを保ちます。削除対象がない場合も
	 * `Ok(())` を返し、やり直しを含む履歴を保ちます
	 *
	 * # Errors
	 *
	 * 読取失敗、容量超過、読み取り専用などで変更できないときは本文、選択、履歴を保ちます
	 */
	//------------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "規約第8章の関数契約を rustfmt がタブで字下げするため"
	)]
	pub fn indent(&mut self, remove: bool) -> io::Result<()> {
		let a = self.anchor.unwrap_or(self.pos);
		let (lo, hi) = (a.min(self.pos), a.max(self.pos));
		// 同じ行で BOX の範囲もない場合だけ、通常のタブ入力で選択部分を置き換える
		if !remove && lo.0 == hi.0 && (!self.rect || lo == hi) {
			return self.insert("\t", false);
		}
		// 改行までを選択した場合、選択に文字を含まない次の行は編集しない
		let last = if !self.rect && lo.0 != hi.0 && hi.1 == 0 {
			hi.0 - 1
		} else {
			hi.0
		};
		let mut budget = EDIT_BYTES;
		let mut patches = Vec::<Patch>::new();
		let (mut pos, mut anchor) = (self.pos, self.anchor);
		// 途中の読み取りに失敗しても部分的な変更が残らないよう、全対象行の差分を先に用意する
		for row in lo.0..=last {
			let line = self.doc.line(row)?;
			// 字下げが空白の行や空行は削除対象にせず、原本からの参照も維持する
			if remove && !line.starts_with('\t') {
				continue;
			}
			reserve(&mut budget, 2 * (line.len() + size_of::<String>()) + 1)?;
			// タブは UTF-8 で 1 バイト。表示桁に合わせた空白には変換しない
			let changed = if remove {
				line[1..].to_owned()
			} else {
				format!("\t{line}")
			};
			// 行数が変わらない連続区間をまとめ、各行の改行形式は文書から引き継ぐ
			if let Some(patch) = patches.last_mut()
				&& patch.start + patch.lines[0].len() == row
			{
				patch.lines[0].push(line);
				patch.lines[1].push(changed);
			} else {
				reserve(&mut budget, size_of::<Patch>())?;
				patches.push(Patch {
					start: row,
					endings: vec![],
					lines: [vec![line], vec![changed]],
				});
			}
			// 選択の両端のうち、実際に編集した行の表示桁だけを移す
			for (r, col) in std::iter::once(&mut pos).chain(&mut anchor) {
				// 行頭で終わる通常選択や削除対象外の行は元の桁を保つ
				if *r != row {
					continue;
				}
				// 削除時は行頭で止め、行頭からの通常選択には挿入したタブも含める
				*col = match (remove, self.rect, *col) {
					(true, _, _) => col.saturating_sub(self.tab),
					(false, false, 0) => 0,
					(false, _, _) => col
						.checked_add(self.tab)
						.ok_or(io::ErrorKind::FileTooLarge)?,
				};
			}
		}
		// 片端の行にタブがない場合や矩形がタブの途中から始まる場合も、両端を同じ桁数だけ戻す
		if remove
			&& self.rect
			&& let Some(start) = anchor.as_mut()
		{
			let shift = (a.1 - start.1).min(self.pos.1 - pos.1);
			start.1 = a.1 - shift;
			pos.1 = self.pos.1 - shift;
		}
		self.record(Change {
			patches,
			pos: [self.pos, pos],
			anchor: [self.anchor, anchor],
			rect: self.rect,
		})
	}
	//------------------------------------------------------------------------------
	/** text で選択を置換します。矩形貼り付けや改行を含む場合は行単位で処理し、読取失敗時は編集を保ちます */
	//------------------------------------------------------------------------------
	pub fn insert(&mut self, text: &str, box_paste: bool) -> io::Result<()> {
		let a = self.anchor.unwrap_or(self.pos);
		let (lo, hi) = (a.min(self.pos), a.max(self.pos));
		let block = box_paste || self.rect && self.anchor.is_some();
		// 通常入力では行の共通部分や改行形式を毎回履歴に複製しない
		if !block && lo.0 == hi.0 && !text.contains(['\r', '\n']) {
			return self.insert_inline(lo.1..hi.1, text);
		}
		let text = text.replace("\r\n", "\n").replace('\r', "\n");
		let mut budget = EDIT_BYTES;
		reserve(
			&mut budget,
			text.len() + text.matches('\n').count() * size_of::<String>(),
		)?;
		let mut parts: Vec<_> = text.split('\n').map(str::to_owned).collect();
		// 矩形の貼り付けでは元の選択と入力の双方が収まる行数を確保する
		let end = if block {
			(lo.0 + parts.len()).max(hi.0 + 1)
		} else {
			hi.0 + 1
		};
		let mut before = Vec::new();
		// 影響を受ける既存の行を取り消し用に保存し、行末を越す分は含めない
		for r in lo.0..end.min(self.doc.len()) {
			let line = self.doc.line(r)?;
			reserve(&mut budget, line.len() + size_of::<String>())?;
			before.push(line);
		}
		let after;
		let pos;
		// 矩形操作では行を連結せず左右の列を各行に残す
		if block {
			let (left, right) = (lo.1.min(hi.1), lo.1.max(hi.1));
			let mut lines = Vec::new();
			// 対象の行を上から順に組み立て、文末を越える分は空行から始める
			for i in 0..end - lo.0 {
				let mut s = before.get(i).cloned().unwrap_or_default();
				// 一行の入力は全ての対象行に繰り返し、複数行なら対応する行を使う
				let part = if parts.len() == 1 {
					&parts[0]
				} else {
					parts.get(i).map_or("", String::as_str)
				};
				// 選択の下に続く貼り付けでは既存の文字を消さずに挿入する
				let stop = if i + lo.0 <= hi.0 { right } else { left };
				// 置換範囲の両端でタブの一部分だけを編集できるようにする
				for x in [left, stop] {
					let at = offset(&s, x, self.tab);
					let col = width(&s[..at], self.tab);
					// 境界をまたぐタブだけを等幅の空白に展開し、外側の桁を保つ
					if col < x && s[at..].starts_with('\t') {
						s.replace_range(at..at + 1, &" ".repeat(self.tab - col % self.tab));
					}
				}
				let w = width(&s, self.tab);
				// 行末を越えて文字を入れる場合だけ左端まで空白を補う
				if !part.is_empty() && left > w {
					reserve(&mut budget, left - w)?;
					s.push_str(&" ".repeat(left - w));
				}
				// 矩形の左右に半分だけ掛かる全角文字を削除しない
				let mut start = offset(&s, left, self.tab);
				// 左端が文字の途中なら、その文字を残して次の境界から置換する
				if width(&s[..start], self.tab) < left
					&& let Some(ch) = s[start..].chars().next()
				{
					start += ch.len_utf8();
				}
				let limit = offset(&s, stop, self.tab).max(start);
				reserve(&mut budget, s.len() + part.len() + size_of::<String>())?;
				s.replace_range(start..limit, part);
				lines.push(s);
			}
			let actual = width(&lines[0], self.tab);
			pos = (
				lo.0,
				parts[0]
					.chars()
					.fold(left, |x, ch| next(x, ch, self.tab))
					.min(actual),
			);
			after = lines;
		} else {
			let first = &before[0];
			let last = before.last().unwrap();
			parts[0].insert_str(0, &first[..offset(first, lo.1, self.tab)]);
			pos = (
				lo.0 + parts.len() - 1,
				width(parts.last().unwrap(), self.tab),
			);
			parts
				.last_mut()
				.unwrap()
				.push_str(&last[offset(last, hi.1, self.tab)..]);
			after = parts;
		}
		// 行数が変わる編集は元の改行形式も復元できるように記録する
		let endings = if before.len() != after.len() {
			(lo.0..lo.0 + before.len())
				.map(|r| self.doc.ending(r))
				.collect::<io::Result<_>>()?
		} else {
			vec![]
		};
		self.apply(
			vec![Patch {
				start: lo.0,
				endings,
				lines: [before, after],
			}],
			pos,
		)
	}
	//------------------------------------------------------------------------------
	/** 現在行の表示桁 columns を text で置換します。読取・適用失敗時は位置、選択と両履歴を保ちます */
	//------------------------------------------------------------------------------
	fn insert_inline(&mut self, columns: Range<usize>, text: &str) -> io::Result<()> {
		let mut budget = EDIT_BYTES;
		reserve(&mut budget, text.len())?;
		let line = self.doc.line(self.pos.0)?;
		reserve(&mut budget, line.len() + size_of::<String>())?;
		let (byte, col) = boundary(&line, columns.start, self.tab);
		// 通常の一文字入力では行頭から同じ位置まで二度走査しない
		let end = if columns.is_empty() {
			byte
		} else {
			offset(&line, columns.end, self.tab)
		};
		let dest = text.chars().fold(col, |x, ch| next(x, ch, self.tab));
		let change = InlineChange {
			byte,
			text: [line[byte..end].to_owned(), text.to_owned()],
			pos: [self.pos, (self.pos.0, dest)],
		};
		self.run_inline(line, &change, true)?;
		// 同じ本文を入れ直したときも選択は解除し、やり直し可能な操作は残す
		if change.text[0] != change.text[1] {
			self.push_history(History::Inline(change));
		}
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** 対象行の複製 line に change を順方向か逆方向に適用し、不一致や置換失敗時は文書と選択を保ちます */
	//------------------------------------------------------------------------------
	fn run_inline(
		&mut self,
		mut line: String,
		change: &InlineChange,
		forward: bool,
	) -> io::Result<()> {
		let to = usize::from(forward);
		let (old, new) = (&change.text[1 - to], &change.text[to]);
		// 前後の両版とも、開始位置と置換長の和は編集時の行のバイト長以下
		let range = change.byte..change.byte + old.len();
		// 履歴と対象の文字境界や内容が合わなければ別の範囲を置換しない
		if line.get(range.clone()) != Some(old.as_str()) {
			return Err(io::ErrorKind::InvalidData.into());
		}
		// 本文が変わる場合だけ原本への参照を編集行に切り替える
		if old != new {
			line.try_reserve_exact(new.len().saturating_sub(old.len()))
				.map_err(io::Error::other)?;
			line.replace_range(range, new);
			let row = change.pos[to].0;
			self.doc.replace(row..row + 1, vec![line])?;
		}
		self.pos = change.pos[to];
		self.anchor = None;
		self.rect = false;
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** 通常の差し替えでは成功後に選択を解除して pos へ移動し、失敗時は元の選択と履歴を保ちます */
	//------------------------------------------------------------------------------
	fn apply(&mut self, patches: Vec<Patch>, pos: Point) -> io::Result<()> {
		self.record(Change {
			patches,
			pos: [self.pos, pos],
			anchor: [None; 2],
			rect: false,
		})
	}
	//------------------------------------------------------------------------------
	/** change を適用し、本文が変わった場合だけ一件の履歴にします。適用失敗時は両履歴を保ちます */
	//------------------------------------------------------------------------------
	fn record(&mut self, mut change: Change) -> io::Result<()> {
		change.patches.retain(|p| p.lines[0] != p.lines[1]);
		self.run(&change, true)?;
		// 変更がない場合は取り消した編集を引き続きやり直せるようにする
		if !change.patches.is_empty() {
			self.push_history(History::Rows(change));
		}
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** change を指定方向に反映し、成功時だけ選択を更新します。途中で失敗した場合は適用済みの範囲を逆順に復元します */
	//------------------------------------------------------------------------------
	fn run(&mut self, change: &Change, forward: bool) -> io::Result<()> {
		let side = usize::from(forward);
		let patch = |doc: &mut Document, i: usize, to: usize| {
			// 取り消しでは後から加えた差分から戻し、置換対象の行ずれを防ぐ
			let p = &change.patches[if forward {
				i
			} else {
				change.patches.len() - 1 - i
			}];
			doc.replace(
				p.start..p.start + p.lines[1 - to].len(),
				p.lines[to].clone(),
			)?;
			// 元の行へ戻すときは記録しておいた改行形式も復元する
			if to == 0 {
				doc.restore_endings(p.start, &p.endings);
			}
			Ok(())
		};
		// 一操作分の差分が全て成功してからカーソルと選択を移す
		for i in 0..change.patches.len() {
			// 途中で適用できなければ後続の差分を止め、既に行った変更を戻す
			if let Err(e) = patch(&mut self.doc, i, side) {
				// 適用済みの差分を逆順にたどり、失敗した部分には触れない
				for j in (0..i).rev() {
					patch(&mut self.doc, j, 1 - side)?;
				}
				return Err(e);
			}
		}
		self.pos = change.pos[side];
		self.anchor = change.anchor[side];
		self.rect = change.rect;
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** redo が真ならやり直し、偽なら取り消しを行い、対象行の取得や適用に失敗した場合は両履歴を保ちます */
	//------------------------------------------------------------------------------
	pub fn history(&mut self, redo: bool) -> io::Result<()> {
		// 操作対象がなければカーソルや選択を維持する
		let Some(change) = (if redo {
			self.redo.pop()
		} else {
			self.undo.pop()
		}) else {
			return Ok(());
		};
		// 行内の復元では履歴に記録した行を使い、読取失敗も履歴の戻し先の判定まで保持する
		let result = match &change {
			History::Rows(rows) => self.run(rows, redo),
			History::Inline(edit) => self
				.doc
				.line(edit.pos[0].0)
				.and_then(|line| self.run_inline(line, edit, redo)),
		};
		// 成功時だけ反対側へ渡し、失敗した操作は元の履歴の末尾に戻す
		if redo == result.is_ok() {
			self.undo.push(change);
		} else {
			self.redo.push(change);
		}
		result
	}
	//------------------------------------------------------------------------------
	/** 指定方向に一周し、一致で真を返します。不一致・読取失敗・中断では元の選択、置換失敗では一致の選択を保ちます */
	//------------------------------------------------------------------------------
	pub fn find(
		&mut self,
		needle: &str,
		search: Search<'_>,
		stop: &AtomicBool,
	) -> io::Result<bool> {
		// 空の一致でカーソルが進まないまま成功扱いになるのを防ぐ
		if needle.is_empty() {
			return Ok(false);
		}
		let (mut row, col) = self.pos;
		// 開始行に戻ったら、最初の検索境界に掛かる一致も含めてその行全体を調べる
		for step in 0..=self.doc.len() {
			super::session::check_stop(stop)?;
			let s = self.doc.line(row)?;
			// 開始時だけカーソルで区切り、以降は該当方向の行端から探す
			let mut from = match (step, search) {
				(0, _) => offset(&s, col, self.tab),
				(_, Search::Previous) => s.len(),
				_ => 0,
			};
			// 検索語と一致する通常選択だけを、逆方向の終端または置換の始端に使う
			if step == 0
				&& !matches!(search, Search::Next)
				&& !self.rect
				&& let Some((r, c)) = self.anchor
				&& r == row
				&& c < col
				&& &s[offset(&s, c, self.tab)..from] == needle
			{
				from -= needle.len();
			}
			// 一致位置はどちらの方向でも行頭からの UTF-8 バイト数にそろえる
			let hit = match search {
				Search::Previous => s[..from].rfind(needle),
				Search::Next | Search::Replace(_) => s[from..].find(needle).map(|i| from + i),
			};
			// 一致が確定するまで元の選択とカーソルは動かさない
			if let Some(i) = hit {
				self.anchor = Some((row, width(&s[..i], self.tab)));
				self.pos = (row, width(&s[..i + needle.len()], self.tab));
				self.rect = false;
				// 両方向で選択を同じ向きにし、単一置換ではその範囲だけを編集する
				if let Search::Replace(value) = search {
					self.insert(value, false)?;
				}
				return Ok(true);
			}
			// 文書は空ファイルでも一行あり、先頭の一つ前は末尾になる
			row = match search {
				Search::Previous => row.checked_sub(1).unwrap_or(self.doc.len() - 1),
				Search::Next | Search::Replace(_) => (row + 1) % self.doc.len(),
			};
		}
		Ok(false)
	}
	//------------------------------------------------------------------------------
	/** 一致した行だけを一つの取り消し単位にします */
	//------------------------------------------------------------------------------
	pub fn replace_all(
		&mut self,
		needle: &str,
		value: &str,
		stop: &AtomicBool,
	) -> io::Result<usize> {
		let mut budget = EDIT_BYTES;
		let mut patches = Vec::new();
		let mut count = 0;
		// 全行を走査しながら中止要求を調べ、完了するまで本文には触れない
		for row in 0..self.doc.len() {
			super::session::check_stop(stop)?;
			let line = self.doc.line(row)?;
			let hits = line.matches(needle).count();
			// 一致した行だけを履歴用に保存し、全ての置換結果を準備する
			if hits > 0 {
				reserve(
					&mut budget,
					2 * line.len() + size_of::<Patch>() + 2 * size_of::<String>(),
				)?;
				reserve(
					&mut budget,
					hits.saturating_mul(value.len().saturating_sub(needle.len())),
				)?;
				count += hits;
				let changed = line.replace(needle, value);
				patches.push(Patch {
					start: row,
					endings: vec![],
					lines: [vec![line], vec![changed]],
				});
			}
		}
		// 一致があった場合だけ一括で確定し、最初に置換した行へ移る
		if let Some(p) = patches.first().map(|p| p.start) {
			self.apply(patches, (p, 0))?;
		}
		Ok(count)
	}
}

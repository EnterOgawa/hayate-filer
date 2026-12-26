//------------------------------------------------------------------------------
/*!
 * - ファイル: storage.rs
 * - 概要: テキスト編集ワーカーで原本の行範囲と編集した行を管理します
 * - バージョン: 01.06.00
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

mod codec;
mod pages;
mod save;

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::ops::Range;
use std::path::Path;

use super::symbols::Highlighter;
pub(super) use pages::Ending;
use pages::{Index, Source};
use save::Target;

// コメントや文字列の継続状態だけを保持する間隔です
const SYNTAX_STEP: usize = 256;

// 入力と編集中の本文に共通の、改行を含まない 1 行の符号化後のバイト数上限
const LINE_BYTES: usize = 8 << 20;

/// キーの論理行から次のキーの直前までの参照元です
enum Piece {
	/// 原本の連続する行のうち先頭行の番号だけを記録します
	Original(usize),
	/// 行の内容を変更した場合だけ、本文と後続の改行形式を保持します
	Edited(String, Ending),
}

/// ハンドルを閉じても同じ編集セッション内で原本の変更を検出する照合情報です
#[derive(PartialEq, Eq)]
pub(in crate::win32) struct Revision {
	/// ファイル識別子、サイズ、更新時刻、読み取り専用属性です
	stamp: save::Stamp,
	/// 同じサイズと時刻での内容変更を検出する本文の照合値です
	checksum: u64,
	/// 再読込時に引き継ぐ判定済みの文字コードです
	pub(in crate::win32) encoding: usize,
}

/// 専用ワーカーが所有し、読み込み・検索・編集・保存を直列に実行する文書です
pub(in crate::win32) struct Document {
	/// 編集開始時に確定した保存先と競合検出用の識別情報です
	target: Target,
	/// ページ単位で読み出す保存前の原本です
	source: Source,
	/// 編集後の行番号を起点とした区間です。先頭は必ず 0 です
	pieces: BTreeMap<usize, Piece>,
	/// 行の挿入・削除を反映した行数です。空ファイルも 1 行とします
	lines: usize,
	/// 一定行ごとの行頭状態です。対象外の拡張子では常に空です
	syntax: Vec<Highlighter>,
	/// カーソル移動だけで直前のページを再読込しないための先頭行と状態です
	top: Option<(usize, Highlighter)>,
	/// 画像配置を再確認する論理行です。初回のみ全体を走査します
	pub(super) layout_changes: Option<Range<usize>>,
}

impl Document {
	//------------------------------------------------------------------------------
	/** 最後に開いた、または保存した原本の照合情報を返します。未保存の変更は含めません */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn revision(&self) -> Revision {
		Revision {
			stamp: self.target.stamp,
			checksum: self.source.index.checksum,
			encoding: self.encoding(),
		}
	}

	//------------------------------------------------------------------------------
	/** 編集で無効になった区間を除き、解析を終えて状態を保存した行数を返します */
	//------------------------------------------------------------------------------
	pub(super) fn analyzed_rows(&self) -> usize {
		self.syntax
			.len()
			.saturating_sub(1)
			.saturating_mul(SYNTAX_STEP)
	}

	//------------------------------------------------------------------------------
	/** 指定行までの未解析区間を1区間ずつ返します。対象外の文書と解析済みの行は None です */
	//------------------------------------------------------------------------------
	pub(super) fn next_syntax(&self, row: usize) -> Option<usize> {
		let next = self.syntax.len().saturating_mul(SYNTAX_STEP);
		(next != 0 && next <= row && row < self.lines).then_some(next)
	}

	//------------------------------------------------------------------------------
	/** 確定済みの絶対パスを指定番号（0 は自動）で開きます。I/O や符号化の失敗時は原本を変更しません */
	//------------------------------------------------------------------------------
	pub(super) fn open(path: &Path, encoding: usize) -> io::Result<Self> {
		Self::open_with_progress(path, encoding, &mut |_, _| Ok(()))
	}

	//------------------------------------------------------------------------------
	/** path を encoding で開き、読込済み・総バイト数を progress に渡します。通知・読込の失敗時も原本を保ちます */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn open_with_progress(
		path: &Path,
		encoding: usize,
		progress: &mut dyn FnMut(u64, u64) -> io::Result<()>,
	) -> io::Result<Self> {
		let (target, mut file) = Target::open(path)?;
		// 通知は編集ワーカー上だけで実行し、中断時は原本のハンドルと未完成の索引を破棄する
		let index = Index::open(&mut file, encoding, progress)?;
		let initial = Highlighter::new(path);
		Ok(Self {
			target,
			lines: index.lines,
			// 構文色に対応する文書だけに初期状態を保存する
			syntax: if initial.enabled() {
				vec![initial]
			} else {
				Vec::new()
			},
			top: None,
			layout_changes: Some(0..index.lines),
			source: Source::new(file, index),
			pieces: BTreeMap::from([(0, Piece::Original(0))]),
		})
	}

	//------------------------------------------------------------------------------
	/** 最終改行に続く空行も含めた論理行数を返します */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn len(&self) -> usize {
		self.lines
	}

	//------------------------------------------------------------------------------
	/** 自動判定済みの現在の文字コードを選択欄の番号で返します */
	//------------------------------------------------------------------------------
	pub(super) fn encoding(&self) -> usize {
		self.source.index.format.encoding()
	}

	//------------------------------------------------------------------------------
	/** 原本を読み取り専用で開いたときは編集操作を受け付けません */
	//------------------------------------------------------------------------------
	pub(super) fn writable(&self) -> bool {
		self.target.writable()
	}

	//------------------------------------------------------------------------------
	/** 0 始まりの論理行を原本行または編集済みの行へ対応付けます。範囲外は拒否します */
	//------------------------------------------------------------------------------
	fn locate(&self, index: usize) -> io::Result<(usize, &Piece)> {
		// 最終区間を文書末尾を越えて外挿しない
		if index >= self.lines {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let (&start, piece) = self
			.pieces
			.range(..=index)
			.next_back()
			.ok_or(io::ErrorKind::InvalidData)?;
		Ok((index - start, piece))
	}

	//------------------------------------------------------------------------------
	/** 0 始まりの指定行を改行抜きで返します。範囲外・読取失敗では編集済みの内容を維持します */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn line(&mut self, index: usize) -> io::Result<String> {
		// UI と編集履歴へ引き渡せる独立した文字列にする
		match self.locate(index)? {
			(_, Piece::Edited(text, _)) => Ok(text.clone()),
			(offset, Piece::Original(first)) => self.source.line(*first + offset),
		}
	}

	//------------------------------------------------------------------------------
	/** ワーカーで row 行頭の字句状態を復元します。中止や読込失敗でも完成した区間だけを残します */
	//------------------------------------------------------------------------------
	pub(super) fn syntax_at(
		&mut self,
		row: usize,
		stop: &std::sync::atomic::AtomicBool,
	) -> io::Result<Option<Highlighter>> {
		// 未対応の文書や文末以降では解析の開始位置を計算しない
		if self.syntax.is_empty() || row >= self.lines {
			return Ok(None);
		}
		let index = (row / SYNTAX_STEP).min(self.syntax.len() - 1);
		let mut start = index * SYNTAX_STEP;
		let mut state = &self.syntax[index];
		// 前回の表示位置が対象行に近ければ、そこまでの解析結果を再利用する
		if let Some((saved, previous)) = &self.top
			&& (start..=row).contains(saved)
		{
			start = *saved;
			state = previous;
		}
		let mut state = state.clone();
		// 対象行の直前まで走査し、行をまたぐコメントや文字列の状態を復元する
		for current in start..row {
			super::session::check_stop(stop)?;
			state.scan(&self.line(current)?, |_, _| {});
			// 遠くへ移動し直す場合に備え、一定行数ごとに途中の解析状態を控える
			if (current + 1).is_multiple_of(SYNTAX_STEP) {
				self.syntax.push(state.clone());
			}
		}
		self.top = Some((row, state.clone()));
		Ok(Some(state))
	}

	//------------------------------------------------------------------------------
	/** 行の直後の改行を継承します。原本の取得に失敗したときは編集を中止します */
	//------------------------------------------------------------------------------
	pub(super) fn ending(&mut self, index: usize) -> io::Result<Ending> {
		// 履歴から復元した改行を優先し、原本の区間だけはキャッシュから調べる
		match self.locate(index)? {
			(_, Piece::Edited(_, ending)) => Ok(*ending),
			(offset, Piece::Original(first)) => self.source.ending(*first + offset),
		}
	}

	//------------------------------------------------------------------------------
	/** 履歴の適用直後、先頭行から順に保存しておいた改行を編集行へ戻します。範囲外や原本は変更しません */
	//------------------------------------------------------------------------------
	pub(super) fn restore_endings(&mut self, start: usize, endings: &[Ending]) {
		// 今回差し替えた区間だけに限定し、履歴にない後続の改行へ影響させない
		for (&row, piece) in self
			.pieces
			.range_mut(start..start.saturating_add(endings.len()))
		{
			// 挿入行にのみ適用し、原本への参照はそのままにする
			if let Piece::Edited(_, ending) = piece {
				*ending = endings[row - start];
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 指定した半開区間を改行なしの行に差し替えます。入力・読取失敗時は区間を変更しません */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn replace(
		&mut self,
		range: Range<usize>,
		mut lines: Vec<String>,
	) -> io::Result<()> {
		// 保存できない状態で未保存の履歴を積まない
		if !self.writable() {
			return Err(io::ErrorKind::PermissionDenied.into());
		}
		// 各行は本文だけを受け取り、行区切りはこの文書で保持する
		if range.start > range.end
			|| range.end > self.lines
			|| lines.iter().any(|s| s.contains(['\r', '\n', '\0']))
		{
			return Err(io::ErrorKind::InvalidInput.into());
		}
		// 全文削除後もカーソルを置ける空行を 1 行残す
		if range.len() == self.lines && lines.is_empty() {
			lines.push(String::new());
		}
		let total = (self.lines - range.len())
			.checked_add(lines.len())
			.ok_or(io::ErrorKind::FileTooLarge)?;
		let count = lines.len();
		let mut inserted = Vec::with_capacity(count);
		// 最後に置いた行には元の区間末尾の改行を引き継ぎ、新しく増えた区切りにだけ既定形式を使う
		for (i, text) in lines.into_iter().enumerate() {
			self.source.index.format.check_size(&text)?;
			// 行の結合では元の最後の行、分割では分割後の最後の行に元の改行が対応する
			let ending = match (i + 1, range.len()) {
				(_, 0) => self.source.index.default_ending,
				(last, _) if last == count => self.ending(range.end - 1)?,
				(pos, len) if pos < len => self.ending(range.start + i)?,
				_ => self.source.index.default_ending,
			};
			inserted.push((range.start + i, Piece::Edited(text, ending)));
		}

		// 未変更の後半が同じ原本区間を共有する場合、切れ目に次の原本行を追加する
		if range.end < self.lines
			&& let (offset, Piece::Original(first)) = self.locate(range.end)?
			&& offset != 0
		{
			self.pieces
				.insert(range.end, Piece::Original(*first + offset));
		}
		// 同じ行数の置換では後続のキーを変更しない。多数行の連続置換でも再配置を省く
		if count != range.len() {
			let tail = self.pieces.split_off(&range.end);
			drop(self.pieces.split_off(&range.start));
			let resume = range.start + count;
			self.pieces.extend(
				tail.into_iter()
					.map(|(row, piece)| (resume + (row - range.end), piece)),
			);
		}
		self.pieces.extend(inserted);
		self.lines = total;
		// 行数の変化で後続の行番号がずれた場合だけ末尾まで無効にする
		let end = if count == range.len() {
			range.start + count
		} else {
			usize::MAX
		};
		let changes = self.layout_changes.get_or_insert(range.start..end);
		changes.start = changes.start.min(range.start);
		changes.end = changes.end.max(end);
		// 変更開始行の先頭までは同一。行数が変わらない編集でも後続のコメント状態は変わり得る
		self.syntax.truncate(range.start / SYNTAX_STEP + 1);
		// 変更行より後の表示位置に保存した解析状態は再利用しない
		if self.top.as_ref().is_some_and(|(row, _)| *row > range.start) {
			self.top = None;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 同期・再走査に成功した作業ファイルで置換します。失敗時は編集行を残し、確定後の失敗では退避先も通知します */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn save(&mut self) -> io::Result<()> {
		let source = &mut self.source;
		let pieces = &self.pieces;
		let lines = self.lines;
		self.source = self
			.target
			.save(|file| write_document(source, pieces, lines, file))?;
		self.pieces = BTreeMap::from([(0, Piece::Original(0))]);
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** 編集した行だけを再符号化します。書き込みや同期、再読込に失敗した作業ファイルは呼び出し元が回収します */
//------------------------------------------------------------------------------
fn write_document(
	source: &mut Source,
	pieces: &BTreeMap<usize, Piece>,
	lines: usize,
	file: &mut File,
) -> io::Result<Index> {
	let format = source.index.format;
	let mut writer = BufWriter::with_capacity(256 << 10, &mut *file);
	writer.write_all(format.bom)?;
	let mut ranges = pieces.iter().peekable();
	let mut after_cr = false;
	// 行単位の書込みを避け、連続した未変更区間は元のバイト列をそのまま転記する
	while let Some((&start, piece)) = ranges.next() {
		let end = ranges.peek().map_or(lines, |(next, _)| **next);
		// 元データの転記と編集文字の再符号化を分け、最後の改行だけを共通で処理する
		let ending = match piece {
			Piece::Original(first) => source.copy(
				*first..*first + (end - start),
				&mut writer,
				after_cr,
				end < lines,
			)?,
			Piece::Edited(text, ending) => {
				// 連続する CR と空行の LF が 1 つの改行に結合されないようにする
				if after_cr && text.is_empty() && *ending == Ending::Lf && end < lines {
					format.write("\n", &mut writer)?;
				}
				format.write(text, &mut writer)?;
				*ending
			}
		};
		after_cr = ending == Ending::Cr;
		// 末尾改行は空の最終行で既に表現しているため、区間の間にだけ改行を出力する
		if end < lines {
			format.write(ending.as_str(), &mut writer)?;
		}
	}
	writer.flush()?;
	drop(writer);
	file.sync_all()?;
	let index = Index::scan(file, format)?;
	// 再読込した索引が編集状態と一致する場合だけ、実際の保存先に反映する
	if index.lines != lines {
		return Err(io::ErrorKind::InvalidData.into());
	}
	Ok(index)
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: session.rs
 * - 概要: テキスト編集のディスク操作、検索、表示用の読み出しを専用スレッドで直列化します
 * - バージョン: 01.26.00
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

mod pairs;
mod references;
use super::{
	model::{Buffer, Point, Search},
	storage::Document,
	symbols::{Parser, Tone},
};
use crate::language::Labels;
use references::grep;
use std::{
	io,
	ops::Range,
	path::{Path, PathBuf},
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
		mpsc::{Receiver, SyncSender},
	},
};

//------------------------------------------------------------------------------
/** 総行数に必要な桁数と左右1桁ずつの余白を返します。未読込時は1桁として扱います */
//------------------------------------------------------------------------------
pub(super) fn gutter_columns(total: usize) -> usize {
	total.max(1).ilog10() as usize + 3
}

//------------------------------------------------------------------------------
/** 一覧の全幅から行番号を引き、狭い画面でも本文を最低1桁確保します */
//------------------------------------------------------------------------------
pub(super) fn text_columns(columns: usize, total: usize) -> usize {
	columns.saturating_sub(gutter_columns(total)).max(1)
}

//------------------------------------------------------------------------------
/** 検証済みの添付を文書ワーカーで分類し、外部の関連付けには一般文書と画像だけを渡します */
//------------------------------------------------------------------------------
fn open_attachment(path: PathBuf, out: &mut Reply) -> io::Result<()> {
	use crate::win32::activate::{self, Handler};
	let ext = path
		.extension()
		.unwrap_or_default()
		.to_string_lossy()
		.to_ascii_lowercase();
	let handler = activate::resolve(&path)?;
	match handler {
		Handler::Image | Handler::Associated
			if matches!(
				ext.as_str(),
				"rtf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp"
			) || handler == Handler::Image =>
		{
			let _sta = crate::win32::drag_copy::Apartment::open()?;
			activate::associated(&[path])?;
		}
		Handler::Associated => {
			return Err(io::Error::other(
				"この添付形式は直接開けません。Ctrl+C でファイルをコピーできます。",
			));
		}
		_ => out.attachment = Some((path, handler)),
	}
	Ok(())
}

/// 一つの編集画面で順に実行する操作です
pub(super) enum Action {
	/// ノートの画像保存先を設定します
	NoteRoot(PathBuf),
	/// 編集画面で確定した表です
	NoteTable(Box<super::notes::table::Edit>),
	/// 右クリックしたページ、論理行、確定後の表データが一致するときだけ表を削除します
	RemoveTable(PathBuf, usize, String),
	/// ドラッグ開始時のページ、行、画像参照と確定幅です
	ResizePicture(PathBuf, usize, String, usize),
	/// 本文の現在位置に画像を挿入します
	NoteImage(Vec<u8>),
	/// 本文と原本を残して添付するファイルです
	NoteFiles(String, Vec<PathBuf>),
	/// ドロップ時に確定した本文行と複製するファイルです
	NoteDrop(usize, Vec<PathBuf>),
	/// 保存済みノートのパスを確認し、原本を閉じてから移動します。失敗時は元のパスを使います
	MoveNote(PathBuf, Box<dyn FnOnce() -> Option<PathBuf> + Send>),
	/// 本文の表示行数と行番号を含む全桁数です
	Size(usize, usize, (i32, i32)),
	/// 編集する側を切り替えます
	Side(usize),
	/// 真で現在位置を BOX の起点とし、偽で選択を残したまま延長を終了します
	BoxMode(bool),
	/// 表示位置と選択延長、矩形指定です
	Click(usize, Point, bool, bool),
	/// 編集側、行と表示桁、行全体の指定です。偽なら該当する単語を選択します
	Select(usize, Point, bool),
	/// 仮想キー、Ctrl、Shift、矩形指定です
	Move(u16, bool, bool, bool),
	/// 指定行へ移動します
	Jump(usize),
	/// 現在位置または直前の括弧に対応する文字へ移動します
	MatchPair,
	/// 縦または横の表示開始位置です
	Scroll(bool, usize),
	/// 縦方向の相対移動です
	Wheel(isize),
	/// 本文と矩形貼り付け指定です
	Insert(String, bool),
	/// 真なら行頭タブを取り除き、偽なら選択に応じてタブを挿入します
	Indent(bool),
	/// 前または後ろの文字を削除します
	Delete(bool),
	/// 通常の全選択です
	All,
	/// 操作中の文書から検索欄へ転記できる選択文字列を取得します
	Query,
	/// 選択の有無を確認してからクリップボード用の本文を返します
	Copy(bool),
	/// 取り消しまたはやり直しです
	History(bool),
	/// 選択側を保存します
	Save,
	/// 選択した印刷先を編集ワーカーへ移譲します
	Print(super::print::Printer, u8),
	/// 指定した文字コードで開き直します
	Reload(usize),
	/// タブ間隔を両側に適用します
	Tab(usize),
	/// 検索語、置換文字列、全件指定、色番号です
	Find(String, Option<String>, bool, usize),
	/// 前の一致を探す検索語と、強調色の番号（0 は自動）です
	Previous(String, usize),
	/// 強調語を解除します
	Clear,
	/// 対象ファイルの構造一覧です
	Outline,
	/// カーソル上の識別子の定義（真）または使用箇所（偽）を探します
	Lookup(bool),
	/// フォルダー配下の文字列検索です
	Grep(String, usize),
	/// 検索先のファイルと行番号へ移動します
	Hit(PathBuf, usize),
	/// カーソル行を指定側へ反映します
	Merge(usize),
}

/// 表示する一行です。本文は改行を含みません
#[derive(Default)]
pub(super) struct Line {
	/// 表示するテキストです
	pub text: String,
	/// 表示範囲と重なる字句の UTF-8 バイト範囲と分類です
	pub syntax: Vec<(Range<usize>, Tone)>,
	/// 選択中の表示桁です
	pub selection: Option<Range<usize>>,
	/// 同じ行番号で内容が異なるかを示します
	pub changed: bool,
}

/// 画面一枚分の不変データです
pub(super) struct Page {
	/// 表示対象です
	pub path: PathBuf,
	/// 画面にある行だけです
	pub lines: Vec<Line>,
	/// 文書全体の行数です
	pub total: usize,
	/// キャレットの位置です
	pub pos: Point,
	/// 未保存の編集の有無です
	pub dirty: bool,
	/// 書き込み可能な場合だけ真です
	pub writable: bool,
	/// 復号に使った文字コードです
	pub encoding: usize,
}

/// 同じスクロール位置で描画する画面です
#[derive(Default)]
pub(super) struct View {
	/// 行番号とスクロール用の画面行の対応です
	pub layout: super::notes::picture::Layout,
	/// ノートの本文に描く画像です
	pub pictures: Vec<super::notes::picture::Preview>,
	/// 左から順に並べた文書です
	pub pages: Vec<Page>,
	/// 操作中の側です
	pub active: usize,
	/// 表示開始行と桁です
	pub origin: Point,
	/// タブ間隔です
	pub tab: usize,
	/// 検索語と対応する配色番号です
	pub marks: Vec<(String, usize)>,
	/// 操作側で強調する括弧の行と表示桁です
	pub pair: Option<(Point, Point)>,
}

/// 一覧の表示名と移動方法を決めます
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ListKind {
	/// 開いている文書の宣言です
	Outline,
	/// 文字列の検索結果です
	Grep,
	/// 定義候補です
	Definition,
	/// 識別子を使用する行です
	References,
}

/// 一覧で選択後に開く対象です
pub(super) struct Hit {
	/// 確定した検索ファイルです
	pub path: PathBuf,
	/// 対象行です
	pub row: usize,
	/// 表示用抜粋です
	pub label: String,
}

/// 上部の進捗欄に表示する処理と単位を区別します
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
	/// 原本の読み込みはバイト数で示します
	Load,
	/// 表示位置までの構文解析は行数で示します
	Syntax,
}

/// 処理中の文書と同じ単位で測った進捗です
pub(super) struct Reading {
	/// 表示する処理の種類です
	pub phase: Phase,
	/// 現在処理しているファイル名です
	pub name: String,
	/// 処理済みの量です
	pub done: u64,
	/// 今回の処理対象の総量です
	pub total: u64,
}

/// 途中経過または操作終了時の画面を、要求と同じ順序で通知します
#[derive(Default)]
pub(super) struct Reply {
	/// 印刷前に文字サイズを示し、確認結果を一度だけワーカーへ返すための通知です
	pub wrap_request: Option<(u8, std::sync::mpsc::Sender<io::Result<bool>>)>,
	/// 同時に処理した追加のスクロール要求数です
	pub merged: usize,
	/// 本文を通知済みで、追加の構文色だけを反映する応答です
	pub recolor: bool,
	/// 途中経過のときは画面を差し替えず、完了待ち件数も変更しません
	pub reading: Option<Reading>,
	/// 表示の更新です
	pub view: View,
	/// 操作結果または失敗理由です
	pub notice: String,
	/// UI スレッドで開く検証済みの添付ファイルです
	pub attachment: Option<(PathBuf, crate::win32::activate::Handler)>,
	/// クリップボードへの転送と切り取り要求です
	pub clip: Option<(String, bool, bool)>,
	/// 検索欄への転記要求です。選択対象がないときと読取失敗時は空文字、要求なしは None です
	pub query: Option<String>,
	/// 一覧の種別と移動先です
	pub hits: Option<(ListKind, Vec<Hit>)>,
	/// 更新を通知する保存先の親です
	pub saved: Option<PathBuf>,
}

/// 文書の所有者です。ディスク操作はこのスレッドでのみ実行します
struct Session {
	/// ノートだけが画像を読み込みます
	pictures: Option<super::notes::picture::Cache>,
	/// 完了応答と同じ受信箱に、空きがある場合だけ経過を通知します
	progress: Option<SyncSender<Reply>>,
	/// 読み込みに失敗した場合も再試行用に元パスを残します
	paths: Vec<PathBuf>,
	/// 開いた順の編集バッファです
	buffers: Vec<Buffer>,
	/// 両側共通の先頭行・表示桁です
	origin: Point,
	/// 本文の表示行数と行番号を含む全桁数です
	size: Point,
	/// 入力対象です
	active: usize,
	/// 解除した後も各文書の矩形範囲はコピーに使えるよう独立に保持します
	box_mode: bool,
	/// タブ間隔です
	tab: usize,
	/// 色別の強調語です
	marks: Vec<(String, usize)>,
	/// 翻訳文言です
	t: &'static Labels,
	/// 検索・解析の中断要求です
	stop: Arc<AtomicBool>,
}

impl Session {
	//------------------------------------------------------------------------------
	/** 明示色または順送りで検索語の配色を記憶します */
	//------------------------------------------------------------------------------
	fn mark(&mut self, s: &str, color: usize) {
		// 登録済みの検索語は候補に重ねて追加せず、同じ位置を使う
		if let Some(pair) = self.marks.iter_mut().find(|p| p.0 == s) {
			// 色を明示したときだけ変更し、自動指定では前の色を残す
			if color > 0 {
				pair.1 = color - 1;
			}
		} else {
			self.marks.push((
				s.into(),
				// 新しい語を自動配色するときは五色を順に使う
				if color == 0 {
					self.marks.len() % 5
				} else {
					color - 1
				},
			));
		}
	}
	//------------------------------------------------------------------------------
	/** 変更のある文書を別ファイルの読み込みで破棄しないようにします */
	//------------------------------------------------------------------------------
	fn load(&mut self, path: PathBuf, encoding: usize) -> io::Result<()> {
		// 別名の読込や文字コードの変更で未保存の本文を失わないようにする
		if self.buffers.get(self.active).is_some_and(Buffer::dirty) {
			return Err(io::Error::other(self.t.ed_dirty));
		}
		let mut last = None::<std::time::Instant>;
		let doc = Document::open_with_progress(&path, encoding, &mut |done, total| {
			check_stop(&self.stop)?;
			// 短い読み込みでは表示を切り替えず、応答待ちで走査を止めない
			if total >= 1024 * 1024
				&& done < total
				&& let Some(tx) = &self.progress
				&& last.is_none_or(|at| at.elapsed().as_millis() >= 75)
			{
				let reading = Reading {
					phase: Phase::Load,
					name: path
						.file_name()
						.unwrap_or_default()
						.to_string_lossy()
						.into_owned(),
					done,
					total,
				};
				let _ = tx.try_send(Reply {
					reading: Some(reading),
					..Reply::default()
				});
				last = Some(std::time::Instant::now());
			}
			Ok(())
		})?;
		check_stop(&self.stop)?;
		let b = Buffer::from_document(&path, doc, self.tab);
		// 先の文書の読込に失敗している場合は左右の対応を崩さない
		if self.active > self.buffers.len() {
			return Err(io::Error::other(self.t.ed_unknown));
		}
		self.paths[self.active] = path;
		// 初回だけ末尾に追加し、再読込では同じ側の文書を更新する
		if self.active == self.buffers.len() {
			self.buffers.push(b);
		} else {
			self.buffers[self.active] = b;
		}
		self.origin = (0, 0);
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** 操作結果を `out` に記録し、既存表の編集では表示位置を保持します。入出力失敗時も編集内容を保ち、検索欄の要求には必ず応答します */
	//------------------------------------------------------------------------------
	fn perform(&mut self, action: Action, out: &mut Reply) -> io::Result<()> {
		let t = self.t;
		// 操作中の文書だけを扱う要求と、対象文書を切り替える要求を先に処理する
		match action {
			Action::NoteRoot(root) => {
				self.pictures = Some(super::notes::picture::Cache::new(root));
				return Ok(());
			}
			Action::Size(rows, cols, unit) => {
				if let Some(cache) = &mut self.pictures {
					cache.unit = unit;
				}
				self.size = (rows.max(1), cols.max(1));
				return Ok(());
			}
			Action::Side(i) if i < self.paths.len() => {
				self.active = i;
				return Ok(());
			}
			Action::BoxMode(enabled) => {
				self.box_mode = enabled;
				// 最初の移動で現在位置を起点にするため、前の選択だけを解除する
				if enabled && let Some(b) = self.buffers.get_mut(self.active) {
					b.anchor = None;
					b.rect = true;
				}
				return Ok(());
			}
			Action::MoveNote(original, move_page) => {
				if self.buffers.len() != 1
					|| self.buffers[0].path != original
					|| self.buffers[0].dirty()
				{
					return Err(io::Error::other(t.ed_dirty));
				}
				// Windows では子の原本を保持している間、親ディレクトリを改名できない
				let pos = self.buffers[0].pos;
				self.buffers.clear();
				let path = move_page().unwrap_or(original);
				self.paths[0] = path.clone();
				self.load(path, 0)?;
				return self.buffers[0].locate(pos, false, false);
			}
			Action::Reload(code) => return self.load(self.paths[self.active].clone(), code),
			Action::Query => {
				// 読取失敗や文書を開けなかった場合にも、検索画面を開く要求を失わない
				let query = out.query.insert(String::new());
				let buffer = self
					.buffers
					.get_mut(self.active)
					.ok_or_else(|| io::Error::other(t.ed_unknown))?;
				*query = buffer.query()?;
				return Ok(());
			}
			Action::Hit(ref path, _) => {
				// 既に開いている移動先ではファイルを読み直さず編集内容を使う
				if let Some(i) = self
					.paths
					.iter()
					.position(|p| p == path)
					.filter(|i| *i < self.buffers.len())
				{
					self.active = i;
				} else {
					self.load(path.clone(), 0)?;
				}
			}
			_ => {}
		}
		// クリック先を読めないときに、直前まで操作していた側の選択を変えない
		let side = match action {
			Action::Click(i, ..) | Action::Select(i, ..) => i,
			_ => self.active,
		};
		// 指定された側が未読込なら、別の側へ操作を転用しない
		let Some(b) = self.buffers.get_mut(side) else {
			return Err(io::Error::other(t.ed_unknown));
		};
		// 本文での一文字編集や前後行との結合で表の保存形式を壊さないようにする
		if let Some(cache) = &self.pictures
			&& b.anchor.is_none()
		{
			let (row, col) = b.pos;
			let here = cache.layout.table(row).is_some();
			let blocked = match &action {
				Action::Insert(..)
				| Action::Indent(_)
				| Action::NoteFiles(..)
				| Action::NoteImage(_) => here,
				Action::Delete(true) => {
					here || col == 0 && row > 0 && cache.layout.table(row - 1).is_some()
				}
				Action::Delete(false) => {
					here || cache.layout.table(row + 1).is_some()
						&& col >= super::model::width(&b.doc.line(row)?, b.tab)
				}
				_ => false,
			};
			if blocked {
				out.notice =
					"表はクリックで編集できます。削除は右クリックで「表を削除」を選んでください。"
						.into();
				return Ok(());
			}
		}
		// クリップボードや検索欄の照会では、本文のスクロール位置を変えない
		match action {
			Action::Wheel(delta) => {
				self.origin.0 = self.origin.0.saturating_add_signed(delta);
				return Ok(());
			}
			Action::Scroll(vertical, x) => {
				// 行の移動では横位置、桁の移動では縦位置を維持する
				if vertical {
					self.origin.0 = x;
				} else {
					self.origin.1 = x;
				}
				return Ok(());
			}
			Action::Click(_, p, extend, rect) => {
				// Alt ドラッグだけの場合はクリック位置から選択を始める
				b.locate(p, extend || self.box_mode, rect || self.box_mode)?;
				self.active = side;
			}
			Action::Select(_, p, whole_line) => {
				if !whole_line
					&& p.0 < b.doc.len()
					&& let Some(cache) = &self.pictures
					&& let Some(path) = cache.attachment(&b.doc.line(p.0)?)?
				{
					open_attachment(path, out)?;
					return Ok(());
				}
				b.select(p, whole_line)?;
				self.active = side;
				if whole_line && self.pictures.is_some() {
					return Ok(());
				}
			}
			Action::MatchPair => {
				// 対応する括弧がなければ現在のカーソルと選択を保つ
				let Some((_, target)) = pairs::find(b, &self.stop, None)? else {
					out.notice = t.ed_missing.into();
					return Ok(());
				};
				b.locate(target, self.box_mode, self.box_mode)?;
			}
			Action::Jump(r) | Action::Hit(_, r) => b.locate((r, 0), false, false)?,
			Action::Move(k, c, s, rect) => {
				b.navigate(k, c, s, rect || self.box_mode, self.size.0)?
			}
			Action::ResizePicture(path, row, expected, width) => {
				if self.pictures.is_none() || !b.doc.writable() {
					return Err(io::ErrorKind::PermissionDenied.into());
				}
				let Some((id, _)) = super::notes::picture::reference(&expected) else {
					return Err(io::ErrorKind::InvalidInput.into());
				};
				if b.path != path
					|| row >= b.doc.len()
					|| b.doc.line(row)? != expected
					|| !(1..=32768).contains(&width)
				{
					return Err(io::Error::other(
						"画像が変更されたためサイズを変更できません。",
					));
				}
				let line = format!("![画像](.HayateNotesImages/{id}.bmp \"width={width}\")");
				b.select((row, 0), true)?;
				b.insert(&line, false)?;
				b.select((row, 0), true)?;
				let top = self.layout().screen(row);
				self.origin.0 = self.origin.0.min(top);
				return Ok(());
			}
			Action::RemoveTable(path, row, expected) => {
				if self.pictures.is_none() || !b.doc.writable() {
					return Err(io::ErrorKind::PermissionDenied.into());
				}
				if b.path != path
					|| row >= b.doc.len()
					|| b.doc.line(row)? != expected
					|| !expected.starts_with("!HayateTable1|")
				{
					return Err(io::Error::other("表が変更されたため削除しませんでした。"));
				}
				// 表だけの行と改行をまとめて置換し、周囲の行の内容を維持する
				if row + 1 < b.doc.len() {
					b.locate((row, 0), false, false)?;
					b.locate((row + 1, 0), true, false)?;
				} else if row > 0 {
					b.locate((row - 1, usize::MAX), false, false)?;
					b.locate((row, usize::MAX), true, false)?;
				} else {
					b.select((row, 0), true)?;
				}
				b.insert("", false)?;
			}
			Action::NoteTable(edit) => {
				let edit = *edit;
				let cache = self.pictures.as_ref().ok_or(io::ErrorKind::InvalidInput)?;
				if !b.doc.writable() {
					return Err(io::ErrorKind::PermissionDenied.into());
				}
				if let Some((row, ref old)) = edit.original
					&& (row >= b.doc.len() || b.doc.line(row)? != *old)
				{
					return Err(io::Error::other("表が変更されました。開き直してください。"));
				}
				let mut created = vec![];
				let result = (|| {
					let line = edit.table.store(cache, &mut created)?;
					if let Some((row, _)) = edit.original {
						b.select((row, 0), true)?;
						b.insert(&line, false)
					} else {
						let row = b.pos.0;
						let end = b.pos.1 > 0 && cache.layout.table(row).is_some();
						if end {
							b.select((row, 0), true)?
						}
						b.locate(b.pos, false, false)?;
						let prefix = if b.pos.1 == 0 { "" } else { "\n" };
						let first = row + usize::from(!prefix.is_empty());
						b.insert(&format!("{prefix}{line}\n"), false)?;
						// 画面より高い表でも最初のセルを表示して編集できるようにする
						b.locate((first, 0), false, false)
					}
				})();
				if result.is_err() {
					for path in created {
						let _ = std::fs::remove_file(path);
					}
				}
				result?;
				if let Some((row, _)) = edit.original {
					b.locate((row, 0), false, false)?;
					// セルの移動中に表の先頭へ戻さない
					return Ok(());
				}
			}
			Action::NoteDrop(row, paths) => {
				let cache = self.pictures.as_ref().ok_or(io::ErrorKind::InvalidInput)?;
				if !b.doc.writable() {
					return Err(io::ErrorKind::PermissionDenied.into());
				}
				let line = row.min(b.doc.len() - 1);
				let blank = b.doc.line(line)?.is_empty();
				let append = row > line && !blank;
				let mut mark = cache.attach(&paths)?;
				// 空行を使い、本文の上では行の直前、文末の余白では最後の行の後に置く
				if blank || append {
					mark.pop();
				}
				if append {
					mark.insert(0, '\n');
				}
				let previous = (b.pos, b.anchor, b.rect);
				b.locate((line, if append { usize::MAX } else { 0 }), false, false)?;
				if let Err(error) = b.insert(&mark, false) {
					(b.pos, b.anchor, b.rect) = previous;
					return Err(error);
				}
				// 長い参照の末尾へ横スクロールせず先頭の添付を表示する
				b.locate((line + usize::from(append), 0), false, false)?;
				out.notice = format!("{} 件のファイルを添付しました。", paths.len());
			}
			attachment @ (Action::NoteImage(_) | Action::NoteFiles(..)) => {
				let cache = self.pictures.as_ref().ok_or(io::ErrorKind::InvalidInput)?;
				if !b.doc.writable() || b.rect && b.anchor.is_some() {
					return Err(io::Error::other(
						"画像を挿入できるカーソル位置を選んでください。",
					));
				}
				let mut mark = match attachment {
					Action::NoteImage(data) => cache.save(data)?,
					Action::NoteFiles(mut text, paths) => {
						if !text.is_empty() && !text.ends_with('\n') {
							text.push('\n');
						}
						text.push_str(&cache.attach(&paths)?);
						text
					}
					_ => unreachable!(),
				};
				if let Some(a) = b.anchor
					&& a.0 == b.pos.0
					&& a.1 == 0
					&& b.doc.line(a.0)?.starts_with("![画像](.HayateNotesImages/")
					&& mark.ends_with('\n')
				{
					mark.pop();
				}
				let prefix = if b.anchor.unwrap_or(b.pos).min(b.pos).1 == 0 {
					""
				} else {
					"\n"
				};
				let first =
					b.anchor.unwrap_or(b.pos).min(b.pos).0 + usize::from(!prefix.is_empty());
				b.insert(&format!("{prefix}{mark}"), false)?;
				// 縦長の貼り付け直後は末尾へ飛ばず、先頭から確認できるようにする
				let last = b.pos.0;
				let layout = self.layout();
				if layout.screen(last) - layout.screen(first) >= self.size.0 {
					self.origin = (layout.screen(first), 0);
					return Ok(());
				}
			}
			Action::Insert(text, rect) => b.insert(&text, rect)?,
			Action::Indent(remove) => b.indent(remove)?,
			Action::Delete(back) => b.delete(back)?,
			Action::All => {
				// 末尾を読み取れた場合だけ以前の矩形を文書全体の選択に置き換える
				b.locate((b.doc.len() - 1, usize::MAX), false, false)?;
				b.anchor = Some((0, 0));
			}
			Action::Copy(cut) => {
				out.clip = b.copy()?.map(|(text, rect)| (text, rect, cut));
				if !cut
					&& out.clip.is_none()
					&& let Some(cache) = &self.pictures
					&& let Some(path) = cache.attachment(&b.doc.line(b.pos.0)?)?
				{
					let _sta = crate::win32::drag_copy::Apartment::open()?;
					crate::win32::drag_source::clipboard(&[path], false)?;
					// SAFETY: 同じ STA で設定したファイル一覧を終了前に実体化する
					if unsafe { windows_sys::Win32::System::Ole::OleFlushClipboard() } < 0 {
						return Err(io::Error::other("添付ファイルをコピーできませんでした。"));
					}
					out.notice = "添付ファイルをコピーしました。".into();
				}
				return Ok(());
			}
			Action::History(redo) => b.history(redo)?,
			Action::Print(printer, points) => {
				// 先行する編集を適用した文書を、次の編集要求に移る前に読み出す
				let printer = printer.prepare(points)?;
				if printer.needs_wrap(b.tab, print_lines(&mut b.doc, &self.stop))? {
					confirm_wrap(self.progress.as_ref(), points)?;
				}
				check_stop(&self.stop)?;
				let title = b.path.file_name().unwrap_or_default().to_string_lossy();
				printer.print(&title, b.tab, print_lines(&mut b.doc, &self.stop))?;
				out.notice = t.viewer_printed.into();
				return Ok(());
			}
			Action::Save => {
				// 読み取り専用の文書では保存を始める前に失敗を通知する
				if !b.doc.writable() {
					return Err(io::ErrorKind::PermissionDenied.into());
				}
				if self.pictures.is_some() {
					b.save_note()?;
				} else {
					b.save()?;
				}
				out.saved = b.path.parent().map(Path::to_owned);
				out.notice = t.hex_saved.into();
				return Ok(());
			}
			Action::Tab(n) => {
				// 左右の文書でタブの表示幅とカーソルの桁を同じ基準にそろえる
				for pane in &mut self.buffers {
					pane.tabs(n)?;
				}
				self.tab = n;
			}
			Action::Clear => {
				self.marks.clear();
				return Ok(());
			}
			Action::Find(word, replace, all, color) => {
				// 空の検索語では選択も強調色も変えない
				if word.is_empty() {
					return Ok(());
				}
				// 全件置換は一致数を返し、単一の検索と置換は該当箇所へ移動する
				if all {
					let count =
						b.replace_all(&word, replace.as_deref().unwrap_or_default(), &self.stop)?;
					out.notice = format!("{count} {}", t.ed_result);
				} else {
					let search = replace.as_deref().map_or(Search::Next, Search::Replace);
					// 不一致の場合も検索語を強調対象として残す
					if !b.find(&word, search, &self.stop)? {
						out.notice = t.ed_missing.into();
					}
				}
				self.mark(&word, color);
			}
			Action::Previous(word, color) => {
				// 空の検索語は強調対象に登録しない
				if word.is_empty() {
					return Ok(());
				}
				// 「次を検索」と同じ通知と配色を使い、走査が完了したときだけ登録する
				if !b.find(&word, Search::Previous, &self.stop)? {
					out.notice = t.ed_missing.into();
				}
				self.mark(&word, color);
			}
			Action::Outline => {
				let mut parser = Parser::new(&b.path);
				// 未保存の編集を含む全文から宣言を収集し、中断時には不完全な一覧を返さない
				for row in 0..b.doc.len() {
					check_stop(&self.stop)?;
					parser.push(row, &b.doc.line(row)?);
				}
				out.hits = Some((
					ListKind::Outline,
					parser
						.finish()
						.into_iter()
						.map(|(row, label)| Hit {
							path: b.path.clone(),
							row,
							label: format!("{:>6}    {label}", row + 1),
						})
						.collect(),
				));
			}
			Action::Lookup(definitions) => {
				let (hits, skipped) =
					references::find(&mut self.buffers, self.active, definitions, &self.stop)?;
				// 検索できなかったファイルの件数を伝え、結果の範囲を明らかにする
				if skipped != 0 {
					out.notice = t.search_skipped.replace("{count}", &skipped.to_string());
				}
				// 定義と使用箇所を区別し、結果一覧での移動方法を決められるようにする
				let kind = if definitions {
					ListKind::Definition
				} else {
					ListKind::References
				};
				out.hits = Some((kind, hits));
			}
			Action::Grep(s, color) => {
				// 空の検索語で配下の全ファイルを走査しない
				if s.is_empty() {
					return Ok(());
				}
				let root = b
					.path
					.parent()
					.ok_or(io::ErrorKind::InvalidInput)?
					.to_owned();
				let (hits, skipped) = grep(&root, &mut self.buffers, &s, &self.stop)?;
				out.notice = format!(
					"{} {}   {}",
					hits.len(),
					t.ed_result,
					t.search_skipped.replace("{count}", &skipped.to_string())
				);
				out.hits = Some((ListKind::Grep, hits));
				self.mark(&s, color);
			}
			Action::Merge(to) if self.buffers.len() == 2 => {
				let row = self.buffers[self.active].pos.0;
				let src = &mut self.buffers[1 - to];
				// 転記元に対応行がなければ転記先の内容を消さない
				if row >= src.doc.len() {
					return Ok(());
				}
				let text = src.doc.line(row)?;
				let dst = &mut self.buffers[to];
				// 転記先の末尾を越すときは必要な空行を挿入して行番号をそろえる
				if row >= dst.doc.len() {
					let gap = row + 1 - dst.doc.len();
					dst.locate((dst.doc.len() - 1, usize::MAX), false, false)?;
					dst.insert(&format!("{}{text}", "\n".repeat(gap)), false)?;
				} else {
					dst.locate((row, 0), false, false)?;
					dst.locate((row, usize::MAX), true, false)?;
					dst.insert(&text, false)?;
				}
				self.active = to;
			}
			_ => return Ok(()),
		}
		let (r, c) = self.buffers[self.active].pos;
		let r = self.layout().screen(r);
		let cols = text_columns(self.size.1, self.total_rows());
		self.origin.0 = self.origin.0.clamp((r + 1).saturating_sub(self.size.0), r);
		self.origin.1 = self.origin.1.clamp((c + 1).saturating_sub(cols), c);
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** 比較中は長い側に合わせ、左右で本文の開始桁をそろえます */
	//------------------------------------------------------------------------------
	fn total_rows(&self) -> usize {
		self.buffers
			.iter()
			.map(|b| b.doc.len())
			.max()
			.unwrap_or_default()
	}
	//------------------------------------------------------------------------------
	/** ノートの変更行を再配置し、通常文書では一行ずつの対応を返します */
	//------------------------------------------------------------------------------
	fn layout(&mut self) -> super::notes::picture::Layout {
		if let Some(cache) = &mut self.pictures
			&& let Some(b) = self.buffers.first_mut()
		{
			let (dy, dx) = cache.unit;
			let width = text_columns(self.size.1, b.doc.len()) * dx as usize;
			cache.arrange(&mut b.doc, width, dy as usize);
			return cache.layout.clone();
		}
		Default::default()
	}

	//------------------------------------------------------------------------------
	/** 表示先までの構文解析が必要な側と次に確定する行を返します */
	//------------------------------------------------------------------------------
	fn next_syntax(&self) -> Option<(usize, usize)> {
		self.buffers
			.iter()
			.enumerate()
			.find_map(|(side, buffer)| buffer.doc.next_syntax(self.origin.0).map(|row| (side, row)))
	}
	//------------------------------------------------------------------------------
	/** 実際に表示する行だけを複製し、左右の差分を行単位で検出します */
	//------------------------------------------------------------------------------
	fn render(&mut self, out: &mut Reply) {
		let total = self.total_rows();
		let cols = text_columns(self.size.1, total);
		let layout = self.layout();
		self.origin.0 = self
			.origin
			.0
			.min(layout.screen(total).saturating_sub(self.size.0));
		if self
			.buffers
			.first()
			.is_some_and(|b| layout.table(b.pos.0).is_some())
		{
			self.origin.1 = 0;
		}
		let first = layout.line(self.origin.0);
		let last = layout.line(self.origin.0 + self.size.0 - 1) + 1;
		// 通常のカーソル操作では画面外の行を追加で読まない。強調失敗でも本文は表示します
		let visible = first..last;
		let pair = self
			.buffers
			.get_mut(self.active)
			.filter(|b| visible.contains(&b.pos.0) && b.doc.next_syntax(first).is_none())
			.and_then(|b| pairs::find(b, &self.stop, Some(visible)).ok().flatten());
		let mut view = View {
			pictures: vec![],
			layout,
			pair,
			active: self.active,
			tab: self.tab,
			origin: self.origin,
			marks: self.marks.clone(),
			pages: vec![],
		};
		// 開いている文書ごとに同じ表示位置から描画用の行を集める
		for b in &mut self.buffers {
			let mut lines = Vec::new();
			// 遠い位置に移動したときは可視範囲だけを先に読み、前方の解析を入力待ちに回す
			let mut syntax = if b.doc.next_syntax(first).is_some() {
				None
			} else {
				match b.doc.syntax_at(first, &self.stop) {
					Ok(state) => state,
					Err(err) => {
						out.notice = format!("{} ({err})", self.t.ed_bad);
						None
					}
				}
			};
			// 画面の先頭から最下行または文末までに絞り、不要な読み出しを避ける
			for r in first..last.min(b.doc.len()) {
				match b.doc.line(r) {
					Ok(text) => {
						let mut line = Line {
							text,
							selection: b.selection(r),
							..Line::default()
						};
						// 先行行の解析が終わるまでは構文色を付けず本文を先に表示する
						if let Some(state) = &mut syntax {
							// 横スクロールで見えない領域も解析し、色の範囲は表示分だけを残す
							let left = super::model::offset(&line.text, self.origin.1, self.tab);
							let right = super::model::offset(
								&line.text,
								self.origin.1 + cols + 2,
								self.tab,
							);
							state.scan(&line.text, |span, tone| {
								// 画面の横幅と交わる箇所だけを描画側に送る
								if span.end > left && span.start <= right {
									line.syntax.push((span, tone));
								}
							});
						}
						lines.push(line);
					}
					Err(e) => {
						out.notice = format!("{} ({e})", self.t.ed_bad);
						break;
					}
				}
			}
			if let Some(cache) = &mut self.pictures {
				view.pictures = cache.visible(self.origin.0, self.size.0);
			}
			view.pages.push(Page {
				path: b.path.clone(),
				lines,
				total: b.doc.len(),
				pos: b.pos,
				dirty: b.dirty(),
				writable: b.doc.writable(),
				encoding: b.doc.encoding(),
			});
		}
		// 比較用の文書が左右ともある場合だけ差分を表示する
		if let [a, b] = &mut view.pages[..] {
			// 長い側の最後の表示行まで調べ、片側だけの行も照合する
			for i in 0..a.lines.len().max(b.lines.len()) {
				// 同じ行番号で本文や行の有無が違う場合を差分とする
				if a.lines.get(i).map(|s| &s.text) != b.lines.get(i).map(|s| &s.text) {
					// 左に実在する行だけに印を付け、空の行を補わない
					if let Some(line) = a.lines.get_mut(i) {
						line.changed = true;
					}
					// 左の文末を越えた右だけの行にも差分を示す
					if let Some(line) = b.lines.get_mut(i) {
						line.changed = true;
					}
				}
			}
		}
		out.view = view;
	}
}

//------------------------------------------------------------------------------
/** ワーカーで画面の応答を待ち、取消・通信の切断・画面生成失敗では印刷を中止します */
//------------------------------------------------------------------------------
fn confirm_wrap(progress: Option<&SyncSender<Reply>>, points: u8) -> io::Result<()> {
	let (answer, receiver) = std::sync::mpsc::channel();
	let disconnected = || io::Error::from(io::ErrorKind::BrokenPipe);
	progress
		.ok_or_else(disconnected)?
		.send(Reply {
			wrap_request: Some((points, answer)),
			..Reply::default()
		})
		.map_err(|_| disconnected())?;
	if !receiver.recv().map_err(|_| disconnected())?? {
		return Err(io::ErrorKind::Interrupted.into());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 編集中の文書を先頭から行単位で読み出します。中止や読込エラーは印刷側へ渡します */
//------------------------------------------------------------------------------
fn print_lines<'a>(
	doc: &'a mut Document,
	stop: &'a AtomicBool,
) -> impl Iterator<Item = io::Result<String>> + 'a {
	let count = doc.len();
	(0..count).filter_map(move |row| {
		let line = check_stop(stop).and_then(|()| doc.line(row));
		// 最終改行後のカーソル用の行だけで白紙のページを追加しない
		if row > 0 && row + 1 == count && matches!(&line, Ok(s) if s.is_empty()) {
			return None;
		}
		Some(line)
	})
}

//------------------------------------------------------------------------------
/** 走査中止時は部分的な一覧を確定しません */
//------------------------------------------------------------------------------
pub(super) fn check_stop(stop: &AtomicBool) -> io::Result<()> {
	// 走査を中断した場合は通常の入出力失敗と区別して伝える
	if stop.load(Ordering::Relaxed) {
		Err(io::ErrorKind::Interrupted.into())
	} else {
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** 同じ軸の連続した絶対移動だけを最新位置へまとめ、次の別操作を取り置きます */
//------------------------------------------------------------------------------
fn coalesce(action: &mut Action, rx: &Receiver<Action>, next: &mut Option<Action>) -> usize {
	// スクロール以外の操作はまとめず、一件ずつ順番に処理する
	let Action::Scroll(vertical, position) = action else {
		return 0;
	};
	let mut merged = 0;
	// 受信済みの同じ軸の移動をまとめ、別の操作が現れた時点で止める
	while let Ok(request) = rx.try_recv() {
		match request {
			Action::Scroll(axis, dest) if axis == *vertical => {
				*position = dest;
				merged += 1;
			}
			other => {
				*next = Some(other);
				break;
			}
		}
	}
	merged
}

//------------------------------------------------------------------------------
/** この画面だけの要求を直列実行し、別画面へ古い応答を適用しません */
//------------------------------------------------------------------------------
pub(super) fn run(
	paths: Vec<PathBuf>,
	t: &'static Labels,
	rx: Receiver<Action>,
	tx: SyncSender<Reply>,
	stop: Arc<AtomicBool>,
	owner: usize,
) {
	let mut state = Session {
		pictures: None,
		progress: Some(tx.clone()),
		paths,
		buffers: Vec::new(),
		active: 0,
		box_mode: false,
		origin: (0, 0),
		size: (25, 90),
		marks: vec![],
		tab: 4,
		t,
		stop,
	};
	let mut next = None;
	let mut deferred = false;
	// この画面の操作と遅延した構文解析を順に処理し、通信路の切断で終える
	loop {
		let mut result = Reply::default();
		// 新しい要求が来たら、解析済みの区間を再利用して直ちに次の操作へ移る
		if deferred && next.is_none() {
			match rx.recv_timeout(std::time::Duration::from_millis(35)) {
				Ok(action) => next = Some(action),
				Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
				Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
					let mut last = None::<(usize, std::time::Instant)>;
					// 表示行まで未解析の区間を少しずつ進め、新しい入力や失敗で中断する
					while let Some((side, row)) = state.next_syntax() {
						// 次の操作を取り置き、残りの解析より操作への応答を優先する
						if let Ok(action) = rx.try_recv() {
							next = Some(action);
							break;
						}
						// 読み込みと同様に途中通知で待たない。比較時は対象が変わった直後にも通知する
						if last.is_none_or(|(previous, at)| {
							previous != side || at.elapsed().as_millis() >= 75
						}) {
							let buffer = &state.buffers[side];
							let progress = Reading {
								phase: Phase::Syntax,
								name: buffer
									.path
									.file_name()
									.unwrap_or_default()
									.to_string_lossy()
									.into_owned(),
								done: buffer.doc.analyzed_rows() as u64,
								total: state.origin.0 as u64,
							};
							// 受信箱へ進捗を渡せた場合だけ画面に更新を促す
							if tx
								.try_send(Reply {
									reading: Some(progress),
									..Reply::default()
								})
								.is_ok()
							{
								// SAFETY: 画面には通知だけを送り、進捗の所有権は受信箱へ移している
								unsafe {
									windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
										owner as _,
										super::READY,
										0,
										0,
									);
								}
							}
							last = Some((side, std::time::Instant::now()));
						}
						// 解析に失敗した区間を繰り返さず、表示できる本文を残す
						if let Err(err) = state.buffers[side].doc.syntax_at(row, &state.stop) {
							// 利用者が中止した解析については障害として通知しない
							if err.kind() != io::ErrorKind::Interrupted {
								result.notice = format!("{} ({err})", t.ed_bad);
							}
							break;
						}
					}
					result.recolor = next.is_none();
				}
			}
		}
		// 配色だけを追加表示する際は新しい操作を待たずに描画へ進む
		if !result.recolor {
			// 取り置いた操作を先に使い、送信元が閉じて後続がなければ終了する
			let Some(mut action) = next.take().or_else(|| rx.recv().ok()) else {
				break;
			};
			result.merged = coalesce(&mut action, &rx, &mut next);
			// 操作の失敗後も現時点の表示と原因を画面に返す
			if let Err(e) = state.perform(action, &mut result) {
				// 中止を要求どおりの結果として知らせ、その他の失敗には原因を付ける
				result.notice = if e.kind() == io::ErrorKind::Interrupted {
					t.ed_stopped.to_owned()
				} else {
					format!("{} ({e})", t.ed_bad)
				};
			}
		}
		state.render(&mut result);
		deferred = !result.recolor && state.next_syntax().is_some();
		// 画面が閉じて結果を渡せない場合は更新通知を送らず処理を終える
		if tx.send(result).is_err() {
			break;
		}
		// SAFETY: 親のキューに更新だけを促す。所有権は画面ごとの受信箱が持つ
		unsafe {
			windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
				owner as _,
				super::READY,
				0,
				0,
			);
		}
	}
}

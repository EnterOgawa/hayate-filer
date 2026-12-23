//------------------------------------------------------------------------------
/*!
 * - ファイル: references.rs
 * - 概要: 編集中の文書と親フォルダー配下から識別子の定義・使用行と Grep の一致行を探します。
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

use std::{fs, io, os::windows::fs::MetadataExt, path::Path, sync::atomic::AtomicBool};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use super::super::{
	keywords::{self, Dialect},
	model::{offset, width},
	symbols::Highlighter,
};
use super::{Buffer, Document, Hit, Parser, check_stop};

//------------------------------------------------------------------------------
/**
 * 編集ワーカーで root 以下を列挙し、対象の通常ファイルを一つずつ visit に貸し出します。
 * accept に合うパスが buffers にあれば編集後の内容を使い、他は自動判定で開きます。
 * 読めない項目と再解析ポイントの件数を返します。stop による中断では結果を確定しません。
 */
//------------------------------------------------------------------------------
fn visit_files(
	root: &Path,
	buffers: &mut [Buffer],
	stop: &AtomicBool,
	accept: impl Fn(&Path) -> bool,
	mut visit: impl FnMut(&Path, &mut Document) -> io::Result<()>,
) -> io::Result<usize> {
	let mut dirs = vec![root.to_owned()];
	let mut skipped = 0;
	// 再帰呼び出しを避け、未走査のフォルダーが尽きるまで一つずつ開く。
	while let Some(dir) = dirs.pop() {
		check_stop(stop)?;
		// 一部のフォルダーを開けなくても他の枝の結果を残す。
		let Ok(entries) = fs::read_dir(dir) else {
			skipped += 1;
			continue;
		};
		// フォルダーが大きい場合も次の項目を読む前に中止を確認する。
		for entry in entries {
			check_stop(stop)?;
			// 名前や属性を取得できない項目は種類を推定せずに除外する。
			let Ok((path, meta)) = entry.and_then(|e| Ok((e.path(), e.metadata()?))) else {
				skipped += 1;
				continue;
			};
			// リンクやジャンクションによる範囲外への移動と循環を防ぐ。
			if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
				skipped += 1;
				continue;
			}
			// フォルダー名には対象拡張子の制限を掛けない。
			if meta.is_dir() {
				dirs.push(path);
				continue;
			}
			// 読み込み前に対象外のファイルを除外する。
			if !meta.is_file() || !accept(&path) {
				continue;
			}
			// 同じ画面で開いた文書は指定した文字コードも編集内容も維持する。
			let result = match buffers.iter_mut().find(|b| b.path == path) {
				Some(buffer) => visit(&buffer.path, &mut buffer.doc),
				None => Document::open(&path, 0).and_then(|mut doc| visit(&path, &mut doc)),
			};
			// 中断と読込不能を区別し、後者だけを件数として通知する。
			if result.is_err() {
				check_stop(stop)?;
				skipped += 1;
			}
		}
	}
	check_stop(stop)?;
	Ok(skipped)
}

//------------------------------------------------------------------------------
/** root からの相対表示と抜粋 label に、元の path と 0 始まりの行番号 row を結び付けます。 */
//------------------------------------------------------------------------------
fn hit(root: &Path, path: &Path, row: usize, label: &str) -> Hit {
	Hit {
		path: path.to_owned(),
		row,
		label: format!(
			"{} ({})   {label}",
			path.strip_prefix(root).unwrap_or(path).display(),
			row + 1,
		),
	}
}

//------------------------------------------------------------------------------
/** line の UTF-8 文字境界 at にある一致の手前を最大 31 文字含め、一覧用に 160 文字まで返します。 */
//------------------------------------------------------------------------------
fn excerpt(line: &str, at: usize) -> String {
	let start = line[..at]
		.char_indices()
		.rev()
		.nth(30)
		.map_or(0, |(i, _)| i);
	line[start..].chars().take(160).collect()
}

//------------------------------------------------------------------------------
/**
 * 編集ワーカーで root 以下の文書を検索し、word を含む行とスキップ件数を返します。
 * buffers の未保存の編集も対象とし、stop による中止時には途中の結果を返しません。
 */
//------------------------------------------------------------------------------
pub(super) fn grep(
	root: &Path,
	buffers: &mut [Buffer],
	word: &str,
	stop: &AtomicBool,
) -> io::Result<(Vec<Hit>, usize)> {
	let mut hits = Vec::new();
	let skipped = visit_files(
		root,
		buffers,
		stop,
		|_| true,
		|path, doc| {
			// Grep はコメントや文字列を含む本文全体を行単位で検索する。
			for row in 0..doc.len() {
				check_stop(stop)?;
				let line = doc.line(row)?;
				// 同じ行で複数回一致したときは先頭の位置を抜粋に使う。
				if let Some(at) = line.find(word) {
					hits.push(hit(root, path, row, &excerpt(&line, at)));
				}
			}
			Ok(())
		},
	)?;
	Ok((hits, skipped))
}

//------------------------------------------------------------------------------
/**
 * buffer のカーソル位置かその直前にある識別子を返します。空白の途中やリテラル内は None です。
 * 行頭の字句状態の復元や読込の失敗、stop による中断でも本文、選択、カーソルを保ちます。
 */
//------------------------------------------------------------------------------
fn identifier(buffer: &mut Buffer, stop: &AtomicBool) -> io::Result<Option<String>> {
	let (row, col) = buffer.pos;
	// 構文を判定できない文書からは検索を始めない。
	let Some(mut syntax) = buffer.doc.syntax_at(row, stop)? else {
		return Ok(None);
	};
	let line = buffer.doc.line(row)?;
	let byte = offset(&line, col, buffer.tab);
	let language = Dialect::from_path(&buffer.path);
	// 単語選択の直後は末尾の境界を指す。矩形選択で行末の外にいるときは補完しない。
	for (at, token) in syntax.code_tokens(&line) {
		let end = at + token.len();
		// 桁をまたぐタブの途中から直前の単語に戻らない。
		if at <= byte
			&& (byte < end || byte == end && width(&line[..end], buffer.tab) == col)
			&& token
				.chars()
				.next()
				.is_some_and(|ch| ch.is_alphabetic() || matches!(ch, '_' | '$'))
			&& !keywords::contains(language, token)
		{
			return Ok(Some(token.to_owned()));
		}
	}
	Ok(None)
}

//------------------------------------------------------------------------------
/**
 * doc で word と同名の宣言を調べ、definitions が真なら修飾名、偽なら利用行の抜粋を返します。
 * path で言語を選びます。読込失敗や stop による中断時はこの文書の途中結果を破棄します。
 */
//------------------------------------------------------------------------------
fn scan(
	path: &Path,
	doc: &mut Document,
	word: &str,
	definitions: bool,
	stop: &AtomicBool,
) -> io::Result<Vec<(usize, String)>> {
	let mut parser = Parser::new(path);
	let mut syntax = Highlighter::new(path);
	let mut uses = Vec::new();
	// 宣言の本体や複数行コメントが後続行に続くため、すべての行を出現順に解析する。
	for row in 0..doc.len() {
		check_stop(stop)?;
		let line = doc.line(row)?;
		parser.push(row, &line);
		// 定義の検索では関数一覧の解析結果だけで足りる。
		if definitions {
			continue;
		}
		let mut matches = syntax
			.code_tokens(&line)
			.filter(|&(_, token)| token == word);
		// 一致後も行末まで列挙し、次行に続くコメントや文字列の開始を見落とさない。
		if let Some((at, _)) = matches.next() {
			uses.push((row, 1 + matches.count(), excerpt(&line, at)));
		}
	}
	let declarations = parser
		.finish()
		.into_iter()
		.filter(|(_, name)| name.rsplit([':', '.']).next() == Some(word));
	// 型や親クラスの名前だけが一致したメソッドは定義候補に含めない。
	if definitions {
		return Ok(declarations.collect());
	}
	// 定義と再帰呼び出しが同じ行にある場合、宣言の出現数だけを差し引いて行を残す。
	for (row, _) in declarations {
		check_stop(stop)?;
		// 宣言が複数行なら関数名のある行だけが対象になる。
		if let Ok(index) = uses.binary_search_by_key(&row, |entry| entry.0) {
			uses[index].1 = uses[index].1.saturating_sub(1);
		}
	}
	Ok(uses
		.into_iter()
		.filter_map(|(row, count, text)| (count > 0).then_some((row, text)))
		.collect())
}

//------------------------------------------------------------------------------
/**
 * 編集ワーカーで buffers の active 側にある識別子の定義（definitions が真）か利用行を探します。
 * 現文書の定義を優先し、他の候補は親フォルダー以下の同じ言語のソースから探します。
 * 対象がなければ空の候補とスキップ件数を返します。現文書の読込失敗や stop による中断は
 * エラーを返し、編集中の本文、選択、カーソル、保存状態を変更しません。
 */
//------------------------------------------------------------------------------
pub(super) fn find(
	buffers: &mut [Buffer],
	active: usize,
	definitions: bool,
	stop: &AtomicBool,
) -> io::Result<(Vec<Hit>, usize)> {
	check_stop(stop)?;
	let current = buffers.get_mut(active).ok_or(io::ErrorKind::InvalidInput)?;
	// コード中の識別子を得られない場合は他の文書にアクセスしない。
	let Some(word) = identifier(current, stop)? else {
		return Ok((Vec::new(), 0));
	};
	let source = current.path.clone();
	let root = source.parent().ok_or(io::ErrorKind::InvalidInput)?;
	let mut hits = Vec::new();
	let visit = |path: &Path, doc: &mut Document, hits: &mut Vec<Hit>| -> io::Result<()> {
		let rows = scan(path, doc, &word, definitions, stop)?;
		hits.extend(
			rows.into_iter()
				.map(|(row, text)| hit(root, path, row, &text)),
		);
		Ok(())
	};
	visit(&source, &mut current.doc, &mut hits)?;
	check_stop(stop)?;
	// 同じ文書で定義を解決できれば、フォルダー全体の走査を省く。
	if definitions && !hits.is_empty() {
		return Ok((hits, 0));
	}
	let language = Dialect::from_path(&source);
	let accept = |path: &Path| {
		use Dialect::{C, Cpp};
		let other = Dialect::from_path(path);
		// C と C++ ではヘッダーや実装ファイルを共有できる。
		path != source && (language == other || matches!((language, other), (C, Cpp) | (Cpp, C)))
	};
	let skipped = visit_files(root, buffers, stop, accept, |path, doc| {
		visit(path, doc, &mut hits)
	})?;
	Ok((hits, skipped))
}

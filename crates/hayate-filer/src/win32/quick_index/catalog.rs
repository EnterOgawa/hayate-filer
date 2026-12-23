//------------------------------------------------------------------------------
/*!
 * - ファイル: catalog.rs
 * - 概要: 複数のフォルダーを走査し、今回の重複検索に必要なファイル情報を収集します。
 * - バージョン: 01.02.00
 * - 作成日: 2026/12/23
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

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::SystemTime;

use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use super::{duplicates, query::Query};
use crate::language::Labels;

// 再確保で索引全体を複製しないよう、行と名前を分割する。最終ブロック以外はすべて満杯になる。
const BLOCK: usize = 8192;
// 仮想リストビューの表示可能な最大件数。超過時は途中の索引を採用しない。
const MAX_ROWS: u32 = 100_000_000;

/// 一つの受信先とワーカーだけが共有します。停止と進捗は独立し、結果の同期は通信路が担います。
#[derive(Default)]
pub(super) struct Progress {
	/// 画面が閉じたときや中止時に真とし、次の処理には持ち越しません。
	pub(super) stop: AtomicBool,
	/// 収集または条件照合を終えた項目数です。
	pub(super) done: AtomicUsize,
	/// ハッシュとバイト比較で候補を読み取るごとに加算する延べ回数です。
	pub(super) checked: AtomicUsize,
	/// 索引作成から条件の照合へ進むと真です。
	pub(super) indexed: AtomicBool,
}

impl Progress {
	//------------------------------------------------------------------------------
	/** 中止を確認した場合に限り Interrupted を返します。原本も以前の索引も変更しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn check(&self) -> io::Result<()> {
		// 制御フラグに借用やバッファの公開を伴わないため Relaxed で十分。
		if self.stop.load(Ordering::Relaxed) {
			return Err(io::ErrorKind::Interrupted.into());
		}
		Ok(())
	}
}

/// 項目ごとにパスや個別の文字列領域を持たず、固定長の属性と位置だけを記録します。
struct Record {
	/// ファイルの論理バイト数です。フォルダーでは使いません。
	bytes: u64,
	/// 更新時刻の FILETIME 値です。
	modified: u64,
	/// 親フォルダー番号を上位 31 ビット、フォルダーなら下位 1 ビットを立てます。
	parent_and_kind: u32,
	/// 同一ブロック内で、この名前の直後を指すバイト位置です。
	end: u32,
}

/// 一つのブロックが所有する属性と OS 名の連続領域です。
struct Block {
	/// 格納した順の行です。先頭以外の名前の開始位置には直前の行の終端を使います。
	rows: Vec<Record>,
	/// OsStr の内部表現を変換せずに順に連結したバイト列です。永続化しません。
	names: Vec<u8>,
}

/// 読み取り専用の索引です。UI スレッドでは再列挙もファイル照会も行いません。
pub(super) struct Catalog {
	/// フォルダーごとに一つだけ保持する絶対パスです。
	folders: Vec<PathBuf>,
	/// 表示行と照合の両方から同じ番号で参照します。
	blocks: Vec<Block>,
	/// 登録済みの件数です。識別番号は 0 からこの値の直前までです。
	pub(super) count: u32,
	/// 再解析ポイント、取得不能な項目、入れない子フォルダーの合計です。
	pub(super) skipped: usize,
	/// 利用者が索引の古さを確認できるようにするための収集開始日時です。
	pub(super) started: SystemTime,
}

/// 索引を借用して復元した一行です。表示用文字列を操作用パスに戻しません。
pub(super) struct Entry<'a> {
	/// ファイルまたはフォルダーの元の OS 名です。
	pub(super) name: &'a OsStr,
	/// 親の絶対パスです。
	pub(super) folder: &'a Path,
	/// フォルダーなら None、ファイルなら空を含む論理バイト数です。
	pub(super) bytes: Option<u64>,
	/// 更新日時を示す FILETIME 値です。
	pub(super) modified: u64,
}

/// 完了時にだけ UI へ渡す、索引と表示行番号の組です。
pub(super) struct Results {
	/// この世代の参照先です。
	pub(super) catalog: Arc<Catalog>,
	/// 表示順に並べた元の行番号です。
	pub(super) rows: Vec<u32>,
	/// 各行の組番号を 1 から記録します。
	pub(super) groups: Vec<u32>,
	/// 重複確認で読めなかった、変更された、または同一実体だった候補の件数です。
	pub(super) skipped: usize,
}

impl Catalog {
	//------------------------------------------------------------------------------
	/** `roots` をワーカーで深さ優先に走査し、`progress` に件数を通知します。失敗を `labels` で説明し、失敗・中止時は索引を破棄します。 */
	//------------------------------------------------------------------------------
	pub(super) fn build(
		roots: Vec<PathBuf>,
		progress: &Progress,
		labels: &Labels,
	) -> io::Result<Arc<Self>> {
		let mut catalog = Self {
			folders: Vec::new(),
			blocks: Vec::new(),
			count: 0,
			skipped: 0,
			started: SystemTime::now(),
		};
		// 包含する起点を一つにまとめた後、異なるフォルダーだけを一度ずつ開く。
		for root in distinct_roots(&roots, progress, labels)? {
			let first = catalog.folders.len();
			catalog.folders.push(root);
			let mut stack = vec![first];
			// 開いている列挙ハンドルを一つに抑え、子は共有パスの番号だけで予約する。
			while let Some(parent) = stack.pop() {
				progress.check()?;
				let path = &catalog.folders[parent];
				// 起点を読めない失敗と、個別の子だけを除外できる失敗を区別する。
				let children = match directory(path, labels) {
					Ok(children) => children,
					Err(error) if parent == first => return Err(folder_error(path, error, labels)),
					Err(_) => {
						catalog.skipped += 1;
						continue;
					}
				};
				// 子の属性を列挙結果から取り、ファイルを個別に開かずに索引を作る。
				for item in children {
					progress.check()?;
					// 読み出せない個別の項目だけを除外して同じ階層の走査を継続する。
					let Ok((item, meta)) =
						item.and_then(|entry| entry.metadata().map(|m| (entry, m)))
					else {
						catalog.skipped += 1;
						continue;
					};
					// ジャンクションやリンクは列挙にも重複候補にも含めない。
					if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
						|| !(meta.is_dir() || meta.is_file())
					{
						catalog.skipped += 1;
						continue;
					}
					// 予約したディレクトリは走査の直前にも再解析属性を照合する。
					if meta.is_dir() {
						stack.push(catalog.folders.len());
						catalog.folders.push(item.path());
					} else {
						catalog.push(parent, &item.file_name(), &meta, labels)?;
					}
					progress
						.done
						.store(catalog.count as usize, Ordering::Relaxed);
				}
			}
		}
		progress.check()?;
		Ok(Arc::new(catalog))
	}

	//------------------------------------------------------------------------------
	/** 親番号 `parent`、OS 名 `name` と属性 `meta` を一行として追加します。件数上限には `labels` の案内を返し、構築を中止します。 */
	//------------------------------------------------------------------------------
	fn push(
		&mut self,
		parent: usize,
		name: &OsStr,
		meta: &fs::Metadata,
		labels: &Labels,
	) -> io::Result<()> {
		// 未表示の行を重複件数に含めないように、画面の限界で明示的に停止する。
		if self.count >= MAX_ROWS {
			return Err(io::Error::other(labels.dup_file_limit));
		}
		// 大量の行を追加しても、完成したブロックのメモリは拡張しない。
		if self.count.is_multiple_of(BLOCK as u32) {
			// 名前の実長に合わせて完成した領域だけを縮める。
			if let Some(last) = self.blocks.last_mut() {
				last.names.shrink_to_fit();
			}
			self.blocks.push(Block {
				rows: Vec::with_capacity(BLOCK),
				names: Vec::with_capacity(BLOCK * 24),
			});
		}
		let parent = u32::try_from(parent)
			.ok()
			.and_then(|id| id.checked_mul(2))
			.ok_or(io::ErrorKind::InvalidData)?;
		let block = self.blocks.last_mut().ok_or(io::ErrorKind::InvalidData)?;
		block.names.extend_from_slice(name.as_encoded_bytes());
		block.rows.push(Record {
			bytes: meta.len(),
			modified: meta.last_write_time(),
			parent_and_kind: parent | u32::from(meta.is_dir()),
			end: u32::try_from(block.names.len()).map_err(|_| io::ErrorKind::InvalidData)?,
		});
		self.count += 1;
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 同じ索引から取得した有効な行番号 `id` に対応する属性と名前を借ります。表示時にディスクへアクセスしません。 */
	//------------------------------------------------------------------------------
	pub(super) fn entry(&self, id: u32) -> Entry<'_> {
		let index = id as usize;
		let block = &self.blocks[index / BLOCK];
		let offset = index % BLOCK;
		let row = &block.rows[offset];
		let begin = offset.checked_sub(1).map_or(0, |pos| block.rows[pos].end);
		let bytes = &block.names[begin as usize..row.end as usize];
		// SAFETY: push が同じ実行ファイルで一つの OsStr から得たバイト列全体を、元の境界でそのまま戻す。
		let name = unsafe { OsStr::from_encoded_bytes_unchecked(bytes) };
		Entry {
			name,
			folder: &self.folders[(row.parent_and_kind >> 1) as usize],
			bytes: (row.parent_and_kind & 1 == 0).then_some(row.bytes),
			modified: row.modified,
		}
	}

	//------------------------------------------------------------------------------
	/** `query` と一致する候補だけを集めて内容を照合します。中止・確認処理の失敗時は部分結果を返しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn search(
		self: &Arc<Self>,
		query: &Query,
		progress: &Progress,
	) -> io::Result<Results> {
		progress.done.store(0, Ordering::Relaxed);
		progress.indexed.store(true, Ordering::Relaxed);
		let mut rows = Vec::new();
		// 収集したファイル情報だけで候補を絞り込む。
		for id in 0..self.count {
			// 大量の照合中も中止と進捗を同じ単位で確認する。
			if id.is_multiple_of(1024) {
				progress.check()?;
				progress.done.store(id as usize, Ordering::Relaxed);
			}
			let entry = self.entry(id);
			// 重複確認ではフォルダーや条件の範囲外のファイルを開かない。
			if query.matches(&entry) {
				rows.push(id);
			}
		}
		progress.done.store(self.count as usize, Ordering::Relaxed);
		progress.check()?;
		let mut result = Results {
			catalog: Arc::clone(self),
			rows,
			groups: Vec::new(),
			skipped: 0,
		};
		// 絞り込みを通ったファイルの間だけでグループを確定する。
		duplicates::verify(&mut result, progress)?;
		progress.check()?;
		Ok(result)
	}
}

//------------------------------------------------------------------------------
/** `path` がリンク以外の実フォルダーか調べ、列挙を開始します。種類の相違には `labels` でエラーを返し、OS の失敗はそのまま返します。 */
//------------------------------------------------------------------------------
fn directory(path: &Path, labels: &Labels) -> io::Result<fs::ReadDir> {
	let metadata = path.symlink_metadata()?;
	// 走査待ちの間に差し替わったリンクをたどらない。
	if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
		return Err(io::Error::other(labels.dup_regular_folder));
	}
	fs::read_dir(path)
}

//------------------------------------------------------------------------------
/** `labels` で操作対象の `path` と取得した `error` を含む診断を作ります。元のエラー種別を維持します。 */
//------------------------------------------------------------------------------
fn folder_error(path: &Path, error: io::Error, labels: &Labels) -> io::Error {
	let message = labels
		.dup_folder_error
		.replace("{path}", &path.to_string_lossy());
	io::Error::new(error.kind(), format!("{message} {error}"))
}

//------------------------------------------------------------------------------
/**
 * 絶対パス `roots` を実際のパスで比較し、重複した起点と下位の起点を除きます。
 * `progress` の中止または無効な入力で処理を中断します。起点の診断に `labels` を使用します。
 */
//------------------------------------------------------------------------------
fn distinct_roots(
	roots: &[PathBuf],
	progress: &Progress,
	labels: &Labels,
) -> io::Result<Vec<PathBuf>> {
	// 空欄や相対パスから現在の作業場所を暗黙に検索しない。
	if roots.is_empty() || roots.iter().any(|p| !p.is_absolute()) {
		return Err(io::Error::other(labels.dup_absolute_roots));
	}
	let mut known: Vec<(PathBuf, PathBuf)> = Vec::new();
	// 実体の比較用パスを表示や起動には使わず、入力したドライブ・共有表記を保つ。
	for root in roots {
		progress.check()?;
		let metadata = root
			.symlink_metadata()
			.map_err(|e| folder_error(root, e, labels))?;
		// リンクの起点を正規化して探索対象に替えることを防ぐ。
		if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
			return Err(folder_error(
				root,
				io::Error::other(labels.dup_regular_folder),
				labels,
			));
		}
		let canonical = root
			.canonicalize()
			.map_err(|e| folder_error(root, e, labels))?;
		// 同一のフォルダーと以前の入力に含まれるフォルダーは二度数えない。
		if known.iter().any(|(key, _)| canonical.starts_with(key)) {
			continue;
		}
		known.retain(|(key, _)| !key.starts_with(&canonical));
		known.push((canonical, root.clone()));
	}
	Ok(known.into_iter().map(|(_, path)| path).collect())
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: transfer.rs
 * - 概要: 通常ファイルのコピーを並列実行し、進捗と中止を管理
 * - バージョン: 01.22.00
 * - 作成日: 2026/12/17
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

mod clipboard;
mod file;
mod offload;
pub(super) use offload::Offload;
mod shell_copy;
pub(super) use file::{network, stage_sync, work_name};
pub(super) use shell_copy::shell_transfer;

use crate::language::Labels;
use std::{
	collections::{HashMap, HashSet},
	ffi::OsString,
	fs, io,
	os::windows::{ffi::OsStrExt, fs::MetadataExt},
	path::{Path, PathBuf},
	sync::{
		OnceLock,
		atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering::Relaxed},
	},
	time::Instant,
};
use windows_sys::Win32::Storage::FileSystem::{
	FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SPARSE_FILE,
};

/// 準備中に中止とシェルへの引き継ぎが重なった場合、先に確定した操作だけを受理します
#[repr(u8)]
enum Route {
	/// アプリが処理を保持しています。AtomicU8 の初期値と揃えます
	App = 0,
	/// UI が停止を受け付けました。以後はシェルへ処理を渡しません
	Stopping,
	/// シェルへ処理を渡しました。以後はアプリの停止操作を受け付けません
	Shell,
}

/// 標準のコピーに切り替える条件です
pub(super) enum Fallback {
	/// 開始時点での同名項目です
	Conflict,
	/// 転送計画の保持上限です
	Limit,
	/// 特殊なファイル属性または名前です
	Special,
}

/// 貼り付けごとに生成します。確定結果はジョブの完了通知でのみ判定します
#[derive(Default)]
pub(super) struct Progress {
	/// 共有の再接続を待つワーカーの数です
	retrying: AtomicUsize,
	/// 転送失敗の対象パスと OS の理由です。終了時に UI が回収します
	failures: std::sync::Mutex<Vec<String>>,
	/// シェルに引き継いだ理由です。パスやファイル名は保持しません
	pub(super) fallback: OnceLock<Fallback>,
	/// コピー元の取得後、ファイルの列挙を開始した時刻です
	start: OnceLock<Instant>,
	/// UI のタイマー待ちを転送速度に含めないための終了時刻です
	end: OnceLock<Instant>,
	/// Route の値です。状態の変更順だけを利用し、他のデータの受け渡しには使いません
	route: AtomicU8,
	/// ユーザーの取消または他の作業スレッドの失敗による停止要求です
	stop: AtomicBool,
	/// コールバックで確認できた転送量です
	bytes: AtomicU64,
	/// 確定済みのファイル数です
	done: AtomicUsize,
	/// 調査済みの項目数
	scanned: AtomicUsize,
	/// 作成に成功したフォルダ数
	created: AtomicUsize,
	/// ファイル転送開始時刻。準備時間を平均速度から除きます
	sending: OnceLock<Instant>,
	/// 一覧に先行表示する直下の確定名。完了時は別途全件を照合します
	outputs: std::sync::Mutex<Vec<OsString>>,
	/// 列挙完了後に一度だけ確定します。空のフォルダと列挙中を区別します
	totals: OnceLock<Totals>,
}

/// コピー前の列挙で得た見積もりです。UI からファイルを照会し直す必要はありません
#[derive(Clone, Copy)]
pub(super) struct Totals {
	/// 作成するフォルダ数です
	pub(super) folders: usize,
	/// フォルダを含めない通常ファイルの総数です
	pub(super) files: usize,
	/// 列挙時のファイルサイズの合計（byte）です
	pub(super) bytes: u64,
}

/// 進捗画面と状態欄で同じ値を使うための観測結果です。完了の判断には使いません
pub(super) struct Snapshot {
	/// 再試行待ちのファイル数です
	pub(super) retrying: usize,
	/// 調査済みの項目数
	pub(super) scanned: usize,
	/// 作成済みのフォルダ数
	pub(super) created: usize,
	/// 転送前の見積もり。列挙中は未設定です
	pub(super) totals: Option<Totals>,
	/// 完成名で確定したファイル数です
	pub(super) done: usize,
	/// 作業中のファイルを含む転送量（byte）です
	pub(super) bytes: u64,
	/// ファイル転送開始からの平均速度（MiB/s）です
	pub(super) speed: f64,
	/// 停止要求後は転送ワーカーの終了を待ちます
	pub(super) stopping: bool,
}

impl Progress {
	//------------------------------------------------------------------------------
	/** 終了後に UI が失敗したパスと原因を一覧で取得します。実データや設定には保存しません */
	//------------------------------------------------------------------------------
	pub(super) fn failures(&self) -> String {
		self.failures
			.lock()
			.unwrap_or_else(|e| e.into_inner())
			.join("\r\n\r\n")
	}

	//------------------------------------------------------------------------------
	/** ワーカーで直下に作成済みの名前を上限まで蓄えます。取得できない分は完了時に反映します */
	//------------------------------------------------------------------------------
	fn publish(&self, path: &Path) {
		if let Some(name) = path.file_name()
			&& let Ok(mut outputs) = self.outputs.lock()
			&& outputs.len() < 2048
		{
			outputs.push(name.to_owned());
		}
	}
	//------------------------------------------------------------------------------
	/** UI で転送計画が確定した場合だけ未反映の名前を待たずに受け取ります */
	//------------------------------------------------------------------------------
	pub(super) fn take_outputs(&self) -> Option<Vec<OsString>> {
		self.totals.get()?;
		Some(
			self.outputs
				.try_lock()
				.map(|mut names| std::mem::take(&mut *names))
				.unwrap_or_default(),
		)
	}

	//------------------------------------------------------------------------------
	/** 分割・結合の検査開始を記録し、総量の確定前から中止を受け付けます */
	//------------------------------------------------------------------------------
	pub(super) fn start_parts(&self) {
		self.start.get_or_init(Instant::now);
	}

	//------------------------------------------------------------------------------
	/** 分割・結合の総バイト数 bytes と断片数 files を一度だけ通知します */
	//------------------------------------------------------------------------------
	pub(super) fn begin_parts(&self, bytes: u64, files: u64) {
		self.start_parts();
		let _ = self.totals.set(Totals {
			folders: 0,
			bytes,
			files: files as usize,
		});
	}

	//------------------------------------------------------------------------------
	/** 処理済みバイト数 bytes と断片数 files の増分を UI に伝えます */
	//------------------------------------------------------------------------------
	pub(super) fn advance_parts(&self, bytes: u64, files: u64) {
		self.bytes.fetch_add(bytes, Relaxed);
		self.done.fetch_add(files as usize, Relaxed);
	}

	//------------------------------------------------------------------------------
	/** UI から停止を要求し、受け付けた場合だけ真を返します。確定済みの出力は取り消しません */
	//------------------------------------------------------------------------------
	pub(super) fn cancel(&self) -> bool {
		// 実行前と結果確定後には停止を受け付けない
		if self.start.get().is_none() || self.end.get().is_some() {
			return false;
		}
		// シェルへの委譲が先に確定していれば、実行側に届かない停止要求を受理しない
		if self
			.route
			.compare_exchange(Route::App as u8, Route::Stopping as u8, Relaxed, Relaxed)
			== Err(Route::Shell as u8)
		{
			return false;
		}
		self.stop.store(true, Relaxed);
		true
	}

	//------------------------------------------------------------------------------
	/** 転送ワーカーでシェルへの委譲を確定します。UI の停止要求が先なら中止を返して引き渡しません */
	//------------------------------------------------------------------------------
	fn delegate(&self) -> io::Result<()> {
		self.route
			.compare_exchange(Route::App as u8, Route::Shell as u8, Relaxed, Relaxed)
			.map(|_| ())
			.map_err(|_| io::ErrorKind::Interrupted.into())
	}

	//------------------------------------------------------------------------------
	/** 作業スレッドの処理境界で中止を検出します */
	//------------------------------------------------------------------------------
	pub(super) fn check(&self) -> io::Result<()> {
		// 停止要求を検出したら次の項目を処理せず中止を返す
		if self.stop.load(Relaxed) {
			Err(io::ErrorKind::Interrupted.into())
		} else {
			Ok(())
		}
	}

	//------------------------------------------------------------------------------
	/** UI で進捗の近似値を待たずに取得します。未開始とシェルへの委譲時は None を返します */
	//------------------------------------------------------------------------------
	pub(super) fn snapshot(&self) -> Option<Snapshot> {
		// Windows に処理を引き継いだ場合は独自の表示を終了する
		if self.route.load(Relaxed) == Route::Shell as u8 {
			return None;
		}
		let start = *self.sending.get().or_else(|| self.start.get())?;
		let elapsed = self
			.end
			.get()
			.copied()
			.unwrap_or_else(Instant::now)
			.duration_since(start)
			.as_secs_f64()
			.max(0.001);
		// 通知用の独立したカウンタは近似値でよい。確定結果の同期は完了通知に任せる
		let bytes = self.bytes.load(Relaxed);
		Some(Snapshot {
			retrying: self.retrying.load(Relaxed),
			scanned: self.scanned.load(Relaxed),
			created: self.created.load(Relaxed),
			totals: self.totals.get().copied(),
			done: self.done.load(Relaxed),
			bytes,
			speed: bytes as f64 / 1048576.0 / elapsed,
			stopping: self.stop.load(Relaxed),
		})
	}
}

impl Snapshot {
	//------------------------------------------------------------------------------
	/** 調査中とフォルダ作成中の件数を返し、転送開始後は通常の表示に戻します */
	//------------------------------------------------------------------------------
	pub(super) fn preparation(&self, t: &Labels) -> Option<String> {
		match self.totals {
			None => Some(format!("{}   {}", t.copy_preparing, self.scanned)),
			Some(total) if self.created < total.folders => Some(format!(
				"{}   {} / {}   ({}%)",
				t.copy_folders,
				self.created,
				total.folders,
				self.percent()?
			)),
			_ => None,
		}
	}

	//------------------------------------------------------------------------------
	/** 作成中はフォルダ数、その後は転送量から百分率を返します。全件が空ファイルなら確定件数を使い、列挙中は None を返します */
	//------------------------------------------------------------------------------
	pub(super) fn percent(&self) -> Option<usize> {
		let total = self.totals?;
		if self.created < total.folders {
			return Some((self.created as u128 * 100 / total.folders as u128) as usize);
		}
		// 追加ストリームや列挙後のサイズ変更があっても確定前の出力を完了扱いしない
		if total.files != 0 && self.done == total.files {
			return Some(100);
		}
		// 空フォルダだけのコピーでは確定結果が届くまで割合を表示しない
		let (value, maximum) = match total.bytes {
			0 if total.files == 0 => return None,
			0 => (self.done as u128, total.files as u128),
			bytes => (u128::from(self.bytes), u128::from(bytes)),
		};
		// 元の値は最大 64 bit。積を 128 bit に広げ、百分率の上限を適用してから変換する
		Some((value * 100 / maximum).min(99) as usize)
	}

	//------------------------------------------------------------------------------
	/** 状態欄に表示する案内を言語 t と完了通知 result から作ります。通知前は途中経過です */
	//------------------------------------------------------------------------------
	pub(super) fn message(&self, t: &Labels, result: Option<&io::Result<()>>) -> String {
		// 停止要求と完了が競合した場合にも、確定した結果を優先する
		let state = match result {
			Some(Ok(())) => t.copy_finished,
			Some(Err(e)) if e.kind() == io::ErrorKind::Interrupted => t.copy_cancelled,
			Some(Err(_)) => t.context_error,
			None if self.stopping => t.copy_stopping,
			None => {
				if let Some(text) = self.preparation(t) {
					return text;
				}
				t.copy_progress
			}
		};
		let mut message = format!(
			"{}   {} / {}   {:.2} MiB   {:.1} MiB/s",
			state,
			self.done,
			self.totals.map_or(0, |total| total.files),
			self.bytes as f64 / 1048576.0,
			self.speed
		);
		// 中止による Interrupted 以外は失敗の詳細を残す
		if let Some(Err(e)) = result
			&& e.kind() != io::ErrorKind::Interrupted
		{
			message.push_str(&format!("   {e}"));
		}
		message
	}
}

// 64 MiB では拡張転送の利点が安定しないため、共有への送信で効果を確認したサイズから切り替える
const LARGE_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// 通常コピーと同期セットで、ジョブごとに同時転送するファイル数の上限です
const MAX_WORKERS: usize = 8;

/// 競合したファイルに対する利用者の選択です。適用範囲は今回の依頼に限ります
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Decision {
	/// サイズと更新日時の両方が一致する項目を除外します
	Resume,
	/// このファイルだけ置換します
	Replace,
	/// 残りの競合も置換します
	ReplaceAll,
	/// このファイルを除外します
	Skip,
	/// 残りの競合も除外します
	SkipAll,
	/// 書き込み前に取り消します
	Cancel,
}

/// 確認対象の宛先と残りの競合数、再開時に除外できる件数を転送ワーカーから UI に渡します
pub(super) type Ask<'a> = dyn Fn(&Path, usize, usize) -> Decision + 'a;

/// 列挙中に出力を作らず、元のツリーを確定した後に書き込みます
#[derive(Default)]
struct Plan {
	/// 列挙時に大容量と判定したファイルの番号です
	large: HashSet<usize>,

	/// 共有宛ての計画です。ドライブ種別は一度だけ取得します
	remote: bool,
	/// 併合先になる既存フォルダの番号です
	merged: HashSet<usize>,
	/// 転送前に確認するファイル番号と転送量、既存の実体です
	conflicts: Vec<(usize, u64, file::Stamp, bool)>,
	/// スキップ除外後のファイル番号と承認済みの実体です
	approved: HashMap<usize, file::Stamp>,
	/// 複製名と除外を反映した直下の出力名です
	names: HashSet<OsString>,
	/// 先行表示する項目の親です
	destination: PathBuf,
	/// 一覧で一件だけ選んだ通常ファイルの列挙時のサイズです
	single_size: u64,
	/// 選択された単一ファイルの未割り当て領域を維持する指定です
	single_sparse: bool,
	/// 配下のファイルを含むコピー予定の合計容量（byte）です
	total_bytes: u64,
	/// 親が先になる新規作成先です
	directories: Vec<(PathBuf, PathBuf)>,
	/// 元と宛先の対応です。データ本体は保持しません
	files: Vec<PlannedFile>,
}

/// 同じフォルダのファイルは親の番号と末尾名だけを保持します
enum PlannedFile {
	/// 一覧から直接選ばれたファイルです
	Direct(Box<(PathBuf, PathBuf)>),
	/// 列挙済みの親番号と単一の子要素です
	Child(usize, OsString),
}

impl PlannedFile {
	//------------------------------------------------------------------------------
	/** 転送する一件だけの絶対パスを列挙時の親から復元します */
	//------------------------------------------------------------------------------
	fn paths(&self, plan: &Plan) -> (PathBuf, PathBuf) {
		match self {
			Self::Direct(pair) => (**pair).clone(),
			Self::Child(i, name) => {
				let (src, dst) = &plan.directories[*i];
				(src.join(name), dst.join(name))
			}
		}
	}
}
impl Plan {
	//------------------------------------------------------------------------------
	/** フォルダ併合先の既存ファイルだけ実体を記録します。異種・特殊項目には書き込みません */
	//------------------------------------------------------------------------------
	fn inspect(
		&mut self,
		source: &Path,
		dest: &Path,
		source_meta: &fs::Metadata,
	) -> io::Result<bool> {
		let meta = match dest.symlink_metadata() {
			Ok(m) => m,
			Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
			Err(e) => return Err(e),
		};
		if !ordinary(&meta) || source_meta.is_dir() != meta.is_dir() {
			return Err(io::Error::new(
				io::ErrorKind::AlreadyExists,
				dest.display().to_string(),
			));
		}
		if source_meta.is_file() {
			let stamp = file::Stamp::capture(source, dest)?;
			let same = stamp.matches(source_meta);
			self.conflicts
				.push((self.files.len(), source_meta.len(), stamp, same));
		}
		Ok(true)
	}

	//------------------------------------------------------------------------------
	/** 転送ワーカーで書き込み前に全競合を確認し、除外したファイルを見積もりと出力名から外します */
	//------------------------------------------------------------------------------
	fn confirm(&mut self, progress: &Progress, ask: &Ask<'_>) -> io::Result<()> {
		let mut all = None;
		let mut skipped = HashSet::new();
		let conflicts = std::mem::take(&mut self.conflicts);
		let mut remaining = conflicts.len();
		let mut same_count = conflicts.iter().filter(|c| c.3).count();
		let mut resume = false;
		for (index, size, stamp, same) in conflicts {
			progress.check()?;
			let choice = loop {
				if resume && same {
					break Decision::Skip;
				}
				let selected = all.unwrap_or_else(|| {
					ask(&self.files[index].paths(self).1, remaining, same_count)
				});
				if selected != Decision::Resume {
					break selected;
				}
				if same_count == 0 {
					return Err(io::ErrorKind::InvalidInput.into());
				}
				resume = true;
				remaining -= same_count;
				same_count = 0;
			};
			if !resume || !same {
				remaining -= 1;
			}
			if !resume && same {
				same_count -= 1;
			}
			if matches!(choice, Decision::ReplaceAll | Decision::SkipAll) {
				all = Some(choice);
			}
			match choice {
				Decision::Cancel => return Err(io::ErrorKind::Interrupted.into()),
				Decision::Skip | Decision::SkipAll => {
					if let PlannedFile::Direct(pair) = &self.files[index] {
						self.names.remove(pair.1.file_name().unwrap_or_default());
					}
					self.total_bytes = self.total_bytes.saturating_sub(size);
					skipped.insert(index);
				}
				_ => {
					self.approved.insert(index - skipped.len(), stamp);
				}
			}
		}
		if !skipped.is_empty() {
			let mut index = 0;
			let large = std::mem::take(&mut self.large);
			let mut retained = 0;
			self.files.retain(|_| {
				index += 1;
				if skipped.contains(&(index - 1)) {
					return false;
				}
				if large.contains(&(index - 1)) {
					self.large.insert(retained);
				}
				retained += 1;
				true
			});
		}
		progress.check()
	}

	//------------------------------------------------------------------------------
	/** 子の名前と格納領域を予算から引き、収まらない場合は追加せずに偽を返します */
	//------------------------------------------------------------------------------
	fn child(&mut self, parent: usize, name: OsString, bytes: u64, budget: &mut usize) -> bool {
		let Some(left) = budget.checked_sub(name.len() + 64) else {
			return false;
		};
		*budget = left;
		self.total_bytes = self.total_bytes.saturating_add(bytes);
		if self.remote && bytes >= LARGE_FILE_BYTES {
			self.large.insert(self.files.len());
		}
		self.files.push(PlannedFile::Child(parent, name));
		true
	}
}

//------------------------------------------------------------------------------
/** 再解析ポイントと暗号化項目はシェルに委ねます */
//------------------------------------------------------------------------------
fn ordinary(meta: &fs::Metadata) -> bool {
	meta.file_attributes() & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_ENCRYPTED) == 0
		&& (meta.is_file() || meta.is_dir())
}

//------------------------------------------------------------------------------
/** 列挙で保持する経路名に上限を設けます。上限を超えた場合は出力前に引き継ぎます */
//------------------------------------------------------------------------------
fn reserve(budget: &mut usize, source: &Path, dest: &Path) -> bool {
	let bytes = source
		.as_os_str()
		.len()
		.saturating_add(dest.as_os_str().len())
		.saturating_add(128);
	// 経路情報の予算を超える計画を保持せず、委譲の判断を呼び出し側に戻す
	let Some(remaining) = budget.checked_sub(bytes) else {
		return false;
	};
	*budget = remaining;
	true
}

//------------------------------------------------------------------------------
/** 同一フォルダで多数選択した場合は属性取得をまとめます。巨大な親では残りを個別照会します */
//------------------------------------------------------------------------------
fn batch_metadata(
	sources: &[PathBuf],
	progress: &Progress,
) -> io::Result<std::collections::HashMap<PathBuf, fs::Metadata>> {
	let mut found = std::collections::HashMap::new();
	// 共通の親を決められない選択は一括列挙の対象外にする
	let Some(parent) = sources.first().and_then(|p| p.parent()) else {
		return Ok(found);
	};
	// 少数または複数の親にまたがる選択は個別の属性取得に任せる
	if sources.len() < 16 || sources.iter().any(|p| p.parent() != Some(parent)) {
		return Ok(found);
	}
	let wanted: std::collections::HashSet<_> = sources.iter().map(PathBuf::as_path).collect();
	// 親を列挙できないときも個々の選択項目を調べる余地を残す
	if let Ok(items) = fs::read_dir(parent) {
		// 大きな親フォルダでは選択数に応じた件数で一括探索を打ち切る
		for entry in items.take(sources.len().saturating_mul(4).max(256)) {
			progress.check()?;
			// 列挙が中断したら取得済みの属性だけを活用する
			let Ok(entry) = entry else { break };
			let path = entry.path();
			// 選択外の項目や照会できない属性を計画に持ち込まない
			if wanted.contains(path.as_path())
				&& let Ok(meta) = entry.metadata()
			{
				found.insert(path, meta);
				// 全対象の属性がそろったら残りの列挙を省く
				if found.len() == wanted.len() {
					break;
				}
			}
		}
	}
	Ok(found)
}

//------------------------------------------------------------------------------
/** 末尾の除去や代替データストリームとして解釈される名前は独自転送に使いません */
//------------------------------------------------------------------------------
fn supported_name(name: &std::ffi::OsStr) -> bool {
	let bytes = name.as_encoded_bytes();
	!bytes.ends_with(b".") && !bytes.ends_with(b" ") && !bytes.contains(&b':')
}

//------------------------------------------------------------------------------
/** 終端を含まないファイル名を Windows の大文字小文字を区別しない序数順で比較します */
//------------------------------------------------------------------------------
fn compare_names(left: &[u16], right: &[u16]) -> std::cmp::Ordering {
	use windows_sys::Win32::Globalization::{
		CSTR_EQUAL, CSTR_GREATER_THAN, CSTR_LESS_THAN, CompareStringOrdinal,
	};
	// SAFETY: 各スライスは一つのパス要素であり、長さは Win32 の文字数の範囲内
	match unsafe {
		CompareStringOrdinal(
			left.as_ptr(),
			left.len() as i32,
			right.as_ptr(),
			right.len() as i32,
			1,
		)
	} {
		CSTR_LESS_THAN => std::cmp::Ordering::Less,
		CSTR_GREATER_THAN => std::cmp::Ordering::Greater,
		CSTR_EQUAL => std::cmp::Ordering::Equal,
		_ => left.cmp(right),
	}
}

//------------------------------------------------------------------------------
/** 同一場所での複製用に空いている番号を探します。転送中に同名が作成された場合は確定しません */
//------------------------------------------------------------------------------
fn duplicate(path: &Path, directory: bool, progress: &Progress) -> io::Result<PathBuf> {
	let stem = if directory {
		path.file_name()
	} else {
		path.file_stem()
	}
	.ok_or(io::ErrorKind::InvalidInput)?;
	for n in 2u64.. {
		progress.check()?;
		let mut name = stem.to_owned();
		name.push(format!(" ({n})"));
		if !directory && let Some(ext) = path.extension() {
			name.push(".");
			name.push(ext);
		}
		let candidate = path.with_file_name(name);
		match candidate.symlink_metadata() {
			Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(candidate),
			Err(e) => return Err(e),
			Ok(_) => {}
		}
	}
	Err(io::ErrorKind::AlreadyExists.into())
}

//------------------------------------------------------------------------------
/** 共有の併合先を一度だけ列挙します。大きなフォルダや列挙失敗時は個別照合へ戻します */
//------------------------------------------------------------------------------
fn existing_names(folder: &Path, progress: &Progress) -> io::Result<Option<Vec<Vec<u16>>>> {
	let Ok(entries) = fs::read_dir(folder) else {
		return Ok(None);
	};
	let mut names = Vec::new();
	for entry in entries {
		progress.check()?;
		let Ok(entry) = entry else {
			return Ok(None);
		};
		if names.len() >= 4096 {
			return Ok(None);
		}
		names.push(entry.file_name().encode_wide().collect::<Vec<_>>());
	}
	names.sort_unstable_by(|a, b| compare_names(a, b));
	Ok(Some(names))
}

//------------------------------------------------------------------------------
/** 出力前に経路と競合を確認します。シェル固有の処理が必要なら未変更のまま None を返します */
//------------------------------------------------------------------------------
fn prepare(
	sources: &[PathBuf],
	destination: &Path,
	progress: &Progress,
) -> io::Result<Option<Plan>> {
	let mut plan = Plan {
		destination: destination.to_owned(),
		remote: file::network(destination),
		..Plan::default()
	};
	let mut budget = 128 * 1024 * 1024;
	let mut pending = Vec::new();

	let target = destination.symlink_metadata()?;
	// コピー元がない場合や通常フォルダ以外の宛先には独自転送を適用しない
	if sources.is_empty() || !target.is_dir() || !ordinary(&target) {
		return Ok(None);
	}
	// 宛先の列挙と選択内の重複確認で同じ比較規則を使う
	let mut names = Vec::with_capacity(sources.len());
	for path in sources {
		progress.check()?;
		let Some(name) = path.file_name().filter(|n| supported_name(n)) else {
			return Ok(None);
		};
		names.push(name.encode_wide().collect::<Vec<_>>());
	}
	names.sort_unstable_by(|a, b| compare_names(a, b));
	if names
		.windows(2)
		.any(|pair| compare_names(&pair[0], &pair[1]).is_eq())
	{
		progress.fallback.get_or_init(|| Fallback::Conflict);
		return Ok(None);
	}
	let mut resolved = None;
	let mut metadata = batch_metadata(sources, progress)?;
	// 貼り付け先の存在確認もまとめ、個々の確定時には OS で改めて置換を禁止する
	let mut checked = false;
	// 多数の貼り付けでは宛先を一度列挙して同名の項目を探す
	if sources.len() >= 16
		&& let Ok(mut items) = fs::read_dir(destination)
	{
		// 件数上限か列挙の末尾まで検査し、調べ切れない場合は個別照会を残す
		for _ in 0..sources.len().saturating_mul(4).max(256) {
			progress.check()?;
			match items.next() {
				None => {
					checked = true;
					break;
				}
				Some(Ok(item)) => {
					// 大小文字だけが違う既存項目も個別照合に切り替える
					let existing: Vec<_> = item.file_name().encode_wide().collect();
					if names
						.binary_search_by(|name| compare_names(name, &existing))
						.is_ok()
					{
						break;
					}
				}
				Some(Err(_)) => break,
			}
		}
	}
	// 選択した全項目について直下の出力先を決めてから子孫を調べる
	for path in sources {
		progress.check()?;
		// ドライブ直下など出力名を決められない項目を独自処理しない
		let Some(name) = path.file_name() else {
			return Ok(None);
		};
		progress.scanned.fetch_add(1, Relaxed);
		let mut output = destination.join(name);
		// 保持容量や既存項目に問題があれば出力前に選択全体を引き継ぐ
		if !reserve(&mut budget, path, &output) {
			progress.fallback.get_or_init(|| Fallback::Limit);
			return Ok(None);
		}
		let meta = match metadata.remove(path) {
			Some(meta) => meta,
			None => path.symlink_metadata()?,
		};
		// 特別な属性を持つ項目は通常ファイルと同じ方法で転送しない
		if !ordinary(&meta) {
			return Ok(None);
		}
		let duplicate_here = path.parent() == Some(destination);
		if duplicate_here {
			output = duplicate(path, meta.is_dir(), progress)?;
		}
		let merge = !duplicate_here && !checked && plan.inspect(path, &output, &meta)?;
		plan.names
			.insert(output.file_name().unwrap_or_default().to_owned());
		// フォルダは子孫を調べる前に自分自身へのコピーを検査する
		if meta.is_dir() {
			// 宛先の実体の照会は最初のフォルダを調べるときだけ行う
			if resolved.is_none() {
				resolved = Some(destination.canonicalize()?)
			}
			let root = path.canonicalize()?;
			// 宛先がコピー元の配下なら出力を再帰的に取り込む前に止める
			if resolved
				.as_ref()
				.is_some_and(|dest| dest.starts_with(&root))
			{
				return Err(io::ErrorKind::InvalidInput.into());
			}
			if merge && output.canonicalize()?.starts_with(&root) {
				return Err(io::ErrorKind::InvalidInput.into());
			}
			pending.push((path.clone(), output, merge));
		} else {
			// 表示用の見積もりは合計が u64 の上限を超えても小さな値へ戻さない
			plan.total_bytes = plan.total_bytes.saturating_add(meta.len());
			if plan.remote && meta.len() >= LARGE_FILE_BYTES {
				plan.large.insert(plan.files.len());
			}
			// 単一選択の場合だけ大容量転送の対象にする
			if sources.len() == 1 {
				plan.single_size = meta.len();
				plan.single_sparse = meta.file_attributes() & FILE_ATTRIBUTE_SPARSE_FILE != 0;
			}
			plan.files
				.push(PlannedFile::Direct(Box::new((path.clone(), output))));
		}
	}
	// 保留中のフォルダがなくなるまで下位の出力先を計画に追加する
	while let Some((directory, output, merge)) = pending.pop() {
		if merge {
			plan.merged.insert(plan.directories.len());
		}
		progress.check()?;
		// 中断前に作成済みの空フォルダでは、ファイルごとの共有照会を行わない
		let existing = if merge && plan.remote {
			existing_names(&output, progress)?
		} else {
			None
		};
		// 直下の全項目を調べながら停止要求を一件ごとに確認する
		for entry in fs::read_dir(&directory)? {
			progress.check()?;
			let entry = entry?;
			let data = entry.metadata()?;
			progress.scanned.fetch_add(1, Relaxed);
			// 配下の項目でも特殊な属性や名前を検出したら通常転送を見送る
			let name = entry.file_name();
			if !ordinary(&data) || !supported_name(&name) {
				return Ok(None);
			}
			let inspect = merge
				&& existing.as_ref().is_none_or(|names| {
					if names.is_empty() {
						return false;
					}
					let key: Vec<_> = name.encode_wide().collect();
					names.binary_search_by(|n| compare_names(n, &key)).is_ok()
				});
			// フォルダのパスだけを親子の順に残し、子ファイルはこの親の番号を参照する
			if data.is_dir() {
				let pair = (entry.path(), output.join(name));
				if !reserve(&mut budget, &pair.0, &pair.1) {
					progress.fallback.get_or_init(|| Fallback::Limit);
					return Ok(None);
				}
				let exists = inspect && plan.inspect(&pair.0, &pair.1, &data)?;
				pending.push((pair.0, pair.1, exists));
			} else {
				if inspect {
					plan.inspect(&entry.path(), &output.join(&name), &data)?;
				}
				if !plan.child(plan.directories.len(), name, data.len(), &mut budget) {
					progress.fallback.get_or_init(|| Fallback::Limit);
					return Ok(None);
				}
			}
		}
		plan.directories.push((directory, output));
	}
	Ok(Some(plan))
}

//------------------------------------------------------------------------------
/** 一覧順に次のファイルを取得します。共有への新規確定の通信断は復旧後に照合し、不一致を記録して次へ進み、上書き確定の通信断では停止します */
//------------------------------------------------------------------------------
fn consume(plan: &Plan, next: &AtomicUsize, progress: &Progress) -> io::Result<()> {
	// 次の番号を一件ずつ確保し、担当するファイルがなくなるまで転送する
	loop {
		let index = next.fetch_add(1, Relaxed);
		let Some(item) = plan.files.get(index) else {
			break;
		};
		let (source, dest) = item.paths(plan);
		progress.check()?;
		// 待機中に他のワーカーが失敗した場合も、新しい転送を始めない
		// 転送ごとの担当数にかかわらず共有への大容量送信を本体内で一件に制限する
		static LARGE_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
		let _gate = if plan.large.contains(&index) {
			Some(loop {
				match LARGE_GATE.try_lock() {
					Ok(guard) => break guard,
					Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
					Err(std::sync::TryLockError::WouldBlock) => {
						progress.check()?;
						std::thread::sleep(std::time::Duration::from_millis(50));
					}
				}
			})
		} else {
			None
		};
		progress.check()?;
		let large =
			(plan.single_size >= LARGE_FILE_BYTES && plan.remote && !file::network(&source))
				.then_some(plan.single_sparse);
		let result = if let Some(expected) = plan.approved.get(&index) {
			expected.replace(
				&source,
				&dest,
				large,
				&progress.stop,
				&progress.bytes,
				&progress.retrying,
			)
		} else if let Some(sparse) = large {
			file::copy_large(
				&source,
				&dest,
				sparse,
				&progress.stop,
				&progress.bytes,
				&progress.retrying,
			)
		} else {
			file::copy(
				&source,
				&dest,
				&progress.stop,
				&progress.bytes,
				&progress.retrying,
			)
		};
		if let Err(error) = result {
			if error.kind() == io::ErrorKind::Interrupted {
				return Err(error);
			}
			// 共有の再照会中は他のワーカーの失敗記録を妨げない。上書きには適用しない
			let recovery =
				(plan.remote && !plan.approved.contains_key(&index) && file::uncertain(&error))
					.then(|| file::reconnect(&dest, progress));
			if matches!(recovery, Some(Ok(()))) && file::confirmed(&error, &source, &dest) {
				progress.check()?;
				if matches!(item, PlannedFile::Direct(_)) {
					progress.publish(&dest);
				}
				progress.done.fetch_add(1, Relaxed);
				continue;
			}
			let mut failures = progress.failures.lock().unwrap_or_else(|e| e.into_inner());
			failures.push(format!(
				"{} → {}\r\n{error}",
				source.display(),
				dest.display()
			));
			if let Some(probe) = recovery {
				if let Err(probe) = probe {
					progress.stop.store(true, Relaxed);
					return Err(probe);
				}
				if failures.len() < 100 {
					continue;
				}
			}
			// 個別のアクセス拒否・共有違反・入力消失は記録して続行する。合計100件で打ち切る
			use windows_sys::Win32::Foundation::{
				ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_LOCK_VIOLATION,
				ERROR_SHARING_VIOLATION,
			};
			if failures.len() < 100
				&& matches!(
					error.raw_os_error().map(|v| v as u32),
					Some(
						ERROR_FILE_NOT_FOUND
							| ERROR_ACCESS_DENIED
							| ERROR_SHARING_VIOLATION
							| ERROR_LOCK_VIOLATION
					)
				) {
				continue;
			}
			progress.stop.store(true, Relaxed);
			return Err(io::Error::new(
				error.kind(),
				format!("{} ({error})", dest.display()),
			));
		}
		if matches!(item, PlannedFile::Direct(_)) {
			progress.publish(&dest);
		}
		progress.done.fetch_add(1, Relaxed);
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 転送ワーカーで新規フォルダを順次作り、最大8件の転送を並行処理します。戻る時点で全ワーカーが終了しています */
//------------------------------------------------------------------------------
fn run(plan: Plan, progress: &Progress) -> io::Result<()> {
	// 計画した親から順に空フォルダを含めて作成し、各作成前に停止を調べる
	for (index, (_, path)) in plan.directories.iter().enumerate() {
		progress.check()?;
		if plan.merged.contains(&index) {
			let meta = path.symlink_metadata()?;
			if !meta.is_dir() || !ordinary(&meta) {
				return Err(io::ErrorKind::InvalidInput.into());
			}
		} else {
			fs::create_dir(path)?;
		}
		progress.created.fetch_add(1, Relaxed);
		if path.parent() == Some(plan.destination.as_path()) {
			progress.publish(path);
		}
	}
	progress.sending.get_or_init(Instant::now);
	let next = AtomicUsize::new(0);
	parallel(plan.files.len(), || consume(&plan, &next, progress))?;
	let failures = progress.failures.lock().unwrap_or_else(|e| e.into_inner());
	if let Some(first) = failures.first() {
		return Err(io::Error::other(first.clone()));
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * ワーカー上で count 件を分担する consume を最大8並列で実行し、全終了後に結果を返します。
 * タスクの割り当てと停止は呼出側で共有し、失敗時は取消よりも転送エラーを優先します
 */
//------------------------------------------------------------------------------
pub(super) fn parallel(
	count: usize,
	consume: impl Fn() -> io::Result<()> + Sync,
) -> io::Result<()> {
	// フォルダだけの計画ではファイル転送用のワーカーを起動しない
	if count == 0 {
		return Ok(());
	}
	// 一件なら呼び出し元のワーカーだけで転送を終える
	if count == 1 {
		return consume();
	}
	std::thread::scope(|scope| {
		let mut workers = Vec::new();
		// 通常コピーと同期セットで共通の上限までワーカーを起動する
		for _ in 0..count.min(MAX_WORKERS) {
			let builder = std::thread::Builder::new().name("hayate-copy".into());
			match builder.spawn_scoped(scope, &consume) {
				Ok(worker) => workers.push(worker),
				Err(error) if workers.is_empty() => return Err(error),
				Err(_) => break,
			}
		}
		let mut failure = None;
		// 失敗があっても起動済みの全ワーカーから結果を回収する
		for worker in workers {
			// 連動した停止要求で最初の転送障害が隠れないようにする
			if let Err(error) = worker
				.join()
				.unwrap_or_else(|_| Err(io::ErrorKind::Other.into()))
				&& (failure.is_none() || error.kind() != io::ErrorKind::Interrupted)
			{
				failure = Some(error);
			}
		}
		failure.map_or(Ok(()), Err)
	})
}

/// コピー先の一覧で末尾に表示する項目の識別方法です
pub(super) enum Copies {
	/// 通常コピーで作成できた直下のファイルとフォルダの名前です
	Names(HashSet<OsString>),
	/// 書庫作成では入力の選択を保ったまま出力までスクロールします
	Archive(HashSet<OsString>),
	/// 同じ場所への複製など、シェルの実行後に新しい項目名を確認します
	Shell,
	/// 移動や上書きを Windows に任せた場合に照合する元の名前です
	ShellNames(HashSet<OsString>),
}

//------------------------------------------------------------------------------
/** 専用 STA で通番 sequence の元パスと移動指定を取得します。特殊形式は None、差し替えはエラーです */
//------------------------------------------------------------------------------
pub(super) fn paste_sources(sequence: u32) -> io::Result<Option<(Vec<PathBuf>, bool)>> {
	clipboard::sources(sequence)
}

//------------------------------------------------------------------------------
/**
 * 固定した絶対パス sources から destination への通常コピーを専用ワーカーで実行します。
 * progress は依頼ごとの進捗と停止要求を共有し、競合時は ask で確認して ready を一度だけ呼びます。
 * 委譲可能な場合は書き込み前に Shell または ShellNames を返し、呼び出し元が同じ対象を引き継ぎます。
 * 失敗や中止時には確定済みの出力を残し、別経路で再実行しません
 */
//------------------------------------------------------------------------------
pub(super) fn copy_fixed(
	sources: &[PathBuf],
	destination: &Path,
	progress: &Progress,
	ready: impl FnOnce(),
	ask: &Ask<'_>,
) -> io::Result<Copies> {
	progress.start.get_or_init(Instant::now);
	let result = copy_sources(sources, destination, progress, ready, ask);
	progress.end.get_or_init(Instant::now);
	Ok(match result? {
		Some(names) => Copies::Names(names),
		None => shell_targets(sources, destination),
	})
}

//------------------------------------------------------------------------------
/** シェルに渡す sources の直下名を照合用に返し、同一場所の複製では元の名前を除きます */
//------------------------------------------------------------------------------
pub(super) fn shell_targets(sources: &[PathBuf], destination: &Path) -> Copies {
	let names: HashSet<_> = sources
		.iter()
		.filter(|path| path.parent() != Some(destination))
		.filter_map(|path| path.file_name().map(OsString::from))
		.collect();
	if names.is_empty() {
		Copies::Shell
	} else {
		Copies::ShellNames(names)
	}
}

//------------------------------------------------------------------------------
/**
 * 固定したコピー元 sources を destination へ転送します。着手前に progress へ見積もりを公開し、
 * 競合時は ask で確認して ready を一度だけ呼びます。シェルへの委譲は書き込みと通知の前に限り、失敗時は再実行しません
 */
//------------------------------------------------------------------------------
fn copy_sources(
	sources: &[PathBuf],
	destination: &Path,
	progress: &Progress,
	ready: impl FnOnce(),
	ask: &Ask<'_>,
) -> io::Result<Option<HashSet<OsString>>> {
	// 委譲の直前までに受けた停止要求は独自処理の中止として報告する
	let Some(mut plan) = prepare(sources, destination, progress)? else {
		progress.delegate()?;
		progress.fallback.get_or_init(|| Fallback::Special);
		return Ok(None);
	};
	plan.confirm(progress, ask)?;
	let names = std::mem::take(&mut plan.names);
	progress.totals.get_or_init(|| Totals {
		folders: plan.directories.len(),
		files: plan.files.len(),
		bytes: plan.total_bytes,
	});
	ready();
	run(plan, progress)?;
	Ok(Some(names))
}

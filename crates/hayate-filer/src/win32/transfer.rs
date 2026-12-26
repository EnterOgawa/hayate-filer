//------------------------------------------------------------------------------
/*!
 * - ファイル: transfer.rs
 * - 概要: 通常ファイルのコピーを並列実行し、進捗と中止を管理
 * - バージョン: 01.14.00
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
mod shell_copy;
pub(super) use file::{network, stage_sync, work_name};
pub(super) use shell_copy::shell_transfer;

use crate::language::Labels;
use std::{
	collections::HashSet,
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
	/** STA でシェルへの委譲を確定します。UI の停止要求が先なら中止を返して引き渡しません */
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

/// 列挙中に出力を作らず、元のツリーを確定した後に書き込みます
#[derive(Default)]
struct Plan {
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
	/** 子の名前と格納領域を予算から引き、収まらない場合は追加せずに偽を返します */
	//------------------------------------------------------------------------------
	fn child(&mut self, parent: usize, name: OsString, bytes: u64, budget: &mut usize) -> bool {
		let Some(left) = budget.checked_sub(name.len() + 64) else {
			return false;
		};
		*budget = left;
		self.total_bytes = self.total_bytes.saturating_add(bytes);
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
/** 出力前に経路と競合を確認します。シェル固有の処理が必要なら未変更のまま None を返します */
//------------------------------------------------------------------------------
fn prepare(
	sources: &[PathBuf],
	destination: &Path,
	progress: &Progress,
) -> io::Result<Option<Plan>> {
	let mut plan = Plan {
		destination: destination.to_owned(),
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
					// 大小文字だけが違う既存項目との競合もシェルの確認に委ねる
					let existing: Vec<_> = item.file_name().encode_wide().collect();
					if names
						.binary_search_by(|name| compare_names(name, &existing))
						.is_ok()
					{
						progress.fallback.get_or_init(|| Fallback::Conflict);
						return Ok(None);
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
		let output = destination.join(name);
		// 保持容量や既存項目に問題があれば出力前に選択全体を引き継ぐ
		if !reserve(&mut budget, path, &output) {
			progress.fallback.get_or_init(|| Fallback::Limit);
			return Ok(None);
		}
		if !checked && output.try_exists()? {
			progress.fallback.get_or_init(|| Fallback::Conflict);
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
			pending.push((path.clone(), output));
		} else {
			// 表示用の見積もりは合計が u64 の上限を超えても小さな値へ戻さない
			plan.total_bytes = plan.total_bytes.saturating_add(meta.len());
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
	while let Some((directory, output)) = pending.pop() {
		progress.check()?;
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
			// フォルダのパスだけを親子の順に残し、子ファイルはこの親の番号を参照する
			if data.is_dir() {
				let pair = (entry.path(), output.join(name));
				if !reserve(&mut budget, &pair.0, &pair.1) {
					progress.fallback.get_or_init(|| Fallback::Limit);
					return Ok(None);
				}
				pending.push(pair);
			} else if !plan.child(plan.directories.len(), name, data.len(), &mut budget) {
				progress.fallback.get_or_init(|| Fallback::Limit);
				return Ok(None);
			}
		}
		plan.directories.push((directory, output));
	}
	Ok(Some(plan))
}

//------------------------------------------------------------------------------
/** 一覧順に次のファイルを取得します。失敗時は未開始分を止め、確定した出力を保持します */
//------------------------------------------------------------------------------
fn consume(plan: &Plan, next: &AtomicUsize, progress: &Progress) -> io::Result<()> {
	// 次の番号を一件ずつ確保し、担当するファイルがなくなるまで転送する
	while let Some(item) = plan.files.get(next.fetch_add(1, Relaxed)) {
		let (source, dest) = item.paths(plan);
		progress.check()?;
		// 一件の失敗で他のワーカーにも停止を伝え、原因と対象名を返す
		if let Err(error) = file::copy(&source, &dest, &progress.stop, &progress.bytes) {
			progress.stop.store(true, Relaxed);
			return Err(io::Error::new(
				error.kind(),
				format!(
					"{} ({error})",
					dest.file_name().unwrap_or_default().to_string_lossy()
				),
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
/** STA 上で新規フォルダを順次作り、最大8件の転送を並行処理します。戻る時点で全ワーカーが終了しています */
//------------------------------------------------------------------------------
fn run(plan: Plan, progress: &Progress) -> io::Result<()> {
	// 計画した親から順に空フォルダを含めて作成し、各作成前に停止を調べる
	for (_, path) in &plan.directories {
		progress.check()?;
		fs::create_dir(path)?;
		progress.created.fetch_add(1, Relaxed);
		if path.parent() == Some(plan.destination.as_path()) {
			progress.publish(path);
		}
	}
	progress.sending.get_or_init(Instant::now);
	let next = AtomicUsize::new(0);
	// ローカルから共有へ送る単一の大容量ファイルに限って拡張転送を使う
	if plan.single_size >= LARGE_FILE_BYTES
		&& let [PlannedFile::Direct(pair)] = plan.files.as_slice()
		&& file::network(&pair.1)
		&& !file::network(&pair.0)
	{
		file::copy_large(
			&pair.0,
			&pair.1,
			plan.single_sparse,
			&progress.stop,
			&progress.bytes,
		)?;
		progress.done.store(1, Relaxed);
		return Ok(());
	}
	parallel(plan.files.len(), || consume(&plan, &next, progress))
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
/**
 * 専用 STA で通番 sequence の貼付元を固定し、destination への通常コピーを実行します。
 * progress は依頼ごとに新しく作り、列挙完了時に ready で UI へ通知します。
 * 通常コピー完了時は直下の出力名、シェルへ渡す明示的なコピーは `Copies::Shell`、
 * 移動指定では履歴用の before_move に元パスを貸し、表示用の名前を返します。
 * その他のシェル操作は None を返します。失敗・中止時は確定済みの出力を維持します
 */
//------------------------------------------------------------------------------
pub(super) fn paste(
	sequence: u32,
	destination: &Path,
	progress: &Progress,
	ready: impl FnOnce(),
	before_move: impl FnOnce(&[PathBuf]),
) -> io::Result<Option<Copies>> {
	// 対応形式がなければ独自の進捗表示を開始しない
	let Some((sources, moving)) = clipboard::sources(sequence)? else {
		return Ok(None);
	};
	// シェルへ渡す前に照合情報だけを取得し、コピー時には追加の照会を行わない
	if moving {
		before_move(&sources);
		return Ok(Some(shell_targets(&sources, destination)));
	}
	copy_fixed(&sources, destination, progress, ready).map(Some)
}

//------------------------------------------------------------------------------
/**
 * 固定した絶対パス sources から destination への通常コピーを専用ワーカーで実行します。
 * progress は依頼ごとの進捗と停止要求を共有し、独自転送の着手時に ready を一度だけ呼びます。
 * 委譲可能な場合は書き込み前に Shell または ShellNames を返し、呼び出し元が同じ対象を引き継ぎます。
 * 失敗や中止時には確定済みの出力を残し、別経路で再実行しません
 */
//------------------------------------------------------------------------------
pub(super) fn copy_fixed(
	sources: &[PathBuf],
	destination: &Path,
	progress: &Progress,
	ready: impl FnOnce(),
) -> io::Result<Copies> {
	progress.start.get_or_init(Instant::now);
	let result = copy_sources(sources, destination, progress, ready);
	progress.end.get_or_init(Instant::now);
	// シェルが複製名を付ける場合は、元の項目を末尾へ移さない
	if !result? {
		return Ok(shell_targets(sources, destination));
	}
	// 通常コピーは直下の名前を変更しない。子孫や並行して追加された別のファイルは含めない
	let names = sources
		.iter()
		.filter_map(|source| source.file_name().map(OsString::from))
		.collect();
	Ok(Copies::Names(names))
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
 * ready を一度だけ呼びます。シェルへの委譲は書き込みと通知の前に限り、失敗時は再実行しません
 */
//------------------------------------------------------------------------------
fn copy_sources(
	sources: &[PathBuf],
	destination: &Path,
	progress: &Progress,
	ready: impl FnOnce(),
) -> io::Result<bool> {
	// 委譲の直前までに受けた停止要求は独自処理の中止として報告する
	let Some(plan) = prepare(sources, destination, progress)? else {
		progress.delegate()?;
		progress.fallback.get_or_init(|| Fallback::Special);
		return Ok(false);
	};
	progress.check()?;
	progress.totals.get_or_init(|| Totals {
		folders: plan.directories.len(),
		files: plan.files.len(),
		bytes: plan.total_bytes,
	});
	ready();
	run(plan, progress)?;
	Ok(true)
}

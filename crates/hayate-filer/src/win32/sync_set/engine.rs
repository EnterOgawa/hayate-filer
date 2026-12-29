//------------------------------------------------------------------------------
/*!
 * - ファイル: engine.rs
 * - 概要: 同期セットの差分を確定し、承認された一方向の反映をワーカーで行います
 * - バージョン: 01.09.00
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

mod files;

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io;
use std::ops::Range;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::catalog::Pair;
use crate::win32::{hash::Sha256, rename::valid_name, transfer};
use files::{Id, Stamp, open};

/// 同期の走査・比較で現在処理している段階です
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
	/// 同期元の列挙と属性の取得です
	Source,
	/// 同期先の列挙と属性の取得です
	Target,
	/// 両側の項目のサイズと更新日時の照合です
	Compare,
	/// ペア間の重複検査です
	Overlap,
}

/// 表示する直近の一件と、今回の全ペアの累計です
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ScanStatus {
	/// 1 から始まる現在の組番号です
	pub(super) pair: usize,
	/// 登録された組数です
	pub(super) total: usize,
	/// 最後に進捗を報告した側または比較段階です
	pub(super) phase: Phase,
	/// 読み取っている絶対パスまたは比較中の相対パスです
	pub(super) path: PathBuf,
	/// 読み取りを終えたファイル数です
	pub(super) files: u64,
	/// 列挙を終えた起点以外のフォルダ数です
	pub(super) folders: u64,
	/// 確認済みのファイルサイズの合計（バイト）です
	pub(super) bytes: u64,
}

/// 一回の確認専用です。パスをキューに積まず、描画時だけ最新状態を複製します
#[derive(Default)]
pub(super) struct ScanProgress {
	/// ファイル I/O の間は保持しません
	current: Mutex<Option<ScanStatus>>,
	/// 再照合が完了し、転送処理に移ると真になります
	finished: AtomicBool,
}

impl ScanProgress {
	//------------------------------------------------------------------------------
	/** UI スレッドで最新の表示内容を借用せず取得します。未開始・転送開始後・競合時は None です */
	//------------------------------------------------------------------------------
	pub(super) fn snapshot(&self) -> Option<ScanStatus> {
		self.current.try_lock().ok()?.clone()
	}

	//------------------------------------------------------------------------------
	/** 転送開始と一時的な進捗取得の失敗を UI スレッドから待たずに区別します */
	//------------------------------------------------------------------------------
	pub(super) fn finished(&self) -> bool {
		self.finished.load(Ordering::Acquire)
	}

	//------------------------------------------------------------------------------
	/** ワーカーで pair 番目の開始を登録します。total は全組数、累計は前の組から引き継ぎます */
	//------------------------------------------------------------------------------
	fn begin(&self, pair: usize, total: usize) {
		let mut slot = self.current.lock().unwrap_or_else(|e| e.into_inner());
		let current = slot.get_or_insert_with(|| ScanStatus {
			pair,
			total,
			phase: Phase::Source,
			path: PathBuf::new(),
			files: 0,
			folders: 0,
			bytes: 0,
		});
		current.pair = pair;
		current.phase = Phase::Source;
		current.path.clear();
	}

	//------------------------------------------------------------------------------
	/** ワーカーで phase と path を同時に差し替え、表示用のパス領域は再利用します */
	//------------------------------------------------------------------------------
	fn location(&self, phase: Phase, path: &Path) {
		let mut slot = self.current.lock().unwrap_or_else(|e| e.into_inner());
		// 進捗を使わない呼び出しではパスを保持しない
		if let Some(current) = slot.as_mut() {
			current.phase = phase;
			current.path.clear();
			current.path.push(path);
		}
	}

	//------------------------------------------------------------------------------
	/** 両側のワーカーから完了件数と確認済みサイズ bytes を加え、進捗を集約します */
	//------------------------------------------------------------------------------
	fn add(&self, files: u64, folders: u64, bytes: u64) {
		let mut slot = self.current.lock().unwrap_or_else(|e| e.into_inner());
		// 未開始の計測には加算しない
		if let Some(current) = slot.as_mut() {
			current.files += files;
			current.folders += folders;
			current.bytes = current.bytes.saturating_add(bytes);
		}
	}
}

/// 二つの走査が共有する一組分の検査状態です
struct Inspection<'a> {
	/// 組の両側で重複してはいけないディレクトリの ID です
	seen: Mutex<HashSet<Id>>,
	/// 利用者の中止要求です
	cancel: &'a AtomicBool,
	/// 片側の失敗で他方の属性確認も打ち切ります
	stop: AtomicBool,
	/// 最新の表示先です
	progress: &'a ScanProgress,
}

/// 同期先だけに適用する操作です
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
	/// 存在しないファイルまたはフォルダを作成します
	Add,
	/// サイズまたは更新日時の違う通常ファイルを置換します
	Update,
	/// 同期元に存在しないファイルまたは空になったフォルダを削除します
	Delete,
}

/// 方向確認画面に表示する一項目です
#[derive(PartialEq, Eq)]
pub(super) struct Entry {
	/// 同期先への変更種別です
	pub(super) kind: Kind,
	/// 起点からの相対パスです
	pub(super) path: PathBuf,
	/// フォルダなら真です
	pub(super) is_dir: bool,
}

/// 列挙できた全項目の識別情報です。画面での確認中にハンドルを保持しません
#[derive(PartialEq, Eq)]
struct Tree {
	/// 操作開始時に確定した絶対パスです
	root: PathBuf,
	/// 空の相対パスを起点とし、親が子より前になる順序で保持します
	items: BTreeMap<PathBuf, Stamp>,
}

/// 確認後に再照合するため、変更しない項目も含めて両側の状態を所有します
#[derive(PartialEq, Eq)]
pub(super) struct Plan {
	/// 表示と実行に使う全差分です。削除は末尾で子から親へ並べます
	pub(super) entries: Vec<Entry>,
	/// 読取専用の同期元です
	source: Tree,
	/// 変更を行う同期先です
	target: Tree,
}

impl Plan {
	//------------------------------------------------------------------------------
	/** entry に対応する側の比較済みサイズと更新日時を返します。未存在とフォルダは None です */
	//------------------------------------------------------------------------------
	pub(super) fn file_info(&self, entry: &Entry, source: bool) -> Option<(u64, u64)> {
		let tree = if source { &self.source } else { &self.target };
		let stamp = tree.items.get(&entry.path)?;
		Some((stamp.size?, stamp.modified))
	}

	//------------------------------------------------------------------------------
	/** 差分 index（0 始まり）が同期先の新しい通常ファイルなら比較済みの FILETIME を同期元、同期先の順で返し、対象外や範囲外では None を返します */
	//------------------------------------------------------------------------------
	pub(super) fn newer_times(&self, index: usize) -> Option<(u64, u64)> {
		let entry = self.entries.get(index)?;
		// 追加や削除、フォルダを上書き確認の対象に含めない
		if entry.kind != Kind::Update || entry.is_dir {
			return None;
		}
		let source = self.source.items.get(&entry.path)?.modified;
		let target = self.target.items.get(&entry.path)?.modified;
		(target > source).then_some((source, target))
	}
}

//------------------------------------------------------------------------------
/** 中止後の次の I/O や確定を防ぎます。フラグ単独で完結するため Relaxed で読み取ります */
//------------------------------------------------------------------------------
fn check(cancel: &AtomicBool) -> io::Result<()> {
	// 完了済みの変更を巻き戻さず、後続項目だけを止める
	if cancel.load(Ordering::Relaxed) {
		return Err(io::ErrorKind::Interrupted.into());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** エラー種別と OS の診断を保ち、失敗した場所を画面へ返します */
//------------------------------------------------------------------------------
fn at(path: &Path, error: io::Error) -> io::Error {
	io::Error::new(error.kind(), format!("{}  {error}", path.display()))
}

//------------------------------------------------------------------------------
/** 同名の別対象や確認後の変化を上書き不可の競合として返します */
//------------------------------------------------------------------------------
fn conflict(path: &Path) -> io::Error {
	at(path, io::ErrorKind::AlreadyExists.into())
}

//------------------------------------------------------------------------------
/**
 * 通常の絶対パスの祖先を上から順に開き、起点の情報と改名防止用のハンドルを返します。
 * ルート、親参照、特殊名、途中の再解析ポイントを拒否し、失敗時はすべて閉じます
 */
//------------------------------------------------------------------------------
fn pin_root(path: &Path) -> io::Result<(Stamp, Vec<File>)> {
	// デバイス名前空間やドライブ・共有全体を変更範囲に含めない
	if !path.is_absolute()
		|| path.file_name().is_none()
		|| !matches!(path.components().next(), Some(Component::Prefix(p))
			if matches!(p.kind(), Prefix::Disk(_) | Prefix::UNC(..) |
				Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(..)))
		|| path
			.components()
			.skip(2)
			.any(|c| !matches!(c, Component::Normal(n) if valid_name(n)))
	{
		return Err(at(path, io::ErrorKind::InvalidInput.into()));
	}
	let mut pins = Vec::new();
	let mut root = None;
	// 末尾だけリンクをたどらない OS の動作に合わせ、先に各親のハンドルを固定する
	for ancestor in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
		let (file, stamp) = open(ancestor, true, false)?;
		pins.push(file);
		root = Some(stamp);
	}
	Ok((root.ok_or(io::ErrorKind::InvalidInput)?, pins))
}

//------------------------------------------------------------------------------
/** ワーカーで path と祖先を固定し、実体のボリューム番号を返します。固定できない場合はエラーを返します */
//------------------------------------------------------------------------------
pub(super) fn root_serial(path: &Path) -> io::Result<u32> {
	Ok(pin_root(path)?.0.id[0])
}

// 共有上でも列挙したパスを無制限に溜めず、一定件数で読み取りに移る
const SHARE_BATCH: usize = 256;

//------------------------------------------------------------------------------
/**
 * 親を固定したまま path の属性を取得し、state に確認済みのサイズを加えます。
 * 取得失敗時はその項目を集計せず、エラーを返します
 */
//------------------------------------------------------------------------------
fn file_stamp(path: &Path, state: &Inspection<'_>) -> io::Result<Stamp> {
	let stamp = files::attributes(path)?;
	state.progress.add(1, 0, stamp.size.unwrap_or_default());
	Ok(stamp)
}

//------------------------------------------------------------------------------
/**
 * phase 側で列挙済みの pending を最大8並列で読み、相対パス順の items に合流します。
 * 呼び出し元は全ワーカーが戻るまで祖先を固定します。失敗時は state で両側の中止を伝え、
 * 呼び出し元が部分結果を破棄します。パスを取り出す間と結果を登録する間だけロックします
 */
//------------------------------------------------------------------------------
fn read_batch(
	pending: &mut Vec<(PathBuf, PathBuf)>,
	items: &mut BTreeMap<PathBuf, Stamp>,
	phase: Phase,
	state: &Inspection<'_>,
) -> io::Result<()> {
	let count = pending.len();
	let queue = Mutex::new(pending.drain(..));
	let results = Mutex::new(items);
	let consume = || -> io::Result<()> {
		// 親を閉じる前にこの組のすべてのパスを処理する
		loop {
			check(state.cancel)?;
			check(&state.stop)?;
			let job = queue.lock().unwrap_or_else(|e| e.into_inner()).next();
			// 最後の項目を別のワーカーが引き受けたら終了する
			let Some((relative, path)) = job else {
				return Ok(());
			};
			state.progress.location(phase, &path);
			let stamp = file_stamp(&path, state)?;
			// 列挙中の改名などによる重複を上書きせず、計画全体を無効にする
			if results
				.lock()
				.unwrap_or_else(|e| e.into_inner())
				.insert(relative, stamp)
				.is_some()
			{
				return Err(conflict(&path));
			}
		}
	};
	transfer::parallel(count, || {
		consume().inspect_err(|_| state.stop.store(true, Ordering::Relaxed))
	})
}

//------------------------------------------------------------------------------
/**
 * phase 側の root を base から深さ優先で読み、state で中止と重複を共有し、フォルダの ID と各ファイルの属性を記録します。
 * remote なら親を固定したまま通常ファイルの属性を並行して取得します。既出の ID は同一・入れ子・循環とみなし、列挙途中の失敗や中止でも部分結果を返しません
 */
//------------------------------------------------------------------------------
fn inspect(
	root: &Path,
	base: Stamp,
	phase: Phase,
	state: &Inspection<'_>,
	remote: bool,
) -> io::Result<Tree> {
	check(state.cancel)?;
	check(&state.stop)?;
	let mut pending = Vec::new();
	state.progress.location(phase, root);
	let mut items = BTreeMap::from([(PathBuf::new(), base)]);
	let mut stack = vec![(
		PathBuf::new(),
		None,
		fs::read_dir(root).map_err(|e| at(root, e))?,
	)];
	// 深い階層も呼び出しスタックに積まず、列挙中の各親だけを開いたままにする
	while let Some((parent, _, children)) = stack.last_mut() {
		check(state.cancel)?;
		check(&state.stop)?;
		// 列挙が最後まで成功した階層だけ閉じ、直上の列挙を再開する
		let Some(child) = children.next() else {
			// 保留したパスの祖先を一つでも解放する前に、全読み取りを終える
			if !pending.is_empty() {
				read_batch(&mut pending, &mut items, phase, state)?;
			}
			// 登録された起点自身はフォルダ件数に含めない
			if !parent.as_os_str().is_empty() {
				state.progress.add(0, 1, 0);
			}
			stack.pop();
			continue;
		};
		let child = child.map_err(|e| at(&root.join(parent.as_path()), e))?;
		let path = child.path();
		state.progress.location(phase, &path);
		let name = child.file_name();
		// 他側で別の要素やストリームとして解釈される名前を許可しない
		if !valid_name(&name) {
			return Err(at(&path, io::ErrorKind::InvalidInput.into()));
		}
		let relative = parent.join(name);
		let directory = child.file_type().map_err(|e| at(&path, e))?.is_dir();

		// 同じフォルダへの二度目の進入は、両側を通して拒否する
		let stamp = if directory {
			let (file, stamp) = open(&path, true, false)?;
			// 割当ドライブ等の別名経由で他方の起点へ到達した場合も、下へ進まない
			if !state
				.seen
				.lock()
				.unwrap_or_else(|e| e.into_inner())
				.insert(stamp.id)
			{
				return Err(at(&path, io::ErrorKind::InvalidInput.into()));
			}
			let children = fs::read_dir(&path).map_err(|e| at(&path, e))?;
			stack.push((relative.clone(), Some(file), children));
			stamp
		// ローカル側は従来の逐次読み取りを維持し、追加のワーカーを作らない
		} else if !remote {
			file_stamp(&path, state)?
		} else {
			pending.push((relative, path));
			// 共有上でも列挙と読み取りを一定量ずつ交互に進める
			if pending.len() == SHARE_BATCH {
				read_batch(&mut pending, &mut items, phase, state)?;
			}
			continue;
		};
		// 列挙中の改名等で同じ相対パスが再出現したら判定を破棄する
		if items.insert(relative, stamp).is_some() {
			return Err(conflict(&path));
		}
	}
	Ok(Tree {
		root: root.to_owned(),
		items,
	})
}

//------------------------------------------------------------------------------
/**
 * ワーカーで source と target の全項目を並行して確認し、progress に進捗を集約して同期先だけの変更計画を返します。
 * 既存の独立したフォルダを指定します。中止・型衝突・列挙や読取失敗では両側を保持します
 */
//------------------------------------------------------------------------------
fn scan_pair(
	source: &Path,
	target: &Path,
	cancel: &AtomicBool,
	progress: &ScanProgress,
) -> io::Result<Plan> {
	check(cancel)?;
	progress.location(Phase::Source, source);
	let (from, _source_pins) = pin_root(source)?;
	progress.location(Phase::Target, target);
	let (to, _target_pins) = pin_root(target)?;
	// 名前で明らかな重複と同じ実体を先に拒否し、列挙中も両側の起点を固定する
	if from.id == to.id || target.starts_with(source) || source.starts_with(target) {
		return Err(at(target, io::ErrorKind::InvalidInput.into()));
	}
	let state = Inspection {
		seen: Mutex::new(HashSet::from([from.id, to.id])),
		cancel,
		stop: AtomicBool::new(false),
		progress,
	};
	// ルートの固定は両側の走査が終わるまで維持し、ファイルごとにはスレッドを作らない
	let remote_source = transfer::network(source);
	let remote_target = transfer::network(target);
	let read = |root: &Path, stamp, phase, remote| {
		let result = inspect(root, stamp, phase, &state, remote);
		// 片側で失敗したら反対側も次の読み取りで止める
		if result.is_err() {
			state.stop.store(true, Ordering::Relaxed);
		}
		result
	};
	let (source, target) = std::thread::scope(|scope| -> io::Result<_> {
		let worker = std::thread::Builder::new()
			.name("sync-source".into())
			.spawn_scoped(scope, || read(source, from, Phase::Source, remote_source))?;
		let right = read(target, to, Phase::Target, remote_target);
		let left = worker
			.join()
			.map_err(|_| io::Error::other("同期元の確認に失敗しました"))?;
		// 相手側の停止よりも元の I/O エラーを優先し、片方だけの計画を返さない
		match (left, right) {
			(Ok(left), Ok(right)) => Ok((left, right)),
			(Err(e), _) if e.kind() != io::ErrorKind::Interrupted => Err(e),
			(_, Err(e)) | (Err(e), _) => Err(e),
		}
	})?;
	let mut entries = Vec::new();
	let mut missing = Vec::new();
	// 親の追加を先に並べ、型変更に伴う暗黙の再帰削除を拒否する
	for (path, original) in &source.items {
		check(cancel)?;
		progress.location(Phase::Compare, path);
		// サイズと更新日時が一致する通常ファイルと両側にあるフォルダは変更しない
		let kind = match target.items.get(path) {
			None => {
				// 共有側の別名検査は後でまとめて並行実行する
				if remote_target {
					missing.push((&target.root, path));
				} else {
					absent(&target.root.join(path))?;
				}
				Kind::Add
			}
			Some(other) if original.size.is_some() != other.size.is_some() => {
				return Err(conflict(&target.root.join(path)));
			}
			Some(other) if original.matches(other) => continue,
			Some(_) => Kind::Update,
		};
		entries.push(Entry {
			kind,
			path: path.clone(),
			is_dir: original.size.is_none(),
		});
	}
	// 子から順に処理し、確認外の子が増えたフォルダは空でないため削除できないようにする
	for (path, old) in target.items.iter().rev() {
		check(cancel)?;
		// 大文字小文字や短い名前の別名で元に存在する場合も削除しない
		if !source.items.contains_key(path) {
			progress.location(Phase::Compare, path);
			// 削除候補も同じ不在確認を省略しない
			if remote_source {
				missing.push((&source.root, path));
			} else {
				absent(&source.root.join(path))?;
			}
			entries.push(Entry {
				kind: Kind::Delete,
				path: path.clone(),
				is_dir: old.size.is_none(),
			});
		}
	}
	// 起点を固定したまま別名や権限エラーを確認し、一件でも失敗すれば計画全体を破棄する
	let next = AtomicUsize::new(0);
	transfer::parallel(missing.len(), || {
		// 確認する順番だけを分散し、利用者に提示する追加・削除の順番は保つ
		while let Some((root, path)) = missing.get(next.fetch_add(1, Ordering::Relaxed)) {
			check(cancel)?;
			progress.location(Phase::Compare, path);
			// 既に照会中の処理だけ回収し、競合後の新規照会を止める
			if let Err(error) = absent(&root.join(path)) {
				next.store(missing.len(), Ordering::Relaxed);
				return Err(error);
			}
		}
		Ok(())
	})?;
	check(cancel)?;
	Ok(Plan {
		entries,
		source,
		target,
	})
}

//------------------------------------------------------------------------------
/**
 * 登録順に全組の差分をワーカーで調べ、progress に全組の累計を残し、同じ順の計画を返します。
 * 解決済みのドライブと起点の番号の不一致、空の登録、他の組への干渉、調査失敗や中止ではどの組にも変更を加えず、部分結果を破棄します
 */
//------------------------------------------------------------------------------
pub(super) fn scan_with_progress(
	pairs: &[Pair],
	cancel: &AtomicBool,
	progress: &ScanProgress,
) -> io::Result<Vec<Plan>> {
	let mut plans = Vec::with_capacity(pairs.len());
	// 差分がない組も、ほかの同期先と干渉しないことを検査するため保持する
	for (index, pair) in pairs.iter().enumerate() {
		progress.begin(index + 1, pairs.len());
		let plan = scan_pair(&pair.source, &pair.target, cancel, progress)?;
		// 名前解決から起点の固定までに媒体が変わった場合は、差分を承認可能な状態にしない
		for (tree, binding) in [
			(&plan.source, &pair.source_volume),
			(&plan.target, &pair.target_volume),
		] {
			// 以降は確定した起点 ID を再照合と各反映段階で再検査する
			if let Some((_, serial)) = binding
				&& tree.items[Path::new("")].id[0] != *serial
			{
				return Err(conflict(&tree.root));
			}
		}
		plans.push(plan);
	}
	progress.location(Phase::Overlap, Path::new(""));
	check_overlap(&plans, cancel)?;
	Ok(plans)
}

//------------------------------------------------------------------------------
/**
 * 全組の実体 ID で、同期先同士と同期先・同期元の同一、入れ子、別名による重複を拒否します。
 * 読み取りだけを行う同期元同士は共有できます。計画とファイルを変更しません
 */
//------------------------------------------------------------------------------
fn check_overlap(plans: &[Plan], cancel: &AtomicBool) -> io::Result<()> {
	check(cancel)?;
	// 操作対象を一組も指定していない要求を正常完了にしない
	if plans.is_empty() {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	// 単独の組の両側は列挙時に検査済みであり、交差検査用の ID を複製しない
	if plans.len() == 1 {
		return Ok(());
	}
	let mut destinations = HashSet::new();
	// 起点とその配下すべてのフォルダを含め、親子関係を登録順に依存せず検出する
	for plan in plans {
		// 登録済みの起点だけでなく、別名で参照される子孫の ID も記録する
		for (path, stamp) in &plan.target.items {
			check(cancel)?;
			// 既出のフォルダへ別の組から書き込むことは認めない
			if stamp.size.is_none() && !destinations.insert(stamp.id) {
				return Err(at(
					&plan.target.root.join(path),
					io::ErrorKind::InvalidInput.into(),
				));
			}
		}
	}
	// 同期元を集合へ加えず、すべての同期先との交差だけを検査する
	for plan in plans {
		// 同期元の子孫が別の組の同期先になっている場合も拒否する
		for (path, stamp) in &plan.source.items {
			check(cancel)?;
			// ほかの組の削除・置換によって読取対象が変わる計画を拒否する
			if stamp.size.is_none() && destinations.contains(&stamp.id) {
				return Err(at(
					&plan.source.root.join(path),
					io::ErrorKind::InvalidInput.into(),
				));
			}
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 末尾のリンクも存在として扱い、不在を確認できない限り追加・削除しません */
//------------------------------------------------------------------------------
fn absent(path: &Path) -> io::Result<()> {
	// 権限不足や共有の切断を不在と混同しない
	match fs::symlink_metadata(path) {
		Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
		Err(error) => Err(at(path, error)),
		Ok(_) => Err(conflict(path)),
	}
}

impl Tree {
	//------------------------------------------------------------------------------
	/** 確認済み起点の ID を照合し、その組の現在の処理段階が終わるまで祖先の改名を防ぎます */
	//------------------------------------------------------------------------------
	fn pin_base(&self) -> io::Result<Vec<File>> {
		let (base, pins) = pin_root(&self.root)?;
		// 共有の再接続や、同名の別フォルダへの差し替えを検出する
		if self.items.get(Path::new("")) != Some(&base) {
			return Err(conflict(&self.root));
		}
		Ok(pins)
	}

	//------------------------------------------------------------------------------
	/** 固定した起点の下で path の親を順に照合し、操作中の改名を防ぎます */
	//------------------------------------------------------------------------------
	fn pin_parents(&self, path: &Path) -> io::Result<Vec<File>> {
		let mut pins = Vec::new();
		let mut parent = PathBuf::new();
		// 登録済みの親だけを順に開き、同期元にない削除候補は最初の不在を再確認する
		for component in path.parent().ok_or(io::ErrorKind::InvalidInput)? {
			parent.push(component);
			let full = self.root.join(&parent);
			// 削除候補の親が同期元に存在しない場合、そこから下はたどらない
			let Some(expected) = self.items.get(&parent) else {
				absent(&full)?;
				break;
			};
			let (file, stamp) = open(&full, true, false)?;
			// 同名フォルダでも確認時と別なら操作しない
			if &stamp != expected {
				return Err(conflict(&full));
			}
			pins.push(file);
		}
		Ok(pins)
	}
}

//------------------------------------------------------------------------------
/**
 * 確認済みの全計画を消費し、ワーカーで scan に再照合の進捗を通知した後に反映を始めます。
 * skip は同期先の方が新しく、更新を見送る項目の (計画番号, 差分番号) です。どちらも 0 始まりで、
 * 対象外の指定はファイルを変更せず InvalidInput を返します。空のときは全差分を反映します。
 * cancel で中止すると Interrupted、競合や I/O 失敗では該当箇所のエラーを返します。
 * 完了済みの変更を維持し、progress に見送った項目を除く全組の確定件数を残します
 */
//------------------------------------------------------------------------------
pub(super) fn execute_with_progress(
	mut plans: Vec<Plan>,
	cancel: &AtomicBool,
	progress: &AtomicUsize,
	scan: &ScanProgress,
	skip: &HashSet<(usize, usize)>,
) -> io::Result<()> {
	// 件数は他のメモリと独立した通知であり、完了結果はワーカーの返り値で公開する
	progress.store(0, Ordering::Relaxed);
	check_overlap(&plans, cancel)?;
	// 再比較から最後の削除までペア両側を他のファイル変更から保護する
	let _claim = crate::win32::file_job::reservation::Reservation::change(
		plans
			.iter()
			.flat_map(|p| [p.source.root.as_path(), p.target.root.as_path()]),
	)?;
	// 画面で確認できる更新だけを除外できるよう、元の計画上ですべての指定を検査する
	for &(pair, index) in skip {
		check(cancel)?;
		plans
			.get(pair)
			.and_then(|plan| plan.newer_times(index))
			.ok_or(io::ErrorKind::InvalidInput)?;
	}
	// 後続の組で確認後の変更があれば、先頭の組の変更も開始しない
	for (index, plan) in plans.iter().enumerate() {
		scan.begin(index + 1, plans.len());
		let fresh = scan_pair(&plan.source.root, &plan.target.root, cancel, scan)?;
		// 再列挙した全 ID と属性、表示用配列の順序・対象の一致を要求する
		if fresh != *plan {
			return Err(conflict(&plan.target.root));
		}
	}
	// 見送り分の競合も検出するため、全組の再照合に成功してから転送対象を絞る
	if !skip.is_empty() {
		// 元の差分番号で判定し、親の作成順と子からの削除順を維持する
		for (pair, plan) in plans.iter_mut().enumerate() {
			check(cancel)?;
			let mut index = 0;
			plan.entries.retain(|_| {
				let keep = !skip.contains(&(pair, index));
				index += 1;
				keep
			});
		}
	}
	check(cancel)?;
	*scan.current.lock().unwrap_or_else(|e| e.into_inner()) = None;
	scan.finished.store(true, Ordering::Release);
	// 全組の追加・更新を先に済ませ、いずれかで失敗したらどの組も削除に進まない
	for deleting in [false, true] {
		// 各段階で登録順を守り、途中で完了件数を初期化しない
		for plan in &mut plans {
			let boundary = plan.entries.partition_point(|e| e.kind != Kind::Delete);
			// 削除段階では子から親に並べた末尾だけを扱う
			let range = if deleting {
				boundary..plan.entries.len()
			} else {
				0..boundary
			};
			// 対象のない段階は再度ハンドルを開かない
			if !range.is_empty() {
				apply(plan, range, cancel, progress)?;
			}
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 一組の range の親フォルダ作成と削除は順に行い、通常ファイルだけを並列で転送します。
 * 中止・失敗時には後続段階を実行せず、確定した件数だけを progress に加算します
 */
//------------------------------------------------------------------------------
fn apply(
	plan: &mut Plan,
	range: Range<usize>,
	cancel: &AtomicBool,
	progress: &AtomicUsize,
) -> io::Result<()> {
	check(cancel)?;
	let _source_root = plan.source.pin_base()?;
	let target_root = plan.target.pin_base()?;
	let entries = &plan.entries[range];
	// 親の登録を先に終え、並列転送中には両側の計画を変更しない。削除段階は子から親の順を維持する
	for entry in entries {
		check(cancel)?;
		// 通常ファイルの追加と更新は親フォルダの作成後に並列で行う
		if !entry.is_dir && entry.kind != Kind::Delete {
			continue;
		}
		let source = plan.source.root.join(&entry.path);
		let target = plan.target.root.join(&entry.path);
		let _source_pins = plan.source.pin_parents(&entry.path)?;
		let _target_pins = plan.target.pin_parents(&entry.path)?;
		// 削除直前に対象の実体と同期元に同名項目がないことを再確認する
		if entry.kind == Kind::Delete {
			let (old, stamp) = open(&target, entry.is_dir, true)?;
			stamp
				.verify(&plan.target.items[&entry.path])
				.map_err(|e| at(&target, e))?;
			absent(&source)?;
			check(cancel)?;
			files::discard(&old).map_err(|e| at(&target, e))?;
		} else {
			let (_input, stamp) = open(&source, true, false)?;
			// 比較後に別のフォルダへ差し替えられていれば同期先を作成しない
			if stamp.id != plan.source.items[&entry.path].id {
				return Err(conflict(&source));
			}
			check(cancel)?;
			fs::create_dir(&target).map_err(|e| at(&target, e))?;
			let (_, created) = open(&target, true, false)?;
			plan.target.items.insert(entry.path.clone(), created);
		}
		progress.fetch_add(1, Ordering::Relaxed);
	}
	// 新規追加が失敗した場合は既存ファイルの更新にも進まない
	for kind in [Kind::Add, Kind::Update] {
		let files: Vec<_> = entries
			.iter()
			.filter(|e| !e.is_dir && e.kind == kind)
			.collect();
		let next = AtomicUsize::new(0);
		crate::win32::transfer::parallel(files.len(), || {
			// 暗号プロバイダーの状態はワーカー間で共有しない
			let mut sha = Sha256::new()?;
			// 未処理の番号を一件ずつ取り出し、同じファイルを複数のワーカーに割り当てない
			while let Some(entry) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
				check(cancel)?;
				// 一件の失敗で新しい転送を止めて同期先の削除へ進ませない
				if let Err(error) = install(plan, entry, &target_root, &mut sha, cancel, progress) {
					// 他のワーカーが処理中の項目は照合・確定まで待ち、未着手の項目は残す
					next.store(files.len(), Ordering::Relaxed);
					return Err(error);
				}
			}
			Ok(())
		})?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 両起点を固定したワーカーから一件のファイルを転送し、照合成功時だけ確定します。
 * target_root と親を保持し、競合・失敗・中止時は所有を確認できた未確定の出力だけを回収します。
 * 確定後に退避先の回収が失敗しても progress には反映した件数を残します
 */
//------------------------------------------------------------------------------
fn install(
	plan: &Plan,
	entry: &Entry,
	target_root: &[File],
	sha: &mut Sha256,
	cancel: &AtomicBool,
	progress: &AtomicUsize,
) -> io::Result<()> {
	let source = plan.source.root.join(&entry.path);
	let target = plan.target.root.join(&entry.path);
	let _source_pins = plan.source.pin_parents(&entry.path)?;
	let target_pins = plan.target.pin_parents(&entry.path)?;
	let parent = target_pins
		.last()
		.or_else(|| target_root.last())
		.ok_or(io::ErrorKind::InvalidInput)?;
	let (input, stamp) = open(&source, false, false)?;
	let original = &plan.source.items[&entry.path];
	// パスの一致だけでは承認後の差し替えを判定できない
	if &stamp != original {
		return Err(conflict(&source));
	}
	files::Copy {
		sha,
		cancel,
		parent,
		progress,
	}
	.install(&source, input, &target, plan.target.items.get(&entry.path))
	.map_err(|e| at(&target, e))
}

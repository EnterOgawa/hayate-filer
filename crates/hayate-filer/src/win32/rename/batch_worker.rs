//------------------------------------------------------------------------------
/*!
 * - ファイル: batch_worker.rs
 * - 概要: 改名・移動の履歴を照合し、上書きせずに変更と復旧を行います
 * - バージョン: 01.03.00
 * - 作成日: 2026/12/20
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

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use windows_sys::Win32::{Foundation::INVALID_HANDLE_VALUE, Storage::FileSystem as win};

use super::{directory_path, open_directory, open_source, rename_open_file, valid_name};

/// ハンドルを解放した後も、同名の別項目や別の親フォルダを識別します
#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity {
	/// ボリューム番号とファイル番号の上位・下位です
	id: [u32; 3],
	/// 番号の再利用を検出するための作成時刻です
	created: [u32; 2],
	/// フォルダと再解析ポイントを区別する属性です
	kind: u32,
}

/// 一件の改名前後の名前と、実際に改名した対象です
#[derive(Clone)]
struct Change {
	/// 操作前の一要素です
	from: OsString,
	/// 操作後の一要素です
	to: OsString,
	/// 改名のために開いたハンドルで取得した識別情報です
	identity: Identity,
}

/// パスが再利用された場合にも同じ親フォルダか照合するための情報です
#[derive(Clone)]
struct Parent {
	/// 一覧の表示と照合する操作開始時の絶対パスです
	path: PathBuf,
	/// 変更時の親の識別情報です
	identity: Identity,
}

/// UI に返して次回の逆操作まで保持する履歴です。ファイルの使用を妨げるハンドルは含みません
#[derive(Clone)]
pub(in crate::win32) struct Undo {
	/// 変更後の親です。パスの再利用や共有の接続先変更を検出します
	parent: Parent,
	/// 移動で変わった場合に限り、元の親も照合します
	origin: Option<Parent>,
	/// 元の名前に戻していない項目だけを、最初の改名の向きで保持します
	/// ワーカー起動失敗に備えて UI が履歴を保持しても、全件の名前は複製しません
	entries: Arc<[Change]>,
}

impl Undo {
	//------------------------------------------------------------------------------
	/** 改名したハンドルで source と新名 name を記録します。識別不能なら履歴だけを省きます */
	//------------------------------------------------------------------------------
	pub(super) fn single(
		source: &Path,
		name: OsString,
		directory: &File,
		file: &File,
	) -> Option<Self> {
		let from = source.file_name()?;
		// 元の名前も履歴から安全に使える一要素でなければ復元を提示しない
		if !valid_name(from) {
			return None;
		}
		Some(Self {
			parent: Parent {
				path: source.parent()?.to_owned(),
				identity: identity(directory).ok()?,
			},
			origin: None,
			entries: Arc::from([Change {
				from: from.to_owned(),
				to: name,
				identity: identity(file).ok()?,
			}]),
		})
	}

	//------------------------------------------------------------------------------
	/** STA で単一の親から destination への移動前に sources を照合し、競合や不明な実体があれば全件の記録を見送ります */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn before_move(sources: &[PathBuf], destination: &Path) -> Option<Self> {
		let folder = sources.first()?.parent()?;
		// 履歴のために巨大な移動やネットワーク先を一件ずつ追加照会しない
		if sources.len() > MAX_MOVE_ITEMS
			|| !folder.is_absolute()
			|| !destination.is_absolute()
			|| crate::win32::transfer::network(folder)
			|| crate::win32::transfer::network(destination)
			|| sources.iter().any(|path| path.parent() != Some(folder))
		{
			return None;
		}
		let source_dir = open_directory(folder).ok()?;
		let target_dir = open_directory(destination).ok()?;
		let source_id = identity(&source_dir).ok()?;
		let target_id = identity(&target_dir).ok()?;
		// 同一の親への貼り付けや、コピーと削除を伴う別ボリュームの移動を除く
		if source_id == target_id || source_id.id[0] != target_id.id[0] {
			return None;
		}
		let source_root = directory_path(&source_dir).ok()?;
		let target_root = directory_path(&target_dir).ok()?;
		let mut entries = Vec::with_capacity(sources.len());
		// すべての元の表記と宛先の不在を確認し、シェル実行前にハンドルを閉じる
		for path in sources {
			let name = path.file_name()?;
			// 別名、予約名、既存項目の置換やフォルダの統合を記録しない
			if !valid_name(name)
				|| stored_name(&source_root.join(name)).ok()? != name
				|| !matches!(stored_name(&target_root.join(name)), Err(e) if e.kind() == io::ErrorKind::NotFound)
			{
				return None;
			}
			let file = open_source(&source_root.join(name), false).ok()?;
			let id = identity(&file).ok()?;
			// リンクの解決やシェル独自の移動を履歴から再現しない
			if id.kind & win::FILE_ATTRIBUTE_REPARSE_POINT != 0 || id.id[0] != source_id.id[0] {
				return None;
			}
			entries.push(Change {
				from: name.to_owned(),
				to: name.to_owned(),
				identity: id,
			});
		}
		Some(Self {
			parent: Parent {
				path: destination.to_owned(),
				identity: target_id,
			},
			origin: Some(Parent {
				path: folder.to_owned(),
				identity: source_id,
			}),
			entries: entries.into(),
		})
	}

	//------------------------------------------------------------------------------
	/** シェルの成功後、元の全項目が同名・同一実体で移動済みのときだけ履歴を返します。変更は行いません */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn after_move(self) -> Option<Self> {
		prepare(
			self.folder(),
			Vec::new(),
			Some(&self),
			crate::language::Language::JAPANESE.labels(),
		)
		.ok()?;
		Some(self)
	}

	//------------------------------------------------------------------------------
	/** 逆操作の開始時に項目が存在するはずの絶対パスを返します */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn folder(&self) -> &Path {
		&self.parent.path
	}

	//------------------------------------------------------------------------------
	/** 逆操作により親も変わる場合に限り、戻す先の絶対パスを返します */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn origin(&self) -> Option<&Path> {
		self.origin.as_ref().map(|parent| parent.path.as_path())
	}

	//------------------------------------------------------------------------------
	/** UI の履歴に表示する件数を返します */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn len(&self) -> usize {
		self.entries.len()
	}

	//------------------------------------------------------------------------------
	/** 履歴で変更元と変更先が分かるよう、先頭の一件のパスを操作順に返します */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn paths(&self) -> (PathBuf, PathBuf) {
		// 履歴は一件以上の変更を確認した場合だけ生成する
		let entry = &self.entries[0];
		(
			self.origin().unwrap_or(self.folder()).join(&entry.from),
			self.folder().join(&entry.to),
		)
	}
}

// 一件ごとの照合によりシェルへの引き渡しが遅れないよう、履歴を作る移動件数に上限を設ける
const MAX_MOVE_ITEMS: usize = 1024;

/// 一括操作の終了時点で UI が反映すべき結果です
pub(in crate::win32) struct Outcome {
	/// 今回の操作開始時から実際に変わった旧名と新名です。復元できた項目は除きます
	pub(in crate::win32) changes: Vec<(OsString, OsString)>,
	/// 取り消し可能な残りの変更です。全件を元に戻すと空になります
	pub(in crate::win32) undo: Option<Undo>,
	/// 履歴から反映できた項目だけを逆向きに戻すための情報です
	pub(in crate::win32) inverse: Option<Undo>,
	/// 最初に中止した理由と、復元できなかった場合の対象・原因です
	pub(in crate::win32) error: Option<io::Error>,
}

/// 改名から復元まで対象の差し替えを防ぐ、ワーカー専用の一件です
struct Item {
	/// 操作終了まで削除を共有せず、ワーカーが終了時に閉じます
	file: File,
	/// 今回適用する向きの変更です
	change: Change,
	/// 改名が成功し、まだ戻していない間だけ真です
	applied: bool,
}

/// 全件を検証し終えてから改名を開始します
struct Batch {
	/// 開始時の親を固定し、途中失敗時はこのフォルダへ戻します
	directory: File,
	/// 移動時だけ、照合した変更先の親も終了まで保持します
	destination: Option<(Parent, File)>,
	/// 取り消し時にも照合する親の識別情報です
	parent: Parent,
	/// 取り消し中なら、復元できなかった項目を次回の履歴に残します
	restoring: bool,
	/// 選択時に確定した順序の操作です
	items: Vec<Item>,
}

//------------------------------------------------------------------------------
/**
 * ワーカーで `folder` 直下の旧名・新名・フォルダ区分の組 `pairs` を順に改名します。
 * `undo` がある場合は空の `pairs` を受け取り、履歴の対象だけを元の場所と名前に戻します。
 * エラーの説明には操作開始時の翻訳 t を使います。
 * 全件の照合前は変更せず、途中の失敗では逆順に復元を試み、残った変更と原因を返します。
 * 取り消し可能な履歴はメモリ内だけで保持し、強制終了時の復元は保証しません
 */
//------------------------------------------------------------------------------
pub(in crate::win32) fn execute_localized(
	folder: &Path,
	pairs: Vec<(OsString, OsString, bool)>,
	undo: Option<Undo>,
	t: &crate::language::Labels,
) -> Outcome {
	// 準備段階での競合なら取り消しの再試行に元の履歴をそのまま残す
	let paths: Vec<_> = if let Some(history) = undo.as_ref() {
		let target = history.origin().unwrap_or(folder);
		history
			.entries
			.iter()
			.flat_map(|entry| [folder.join(&entry.to), target.join(&entry.from)])
			.collect()
	} else {
		pairs
			.iter()
			.flat_map(|(from, to, _)| [folder.join(from), folder.join(to)])
			.collect()
	};
	// 変更と復旧だけを予約する。移動直後の読み取り照合は移動元の予約内で行う
	let claim =
		crate::win32::file_job::reservation::Reservation::change(paths.iter().map(|p| p.as_path()));
	match claim
		.and_then(|guard| prepare(folder, pairs, undo.as_ref(), t).map(|batch| (batch, guard)))
	{
		Ok((batch, _guard)) => batch.apply(),
		Err(error) => Outcome {
			changes: Vec::new(),
			undo,
			inverse: None,
			error: Some(error),
		},
	}
}

//------------------------------------------------------------------------------
/** 借用した `file` 自身の識別情報を返します。番号を取得できない媒体では改名を開始しません */
//------------------------------------------------------------------------------
fn identity(file: &File) -> io::Result<Identity> {
	let mut info = win::BY_HANDLE_FILE_INFORMATION::default();
	// SAFETY: 有効な同期ハンドルと初期化済み構造体全体を呼び出し中だけ貸す
	if unsafe { win::GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
		return Err(io::Error::last_os_error());
	}
	// 対象を区別できない履歴で別項目を改名しない
	if (info.nFileIndexHigh == 0 && info.nFileIndexLow == 0)
		|| info.dwFileAttributes & win::FILE_ATTRIBUTE_DEVICE != 0
	{
		return Err(io::ErrorKind::Unsupported.into());
	}
	Ok(Identity {
		id: [
			info.dwVolumeSerialNumber,
			info.nFileIndexHigh,
			info.nFileIndexLow,
		],
		created: [
			info.ftCreationTime.dwHighDateTime,
			info.ftCreationTime.dwLowDateTime,
		],
		kind: info.dwFileAttributes
			& (win::FILE_ATTRIBUTE_DIRECTORY | win::FILE_ATTRIBUTE_REPARSE_POINT),
	})
}

//------------------------------------------------------------------------------
/**
 * 検証済みの一要素を結合した拡張長の `path` から、ディスク上の正確な表記を返します。
 * 未存在を含む照会失敗では OS エラーを返し、短い別名や大小文字の相違を区別します
 */
//------------------------------------------------------------------------------
fn stored_name(path: &Path) -> io::Result<OsString> {
	let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
	let mut data = win::WIN32_FIND_DATAW::default();
	// SAFETY: NUL 終端パスと書き込み可能な構造体を同期呼び出しの間保持する
	let search = unsafe { win::FindFirstFileW(wide.as_ptr(), &mut data) };
	// 無効なハンドルは解放せず、直後の失敗理由を保存する
	if search == INVALID_HANDLE_VALUE {
		return Err(io::Error::last_os_error());
	}
	// SAFETY: このワーカーが直前に取得した検索ハンドルを一度だけ解放する
	if unsafe { win::FindClose(search) } == 0 {
		return Err(io::Error::last_os_error());
	}
	let length = data
		.cFileName
		.iter()
		.position(|&unit| unit == 0)
		.ok_or(io::ErrorKind::InvalidData)?;
	Ok(OsString::from_wide(&data.cFileName[..length]))
}

//------------------------------------------------------------------------------
/**
 * `folder` の全操作 `pairs` を実行前に固定します。`undo` があれば変更前後の親を照合して逆向きの組を作ります。
 * t はエラー用の翻訳です。対象の差し替えや既存名との競合時は、取得したハンドルを閉じて一件も変更せずに返します
 */
//------------------------------------------------------------------------------
fn prepare(
	folder: &Path,
	mut pairs: Vec<(OsString, OsString, bool)>,
	undo: Option<&Undo>,
	t: &crate::language::Labels,
) -> io::Result<Batch> {
	let directory = open_directory(folder)?;
	let parent = Parent {
		path: folder.to_owned(),
		identity: identity(&directory)?,
	};
	let path = directory_path(&directory)?;
	let mut destination = None;
	let mut target = path.clone();
	// 取り消し対象は履歴だけから復元し、別の親や新たな選択との混在を防ぐ
	if let Some(history) = undo {
		// 親が再作成された場合は同じパスでも別の場所として扱う
		if history.parent.identity != parent.identity || history.folder() != folder {
			return Err(io::Error::other(t.tool_source_changed));
		}
		// 組の順序と履歴の添字を常に一対一に対応させる
		if !pairs.is_empty() {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		// 移動先の親が差し替えられていないことを確認し、最後の復旧まで両側を固定する
		if let Some(origin) = &history.origin {
			let handle = open_directory(&origin.path)?;
			// 親の同名再作成で別の場所へ移動しない
			if identity(&handle)? != origin.identity {
				return Err(io::Error::other(t.tool_target_changed));
			}
			target = directory_path(&handle)?;
			destination = Some((origin.clone(), handle));
		}
		pairs.extend(history.entries.iter().map(|entry| {
			(
				entry.to.clone(),
				entry.from.clone(),
				entry.identity.kind & win::FILE_ATTRIBUTE_DIRECTORY != 0,
			)
		}));
	}
	let mut items = Vec::with_capacity(pairs.len());
	let mut targets = HashSet::new();
	// 最後の項目が競合しても、それより前の項目はまだ一件も変更していない
	for (index, (from, to, is_dir)) in pairs.into_iter().enumerate() {
		// 予約名や別のパスを開かず、取り消し先にも使用しない
		if !valid_name(&from) || !valid_name(&to) {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		// 変更のない行は履歴と表示更新からも除く
		if destination.is_none() && from == to {
			continue;
		}
		// プレビューと同じ小文字化で重複を調べ、履歴にある実在した旧名には OS の判定を使う
		if undo.is_none()
			&& !targets.insert(
				to.to_str()
					.ok_or(io::ErrorKind::InvalidInput)?
					.to_lowercase(),
			) {
			return Err(at(&to, io::ErrorKind::AlreadyExists.into()));
		}
		let source = path.join(&from);
		let file = open_source(&source, !is_dir).map_err(|error| at(&from, error))?;
		let id = identity(&file).map_err(|error| at(&from, error))?;
		// 名前の大小文字だけが外部で変わった場合も、履歴の別項目として扱う
		if (id.kind & win::FILE_ATTRIBUTE_DIRECTORY != 0) != is_dir
			|| undo.is_some_and(|history| history.entries[index].identity != id)
			|| stored_name(&source).map_err(|error| at(&from, error))? != from
		{
			return Err(at(
				&from,
				io::Error::new(io::ErrorKind::InvalidData, t.tool_item_changed),
			));
		}
		// 別の元名への変更を含め、既存名は自分自身の表記変更だけを許す
		match stored_name(&target.join(&to)) {
			Ok(name) if destination.is_none() && name == from => {}
			Ok(_) => {
				return Err(at(
					&to,
					io::Error::new(io::ErrorKind::AlreadyExists, t.rename_exists),
				));
			}
			Err(error) if error.kind() == io::ErrorKind::NotFound => {}
			Err(error) => return Err(at(&to, error)),
		}
		items.push(Item {
			file,
			change: Change {
				from,
				to,
				identity: id,
			},
			applied: false,
		});
	}
	Ok(Batch {
		directory,
		destination,
		parent,
		restoring: undo.is_some(),
		items,
	})
}

//------------------------------------------------------------------------------
/** 失敗の種類を保ち、`error` の詳細に操作対象の `name` を表示用として加えます */
//------------------------------------------------------------------------------
fn at(name: &OsStr, error: io::Error) -> io::Error {
	io::Error::new(
		error.kind(),
		format!("{} ({error})", name.to_string_lossy()),
	)
}

impl Batch {
	//------------------------------------------------------------------------------
	/** 固定済みの項目を順に改名し、最初の失敗で後続を中止して復元後の結果を返します */
	//------------------------------------------------------------------------------
	fn apply(mut self) -> Outcome {
		let mut failure = None;
		let destination = self
			.destination
			.as_ref()
			.map_or(&self.directory, |(_, handle)| handle);
		// 失敗項目は未変更のため、成功を確認した項目だけ復元の対象にする
		for item in &mut self.items {
			// 照合後に他の処理が先に作成した名前も上書きしない
			if let Err(error) = rename_open_file(&item.file, destination, &item.change.to) {
				failure = Some(at(&item.change.to, error));
				break;
			}
			item.applied = true;
		}
		self.finish(failure)
	}

	//------------------------------------------------------------------------------
	/** `failure` があれば逆順に復元し、残る変更・原因・履歴を返して全ハンドルを閉じます */
	//------------------------------------------------------------------------------
	fn finish(mut self, mut failure: Option<io::Error>) -> Outcome {
		// 元名が他の処理に使われた場合も上書きせず、他の項目の復元を続ける
		if let Some(error) = &mut failure {
			let mut details = String::new();
			// 逆順に全成功分を調べ、復元できなかった項目は履歴に反映する
			for item in self.items.iter_mut().rev().filter(|item| item.applied) {
				let change = &item.change;
				// 復元の失敗理由を、元の改名失敗と区別して残す
				match rename_open_file(&item.file, &self.directory, &change.from) {
					Ok(()) => item.applied = false,
					Err(cause) => details.push_str(&format!(
						"\n{} → {} ({cause})",
						change.to.to_string_lossy(),
						change.from.to_string_lossy(),
					)),
				}
			}
			// 全件復元なら、元のエラーだけで原因が分かる
			if !details.is_empty() {
				*error = io::Error::new(error.kind(), format!("{error}{details}"));
			}
		}

		let mut changes = Vec::new();
		let mut entries = Vec::new();
		let mut inverse = Vec::new();
		// 表示には今回の変更方向を、履歴には最初の改名方向を記録する
		for item in self.items {
			let mut change = item.change;
			// 改名は適用済みの項目を、取り消しは未適用の項目を次の履歴に残す
			match (self.restoring, item.applied) {
				(false, true) => {
					changes.push((change.from.clone(), change.to.clone()));
					entries.push(change);
				}
				(true, true) => {
					changes.push((change.from.clone(), change.to.clone()));
					inverse.push(change);
				}
				(true, false) => {
					// 取り消しの再試行でも元の名前へ向かうように履歴を揃える
					std::mem::swap(&mut change.from, &mut change.to);
					entries.push(change);
				}
				(false, false) => {}
			}
		}
		let target = self.destination.map(|(parent, _)| parent);
		Outcome {
			changes,
			undo: (!entries.is_empty()).then(|| Undo {
				parent: self.parent.clone(),
				origin: target.clone(),
				entries: entries.into(),
			}),
			inverse: (!inverse.is_empty()).then(|| Undo {
				parent: target.clone().unwrap_or_else(|| self.parent.clone()),
				origin: target.map(|_| self.parent),
				entries: inverse.into(),
			}),
			error: failure,
		}
	}
}

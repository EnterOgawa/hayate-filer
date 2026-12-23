//------------------------------------------------------------------------------
/*!
 * - ファイル: archive.rs
 * - 概要: 書庫の作成、一覧、選択コピー、展開を形式に応じて振り分けます。
 * - バージョン: 01.10.00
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

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{fs, io, process};

use crate::zip_settings::ZipSettings;

mod compress;
mod formats;
mod seven;
mod tgz;

/// 複数選択を一つにまとめる書庫と、単一ファイル専用形式を順番に並べます。
pub(super) const WRITABLE: &[&str] = &[
	"zip", "7z", "tar", "tar.gz", "tgz", "tar.bz2", "tar.xz", "tar.zst", "gz", "bz2", "xz", "zst",
];

//------------------------------------------------------------------------------
/** 拡張子から単一ファイル用の圧縮形式か判定します。 */
//------------------------------------------------------------------------------
pub(super) fn single(extension: &str) -> bool {
	matches!(extension, "gz" | "bz2" | "xz" | "zst")
}

//------------------------------------------------------------------------------
/** TGZ 以外の書庫の名前と形式を返します。長い複合拡張子を先に照合します。 */
//------------------------------------------------------------------------------
fn other(path: &Path) -> Option<(&str, &'static str)> {
	let name = path.file_name()?.to_str()?;
	// 複合拡張子を含む既知の形式を順に照合する
	for extension in [
		"zip", "tar.bz2", "tar.xz", "tar.zst", "tbz2", "tbz", "txz", "tzst", "7z", "tar", "gz",
		"bz2", "xz", "zst", "rar", "lzh", "lha", "cab", "iso",
	] {
		// 日本語名の文字境界をまたいで拡張子を切り取らない
		if let Some((base, ext)) = name.split_at_checked(name.len().saturating_sub(extension.len()))
			&& ext.eq_ignore_ascii_case(extension)
			&& let Some(stem) = base.strip_suffix('.')
			&& !stem.is_empty()
		{
			return Some((stem, extension));
		}
	}
	None
}

//------------------------------------------------------------------------------
/** 一覧と右クリックで共用する読取形式の判定です。実際の検査はワーカーで行います。 */
//------------------------------------------------------------------------------
pub(super) fn readable(path: &Path) -> bool {
	is_tgz(path) || other(path).is_some()
}

//------------------------------------------------------------------------------
/**
 * ワーカー上で paths をまとめて先頭項目の親に圧縮し、確定したファイル名を返します。
 * 複数フォルダを許すのは ZIP だけです。失敗時は作業領域を回収し既存の出力を保持します。
 */
//------------------------------------------------------------------------------
pub(super) fn create(
	paths: &[PathBuf],
	extension: &str,
	options: ZipSettings,
) -> io::Result<std::ffi::OsString> {
	let parent = paths
		.first()
		.and_then(|path| path.parent())
		.ok_or(io::ErrorKind::InvalidInput)?;
	// 出力先と作成形式を作業開始前に検証する
	if !parent.is_absolute()
		|| paths.iter().any(|path| {
			!path.is_absolute()
				|| path.file_name().is_none()
				|| (extension != "zip" && path.parent() != Some(parent))
		})
		|| !WRITABLE.contains(&extension)
		|| (single(extension) && paths.len() != 1)
	{
		return Err(io::ErrorKind::InvalidInput.into());
	}
	with_stage(parent, |stage| {
		compress::create(paths, extension, stage, options)
	})
}

/// 操作が終わるまでだけ保持し、解放時に消去する UTF-16 入力です。
pub(super) type Secret = zeroize::Zeroizing<Vec<u16>>;
thread_local! {
	/// 7z.dll の呼び出しを開始するワーカーだけが参照します。
	static PASSWORD: std::cell::RefCell<Option<Secret>> = const { std::cell::RefCell::new(None) };
}

//------------------------------------------------------------------------------
/** DLL 呼び出し用に現在の入力を複製します。呼び出し側で使用後に消去します。 */
//------------------------------------------------------------------------------
fn password() -> Option<Vec<u16>> {
	PASSWORD.with_borrow(|value| value.as_ref().map(|text| text.to_vec()))
}

//------------------------------------------------------------------------------
/** 同期処理中だけ入力を有効にし、エラーや巻き戻し時にも前の状態へ戻します。 */
//------------------------------------------------------------------------------
pub(super) fn with_password<T>(value: &[u16], run: impl FnOnce() -> T) -> T {
	/// 呼び出し前にこのスレッドで使っていた入力です。
	struct Restore(Option<Secret>);
	impl Drop for Restore {
		//------------------------------------------------------------------------------
		/** 退避した値を復元し、現在の値を消去します。 */
		//------------------------------------------------------------------------------
		fn drop(&mut self) {
			PASSWORD.replace(self.0.take());
		}
	}
	let _restore = Restore(PASSWORD.replace(Some(Secret::new(value.to_vec()))));
	run()
}

/// 未入力や認証の失敗を一般の読み込み失敗と区別する印です。
#[derive(Debug)]
struct PasswordRequired;
impl std::fmt::Display for PasswordRequired {
	//------------------------------------------------------------------------------
	/** パスや入力の内容を含まない固定の識別子を返します。 */
	//------------------------------------------------------------------------------
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("ArchivePasswordRequired")
	}
}
impl std::error::Error for PasswordRequired {}

//------------------------------------------------------------------------------
/** 書庫ワーカーから UI にパスワード入力を要求します。 */
//------------------------------------------------------------------------------
fn password_required() -> io::Error {
	io::Error::new(io::ErrorKind::PermissionDenied, PasswordRequired)
}

//------------------------------------------------------------------------------
/** アクセス権不足など通常の失敗では再入力画面を開きません。 */
//------------------------------------------------------------------------------
pub(super) fn needs_password(error: &io::Error) -> bool {
	error
		.get_ref()
		.is_some_and(|inner| inner.is::<PasswordRequired>())
}

//------------------------------------------------------------------------------
/** 一覧のパスを借用し、ファイルにアクセスせず TGZ の拡張子を判定します。 */
//------------------------------------------------------------------------------
fn is_tgz(path: &Path) -> bool {
	tgz::stem(path).is_some()
}

/// 書庫の内部にあるファイルまたはフォルダの一覧項目です。
#[derive(Clone, Debug)]
pub(super) struct Member {
	/// `/` 区切りの内部相対パス。フォルダでも末尾に区切りを含みません。
	pub name: String,
	/// ファイルの展開後のサイズ（byte）。フォルダは 0 です。
	pub size: u64,
	/// 明示または暗黙のフォルダなら `true` です。
	pub directory: bool,
	/// 一覧を読み取った書庫全体の SHA-256 値。
	fingerprint: [u8; 32],
}


// 暗黙の親フォルダを含む一覧の項目数の上限。全形式で共用する。
const ITEM_LIMIT: usize = 100_000;

// ステージング名を同一プロセス内の同時操作間で区別する。
static WORK_SEQUENCE: AtomicU64 = AtomicU64::new(0);

//------------------------------------------------------------------------------
/**
 * 選択項目から ZIP を作成するか、指定された書庫を順に展開します。
 *
 * # Arguments
 *
 * - `paths`: 操作開始時点の絶対パス。本呼び出し中だけ借用します。
 *   圧縮の場合、全項目が同じフォルダにある必要があります。
 * - `extract`: 展開なら `true`、圧縮なら `false`。
 * - `options`: 圧縮レベルと、単一フォルダを圧縮するときにルートを含めるかの設定。
 *
 * # Returns
 *
 * 全件を確定し、作業領域を削除した場合に `Ok(())` を返します。
 *
 * # Errors
 *
 * 圧縮時に同名の出力がある場合は連番を付けます。展開先の競合、入力の不備、読み書きや後始末の失敗はエラーにします。
 * 入力項目と既存項目を変更しません。先に完了した展開結果は保持します。
 * 後始末の失敗時には、作業領域のパスと完成品を確定したかを結果に含めます。
 *
 * # Notes
 *
 * 同期的に書庫を読み書きするため、ファイル操作ワーカーから呼び出します。
 */
//------------------------------------------------------------------------------
pub(super) fn run(paths: &[PathBuf], extract: bool, options: ZipSettings) -> io::Result<()> {
	let invalid_input =
		|| io::Error::new(io::ErrorKind::InvalidInput, "アーカイブの対象が無効です。");
	let first = paths.first().ok_or_else(invalid_input)?;
	let parent = first.parent().ok_or_else(invalid_input)?;
	// いずれの入力も検査してから作業用フォルダを作成する。
	if paths.iter().any(|path| {
		!path.is_absolute()
			|| path.file_name().is_none()
			// 展開と作成で受け付ける対象を区別する
			|| if extract {
				!readable(path)
			} else {
				path.parent() != Some(parent)
			}
	}) {
		return Err(invalid_input());
	}
	// 圧縮は選択全体を一件として確定する。
	if !extract {
		return create(paths, "zip", options).map(drop);
	}
	// アーカイブ単位で確定する。後続の失敗で先行する展開結果を取り消さない。
	for (completed, path) in paths.iter().enumerate() {
		let parent = path.parent().ok_or_else(invalid_input)?;
		// 展開先のフォルダで作業し、別ボリュームをまたがずに確定する。
		if let Err(error) = with_stage(parent, |stage| {
			// 二段階で展開する tar と gzip の組を先に識別する
			if let Some(name) = tgz::stem(path) {
				tgz::extract(path, name, stage)
			// 追加形式は対応する展開処理に任せる
			} else if let Some((name, _)) = other(path) {
				formats::extract(path, name, stage)
			} else {
				Err(invalid_input())
			}
		}) {
			// パスワード要求を一般的な展開失敗と区別する
			if needs_password(&error) {
				return Err(error);
			}
			return Err(io::Error::new(
				error.kind(),
				format!(
					"{}（この前に展開済みのアーカイブ: {completed} 件）: {error}",
					path.display()
				),
			));
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 書庫の内容を、暗黙の親フォルダを含むフラットな一覧として読み取ります。
 *
 * # Arguments
 *
 * - `path`: 内容を読む書庫の絶対パス。
 *
 * # Returns
 *
 * 書庫を特定する情報と、ファイル・フォルダの情報を所有する一覧です。
 *
 * # Errors
 *
 * アーカイブが読み取れない場合や、危険なパス、リンク、同名項目、上限超過がある場合に
 * エラーを返します。元の書庫は変更しません。
 *
 * # Notes
 *
 * 書庫全体を読み取って内容を識別するため、ワーカーから呼び出します。
 */
//------------------------------------------------------------------------------
pub(super) fn contents(path: &Path) -> io::Result<Vec<Member>> {
	// TGZ はワーカー上で直接検査し、閲覧だけでは一時ファイルを作らない。
	if is_tgz(path) {
		return tgz::contents(path);
	}
	formats::contents(path)
}

//------------------------------------------------------------------------------
/**
 * 選択した書庫の項目を、内部階層を保持して呼び出し元の作業フォルダへ展開します。
 *
 * # Arguments
 *
 * - `path`: 一覧を取得した書庫の絶対パス。
 * - `items`: 一覧から選択した項目。フォルダを選択すると子孫も展開します。
 * - `destination`: 呼び出し元が排他的に所有する空の作業フォルダの絶対パス。
 *
 * # Returns
 *
 * 選択項目の展開が完了した場合に `Ok(())` を返します。
 *
 * # Errors
 *
 * 書庫が一覧取得時から変わった場合、選択が無効な場合、入力検査または読み書きが失敗した
 * 場合にエラーを返します。展開途中の失敗では、作業フォルダに途中結果が残る場合があります。
 * 元の書庫は変更せず、作業フォルダの後始末は呼び出し元が行います。
 */
//------------------------------------------------------------------------------
pub(super) fn copy_members(path: &Path, items: &[Member], destination: &Path) -> io::Result<()> {
	// 選択の基準となる一覧の指紋を取得する。
	let Some(first) = items.first() else {
		return Err(io::Error::new(
			io::ErrorKind::InvalidInput,
			"書庫の選択が空です。",
		));
	};
	// 複数の書庫に由来する選択や不正な展開先には書き込みを開始しない。
	if !destination.is_absolute()
		|| items
			.iter()
			.any(|item| item.fingerprint != first.fingerprint || item.name.contains(['\r', '\n']))
	{
		return Err(io::Error::new(
			io::ErrorKind::InvalidInput,
			"書庫の選択または展開先が無効です。",
		));
	}
	// TGZ は選択名を直接照合し、クリップボード用の作業領域にだけ書き込む。
	if is_tgz(path) {
		return tgz::copy_members(path, items, destination);
	}
	formats::copy_members(path, items, destination)
}

//------------------------------------------------------------------------------
/**
 * 書庫一件分の作業領域を確保して処理を実行し、後始末します。
 *
 * # Arguments
 *
 * - `parent`: 作業領域を置く親フォルダ。
 * - `task`: 新規作業領域を借用して処理を実行する関数。
 *
 * # Returns
 *
 * 処理と作業領域の削除が成功した場合に処理結果を返します。
 *
 * # Errors
 *
 * 作業領域を確保できない場合、処理が失敗した場合、削除できない場合にエラーを返します。
 * 削除できなかった場合は作業領域の場所と処理の結果を返します。
 */
//------------------------------------------------------------------------------
fn with_stage<T>(parent: &Path, task: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
	// 同じ親で排他的に作成し、別プロセス・別ジョブの作業領域を共有しない。
	let stage = loop {
		let sequence = WORK_SEQUENCE.fetch_add(1, Ordering::Relaxed);
		let stage = parent.join(format!(".hayate-zip-{}-{sequence}", process::id()));
		match fs::create_dir(&stage) {
			Ok(()) => break stage,
			Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
			Err(error) => return Err(error),
		}
	};
	let result = task(&stage);
	// 作業領域を片付けられない場合、操作自体の成否と残存場所を通知する。
	if let Err(cleanup) = fs::remove_dir_all(&stage) {
		let state = match result {
			Ok(_) => "アーカイブ操作は完了しました。".to_owned(),
			Err(error) => format!("アーカイブ操作に失敗しました: {error}"),
		};
		return Err(io::Error::new(
			cleanup.kind(),
			format!(
				"{state} 作業領域 {} を削除できませんでした: {cleanup}",
				stage.display()
			),
		));
	}
	result
}

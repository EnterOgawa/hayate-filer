//------------------------------------------------------------------------------
/*!
 * - ファイル: settings.rs
 * - 概要: ペイン配置、表示言語、ロックしたタブ、その他の画面設定を保存し、次回起動時に復元します。
 * - バージョン: 01.07.01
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

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

pub(super) use crate::language::Language;
use crate::listing::{LIMIT, MAX_LIMIT};

// 非表示にした場合もロックしたタブを保持できるペイン数
const PANE_LIMIT: usize = 3;
// 版 1 の設定に許可する面数。非表示のペインは含めない
const COUNTS: std::ops::RangeInclusive<usize> = 1..=PANE_LIMIT;
// ファイル名に収まる言語コードと CRLF を含めても十分な読み取り上限（バイト）
const READ_LIMIT_BYTES: u64 = 512;
// タブ設定の識別子と版 1
const TAB_HEADER: [u8; 8] = *b"HFTABS\x01\x00";

/// ロックしていないタブを含めた、一面当たりのタブ数の上限です。
pub(super) const TAB_LIMIT: usize = 128;

/// 次回起動時に同じ位置で復元するロック済みのタブです。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct LockedTab {
	/// 先頭を 0 としたペイン番号です。
	pub pane: usize,
	/// ロックしていないタブを含めて先頭を 0 とした面内の位置です。
	pub position: usize,
	/// 表示向けの変換をしていないフォルダの絶対パスです。
	pub path: PathBuf,
}

/// 終了時に保存するペイン配置と表示言語です。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Layout {
	/// 表示するペインの数です。
	pub count: usize,
	/// 左右に並べる場合は真、上下に並べる場合は偽です。
	pub columns: bool,
	/// 画面全体の表示言語です。
	pub language: Language,
}

impl Default for Layout {
	//------------------------------------------------------------------------------
	/** 初回は日本語の一面で開き、追加したペインを上下に並べます。 */
	//------------------------------------------------------------------------------
	fn default() -> Self {
		Self {
			count: 1,
			columns: false,
			language: Language::JAPANESE,
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 設定ファイルを読み取り専用で開きます。
 *
 * # Arguments
 *
 * - `path`: 設定の保存先です。リンクは復元・置換の対象にしません。
 *
 * # Returns
 *
 * 存在しない場合だけ `None`、通常ファイルなら所有ハンドルを返します。
 *
 * # Errors
 *
 * 通常ファイル以外やアクセス失敗時は設定を変更せずにエラーを返します。
 */
//------------------------------------------------------------------------------
pub(super) fn open_settings(path: &Path) -> io::Result<Option<File>> {
	// リンク切れを初回起動と見なして保存先を置換しない
	match fs::symlink_metadata(path) {
		Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
		Err(error) => Err(error),
		Ok(info) if info.is_file() => File::open(path).map(Some),
		Ok(_) => Err(io::Error::new(
			io::ErrorKind::InvalidData,
			"設定が通常ファイルではありません。",
		)),
	}
}

//------------------------------------------------------------------------------
/**
 * 版 1 の UTF-8 設定を読み取ります。
 *
 * # Arguments
 *
 * - `path`: 読み取り中だけ借用する設定ファイルのパスです。
 *
 * # Returns
 *
 * ファイルがない場合は初期設定を返します。従来の三行形式では配置を保ち、日本語を選びます。
 *
 * # Errors
 *
 * 通常ファイル以外、未知の版、不正な内容、読み取り失敗は元の設定を変更せずに返します。
 */
//------------------------------------------------------------------------------
pub(super) fn load(path: &Path) -> io::Result<Layout> {
	let invalid = || io::Error::new(io::ErrorKind::InvalidData, "画面設定が不正です。");
	// 初回起動では設定を作成せず、既定の配置を使う
	let Some(file) = open_settings(path)? else {
		return Ok(Layout::default());
	};

	let mut text = String::new();
	file.take(READ_LIMIT_BYTES).read_to_string(&mut text)?;
	// 上限で切り詰めた言語コードを別の言語として復元しない
	if text.len() as u64 == READ_LIMIT_BYTES {
		return Err(invalid());
	}
	let mut lines = text.lines();
	// 欠落、重複、未知の項目がある設定を別の意味で読み替えない
	let (Some("version=1"), Some(count), Some(columns)) =
		(lines.next(), lines.next(), lines.next())
	else {
		return Err(invalid());
	};
	// 言語欄を追加する前の三行形式だけは省略を認める
	let language = match (lines.next(), lines.next()) {
		(None, None) => Language::JAPANESE,
		(Some(line), None) => line
			.strip_prefix("language=")
			.and_then(Language::parse)
			.ok_or_else(invalid)?,
		_ => return Err(invalid()),
	};
	let count = count
		.strip_prefix("count=")
		.filter(|value| value.len() == 1)
		.and_then(|value| value.parse().ok())
		.filter(|value| COUNTS.contains(value))
		.ok_or_else(invalid)?;
	let columns = columns
		.strip_prefix("columns=")
		.and_then(|value| value.parse().ok())
		.ok_or_else(invalid)?;
	Ok(Layout {
		count,
		columns,
		language,
	})
}

//------------------------------------------------------------------------------
/**
 * 表示面数、分割方向、表示言語を同じディレクトリの一時ファイル経由で保存します。
 *
 * # Arguments
 *
 * - `path`: 保存先。親ディレクトリがなければ作成します。
 * - `layout`: 画面で確定した配置と表示言語です。
 *
 * # Returns
 *
 * 書き込みと設定ファイルの置換が完了した場合に成功します。
 *
 * # Errors
 *
 * 範囲外の面数、既存設定の読込失敗、一時ファイルの競合、書き込み・置換の失敗時は
 * 既存設定を残します。作成済みの親は残し、自分の一時ファイルだけを削除します。
 */
//------------------------------------------------------------------------------
pub(super) fn save(path: &Path, layout: Layout) -> io::Result<()> {
	// 無効な入力では保存先の親も作らない
	if !COUNTS.contains(&layout.count) {
		return Err(io::Error::new(
			io::ErrorKind::InvalidInput,
			"面数が範囲外です。",
		));
	}
	replace(path, load, |file| {
		writeln!(
			file,
			"version=1\ncount={}\ncolumns={}\nlanguage={}",
			layout.count,
			layout.columns,
			layout.language.code()
		)
	})
}

//------------------------------------------------------------------------------
/**
 * タブの位置とパスが復元可能かを検査します。
 *
 * # Arguments
 *
 * - `tabs`: 保存前または読込後に検査するタブです。実際のフォルダには接続しません。
 *
 * # Returns
 *
 * 全位置が範囲内で一意、全パスが NUL のない絶対パスなら真、それ以外は偽です。
 */
//------------------------------------------------------------------------------
fn valid_tabs(tabs: &[LockedTab]) -> bool {
	let mut used = [[false; TAB_LIMIT]; PANE_LIMIT];
	// 面ごとの占有位置を記録し、最初に検出した不正なタブで検査を止める
	for tab in tabs {
		// 同じ場所を二重に復元したり、相対パスを別の作業場所で解釈したりしない
		if tab.pane >= PANE_LIMIT
			|| tab.position >= TAB_LIMIT
			|| used[tab.pane][tab.position]
			|| !tab.path.is_absolute()
			|| tab.path.as_os_str().encode_wide().any(|unit| unit == 0)
		{
			return false;
		}
		used[tab.pane][tab.position] = true;
	}
	true
}

//------------------------------------------------------------------------------
/**
 * ロックしたタブを読み込みます。
 *
 * # Arguments
 *
 * - `path`: タブ設定のパスです。記録されたフォルダへのアクセスは行いません。
 *
 * # Returns
 *
 * ペイン番号と面内の位置の昇順で返します。設定がなければ空です。
 *
 * # Errors
 *
 * 版や件数の不正、位置の重複、パスの異常、読込失敗、余分なデータがあれば
 * 部分的な結果を破棄し、ファイルを変更せずにエラーを返します。
 */
//------------------------------------------------------------------------------
pub(super) fn load_tabs(path: &Path) -> io::Result<Vec<LockedTab>> {
	// 初回はロックされたタブがない
	let Some(file) = open_settings(path)? else {
		return Ok(Vec::new());
	};
	let invalid = || io::Error::new(io::ErrorKind::InvalidData, "タブ設定が不正です。");
	let mut reader = BufReader::new(file);
	let mut header = [0; TAB_HEADER.len()];
	reader.read_exact(&mut header)?;
	// 異なる版を現行形式として読み込まない
	if header != TAB_HEADER {
		return Err(invalid());
	}
	let mut word = || -> io::Result<u16> {
		let mut bytes = [0; 2];
		reader.read_exact(&mut bytes)?;
		Ok(u16::from_le_bytes(bytes))
	};
	let count = usize::from(word()?);
	// 外部入力に基づく確保量は面数とタブ数で制限する
	if count > PANE_LIMIT * TAB_LIMIT {
		return Err(invalid());
	}
	let mut tabs = Vec::with_capacity(count);
	// 指定件数を順に読み、切り詰められたレコードは受け付けない
	for _ in 0..count {
		let pane = usize::from(word()?);
		let position = usize::from(word()?);
		let length = word()?;
		let units = (0..length)
			.map(|_| word())
			.collect::<io::Result<Vec<_>>>()?;
		tabs.push(LockedTab {
			pane,
			position,
			path: OsString::from_wide(&units).into(),
		});
	}
	// 末尾に未解釈の情報が残ったファイルの上書きも防ぐ
	if !reader.fill_buf()?.is_empty() || !valid_tabs(&tabs) {
		return Err(invalid());
	}
	tabs.sort_unstable_by_key(|tab| (tab.pane, tab.position));
	Ok(tabs)
}

//------------------------------------------------------------------------------
/**
 * ロックしたタブの位置とパスを Windows のワイド文字のまま保存します。
 *
 * # Arguments
 *
 * - `path`: タブ設定の保存先です。
 * - `tabs`: 全ペインのロック済みタブです。空の場合は全解除を記録します。
 *
 * # Returns
 *
 * 完全な設定ファイルに置換できれば成功します。
 *
 * # Errors
 *
 * 不正な位置、重複、無効なパス、既存設定の異常、入出力失敗時は既存設定を残します。
 */
//------------------------------------------------------------------------------
pub(super) fn save_tabs(path: &Path, tabs: &[LockedTab]) -> io::Result<()> {
	// 不正な位置、相対パス、埋め込み NUL があれば一時ファイルも作成しない
	if !valid_tabs(tabs) {
		return Err(io::Error::new(
			io::ErrorKind::InvalidInput,
			"タブの位置またはパスが不正です。",
		));
	}
	replace(path, load_tabs, |file| {
		file.write_all(&TAB_HEADER)?;
		// 範囲と位置の一意性を検査済みで、件数は最大 3 × 128 件
		file.write_all(&(tabs.len() as u16).to_le_bytes())?;
		// 各タブの位置とパスを記録し、表現できない長さなら置換前に中止する
		for tab in tabs {
			let units: Vec<_> = tab
				.path
				.as_os_str()
				.encode_wide()
				.take(usize::from(u16::MAX) + 1)
				.collect();
			let length = u16::try_from(units.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
			// 面番号と位置は検査済み。パスを含む全項目を同じバイト順で書く
			for word in [tab.pane as u16, tab.position as u16, length]
				.into_iter()
				.chain(units)
			{
				file.write_all(&word.to_le_bytes())?;
			}
		}
		Ok(())
	})
}

//------------------------------------------------------------------------------
/**
 * 一時ファイルの書き込みと既存設定の検証が済んでから設定を置換します。
 *
 * # Arguments
 *
 * - `path`: 保存先です。親ディレクトリがなければ作成します。
 * - `validate`: 既存設定を読み、破損していないか検証する関数です。
 * - `write`: 新規作成した一時ファイルへ設定を書き込む処理です。
 *
 * # Returns
 *
 * 同一ディレクトリでのファイル名変更が成功すれば完了です。
 *
 * # Errors
 *
 * 失敗時は作成した親を残し、自分の一時ファイルだけを削除します。削除失敗も報告します。
 */
//------------------------------------------------------------------------------
pub(super) fn replace<T>(
	path: &Path,
	validate: fn(&Path) -> io::Result<T>,
	write: impl FnOnce(&mut BufWriter<File>) -> io::Result<()>,
) -> io::Result<()> {
	let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
	fs::create_dir_all(parent)?;
	let temp = path.with_added_extension(format!("tmp.{}", std::process::id()));
	let mut file = BufWriter::new(File::create_new(&temp)?);
	// 一時ファイルを閉じてから既存設定を再検証し、成功した場合だけ置換する
	let commit = || {
		write(&mut file)?;
		file.flush()?;
		file.get_ref().sync_all()?;
		drop(file);
		validate(path)?;
		fs::rename(&temp, path)
	};
	// 失敗時は自分で新規作成できたファイルだけを回収する
	if let Err(error) = commit() {
		// 元の障害と未削除の一時ファイルの両方を通知する
		if let Err(cleanup) = fs::remove_file(&temp) {
			return Err(io::Error::new(
				error.kind(),
				format!("{error} 一時ファイルの削除失敗 {cleanup}"),
			));
		}
		return Err(error);
	}
	Ok(())
}


/// MS UI Gothic を指定できるポイント数です。
pub(super) const FONT_RANGE: std::ops::RangeInclusive<u8> = 8..=16;
//------------------------------------------------------------------------------
/** 起動時に配色を読み取ります。未設定なら通常色、不明な形式は上書きしないよう失敗を返します。 */
//------------------------------------------------------------------------------
pub(super) fn load_theme(path: &Path) -> io::Result<bool> {
	// 初回起動はライト配色にする
	let Some(file) = open_settings(path)? else {
		return Ok(false);
	};
	let mut text = String::new();
	file.take(16).read_to_string(&mut text)?;
	match text.as_str() {
		"dark\n" => Ok(true),
		"light\n" => Ok(false),
		_ => Err(io::ErrorKind::InvalidData.into()),
	}
}

//------------------------------------------------------------------------------
/** 終了時に起動スレッドで配色を置換します。失敗時は以前のファイルを保ちます。 */
//------------------------------------------------------------------------------
pub(super) fn save_theme(path: &Path, dark: bool) -> io::Result<()> {
	replace(path, load_theme, |file| {
		writeln!(file, "{}", if dark { "dark" } else { "light" })
	})
}


/// 設定がない場合のポイント数です。
pub(super) const DEFAULT_FONT: u8 = 9;

//------------------------------------------------------------------------------
/** 起動スレッドで path の版とポイント数を検証します。未作成時のみ既定値を返し、不正なファイルは保持します。 */
//------------------------------------------------------------------------------
pub(super) fn load_font(path: &Path) -> io::Result<u8> {
	// 未設定なら標準の文字サイズを使う
	let Some(file) = open_settings(path)? else {
		return Ok(DEFAULT_FONT);
	};
	let mut text = String::new();
	file.take(64).read_to_string(&mut text)?;
	let mut lines = text.lines();
	let invalid = || io::Error::new(io::ErrorKind::InvalidData, "フォント設定が不正です");
	// 途中までの読み取りや未知の形式を採用しない
	if text.len() >= 64 || lines.next() != Some("version=1") {
		return Err(invalid());
	}
	lines
		.next()
		.and_then(|line| line.strip_prefix("points="))
		.and_then(|v| v.parse().ok())
		.filter(|v| FONT_RANGE.contains(v) && lines.next().is_none())
		.ok_or_else(invalid)
}

//------------------------------------------------------------------------------
/** 起動スレッドで points を検証し path に保存します。不正な値や置換失敗時は既存ファイルを維持します。 */
//------------------------------------------------------------------------------
pub(super) fn save_font(path: &Path, points: u8) -> io::Result<()> {
	// 復元できない文字サイズで設定を上書きしない
	if !FONT_RANGE.contains(&points) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	replace(path, load_font, |file| {
		writeln!(file, "version=1\npoints={points}")
	})
}


//------------------------------------------------------------------------------
/**
 * 一覧の表示上限を起動スレッドで読み込みます。
 *
 * # Arguments
 *
 * - `path`: 版 1 の一覧設定ファイルのパスです。
 *
 * # Returns
 *
 * 設定がなければ既定値、有効な設定があれば 1 以上の表示上限を返します。
 *
 * # Errors
 *
 * 未知の版、無効な値、余分な項目、読取失敗の場合は元の設定を維持してエラーを返します。
 */
//------------------------------------------------------------------------------
pub(super) fn load_listing(path: &Path) -> io::Result<usize> {
	// 上限の指定がない環境では既定件数に戻す
	let Some(file) = open_settings(path)? else {
		return Ok(LIMIT);
	};
	let mut text = String::new();
	file.take(READ_LIMIT_BYTES).read_to_string(&mut text)?;
	let invalid = || io::Error::new(io::ErrorKind::InvalidData, "一覧設定が不正です。");
	let mut lines = text.lines();
	// 読み取り上限に達した設定を完全な値として扱わない
	if text.len() as u64 == READ_LIMIT_BYTES || lines.next() != Some("version=1") {
		return Err(invalid());
	}
	lines
		.next()
		.and_then(|line| line.strip_prefix("limit="))
		.filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
		.and_then(|value| value.parse().ok())
		.filter(|limit| (1..=MAX_LIMIT).contains(limit) && lines.next().is_none())
		.ok_or_else(invalid)
}

//------------------------------------------------------------------------------
/**
 * 一覧の表示上限を起動スレッドで保存します。
 *
 * # Arguments
 *
 * - `path`: 一覧設定の保存先です。
 * - `limit`: 正常終了時の一覧の表示上限です。
 *
 * # Returns
 *
 * 完全な版 1 の設定ファイルに置換できれば成功します。
 *
 * # Errors
 *
 * 範囲外、既存設定の読取失敗、書き込み・置換の失敗時は既存設定を維持します。
 */
//------------------------------------------------------------------------------
pub(super) fn save_listing(path: &Path, limit: usize) -> io::Result<()> {
	// 不正な上限で有効な設定を失わない
	if !(1..=MAX_LIMIT).contains(&limit) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	replace(path, load_listing, |file| {
		writeln!(file, "version=1\nlimit={limit}")
	})
}


/// 通常時のウィンドウ外寸、位置と起動時の表示方法です。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct WindowSize {
	/// 左右の枠を含む幅です。
	pub width: i32,
	/// タイトルとメニューを含む高さです。
	pub height: i32,
	/// 最大化して表示する場合に真です。
	pub maximized: bool,
	/// 主画面の通常時の左上座標です。旧設定とエディターでは保持しません。
	pub position: Option<(i32, i32)>,
}

impl WindowSize {
	/// サイズを保存していない場合の初期値です。
	pub const INITIAL: Self = Self {
		width: 1120,
		height: 760,
		maximized: false,
		position: None,
	};

	//------------------------------------------------------------------------------
	/** 外寸を正の符号付き16ビットに限り、保存位置から右下を算出できる場合に真を返します。 */
	//------------------------------------------------------------------------------
	pub fn valid(self) -> bool {
		(1..=32767).contains(&self.width)
			&& (1..=32767).contains(&self.height)
			&& self.position.is_none_or(|(x, y)| {
				x.checked_add(self.width).is_some() && y.checked_add(self.height).is_some()
			})
	}
}

//------------------------------------------------------------------------------
/** 起動側で path の外寸、任意の位置と最大化状態を読みます。未作成時は初期値、不正時は元を残してエラーを返します。 */
//------------------------------------------------------------------------------
pub(super) fn load_window(path: &Path) -> io::Result<WindowSize> {
	// 前回の記録がなければ初期寸法で開く
	let Some(file) = open_settings(path)? else {
		return Ok(WindowSize::INITIAL);
	};
	let mut text = String::new();
	file.take(128).read_to_string(&mut text)?;
	let invalid = || io::Error::new(io::ErrorKind::InvalidData, "ウィンドウ設定が不正です。");
	let mut lines = text.lines();
	// 過長な記録と未知の版を復元対象から外す
	let version = lines.next();
	// 旧形式は座標のない設定として読み込む。
	if text.len() >= 128 || !matches!(version, Some("version=1" | "version=2")) {
		return Err(invalid());
	}
	let mut field = |key: &str| {
		lines
			.next()
			.and_then(|line| line.strip_prefix(key))
			.ok_or_else(invalid)
	};
	let size = WindowSize {
		width: field("width=")?.parse().map_err(|_| invalid())?,
		height: field("height=")?.parse().map_err(|_| invalid())?,
		maximized: field("maximized=")?.parse().map_err(|_| invalid())?,
		// 左または上のモニターでは負の座標も有効。
		position: if version == Some("version=2") {
			Some((
				field("x=")?.parse().map_err(|_| invalid())?,
				field("y=")?.parse().map_err(|_| invalid())?,
			))
		} else {
			None
		},
	};
	// 余分な行も含めて記録全体を検証する
	if !size.valid() || lines.next().is_some() {
		return Err(invalid());
	}
	Ok(size)
}

//------------------------------------------------------------------------------
/** 起動側で終了時の size を位置の有無に応じて新旧形式で path に保存します。範囲外や既存設定の読取・置換失敗時は元の設定を残します。 */
//------------------------------------------------------------------------------
pub(super) fn save_window(path: &Path, size: WindowSize) -> io::Result<()> {
	// 復元範囲を外れる寸法の永続化を防ぐ
	if !size.valid() {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	replace(path, load_window, |file| {
		// 座標がないエディター用の設定は従来形式に保つ。
		let version = if size.position.is_some() { 2 } else { 1 };
		writeln!(
			file,
			"version={version}\nwidth={}\nheight={}\nmaximized={}",
			size.width, size.height, size.maximized
		)?;
		// 通常時の位置を左右、上下とも一緒に記録する。
		if let Some((x, y)) = size.position {
			writeln!(file, "x={x}\ny={y}")?;
		}
		Ok(())
	})
}

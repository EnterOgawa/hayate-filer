//------------------------------------------------------------------------------
/*!
 * - ファイル: worksets.rs
 * - 概要: 名前付きのペイン配置とロック済みタブをまとめて保存・復元します。
 * - バージョン: 01.01.00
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

mod selection;

pub(crate) use selection::Selection;

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use crate::settings::{self, LockedTab, TAB_LIMIT};

// 作業セットの識別子と版 1
const HEADER: [u8; 8] = *b"HFSETS\x01\x00";
// 長いパスの繰り返しによる過大な確保を防ぐファイル全体の上限
const MAX_BYTES: u64 = 64 * 1024 * 1024;
// 版 1 で扱えるペイン数と名前の UTF-16 コード単位数
const PANES: usize = 3;
const MAX_NAME_UNITS: usize = 64;

/// 一覧に登録できる作業セットの最大件数です。
pub(crate) const MAX_SETS: usize = 100;

/// 起動スレッドで読み取った作業セットと、配置から独立した選択状態です。
pub(crate) struct Catalog {
	/// 作業セット本体の保存先です。
	pub path: PathBuf,
	/// 登録順の作業セットです。
	pub items: Vec<Workset>,
	/// 選択名だけを読み込めなかった場合は、その保存先だけを保護します。
	pub selection: Option<Selection>,
}

//------------------------------------------------------------------------------
/**
 * 起動スレッドで path の作業セット一覧と同じフォルダの選択名を読み取ります。
 * 本体が不正な場合はエラーを返します。選択名が不正な場合も本体は利用できます。
 * 選択ファイルが存在しない従来の設定では、コンボボックスを未選択のままにします。
 */
//------------------------------------------------------------------------------
pub(crate) fn open(path: PathBuf) -> io::Result<Catalog> {
	let items = load(&path)?;
	let selection = Selection::load(path.with_file_name("workset-selection.ini")).ok();
	Ok(Catalog {
		path,
		items,
		selection,
	})
}

/// 画面から登録した時点の配置と復元するロック済みタブです。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Workset {
	/// 前後に空白を含まない一意の表示名です。
	pub name: String,
	/// 表示するペイン数です。
	pub count: usize,
	/// 左右分割なら真、上下分割なら偽です。
	pub columns: bool,
	/// ツリーの幅です。単位はピクセルです。
	pub tree_width: i32,
	/// 分割方向の各面の寸法です。単位はピクセルで、非表示の面は 0 です。
	pub sizes: [i32; PANES],
	/// 先頭を 0 とする操作対象の表示ペイン番号です。
	pub active: usize,
	/// 面ごとにロック済みタブだけを数えた選択位置です。先頭または空なら 0 です。
	pub selected: [usize; PANES],
	/// 非表示の面を含む全ペインのロック済みタブです。
	pub tabs: Vec<LockedTab>,
}

//------------------------------------------------------------------------------
/**
 * 登録時と復元時に共通の名前の条件を検査します。
 *
 * # Arguments
 *
 * - `name`: 前後の空白を除いた候補です。ほかの名前との重複は一覧単位で検査します。
 *
 * # Returns
 *
 * 前後に空白がなく制御文字を含まない 1～64 UTF-16 コード単位の文字列なら真です。
 */
//------------------------------------------------------------------------------
pub(crate) fn valid_name(name: &str) -> bool {
	!name.is_empty()
		&& name == name.trim()
		&& name.encode_utf16().count() <= MAX_NAME_UNITS
		&& !name.chars().any(char::is_control)
}

//------------------------------------------------------------------------------
/**
 * 画面と保存形式の両方で表現できる配置、選択位置、タブかどうかを検査します。
 *
 * # Arguments
 *
 * - `sets`: 登録順の作業セットです。格納したパスにはアクセスしません。
 *
 * # Returns
 *
 * 名前が大文字・小文字を区別せずに一意で、全件を矛盾なく復元できれば真です。
 */
//------------------------------------------------------------------------------
fn valid_sets(sets: &[Workset]) -> bool {
	// 上限を超えた入力では名前の照合用領域も確保しない
	if sets.len() > MAX_SETS {
		return false;
	}
	let mut names = HashSet::with_capacity(sets.len());
	// 一つでも復元できない項目があれば一覧全体の置換を止める
	for set in sets {
		// 面数を確認してから表示面と非表示面の寸法を分けて調べる
		if !valid_name(&set.name)
			|| !names.insert(set.name.to_lowercase())
			|| !(1..=PANES).contains(&set.count)
			|| set.active >= set.count
			|| u16::try_from(set.tree_width).is_err()
			|| set.sizes[..set.count]
				.iter()
				.any(|&size| !(1..=i32::from(u16::MAX)).contains(&size))
			|| set.sizes[set.count..].iter().any(|&size| size != 0)
		{
			return false;
		}
		let mut used = [[false; TAB_LIMIT]; PANES];
		let mut counts = [0; PANES];
		// 飛び番を許可し、ロック済みタブだけを面別に数える
		for tab in &set.tabs {
			// 重複位置への復元や相対パス、埋め込み NUL による別フォルダへの移動を防ぐ
			if tab.pane >= PANES
				|| tab.position >= TAB_LIMIT
				|| used[tab.pane][tab.position]
				|| !tab.path.is_absolute()
				|| tab.path.as_os_str().encode_wide().any(|unit| unit == 0)
			{
				return false;
			}
			used[tab.pane][tab.position] = true;
			counts[tab.pane] += 1;
		}
		// ロックがない面だけは復元時の開始タブを選択できる
		if set
			.selected
			.iter()
			.zip(counts)
			.any(|(&index, count)| index >= count.max(1))
		{
			return false;
		}
	}
	true
}

//------------------------------------------------------------------------------
/**
 * 版 1 の作業セットを読み込みます。
 *
 * # Arguments
 *
 * - `path`: 作業セットの保存先です。記録されたフォルダへの接続は行いません。
 *
 * # Returns
 *
 * 未作成時は空の一覧、それ以外は登録順の一覧を返します。タブは面番号と位置の昇順です。
 *
 * # Errors
 *
 * 未知の版、範囲外の値、欠損、余分なデータ、読み取り失敗時は元のファイルを残し、
 * 途中まで復元した結果を破棄します。
 */
//------------------------------------------------------------------------------
pub(crate) fn load(path: &Path) -> io::Result<Vec<Workset>> {
	// 未作成の場合だけ空の一覧として登録を許可する
	let Some(file) = settings::open_settings(path)? else {
		return Ok(Vec::new());
	};
	let invalid = || io::Error::new(io::ErrorKind::InvalidData, "作業セットが不正です。");
	// 読み込み中の追記も含め、上限を超えた入力は完全な設定と見なさない
	if file.metadata()?.len() > MAX_BYTES {
		return Err(invalid());
	}
	let mut reader = BufReader::new(file).take(MAX_BYTES + 1);
	let mut header = [0; HEADER.len()];
	reader.read_exact(&mut header)?;
	// 未知の版を現行版として解釈しない
	if header != HEADER {
		return Err(invalid());
	}
	let mut word = || -> io::Result<u16> {
		let mut bytes = [0; 2];
		reader.read_exact(&mut bytes)?;
		Ok(u16::from_le_bytes(bytes))
	};
	let total = usize::from(word()?);
	// 不正な外部入力に基づく領域確保を防ぐ
	if total > MAX_SETS {
		return Err(invalid());
	}
	let mut sets = Vec::with_capacity(total);
	// 記録順に一件ずつ読み、切り詰めや範囲外の件数で中断する
	for _ in 0..total {
		let length = usize::from(word()?);
		// 表示名は UTF-16 として正しく解釈できるものだけを許す
		if !(1..=MAX_NAME_UNITS).contains(&length) {
			return Err(invalid());
		}
		let units = (0..length)
			.map(|_| word())
			.collect::<io::Result<Vec<_>>>()?;
		let name = String::from_utf16(&units).map_err(|_| invalid())?;
		let count = usize::from(word()?);
		// 未知の分割方向を真に丸めず、復元を止める
		let columns = match word()? {
			0 => false,
			1 => true,
			_ => return Err(invalid()),
		};
		let tree_width = i32::from(word()?);
		let sizes = [i32::from(word()?), i32::from(word()?), i32::from(word()?)];
		let active = usize::from(word()?);
		let selected = [
			usize::from(word()?),
			usize::from(word()?),
			usize::from(word()?),
		];
		let tab_count = usize::from(word()?);
		// 非表示面を含む全ペインの合計を上限とする
		if tab_count > PANES * TAB_LIMIT {
			return Err(invalid());
		}
		let mut tabs = Vec::with_capacity(tab_count);
		// パスは孤立サロゲートを置換しないよう Windows のワイド文字のまま復元する
		for _ in 0..tab_count {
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
		tabs.sort_unstable_by_key(|tab| (tab.pane, tab.position));
		sets.push(Workset {
			name,
			count,
			columns,
			tree_width,
			sizes,
			active,
			selected,
			tabs,
		});
	}
	// 末尾に未解釈の情報がある場合も上書きから保護する
	if reader.limit() == 0 || !reader.fill_buf()?.is_empty() || !valid_sets(&sets) {
		return Err(invalid());
	}
	Ok(sets)
}

//------------------------------------------------------------------------------
/**
 * 名前と配置、ロック済みタブを同一ディレクトリの一時ファイル経由で保存します。
 *
 * # Arguments
 *
 * - `path`: 作業セットの保存先です。親ディレクトリがなければ作成します。
 * - `sets`: 登録順の一覧です。空の場合は全件の削除を記録します。
 *
 * # Returns
 *
 * 全件の書き込みと元ファイルの検証、置換が完了した場合に成功します。
 *
 * # Errors
 *
 * 入力不正、既存ファイルの異常、一時ファイルの競合、入出力失敗時は元の設定を維持し、
 * 自分の一時ファイルだけを削除します。削除の失敗もエラーに含めます。
 */
//------------------------------------------------------------------------------
pub(crate) fn save(path: &Path, sets: &[Workset]) -> io::Result<()> {
	// 不正な名前や配置では一時ファイルを作らない
	if !valid_sets(sets) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	settings::replace(path, load, |file| {
		file.write_all(&HEADER)?;
		// 件数・寸法・添字・名前長は一覧の検査済みで u16 に収まる
		file.write_all(&(sets.len() as u16).to_le_bytes())?;
		// 作業セットとタブは登録順で格納し、書き込みに失敗した時点で中止する
		for set in sets {
			let name = set.name.encode_utf16();
			let layout = [
				set.count as u16,
				u16::from(set.columns),
				set.tree_width as u16,
				set.sizes[0] as u16,
				set.sizes[1] as u16,
				set.sizes[2] as u16,
				set.active as u16,
				set.selected[0] as u16,
				set.selected[1] as u16,
				set.selected[2] as u16,
				set.tabs.len() as u16,
			];
			// 名前の長さ、名前、固定長の配置を読込順に書く
			for word in std::iter::once(name.clone().count() as u16)
				.chain(name)
				.chain(layout)
			{
				file.write_all(&word.to_le_bytes())?;
			}
			// 位置とパスを一件ずつ書き、表現できない長さを検出したら置換を中止する
			for tab in &set.tabs {
				let units: Vec<_> = tab
					.path
					.as_os_str()
					.encode_wide()
					.take(usize::from(u16::MAX) + 1)
					.collect();
				let length = u16::try_from(units.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
				// パスの各コード単位も位置と同じバイト順で記録する
				for word in [tab.pane as u16, tab.position as u16, length]
					.into_iter()
					.chain(units)
				{
					file.write_all(&word.to_le_bytes())?;
				}
			}
			// 読み込めない大きさのファイルを確定しない
			if file.stream_position()? > MAX_BYTES {
				return Err(io::ErrorKind::InvalidInput.into());
			}
		}
		Ok(())
	})
}

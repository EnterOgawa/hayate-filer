//------------------------------------------------------------------------------
/*!
 * - ファイル: favorites.rs
 * - 概要: お気に入りの階層と表示順を管理し、登録情報だけを保存・復元します。
 * - バージョン: 01.03.00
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

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf, Prefix};

use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;

use crate::settings;

// 版 1 の識別子、グループ込みの件数、最上位を含めた階層数の上限
const HEADER: [u8; 8] = *b"HFFAVS\x01\x00";
// 版 2 は件数の直後に最後の追加先グループの位置を格納する。
const WITH_GROUP: [u8; 8] = *b"HFFAVS\x02\x00";
const MAX_ITEMS: usize = 1000;
const MAX_LEVELS: usize = 16;
// 文字列の長さは UTF-16 コード単位。全項目が上限でも 64 MiB 以内に収まる
const MAX_NAME_UNITS: usize = 255;
const MAX_PATH_UNITS: usize = 32_767;
const MAX_BYTES: u64 = 64 * 1024 * 1024;

/// メニューの一項目です。先行する一段浅いグループのうち最後のものが親です。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
	/// 最後のフォルダ追加先です。改名・移動時も同じグループに追従します。
	last_group: bool,
	/// 最上位を 0 とする深さです。
	depth: usize,
	/// 同じ親の下で一意の表示名です。
	name: String,
	/// 登録した絶対パスです。グループの場合はありません。
	path: Option<PathBuf>,
}

/// 親の直後にその子孫を並べた深さ優先順のお気に入りです。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Favorites {
	/// 編集前の添字は、移動・挿入・削除後には引き継ぎません。
	entries: Vec<Entry>,
}

//------------------------------------------------------------------------------
/** 設定の保存先を返します。LOCALAPPDATA が未設定または相対パスの場合は失敗します。 */
//------------------------------------------------------------------------------
fn settings_path() -> io::Result<PathBuf> {
	std::env::var_os("LOCALAPPDATA")
		.map(PathBuf::from)
		.filter(|base| base.is_absolute())
		.map(|base| base.join("HayateFiler").join("favorites.dat"))
		.ok_or_else(|| io::ErrorKind::NotFound.into())
}

//------------------------------------------------------------------------------
/**
 * 表示名 name と任意の登録先 path を登録時・復元時の共通条件で検査します。
 * 表示名の前後に空白がなく、各欄が上限内で、パスが空欄のグループまたは絶対パスなら真です。
 * 未接続の共有も保持できるよう、存在やアクセス権の照会を行いません。
 */
//------------------------------------------------------------------------------
fn valid_fields(name: &str, path: Option<&Path>) -> bool {
	// 制御文字によるメニューの改行やショートカット欄への混入を防ぐ
	if name.is_empty()
		|| name != name.trim()
		|| name.encode_utf16().count() > MAX_NAME_UNITS
		|| name.chars().any(char::is_control)
	{
		return false;
	}
	// グループは表示名だけを持つ
	let Some(path) = path else {
		return true;
	};
	// ネットワークの共有名も含め、フォルダ名の禁止文字と埋め込み NUL を検出する
	let valid_part = |name: &OsStr| {
		!name.is_empty()
			&& !name.as_encoded_bytes().iter().any(|byte| {
				matches!(
					byte,
					0..=31 | b':' | b'<' | b'>' | b'"' | b'|' | b'?' | b'*'
				)
			})
	};
	path.is_absolute()
		&& path.as_os_str().encode_wide().count() <= MAX_PATH_UNITS
		// ドライブ名や長いパスの接頭辞を通常のフォルダ名と区別する
		&& path.components().all(|part| match part {
			Component::Prefix(prefix) => match prefix.kind() {
				Prefix::Disk(_) | Prefix::VerbatimDisk(_) => true,
				Prefix::UNC(host, share) | Prefix::VerbatimUNC(host, share) => {
					valid_part(host) && valid_part(share)
				}
				Prefix::DeviceNS(_) => false,
				Prefix::Verbatim(volume) => valid_part(volume),
			},
			Component::Normal(name) => valid_part(name),
			Component::RootDir | Component::ParentDir | Component::CurDir => true,
		})
}

#[expect(
	clippy::tabs_in_doc_comments,
	reason = "規約第8章のブロック形式の関数契約に rustfmt がタブを挿入するため"
)]
impl Favorites {
	//------------------------------------------------------------------------------
	/** 前回の追加先の現在位置を返します。未登録、最上位への追加、グループ削除後は None を返します。 */
	//------------------------------------------------------------------------------
	pub(crate) fn last_group(&self) -> Option<usize> {
		self.entries.iter().position(|item| item.last_group)
	}

	//------------------------------------------------------------------------------
	/** グループを含む全登録件数を返します。 */
	//------------------------------------------------------------------------------
	pub(crate) fn len(&self) -> usize {
		self.entries.len()
	}

	//------------------------------------------------------------------------------
	/** 深さ優先順の index にある表示名を借用し、範囲外なら空文字列を返します。 */
	//------------------------------------------------------------------------------
	pub(crate) fn name(&self, index: usize) -> &str {
		self.entries.get(index).map_or("", |item| &item.name)
	}

	//------------------------------------------------------------------------------
	/** index の登録先を借用し、グループまたは範囲外なら None を返します。 */
	//------------------------------------------------------------------------------
	pub(crate) fn path(&self, index: usize) -> Option<&Path> {
		self.entries.get(index)?.path.as_deref()
	}

	//------------------------------------------------------------------------------
	/** index の深さを返します。最上位または範囲外は 0 です。 */
	//------------------------------------------------------------------------------
	pub(crate) fn depth(&self, index: usize) -> usize {
		self.entries.get(index).map_or(0, |item| item.depth)
	}

	//------------------------------------------------------------------------------
	/** index の親グループの位置を返します。最上位または範囲外なら None です。 */
	//------------------------------------------------------------------------------
	pub(crate) fn parent(&self, index: usize) -> Option<usize> {
		let depth = self.entries.get(index)?.depth.checked_sub(1)?;
		self.entries[..index]
			.iter()
			.rposition(|item| item.depth == depth)
	}

	//------------------------------------------------------------------------------
	/** 有効な index を根とする部分木の直後の位置を返します。末尾では件数を返します。 */
	//------------------------------------------------------------------------------
	pub(crate) fn subtree_end(&self, index: usize) -> usize {
		let depth = self.entries[index].depth;
		(index + 1..self.len())
			.find(|&next| self.entries[next].depth <= depth)
			.unwrap_or(self.len())
	}

	//------------------------------------------------------------------------------
	/**
	 * 連続した start 以上 end 未満の部分木を、その外側の境界 destination へ移します。
	 * すべての位置は移動前のものです。子孫の並びを保ち、移動後の先頭位置を返します。
	 */
	//------------------------------------------------------------------------------
	fn relocate(&mut self, start: usize, end: usize, destination: usize) -> usize {
		// 直前のグループへ入れる場合は位置が変わらず、部分木の長さ分の回転になる
		if destination <= start {
			self.entries[destination..end].rotate_right(end - start);
			destination
		} else {
			self.entries[start..destination].rotate_left(end - start);
			destination - (end - start)
		}
	}

	//------------------------------------------------------------------------------
	/**
	 * 一件を追加・編集し、移動時には子孫を含めて新しい親の末尾へ移します。
	 *
	 * # Arguments
	 *
	 * - edit は変更前の対象位置です。None なら追加します。
	 * - parent は変更前の親候補の位置です。None なら最上位に置きます。
	 * - name は表示名です。前後の空白を除いて所有します。
	 * - path は登録先の絶対パスです。None はグループを表します。
	 *
	 * # Returns
	 *
	 * フォルダ新規追加時のみ次回の追加先を記憶し、変更後の位置を返します。同一の親の下で編集した場合、元の位置を保ちます。
	 *
	 * # Errors
	 *
	 * 同じ親の下での名前の重複は AlreadyExists、範囲外、入力不正、循環、上限超過は
	 * InvalidInput を返します。いずれも編集前の状態を保ちます。
	 */
	//------------------------------------------------------------------------------
	pub(crate) fn put(
		&mut self,
		edit: Option<usize>,
		parent: Option<usize>,
		name: &str,
		path: Option<&Path>,
	) -> io::Result<usize> {
		self.put_at(edit, parent, name, path, None)
	}

	//------------------------------------------------------------------------------
	/** put と同じ登録内容に加え、フォルダ移動時だけ変更前の挿入境界 gap を指定できます。親の直下以外は変更せず拒否し、成功時は移動後の位置を返します。 */
	//------------------------------------------------------------------------------
	pub(crate) fn put_at(
		&mut self,
		edit: Option<usize>,
		parent: Option<usize>,
		name: &str,
		path: Option<&Path>,
		gap: Option<usize>,
	) -> io::Result<usize> {
		let name = name.trim();
		// 操作前の位置を検証し、フォルダを親とした登録や上限を超える追加を防ぐ
		if edit.is_some_and(|index| index >= self.len())
			|| (edit.is_none() && self.len() >= MAX_ITEMS)
			|| parent.is_some_and(|index| index >= self.len() || self.path(index).is_some())
			|| !valid_fields(name, path)
		{
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let depth = parent.map_or(0, |index| self.depth(index) + 1);
		// 最深部のグループには子を追加できない
		if depth >= MAX_LEVELS {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let first = parent.map_or(0, |index| index + 1);
		let destination = parent.map_or(self.len(), |index| self.subtree_end(index));
		let folded = name.to_lowercase();
		// 親の直下にある自分以外の項目だけで名前の一意性を確認する
		if (first..destination).any(|index| {
			Some(index) != edit
				&& self.depth(index) == depth
				&& self.name(index).to_lowercase() == folded
		}) {
			return Err(io::ErrorKind::AlreadyExists.into());
		}
		// 挿入先と移動対象を変更前の一覧で検証する
		if let Some(at) = gap
			&& (edit.is_none_or(|i| self.path(i).is_none())
				|| path.is_none()
				|| !(first..=destination).contains(&at)
				|| (at < destination && self.depth(at) != depth))
		{
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let item = Entry {
			last_group: path.is_none() && edit.is_some_and(|i| self.entries[i].last_group),
			depth,
			name: name.to_owned(),
			path: path.map(Path::to_owned),
		};
		// 追加時は親の最後の子孫の直後に挿入する
		let Some(index) = edit else {
			// 入力検証後にだけ更新し、挿入で添字が変化してもグループと一緒に保持する。
			if path.is_some() {
				// 直近の登録先だけに印を残す
				for (i, entry) in self.entries.iter_mut().enumerate() {
					entry.last_group = parent == Some(i);
				}
			}
			self.entries.insert(destination, item);
			return Ok(destination);
		};
		let end = self.subtree_end(index);
		let previous_depth = self.depth(index);
		// 循環、子を持つグループのフォルダ化、移動で子孫が上限を超える場合を拒否する
		if parent.is_some_and(|target| (index..end).contains(&target))
			|| (path.is_some() && end > index + 1)
			|| self.entries[index + 1..end]
				.iter()
				.any(|child| depth + (child.depth - previous_depth) >= MAX_LEVELS)
		{
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let same_parent = self.parent(index) == parent;
		self.entries[index] = item;
		// 改名や登録先の変更だけでは並びを変えない
		if same_parent && gap.is_none() {
			return Ok(index);
		}
		// 先に全件の深さを検証済みなので、子孫の相対位置を保ったまま一括で更新できる
		for child in &mut self.entries[index + 1..end] {
			child.depth = depth + (child.depth - previous_depth);
		}
		Ok(self.relocate(index, end, gap.unwrap_or(destination)))
	}

	//------------------------------------------------------------------------------
	/**
	 * index の項目を子孫ごと、up が真なら直前、偽なら直後の兄弟と入れ替えます。
	 * 新しい位置を返し、範囲外または隣の兄弟がない場合は位置と内容を保ちます。
	 */
	//------------------------------------------------------------------------------
	pub(crate) fn shift(&mut self, index: usize, up: bool) -> usize {
		// 対象がない場合に別の行を動かさない
		let Some(item) = self.entries.get(index) else {
			return index;
		};
		let depth = item.depth;
		let end = self.subtree_end(index);
		// 上へは前の兄弟の先頭、下へは次の兄弟の部分木の直後を移動先にする
		if up {
			// 親に先に到達した場合は先頭の兄弟なので移動しない
			if let Some(previous) = self.entries[..index]
				.iter()
				.rposition(|item| item.depth <= depth)
				&& self.depth(previous) == depth
			{
				return self.relocate(index, end, previous);
			}
		// 末尾や親の境界を越えて次のグループへ移さない
		} else if end < self.len() && self.depth(end) == depth {
			return self.relocate(index, end, self.subtree_end(end));
		}
		index
	}

	//------------------------------------------------------------------------------
	/** index とその子孫の登録だけを取り除きます。範囲外なら何も変更しません。 */
	//------------------------------------------------------------------------------
	pub(crate) fn remove(&mut self, index: usize) {
		// 実フォルダへの操作を行わず、連続する登録だけを除去する
		if index < self.len() {
			let end = self.subtree_end(index);
			self.entries.drain(index..end);
		}
	}

	//------------------------------------------------------------------------------
	/**
	 * ワーカーでお気に入りを読み込み、未作成なら空の一覧を返します。
	 * 保存先の取得、読み込み、形式の検証に失敗した場合は元の設定を保持し、エラーを返します。
	 */
	//------------------------------------------------------------------------------
	pub(crate) fn load() -> io::Result<Self> {
		Self::load_from(&settings_path()?)
	}

	//------------------------------------------------------------------------------
	/**
	 * 指定した file の全項目と版2の追加先を検証して復元します。版1の追加先は最上位です。未作成なら空の一覧を返します。
	 * 未知の版、階層や内容の不整合、読み込み失敗時に途中の結果を返さず、設定を変更しません。
	 */
	//------------------------------------------------------------------------------
	pub(crate) fn load_from(file: &Path) -> io::Result<Self> {
		// 未作成時だけ初回登録を許す
		let Some(file) = settings::open_settings(file)? else {
			return Ok(Self::default());
		};
		let invalid = || io::Error::from(io::ErrorKind::InvalidData);
		// 件数や文字列長を読む前にファイル全体の上限を検査する
		if file.metadata()?.len() > MAX_BYTES {
			return Err(invalid());
		}
		let mut reader = BufReader::new(file);
		let mut header = [0; HEADER.len()];
		reader.read_exact(&mut header)?;
		// 未知の版を解釈して上書きしない
		if header != HEADER && header != WITH_GROUP {
			return Err(invalid());
		}
		let mut word = || -> io::Result<u16> {
			let mut bytes = [0; 2];
			reader.read_exact(&mut bytes)?;
			Ok(u16::from_le_bytes(bytes))
		};
		let count = usize::from(word()?);
		// 読み込んだ件数を領域確保に使う前に上限を検査する
		if count > MAX_ITEMS {
			return Err(invalid());
		}
		// 旧形式では登録先の番号を読み飛ばさないようにする
		let last_group = if header == WITH_GROUP {
			let index = usize::from(word()?);
			// 一覧外を指す登録先を拒否する
			if index >= count {
				return Err(invalid());
			}
			Some(index)
		} else {
			None
		};
		let mut entries = Vec::with_capacity(count);
		let mut groups = Vec::new();
		let mut names = HashSet::with_capacity(count);
		// 先行するグループだけを祖先候補に残し、各項目の親と名前を順に検証する
		for index in 0..count {
			let depth = usize::from(word()?);
			let name_len = usize::from(word()?);
			let path_len = usize::from(word()?);
			// 階層の飛び越しや、フォルダを親とする不正な並びも検出する
			if depth >= MAX_LEVELS
				|| depth > groups.len()
				|| !(1..=MAX_NAME_UNITS).contains(&name_len)
				|| path_len > MAX_PATH_UNITS
			{
				return Err(invalid());
			}
			groups.truncate(depth);
			let units = (0..name_len)
				.map(|_| word())
				.collect::<io::Result<Vec<_>>>()?;
			let name = String::from_utf16(&units).map_err(|_| invalid())?;
			let units = (0..path_len)
				.map(|_| word())
				.collect::<io::Result<Vec<_>>>()?;
			let path = (path_len != 0).then(|| PathBuf::from(OsString::from_wide(&units)));
			// 登録時と同じ条件を課し、パス中の孤立サロゲートは置換せずに保持する
			if !valid_fields(&name, path.as_deref())
				|| !names.insert((groups.last().copied(), name.to_lowercase()))
			{
				return Err(invalid());
			}
			// グループだけが後続項目の親になれる
			if path.is_none() {
				groups.push(index);
			}
			let last_group = last_group == Some(index);
			// 個別パスをグループとして復元しない
			if last_group && path.is_some() {
				return Err(invalid());
			}
			entries.push(Entry {
				last_group,
				depth,
				name,
				path,
			});
		}
		// 件数より後ろの未解釈データを破棄して保存しない
		if !reader.fill_buf()?.is_empty() {
			return Err(invalid());
		}
		Ok(Self { entries })
	}

	//------------------------------------------------------------------------------
	/**
	 * ワーカーで、編集前の previous と保存先が一致する場合だけ現在の一覧を保存します。
	 * 保存先の取得、排他、読み書き、置換の失敗や他画面の更新時は元の設定を維持して失敗します。
	 */
	//------------------------------------------------------------------------------
	pub(crate) fn save(&self, previous: &Self) -> io::Result<()> {
		self.save_to(&settings_path()?, previous)
	}

	//------------------------------------------------------------------------------
	/**
	 * 保存先 file を排他し、previous と照合してから同じフォルダの一時ファイル経由で置換します。
	 * 失敗時は自分で作成した一時ファイルだけを回収し、削除失敗もエラーとして返します。
	 * 排他用ファイルはハンドルを閉じる際に OS が削除します。作成した親フォルダは残ります。
	 */
	//------------------------------------------------------------------------------
	fn save_to(&self, file: &Path, previous: &Self) -> io::Result<()> {
		fs::create_dir_all(file.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
		let _lock = File::options()
			.write(true)
			.create_new(true)
			.share_mode(0)
			.custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
			.open(file.with_added_extension("lock"))?;
		// 他の画面で確定した変更を古い一覧で置き換えない
		if &Self::load_from(file)? != previous {
			return Err(io::ErrorKind::AlreadyExists.into());
		}
		settings::replace(file, Self::load_from, |writer| {
			let group = self.last_group();
			// 登録先の情報があるときだけ拡張形式を使う
			writer.write_all(if group.is_some() {
				&WITH_GROUP
			} else {
				&HEADER
			})?;
			// 件数、深さ、文字列長はいずれも登録・復元時に u16 内の上限で検証済み
			writer.write_all(&(self.len() as u16).to_le_bytes())?;
			// 拡張形式にだけ対象番号を付加する
			if let Some(index) = group {
				writer.write_all(&(index as u16).to_le_bytes())?;
			}
			// 親の直後に子孫が続く順で文字列の長さと本体を格納する
			for item in &self.entries {
				let path = item.path.as_deref().map_or(OsStr::new(""), Path::as_os_str);
				let fields = [
					item.depth as u16,
					item.name.encode_utf16().count() as u16,
					path.encode_wide().count() as u16,
				];
				// 名称と OS パスを同じバイト順で保存し、最初の書き込み失敗で中断する
				for word in fields
					.into_iter()
					.chain(item.name.encode_utf16())
					.chain(path.encode_wide())
				{
					writer.write_all(&word.to_le_bytes())?;
				}
			}
			Ok(())
		})
	}
}

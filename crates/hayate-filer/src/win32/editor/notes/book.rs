//------------------------------------------------------------------------------
/*!
 * - ファイル: book.rs
 * - 概要: 同期フォルダの候補・個人設定とノートの構成をワーカーで管理
 * - バージョン: 01.03.00
 * - 作成日: 2026/12/25
 * - 制作者: Shunji Ogawa
 * - 著作権: Copyright (c) 2026 EnterSystem CO.,LTD.
 *
 * ライセンス:
 * SPDX-License-Identifier: Apache-2.0
 * 本ファイルには Apache License, Version 2.0 が適用されます。
 * <https://www.apache.org/licenses/LICENSE-2.0>
 *
 * 会社名: EnterSystem
 */
//------------------------------------------------------------------------------

use crate::win32::rename::valid_name;
use std::{
	env,
	fs::{self, File},
	io::{self, Read, Write},
	path::{Path, PathBuf},
	sync::mpsc::{self, Receiver},
};
use windows_sys::Win32::Storage::FileSystem as win;

pub(super) const PROVIDERS: [&str; 3] = ["OneDrive", "Google Drive", "Dropbox"];
/// ノート直下の削除済み項目を保持する専用フォルダです
pub(super) const TRASH: &str = ".HayateNotesTrash";
//------------------------------------------------------------------------------
/** 管理用のフォルダ名との衝突を防ぎます */
//------------------------------------------------------------------------------
pub(super) fn reserved(name: &str) -> bool {
	name.eq_ignore_ascii_case(ORDER)
		|| name.eq_ignore_ascii_case(TRASH)
		|| name.eq_ignore_ascii_case(super::picture::ASSETS)
}
const MARKER: &str = "HayateNotes.ini";
const FORMAT: &str = "HayateNotes=1\n";

/// 同期フォルダ外の端末設定です
#[derive(Clone)]
pub(super) struct Profile {
	/// サービスの表示番号です
	pub provider: usize,
	/// この端末でのノートの絶対パスです
	pub root: PathBuf,
	/// 表示専用の名前です
	pub user: String,
	/// 選択された利用者の色です
	pub color: usize,
	/// 端末の表示名です
	pub device: String,
}

/// 設定画面に渡す同期先候補と前回の選択です
pub(super) struct Setup {
	/// サービスごとの候補です
	pub roots: [Vec<PathBuf>; 3],
	/// 前回確定した設定です
	pub last: Option<Profile>,
}

/// 画面に渡すノートのスナップショットです
pub(super) struct Book {
	/// 現在の設定です
	pub profile: Profile,
	/// 親を先に並べたページまたはフォルダです
	pub rows: Vec<(PathBuf, bool)>,
	/// 最初に表示するページです
	pub page: PathBuf,
}

/// 表示順を記録する管理ファイルです
const ORDER: &str = ".HayateNotesOrder.ini";

//------------------------------------------------------------------------------
/** 順序ファイルの有無と形式を検査し、他形式のファイルへの上書きを防ぎます */
//------------------------------------------------------------------------------
fn load_order(path: &Path) -> io::Result<Option<String>> {
	match fs::symlink_metadata(path) {
		Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
		Ok(meta) if meta.is_file() && meta.len() <= 16 * 1024 * 1024 => (),
		_ => return Err(invalid("並び順ファイルを確認してください。")),
	}
	let text = fs::read_to_string(path)?;
	if text.lines().next() != Some("HayateNotesOrder=1") {
		return Err(invalid("並び順の形式を確認してください。"));
	}
	Ok(Some(text))
}

//------------------------------------------------------------------------------
/** 手動順の設定後は改名なども反映します。失敗時は従来の順序ファイルを保持します */
//------------------------------------------------------------------------------
pub(super) fn save_order(book: &Book, manual: bool) -> io::Result<()> {
	let root = &book.profile.root;
	let path = root.join(ORDER);
	if !manual && load_order(&path)?.is_none() {
		return Ok(());
	}
	crate::settings::replace(&path, load_order, |out| {
		writeln!(out, "HayateNotesOrder=1")?;
		let mut size = 19;
		for (p, _) in &book.rows {
			let relative = p
				.strip_prefix(root)
				.ok()
				.and_then(Path::to_str)
				.ok_or(io::ErrorKind::InvalidData)?;
			size += relative.len() + 1;
			if size > 16 * 1024 * 1024 || relative.contains(['\r', '\n']) {
				return Err(invalid("並び順を保存できません。"));
			}
			writeln!(out, "{relative}")?;
		}
		Ok(())
	})
}

//------------------------------------------------------------------------------
/** 一度だけ結果を受け取る処理を起動します。起動失敗では画面側にエラーを返します */
//------------------------------------------------------------------------------
pub(super) fn start<T: Send + 'static>(
	work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<Receiver<io::Result<T>>> {
	let (tx, rx) = mpsc::sync_channel(1);
	std::thread::Builder::new()
		.name("hayate-notes".into())
		.spawn(move || {
			let _ = tx.send(work());
		})?;
	Ok(rx)
}

//------------------------------------------------------------------------------
/** 同期先や入力の誤りを表示可能なエラーに変換します */
//------------------------------------------------------------------------------
fn invalid(text: &str) -> io::Error {
	io::Error::new(io::ErrorKind::InvalidInput, text)
}

//------------------------------------------------------------------------------
/** 個人情報を共有フォルダへ保存しないように、端末設定の絶対パスを取得します */
//------------------------------------------------------------------------------
fn config() -> io::Result<PathBuf> {
	env::var_os("LOCALAPPDATA")
		.map(PathBuf::from)
		.filter(|p| p.is_absolute())
		.map(|p| p.join("HayateFiler/notes.ini"))
		.ok_or_else(|| invalid("端末設定の場所を取得できません。"))
}

//------------------------------------------------------------------------------
/** 保存済みの設定を検査します。未登録なら None、未知の書式ならエラーを返します */
//------------------------------------------------------------------------------
fn load(path: &Path) -> io::Result<Option<Profile>> {
	let Some(file) = crate::settings::open_settings(path)? else {
		return Ok(None);
	};
	let mut data = String::new();
	file.take(65537).read_to_string(&mut data)?;
	let bad = || invalid("端末の notes.ini を確認してください。");
	let fields: Vec<_> = data.lines().collect();
	let ["Notes1", service, root, user, color, device] = fields.as_slice() else {
		return Err(bad());
	};
	let profile = Profile {
		provider: service.parse().map_err(|_| bad())?,
		root: PathBuf::from(root),
		user: user.to_string(),
		color: color.parse().map_err(|_| bad())?,
		device: device.to_string(),
	};
	if data.len() > 65536
		|| profile.provider >= 3
		|| profile.color >= 5
		|| !profile.root.is_absolute()
	{
		return Err(bad());
	}
	Ok(Some(profile))
}

//------------------------------------------------------------------------------
/** 利用者の同期クライアントが公開する標準パスを調べます。未検出時は手動指定を許します */
//------------------------------------------------------------------------------
pub(super) fn detect() -> io::Result<Setup> {
	let last = load(&config()?)?;
	let mut roots: [Vec<PathBuf>; 3] = Default::default();
	let mut add = |i: usize, path: PathBuf| {
		if path.is_absolute() && path.is_dir() {
			let p = path.join("HayateNotes");
			if !roots[i].contains(&p) {
				roots[i].push(p)
			}
		}
	};
	for key in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
		if let Some(dir) = env::var_os(key) {
			add(0, dir.into())
		}
	}
	if let Some(home) = env::var_os("USERPROFILE").map(PathBuf::from) {
		add(0, home.join("OneDrive"));
		add(1, home.join("Google Drive"));
		add(2, home.join("Dropbox"));
		if let Ok(entries) = fs::read_dir(home) {
			for e in entries.flatten() {
				let n = e.file_name();
				let s = n.to_string_lossy();
				if s.starts_with("OneDrive - ") {
					add(0, e.path())
				}
				if s.starts_with("Dropbox (") {
					add(2, e.path())
				}
			}
		}
	}
	// SAFETY: ドライブ文字のビット列だけを取得する
	let drives = unsafe { win::GetLogicalDrives() };
	for i in 2..26 {
		if drives & (1 << i) == 0 {
			continue;
		}
		let letter = b'A' + i;
		let root = [u16::from(letter), 58, 92, 0];
		// SAFETY: 終端付きのルート名を照会中だけ借用し、ネットワークや光学ドライブは探索しない
		if unsafe { win::GetDriveTypeW(root.as_ptr()) } == 3 {
			for folder in ["My Drive", "マイドライブ"] {
				add(
					1,
					PathBuf::from(format!("{}:\\{folder}", char::from(letter))),
				);
			}
		}
	}
	if let Some(p) = &last {
		roots[p.provider].retain(|v| v != &p.root);
		roots[p.provider].insert(0, p.root.clone());
	}
	Ok(Setup { roots, last })
}

//------------------------------------------------------------------------------
/** 設定の確定時に新規専用フォルダを作るか既存ノートを開きます。既存本文は上書きしません */
//------------------------------------------------------------------------------
pub(super) fn connect(p: Profile, new: bool) -> io::Result<Book> {
	let config = config()?;
	let path = p
		.root
		.to_str()
		.ok_or_else(|| invalid("保存先の文字を確認してください。"))?;
	if !p.root.is_absolute()
		|| p.root.parent().is_none()
		|| [path, &p.user, &p.device]
			.iter()
			.any(|s| s.trim().is_empty() || s.contains(['\r', '\n', '\0']))
	{
		return Err(invalid(
			"保存先の絶対パス、表示名、端末名を確認してください。",
		));
	}
	if new {
		if !p.root.file_name().is_some_and(valid_name) {
			return Err(invalid("フォルダ名が無効です。"));
		}
		fs::create_dir(&p.root).map_err(|e| {
			if e.kind() == io::ErrorKind::AlreadyExists {
				invalid("同名のフォルダがあります。既存を開くか別名を指定してください。")
			} else {
				e
			}
		})?;
		let mut marker = File::create_new(p.root.join(MARKER))?;
		marker.write_all(FORMAT.as_bytes())?;
		marker.sync_all()?;
		File::create_new(p.root.join("最初のメモ.txt"))?.sync_all()?;
	}
	let book = scan(p.clone(), None)?;
	crate::settings::replace(&config, load, |out| {
		writeln!(
			out,
			"Notes1\n{}\n{}\n{}\n{}\n{}",
			p.provider, path, p.user, p.color, p.device
		)
	})?;
	Ok(book)
}

//------------------------------------------------------------------------------
/** 専用フォルダだけを調べます。追加時は同じ親の単一名だけを許し、既存項目を保護します */
//------------------------------------------------------------------------------
pub(super) fn scan(profile: Profile, add: Option<(PathBuf, String, bool)>) -> io::Result<Book> {
	let root = &profile.root;
	let mut marker = String::new();
	File::open(root.join(MARKER))
		.map_err(|_| {
			invalid("HayateNotes.ini のあるフォルダを選択し、同期状態を確認してください。")
		})?
		.take(64)
		.read_to_string(&mut marker)?;
	if marker != FORMAT {
		return Err(invalid("対応していないノート形式です。"));
	}
	let mut selected = None;
	if let Some((parent, name, folder)) = add {
		let leaf = if folder { name } else { format!("{name}.txt") };
		if reserved(&leaf)
			|| !valid_name(leaf.as_ref())
			|| !parent.canonicalize()?.starts_with(root.canonicalize()?)
		{
			return Err(invalid("作成先と名前を確認してください。"));
		}
		let path = parent.join(leaf);
		if folder {
			fs::create_dir(path)?
		} else {
			File::create_new(&path)?.sync_all()?;
			selected = Some(path)
		}
	}
	let mut rows = Vec::new();
	collect(root, &mut rows, 0)?;
	// 同期された順序は照合にだけ使用し、未登録の項目は同じ親の末尾に置く
	if let Ok(Some(text)) = load_order(&root.join(ORDER)) {
		let ranks: std::collections::HashMap<_, _> = text
			.lines()
			.skip(1)
			.enumerate()
			.map(|(i, p)| (Path::new(p), i))
			.collect();
		rows.sort_by_cached_key(|(p, _)| {
			(
				p.components().count(),
				p.strip_prefix(root)
					.ok()
					.and_then(|r| ranks.get(r))
					.copied()
					.unwrap_or(usize::MAX),
			)
		});
	}
	let page = selected
		.or_else(|| rows.iter().find(|(_, dir)| !*dir).map(|(p, _)| p.clone()))
		.ok_or_else(|| invalid("ページが見つかりません。同期を確認して再度開いてください。"))?;
	Ok(Book {
		profile,
		rows,
		page,
	})
}

//------------------------------------------------------------------------------
/** リンクを辿らず親から順に列挙します。過大な階層や件数は途中表示せず失敗にします */
//------------------------------------------------------------------------------
fn collect(dir: &Path, rows: &mut Vec<(PathBuf, bool)>, depth: usize) -> io::Result<()> {
	if depth > 48 {
		return Err(invalid("フォルダの階層が深すぎます。"));
	}
	let mut entries = Vec::new();
	for entry in fs::read_dir(dir)? {
		let entry = entry?;
		if depth == 0 && reserved(&entry.file_name().to_string_lossy()) {
			continue;
		}
		let kind = entry.file_type()?;
		let path = entry.path();
		if kind.is_dir()
			|| kind.is_file()
				&& path
					.extension()
					.is_some_and(|x| x.eq_ignore_ascii_case("txt"))
		{
			if entries.len() + rows.len() >= 10000 {
				return Err(invalid("ノートは 10,000 項目まで表示できます。"));
			}
			entries.push((!kind.is_dir(), path));
		}
	}
	entries.sort();
	for (file, path) in entries {
		if rows.len() >= 10000 {
			return Err(invalid("ノートの項目数が上限を超えました。"));
		}
		rows.push((path.clone(), !file));
		if !file {
			collect(&path, rows, depth + 1)?
		}
	}
	Ok(())
}

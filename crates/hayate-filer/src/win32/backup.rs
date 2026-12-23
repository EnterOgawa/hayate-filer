//------------------------------------------------------------------------------
/*!
 * - ファイル: backup.rs
 * - 概要: 表示・操作設定の一括書き出しと通常終了時の復元を管理します。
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

mod prompt;
mod secure;

use super::{Screen, ftp, status, toolbox, wide, workset_dialog};
use crate::{settings, shortcuts, zip_settings};
use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};
use std::{
	ffi::OsString,
	fs::{self, File},
	io::{self, Read, Write},
	os::windows::ffi::OsStringExt,
	path::{Path, PathBuf},
	sync::mpsc::{self, Receiver, TryRecvError},
};
use windows_sys::Win32::UI::Controls::Dialogs as dlg;
use zeroize::Zeroizing;

// 版1では添字だけを保存する。追加は末尾に限定し、入力からファイル名を組み立てない。
const FILES: &[&str] = &[
	"layout.ini",
	"locked-tabs",
	"shortcuts.ini",
	"theme.ini",
	"font.ini",
	"listing.ini",
	"zip.ini",
	"window.ini",
	"editor-window.ini",
	"favorites.dat",
	"worksets.dat",
	"sync-sets.dat",
	"image-window.ini",
	"gallery-window.ini",
	"pdf-window.ini",
	"markdown-window.ini",
	"html-window.ini",
	"hex-window.ini",
	"video-window.ini",
	"audio-window.ini",
	"capture-window.ini",
	"workset-selection.ini",
];
const MAX: usize = 64 * 1024 * 1024;

/// 承認済みの設定一式。通常の終了処理が成功するまでディスクには適用しません。
pub(crate) struct Restore {
	/// 許可した番号と検証済みの内容です。
	entries: Vec<(usize, Vec<u8>)>,
	/// 暗号化版だけが置換する接続設定です。
	remote: Option<secure::Remote>,
}

/// ワーカーから画面に引き渡す処理結果です。
enum Outcome {
	/// 書き出しを完了しました。真の場合は接続情報を含みます。
	Exported(bool),
	/// 読み込んだ暗号文を保持し、入力後に同じ内容を検証します。
	Locked(Vec<u8>),
	/// 検証に成功し、置換の承認を待っています。
	Ready(Restore),
	/// 認証または内容検査に失敗しました。
	Invalid,
}

/// 画面で同時に扱うバックアップは一件です。
#[derive(Default)]
pub(super) struct Task {
	/// ワーカー完了時に一度だけ受信します。
	pending: Option<Receiver<io::Result<Outcome>>>,
	/// 取り込みを了承した場合だけ起動側に引き渡します。
	pub(super) restore: Option<Restore>,
}

/** ローカルの設定フォルダを取得します。相対パスは拒否します。 */
fn root() -> io::Result<PathBuf> {
	std::env::var_os("LOCALAPPDATA")
		.map(PathBuf::from)
		.filter(|base| base.is_absolute())
		.map(|base| base.join("HayateFiler"))
		.ok_or(io::ErrorKind::NotFound.into())
}

/** 主画面の表示言語で保存先または読み込み元を選び、取消時にはパスを返しません。 */
fn choose(ui: &Screen, command: usize) -> io::Result<Option<PathBuf>> {
	let mut path = vec![0u16; 32768];
	let labels = ui.layout.language.labels();
	let import = command == toolbox::IMPORT;
	let caption = match command {
		toolbox::IMPORT => labels.backup_import,
		toolbox::SECURE_EXPORT => labels.backup_secure_export,
		_ => labels.backup_export,
	};
	let title = wide(&format!("{caption} — {}", crate::TITLE));
	let filter = wide(&format!("{} (*.hfbak)\0*.hfbak\0", labels.backup_filter));
	let ext = wide("hfbak");
	let mut file = dlg::OPENFILENAMEW {
		lStructSize: size_of::<dlg::OPENFILENAMEW>() as u32,
		hwndOwner: ui.frame.handle,
		lpstrTitle: title.as_ptr(),
		lpstrFilter: filter.as_ptr(),
		lpstrDefExt: ext.as_ptr(),
		lpstrFile: path.as_mut_ptr(),
		nMaxFile: path.len() as u32,
		Flags: dlg::OFN_EXPLORER
			| dlg::OFN_NOCHANGEDIR
			| dlg::OFN_PATHMUSTEXIST
			| dlg::OFN_HIDEREADONLY
			| dlg::OFN_DONTADDTORECENT
			| if import {
				dlg::OFN_FILEMUSTEXIST
			} else {
				dlg::OFN_OVERWRITEPROMPT
			},
		..Default::default()
	};
	// SAFETY: 同期呼び出し中は終端付き配列と指定長の出力バッファを保持します。
	unsafe {
		let result = if import {
			dlg::GetOpenFileNameW(&mut file)
		} else {
			dlg::GetSaveFileNameW(&mut file)
		};
		if result == 0 {
			return if dlg::CommDlgExtendedError() == 0 {
				Ok(None)
			} else {
				Err(io::ErrorKind::Other.into())
			};
		}
	}
	let len = path
		.iter()
		.position(|u| *u == 0)
		.ok_or(io::ErrorKind::InvalidData)?;
	let path = PathBuf::from(OsString::from_wide(&path[..len]));
	if !path
		.extension()
		.is_some_and(|x| x.eq_ignore_ascii_case("hfbak"))
	{
		return Err(io::ErrorKind::InvalidInput.into());
	}
	Ok(Some(path))
}

/// 新規作成できた作業フォルダだけを所有します。
struct Stage(PathBuf);
impl Stage {
	/** 既存の作業や復旧元と衝突するときは別名を使用します。 */
	fn create(root: &Path) -> io::Result<Self> {
		fs::create_dir_all(root)?;
		for n in 0..1000 {
			let path = root.join(format!("restore-{}-{n}", std::process::id()));
			match fs::create_dir(&path) {
				Ok(()) => return Ok(Self(path)),
				Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
				Err(e) => return Err(e),
			}
		}
		Err(io::ErrorKind::AlreadyExists.into())
	}
}
impl Drop for Stage {
	/** 自分が生成した設定だけを片付け、復旧用のサブフォルダには触れません。 */
	fn drop(&mut self) {
		for name in FILES {
			let _ = fs::remove_file(self.0.join(name));
		}
		let _ = fs::remove_file(self.0.join("ftp-sites.ini"));
		let _ = fs::remove_dir_all(self.0.join("ftp-passwords"));
		let _ = fs::remove_dir(&self.0);
	}
}

/** 検証用の設定を本番と同じ読込処理に渡し、壊れた設定は採用しません。 */
fn validate(dir: &Path, id: usize) -> io::Result<()> {
	let path = &dir.join(FILES[id]);
	match FILES[id] {
		"layout.ini" => settings::load(path).map(drop),
		"locked-tabs" => settings::load_tabs(path).map(drop),
		"shortcuts.ini" => shortcuts::load(path).map(drop),
		"theme.ini" => settings::load_theme(path).map(drop),
		"font.ini" => settings::load_font(path).map(drop),
		"listing.ini" => settings::load_listing(path).map(drop),
		"zip.ini" => zip_settings::load(path).map(drop),
		"favorites.dat" => crate::favorites::Favorites::load_from(path).map(drop),
		"worksets.dat" => crate::worksets::load(path).map(drop),
		"sync-sets.dat" => super::sync_set::catalog::load(path).map(drop),
		"workset-selection.ini" => crate::worksets::open(dir.join("worksets.dat"))?
			.selection
			.ok_or(io::ErrorKind::InvalidData)
			.map(drop)
			.map_err(Into::into),
		_ => settings::load_window(path).map(drop),
	}
}

/** 同じ設定フォルダ内のファイルを既存の移動先に上書きせず移します。 */
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
	use std::os::windows::ffi::OsStrExt;
	let terminated = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
	// SAFETY: どちらも設定フォルダ下の固定名から作成し、関数が戻るまで終端付き配列が有効です。
	super::frame::check(unsafe {
		windows_sys::Win32::Storage::FileSystem::MoveFileW(
			terminated(from).as_ptr(),
			terminated(to).as_ptr(),
		)
	})
}
impl Restore {
	/** 版、番号、合計長と gzip の検査値を確認します。未知の番号や重複は全体を拒否します。 */
	fn decode(bytes: &[u8]) -> io::Result<Self> {
		let mut decoder = GzDecoder::new(bytes);
		let mut data = Vec::new();
		(&mut decoder)
			.take((MAX + 1) as u64)
			.read_to_end(&mut data)?;
		let invalid = || io::Error::from(io::ErrorKind::InvalidData);
		if data.len() > MAX || !decoder.into_inner().is_empty() {
			return Err(invalid());
		}
		let mut rest = data.strip_prefix(b"HFBK\x01").ok_or_else(invalid)?;
		let mut entries = Vec::new();
		while !rest.is_empty() {
			let mut id = [0];
			let mut len = [0; 4];
			rest.read_exact(&mut id)?;
			rest.read_exact(&mut len)?;
			let id = id[0] as usize;
			if id >= FILES.len() || entries.iter().any(|(k, _)| *k == id) {
				return Err(invalid());
			}
			let (content, next) = rest
				.split_at_checked(u32::from_le_bytes(len) as usize)
				.ok_or_else(invalid)?;
			entries.push((id, content.to_vec()));
			rest = next;
		}
		if entries.is_empty() {
			return Err(invalid());
		}
		Ok(Self {
			entries,
			remote: None,
		})
	}

	/** 全項目を専用フォルダへ書いてから検証します。失敗時に既存設定を変更しません。 */
	fn stage(&self, base: &Path) -> io::Result<Stage> {
		let stage = Stage::create(base)?;
		for (id, content) in &self.entries {
			File::create_new(stage.0.join(FILES[*id]))?.write_all(content)?;
		}
		for (id, _) in &self.entries {
			validate(&stage.0, *id)?;
		}
		Ok(stage)
	}

	/** 通常保存後、置換するファイルだけを退避します。失敗時は逆順に復元し、復旧元は削除しません。 */
	pub(crate) fn apply(self) -> io::Result<()> {
		self.install(&root()?)
	}

	/** 検証済みの設定を同じボリューム内で確定し、競合した既存項目の置換を避けます。 */
	fn install(self, base: &Path) -> io::Result<()> {
		let stage = self.stage(base)?;
		let old = stage.0.join("previous");
		fs::create_dir(&old)?;
		let mut changed = Vec::new();
		let commit = (|| -> io::Result<()> {
			let files = self
				.entries
				.iter()
				.map(|(id, _)| (&stage.0, Path::new(FILES[*id])));
			let remote = self
				.remote
				.iter()
				.flat_map(|r| r.names.iter().map(|name| (&r.stage.0, name.as_path())));
			for (source, name) in files.chain(remote) {
				let path = base.join(name);
				let had = if name == Path::new("ftp-passwords") {
					use std::os::windows::fs::MetadataExt;
					use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
					match fs::symlink_metadata(&path) {
						Ok(m)
							if m.is_dir()
								&& m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 =>
						{
							true
						}
						Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
						Err(e) if e.kind() == io::ErrorKind::NotFound => false,
						Err(e) => return Err(e),
					}
				} else {
					settings::open_settings(&path)?.is_some()
				};
				if had {
					move_new(&path, &old.join(name))?;
				}
				changed.push((source, name, had, false));
				move_new(&source.join(name), &path)?;
				if let Some((_, _, _, written)) = changed.last_mut() {
					*written = true;
				}
			}
			Ok(())
		})();
		if let Err(e) = commit {
			for (source, name, had, written) in changed.into_iter().rev() {
				let path = base.join(name);
				if written {
					move_new(&path, &source.join(name))?;
				}
				if had {
					move_new(&old.join(name), &path)?;
				}
			}
			return Err(e);
		}
		Ok(())
	}
}

/** 指定された設定のみを圧縮し、書き込み完了まで既存の出力ファイルを保ちます。 */
fn export(base: &Path, live: &Path, path: &Path, password: Option<&str>) -> io::Result<()> {
	let mut out = GzEncoder::new(Vec::new(), Compression::fast());
	out.write_all(b"HFBK\x01")?;
	let mut total = 5;
	for (id, name) in FILES.iter().enumerate() {
		let dir = if live.join(name).try_exists()? {
			live
		} else {
			base
		};
		let Some(file) = settings::open_settings(&dir.join(name))? else {
			continue;
		};
		let size =
			usize::try_from(file.metadata()?.len()).map_err(|_| io::ErrorKind::InvalidData)?;
		total += 5;
		if total > MAX || size > MAX - total {
			return Err(io::ErrorKind::InvalidData.into());
		}
		total += size;
		validate(dir, id)?;
		out.write_all(&[id as u8])?;
		out.write_all(&(size as u32).to_le_bytes())?;
		if io::copy(&mut file.take(size as u64), &mut out)? != size as u64 {
			return Err(io::ErrorKind::UnexpectedEof.into());
		}
	}
	let content = out.finish()?;
	Restore::decode(&content)?;
	let content = if let Some(password) = password {
		secure::seal(&content, &ftp::backup::collect(base)?, password)?
	} else {
		Zeroizing::new(content)
	};
	settings::replace(path, settings::open_settings, |file| {
		file.write_all(&content)
	})
}

impl Task {
	/** 終了時にワーカー結果を回収する必要がある間だけ真を返します。 */
	pub(super) fn busy(&self) -> bool {
		self.pending.is_some()
	}

	/** 現在の設定を複製し、指定先の読み書きと検査をワーカーへ委譲します。 */
	pub(super) fn start(&mut self, ui: &mut Screen, command: usize) -> io::Result<()> {
		let labels = ui.layout.language.labels();
		if self.busy() || self.restore.is_some() || ui.sets.busy() || ui.favorites.busy() {
			return status::notice(ui, labels.backup_busy);
		}
		let import = command == toolbox::IMPORT;
		let password = if command == toolbox::SECURE_EXPORT {
			let Some(secret) = prompt::ask(ui, false)? else {
				return Ok(());
			};
			Some(secret)
		} else {
			None
		};
		let Some(path) = choose(ui, command)? else {
			return Ok(());
		};
		let (layout, tabs) = super::tabs::snapshot(ui);
		let keys = ui.bindings;
		let points = ui.frame.points;
		let limit = ui.scanner.limit;
		let zip = ui.zip;
		let dark = super::theme::dark();
		let size = super::window_placement(&ui.frame);
		let (tx, rx) = mpsc::channel();
		std::thread::Builder::new()
			.name("settings-backup".into())
			.spawn(move || {
				let result = (|| {
					let base = root()?;
					if import {
						let mut bytes = Vec::new();
						File::open(path)?
							.take((secure::LIMIT + 1) as u64)
							.read_to_end(&mut bytes)?;
						if bytes.len() <= secure::LIMIT && secure::protected(&bytes) {
							return Ok(Outcome::Locked(bytes));
						}
						if bytes.len() > MAX {
							return Err(io::ErrorKind::InvalidData.into());
						}
						let restore = Restore::decode(&bytes)?;
						restore.stage(&base)?;
						return Ok(Outcome::Ready(restore));
					}
					let stage = Stage::create(&base)?;
					let d = &stage.0;
					settings::save(&d.join("layout.ini"), layout)?;
					settings::save_tabs(&d.join("locked-tabs"), &tabs)?;
					shortcuts::save(&d.join("shortcuts.ini"), keys)?;
					settings::save_font(&d.join("font.ini"), points)?;
					settings::save_listing(&d.join("listing.ini"), limit)?;
					settings::save_theme(&d.join("theme.ini"), dark)?;
					zip_settings::save(&d.join("zip.ini"), zip)?;
					if let Some(size) = size {
						settings::save_window(&d.join("window.ini"), size)?;
					}
					export(&base, d, &path, password.as_ref().map(|p| p.as_str()))?;
					Ok(Outcome::Exported(password.is_some()))
				})();
				let _ = tx.send(result);
			})?;
		self.pending = Some(rx);
		status::notice(ui, labels.backup_checking)
	}

	/** 完了を待たずに回収し、その時点の表示言語で承認と結果を案内します。承認後だけ復元を予約します。 */
	pub(super) fn poll(&mut self, ui: &mut Screen) -> io::Result<()> {
		let Some(rx) = &self.pending else {
			return Ok(());
		};
		let result = rx.try_recv();
		if matches!(result, Err(TryRecvError::Empty)) {
			return Ok(());
		}
		self.pending = None;
		let labels = ui.layout.language.labels();
		let text = match result {
			Ok(Ok(Outcome::Locked(bytes))) => {
				let Some(password) = prompt::ask(ui, true)? else {
					return status::notice(ui, labels.backup_cancelled);
				};
				let (tx, rx) = mpsc::channel();
				std::thread::Builder::new()
					.name("settings-unlock".into())
					.spawn(move || {
						let result = root()
							.and_then(|base| secure::open(&base, Zeroizing::new(bytes), &password));
						let _ = tx.send(Ok(result.map_or(Outcome::Invalid, Outcome::Ready)));
					})?;
				self.pending = Some(rx);
				labels.backup_checking
			}
			Ok(Ok(Outcome::Invalid)) => labels.backup_secure_failed,
			Ok(Ok(Outcome::Ready(restore))) => {
				let confirm = if restore.remote.is_some() {
					labels.backup_secure_confirm
				} else {
					labels.backup_confirm
				};
				if workset_dialog::question(
					ui,
					labels.backup_import,
					&confirm.replace("\\n", "\n"),
				)? {
					self.restore = Some(restore);
					labels.backup_scheduled
				} else {
					labels.backup_cancelled
				}
			}
			Ok(Ok(Outcome::Exported(true))) => labels.backup_secure_exported,
			Ok(Ok(Outcome::Exported(false))) => labels.backup_exported,
			_ => labels.backup_failed,
		};
		status::notice(ui, text)
	}
}

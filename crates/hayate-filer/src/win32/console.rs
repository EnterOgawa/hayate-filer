//------------------------------------------------------------------------------
/*!
 * - ファイル: console.rs
 * - 概要: 操作中のフォルダでコマンドプロンプトまたは PowerShell を起動します。
 * - バージョン: 01.00.02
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

use super::{
	Screen,
	file_job::{Jobs, Request},
	shell_menu, status, wide,
};
use crate::shortcuts::{COMMAND_PROMPT, POWERSHELL};
use std::{
	env,
	ffi::OsString,
	io,
	os::windows::{
		ffi::OsStringExt,
		io::{FromRawHandle, OwnedHandle},
	},
	path::{Component, Path, PathBuf, Prefix},
	ptr::{null, null_mut},
};
use windows_sys::Win32::{
	Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, POINT},
	Storage::Packaging::Appx::GetPackagesByPackageFamily,
	System::{SystemInformation::GetSystemDirectoryW, Threading},
};

/// PowerShell の版を上位成分から比較するための数値です。
type Version = [u16; 4];
/// Microsoft Store 版のアプリ実行エイリアスを識別するパッケージファミリ名です。
const FAMILY: &str = "Microsoft.PowerShell_8wekyb3d8bbwe";

//------------------------------------------------------------------------------
/**
 * UI スレッドで ui の現在のタブを確定し、端末の操作番号 id と一緒に opening へ渡します。
 * 処理中や受付失敗はステータスに表示し、表示に失敗した場合だけエラーを返します。
 * 選択した項目やタブの状態は変更しません。
 */
//------------------------------------------------------------------------------
pub(super) fn open(ui: &mut Screen, opening: &mut Jobs, id: usize) -> io::Result<()> {
	let pane = &ui.panes[ui.active];
	let folder = &pane.tabs[pane.current].path;
	// cmd.exe が UNC を別の場所に置き換えて起動するのを防ぐ。
	if id == COMMAND_PROMPT && !drive_path(folder) {
		return status::notice(ui, ui.layout.language.labels().command_prompt_drive);
	}
	opening.submit(
		ui,
		Request {
			id,
			paths: vec![folder.clone()],
			point: POINT::default(),
			zip: ui.zip,
			members: Vec::new(),
			sequence: 0,
		},
	)
}

//------------------------------------------------------------------------------
/** path がドライブ文字から始まる絶対パスなら真です。相対パスと UNC は対象外です。 */
//------------------------------------------------------------------------------
fn drive_path(path: &Path) -> bool {
	path.is_absolute()
		&& matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
}

//------------------------------------------------------------------------------
/**
 * 専用ワーカーで id に対応する端末を paths のフォルダ一つで起動します。
 * プロセス作成時に成功し、終了を待ちません。不正な依頼や起動失敗は呼び出し元へ返します。
 * 作業場所は子プロセスだけに指定し、フォルダ名をコマンドとして解釈させません。
 */
//------------------------------------------------------------------------------
pub(super) fn launch(id: usize, paths: &[PathBuf]) -> io::Result<()> {
	// 受付時の作業場所が欠けていれば、親プロセスの場所で起動しない。
	let [folder] = paths else {
		return Err(io::ErrorKind::InvalidInput.into());
	};
	let directory = shell_menu::shell_path(folder)?;
	// PowerShell が導入されていない場合は Windows 標準版を使用する。
	let program = match id {
		COMMAND_PROMPT if drive_path(folder) => system_directory()?.join("cmd.exe"),
		POWERSHELL => match powershell() {
			Some(path) => path,
			None => system_directory()?.join(r"WindowsPowerShell\v1.0\powershell.exe"),
		},
		_ => return Err(io::ErrorKind::InvalidInput.into()),
	};
	let executable = shell_menu::shell_path(&program)?;
	// 実行ファイル名だけを引用し、空白を含む絶対パスも一つの名前として渡す。
	let mut command = vec![u16::from(b'"')];
	command.extend_from_slice(&executable[..executable.len() - 1]);
	command.extend([u16::from(b'"'), 0]);
	let startup = Threading::STARTUPINFOW {
		cb: size_of::<Threading::STARTUPINFOW>() as u32,
		..Default::default()
	};
	let mut process = Threading::PROCESS_INFORMATION::default();
	// SAFETY: 終端付き絶対パスと書き換え可能なコマンド行、入出力各一件を同期呼び出し中保持する。
	// ハンドルを継承させず、新しいコンソールに標準入出力を用意させる。
	let created = unsafe {
		Threading::CreateProcessW(
			executable.as_ptr(),
			command.as_mut_ptr(),
			null(),
			null(),
			0,
			Threading::CREATE_NEW_CONSOLE,
			null(),
			directory.as_ptr(),
			&startup,
			&mut process,
		)
	};
	// 失敗時の出力欄には触れず、起動失敗を一度だけ報告する。
	if created == 0 {
		return Err(io::Error::last_os_error());
	}
	// SAFETY: 作成に成功した二つの所有ハンドルを一度だけ受け取り、このワーカーで閉じる。
	unsafe {
		drop(OwnedHandle::from_raw_handle(process.hThread));
		drop(OwnedHandle::from_raw_handle(process.hProcess));
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** ワーカーで OS のシステムフォルダを求めます。失敗時に相対パスで代用せずエラーを返します。 */
//------------------------------------------------------------------------------
pub(super) fn system_directory() -> io::Result<PathBuf> {
	let mut path = vec![0u16; 32_768];
	// SAFETY: 指定した UTF-16 符号単位数を呼び出し中書き込める。
	let length = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), path.len() as u32) } as usize;
	// 長さゼロは失敗、バッファ不足時は終端込みの必要長が返る。
	if length == 0 {
		return Err(io::Error::last_os_error());
	}
	// 切り詰められたシステムパスで起動しない
	if length >= path.len() {
		return Err(io::ErrorKind::InvalidData.into());
	}
	Ok(PathBuf::from(OsString::from_wide(&path[..length])))
}

//------------------------------------------------------------------------------
/**
 * ワーカーで標準のインストール先、Store の登録先、PATH の絶対パスから pwsh.exe を探します。
 * 複数の版があれば数値で比較し、見つからない場合は None を返します。候補自体は実行しません。
 */
//------------------------------------------------------------------------------
fn powershell() -> Option<PathBuf> {
	let mut candidates = Vec::new();
	// 64 ビット版と 32 ビット版の標準ディレクトリをそれぞれ一度だけ調べる。
	let mut roots = Vec::new();
	// 異なるアーキテクチャの標準導入先を順に調べる
	for key in ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"] {
		// 設定されていない環境変数や相対指定は読み飛ばす。
		let Some(root) = env::var_os(key).map(PathBuf::from) else {
			continue;
		};
		// 絶対パスに限って重複する導入先を省く
		if root.is_absolute() && !roots.contains(&root) {
			// 列挙できないフォルダがあっても残りの導入先を調べる。
			if let Ok(dirs) = root.join("PowerShell").read_dir() {
				candidates.extend(dirs.flatten().map(|dir| dir.path().join("pwsh.exe")));
			}
			roots.push(root);
		}
	}
	let store = env::var_os("LOCALAPPDATA")
		.map(PathBuf::from)
		.filter(|root| root.is_absolute())
		.map(|root| root.join(r"Microsoft\WindowsApps"));
	// PATH に未登録の Store 版も候補にする。
	if let Some(dir) = &store {
		candidates.push(dir.join(FAMILY).join("pwsh.exe"));
		candidates.push(dir.join("pwsh.exe"));
	}
	// カレントディレクトリを暗黙に探索しない。
	if let Some(paths) = env::var_os("PATH") {
		candidates.extend(
			env::split_paths(&paths)
				.filter(|dir| dir.is_absolute())
				.map(|dir| dir.join("pwsh.exe")),
		);
	}
	let package = std::cell::OnceCell::new();
	let mut seen = std::collections::HashSet::new();
	newest(candidates.into_iter().filter_map(|path| {
		// 重複と存在しないパスを除く。実行エイリアスは再解析先を開かず確認する。
		if !seen.insert(path.clone()) || !path.symlink_metadata().is_ok_and(|info| !info.is_dir()) {
			return None;
		}
		let mut version = status::file_version(&path).unwrap_or_default();
		// Store の実行エイリアスには版情報がないため、インストール済みのパッケージ版を用いる。
		if version == [0; 4] && store.as_ref().is_some_and(|dir| path.starts_with(dir)) {
			version = package.get_or_init(store_version).unwrap_or_default();
		}
		Some((path, version))
	}))
}

//------------------------------------------------------------------------------
/** candidates の版が最大のパスを返します。同版は先の候補を優先し、空なら None を返します。 */
//------------------------------------------------------------------------------
fn newest(candidates: impl Iterator<Item = (PathBuf, Version)>) -> Option<PathBuf> {
	candidates
		// 同じ版なら先に見つけた導入先を優先する
		.reduce(|best, next| if next.1 > best.1 { next } else { best })
		.map(|(path, _)| path)
}

//------------------------------------------------------------------------------
/** ワーカーで現在の利用者に登録された Store 版の最新パッケージ版を求めます。未登録・照会失敗なら None です。 */
//------------------------------------------------------------------------------
fn store_version() -> Option<Version> {
	let family = wide(FAMILY);
	let mut count = 0;
	let mut length = 0;
	// SAFETY: 終端付きファミリ名と件数・文字数の受け取り先だけで必要領域を調べる。
	let result = unsafe {
		GetPackagesByPackageFamily(
			family.as_ptr(),
			&mut count,
			null_mut(),
			&mut length,
			null_mut(),
		)
	};
	// 未導入時や個人用の単一パッケージとして過大な結果は採用しない。
	if result != ERROR_INSUFFICIENT_BUFFER
		|| !(1..=256).contains(&count)
		|| !(1..=65_536).contains(&length)
	{
		return None;
	}
	let mut names = vec![null_mut(); count as usize];
	let mut buffer = vec![0; length as usize];
	// SAFETY: 指定したポインター数と UTF-16 符号単位数を確保し、結果は所有バッファ内でのみ参照する。
	let result = unsafe {
		GetPackagesByPackageFamily(
			family.as_ptr(),
			&mut count,
			names.as_mut_ptr(),
			&mut length,
			buffer.as_mut_ptr(),
		)
	};
	// 照会中の登録変更などによる失敗時は部分結果を使わない。
	if result != ERROR_SUCCESS {
		return None;
	}
	buffer
		.split(|&word| word == 0)
		.filter_map(|name| package_version(&String::from_utf16_lossy(name)))
		.max()
}

//------------------------------------------------------------------------------
/** 完全パッケージ名 name の第 2 項から四つの数値を取得し、欠落・範囲外なら None を返します。 */
//------------------------------------------------------------------------------
fn package_version(name: &str) -> Option<Version> {
	let mut parts = name.split('_').nth(1)?.split('.');
	let mut version = [0; 4];
	// 省略された成分をゼロとして別の版に読み替えない。
	for part in &mut version {
		*part = parts.next()?.parse().ok()?;
	}
	parts.next().is_none().then_some(version)
}

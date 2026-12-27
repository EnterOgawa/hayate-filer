//------------------------------------------------------------------------------
/*!
 * - ファイル: offload.rs
 * - 概要: ローカルフォルダを新規転送し、全件照合と承認の後にリンクへ置換します
 * - バージョン: 01.00.00
 * - 作成日: 2026/12/27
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

mod dialog;
use super::{Progress, file, ordinary, prepare, run};
use crate::win32::rename::rename_open_file;
pub(in crate::win32) use dialog::Offload;
use std::{
	collections::HashMap,
	fs::{self, File},
	io::{self, Read},
	os::windows::{
		fs::{MetadataExt, OpenOptionsExt, symlink_dir},
		io::AsRawHandle,
	},
	path::{Path, PathBuf},
	sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
};
use windows_sys::Win32::Storage::FileSystem as win;

/// ワーカーが更新し、画面がタイマーで参照する処理状況です
#[derive(Default)]
struct State {
	/// 高速コピーと中止要求
	copy: Progress,
	/// 転送、初回照合、削除前照合の順に進む段階
	phase: AtomicUsize,
	/// 現段階で処理した件数
	count: AtomicUsize,
	/// 現段階の照合済みバイト数
	bytes: AtomicU64,
	/// 作成するフォルダ数
	folders: AtomicUsize,
	/// 対象ファイル数
	total: AtomicUsize,
	/// 合計バイト数
	size: AtomicU64,
}

//------------------------------------------------------------------------------
/** path の実体を固定し、dir と種類が違う場合やリンクを拒否します。change の場合だけ削除権限を要求します */
//------------------------------------------------------------------------------
fn lock(path: &Path, dir: bool, change: bool) -> io::Result<File> {
	let access = if dir {
		win::FILE_READ_ATTRIBUTES | win::FILE_TRAVERSE
	} else {
		win::FILE_GENERIC_READ
	};
	let file = File::options()
		.access_mode(access | if change { win::DELETE } else { 0 })
		.share_mode(win::FILE_SHARE_READ | if dir { win::FILE_SHARE_WRITE } else { 0 })
		.custom_flags(win::FILE_FLAG_OPEN_REPARSE_POINT | win::FILE_FLAG_BACKUP_SEMANTICS)
		.open(path)
		.map_err(|e| io::Error::new(e.kind(), format!("{}  {e}", path.display())))?;
	let m = file.metadata()?;
	if !ordinary(&m) || m.is_dir() != dir {
		return Err(io::Error::other(format!(
			"リンクまたは特殊な項目です。{}",
			path.display()
		)));
	}
	Ok(file)
}

//------------------------------------------------------------------------------
/** path の祖先をルートから順に保持します。途中のリンクや改名による差し替えを許しません */
//------------------------------------------------------------------------------
fn parents(path: &Path) -> io::Result<Vec<File>> {
	let mut chain = path.ancestors().collect::<Vec<_>>();
	chain.reverse();
	chain.into_iter().map(|p| lock(p, true, false)).collect()
}

//------------------------------------------------------------------------------
/** 保持中の file からボリュームと実体の番号を取得します。識別できない場合は処理を止めます */
//------------------------------------------------------------------------------
fn identity(file: &File) -> io::Result<[u32; 3]> {
	let mut info = win::BY_HANDLE_FILE_INFORMATION::default();
	// SAFETY: 呼び出し中は file と出力領域を保持する
	if unsafe { win::GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
		return Err(io::Error::last_os_error());
	}
	if info.nFileIndexHigh == 0 && info.nFileIndexLow == 0 {
		return Err(io::Error::other("ファイルの識別番号を確認できません。"));
	}
	Ok([
		info.dwVolumeSerialNumber,
		info.nFileIndexHigh,
		info.nFileIndexLow,
	])
}

//------------------------------------------------------------------------------
/** ローカルの file に通常データ以外のストリームがあれば退避を拒否します。照会できない場合も削除しません */
//------------------------------------------------------------------------------
fn streams(file: &File, dir: bool) -> io::Result<()> {
	let mut buf = [0u64; 64];
	// SAFETY: FILE_STREAM_INFO の配置と最大長を満たす書込み先を同期呼び出し中保持する
	if unsafe {
		win::GetFileInformationByHandleEx(
			file.as_raw_handle(),
			win::FileStreamInfo,
			buf.as_mut_ptr().cast(),
			size_of_val(&buf) as u32,
		)
	} == 0
	{
		let e = io::Error::last_os_error();
		if dir && e.raw_os_error() == Some(38) {
			return Ok(());
		}
		return Err(e);
	}
	// SAFETY: 上の成功した応答の先頭だけを読み、名前長が既知の固定長の場合だけ比較する
	let info = unsafe { &*buf.as_ptr().cast::<win::FILE_STREAM_INFO>() };
	if info.NextEntryOffset == 0 && !dir && info.StreamNameLength == 14 {
		// SAFETY: 名前は先頭から24バイト後の7文字であり、確保した領域内に収まる
		let name = unsafe { std::slice::from_raw_parts(buf.as_ptr().add(3).cast::<u16>(), 7) };
		if name.iter().copied().eq("::$DATA".encode_utf16()) {
			return Ok(());
		}
	}
	if dir && buf.iter().all(|v| *v == 0) {
		return Ok(());
	}
	Err(io::Error::other(
		"代替データストリームがあるため退避できません。",
	))
}

//------------------------------------------------------------------------------
/** 照合したハンドルだけを削除予約します。空でないディレクトリや失敗時に再帰削除しません */
//------------------------------------------------------------------------------
fn discard(file: &File) -> io::Result<()> {
	let info = win::FILE_DISPOSITION_INFO { DeleteFile: true };
	// SAFETY: 所有ハンドルと初期化済みの固定長の入力を同期呼び出しの間だけ渡す
	if unsafe {
		win::SetFileInformationByHandle(
			file.as_raw_handle(),
			win::FileDispositionInfo,
			(&raw const info).cast(),
			size_of_val(&info) as u32,
		)
	} == 0
	{
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

/// 初回に確認した元ファイルを記録し、承認後に追加・交換された項目は削除しません
struct Verify<'a> {
	/// 中止と進捗を共有する状態
	state: &'a State,
	/// 相対パス別の実体番号、更新時刻と長さ
	seen: HashMap<PathBuf, ([u32; 3], u64, u64)>,
	/// 元と先の照合用バッファ
	buffers: [Vec<u8>; 2],
	/// 最終承認後の再照合でだけ削除する指定
	remove: bool,
}

impl Verify<'_> {
	//------------------------------------------------------------------------------
	/** 保持した input と output を全バイト比較します。中止や途中の読取失敗では削除しません */
	//------------------------------------------------------------------------------
	fn compare(&mut self, input: &mut File, output: &mut File) -> io::Result<()> {
		let [a, b] = &mut self.buffers;
		if input.metadata()?.len() != output.metadata()?.len() {
			return Err(io::Error::other("サイズが一致しません。"));
		}
		loop {
			self.state.copy.check()?;
			let n = input.read(a)?;
			if n == 0 {
				if output.read(&mut b[..1])? != 0 {
					return Err(io::Error::other("末尾が一致しません。"));
				}
				return Ok(());
			}
			output.read_exact(&mut b[..n])?;
			if a[..n] != b[..n] {
				return Err(io::Error::other("内容が一致しません。"));
			}
			self.state.bytes.fetch_add(n as u64, Relaxed);
		}
	}

	//------------------------------------------------------------------------------
	/** 元と先の同じ階層を照合し、承認済みなら一致した子だけを保持中のハンドルから削除します */
	//------------------------------------------------------------------------------
	fn tree(&mut self, src: &Path, dst: &Path, relative: &Path, depth: usize) -> io::Result<()> {
		if depth > 128 {
			return Err(io::Error::other("フォルダ階層が深すぎます。"));
		}
		let mut targets = std::collections::HashSet::new();
		for item in fs::read_dir(dst)? {
			self.state.copy.check()?;
			targets.insert(item?.file_name());
		}
		for item in fs::read_dir(src)? {
			self.state.copy.check()?;
			let entry = item?;
			let name = entry.file_name();
			let path = entry.path();
			let other = dst.join(&name);
			let rel = relative.join(&name);
			if !targets.remove(&name) {
				return Err(io::Error::other(format!(
					"転送先にありません。{}",
					other.display()
				)));
			}
			let dir = entry.file_type()?.is_dir();
			let mut input = lock(&path, dir, self.remove)?;
			let mut output = lock(&other, dir, false)?;
			let meta = input.metadata()?;
			if meta.permissions().readonly() {
				return Err(io::Error::other(format!(
					"読み取り専用です。{}",
					path.display()
				)));
			}
			streams(&input, dir)
				.map_err(|e| io::Error::other(format!("{}  {e}", path.display())))?;
			let stamp = (
				identity(&input)?,
				if dir { 0 } else { meta.last_write_time() },
				meta.len(),
			);
			if self.remove {
				if self.seen.remove(&rel) != Some(stamp) {
					return Err(io::Error::other(format!(
						"確認後に変更されました。{}",
						path.display()
					)));
				}
			} else {
				self.seen.insert(rel.clone(), stamp);
			}
			if dir {
				self.tree(&path, &other, &rel, depth + 1)?;
			} else {
				self.compare(&mut input, &mut output)
					.map_err(|e| io::Error::new(e.kind(), format!("{}  {e}", path.display())))?;
				self.state.count.fetch_add(1, Relaxed);
			}
			if self.remove {
				self.state.copy.check()?;
				discard(&input)
					.map_err(|e| io::Error::other(format!("{}  {e}", path.display())))?;
			}
		}
		if !targets.is_empty() {
			return Err(io::Error::other(format!(
				"転送先に余分な項目があります。{}",
				dst.display()
			)));
		}
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** parent に衝突しない一時リンクを作り、dst を確認したハンドルを返します。既存項目は変更しません */
//------------------------------------------------------------------------------
fn make_link(parent: &Path, dst: &Path) -> io::Result<(PathBuf, File)> {
	let temp = parent.join(file::work_name()?);
	symlink_dir(dst, &temp).map_err(|e| {
		io::Error::other(format!(
			"リンクを作成できません。開発者モードまたは作成権限を確認してください。{e}"
		))
	})?;
	let link = File::options()
		.access_mode(win::DELETE | win::FILE_READ_ATTRIBUTES)
		.share_mode(win::FILE_SHARE_READ | win::FILE_SHARE_WRITE)
		.custom_flags(win::FILE_FLAG_BACKUP_SEMANTICS | win::FILE_FLAG_OPEN_REPARSE_POINT)
		.open(&temp)
		.map_err(|e| {
			io::Error::other(format!(
				"作成したリンクを確認できません。{}  {e}",
				temp.display()
			))
		})?;
	if !link.metadata()?.file_type().is_symlink() || fs::read_link(&temp)? != dst {
		return Err(io::Error::other(format!(
			"リンク先を確認できません。{}",
			temp.display()
		)));
	}
	Ok((temp, link))
}

//------------------------------------------------------------------------------
/** src を同名の新規フォルダへ転送します。照合後に approve が許可した場合だけリンク置換と再照合削除を行います */
//------------------------------------------------------------------------------
fn execute(
	src: &Path,
	base: &Path,
	state: &State,
	approve: impl FnOnce() -> bool,
) -> io::Result<()> {
	let invalid = || io::Error::other("ローカルの通常フォルダと、別の転送先を選択してください。");
	let parent = src.parent().ok_or_else(invalid)?;
	let name = src.file_name().ok_or_else(invalid)?;
	if !src.is_absolute() || !base.is_absolute() || file::network(src) {
		return Err(invalid());
	}
	let dst = base.join(name);
	let source_chain = parents(parent)?;
	let parent_file = source_chain.last().ok_or_else(invalid)?;
	let source = lock(src, true, true)?;
	streams(&source, true)?;
	let dest_chain = parents(base)?;
	let source_id = identity(&source)?;
	if base.canonicalize()?.starts_with(src.canonicalize()?)
		|| dest_chain
			.iter()
			.any(|d| identity(d).ok() == Some(source_id))
	{
		return Err(invalid());
	}
	match dst.symlink_metadata() {
		Err(e) if e.kind() == io::ErrorKind::NotFound => {}
		Err(e) => return Err(e),
		Ok(_) => {
			return Err(io::Error::other(
				"転送先に同名の項目があります。別の親フォルダを指定してください。",
			));
		}
	}
	state.copy.check()?;
	let mut plan =
		prepare(std::slice::from_ref(&src.to_owned()), base, &state.copy)?.ok_or_else(|| {
			io::Error::other("リンク、特殊ファイル、または転送上限を確認してください。")
		})?;
	if !plan.merged.is_empty()
		|| !plan.conflicts.is_empty()
		|| plan.directories.first().map(|pair| &pair.1) != Some(&dst)
	{
		return Err(invalid());
	}
	// 大量転送後の権限エラーを避けるため、作成と回収を自分の一時リンクだけで先に確認する
	{
		let (probe, handle) = make_link(parent, &dst)?;
		discard(&handle).map_err(|e| {
			io::Error::other(format!(
				"試験リンクを削除できません。{}  {e}",
				probe.display()
			))
		})?;
	}
	let count = plan.files.len();
	let size = plan.total_bytes;
	// 大きな転送を始める前に、ローカルで削除不能な項目と未対応のストリームを検出する
	state.total.store(count + plan.directories.len(), Relaxed);
	state.phase.store(4, Relaxed);
	if source.metadata()?.permissions().readonly() {
		return Err(io::Error::other("元フォルダが読み取り専用です。"));
	}
	state.count.store(1, Relaxed);
	for (path, dir) in plan
		.directories
		.iter()
		.skip(1)
		.map(|pair| (pair.0.clone(), true))
		.chain(plan.files.iter().map(|entry| (entry.paths(&plan).0, false)))
	{
		state.copy.check()?;
		let input = lock(&path, dir, true)?;
		if input.metadata()?.permissions().readonly() {
			return Err(io::Error::other(format!(
				"読み取り専用です。{}",
				path.display()
			)));
		}
		streams(&input, dir).map_err(|e| io::Error::other(format!("{}  {e}", path.display())))?;
		state.count.fetch_add(1, Relaxed);
	}
	state.count.store(0, Relaxed);
	state.folders.store(plan.directories.len(), Relaxed);
	state.total.store(count, Relaxed);
	state.size.store(size, Relaxed);
	state.copy.check()?;
	fs::create_dir(&dst)?;
	let target = lock(&dst, true, false)?;
	plan.merged.insert(0);
	state.phase.store(1, Relaxed);
	run(plan, &state.copy)?;
	state.phase.store(2, Relaxed);
	let mut verify = Verify {
		state,
		seen: HashMap::new(),
		buffers: [vec![0; 1024 * 1024], vec![0; 1024 * 1024]],
		remove: false,
	};
	verify.tree(src, &dst, Path::new(""), 0)?;
	if state.count.load(Relaxed) != count || state.bytes.load(Relaxed) != size {
		return Err(io::Error::other("転送中に元のファイル構成が変化しました。"));
	}
	state.copy.check()?;
	if !approve() {
		return Err(io::ErrorKind::Interrupted.into());
	}
	state.copy.check()?;
	let backup_name = file::work_name()?
		.replacen(".hayate-", ".hayate-local-", 1)
		.trim_end_matches(".tmp")
		.to_owned();
	let backup = parent.join(&backup_name);
	// 元のフォルダを動かす前にリンクを作り、ターゲットまで実際に開けることを確認する
	let (temp, link) = make_link(parent, &dst)?;
	let switch = (|| {
		let opened = File::options()
			.access_mode(win::FILE_READ_ATTRIBUTES)
			.custom_flags(win::FILE_FLAG_BACKUP_SEMANTICS)
			.open(&temp)?;
		if identity(&opened)? != identity(&target)? {
			return Err(invalid());
		}
		drop(opened);
		state.copy.check()?;
		rename_open_file(&source, parent_file, backup_name.as_ref())?;
		if let Err(e) = rename_open_file(&link, parent_file, name) {
			rename_open_file(&source, parent_file, name).map_err(|restore| {
				io::Error::other(format!(
					"元フォルダの復元先を確認してください。{}  {restore}",
					backup.display()
				))
			})?;
			return Err(e);
		}
		Ok(())
	})();
	if let Err(e) = switch {
		discard(&link).map_err(|cleanup| {
			io::Error::other(format!(
				"{e}  リンクが残りました。{}  {cleanup}",
				temp.display()
			))
		})?;
		return Err(e);
	}
	state.count.store(0, Relaxed);
	state.bytes.store(0, Relaxed);
	state.phase.store(3, Relaxed);
	verify.remove = true;
	let finish = (|| {
		// 完成した元のパスを経由して同じ退避先を開けることを削除前に再確認する
		let linked = File::options()
			.access_mode(win::FILE_READ_ATTRIBUTES)
			.custom_flags(win::FILE_FLAG_BACKUP_SEMANTICS)
			.open(src)?;
		if identity(&linked)? != identity(&target)? {
			return Err(invalid());
		}
		streams(&source, true)?;
		verify.tree(&backup, &dst, Path::new(""), 0)?;
		if !verify.seen.is_empty() {
			return Err(io::Error::other("確認後に元の項目がなくなりました。"));
		}
		state.copy.check()?;
		discard(&source)
	})();
	finish.map_err(|e| {
		io::Error::other(format!(
			"リンク作成済み。削除を停止しました。残りの原本は次の場所にあります。\r\n{}\r\n{e}",
			backup.display()
		))
	})
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: send_to.rs
 * - 概要: 実行ファイルをデスクトップまたはスタートに送ります。
 * - バージョン: 01.00.01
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

use std::{
	ffi::OsString,
	fmt,
	fs::{self, File},
	io::{self, Read, Write},
	os::windows::{
		ffi::OsStringExt,
		fs::{MetadataExt, OpenOptionsExt},
		io::{AsRawHandle, FromRawHandle},
	},
	path::{Path, PathBuf},
};
use windows::{
	Win32::{
		Foundation::E_INVALIDARG,
		System::Com::{
			CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile, IPersistStream,
			STREAM_SEEK_SET, StructuredStorage::CreateStreamOnHGlobal,
		},
		UI::Shell::{
			FOLDERID_Desktop, FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT,
			SHGetKnownFolderPath, ShellLink,
		},
	},
	core::{GUID, Interface, PCWSTR},
};
use windows_sys::Win32::{Foundation::INVALID_HANDLE_VALUE, Storage::FileSystem as win};

use super::{Action, DESKTOP, PIN_START, Request, shell_menu};
use crate::win32::{rename::rename_open_file, transfer::work_name};

/// リンクの作成またはピン留めの失敗に、後始末の失敗が重なった場合の情報です。
#[derive(Debug)]
struct CleanupError {
	/// 作成やピン留めを完了できなかった原因です。
	cause: io::Error,
	/// 削除できなかった作業ファイルまたは起動用リンクの作成先です。
	path: PathBuf,
	/// 差し替え、照合不能、削除拒否など、取り消せなかった原因です。
	cleanup: io::Error,
}

impl fmt::Display for CleanupError {
	//------------------------------------------------------------------------------
	/** 両方のエラーと作成先を出力し、出力中の失敗は書き込み先から伝播します。 */
	//------------------------------------------------------------------------------
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(
			formatter,
			"{}（{} の削除失敗 {}）",
			self.cause,
			self.path.display(),
			self.cleanup
		)
	}
}

impl std::error::Error for CleanupError {
	//------------------------------------------------------------------------------
	/** 後始末が必要になった元のエラーを借用して返します。 */
	//------------------------------------------------------------------------------
	fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
		Some(&self.cause)
	}
}

//------------------------------------------------------------------------------
/** UI で案内する作成先を error から借用します。後始末の失敗を伴わなければ None です。 */
//------------------------------------------------------------------------------
pub(super) fn cleanup_path(error: &io::Error) -> Option<&Path> {
	let error = error.get_ref()?.downcast_ref::<CleanupError>()?;
	Some(&error.path)
}

//------------------------------------------------------------------------------
/** 後始末の成功時は cause を保ち、失敗時は作成先 path と失敗原因を併せて返します。 */
//------------------------------------------------------------------------------
fn cleanup_error(cause: io::Error, path: PathBuf, result: io::Result<()>) -> io::Error {
	// 取り消しまで失敗した場合は、元の原因がキャンセルでも画面に案内を残す。
	match result {
		Ok(()) => cause,
		Err(cleanup) => io::Error::other(CleanupError {
			cause,
			path,
			cleanup,
		}),
	}
}

//------------------------------------------------------------------------------
/** path がスタートへの登録に起動用リンクを必要とするコマンド形式なら true を返します。 */
//------------------------------------------------------------------------------
fn needs_launcher(path: &Path) -> bool {
	path.extension().is_some_and(|e| {
		["bat", "cmd", "com"]
			.iter()
			.any(|ext| e.eq_ignore_ascii_case(ext))
	})
}

//------------------------------------------------------------------------------
/** path が「送る」対象の実行形式なら true を返します。UI ではファイルを開きません。 */
//------------------------------------------------------------------------------
pub(super) fn supported(path: &Path) -> bool {
	needs_launcher(path)
		|| path
			.extension()
			.is_some_and(|e| e.eq_ignore_ascii_case("exe"))
}

//------------------------------------------------------------------------------
/** 現在のユーザーの id に対応する既知フォルダを返し、取得失敗時は他の場所に作成しません。 */
//------------------------------------------------------------------------------
fn known(id: &GUID) -> io::Result<PathBuf> {
	// SAFETY: 有効な既知フォルダ ID を渡し、成功時の文字列を複製してから一度だけ解放する。
	unsafe {
		let raw = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).map_err(io::Error::other)?;
		let path = OsString::from_wide(raw.as_wide());
		CoTaskMemFree(Some(raw.0.cast()));
		Ok(path.into())
	}
}

//------------------------------------------------------------------------------
/**
 * 専用 STA で既存のリンク file を読み、起動先 target、引数 args、作業場所 directory が
 * すべて一致するときだけ true を返します。パスは終端付き UTF-16 です。
 * 読み取れないリンクは再利用せず、既存の内容を保ちます。
 */
//------------------------------------------------------------------------------
fn same_launcher(
	file: &[u16],
	target: &[u16],
	args: &windows::core::HSTRING,
	directory: &[u16],
) -> windows::core::Result<bool> {
	// COM が入力の末尾を越えて読み進めないよう、パスの終端をここで保証する。
	if file.last() != Some(&0) {
		return Err(windows::core::Error::from_hresult(E_INVALIDARG));
	}
	let mut buffer = vec![0u16; 32768];
	// SAFETY: file は shell_path で終端したパス。各取得先は書き込み可能な UTF-16 配列。
	unsafe {
		let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
		link.cast::<IPersistFile>()?.Load(
			PCWSTR(file.as_ptr()),
			windows::Win32::System::Com::STGM_READ,
		)?;
		link.GetPath(&mut buffer, std::ptr::null_mut(), 0)?;
		// システムの cmd.exe はシェルがディスク上の大文字・小文字へ正規化する。
		if target.len() > buffer.len()
			|| !OsString::from_wide(&buffer[..target.len()])
				.eq_ignore_ascii_case(OsString::from_wide(target))
		{
			return Ok(false);
		}
		link.GetWorkingDirectory(&mut buffer)?;
		// 作業場所が異なると相対パスの参照先が変わるため、再利用を避ける。
		if !buffer.starts_with(directory) {
			return Ok(false);
		}
		link.GetArguments(&mut buffer)?;
		Ok(buffer.split(|unit| *unit == 0).next() == Some(&args[..]))
	}
}

//------------------------------------------------------------------------------
/**
 * 専用 STA で終端付きの起動先 target、作業場所 directory、引数 args をリンクに変換します。
 * COM の失敗時はファイルを作りません。戻り値はストリームから複製したリンク本体です。
 */
//------------------------------------------------------------------------------
fn link_bytes(
	target: &[u16],
	directory: &[u16],
	args: &windows::core::HSTRING,
) -> windows::core::Result<Vec<u8>> {
	// COM に長さを渡せない両パスは、配列内に終端がある場合だけ使用する。
	if target.last() != Some(&0) || directory.last() != Some(&0) {
		return Err(windows::core::Error::from_hresult(E_INVALIDARG));
	}
	// パスを COM に渡して保存すると作成時のハンドルが残らないため、メモリ上で組み立てる。
	// SAFETY: STA は初期化済み。終端付きの両パスを借用し、メモリの解放はストリームに任せる。
	let (stream, link) = unsafe {
		let stream = CreateStreamOnHGlobal(Default::default(), true)?;
		let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
		link.SetPath(PCWSTR(target.as_ptr()))?;
		link.SetWorkingDirectory(PCWSTR(directory.as_ptr()))?;
		(stream, link)
	};
	// システムのコマンドプロセッサから起動する場合だけ、呼び出し引数を指定する。
	if !args.is_empty() {
		// SAFETY: 引数の文字列を呼び出し完了まで保持する。
		unsafe { link.SetArguments(args)? };
	}
	// SAFETY: 同じ STA 上でリンクを保存し、読み出す前に所有ストリームを先頭に戻す。
	unsafe {
		link.cast::<IPersistStream>()?.Save(&stream, true)?;
		stream.Seek(0, STREAM_SEEK_SET, None)?;
	}
	let mut bytes = Vec::new();
	let mut buffer = [0_u8; 8192];
	// 終端までリンクを複製し、COM 参照と作業メモリはこの STA 上で解放する。
	loop {
		let mut read = 0;
		// SAFETY: 書き込み先全体と読み取りバイト数の出力先を同期呼び出し中だけ貸す。
		unsafe {
			stream.Read(
				buffer.as_mut_ptr().cast(),
				buffer.len() as u32,
				Some(&mut read),
			)
		}
		.ok()?;
		// 短い最終ブロックも取り込んだ後、空の読み出しで完了とする。
		if read == 0 {
			return Ok(bytes);
		}
		bytes.extend_from_slice(&buffer[..read as usize]);
	}
}

//------------------------------------------------------------------------------
/**
 * 新規作成した file 自体を属性照会用に開き直し、専用 STA が閉じる所有ハンドルを返します。
 * 書き込みハンドルを閉じた後も実体を保持し、シェルの読み込みや外部の改名を妨げません。
 * 取得失敗時も作成時のハンドルは呼び出し側に残ります。
 */
//------------------------------------------------------------------------------
fn retain(file: &File) -> io::Result<File> {
	// SAFETY: 新規作成した通常ファイルの借用中に、共有可能な属性照会用ハンドルを別途取得する。
	let handle = unsafe {
		win::ReOpenFile(
			file.as_raw_handle(),
			win::FILE_READ_ATTRIBUTES,
			win::FILE_SHARE_READ | win::FILE_SHARE_WRITE | win::FILE_SHARE_DELETE,
			0,
		)
	};
	// 取得に失敗した無効値を所有型に渡さない。
	if handle == INVALID_HANDLE_VALUE {
		return Err(io::Error::last_os_error());
	}
	// SAFETY: 成功時だけ独立したハンドルの解放責任を一度だけ File に移す。
	Ok(unsafe { File::from_raw_handle(handle) })
}

//------------------------------------------------------------------------------
/** file のボリューム番号と 128 ビットのファイル ID を返し、取得不能や無効な ID は拒否します。 */
//------------------------------------------------------------------------------
fn identity(file: &File) -> io::Result<(u64, [u8; 16])> {
	let mut info = win::FILE_ID_INFO::default();
	// SAFETY: 有効な所有ハンドルと、指定したバイト数分の書き込み先を同期処理の間だけ貸す。
	let ok = unsafe {
		win::GetFileInformationByHandleEx(
			file.as_raw_handle(),
			win::FileIdInfo,
			(&raw mut info).cast(),
			size_of::<win::FILE_ID_INFO>() as u32,
		)
	};
	// 識別情報のない環境で、名前だけを根拠にした削除をしない。
	if ok == 0 {
		return Err(io::Error::last_os_error());
	}
	// 無効な番号同士の比較で別ファイルが一致するのを防ぐ。
	if info.FileId.Identifier == [0; 16] {
		return Err(io::ErrorKind::Unsupported.into());
	}
	Ok((info.VolumeSerialNumber, info.FileId.Identifier))
}

//------------------------------------------------------------------------------
/** 新規作成または照合済みの file に削除を予約します。失敗時はパスによる再試行をしません。 */
//------------------------------------------------------------------------------
fn discard(file: &File) -> io::Result<()> {
	let info = win::FILE_DISPOSITION_INFO { DeleteFile: true };
	// SAFETY: DELETE 権限付きのハンドルと初期化済みの削除要求全体を同期呼び出し中だけ貸す。
	let ok = unsafe {
		win::SetFileInformationByHandle(
			file.as_raw_handle(),
			win::FileDispositionInfo,
			(&raw const info).cast(),
			size_of::<win::FILE_DISPOSITION_INFO>() as u32,
		)
	};
	// 削除拒否を元の失敗と一緒に案内できるようにする。
	if ok == 0 {
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

/// 今回新規に作成した起動用リンクだけが持つ取り消し用の情報です。
#[derive(Debug)]
struct Created {
	/// 作成した実体をシェルの呼び出し終了まで保持し、ID の再利用を防ぎます。
	owner: File,
	/// 同じ実体の上書きも検出するため、作成時の内容を保持します。
	bytes: Vec<u8>,
}

impl Created {
	//------------------------------------------------------------------------------
	/** 専用 STA で path の実体と内容が作成時と一致すれば削除予約し、競合・照合失敗時は保持して両ハンドルを閉じます。 */
	//------------------------------------------------------------------------------
	fn rollback(self, path: &Path) -> io::Result<()> {
		let mut file = File::options()
			.access_mode(win::FILE_GENERIC_READ | win::DELETE)
			.share_mode(win::FILE_SHARE_READ)
			.custom_flags(win::FILE_FLAG_OPEN_REPARSE_POINT)
			.open(path)?;
		let metadata = file.metadata()?;
		// 同じバイト列の別ファイルも、リンクを経由した別の場所も片付けない。
		if metadata.file_attributes() & win::FILE_ATTRIBUTE_REPARSE_POINT != 0
			|| identity(&self.owner)? != identity(&file)?
			|| metadata.len() != self.bytes.len() as u64
		{
			return Err(io::ErrorKind::AlreadyExists.into());
		}
		let mut current = vec![0; self.bytes.len()];
		file.read_exact(&mut current)?;
		// 同じ名前・同じ長さのまま編集されたリンクを保護する。
		if current != self.bytes {
			return Err(io::ErrorKind::InvalidData.into());
		}
		discard(&file)
	}
}

//------------------------------------------------------------------------------
/**
 * folder 直下の作業ファイルに bytes を書き込み、destination へ上書き禁止で改名します。
 * スタート用の場合だけ取り消し情報を返します。失敗時は所有ハンドルで作業ファイルを削除し、
 * 削除できなければ元の原因と作業先を併せて返します。
 */
//------------------------------------------------------------------------------
fn install(
	folder: &Path,
	destination: &Path,
	bytes: Vec<u8>,
	start: bool,
) -> io::Result<Option<Created>> {
	let name = destination.file_name().ok_or(io::ErrorKind::InvalidInput)?;
	let directory = File::options()
		.access_mode(win::FILE_TRAVERSE | win::FILE_READ_ATTRIBUTES)
		.share_mode(win::FILE_SHARE_READ | win::FILE_SHARE_WRITE)
		.custom_flags(win::FILE_FLAG_BACKUP_SEMANTICS)
		.open(folder)?;
	let work = folder.join(work_name()?);
	let mut file = File::options()
		.write(true)
		.access_mode(win::FILE_GENERIC_WRITE | win::DELETE)
		.create_new(true)
		.share_mode(0)
		.open(&work)?;
	// 公開前に実体を保持し、改名に成功するまで作成時のハンドルで内容を保護する。
	let result = (|| {
		file.write_all(&bytes)?;
		let owner = start.then(|| retain(&file)).transpose()?;
		rename_open_file(&file, &directory, name)?;
		Ok(owner.map(|owner| Created { owner, bytes }))
	})();
	result.map_err(|cause| cleanup_error(cause, work, discard(&file)))
}

//------------------------------------------------------------------------------
/**
 * 専用 STA で source を指すリンクを folder 内に作り、パスと取り消し情報を返します。
 * start でコマンド形式ならシステムの cmd.exe を介し、変数展開される名前を拒否します。
 * スタート用に既存の同一内容を再利用した場合とデスクトップ用は取り消し情報を返しません。
 * 失敗時は既存のリンクを保持し、作業ファイルを削除できなければその場所も返します。
 */
//------------------------------------------------------------------------------
fn shortcut(source: &Path, folder: &Path, start: bool) -> io::Result<(PathBuf, Option<Created>)> {
	let parent = source.parent().ok_or(io::ErrorKind::InvalidInput)?;
	let mut name = source
		.file_stem()
		.ok_or(io::ErrorKind::InvalidInput)?
		.to_owned();
	name.push(".lnk");
	let destination = folder.join(name);
	let directory = shell_menu::shell_path(parent)?;
	let mut target = shell_menu::shell_path(source)?;
	let mut args = OsString::new();
	// デスクトップ用のリンクと EXE は元のファイルを直接指す。
	if start && needs_launcher(source) {
		// cmd.exe の引用符や環境変数展開でコマンドの意味が変わる入力を拒否する。
		if target.iter().any(|c| matches!(*c, 10 | 13 | 34 | 37)) {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		target =
			shell_menu::shell_path(&super::super::console::system_directory()?.join("cmd.exe"))?;
		args.push("/d /v:off /s /c \"\"");
		args.push(source);
		args.push("\"\"");
	}
	let args = windows::core::HSTRING::from(args.as_os_str());
	let final_name = shell_menu::shell_path(&destination)?;
	let bytes = link_bytes(&target, &directory, &args).map_err(io::Error::other)?;
	// 同名の既存リンクを再利用しても、そのリンクの取り消し権限は取得しない。
	match install(folder, &destination, bytes, start) {
		Ok(created) => Ok((destination, created)),
		Err(error)
			if start
				&& error.kind() == io::ErrorKind::AlreadyExists
				&& fs::symlink_metadata(&destination)?.is_file()
				&& same_launcher(&final_name, &target, &args, &directory).unwrap_or(false) =>
		{
			Ok((destination, None))
		}
		Err(error) => Err(error),
	}
}

//------------------------------------------------------------------------------
/**
 * 専用 STA で source の起動用リンクを folder に用意し、pin に登録を依頼します。
 * 成功時はリンクを残します。拒否や中止では今回作成したリンクだけを取り消し、
 * 取り消せない場合は作成先と両方の原因を返します。
 */
//------------------------------------------------------------------------------
fn pin_launcher(
	source: &Path,
	folder: &Path,
	pin: impl FnOnce(&PathBuf) -> io::Result<()>,
) -> io::Result<()> {
	let (path, created) = shortcut(source, folder, true)?;
	pin(&path).map_err(|cause| {
		// 再利用したリンクを保ち、作成時の所有権がある場合だけ取り消す。
		match created {
			Some(link) => {
				let result = link.rollback(&path);
				cleanup_error(cause, path, result)
			}
			None => cause,
		}
	})
}

//------------------------------------------------------------------------------
/**
 * 専用 STA で job の選択済みの一件を処理し、リンク作成または登録依頼の成否を返します。
 * ピン留め拒否時は今回作ったリンクだけを照合して取り消し、削除できなければ場所も返します。
 */
//------------------------------------------------------------------------------
pub(super) fn send(job: &Request) -> io::Result<()> {
	// 複数選択の一部だけを処理しない。
	let [source] = job.paths.as_slice() else {
		return Err(io::ErrorKind::InvalidInput.into());
	};
	// UI での選択後に消えたファイルや対象外の拡張子はシェルに渡さない。
	if !supported(source) || !source.is_file() {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	// ピン留めはデスクトップを経由せず、コマンド形式だけに起動用リンクを作る。
	match job.id {
		DESKTOP => shortcut(source, &known(&FOLDERID_Desktop)?, false).map(drop),
		PIN_START if needs_launcher(source) => {
			let folder = known(&FOLDERID_Programs)?.join("HayateFiler");
			fs::create_dir_all(&folder)?;
			pin_launcher(source, &folder, |link| {
				shell_menu::invoke(std::slice::from_ref(link), Action::PinStart, job.point)
			})
		}
		PIN_START => shell_menu::invoke(&job.paths, Action::PinStart, job.point),
		_ => Err(io::ErrorKind::InvalidInput.into()),
	}
}

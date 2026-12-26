//------------------------------------------------------------------------------
/*!
 * - ファイル: deletion.rs
 * - 概要: 削除先を判定し、ごみ箱への移動と確認済みの完全削除を行います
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

mod force;
pub(super) use force::prompt;

/// 削除を止めた理由です
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Issue {
	/// 既存の読み取り専用属性
	ReadOnly,
	/// 開いているアプリによる共有違反
	Locked,
}
/// UI から専用 STA に返す回答です
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Answer {
	/// 以降を中止
	Cancel,
	/// 今の項目だけ承認
	Once,
	/// 同一操作の読み取り専用項目も承認
	All,
}
/// 削除ワーカーから UI に問い合わせる窓口です
pub(super) type Ask<'a> = dyn Fn(&Path, Issue) -> Answer + 'a;

//------------------------------------------------------------------------------
/** OS が共有違反またはロック違反を返した場合だけ再試行します。拒否時は後続項目も残します */
//------------------------------------------------------------------------------
fn retry<T>(
	path: &Path,
	ask: &Ask<'_>,
	mut action: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
	loop {
		match action() {
			Err(e) if matches!(e.raw_os_error(), Some(32 | 33 | 1224)) => {
				if ask(path, Issue::Locked) != Answer::Once {
					return Err(io::ErrorKind::Interrupted.into());
				}
			}
			result => return result,
		}
	}
}

//------------------------------------------------------------------------------
/** ロック中も実体を特定できる場合だけ再試行を許し、同名への差し替えを検出します */
//------------------------------------------------------------------------------
fn reserve(path: &Path, ask: &Ask<'_>) -> io::Result<(File, Identity)> {
	match Identity::open(path, true) {
		Err(e) if matches!(e.raw_os_error(), Some(32 | 33 | 1224)) => {
			let (guard, id) = Identity::open(path, false)?;
			let file = retry(path, ask, || id.verify(path, true))?;
			drop(guard);
			Ok((file, id))
		}
		result => result,
	}
}

use super::super::{Screen, recycle, shell_menu, workset_dialog};
use std::sync::{
	Arc,
	atomic::{AtomicUsize, Ordering},
};
use std::{
	ffi::OsString,
	fs::{self, File},
	io,
	os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle},
	path::{Component, Path, PathBuf, Prefix},
};
use windows_sys::Win32::{
	NetworkManagement::WNet::WNetGetConnectionW,
	Storage::FileSystem::{
		self as win, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW,
	},
};

/// 表示や確認をまたいで対象の実体と種類を識別する値です。ハンドルは保持しません
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::win32) struct Identity {
	/// ボリューム番号とファイル番号の上位・下位です
	id: [u32; 3],
	/// ファイル番号の再利用を検出するための作成時刻です
	created: [u32; 2],
	/// フォルダと再解析ポイントの属性だけを区別します
	kind: u32,
}

impl Identity {
	//------------------------------------------------------------------------------
	/** ワーカーで path 自体のハンドルと識別情報を取得します。失敗時は項目を変更せず閉じます */
	//------------------------------------------------------------------------------
	fn open(path: &Path, deleting: bool) -> io::Result<(File, Self)> {
		let mut options = File::options();
		options
			.access_mode(win::FILE_READ_ATTRIBUTES)
			.custom_flags(win::FILE_FLAG_OPEN_REPARSE_POINT | win::FILE_FLAG_BACKUP_SEMANTICS);
		// 完全削除の実行中とごみ箱の予約中は、開いた項目を改名・削除されないようにする
		if deleting {
			options
				.access_mode(win::FILE_READ_ATTRIBUTES | win::DELETE)
				.share_mode(win::FILE_SHARE_READ | win::FILE_SHARE_WRITE);
		}
		let file = options.open(path)?;
		let identity = Self::from_file(&file)?;
		Ok((file, identity))
	}

	//------------------------------------------------------------------------------
	/** ワーカーで開いている file の実体と種類を取得し、番号を照合できない媒体ではエラーを返します */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn from_file(file: &File) -> io::Result<Self> {
		let mut info = win::BY_HANDLE_FILE_INFORMATION::default();
		// SAFETY: File の生存中に、初期化済みの出力領域全体を同期呼び出しへ貸す
		if unsafe { win::GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
			return Err(io::Error::last_os_error());
		}
		// 番号が得られない媒体では同名の別項目を区別できない
		if info.nFileIndexHigh == 0 && info.nFileIndexLow == 0 {
			return Err(io::ErrorKind::Unsupported.into());
		}
		Ok(Self {
			id: [
				info.dwVolumeSerialNumber,
				info.nFileIndexHigh,
				info.nFileIndexLow,
			],
			created: [
				info.ftCreationTime.dwHighDateTime,
				info.ftCreationTime.dwLowDateTime,
			],
			kind: info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT),
		})
	}

	//------------------------------------------------------------------------------
	/** 縮小画像のワーカーで path の通常ファイルを識別します。返すハンドルの生存中は対象の改名・削除を拒みます */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn for_thumbnail(path: &Path) -> io::Result<(File, Self)> {
		// 属性照会だけでは共有制限が適用されないため、画像の読み取り権限も要求する
		let file = File::options()
			.access_mode(win::FILE_READ_ATTRIBUTES | win::FILE_READ_DATA)
			.share_mode(win::FILE_SHARE_READ | win::FILE_SHARE_WRITE)
			.custom_flags(win::FILE_FLAG_OPEN_REPARSE_POINT | win::FILE_FLAG_BACKUP_SEMANTICS)
			.open(path)?;
		let identity = Self::from_file(&file)?;
		// 表示した画像の代わりにフォルダや再解析ポイントを削除する依頼を認めない
		if identity.kind != 0 {
			return Err(io::ErrorKind::Unsupported.into());
		}
		Ok((file, identity))
	}

	//------------------------------------------------------------------------------
	/** 確認済みの実体・種類と一致する場合に限り、照合または削除のために開いたハンドルを返します */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn verify(&self, path: &Path, deleting: bool) -> io::Result<File> {
		let (file, found) = Self::open(path, deleting)?;
		// 置き換わったファイルや、確認時と異なる種類の項目を操作しない
		if *self != found {
			return Err(io::ErrorKind::InvalidData.into());
		}
		Ok(file)
	}
}

/// 選択順の実体を固定します。確認待ちの間は対象をロックしません
enum Selection {
	/// 確認画面や縮小画像をまたいで照合する全件の識別情報です
	Identified(Vec<Identity>),
	/// 確認不要のローカル Del で同じワーカーが直ちに予約するハンドルと識別情報です
	Immediate(Vec<(File, Identity)>),
}

/// 選択したパスと共有の接続先、実行する対象の組です
pub(super) struct Plan {
	/// 完全削除に成功した項目数だけを UI へ伝えます
	pub(super) completed: Arc<AtomicUsize>,
	/// UI の選択を再取得せず、開始時の順番で扱います
	paths: Vec<PathBuf>,
	/// ネットワークの場合だけ、割り当てを解決した UNC パスを保持します
	remote: Option<PathBuf>,
	/// 明示的な完全削除指定です。ごみ箱の失敗では変更しません
	permanent: bool,
	/// paths の各要素に対応する識別情報または確保済みのハンドルです
	selection: Selection,
}

//------------------------------------------------------------------------------
/** ドライブ文字をワーカーで解決します。固定ディスクは None、未接続や種別不明ならエラーです */
//------------------------------------------------------------------------------
fn mapping(letter: u8) -> io::Result<Option<PathBuf>> {
	let root = [u16::from(letter), 58, 92, 0];
	// SAFETY: 終端付きドライブルートを呼び出し中保持する
	match unsafe { GetDriveTypeW(root.as_ptr()) } {
		3 => return Ok(None), // DRIVE_FIXED
		4 => {}               // DRIVE_REMOTE
		_ => return Err(io::ErrorKind::Unsupported.into()),
	}
	let drive = [u16::from(letter), 58, 0];
	let mut buffer = vec![0u16; 32768];
	let mut length = buffer.len() as u32;
	// SAFETY: 終端付きドライブ名、指定文字数分の書き込み領域とその長さを呼出し中保持する
	let code = unsafe { WNetGetConnectionW(drive.as_ptr(), buffer.as_mut_ptr(), &mut length) };
	// 割り当て照会の障害をローカル扱いで隠さない
	if code != 0 {
		return Err(io::Error::from_raw_os_error(code as i32));
	}
	let end = buffer
		.iter()
		.position(|&c| c == 0)
		.ok_or(io::ErrorKind::InvalidData)?;
	Ok(Some(PathBuf::from(OsString::from_wide(&buffer[..end]))))
}

//------------------------------------------------------------------------------
/** 実体が UNC の共有であることを検査します。デバイス名や空の共有名は認めません */
//------------------------------------------------------------------------------
fn unc(path: &Path) -> bool {
	matches!(path.components().next(), Some(Component::Prefix(p)) if
		matches!(p.kind(), Prefix::UNC(server,share) | Prefix::VerbatimUNC(server,share)
			if !server.is_empty() && !share.is_empty() && server != "." && server != ".."))
}

//------------------------------------------------------------------------------
/** 共通の親を解決します。共有ルート自体、親参照、別ストリーム、異なる親の混在は実行前に拒否します */
//------------------------------------------------------------------------------
fn resolve(
	paths: &[PathBuf],
	lookup: impl FnOnce(u8) -> io::Result<Option<PathBuf>>,
) -> io::Result<Option<PathBuf>> {
	let folder = shell_menu::directory(paths, false)?;
	// 対象が開始時のフォルダに属することを確かめる
	if !folder.is_absolute()
		|| paths.iter().any(|path| {
			path.components().any(|part| match part {
				Component::Normal(name) => {
					let bytes = name.as_encoded_bytes();
					bytes.ends_with(b".")
						|| bytes.ends_with(b" ")
						|| bytes.contains(&b':')
						|| bytes.contains(&0)
						|| name.eq_ignore_ascii_case("$Recycle.Bin")
				}
				Component::ParentDir | Component::CurDir => true,
				_ => false,
			})
		}) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	// 共有パスが明示されていればドライブ照会を省く
	if unc(folder) {
		return Ok(Some(folder.to_owned()));
	}
	let mut parts = folder.components();
	// ドライブを識別できない相対指定を拒否する
	let Some(Component::Prefix(prefix)) = parts.next() else {
		return Err(io::ErrorKind::InvalidInput.into());
	};
	// 通常のドライブ文字に対応しない名前空間を除く
	let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
		return Err(io::ErrorKind::Unsupported.into());
	};
	// 割り当てのないドライブではローカルの判定に戻る
	let Some(mut remote) = lookup(letter)? else {
		return Ok(None);
	};
	// ネットワーク先として確認できない値を使わない
	if !unc(&remote) {
		return Err(io::ErrorKind::InvalidData.into());
	}
	// ドライブ直下から対象までの各階層を再構成する
	for part in parts {
		// 共有のルートを上書きしないよう名前だけを連結する
		if let Component::Normal(name) = part {
			remote.push(name);
		}
	}
	Ok(Some(remote))
}

impl Plan {

	//------------------------------------------------------------------------------
	/** 専用 STA で選択を固定します。ローカル Del の予約で共有違反のときだけ ask で再試行を確認します */
	//------------------------------------------------------------------------------
	pub(super) fn prepare_with(paths: Vec<PathBuf>, id: usize, ask: &Ask<'_>) -> io::Result<Self> {
		let remote = resolve(&paths, mapping)?;
		// 確認不要の Del は識別と予約用ハンドルの取得を一度に済ませる
		let selection = if id == super::DELETE_KEY && remote.is_none() {
			let files = paths
				.iter()
				.map(|path| reserve(path, ask))
				.collect::<io::Result<_>>()?;
			Selection::Immediate(files)
		} else {
			let mut identities = Vec::with_capacity(paths.len());
			// 選択した項目だけを一件ずつ開き、確認待ちにハンドルを持ち越さない
			for path in &paths {
				// 割り当て変更があっても、確認に表示する UNC パスと同じ対象を調べる
				let (_, identity) = match &remote {
					Some(folder) => Identity::open(&shared_path(folder, path)?, false),
					None => Identity::open(path, false),
				}?;
				identities.push(identity);
			}
			Selection::Identified(identities)
		};
		Ok(Self {
			paths,
			remote,

			completed: Arc::default(),
			permanent: id == super::PERMANENT,
			selection,
		})
	}

	//------------------------------------------------------------------------------
	/** 専用 STA で path を縮小画像の identity と照合します。接続先が不明または不一致なら受付を止めます */
	//------------------------------------------------------------------------------
	pub(super) fn prepare_image(
		path: PathBuf,
		permanent: bool,
		identity: Identity,
	) -> io::Result<Self> {
		let remote = resolve(std::slice::from_ref(&path), mapping)?;
		// 共有では実行時に使う UNC 上のファイルを最初から検査する
		match &remote {
			Some(folder) => identity.verify(&shared_path(folder, &path)?, false)?,
			None => identity.verify(&path, false)?,
		};
		Ok(Self {
			paths: vec![path],

			remote,
			completed: Arc::default(),
			permanent,
			selection: Selection::Identified(vec![identity]),
		})
	}

	//------------------------------------------------------------------------------
	/** 共有上の完全削除であれば操作元に関係なく確認が必要です */
	//------------------------------------------------------------------------------
	pub(super) fn network(&self) -> bool {
		self.remote.is_some()
	}

	//------------------------------------------------------------------------------
	/** ごみ箱を経由しない明示的な削除依頼かを返します */
	//------------------------------------------------------------------------------
	pub(super) fn permanent(&self) -> bool {
		self.permanent
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで発行元 owner に場所または名前と件数を表示します。取消やエラーでは実行を許可しません */
	//------------------------------------------------------------------------------
	pub(super) fn confirm(
		&self,
		ui: &Screen,
		owner: windows_sys::Win32::Foundation::HWND,
	) -> io::Result<bool> {
		let t = ui.layout.language.labels();
		let name = self.paths[0]
			.file_name()
			.ok_or(io::ErrorKind::InvalidInput)?;
		let count = self.paths.len().to_string();
		// 共有上の削除では利用者が実際の場所を確認できるようにする
		if let Some(parent) = &self.remote {
			// 一件ならファイル名を含めた共有パスを示す
			let (warning, path) = if self.paths.len() == 1 {
				(t.network_delete_one, parent.join(name))
			} else {
				(t.network_delete_many, parent.clone())
			};
			let text = format!("{}\n{}", warning.replace("{count}", &count), path.display());
			return workset_dialog::confirm_network_delete(
				ui,
				owner,
				t.network_delete_title,
				&text,
			);
		}
		// 完全削除ではごみ箱に戻せないことを伝える
		if self.permanent {
			// 単一対象は名前、複数対象は件数で確認する
			let message = if self.paths.len() == 1 {
				t.local_delete_one
					.replace("{name}", &name.to_string_lossy())
			} else {
				t.local_delete_many.replace("{count}", &count)
			};
			return workset_dialog::question_for(ui, owner, t.local_delete_title, &message);
		}
		// ごみ箱に移す項目数に応じた説明を使う
		let message = if self.paths.len() == 1 {
			t.recycle_one.replace("{name}", &name.to_string_lossy())
		} else {
			t.recycle_many.replace("{count}", &count)
		};
		workset_dialog::question_for(ui, owner, t.recycle_title, &message)
	}


	//------------------------------------------------------------------------------
	/** 確認済みの操作を専用 STA で続行します。ask の取消時は完了分を残し後続を中止します */
	//------------------------------------------------------------------------------
	pub(super) fn run_with(self, ask: &Ask<'_>) -> io::Result<Vec<PathBuf>> {
		// ローカル Del は同じワーカーで確保した全件をそのまま引き渡す
		let identities = match self.selection {
			Selection::Immediate(files) => {
				recycle::run(&self.paths, files)?;
				return Ok(self.paths);
			}
			Selection::Identified(identities) => identities,
		};
		// 照合する情報に過不足があれば一部だけの実行を認めない
		if self.paths.len() != identities.len() {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		// 共有は再割り当てを検出し、検査済みの UNC 名だけを使用する
		if let Some(folder) = self.remote {
			let paths = targets(&self.paths, &folder, mapping)?;
			remove(&paths, &identities, ask, &self.completed)?;
		// 明示的な完全削除ではドライブの種別も再確認する
		} else if self.permanent {
			// 確認がローカル向けだった場合は共有の項目に触れない
			if resolve(&self.paths, mapping)?.is_some() {
				return Err(io::ErrorKind::NotConnected.into());
			}
			remove(&self.paths, &identities, ask, &self.completed)?;
		} else {
			// 途中で識別できない項目があれば、確保済みの全件を閉じてシェルには渡さない
			let files = self
				.paths
				.iter()
				.zip(identities)
				.map(|(path, identity)| {
					Ok((retry(path, ask, || identity.verify(path, true))?, identity))
				})
				.collect::<io::Result<_>>()?;
			recycle::run(&self.paths, files)?;
		}
		Ok(self.paths)
	}
}

//------------------------------------------------------------------------------
/** 解決済みの共有フォルダに選択時の末尾名だけを連結します。名前がなければ拒否します */
//------------------------------------------------------------------------------
fn shared_path(folder: &Path, path: &Path) -> io::Result<PathBuf> {
	Ok(folder.join(path.file_name().ok_or(io::ErrorKind::InvalidInput)?))
}

//------------------------------------------------------------------------------
/** 確認時と同じ接続先だけを許し、検査後の再割り当てに影響されない UNC 名を返します */
//------------------------------------------------------------------------------
fn targets(
	paths: &[PathBuf],
	folder: &Path,
	lookup: impl FnOnce(u8) -> io::Result<Option<PathBuf>>,
) -> io::Result<Vec<PathBuf>> {
	// 確認中に接続先が変わった場合は削除先を組み立てない
	if resolve(paths, lookup)?.as_deref() != Some(folder) {
		return Err(io::ErrorKind::NotConnected.into());
	}
	paths.iter().map(|p| shared_path(folder, p)).collect()
}

//------------------------------------------------------------------------------
/**
 * ワーカーで選択順の paths と承認済みの identities を全件照合してから完全削除します。
 * 成功した項目だけを completed に加算します。不一致時は開始せず、実行中の差し替えや失敗では当該項目以降の削除を中止します
 */
//------------------------------------------------------------------------------
fn remove(
	paths: &[PathBuf],
	identities: &[Identity],
	ask: &Ask<'_>,
	completed: &AtomicUsize,
) -> io::Result<()> {
	for (path, expected) in paths.iter().zip(identities).skip(1) {
		expected.verify(path, false)?;
	}
	// 今回すべての承認はこの選択範囲の読み取り専用だけに適用する
	let mut all = false;
	for (path, expected) in paths.iter().zip(identities) {
		force::tree(path, expected, &mut all, ask, completed)?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 改名を禁止したハンドルで削除を予約し、失敗した場合は OS のエラーを返します */
//------------------------------------------------------------------------------
fn dispose(file: &File) -> io::Result<()> {
	let info = win::FILE_DISPOSITION_INFO { DeleteFile: true };
	// SAFETY: DELETE 権限を持つ照合済みのハンドルと初期化済みの構造体全体を同期的に貸す
	let result = unsafe {
		win::SetFileInformationByHandle(
			file.as_raw_handle(),
			win::FileDispositionInfo,
			(&raw const info).cast(),
			size_of::<win::FILE_DISPOSITION_INFO>() as u32,
		)
	};
	// ハンドルによる削除失敗時に同名のパスで再実行しない
	if result == 0 {
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

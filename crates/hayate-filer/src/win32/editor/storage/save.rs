//------------------------------------------------------------------------------
/*!
 * - ファイル: save.rs
 * - 概要: 保存対象を識別し、作業ファイルの検証後に原本と置換します
 * - バージョン: 01.02.00
 * - 作成日: 2026/12/18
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

use std::fs::{self, File};
use std::io;
use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
	Foundation::ERROR_UNABLE_TO_MOVE_REPLACEMENT_2,
	Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom},
	Storage::FileSystem as win,
};

use super::pages::{Index, Source};

/// 同一のパスに別のファイルが現れた場合を、長さや時刻だけに依存せず検出します
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
	/// ボリュームの通し番号とファイル番号の上位・下位です
	id: [u32; 3],
	/// データ本体のバイト数です
	size: [u32; 2],
	/// 記録した最終書込時刻です
	modified: [u32; 2],
	/// 読み取り専用属性の有無です
	readonly: bool,
}

//------------------------------------------------------------------------------
/** Windows のクラウド同期用タグ群だけを許可し、リンクとジャンクションを除外します */
//------------------------------------------------------------------------------
fn cloud_tag(tag: u32) -> bool {
	tag & !0xf000 == windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_CLOUD
}

impl Stamp {
	//------------------------------------------------------------------------------
	/** 開いたハンドル自体を調べ、通常ファイル以外や属性取得失敗なら対象を確定しません */
	//------------------------------------------------------------------------------
	fn read(file: &File) -> io::Result<Self> {
		Self::inspect(file).map(|(stamp, _)| stamp)
	}

	//------------------------------------------------------------------------------
	/** 識別情報と同期属性を返します。再解析タグが未知または取得不能なら拒否します */
	//------------------------------------------------------------------------------
	fn inspect(file: &File) -> io::Result<(Self, bool)> {
		let mut info = win::BY_HANDLE_FILE_INFORMATION::default();
		// SAFETY: 有効な同期ハンドルと、呼び出し中に OS が初期化できる専用の出力領域を渡す
		if unsafe { win::GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
			return Err(io::Error::last_os_error());
		}
		// 最終要素の差し替えで別ファイルを指すリンクやデバイスを編集しない
		if info.dwFileAttributes & (win::FILE_ATTRIBUTE_DEVICE | win::FILE_ATTRIBUTE_DIRECTORY) != 0
		{
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let cloud = info.dwFileAttributes & win::FILE_ATTRIBUTE_REPARSE_POINT != 0;
		if cloud {
			let mut tag = win::FILE_ATTRIBUTE_TAG_INFO::default();
			// SAFETY: 開いたファイルのタグ情報を対応する型とサイズの出力領域で受け取る
			if unsafe {
				win::GetFileInformationByHandleEx(
					file.as_raw_handle(),
					win::FileAttributeTagInfo,
					(&raw mut tag).cast(),
					size_of::<win::FILE_ATTRIBUTE_TAG_INFO>() as u32,
				)
			} == 0
			{
				return Err(io::Error::last_os_error());
			}
			if !cloud_tag(tag.ReparseTag) {
				return Err(io::ErrorKind::InvalidInput.into());
			}
		}
		Ok((
			Self {
				id: [
					info.dwVolumeSerialNumber,
					info.nFileIndexHigh,
					info.nFileIndexLow,
				],
				size: [info.nFileSizeHigh, info.nFileSizeLow],
				modified: [
					info.ftLastWriteTime.dwHighDateTime,
					info.ftLastWriteTime.dwLowDateTime,
				],
				readonly: info.dwFileAttributes & win::FILE_ATTRIBUTE_READONLY != 0,
			},
			cloud,
		))
	}

	//------------------------------------------------------------------------------
	/** 名前の変更は共有し、開いている間は同じ内容へ他のハンドルから書かせません */
	//------------------------------------------------------------------------------
	fn open(path: &Path) -> io::Result<(File, Self)> {
		let file = File::options()
			.read(true)
			.share_mode(win::FILE_SHARE_READ | win::FILE_SHARE_DELETE)
			.custom_flags(win::FILE_FLAG_OPEN_REPARSE_POINT)
			.open(path)?;
		let (stamp, cloud) = Self::inspect(&file)?;
		if cloud {
			drop(file);
			let hydrated = File::options()
				.read(true)
				.share_mode(win::FILE_SHARE_READ | win::FILE_SHARE_DELETE)
				.open(path)?;
			if Self::read(&hydrated)? != stamp {
				return Err(io::ErrorKind::InvalidData.into());
			}
			return Ok((hydrated, stamp));
		}
		Ok((file, stamp))
	}

	//------------------------------------------------------------------------------
	/** 自分の作業名または退避名に限って削除し、別のファイルに替わっていれば触れません */
	//------------------------------------------------------------------------------
	fn remove(self, path: &Path) -> io::Result<()> {
		let file = File::options()
			.access_mode(win::FILE_READ_ATTRIBUTES | win::DELETE)
			.share_mode(win::FILE_SHARE_READ)
			.custom_flags(win::FILE_FLAG_OPEN_REPARSE_POINT)
			.open(path)?;
		let actual = Self::read(&file)?;
		// 名前が同じでも別の作業が取得したものは残す
		if self.id != actual.id {
			return Err(io::ErrorKind::AlreadyExists.into());
		}
		discard(&file)
	}
}

/// 操作開始時に固定した保存先です。置換成功後だけ対象の識別情報を更新します
pub(super) struct Target {
	/// 親ディレクトリを解決済みの絶対パスです
	path: PathBuf,
	/// 原本または最後に確定したファイルの情報です
	pub(super) stamp: Stamp,
}

impl Target {
	//------------------------------------------------------------------------------
	/** ドライブ・共有上の絶対パスを固定し、別ストリームや再解析ポイントは拒否します */
	//------------------------------------------------------------------------------
	pub(super) fn open(path: &Path) -> io::Result<(Self, File)> {
		let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
		// デバイス名前空間・相対パス・途中で終端される名前を置換に使わない
		if !path.is_absolute()
			|| !matches!(path.components().next(),Some(Component::Prefix(p))
				if matches!(p.kind(),Prefix::Disk(_)|Prefix::VerbatimDisk(_)|Prefix::UNC(..)|Prefix::VerbatimUNC(..)))
			|| name.as_encoded_bytes().contains(&b':')
			|| path.as_os_str().as_encoded_bytes().contains(&0)
		{
			return Err(io::ErrorKind::InvalidInput.into());
		}
		// 最終要素はリンクをたどらず開くため、長いパスの解決は親フォルダに限る
		let path = fs::canonicalize(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?.join(name);
		let (file, stamp) = Stamp::open(&path)?;
		Ok((Self { path, stamp }, file))
	}

	//------------------------------------------------------------------------------
	/** 読み取り専用で開いた文書の編集を禁止します。実際の置換権限は保存時にも検査します */
	//------------------------------------------------------------------------------
	pub(super) fn writable(&self) -> bool {
		!self.stamp.readonly
	}

	//------------------------------------------------------------------------------
	/** 保存先を再取得し、属性の変化や同名ファイルへの差し替えを検出したら中止します */
	//------------------------------------------------------------------------------
	fn verify(&self) -> io::Result<File> {
		let (file, actual) = Stamp::open(&self.path)?;
		// 開いた後で属性が切り替わった場合も、読み取り専用を解除しない
		if self.stamp.readonly || actual.readonly {
			return Err(io::ErrorKind::PermissionDenied.into());
		}
		// 別プロセスが既に置換した文書には編集分を適用できない
		if self.stamp != actual {
			return Err(io::ErrorKind::AlreadyExists.into());
		}
		Ok(file)
	}

	//------------------------------------------------------------------------------
	/** 置換後のファイルを開き直します。別ストリームの継承で時刻が変化した場合は本文も再照合します */
	//------------------------------------------------------------------------------
	fn reopen(&mut self, index: &Index) -> io::Result<File> {
		let (mut file, actual) = Stamp::open(&self.path)?;
		// 確定した作業ファイルそのものと確認できる場合にだけ更新時刻の変化を許す
		if self.stamp.id != actual.id || self.stamp.size != actual.size || actual.readonly {
			return Err(io::ErrorKind::AlreadyExists.into());
		}
		// 名前付きストリームがあると、本文が同一でも置換時に最終書込時刻が変わり得る
		if self.stamp.modified != actual.modified
			&& Index::scan(&mut file, index.format)?.checksum != index.checksum
		{
			return Err(io::ErrorKind::InvalidData.into());
		}
		self.stamp = actual;
		Ok(file)
	}

	//------------------------------------------------------------------------------
	/**
	 * 原本と同じフォルダに作業ファイルを排他作成し、検証後に原本を退避して置換します
	 *
	 * # Arguments
	 *
	 * - `self`: 保存先と照合用の識別情報です。置換が確定した時点で識別情報を更新します
	 * - `write`: 作業ファイルを借用して書き込みと同期を行い、再走査した索引を返します
	 *
	 * # Returns
	 *
	 * 保存先の再確認と退避ファイルの削除に成功した場合、開き直したファイルと索引を
	 * `Source` にまとめて返します
	 *
	 * # Errors
	 *
	 * - 競合や書き込み、検証、置換の失敗時は作成済みの作業ファイルの回収を試みます。
	 *   原本の復元や作業ファイルの回収にも失敗した場合は、対象のパスと原因を添えます
	 * - 置換後の再確認や退避ファイルの削除に失敗した場合も `Err` を返します。
	 *   この場合は保存済みであることと退避先を通知し、置換を取り消しません。
	 *   再試行の前に保存先と退避先の状態を確認してください
	 */
	//------------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "規約第8章の関数契約を rustfmt がタブで字下げするため"
	)]
	pub(super) fn save(
		&mut self,
		write: impl FnOnce(&mut File) -> io::Result<Index>,
	) -> io::Result<Source> {
		let original = self.verify()?;
		let work = self.path.with_file_name(work_name()?);
		let backup = work.with_extension("bak");
		let mut file = File::options()
			.read(true)
			.write(true)
			.access_mode(win::FILE_GENERIC_READ | win::FILE_GENERIC_WRITE | win::DELETE)
			.create_new(true)
			.share_mode(0)
			.open(&work)?;
		// 作業ファイルの同期と検証まではハンドルを共有しない。置換 API の前に必ず閉じる
		let staged = write(&mut file).and_then(|index| Ok((index, Stamp::read(&file)?)));
		// 検証完了後だけ作成時のハンドルを解放して置換に進む
		let (index, owner) = match staged {
			Ok(prepared) => prepared,
			Err(error) => {
				// 競合する名前を開き直さず、作成時のハンドルで部分出力を削除する
				return Err(cleanup_error(error, &work, discard(&file)));
			}
		};
		drop(file);
		let result = (|| {
			let (check, staged) = Stamp::open(&work)?;
			// 他の作業ファイルや既存バックアップを今回の保存に流用しない
			if owner.id != staged.id || backup.try_exists()? {
				return Err(io::ErrorKind::AlreadyExists.into());
			}
			drop(check);
			// 同じ原本を開いた編集画面の確定操作同士が競合したら、後から来た保存を止める
			original.try_lock()?;
			let _current = self.verify()?;
			replace(&self.path, &work, &backup, self.stamp)?;
			Ok(staged)
		})();
		drop(original);
		// 確定失敗時だけ、自分が作った作業ファイルを回収する
		let staged = result.map_err(|error| cleanup_error(error, &work, owner.remove(&work)))?;
		// この後の失敗では置換を繰り返さず、保存済みの版と編集用の原本を区別する
		let previous = std::mem::replace(&mut self.stamp, staged);
		let file = self.reopen(&index).map_err(|error| {
			io::Error::other(format!(
				"保存済みですが、保存先を再確認できませんでした（{error}）。原本の退避先は {} です。",
				backup.display()
			))
		})?;
		previous.remove(&backup).map_err(|error| {
			io::Error::other(format!(
				"保存済みですが、退避ファイル {} を削除できませんでした（{error}）。",
				backup.display()
			))
		})?;
		Ok(Source::new(file, index))
	}
}

//------------------------------------------------------------------------------
/** 作成済みまたは ID を照合した作業ファイルをハンドルで削除予約します。別名の再取得はしません */
//------------------------------------------------------------------------------
fn discard(file: &File) -> io::Result<()> {
	let info = win::FILE_DISPOSITION_INFO { DeleteFile: true };
	// SAFETY: DELETE 権限付きの所有ハンドルと、初期化済みの削除要求を同期呼び出し中だけ渡す
	let removed = unsafe {
		win::SetFileInformationByHandle(
			file.as_raw_handle(),
			win::FileDispositionInfo,
			(&raw const info).cast(),
			size_of::<win::FILE_DISPOSITION_INFO>() as u32,
		)
	};
	// 削除できない作業ファイルが残る場合は上位へ返す
	if removed == 0 {
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 後始末にも失敗した場合に限り、元の原因に残存ファイルの場所と削除失敗の原因を添えます */
//------------------------------------------------------------------------------
fn cleanup_error(error: io::Error, work: &Path, cleanup: io::Result<()>) -> io::Error {
	// 作業ファイルを回収できた場合は元の OS エラー番号を維持する
	match cleanup {
		Ok(()) => error,
		Err(cleanup) => io::Error::other(format!(
			"{error}（{} の削除失敗 {cleanup}）",
			work.display()
		)),
	}
}

//------------------------------------------------------------------------------
/** 同じフォルダに並行して行う保存と競合しにくい作業名を返し、乱数取得失敗時は保存を始めません */
//------------------------------------------------------------------------------
fn work_name() -> io::Result<String> {
	let mut nonce = [0; 16];
	// SAFETY: システム乱数を指定し、同期呼び出し中だけ配列全体を書き込み先として貸す
	let status = unsafe {
		BCryptGenRandom(
			null_mut(),
			nonce.as_mut_ptr(),
			nonce.len() as u32,
			BCRYPT_USE_SYSTEM_PREFERRED_RNG,
		)
	};
	// 予測可能な固定名へ切り替えて既存ファイルを巻き込まない
	if status < 0 {
		return Err(io::Error::other(format!("BCryptGenRandom 0x{status:08X}")));
	}
	Ok(format!(
		".hayate-edit-{:032x}.tmp",
		u128::from_le_bytes(nonce)
	))
}

//------------------------------------------------------------------------------
/** 検証済みの絶対パスを終端付き UTF-16 にします。表示文字列への変換を経由しません */
//------------------------------------------------------------------------------
fn wide(path: &Path) -> Vec<u16> {
	path.as_os_str().encode_wide().chain([0]).collect()
}

//------------------------------------------------------------------------------
/** ACL 等の統合失敗を無視せず置換し、退避後の失敗では退避した原本を上書きなしで復元します */
//------------------------------------------------------------------------------
fn replace(path: &Path, work: &Path, backup: &Path, original: Stamp) -> io::Result<()> {
	let (target, temp, previous) = (wide(path), wide(work), wide(backup));
	// SAFETY: 同じフォルダ内の終端付き絶対パスを復帰まで保持し、予約引数は NULL とする
	let saved = unsafe {
		win::ReplaceFileW(
			target.as_ptr(),
			temp.as_ptr(),
			previous.as_ptr(),
			0,
			null(),
			null(),
		)
	};
	// 確定後は作業名での削除や再試行をしない
	if saved != 0 {
		return Ok(());
	}
	let error = io::Error::last_os_error();
	// この失敗だけは原本が退避名に残るので、同一の原本を確認してから戻す
	if error.raw_os_error() == Some(ERROR_UNABLE_TO_MOVE_REPLACEMENT_2 as i32) {
		let restored = Stamp::open(backup).and_then(|(_held, stamp)| {
			// 退避名を他の対象が使用している場合は触れない
			if original.id != stamp.id {
				return Err(io::ErrorKind::AlreadyExists.into());
			}
			// SAFETY: 先の呼び出しと同じ有効な退避・完成パスを渡す。既存の完成名を置き換えない
			if unsafe { win::MoveFileExW(previous.as_ptr(), target.as_ptr(), 0) } == 0 {
				return Err(io::Error::last_os_error());
			}
			Ok(())
		});
		// 復元も失敗した場合は退避ファイルを残し、場所と両方の原因を伝える
		if let Err(restore) = restored {
			return Err(io::Error::other(format!(
				"{error}（{} からの復元失敗 {restore}）",
				backup.display()
			)));
		}
	}
	Err(error)
}

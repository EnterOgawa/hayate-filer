//------------------------------------------------------------------------------
/*!
 * - ファイル: volume.rs
 * - 概要: 同期フォルダーのボリュームラベルとシリアル番号から現在のドライブを特定します。
 * - バージョン: 01.00.00
 * - 作成日: 2026/12/21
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
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::null_mut;

use windows_sys::Win32::{
	Foundation::{ERROR_NO_MEDIA_IN_DRIVE, ERROR_NOT_READY, MAX_PATH},
	Globalization::{CSTR_EQUAL, CompareStringOrdinal},
	Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW},
	System::Diagnostics::Debug::{GetThreadErrorMode, SEM_FAILCRITICALERRORS, SetThreadErrorMode},
};

use super::engine::root_serial;
use crate::win32::rename::valid_name;

/// 一回の調査で読み取ったローカルドライブです。
struct Volume {
	/// 現在割り当てられた大文字の英字です。
	letter: u8,
	/// 終端を含まないボリュームラベルの UTF-16 列です。
	label: Vec<u16>,
	/// ファイルシステムのボリュームシリアル番号です。
	serial: u32,
}

//------------------------------------------------------------------------------
/**
 * 登録ワーカーで既存フォルダーの絶対パスからラベルとシリアル番号を取得します。
 * 名前が空、重複、非ローカル、照会失敗、実体の不一致では登録情報を返しません。
 */
//------------------------------------------------------------------------------
pub(super) fn identify(path: &Path) -> io::Result<(String, u32)> {
	let letter = drive(path)?;
	with_volumes(|volumes| {
		let selected = volumes
			.iter()
			.find(|volume| volume.letter == letter)
			.ok_or(io::ErrorKind::Unsupported)?;
		let label = String::from_utf16(&selected.label).map_err(|_| io::ErrorKind::InvalidInput)?;
		// 登録直後から名前で一意に解決できることを確認する。
		unique_letter(volumes, &label, selected.serial)?;
		verify(path, selected.serial)?;
		Ok((label, selected.serial))
	})
}

//------------------------------------------------------------------------------
/**
 * ワーカーで保存した label と serial を照合し、path のドライブ文字だけを更新して返します。
 * 未接続、同名の複数候補、番号不一致、危険なパスや照会失敗時は元の文字にも戻しません。
 * 登録情報とファイルは変更しません。
 */
//------------------------------------------------------------------------------
pub(super) fn resolve(label: &str, serial: u32, path: &Path) -> io::Result<PathBuf> {
	with_volumes(|volumes| {
		let resolved = replace_letter(volumes, label, serial, path)?;
		verify(&resolved, serial)?;
		Ok(resolved)
	})
}

//------------------------------------------------------------------------------
/** path の各祖先と実体を開き、途中の再解析ポイント、消失、serial と異なる媒体を拒否します。 */
//------------------------------------------------------------------------------
fn verify(path: &Path, serial: u32) -> io::Result<()> {
	// ドライブ列挙後に同じ文字へ別の媒体が割り当てられた場合も停止する。
	if root_serial(path)? != serial {
		return Err(io::ErrorKind::InvalidData.into());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** path のドライブ文字を返し、共有、相対参照、ルート全体や特殊名を拒否します。 */
//------------------------------------------------------------------------------
fn drive(path: &Path) -> io::Result<u8> {
	let mut components = path.components();
	// ドライブ文字を持たない相対パスを現在のディレクトリで補わない。
	let Some(Component::Prefix(prefix)) = components.next() else {
		return Err(io::ErrorKind::InvalidInput.into());
	};
	// 保存形式に合わせて通常のドライブ接頭辞に限定し、機器名や UNC は受け付けない。
	let Prefix::Disk(letter) = prefix.kind() else {
		return Err(io::ErrorKind::InvalidInput.into());
	};
	// 親参照や予約名を補正して別の同期対象に変えない。
	if components.next() != Some(Component::RootDir)
		|| path.file_name().is_none()
		|| components.any(|part| !matches!(part, Component::Normal(name) if valid_name(name)))
	{
		return Err(io::ErrorKind::InvalidInput.into());
	}
	Ok(letter)
}

//------------------------------------------------------------------------------
/** volumes から label と serial を照合し、path の接頭辞と配下の OS 文字列を保って文字を差し替えます。 */
//------------------------------------------------------------------------------
fn replace_letter(
	volumes: &[Volume],
	label: &str,
	serial: u32,
	path: &Path,
) -> io::Result<PathBuf> {
	drive(path)?;
	let letter = unique_letter(volumes, label, serial)?;
	let mut units: Vec<_> = path.as_os_str().encode_wide().collect();
	// 検査済みの接頭辞にある英字だけを変更し、名前を Unicode 変換や再結合で変えない。
	units[0] = u16::from(letter);
	Ok(OsString::from_wide(&units).into())
}

//------------------------------------------------------------------------------
/**
 * volumes の中で label が一意で serial も一致するドライブ文字を返します。
 * 大文字小文字を区別せず、番号で同名の複数候補を絞り込むことはしません。
 */
//------------------------------------------------------------------------------
fn unique_letter(volumes: &[Volume], label: &str, serial: u32) -> io::Result<u8> {
	// ラベル未設定のドライブや埋め込み NUL を持つ登録は追跡しない。
	if label.trim().is_empty() || label.contains('\0') {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let label: Vec<_> = label.encode_utf16().collect();
	let count = i32::try_from(label.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
	let mut found = None;
	// 最初の一致で終了せず、別の文字に同名のドライブがないことを確かめる。
	for volume in volumes {
		// 序数比較の対象を同じ UTF-16 長に限定する。
		if volume.label.len() != label.len() {
			continue;
		}
		// SAFETY: 両配列は count 個の UTF-16 単位を持ち、同期照合が戻るまで生存する。
		let order =
			unsafe { CompareStringOrdinal(label.as_ptr(), count, volume.label.as_ptr(), count, 1) };
		// 比較失敗は不一致扱いにせず、重複の見落としを防ぐ。
		if order == 0 {
			return Err(io::Error::last_os_error());
		}
		// シリアル番号の一致する候補が先に見つかった場合でも重複を優先する。
		if order == CSTR_EQUAL && found.replace(volume).is_some() {
			return Err(io::ErrorKind::AlreadyExists.into());
		}
	}
	let volume = found.ok_or(io::ErrorKind::NotFound)?;
	// 同じラベルが別の媒体に付け直されていても採用しない。
	if volume.serial != serial {
		return Err(io::ErrorKind::InvalidData.into());
	}
	Ok(volume.letter)
}

//------------------------------------------------------------------------------
/**
 * 呼び出したワーカーだけで媒体挿入のダイアログを抑止し、列挙結果を inspect に貸します。
 * 列挙や検査の成否にかかわらず元のモードへ戻し、設定・復元失敗時も照合を成立させません。
 */
//------------------------------------------------------------------------------
fn with_volumes<T>(inspect: impl FnOnce(&[Volume]) -> io::Result<T>) -> io::Result<T> {
	// SAFETY: 呼び出しスレッドのエラーモードを値で取得し、別スレッドには渡さない。
	let previous = unsafe { GetThreadErrorMode() };
	// 既に抑止されていればスレッドの設定を変更せずに照会する。
	if previous & SEM_FAILCRITICALERRORS != 0 {
		return inspect(&enumerate()?);
	}
	// SAFETY: 現在のモードへ定義済みのフラグを追加し、省略可能な出力を使わない。
	if unsafe { SetThreadErrorMode(previous | SEM_FAILCRITICALERRORS, null_mut()) } == 0 {
		return Err(io::Error::last_os_error());
	}
	let result = enumerate().and_then(|volumes| inspect(&volumes));
	// SAFETY: 取得時と同じスレッドに元のモードを戻す。照会にも失敗した場合は先の原因を保つ。
	if unsafe { SetThreadErrorMode(previous, null_mut()) } == 0 && result.is_ok() {
		return Err(io::Error::last_os_error());
	}
	result
}

//------------------------------------------------------------------------------
/**
 * 媒体挿入の表示を抑止したワーカーで、現在接続されたローカル媒体を列挙します。
 * 空のカードリーダーを除き、ボリューム照会失敗時は不完全な一覧を返しません。
 */
//------------------------------------------------------------------------------
fn enumerate() -> io::Result<Vec<Volume>> {
	// SAFETY: ドライブ割り当てのビットマスクを値で取得する。
	let mask = unsafe { GetLogicalDrives() };
	// 列挙失敗を全ドライブの切断とは扱わない。
	if mask == 0 {
		return Err(io::Error::last_os_error());
	}
	let mut volumes = Vec::new();
	// 割り当て済みの A から Z までを一回ずつ調べ、登録時の文字を優先しない。
	for letter in (b'A'..=b'Z').filter(|letter| mask & (1 << (letter - b'A')) != 0) {
		let root = [u16::from(letter), 58, 92, 0];
		// 固定、リムーバブル、RAM ディスクだけを対象とし、ネットワークや光学媒体は照会しない。
		// SAFETY: 末尾の区切りと NUL を含むドライブルートを同期呼び出し中だけ貸す。
		if !matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 6) {
			continue;
		}
		let mut label = [0u16; MAX_PATH as usize + 1];
		let mut serial = 0;
		// SAFETY: 終端付きルートと、指定文字数のラベル領域、番号の書込先を同期照会中だけ渡す。
		// 取得しない省略可能な出力はすべて NULL とし、対応する長さも 0 にする。
		let ok = unsafe {
			GetVolumeInformationW(
				root.as_ptr(),
				label.as_mut_ptr(),
				MAX_PATH + 1,
				&mut serial,
				null_mut(),
				null_mut(),
				null_mut(),
				0,
			)
		};
		// 媒体のないスロットを候補に含めず、その他の障害は呼び出し側へ通知する。
		if ok == 0 {
			let error = io::Error::last_os_error();
			// 挿入されていない媒体はラベルの重複候補にならない。
			if matches!(
				error
					.raw_os_error()
					.and_then(|code| u32::try_from(code).ok()),
				Some(ERROR_NOT_READY | ERROR_NO_MEDIA_IN_DRIVE)
			) {
				continue;
			}
			return Err(error);
		}
		let end = label
			.iter()
			.position(|&ch| ch == 0)
			.ok_or(io::ErrorKind::InvalidData)?;
		volumes.push(Volume {
			letter,
			label: label[..end].to_vec(),
			serial,
		});
	}
	Ok(volumes)
}

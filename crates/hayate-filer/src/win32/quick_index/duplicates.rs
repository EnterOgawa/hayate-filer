//------------------------------------------------------------------------------
/*!
 * - ファイル: duplicates.rs
 * - 概要: 同じサイズの通常ファイルだけを調べ、全バイトが一致した別実体をグループにします。
 * - バージョン: 01.00.00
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

use std::cmp::Reverse;
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read, Seek};
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use std::sync::atomic::Ordering;

use windows_sys::Win32::Storage::FileSystem as fs;

use super::catalog::{Entry, Progress, Results};
use crate::win32::hash::Sha256;

// 同時に開く二つのファイルで固定長の領域を再利用する。
const BUFFER: usize = 256 * 1024;

/// ボリューム番号とファイル番号で同一ファイルの別名を識別します。
type Identity = [u32; 3];

//------------------------------------------------------------------------------
/**
 * 条件に合った通常ファイルの `results` を、同一内容の組だけに絞ります。容量の大きい組から表示します。
 * `progress` で停止を確認し、個別の未読や競合は除外数に加算します。中止または初期化失敗時は呼び出し元が結果を破棄します。
 */
//------------------------------------------------------------------------------
pub(super) fn verify(results: &mut Results, progress: &Progress) -> io::Result<()> {
	let mut candidates = std::mem::take(&mut results.rows);
	let catalog = std::sync::Arc::clone(&results.catalog);
	candidates.sort_unstable_by_key(|&id| Reverse(catalog.entry(id).bytes));
	let mut sha = Sha256::new()?;
	let mut buffer = vec![0; BUFFER * 2];
	// 一件しかないサイズでは本文を開かない。同じサイズのまとまりだけで作業領域を再利用する。
	for same_size in candidates.chunk_by(|&a, &b| catalog.entry(a).bytes == catalog.entry(b).bytes)
	{
		progress.check()?;
		// 個別ファイルには重複の相手がない。
		if same_size.len() < 2 {
			continue;
		}
		let bytes = results
			.catalog
			.entry(same_size[0])
			.bytes
			.ok_or(io::ErrorKind::InvalidData)?;
		// 二件だけなら一往復で全バイトを照合する。空ファイルも別実体かどうかは必ず調べる。
		if same_size.len() == 2 || bytes == 0 {
			compare_group(results, same_size, bytes, &mut buffer, progress)?;
			continue;
		}
		// 多数の同サイズファイルを総当たりで読み直さないよう、このサイズ内だけで候補を縮める。
		let mut digests = Vec::with_capacity(same_size.len());
		// 各候補を順に開き、サイズと時刻を再確認できたものだけを計算する。
		for &id in same_size {
			progress.check()?;
			let digest = open(&results.catalog.entry(id))
				.and_then(|(file, _)| sha.digest(file, &progress.stop));
			// 中止の場合は続行せず、個別の読み取り失敗だけを除外数に含める。
			match digest {
				Ok(value) => digests.push((value, id)),
				Err(_) => {
					progress.check()?;
					results.skipped += 1;
				}
			}
			progress.checked.fetch_add(1, Ordering::Relaxed);
		}
		digests.sort_unstable();
		// ハッシュだけでは一致とせず、最後に同じバイト列であることを確認する。
		for matching in digests.chunk_by(|a, b| a.0 == b.0) {
			progress.check()?;
			// 候補が一件に絞られた内容は再読しない。
			if matching.len() >= 2 {
				let ids: Vec<_> = matching.iter().map(|&(_, id)| id).collect();
				compare_group(results, &ids, bytes, &mut buffer, progress)?;
			}
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * `ids` 内で先頭の読めたファイルを固定し、同じ長さ `bytes` の候補を `buffer` で照合して `results` へ加えます。
 * 読めないファイルとハードリンクを除外し、`progress` が中止を示した場合は未確定結果ごと破棄させます。
 */
//------------------------------------------------------------------------------
fn compare_group(
	results: &mut Results,
	ids: &[u32],
	bytes: u64,
	buffer: &mut [u8],
	progress: &Progress,
) -> io::Result<()> {
	let mut identities = HashSet::new();
	let mut reference = None;
	let group = results.groups.last().copied().unwrap_or(0) + 1;
	// 比較元を固定している間は書き込みと削除を共有せず、比較相手は一件ずつ閉じる。
	for &id in ids {
		progress.check()?;
		progress.checked.fetch_add(1, Ordering::Relaxed);
		// 変更された項目を除き、他の候補の確認を続ける。
		let Ok((mut file, identity)) = open(&results.catalog.entry(id)) else {
			results.skipped += 1;
			continue;
		};
		// 同じ実体を別の重複ファイルとして数えない。
		if identity.is_some_and(|key| !identities.insert(key)) {
			results.skipped += 1;
			continue;
		}
		// 最初の候補は比較元としてハンドルを保持し、結果への登録は保留する。
		let Some((first, original)) = &mut reference else {
			reference = Some((id, file));
			continue;
		};
		// 二つ目の異なる実体と一致した時点で初めて基準ファイルも掲載する。
		match identical(original, &mut file, bytes, buffer, progress) {
			Ok(true) => {
				// 同じ組に三件以上ある場合でも基準ファイルは一度だけ表示する。
				if results.groups.last() != Some(&group) {
					results.rows.push(*first);
					results.groups.push(group);
				}
				results.rows.push(id);
				results.groups.push(group);
			}
			Ok(false) => {}
			Err(_) => {
				progress.check()?;
				results.skipped += 1;
			}
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * `entry` が索引時と同じサイズ・時刻の通常ファイルであれば読み取り専用で開きます。
 * ハードリンクを識別できない場合と競合時はハンドルを閉じて失敗し、変更は加えません。
 */
//------------------------------------------------------------------------------
fn open(entry: &Entry<'_>) -> io::Result<(File, Option<Identity>)> {
	let file = File::options()
		.read(true)
		.share_mode(fs::FILE_SHARE_READ)
		.custom_flags(fs::FILE_FLAG_SEQUENTIAL_SCAN | fs::FILE_FLAG_OPEN_REPARSE_POINT)
		.open(entry.folder.join(entry.name))?;
	let mut info = fs::BY_HANDLE_FILE_INFORMATION::default();
	// SAFETY: 自分で開いたファイルを借り、同期呼び出しの間だけ情報構造体を書き込み用に渡す。
	if unsafe { fs::GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
		return Err(io::Error::last_os_error());
	}
	let bytes = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
	let modified = (u64::from(info.ftLastWriteTime.dwHighDateTime) << 32)
		| u64::from(info.ftLastWriteTime.dwLowDateTime);
	// 索引が古い場合や最終要素がリンクに差し替わった場合は照合しない。
	if info.dwFileAttributes
		& (fs::FILE_ATTRIBUTE_DIRECTORY
			| fs::FILE_ATTRIBUTE_REPARSE_POINT
			| fs::FILE_ATTRIBUTE_DEVICE)
		!= 0
		|| Some(bytes) != entry.bytes
		|| modified != entry.modified
	{
		return Err(io::ErrorKind::InvalidData.into());
	}
	// 複数の名前を持つ実体だけ識別番号を保持する。
	let identity = if info.nNumberOfLinks > 1 {
		// 同一性が分からない項目を別実体として表示しない。
		if info.nFileIndexHigh == 0 && info.nFileIndexLow == 0 {
			return Err(io::ErrorKind::Unsupported.into());
		}
		Some([
			info.dwVolumeSerialNumber,
			info.nFileIndexHigh,
			info.nFileIndexLow,
		])
	} else {
		None
	};
	Ok((file, identity))
}

//------------------------------------------------------------------------------
/** `left` の位置を戻し、先頭にある `right` と `bytes` バイトを `buffer` で分割比較します。末尾まで一致すれば真、中止・短い読込はエラーです。 */
//------------------------------------------------------------------------------
fn identical(
	left: &mut File,
	right: &mut File,
	mut bytes: u64,
	buffer: &mut [u8],
	progress: &Progress,
) -> io::Result<bool> {
	left.rewind()?;
	let (a, b) = buffer.split_at_mut(BUFFER);
	// 読み取りごとに停止を確認し、異なる位置が見つかれば残りを読み込まない。
	while bytes != 0 {
		progress.check()?;
		let count = bytes.min(BUFFER as u64) as usize;
		left.read_exact(&mut a[..count])?;
		right.read_exact(&mut b[..count])?;
		// 比較位置より後のバイト列を読まなくても不一致が確定する。
		if a[..count] != b[..count] {
			return Ok(false);
		}
		bytes -= count as u64;
	}
	Ok(true)
}

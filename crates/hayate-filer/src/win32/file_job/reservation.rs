//------------------------------------------------------------------------------
/*!
 * - ファイル: reservation.rs
 * - 概要: 実行中の操作の対象をパス単位で予約します
 * - バージョン: 01.00.00
 * - 作成日: 2026/12/29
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

use std::{
	collections::BTreeSet,
	io,
	path::{Path, PathBuf},
	sync::{Arc, Mutex, Weak},
};

/// 実行中の処理だけを参照し、最後の所有者が離れた時点で予約を解除します
static ACTIVE: Mutex<Vec<Weak<Reservation>>> = Mutex::new(Vec::new());

/// 同じコピー元から別の場所へは同時に読み出せます
#[derive(Default)]
pub(in crate::win32) struct Reservation {
	/// 読み取り専用の対象です
	read: BTreeSet<PathBuf>,
	/// 作成、置換、削除または移動する対象です
	write: BTreeSet<PathBuf>,
}

//------------------------------------------------------------------------------
/** 比較だけに使うキーを作成します。実際のファイル操作には元のパスを使います */
//------------------------------------------------------------------------------
fn key(path: &Path) -> PathBuf {
	let name = path.to_string_lossy().replace('/', "\\").to_lowercase();
	if let Some(tail) = name.strip_prefix(r"\\?\unc\") {
		return PathBuf::from(format!(r"\\{tail}"));
	}
	PathBuf::from(name.strip_prefix(r"\\?\").unwrap_or(&name))
}

//------------------------------------------------------------------------------
/** 親子関係または一致をコンポーネント単位で検索します */
//------------------------------------------------------------------------------
fn contains(set: &BTreeSet<PathBuf>, path: &Path) -> bool {
	path.ancestors().any(|p| set.contains(p))
		|| set
			.range(path.to_owned()..)
			.next()
			.is_some_and(|p| p.starts_with(path))
}

impl Reservation {
	//------------------------------------------------------------------------------
	/** paths を更新対象として確保します。競合時には既存の処理を維持します */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn change<'a>(
		paths: impl IntoIterator<Item = &'a Path>,
	) -> io::Result<Arc<Self>> {
		Self {
			write: paths.into_iter().map(key).collect(),
			..Self::default()
		}
		.reserve()
	}

	//------------------------------------------------------------------------------
	/** sources と destination 直下の同名項目をまとめて確保します。移動時は転送元も排他します */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn transfer(
		sources: &[PathBuf],
		destination: &Path,
		moving: bool,
	) -> io::Result<Arc<Self>> {
		let mut scope = Self::default();
		for source in sources {
			let name = source.file_name().ok_or(io::ErrorKind::InvalidInput)?;
			scope.write.insert(key(&destination.join(name)));
			if moving {
				scope.write.insert(key(source));
			} else {
				scope.read.insert(key(source));
			}
		}
		scope.reserve()
	}

	//------------------------------------------------------------------------------
	/** 予約中の対象と重なる改名などを判定します。ファイルシステムにはアクセスしません */
	//------------------------------------------------------------------------------
	pub(super) fn occupied(path: &Path) -> bool {
		let path = key(path);
		ACTIVE
			.lock()
			.unwrap_or_else(|e| e.into_inner())
			.iter()
			.filter_map(Weak::upgrade)
			.any(|job| contains(&job.write, &path) || contains(&job.read, &path))
	}

	//------------------------------------------------------------------------------
	/** 一括で競合を検査し、成功時だけ所有権を返します。ロック中には入出力しません */
	//------------------------------------------------------------------------------
	fn reserve(self) -> io::Result<Arc<Self>> {
		let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
		active.retain(|r| r.strong_count() != 0);
		for other in active.iter().filter_map(Weak::upgrade) {
			if self
				.write
				.iter()
				.any(|p| contains(&other.write, p) || contains(&other.read, p))
				|| self.read.iter().any(|p| contains(&other.write, p))
			{
				return Err(io::Error::from_raw_os_error(32));
			}
		}
		let scope = Arc::new(self);
		active.push(Arc::downgrade(&scope));
		Ok(scope)
	}
}

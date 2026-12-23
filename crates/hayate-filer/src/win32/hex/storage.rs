//------------------------------------------------------------------------------
/*!
 * - ファイル: storage.rs
 * - 概要: バイナリエディターの部分読み込みと変更箇所の照合、上書き、復元を行います。
 * - バージョン: 01.00.00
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

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, Prefix};

use windows_sys::Win32::Storage::FileSystem::{
	FILE_ATTRIBUTE_DEVICE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
	FILE_SHARE_READ, FILE_SHARE_WRITE,
};

use super::model::Changes;

// 連続する差分をまとめて読み書きする単位の上限（byte）。離れた位置の間は読み書きしない。
const BLOCK_SIZE: usize = 64 * 1024;

/// ワーカーが終了まで保持する編集対象です。保存のたびに名前から開き直しません。
pub(super) struct Document {
	/// 開いた対象とファイル位置を所有し、破棄時に共有制限とともに解放します。
	file: File,
	/// 開いたときの論理長（byte）。上書き保存では長さを変えません。
	length: u64,
	/// 書き込み権限を取得でき、かつ復元失敗で編集を停止していなければ真です。
	writable: bool,
}

impl Document {
	//------------------------------------------------------------------------------
	/**
	 * 選択した通常ファイルをワーカー上で開き、本文はまだ読みません。
	 *
	 * # Arguments
	 *
	 * - `path`: 操作開始時に確定したドライブまたは共有上の絶対パス。
	 *
	 * # Returns
	 *
	 * 外部からの書き込みと削除を共有しない編集用ハンドルを所有します。
	 * 編集用に開けない場合は既存の書き手とも共有できる読み取り専用の文書を返します。
	 *
	 * # Errors
	 *
	 * デバイス、別ストリーム、末尾の再解析ポイント、読み出せない対象は拒否します。
	 * 失敗時はハンドルを解放し、ファイルを作成・変更しません。
	 */
	//------------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "規約の関数契約を rustfmt がタブで字下げするため"
	)]
	pub(super) fn open(path: &Path) -> io::Result<Self> {
		// デバイス名前空間や選択項目以外のストリームに編集操作を向けない。
		if !path.is_absolute()
			|| !matches!(
				path.components().next(),
				Some(Component::Prefix(prefix))
					if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)
						| Prefix::UNC(..) | Prefix::VerbatimUNC(..))
			)
			|| path
				.file_name()
				.is_none_or(|name| name.as_encoded_bytes().contains(&b':'))
		{
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let mut options = File::options();
		options
			.read(true)
			.write(true)
			.share_mode(FILE_SHARE_READ)
			.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
		// 共有違反や書き込み権限不足でも閲覧できる場合がある。後から編集用には昇格しない。
		let (file, writable) = match options.open(path) {
			Ok(file) => (file, true),
			Err(_) => (
				options
					.write(false)
					.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
					.open(path)?,
				false,
			),
		};
		let metadata = file.metadata()?;
		// 選択後にリンク等へ差し替えられても、別のファイルへ書き込まない。
		if !metadata.is_file()
			|| metadata.file_attributes() & (FILE_ATTRIBUTE_DEVICE | FILE_ATTRIBUTE_REPARSE_POINT)
				!= 0
		{
			return Err(io::ErrorKind::InvalidInput.into());
		}
		Ok(Self {
			file,
			length: metadata.len(),
			writable: writable && !metadata.permissions().readonly(),
		})
	}

	//------------------------------------------------------------------------------
	/** 開いたときの論理長をバイト単位で返します。空ファイルでは 0 です。 */
	//------------------------------------------------------------------------------
	pub(super) fn len(&self) -> u64 {
		self.length
	}

	//------------------------------------------------------------------------------
	/** 現在のハンドルで保存を試みてよい場合に限り真を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn writable(&self) -> bool {
		self.writable
	}

	//------------------------------------------------------------------------------
	/**
	 * 先頭を 0 とするバイト位置 `start` から表示用の `count` バイトまでを返します。
	 * 末尾で短縮し、末尾以降は空です。確保失敗、読み取り専用での外部切り詰め、
	 * I/O 失敗では途中までの内容を返さず、次回の要求は改めて絶対位置から読みます。
	 */
	//------------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "規約の関数契約を rustfmt がタブで字下げするため"
	)]
	pub(super) fn read(&mut self, start: u64, count: usize) -> io::Result<Vec<u8>> {
		let remaining = usize::try_from(self.length.saturating_sub(start)).unwrap_or(usize::MAX);
		let size = count.min(remaining);
		// 論理末尾の外側に対する不要なシークや位置の桁あふれを避ける。
		if size == 0 {
			return Ok(Vec::new());
		}
		let mut bytes = Vec::new();
		bytes.try_reserve_exact(size).map_err(io::Error::other)?;
		bytes.resize(size, 0);
		self.file.seek(SeekFrom::Start(start))?;
		self.file.read_exact(&mut bytes)?;
		Ok(bytes)
	}

	//------------------------------------------------------------------------------
	/**
	 * 変更予定の全範囲を照合してから、元と異なるバイトだけを同じ位置に上書きします。
	 *
	 * # Arguments
	 *
	 * - `changes`: 先頭からのバイト位置に対応する元の値と新しい値。保存中も保持します。
	 *
	 * # Returns
	 *
	 * 差分が空、または書き込み、同期、変更箇所の再照合に成功したときだけ成功を返します。
	 *
	 * # Errors
	 *
	 * 読み取り専用、範囲外、長さや元の値の不一致、事前検査の失敗では変更しません。
	 * 書き込み開始後の失敗では対象範囲だけを復元します。復元も失敗した場合は
	 * 両方のエラーを返し、部分変更が残り得るため以降の保存を拒否します。
	 */
	//------------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "規約の関数契約を rustfmt がタブで字下げするため"
	)]
	pub(super) fn save(&mut self, changes: &Changes) -> io::Result<()> {
		// 空の差分には書き込み権限も同期も不要。
		let Some((&last, _)) = changes.last_key_value() else {
			return Ok(());
		};
		// 先に末尾を検査し、復元時を含めてファイルの延長を禁止する。
		if last >= self.length {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		// 読み取り専用で開いた文書や復元に失敗した文書を編集用に戻さない。
		if !self.writable {
			return Err(io::ErrorKind::PermissionDenied.into());
		}
		let metadata = self.file.metadata()?;
		// ハンドル取得後に読み取り専用属性が設定された場合にも保存しない。
		if metadata.permissions().readonly() {
			return Err(io::ErrorKind::PermissionDenied.into());
		}
		// サイズが変わった状態で部分的に一致するデータへ差分を当てない。
		if metadata.len() != self.length {
			return Err(io::ErrorKind::InvalidData.into());
		}
		let mut buffer = [0; BLOCK_SIZE];
		runs(changes, self.length, |offset, original, _| {
			self.verify(offset, original, &mut buffer)
		})?;

		let mut attempted_end = 0;
		let result = runs(changes, self.length, |offset, _, updated| {
			self.file.seek(SeekFrom::Start(offset))?;
			// 短い書き込みの後で失敗しても、今回の範囲を復元対象に含める。
			attempted_end = offset + updated.len() as u64;
			self.file.write_all(updated)
		})
		.and_then(|()| self.file.sync_all())
		.and_then(|()| {
			runs(changes, self.length, |offset, _, updated| {
				self.verify(offset, updated, &mut buffer)
			})
		});
		// 書き込み前のシーク失敗では復元のための書き込みも行わない。
		match result {
			Err(error) if attempted_end != 0 => Err(self.restore(changes, attempted_end, error)),
			other => other,
		}
	}

	//------------------------------------------------------------------------------
	/** `offset` から `buffer` に読み、`expected` との相違や I/O 失敗を返します。 */
	//------------------------------------------------------------------------------
	fn verify(
		&mut self,
		offset: u64,
		expected: &[u8],
		buffer: &mut [u8; BLOCK_SIZE],
	) -> io::Result<()> {
		let actual = &mut buffer[..expected.len()];
		self.file.seek(SeekFrom::Start(offset))?;
		self.file.read_exact(actual)?;
		// 競合の診断にはファイル内容を含めない。
		if actual != expected {
			return Err(io::ErrorKind::InvalidData.into());
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** `end` 未満を `changes` から戻し、失敗時は `cause` に復元エラーを添えて編集を止めます。 */
	//------------------------------------------------------------------------------
	fn restore(&mut self, changes: &Changes, end: u64, cause: io::Error) -> io::Error {
		let mut buffer = [0; BLOCK_SIZE];
		let mut first_failure = None;
		let result = runs(changes, end, |offset, original, _| {
			// 例えば範囲ロックで拒否され、元のままだと確認できた範囲には再度書き込まない。
			if self.verify(offset, original, &mut buffer).is_ok() {
				return Ok(());
			}
			let result = self
				.file
				.seek(SeekFrom::Start(offset))
				.and_then(|_| self.file.write_all(original))
				.and_then(|()| self.verify(offset, original, &mut buffer));
			// 一部が復元不能でも、残りの範囲は可能な限り元へ戻す。
			if let Err(error) = result {
				first_failure.get_or_insert(error);
			}
			Ok(())
		})
		.and_then(|()| self.file.sync_all());
		// 最初に失敗した範囲の診断を優先し、全範囲を書き戻せた場合は同期結果で判定する。
		if let Some(error) = first_failure.or_else(|| result.err()) {
			self.writable = false;
			return io::Error::other(format!(
				"保存失敗（{cause}）。復元にも失敗しました（{error}）。一部の変更が残る可能性があります。"
			));
		}
		cause
	}
}

//------------------------------------------------------------------------------
/**
 * `changes` の `end` 未満の位置を昇順にたどり、連続した差分だけをまとめます。
 * `visit` には先頭バイト位置、元の列、新しい列を渡し、失敗時はその位置で停止します。
 * 作業領域はファイルの長さや差分数によらず固定です。
 */
//------------------------------------------------------------------------------
fn runs(
	changes: &Changes,
	end: u64,
	mut visit: impl FnMut(u64, &[u8], &[u8]) -> io::Result<()>,
) -> io::Result<()> {
	let mut original = [0; BLOCK_SIZE];
	let mut updated = [0; BLOCK_SIZE];
	// 値が元へ戻っている位置は隣の編集範囲にも含めず、書き込み対象から除く。
	let mut entries = changes
		.range(..end)
		.filter(|(_, (old, new))| old != new)
		.peekable();
	// 先頭バイトを取り出し、残りがなくなるまで連続した範囲単位で処理する。
	while let Some((&offset, &(old, new))) = entries.next() {
		original[0] = old;
		updated[0] = new;
		let mut size = 1;
		// 隙間があれば次の範囲に回す。現在の末尾は end 未満なので次の位置は u64 に収まる。
		while size < BLOCK_SIZE
			&& let Some((_, &(old, new))) =
				entries.next_if(|(next, _)| **next == offset + size as u64)
		{
			original[size] = old;
			updated[size] = new;
			size += 1;
		}
		visit(offset, &original[..size], &updated[..size])?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: secure.rs
 * - 概要: 登録先と設定を一緒に認証付き暗号で保護します。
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

use super::{MAX, Restore, Stage};
use crate::win32::ftp;
use ring::{
	aead, pbkdf2,
	rand::{SecureRandom, SystemRandom},
};
use std::{
	io,
	num::NonZeroU32,
	path::{Path, PathBuf},
};
use zeroize::Zeroizing;

const MAGIC: &[u8; 5] = b"HFBK\x02";
const HEADER: usize = MAGIC.len() + 16 + aead::NONCE_LEN;
pub(super) const LIMIT: usize = MAX * 2 + HEADER + 4 + aead::MAX_TAG_LEN;

/// 終了時まで保持するのは復元先の Windows ユーザー用に保護し直したファイルだけです。
pub(super) struct Remote {
	/// 承認の取消時と確定後に一時ファイルを回収します。
	pub(super) stage: Stage,
	/// アプリ側で決めた登録ファイルと資格情報フォルダの名前です。
	pub(super) names: Vec<PathBuf>,
}

/** 版2の識別子だけを確認します。内容の使用には認証成功が必要です。 */
pub(super) fn protected(bytes: &[u8]) -> bool {
	bytes.starts_with(MAGIC)
}

/** 版2の固定長ヘッダからソルトと nonce を取り出し、今回だけの鍵を導出します。
 * 空のパスワードと未知の版を拒否し、作業用の鍵は戻る際に消去します。
 */
fn key(header: &[u8], password: &str) -> io::Result<(aead::LessSafeKey, aead::Nonce)> {
	if header.len() != HEADER || !protected(header) || password.is_empty() {
		return Err(io::ErrorKind::InvalidData.into());
	}
	let (salt, nonce) = header[MAGIC.len()..].split_at(16);
	let mut raw = Zeroizing::new([0u8; 32]);
	pbkdf2::derive(
		pbkdf2::PBKDF2_HMAC_SHA256,
		NonZeroU32::new(600_000).ok_or(io::ErrorKind::InvalidInput)?,
		salt,
		password.as_bytes(),
		raw.as_mut(),
	);
	let key = aead::UnboundKey::new(&aead::AES_256_GCM, raw.as_ref())
		.map_err(|_| io::ErrorKind::InvalidData)?;
	let nonce =
		aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| io::ErrorKind::InvalidData)?;
	Ok((aead::LessSafeKey::new(key), nonce))
}

/** 通常版の圧縮データと登録情報を一括で暗号化します。失敗時は出力せず平文を消去します。 */
pub(super) fn seal(
	settings: &[u8],
	sites: &[u8],
	password: &str,
) -> io::Result<Zeroizing<Vec<u8>>> {
	if settings.len() > MAX || sites.len() > MAX {
		return Err(io::ErrorKind::InvalidData.into());
	}
	let mut header = [0u8; HEADER];
	header[..MAGIC.len()].copy_from_slice(MAGIC);
	SystemRandom::new()
		.fill(&mut header[MAGIC.len()..])
		.map_err(|_| io::ErrorKind::Other)?;
	let (key, nonce) = key(&header, password)?;
	let mut bytes = Zeroizing::new(Vec::with_capacity(
		HEADER + 4 + settings.len() + sites.len() + aead::MAX_TAG_LEN,
	));
	bytes.extend_from_slice(&header);
	bytes.extend_from_slice(&(settings.len() as u32).to_le_bytes());
	bytes.extend_from_slice(settings);
	bytes.extend_from_slice(sites);
	let tag = key
		.seal_in_place_separate_tag(nonce, aead::Aad::from(header), &mut bytes[HEADER..])
		.map_err(|_| io::ErrorKind::Other)?;
	bytes.extend_from_slice(tag.as_ref());
	Ok(bytes)
}

/** ワーカーで全体を認証後にだけ項目を読みます。誤入力・破損時に既存の登録は変更しません。 */
pub(super) fn open(
	base: &Path,
	mut bytes: Zeroizing<Vec<u8>>,
	password: &str,
) -> io::Result<Restore> {
	let invalid = io::ErrorKind::InvalidData;
	let (header, body) = bytes.split_at_mut_checked(HEADER).ok_or(invalid)?;
	let (key, nonce) = key(header, password)?;
	let plain = key
		.open_in_place(nonce, aead::Aad::from(&*header), body)
		.map_err(|_| invalid)?;
	let (length, rest) = plain.split_first_chunk::<4>().ok_or(invalid)?;
	let (settings, sites) = rest
		.split_at_checked(u32::from_le_bytes(*length) as usize)
		.ok_or(invalid)?;
	if settings.len() > MAX || sites.len() > MAX {
		return Err(invalid.into());
	}
	let mut restore = Restore::decode(settings)?;
	restore.stage(base)?;
	let stage = Stage::create(base)?;
	let names = ftp::backup::stage(&stage.0, sites)?;
	restore.remote = Some(Remote { stage, names });
	Ok(restore)
}

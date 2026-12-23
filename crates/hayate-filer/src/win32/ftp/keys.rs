//------------------------------------------------------------------------------
/*!
 * - ファイル: keys.rs
 * - 概要: SFTP 認証用の PuTTY PPK と OpenSSH の秘密鍵をワーカーで読み込みます。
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

use std::{
	fs::File,
	io::{self, Read},
	path::{Component, Path, Prefix},
};

use russh::keys::{Algorithm, PrivateKey, ssh_key::Kdf};
use zeroize::Zeroizing;

// 選択を誤った大容量ファイルの読み込みを防ぐ上限（バイト）。
const KEY_LIMIT: u64 = 1 << 20;
// 鍵ファイルで指定できる復号負荷の上限。Argon2 のメモリ量と延べ処理量は KiB。
const ARGON_MEMORY_LIMIT: u32 = 256 << 10;
const ARGON_WORK_LIMIT: u64 = 4 << 20;
const BCRYPT_ROUND_LIMIT: u32 = 4096;

//------------------------------------------------------------------------------
/**
 * 接続ワーカーで `path` の通常ファイルを一度だけ開き、復号した秘密鍵の所有権を返します。
 * `password` は当該接続のパスフレーズを借用し、暗号化していない鍵では空にできます。
 *
 * # Errors
 *
 * ドライブの絶対パス以外、読み込み失敗、サイズ異常、未対応形式、復号失敗では鍵を返しません。
 * 元ファイルと設定は変更せず、読み込みバッファを消去します。診断にパスや鍵の内容を含めません。
 */
//------------------------------------------------------------------------------
pub(super) fn load(path: &str, password: &str) -> io::Result<PrivateKey> {
	let path = Path::new(path);
	// 取り込まれた接続情報から UNC・デバイス・実行位置に依存する相対パスを開かない。
	if !is_drive_path(path) {
		return Err(io::Error::new(
			io::ErrorKind::InvalidInput,
			"SFTP KEY (path)",
		));
	}
	let file = File::open(path).map_err(read_error)?;
	let meta = file.metadata().map_err(read_error)?;
	let size = meta.len();
	// 実際に開いたファイルの長さを使って確保量と読み取り量の双方を制限する。
	if !meta.is_file() || !(1..=KEY_LIMIT).contains(&size) {
		return Err(io::Error::new(
			io::ErrorKind::InvalidData,
			"SFTP KEY (size)",
		));
	}
	// 上限 1 MiB と増加検出用の 1 バイトを一括確保し、再確保で鍵のコピーを残さない。
	let mut text = Zeroizing::new(String::with_capacity(size as usize + 1));
	let count = file
		.take(size + 1)
		.read_to_string(&mut text)
		.map_err(read_error)?;
	// 読み取り中に長さが変わった内容は認証に使わない。
	if count != size as usize {
		return Err(io::Error::new(
			io::ErrorKind::InvalidData,
			"SFTP KEY (size)",
		));
	}
	decode(&text, password)
}

//------------------------------------------------------------------------------
/** `path` がドライブ指定を持つ絶対パスの場合だけ真を返します。ファイルシステムに問い合わせません。 */
//------------------------------------------------------------------------------
fn is_drive_path(path: &Path) -> bool {
	path.is_absolute()
		&& matches!(path.components().next(), Some(Component::Prefix(prefix))
			if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
}

//------------------------------------------------------------------------------
/** ファイル操作の失敗 `err` からエラー種別と取得可能な OS 番号だけを診断へ引き継ぎます。 */
//------------------------------------------------------------------------------
fn read_error(err: io::Error) -> io::Error {
	// ファイル名や読み込み内容を含む可能性がある説明文は破棄する。
	let reason = match err.raw_os_error() {
		Some(code) => format!("0x{code:08X}"),
		None => err.kind().to_string(),
	};
	io::Error::new(err.kind(), format!("SFTP KEY ({reason})"))
}

//------------------------------------------------------------------------------
/**
 * `text` の形式に応じて秘密鍵を解析し、必要時だけ `password` で復号します。
 * 形式・整合性・復号・処理量の検査に失敗した場合は認証を開始できる鍵を返しません。
 */
//------------------------------------------------------------------------------
fn decode(text: &str, password: &str) -> io::Result<PrivateKey> {
	let invalid = |_| {
		io::Error::new(
			io::ErrorKind::InvalidData,
			"SFTP KEY (format or passphrase)",
		)
	};
	// 拡張子を変更した鍵もヘッダーで識別し、PPK の MAC 検査失敗後に他形式へ切り替えない。
	let key = if text.starts_with("PuTTY-User-Key-File-") {
		check_argon_cost(text)?;
		let passphrase = (!password.is_empty()).then(|| password.to_owned());
		PrivateKey::from_ppk(text, passphrase).map_err(invalid)?
	} else {
		let key = PrivateKey::from_openssh(text).map_err(invalid)?;
		// 外部データで過大な bcrypt 反復回数が指定された場合は復号前に止める。
		if matches!(key.kdf(), Kdf::Bcrypt { rounds, .. } if *rounds > BCRYPT_ROUND_LIMIT) {
			return Err(io::Error::new(
				io::ErrorKind::InvalidData,
				"SFTP KEY (bcrypt)",
			));
		}
		// 暗号化したままの鍵を認証へ渡さない。
		if key.is_encrypted() {
			key.decrypt(password).map_err(invalid)?
		} else {
			key
		}
	};
	// ライブラリが読み取れても、このビルドで署名できない鍵は受け付けない。
	match key.algorithm() {
		Algorithm::Ed25519 | Algorithm::Ecdsa { .. } | Algorithm::Rsa { .. } => Ok(key),
		_ => Err(io::Error::new(
			io::ErrorKind::Unsupported,
			"SFTP KEY (algorithm)",
		)),
	}
}

//------------------------------------------------------------------------------
/**
 * PPK の `text` から Argon2 の確保量と反復を含む処理量を確認し、過大な指定なら復号前に失敗します。
 * Argon2 を使わない PPK もあるため、必須項目と形式の検査は鍵ライブラリに任せます。
 */
//------------------------------------------------------------------------------
fn check_argon_cost(text: &str) -> io::Result<()> {
	let invalid = || io::Error::new(io::ErrorKind::InvalidData, "SFTP KEY (Argon2)");
	// ライブラリと同様に同一項目の最後の値を使い、数値の範囲外も過大な指定として止める。
	let parameter = |name: &str| {
		text.lines()
			.rev()
			.find_map(|line| line.strip_prefix(name))
			.map(str::parse::<u32>)
			.transpose()
			.map(|value| value.unwrap_or(0))
			.map_err(|_| invalid())
	};
	let memory = parameter("Argon2-Memory: ")?;
	let passes = parameter("Argon2-Passes: ")?;
	// u32 同士の積を u64 に収め、乗算の桁あふれで上限を回避させない。
	if memory > ARGON_MEMORY_LIMIT || u64::from(memory) * u64::from(passes) > ARGON_WORK_LIMIT {
		return Err(invalid());
	}
	Ok(())
}

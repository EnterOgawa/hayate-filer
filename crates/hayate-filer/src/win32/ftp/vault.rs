//------------------------------------------------------------------------------
/*!
 * - ファイル: vault.rs
 * - 概要: 登録サイトごとのパスワードを Windows の利用者単位で暗号化して保存します。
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

use super::sites::{self, Site};
use crate::settings;
use std::{
	fs,
	io::{self, Read, Write},
	path::{Path, PathBuf},
	ptr::{null, null_mut},
};
use windows_sys::Win32::{
	Foundation::LocalFree,
	Security::Cryptography::{
		BCRYPT_SHA256_ALGORITHM, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN,
		CryptHashCertificate2, CryptProtectData, CryptUnprotectData,
	},
};
use zeroize::{Zeroize, Zeroizing};

// 識別子と版に続けて暗号文の長さ（リトルエンディアンの u32）と暗号文を記録する。
const VERSION: [u8; 4] = *b"HFP\x01";
/// 設定ルート直下で暗号文と保存停止の印をまとめるフォルダです。
pub(super) const DIRECTORY: &str = "ftp-passwords";
/// 標準編集欄の UTF-8 変換結果と DPAPI の付加情報を含む暗号文の上限（バイト）です。
pub(super) const BLOB_LIMIT: usize = 256 * 1024;

/// 登録ごとの保存状態です。書き出し時は消去付きの所有値、復元時は復号済み領域の借用を使います。
pub(super) enum Credential<T> {
	/// 保存しない設定です。削除に失敗して古い暗号文が残っていても読みません。
	Disabled,
	/// 保存を許可していますが、有効な保存値がありません。
	Missing,
	/// 登録条件と照合したパスワードまたはパスフレーズです。
	Saved(T),
}

/// 同一の登録内容から確定した暗号文の保存場所と復号条件です。
struct PasswordFile {
	/// 登録の識別値を小文字の 16 進数にしたファイルの絶対パスです。
	path: PathBuf,
	/// DPAPI の追加エントロピーと復号後の照合に使う SHA-256 です。
	binding: [u8; 32],
}

//------------------------------------------------------------------------------
/** ワーカーで `site` の通常ファイルの存在だけを調べます。復号せず、参照失敗はエラーで返します。 */
//------------------------------------------------------------------------------
pub(super) fn exists(site: &Site) -> io::Result<bool> {
	Ok(eligible(site) && settings::open_settings(&location(site)?.path)?.is_some())
}

//------------------------------------------------------------------------------
/** ワーカーで `site` の保存停止を示すファイルがあれば真を返します。確認失敗はエラーで返します。 */
//------------------------------------------------------------------------------
pub(super) fn disabled(site: &Site) -> io::Result<bool> {
	location(site)?.disabled()
}

//------------------------------------------------------------------------------
/**
 * ワーカーで登録 `site` の保存設定を更新します。`disabled` が真なら保存停止を記録します。
 * 暗号文は変更せず、記録・削除の失敗時は旧設定を保持してエラーを返します。
 */
//------------------------------------------------------------------------------
pub(super) fn set_disabled(site: &Site, disabled: bool) -> io::Result<()> {
	location(site)?.set_disabled(disabled)
}

//------------------------------------------------------------------------------
/**
 * ワーカーで登録済みの `site` のパスワードまたはパスフレーズを復元し、破棄時に消去する所有値を返します。
 * 未保存または保存対象外なら `None` です。読取・復号・照合失敗時はファイルを保持し、
 * パスワードを含まないエラーを返します。
 */
//------------------------------------------------------------------------------
pub(super) fn load(site: &Site) -> io::Result<Option<Zeroizing<String>>> {
	// SFTP のホスト鍵が未登録なら認証情報を取り出さない。
	if !eligible(site) {
		return Ok(None);
	}
	location(site)?.load()
}

//------------------------------------------------------------------------------
/**
 * ワーカーで接続成功時の登録 `site` と空でない認証情報 `secret` を一時的に借りて保存します。
 * 対象外の登録、不正入力、暗号化、書き込み、置換の失敗時は既存ファイルを維持します。
 * 同一フォルダ内での置換に成功したときだけ完了し、作業ファイルの削除失敗も通知します。
 */
//------------------------------------------------------------------------------
pub(super) fn save(site: &Site, secret: &str) -> io::Result<()> {
	// 鍵の参照先を含む登録情報と指紋に結び付け、パスワードと区別する。
	if !eligible(site) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	location(site)?.save(secret)
}

//------------------------------------------------------------------------------
/**
 * ワーカーで `site` 用の暗号文だけを削除します。未保存も成功とし、参照・削除失敗を返します。
 * 破損したファイルも復号せずに削除でき、別のサイトやサイト一覧には触れません。
 */
//------------------------------------------------------------------------------
pub(super) fn remove(site: &Site) -> io::Result<()> {
	remove_file(&location(site)?.path)
}

//------------------------------------------------------------------------------
/** SFTP では認証方式にかかわらずホスト鍵を登録した場合だけ保存・復元できます。 */
//------------------------------------------------------------------------------
pub(super) fn eligible(site: &Site) -> bool {
	!site.sftp || !site.fingerprint.is_empty()
}

//------------------------------------------------------------------------------
/**
 * バックアップワーカーで `dir` 内の登録 `site` の保存状態と利用可能な秘密だけを返します。
 * 読取、復号、登録の照合に失敗した場合はファイルを保持してエラーを返します。
 */
//------------------------------------------------------------------------------
pub(super) fn snapshot(dir: &Path, site: &Site) -> io::Result<Credential<Zeroizing<String>>> {
	let file = PasswordFile::new(dir, site)?;
	// 保存停止後の古い暗号文を開かず、停止の選択だけを引き継ぐ。
	if file.disabled()? {
		return Ok(Credential::Disabled);
	}
	// 未確認のホストに保存値を関連付けない。
	if !eligible(site) {
		return Ok(Credential::Missing);
	}
	Ok(file.load()?.map_or(Credential::Missing, Credential::Saved))
}

//------------------------------------------------------------------------------
/**
 * ワーカーが専有する認証情報フォルダ `dir` に登録 `site` の `credential` を復元します。
 * 保存値は現在の利用者用に再保護します。条件不一致や保存失敗時の作業領域は呼び出し側が回収します。
 */
//------------------------------------------------------------------------------
pub(super) fn stage(dir: &Path, site: &Site, credential: Credential<&str>) -> io::Result<()> {
	// 保存停止と未保存を区別し、指紋未確認の SFTP に秘密を割り当てない。
	match credential {
		Credential::Disabled => PasswordFile::new(dir, site)?.set_disabled(true),
		Credential::Missing => Ok(()),
		Credential::Saved(value) if eligible(site) => PasswordFile::new(dir, site)?.save(value),
		Credential::Saved(_) => Err(io::ErrorKind::InvalidData.into()),
	}
}

//------------------------------------------------------------------------------
/** `site` の保存先を返します。利用者別の絶対パスや登録内容が不正なら作成せず失敗します。 */
//------------------------------------------------------------------------------
fn location(site: &Site) -> io::Result<PasswordFile> {
	let base = std::env::var_os("LOCALAPPDATA")
		.map(PathBuf::from)
		.filter(|base| base.is_absolute())
		.ok_or(io::ErrorKind::NotFound)?;
	PasswordFile::new(&base.join("HayateFiler").join(DIRECTORY), site)
}

impl PasswordFile {
	//------------------------------------------------------------------------------
	/** 保存停止の印があれば真を返します。通常ファイル以外や確認失敗時はエラーを返します。 */
	//------------------------------------------------------------------------------
	fn disabled(&self) -> io::Result<bool> {
		Ok(settings::open_settings(&self.path.with_extension("off"))?.is_some())
	}

	//------------------------------------------------------------------------------
	/** `root` の下で `site` の識別値とパスを確定します。入力不正や計算失敗時はファイルに触れません。 */
	//------------------------------------------------------------------------------
	fn new(root: &Path, site: &Site) -> io::Result<Self> {
		// 制御文字を含む登録を拒否し、NUL 区切りによる項目の境界を保証する。
		if !sites::valid(site) {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		// 認証後の開始フォルダだけは識別に含めない。
		let fields = format!(
			"HayateFiler/ftp-password/1\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}",
			site.name,
			site.host,
			site.port,
			site.user,
			site.secure,
			site.prefer_tls,
			site.sftp,
			site.fingerprint,
			site.key
		);
		let length = u32::try_from(fields.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
		let mut binding = [0; 32];
		let mut size = binding.len() as u32;
		// SAFETY: 終端付きアルゴリズム名、借用中の全バイト、SHA-256 の出力先を同期で渡す。
		let ok = unsafe {
			CryptHashCertificate2(
				BCRYPT_SHA256_ALGORITHM,
				0,
				null(),
				fields.as_ptr(),
				length,
				binding.as_mut_ptr(),
				&mut size,
			)
		};
		// 計算失敗時は部分的な出力を保存先に使わない。
		if ok == 0 {
			return Err(io::Error::last_os_error());
		}
		// 識別値の切り詰めを防ぐ。
		if size as usize != binding.len() {
			return Err(io::ErrorKind::InvalidData.into());
		}
		let name: String = binding.iter().map(|byte| format!("{byte:02x}")).collect();
		Ok(Self {
			path: root.join(format!("{name}.dpapi")),
			binding,
		})
	}

	//------------------------------------------------------------------------------
	/** 未保存なら `None`、復号に成功すれば消去付きのパスワードを返します。失敗時も平文を消去します。 */
	//------------------------------------------------------------------------------
	fn load(&self) -> io::Result<Option<Zeroizing<String>>> {
		// 初回接続時は設定フォルダも作成しない。
		let Some(ciphertext) = read_blob(&self.path)? else {
			return Ok(None);
		};
		let mut plain = dpapi(&ciphertext, &self.binding, Operation::Unprotect)?;
		// 別の登録からの差し替えや破損を復号後にも検査してから所有値へ移す。
		let secret = plain
			.bytes()
			.strip_prefix(&self.binding)
			.filter(|bytes| !bytes.is_empty())
			.and_then(|bytes| str::from_utf8(bytes).ok())
			.ok_or(io::ErrorKind::InvalidData)?;
		Ok(Some(Zeroizing::new(secret.to_owned())))
	}

	//------------------------------------------------------------------------------
	/** `secret` を現在の利用者用に暗号化します。入力や既存形式が不正な場合も元のファイルを維持します。 */
	//------------------------------------------------------------------------------
	fn save(&self, secret: &str) -> io::Result<()> {
		// 大きすぎる入力は作業領域の確保前に止める。
		if secret.is_empty() || secret.len() > BLOB_LIMIT {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let mut plain = Zeroizing::new(Vec::with_capacity(self.binding.len() + secret.len()));
		plain.extend_from_slice(&self.binding);
		plain.extend_from_slice(secret.as_bytes());
		let mut protected = dpapi(&plain, &self.binding, Operation::Protect)?;
		drop(plain);
		let bytes = protected.bytes();
		// 付加情報を含めて読み戻せる大きさだけ確定する。
		if bytes.len() > BLOB_LIMIT {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		settings::replace(&self.path, read_blob, |file| {
			file.write_all(&VERSION)?;
			file.write_all(&(bytes.len() as u32).to_le_bytes())?;
			file.write_all(bytes)
		})
	}

	//------------------------------------------------------------------------------
	/** `disabled` が真なら停止を記録し、偽なら解除します。入出力の失敗は暗号文に触れず返します。 */
	//------------------------------------------------------------------------------
	fn set_disabled(&self, disabled: bool) -> io::Result<()> {
		let marker = self.path.with_extension("off");
		// ファイルの存在だけで停止を示し、暗号文を消した後も選択を維持する。
		if disabled {
			settings::replace(&marker, settings::open_settings, |file| {
				file.write_all(b"HFO\x01")
			})
		} else {
			remove_file(&marker)
		}
	}
}

//------------------------------------------------------------------------------
/** `path` の通常ファイルだけを削除します。不在は成功とし、通常ファイル以外や削除失敗を返します。 */
//------------------------------------------------------------------------------
fn remove_file(path: &Path) -> io::Result<()> {
	// リンクやフォルダを削除対象にしない。
	if settings::open_settings(path)?.is_some() {
		fs::remove_file(path)?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** `path` の暗号文を返します。不在なら `None`、未知の版、長さの不一致、読取失敗は変更せず返します。 */
//------------------------------------------------------------------------------
fn read_blob(path: &Path) -> io::Result<Option<Vec<u8>>> {
	// 保存前の検査でも新規作成を許す。
	let Some(mut file) = settings::open_settings(path)? else {
		return Ok(None);
	};
	let mut version = [0; 4];
	let mut length = [0; 4];
	file.read_exact(&mut version)?;
	file.read_exact(&mut length)?;
	let length = u32::from_le_bytes(length) as usize;
	// 外部入力から無制限に領域を確保しない。
	if version != VERSION || !(1..=BLOB_LIMIT).contains(&length) {
		return Err(io::ErrorKind::InvalidData.into());
	}
	let mut bytes = Vec::with_capacity(length);
	file.take(length as u64 + 1).read_to_end(&mut bytes)?;
	// 暗号文の欠損だけでなく余分なデータも拒否する。
	if bytes.len() != length {
		return Err(io::ErrorKind::InvalidData.into());
	}
	Ok(Some(bytes))
}

/// どちらも現在の Windows 利用者の資格情報を使用します。
enum Operation {
	/// パスワードを暗号化します。
	Protect,
	/// 暗号文の整合性を確認して復号します。
	Unprotect,
}

/// DPAPI が正常終了時に確保した出力領域を、呼び出したワーカーが単独で所有します。
struct Output {
	/// 有効なポインターと初期化済みのバイト数です。
	blob: CRYPT_INTEGER_BLOB,
}

impl Output {
	//------------------------------------------------------------------------------
	/** 所有値の排他的借用中だけ出力全体を参照・消去できるようにします。 */
	//------------------------------------------------------------------------------
	fn bytes(&mut self) -> &mut [u8] {
		// SAFETY: DPAPI 成功時の単一の割当てで、非 NULL を確認済み。長さはバイト数である。
		unsafe { std::slice::from_raw_parts_mut(self.blob.pbData, self.blob.cbData as usize) }
	}
}

impl Drop for Output {
	//------------------------------------------------------------------------------
	/** エラーで戻る場合を含め、作業領域の内容を消去してから Windows に返します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		self.bytes().zeroize();
		// SAFETY: DPAPI から所有権を受け取った領域だけを一度解放する。
		unsafe { LocalFree(self.blob.pbData.cast()) };
	}
}

//------------------------------------------------------------------------------
/**
 * ワーカーで `bytes` に `operation` を実行し、所有する出力を返します。`binding` は登録の識別値です。
 * 対話を禁止しており、長さの変換や Windows API の失敗時は入力を変更せずエラーを返します。
 */
//------------------------------------------------------------------------------
fn dpapi(bytes: &[u8], binding: &[u8; 32], operation: Operation) -> io::Result<Output> {
	let input = CRYPT_INTEGER_BLOB {
		cbData: u32::try_from(bytes.len()).map_err(|_| io::ErrorKind::InvalidInput)?,
		pbData: bytes.as_ptr().cast_mut(),
	};
	let entropy = CRYPT_INTEGER_BLOB {
		cbData: binding.len() as u32,
		pbData: binding.as_ptr().cast_mut(),
	};
	let mut blob = CRYPT_INTEGER_BLOB::default();
	// 暗号化と復号で同じ識別値を使用し、コンピューター共通の保護には切り替えない。
	let ok = match operation {
		// SAFETY: 入力と識別値は同期呼び出し中の読取専用借用で、出力先は独立している。
		Operation::Protect => unsafe {
			CryptProtectData(
				&input,
				null(),
				&entropy,
				null(),
				null(),
				CRYPTPROTECT_UI_FORBIDDEN,
				&mut blob,
			)
		},
		// SAFETY: 入力の生存期間と領域は暗号化時と同様。追加の説明文字列は受け取らない。
		Operation::Unprotect => unsafe {
			CryptUnprotectData(
				&input,
				null_mut(),
				&entropy,
				null(),
				null(),
				CRYPTPROTECT_UI_FORBIDDEN,
				&mut blob,
			)
		},
	};
	// OS の失敗理由を他の呼び出しの前に取得する。
	if ok == 0 {
		return Err(io::Error::last_os_error());
	}
	// データのない成功応答を参照しない。
	if blob.pbData.is_null() {
		return Err(io::ErrorKind::InvalidData.into());
	}
	Ok(Output { blob })
}

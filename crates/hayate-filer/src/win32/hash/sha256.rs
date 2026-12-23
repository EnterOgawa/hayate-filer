//------------------------------------------------------------------------------
/*!
 * - ファイル: sha256.rs
 * - 概要: Windows の暗号化 API で読み取り範囲ごとに SHA-256 を計算します。
 * - バージョン: 01.01.00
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
	io::{self, Read},
	ptr::{null, null_mut},
	sync::atomic::{AtomicBool, Ordering},
};
use windows_sys::Win32::Security::Cryptography as bcrypt;

/// 選択ファイルの照合または同期ワーカーが処理中に所有するプロバイダーと読取領域です。
pub(in crate::win32) struct Sha256 {
	/// 生成に成功した SHA-256 専用のハンドルです。
	provider: bcrypt::BCRYPT_ALG_HANDLE,
	/// ファイルの長さに関係なく繰り返し使う固定長のバッファです。
	buffer: Vec<u8>,
}

/// 一ファイル分の計算状態です。プロバイダーを閉じる前に同じスレッドで破棄します。
struct State(bcrypt::BCRYPT_HASH_HANDLE);

impl Drop for Sha256 {
	//------------------------------------------------------------------------------
	/** 個々の計算状態を破棄したワーカーでプロバイダーを一度だけ閉じます。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: OpenAlgorithmProvider で取得した有効な所有ハンドルです。
		unsafe { bcrypt::BCryptCloseAlgorithmProvider(self.provider, 0) };
	}
}

impl Drop for State {
	//------------------------------------------------------------------------------
	/** 正常終了、読取失敗、中止のどの場合も計算用の状態を解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 作成済みの計算状態を、所有するプロバイダーの生存中に一度だけ破棄します。
		unsafe { bcrypt::BCryptDestroyHash(self.0) };
	}
}

//------------------------------------------------------------------------------
/** CNG の戻り値 status を判定し、失敗時は元の状態コードを保持します。 */
//------------------------------------------------------------------------------
fn check(status: i32) -> io::Result<()> {
	// CNG のエラーは最終エラーではなく関数自体が返す NTSTATUS に入る。
	if status < 0 {
		return Err(io::Error::other(format!("BCrypt 0x{status:08X}")));
	}
	Ok(())
}

impl Sha256 {
	//------------------------------------------------------------------------------
	/** ワーカーで SHA-256 のプロバイダーを開きます。失敗時は無効なハンドルを保持しません。 */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn new() -> io::Result<Self> {
		let mut provider = null_mut();
		// SAFETY: 終端付きの定数と、呼び出し中だけ OS が書き込むハンドルの出力先を渡します。
		check(unsafe {
			bcrypt::BCryptOpenAlgorithmProvider(
				&mut provider,
				bcrypt::BCRYPT_SHA256_ALGORITHM,
				null(),
				0,
			)
		})?;
		Ok(Self {
			provider,
			buffer: vec![0; 256 << 10],
		})
	}

	//------------------------------------------------------------------------------
	/** input を末尾まで読み、32 バイトの値を返します。stop による中止や読取失敗時は途中の値を破棄します。 */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn digest(
		&mut self,
		mut input: impl Read,
		stop: &AtomicBool,
	) -> io::Result<[u8; 32]> {
		let mut handle = null_mut();
		// SAFETY: 有効な SHA-256 プロバイダーを借り、鍵は指定せず計算領域の確保を CNG に任せます。
		check(unsafe {
			bcrypt::BCryptCreateHash(self.provider, &mut handle, null_mut(), 0, null(), 0, 0)
		})?;
		let state = State(handle);
		// 一回の読み取りごとに中止を確認し、末尾に達したものだけ確定する。
		loop {
			// 画面を閉じた後に次の読み取りを始めない。
			if stop.load(Ordering::Relaxed) {
				return Err(io::ErrorKind::Interrupted.into());
			}
			// 一時的な割り込みは停止要求を再確認した後で読み直す。
			let size = match input.read(&mut self.buffer) {
				Ok(0) => break,
				Ok(size) => size,
				Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
				Err(error) => return Err(error),
			};
			let bytes = &self.buffer[..size];
			// SAFETY: 256 KiB 以下の読取済み領域と有効な状態を同期呼び出し中だけ貸します。
			check(unsafe {
				bcrypt::BCryptHashData(state.0, bytes.as_ptr(), bytes.len() as u32, 0)
			})?;
		}
		let mut output = [0; 32];
		// SAFETY: SHA-256 専用の計算状態と出力長に等しい書き込み領域を渡します。
		check(unsafe {
			bcrypt::BCryptFinishHash(state.0, output.as_mut_ptr(), output.len() as u32, 0)
		})?;
		Ok(output)
	}
}

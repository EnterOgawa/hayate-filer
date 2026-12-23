//------------------------------------------------------------------------------
/*!
 * - ファイル: consent.rs
 * - 概要: FTP 登録先のパスワードを一時表示する前に Windows Hello で本人確認します。
 * - バージョン: 01.00.01
 * - 作成日: 2026/12/19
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

use std::marker::PhantomData;
use windows::{
	Security::Credentials::UI::{
		UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability,
	},
	Win32::{
		Foundation::HWND,
		System::WinRT::{
			IUserConsentVerifierInterop, RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize,
		},
	},
	core::{HSTRING, Result, factory},
};
use windows_future::IAsyncOperation;
use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

/// ワーカーで成功した Windows Runtime の初期化一回分を管理します。
struct Apartment {
	/// 初期化したスレッド以外への移動を禁止します。
	thread: PhantomData<*const ()>,
}

impl Drop for Apartment {
	//------------------------------------------------------------------------------
	/** 本人確認に使うオブジェクトの解放後、同じワーカーで初期化を解除します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: RoInitialize の成功時だけ作成し、S_FALSE を含め一度だけ対にする。
		unsafe { RoUninitialize() }
	}
}

//------------------------------------------------------------------------------
/**
 * 現在の Windows ユーザーに今回の表示操作の本人確認を求めます。
 *
 * # Arguments
 *
 * - `owner`: 操作を開始した画面から借りる HWND の値。解放は UI スレッドが行います。
 * - `prompt`: 確認目的を示す文言。秘密を含めず、呼び出し中だけ借用します。
 *
 * # Returns
 *
 * 本人確認に成功した場合だけ真を返します。未対応、未設定、中止、失敗時は偽です。
 *
 * # Thread Safety
 *
 * 完了を待つためワーカーで実行します。UI 側では結果を使う前に画面の生存と
 * 操作対象を照合し、別の要求へ結果を引き継ぎません。
 */
//------------------------------------------------------------------------------
pub(super) fn verify(owner: isize, prompt: &str) -> bool {
	// 所有者や確認目的が欠けた要求を OS に渡さない。
	if owner == 0 || prompt.trim().is_empty() || prompt.contains('\0') {
		return false;
	}

	// SAFETY: 現在のワーカーだけを MTA で初期化し、失敗時は解除しない。
	if unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_err() {
		return false;
	}
	let _apartment = Apartment {
		thread: PhantomData,
	};

	// 未設定やポリシーによる禁止を含め、利用可能と確認できなければ表示を拒否する。
	let status = UserConsentVerifier::CheckAvailabilityAsync().and_then(|query| query.join());
	// Windows の本人確認が利用できない場合はパスワードを表示しない。
	if !matches!(status, Ok(UserConsentVerifierAvailability::Available)) {
		return false;
	}
	// デスクトップ用のインターフェイスを提供しない環境では確認を打ち切る。
	let Ok(verifier) = factory::<UserConsentVerifier, IUserConsentVerifierInterop>() else {
		return false;
	};

	let owner = HWND(owner as *mut _);
	let mut process = 0;
	// SAFETY: 出力先は呼び出し中だけ貸し出す。無効な HWND は OS が拒否する。
	let thread = unsafe { GetWindowThreadProcessId(owner.0, &mut process) };
	// 利用可否の照会中に消滅した画面や他プロセスの画面に確認を出さない。
	if thread == 0 || process != std::process::id() {
		return false;
	}

	let message = HSTRING::from(prompt);
	// SAFETY: 自プロセスの HWND を所有者として借り、要求の完了まで文言を保持する。
	// OS が返す非同期操作に対し、契約どおり本人確認結果を受け取る型を指定する。
	let request: Result<IAsyncOperation<UserConsentVerificationResult>> =
		unsafe { verifier.RequestVerificationForWindowAsync(owner, &message) };
	verified(request.and_then(|operation| operation.join()))
}

//------------------------------------------------------------------------------
/**
 * OS からの完了結果 `result` を判定します。
 *
 * # Returns
 *
 * 明示的な成功だけを真とし、未知の応答や API エラーは偽にします。
 */
//------------------------------------------------------------------------------
fn verified(result: Result<UserConsentVerificationResult>) -> bool {
	matches!(result, Ok(UserConsentVerificationResult::Verified))
}

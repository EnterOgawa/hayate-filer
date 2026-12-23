//------------------------------------------------------------------------------
/*!
 * - ファイル: print.rs
 * - 概要: 標準印刷ダイアログの選択に従い、一枚の画像を印刷します。
 * - バージョン: 01.00.01
 * - 作成日: 2026/12/17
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

use std::io;

use windows_sys::Win32::{
	Foundation::{GlobalFree, HWND},
	Graphics::Gdi as gdi,
	Storage::Xps as spool,
	UI::Controls::Dialogs as dlg,
};

use crate::win32::wide;

/// 利用者が印刷先を確定したときだけ取得する専用の DC です。
pub(super) struct Printer(gdi::HDC);

// SAFETY: PrintDlgW が新規作成したプリンター DC の単独所有権を移す。
// UI は移動後に一切使用しない。画面から借用した DC やウィンドウは含まない。
unsafe impl Send for Printer {}

impl Drop for Printer {
	//------------------------------------------------------------------------------
	/** 印刷先の選択後、送信失敗やワーカー切断時にも所有中の DC を回収します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: PD_RETURNDC で得た DC は既に描画に使用しておらず、単独で所有する。
		unsafe { gdi::DeleteDC(self.0) };
	}
}

impl Printer {
	//------------------------------------------------------------------------------
	/** UI スレッドで所有者を指定し、印刷先を選びます。取消は None、失敗時はエラーを返し送信しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn select(owner: HWND) -> io::Result<Option<Self>> {
		let mut dialog = dlg::PRINTDLGW {
			lStructSize: size_of::<dlg::PRINTDLGW>() as u32,
			hwndOwner: owner,
			// 画像は一枚だけ。部数処理はドライバー側に任せ、出力ファイルを自動で作らない。
			Flags: dlg::PD_RETURNDC
				| dlg::PD_USEDEVMODECOPIESANDCOLLATE
				| dlg::PD_NOSELECTION
				| dlg::PD_NOPAGENUMS
				| dlg::PD_HIDEPRINTTOFILE
				| dlg::PD_NOWARNING,
			nMinPage: 1,
			nMaxPage: 1,
			nCopies: 1,
			..Default::default()
		};
		// SAFETY: 所有者と設定構造体を同期呼び出し中保持し、同じスレッドで直後の失敗理由を取得する。
		let result = unsafe {
			// 印刷が確定したときだけ印刷先の所有権を受け取る
			if dlg::PrintDlgW(&mut dialog) != 0 && !dialog.hDC.is_null() {
				Ok(Some(Self(dialog.hDC)))
			} else {
				// コモンダイアログでは拡張エラーのない失敗が利用者による取り消しを表す。
				match dlg::CommDlgExtendedError() {
					0 => Ok(None),
					code => Err(io::Error::other(format!("PrintDlgW ({code})"))),
				}
			}
		};
		// DC は設定を取り込み済みなので OS が割り当てた付属ブロックを回収する。
		for memory in [dialog.hDevMode, dialog.hDevNames] {
			// 選択前の取り消しでは何も確保されない場合がある。
			if !memory.is_null() {
				// SAFETY: 入力時に NULL だったため、戻されたメモリーの所有者はこの関数。
				unsafe { GlobalFree(memory) };
			}
		}
		result
	}

	//------------------------------------------------------------------------------
	/** 作業スレッドで印刷可能寸法と DC を一ページ分だけ貸します。途中で失敗すれば中止を要求します。 */
	//------------------------------------------------------------------------------
	pub(super) fn page(
		self,
		draw: impl FnOnce(gdi::HDC, (i32, i32)) -> io::Result<()>,
	) -> io::Result<()> {
		let title = wide(crate::TITLE);
		let info = spool::DOCINFOW {
			cbSize: size_of::<spool::DOCINFOW>() as i32,
			lpszDocName: title.as_ptr(),
			..Default::default()
		};
		// SAFETY: 借用した終端済み文書名と所有する DC を使用し、出力ファイル名は指定しない。
		check(unsafe { spool::StartDocW(self.0, &info) })?;
		let result = (|| {
			// SAFETY: 文書の開始に成功した DC のページを一度だけ開始し、同じ DC の寸法を照会する。
			let (width, height) = unsafe {
				check(spool::StartPage(self.0))?;
				(
					gdi::GetDeviceCaps(self.0, gdi::HORZRES as i32),
					gdi::GetDeviceCaps(self.0, gdi::VERTRES as i32),
				)
			};
			// ドライバーから寸法を得られない場合は白紙を送らない。
			if width <= 0 || height <= 0 {
				return Err(io::ErrorKind::InvalidData.into());
			}
			draw(self.0, (width, height))?;
			// SAFETY: 全ての描画が終わり、DC を参照する GDI+ オブジェクトは破棄済み。
			unsafe {
				check(spool::EndPage(self.0))?;
				check(spool::EndDoc(self.0))
			}
		})();
		// 開始成功後の失敗で未完成のページを確定しない。
		if result.is_err() {
			// SAFETY: ワーカーが単独所有する同じ DC で後始末を要求し、元の失敗を呼び出し元へ返す。
			unsafe { spool::AbortDoc(self.0) };
		}
		result
	}
}

//------------------------------------------------------------------------------
/** スプーラーが返した正の値だけを成功とし、失敗なら直後の OS エラーを保持します。 */
//------------------------------------------------------------------------------
fn check(code: i32) -> io::Result<()> {
	// StartDocW は成功時にジョブ ID、失敗時には 0 以下を返す。
	if code <= 0 {
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: print.rs
 * - 概要: 印刷用の Rich Edit を Microsoft Print to PDF で全ページ出力します。
 * - バージョン: 01.00.00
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

use std::{io, os::windows::ffi::OsStrExt, path::Path, ptr::null};

use windows::Win32::{Foundation::RECT, Graphics::Gdi::HDC, UI::Controls::RichEdit as re};
use windows_sys::{
	Win32::{
		Foundation::HWND, Graphics::Gdi as gdi, Storage::Xps as spool,
		UI::WindowsAndMessaging as wm,
	},
	core::w,
};

// 1 インチは 1440 twip。印刷可能領域の各辺から 15 mm の余白を取る
const TWIPS_PER_INCH: i32 = 1440;
const MARGIN: i32 = 150 * TWIPS_PER_INCH / 254;

/// ワーカーが作成した PDF 用の DC と、印刷処理中だけ借用する本文です。
struct Job {
	/// CreateDCW で取得し、終了処理の最後に一度だけ解放します。
	dc: gdi::HDC,
	/// 開始から終了処理まで呼出側が所有する非表示の Rich Edit です。
	body: HWND,
	/// 文書の開始後、正常に確定するまで中止処理を必要とします。
	active: bool,
}

impl Drop for Job {
	//------------------------------------------------------------------------------
	/** 同じスレッドで組版キャッシュを破棄し、未確定時は印刷を中止してから DC を返します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 作成元スレッドに生存する借用中の本文と、単独所有する印刷用 DC だけを使う。
		unsafe {
			wm::SendMessageW(self.body, re::EM_FORMATRANGE, 0, 0);
			// 中止処理で最初に検出した失敗を上書きしない
			if self.active {
				spool::AbortDoc(self.dc);
			}
			gdi::DeleteDC(self.dc);
		}
	}
}

//------------------------------------------------------------------------------
/** 印刷の結果が正の場合だけ成功とし、失敗時には直後の OS エラーを返します。 */
//------------------------------------------------------------------------------
fn check(status: i32) -> io::Result<()> {
	// 文書開始では正のジョブ ID、各ページと文書の終了では正の成功値を受け取る
	if status <= 0 {
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 印刷可能な画素数を twip に換算します。解像度が不明、または余白を確保できない場合は拒否します。 */
//------------------------------------------------------------------------------
fn twips(pixels: i32, dpi: i32) -> io::Result<i32> {
	// 不正なドライバー値によるゼロ除算や範囲外の描画を防ぐ
	if pixels <= 0 || dpi <= 0 {
		return Err(io::ErrorKind::InvalidData.into());
	}
	let width = i64::from(pixels) * i64::from(TWIPS_PER_INCH) / i64::from(dpi);
	i32::try_from(width)
		.ok()
		.filter(|&size| size > 2 * MARGIN)
		.ok_or_else(|| io::ErrorKind::InvalidData.into())
}

impl Job {
	//------------------------------------------------------------------------------
	/** 用紙の縦横を別々の解像度で換算します。取得失敗時にはページを開始しません。 */
	//------------------------------------------------------------------------------
	fn page(&self) -> io::Result<RECT> {
		// SAFETY: 作業スレッドが単独所有する印刷用 DC に寸法と解像度だけを照会する。
		let cap = |index: u32| unsafe { gdi::GetDeviceCaps(self.dc, index as i32) };
		Ok(RECT {
			left: 0,
			top: 0,
			right: twips(cap(gdi::HORZRES), cap(gdi::LOGPIXELSX))?,
			bottom: twips(cap(gdi::VERTRES), cap(gdi::LOGPIXELSY))?,
		})
	}

	//------------------------------------------------------------------------------
	/** 次の文字位置をたどって全ページを送ります。先へ進めない場合は中断し、未完成の文書を破棄します。 */
	//------------------------------------------------------------------------------
	fn pages(&self, page: RECT, length: i32) -> io::Result<()> {
		let mut start = 0;
		// 空の文書は白紙一枚とし、最後の文字まで到達したページで終了する
		loop {
			// SAFETY: 開始済みの文書へ一枚ずつ送る。ページ途中の失敗は Job が中止する。
			check(unsafe { spool::StartPage(self.dc) })?;
			// 白紙では Rich Edit の文字位置が進まないので、組版要求を省く
			if start < length {
				let mut range = re::FORMATRANGE {
					hdc: HDC(self.dc),
					hdcTarget: HDC(self.dc),
					rc: RECT {
						left: MARGIN,
						top: MARGIN,
						right: page.right - MARGIN,
						bottom: page.bottom - MARGIN,
					},
					rcPage: page,
					chrg: re::CHARRANGE {
						cpMin: start,
						cpMax: -1,
					},
				};
				// SAFETY: 同一ワーカーで本文と DC を保持し、同期送信中だけ書き戻し可能な領域を貸す。
				let next = unsafe {
					wm::SendMessageW(self.body, re::EM_FORMATRANGE, 1, &raw mut range as isize)
				};
				// 失敗や印刷領域に収まらない要素で同じページを繰り返さない
				start = i32::try_from(next)
					.ok()
					.filter(|&position| position > start)
					.ok_or(io::ErrorKind::InvalidData)?;
			}
			// SAFETY: 開始したページの同期描画が完了し、次のページの開始前に閉じる。
			check(unsafe { spool::EndPage(self.dc) })?;
			// 最後のページの後ろに白紙を付けない
			if start >= length {
				return Ok(());
			}
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 整形済みの Markdown を Windows 標準の Microsoft Print to PDF に送ります。
 *
 * # Arguments
 *
 * - `body`: 作業スレッド内で作成済みの印刷用 Rich Edit です。呼出し中だけ借用します。
 * - `output`: 呼出側で確保した一時 PDF 用の固有の絶対パスです。
 *
 * # Returns
 *
 * すべてのページを送り文書を確定した場合に成功します。生成後の検証と移動は呼出側で行います。
 *
 * # Errors
 *
 * 出力先、印刷先、用紙、組版または印刷の失敗を返します。文書開始後の失敗では中止を要求します。
 * 一時ファイルが残ることがあり、後始末は呼出側が行います。別のプリンターには送りません。
 *
 * # Thread Safety
 *
 * OLE 初期化済みの作業スレッドで、本文を変更せず生存させたまま呼び出します。
 */
//------------------------------------------------------------------------------
pub(super) fn print(body: HWND, output: &Path) -> io::Result<()> {
	let mut path: Vec<u16> = output.as_os_str().encode_wide().collect();
	// 空の出力先や途中で切れる名前をドライバーへ渡さない
	if body.is_null() || !output.is_absolute() || path.contains(&0) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	path.push(0);
	// CRLF の展開を避け、組版の文字位置と同じ UTF-16 単位で末尾を求める
	let query = re::GETTEXTLENGTHEX {
		flags: re::GTL_NUMCHARS | re::GTL_PRECISE,
		codepage: 1200,
	};
	// SAFETY: 同じワーカーの非表示の本文に対し、同期中だけ有効な取得条件を渡す。
	let length =
		unsafe { wm::SendMessageW(body, re::EM_GETTEXTLENGTHEX, &raw const query as usize, 0) };
	let length = i32::try_from(length)
		.ok()
		.filter(|&value| value >= 0)
		.ok_or(io::ErrorKind::InvalidData)?;

	// SAFETY: 固定の終端付きプリンター名とドライバー名だけを渡し、既定プリンターは参照しない。
	let dc =
		unsafe { gdi::CreateDCW(w!("WINSPOOL"), w!("Microsoft Print to PDF"), null(), null()) };
	// 利用できない場合は印刷ジョブを作成しない
	if dc.is_null() {
		return Err(io::Error::last_os_error());
	}
	let mut job = Job {
		dc,
		body,
		active: false,
	};
	let page = job.page()?;
	let info = spool::DOCINFOW {
		cbSize: size_of::<spool::DOCINFOW>() as i32,
		lpszDocName: w!("HayateFiler Markdown"),
		lpszOutput: path.as_ptr(),
		..Default::default()
	};
	// SAFETY: 文書名と出力パスは終端済みで、印刷が完了するまで変更も解放もしない。
	check(unsafe { spool::StartDocW(dc, &info) })?;
	job.active = true;
	job.pages(page, length)?;
	// SAFETY: すべてのページが正常に閉じた、単独所有の文書を一度だけ確定する。
	check(unsafe { spool::EndDoc(dc) })?;
	job.active = false;
	Ok(())
}

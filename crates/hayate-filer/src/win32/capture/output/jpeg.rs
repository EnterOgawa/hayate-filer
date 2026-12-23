//------------------------------------------------------------------------------
/*!
 * - ファイル: jpeg.rs
 * - 概要: GDI+ の標準コーデックで画面画像を JPEG に変換します。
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

use std::{
	io::{self, Write},
	ptr::{from_mut, null_mut},
};
use windows::Win32::System::Com::{
	COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize, STREAM_SEEK_SET,
	StructuredStorage::CreateStreamOnHGlobal,
};
use windows_core::Interface;
use windows_sys::{Win32::Graphics::GdiPlus as gp, core::GUID};

use super::{Shot, stride};

// GdiplusPixelFormats.h の PixelFormat32bppRGB。BGRA の第 4 バイトを透過に使わない。
const RGB32: i32 = (9 | (32 << 8) | gp::PixelFormatGDI) as i32;
const JPEG_QUALITY: u32 = 95;

/// 現在のスレッドで成功した COM 初期化一回分を表します。
struct Com;

impl Drop for Com {
	//------------------------------------------------------------------------------
	/** ストリームの解放後に、呼び出し元のスレッドで初期化一回分を終了します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 同じスレッドで成功した CoInitializeEx 一回分に対応する。
		unsafe { CoUninitialize() };
	}
}

/// 作業スレッドで初期化した GDI+ のトークンを所有します。
struct Session(usize);

impl Session {
	//------------------------------------------------------------------------------
	/** 組み込みコーデックを有効にして GDI+ を初期化し、成功時だけ終了責任を返します。 */
	//------------------------------------------------------------------------------
	fn start() -> io::Result<Self> {
		let mut token = 0;
		let input = gp::GdiplusStartupInput {
			GdiplusVersion: 1,
			DebugEventCallback: 0,
			SuppressBackgroundThread: 0,
			SuppressExternalCodecs: 1,
		};
		// SAFETY: 入出力の領域は有効で、バックグラウンドスレッドを有効にしたため追加の出力は不要。
		check(unsafe { gp::GdiplusStartup(&mut token, &input, null_mut()) })?;
		Ok(Self(token))
	}

	//------------------------------------------------------------------------------
	/** 初期化済みの GDI+ から JPEG コーデックの識別子を取得します。欠落時は `Unsupported` を返します。 */
	//------------------------------------------------------------------------------
	fn jpeg_encoder(&self) -> io::Result<GUID> {
		let mut count = 0;
		let mut bytes = 0;
		// SAFETY: セッションは有効で、件数とバイト数の出力先は互いに重ならない。
		check(unsafe { gp::GdipGetImageEncodersSize(&mut count, &mut bytes) })?;
		let item_size = size_of::<gp::ImageCodecInfo>();
		let count_items = count as usize;
		// エンコーダーの配列が通知されたバイト数に収まることを取得前に検証する。
		if count == 0
			|| count_items
				.checked_mul(item_size)
				.is_none_or(|size| size > bytes as usize)
		{
			return Err(io::ErrorKind::Unsupported.into());
		}
		let mut encoders =
			vec![gp::ImageCodecInfo::default(); (bytes as usize).div_ceil(item_size)];
		// SAFETY: GDI+ が報告したバイト数以上を ImageCodecInfo のアラインメントで確保した。
		check(unsafe { gp::GdipGetImageEncoders(count, bytes, encoders.as_mut_ptr()) })?;
		let jpeg = gp::ImageFormatJPEG;
		encoders[..count_items]
			.iter()
			.find(|encoder| {
				let format = encoder.FormatID;
				format.data1 == jpeg.data1
					&& format.data2 == jpeg.data2
					&& format.data3 == jpeg.data3
					&& format.data4 == jpeg.data4
			})
			.map(|encoder| encoder.Clsid)
			.ok_or_else(|| io::ErrorKind::Unsupported.into())
	}
}

impl Drop for Session {
	//------------------------------------------------------------------------------
	/** このセッションで取得した画像の解放後に、対応する GDI+ 初期化を終了します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 保持しているトークンは初期化に成功したもので、画像より長く生存する。
		unsafe { gp::GdiplusShutdown(self.0) };
	}
}

/// GDI+ 画像を生成元のセッション内で単独所有します。
struct Raster(*mut gp::GpBitmap);

impl Drop for Raster {
	//------------------------------------------------------------------------------
	/** 画像を一度だけ破棄し、借用した画素やストリームの使用を終えます。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: GpBitmap は GpImage の派生型で、セッションと元の画素またはストリームは有効。
		unsafe { gp::GdipDisposeImage(self.0.cast()) };
	}
}

//------------------------------------------------------------------------------
/** GDI+ の成功状態を `Ok` とし、失敗時には状態コードを含むエラーを返します。 */
//------------------------------------------------------------------------------
fn check(status: gp::Status) -> io::Result<()> {
	// GDI+ の失敗を判別できるよう成功以外の状態番号を残す。
	if status == gp::Ok {
		Ok(())
	} else {
		Err(io::Error::other(format!("GDI+ ({status})")))
	}
}

//------------------------------------------------------------------------------
/**
 * 作業スレッドで画像を変換し、完成した JPEG のバイト列を出力します。
 *
 * # Arguments
 *
 * - `out`: 書き込み先。呼び出し中だけ可変借用します。
 * - `shot`: 上から順に BGRA の画素を持つ画像。参照を保持せず、内容を変更しません。
 *
 * # Returns
 *
 * 全バイトを書き込めた場合は `Ok(())` を返します。
 *
 * # Errors
 *
 * 寸法とデータ量の不一致、変換失敗、書き込み失敗を返します。書き込み開始後に失敗すると、
 * 呼び出し元の出力先に一部のバイトが残る場合があります。
 */
//------------------------------------------------------------------------------
pub(super) fn encode(out: &mut impl Write, shot: &Shot) -> io::Result<()> {
	let row = i32::try_from(stride(shot)?).map_err(|_| io::ErrorKind::InvalidInput)?;
	// SAFETY: 専用スレッドで COM を初期化し、同じスレッドの終了前に解放する。
	unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
		.ok()
		.map_err(io::Error::other)?;
	let _com = Com;
	let session = Session::start()?;
	let encoder = session.jpeg_encoder()?;
	// SAFETY: OS が新規確保する作業用メモリの解放責任をストリームに渡す。
	let stream =
		unsafe { CreateStreamOnHGlobal(Default::default(), true) }.map_err(io::Error::other)?;
	let mut bitmap = null_mut();
	// SAFETY: 正の行幅と全行の長さを検証済み。上の行から借用した画素を変換中と画像の破棄まで保持する。
	check(unsafe {
		gp::GdipCreateBitmapFromScan0(
			shot.width,
			shot.height,
			row,
			RGB32,
			shot.pixels.as_ptr(),
			&mut bitmap,
		)
	})?;
	let bitmap = Raster(bitmap);
	let mut quality = JPEG_QUALITY;
	let parameters = gp::EncoderParameters {
		Count: 1,
		Parameter: [gp::EncoderParameter {
			Guid: gp::EncoderQuality,
			NumberOfValues: 1,
			Type: gp::EncoderParameterValueTypeLong as u32,
			Value: from_mut(&mut quality).cast(),
		}],
	};
	// SAFETY: 画像、ストリーム、32 ビットの品質引数は同期呼び出しの間有効。
	check(unsafe {
		gp::GdipSaveImageToStream(bitmap.0.cast(), stream.as_raw(), &encoder, &parameters)
	})?;
	// SAFETY: 書き込みを終えた同じストリームを先頭へ戻す。
	unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }.map_err(io::Error::other)?;
	let mut buffer = [0_u8; 16 * 1024];
	// 圧縮済みのデータを分割して転送し、終端か入出力エラーで終了する。
	loop {
		let mut read = 0;
		// SAFETY: 渡す長さは書き込み先の容量に一致し、実際の読み込み長は別の変数へ返る。
		unsafe {
			stream.Read(
				buffer.as_mut_ptr().cast(),
				buffer.len() as u32,
				Some(&mut read),
			)
		}
		.ok()
		.map_err(io::Error::other)?;
		// 空の読み取りを終端とし、直前のデータを二度出力しない。
		if read == 0 {
			return Ok(());
		}
		out.write_all(&buffer[..read as usize])?;
	}
}

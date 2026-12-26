//------------------------------------------------------------------------------
/*!
 * - ファイル: bitmap.rs
 * - 概要: 編集時点の PDF から指定ページだけをメモリ上で描画します
 * - バージョン: 01.01.00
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

use std::{io, marker::PhantomData};
use windows::{
	Data::Pdf::{PdfDocument, PdfPage, PdfPageRenderOptions},
	Foundation::Size,
	Graphics::Imaging::{
		BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat, BitmapTransform, ColorManagementMode,
		ExifOrientationMode,
	},
	Storage::Streams::{DataWriter, InMemoryRandomAccessStream},
	UI::Color,
	Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
};

// BGRA 画像一枚を最大 64 MiB に制限する
const MAX_SIDE: u32 = 4096;

/// UI が所有できる一ページ分の画素です。原文や Windows Runtime への参照を持ちません
pub(super) struct Bitmap {
	/// 画像の幅（画素）
	pub(super) width: i32,
	/// 画像の高さ（画素）
	pub(super) height: i32,
	/// 左上から行ごとに隙間なく並べた、不透明な BGRA 各 8 ビットの画素列
	pub(super) pixels: Vec<u8>,
}

/// 描画用の Windows Runtime 初期化一回分を呼び出し元のスレッドに限定します
struct Apartment {
	/// 初期化したスレッド以外への移動を禁止します
	thread: PhantomData<*const ()>,
}

impl Drop for Apartment {
	//------------------------------------------------------------------------------
	/** 描画用オブジェクトの解放後に、同じスレッドで初期化を解除します */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: RoInitialize の成功時だけ生成し、S_FALSE も含めて一度だけ解除する
		unsafe { RoUninitialize() }
	}
}

//------------------------------------------------------------------------------
/**
 * 編集中の PDF を一時ファイルを介さずに描画します
 *
 * # Arguments
 *
 * - `bytes`: 操作開始時点の PDF 全体。本呼び出し中だけ借用します
 * - `page`: 1 から始まるページ番号
 * - `width`: 希望する画像幅（画素）。縦横比を保ち、両辺とも上限に収めます
 *
 * # Returns
 *
 * テーマによらず白い用紙上に描いた一ページ分の画像を返します
 *
 * # Errors
 *
 * ページ番号や寸法が無効な場合、読み込み・描画・復号に失敗した場合は
 * 途中の画像を破棄します。原本や編集内容は変更しません
 *
 * # Thread Safety
 *
 * Windows Runtime の非同期操作の完了を待つため、作業スレッドで呼び出します
 */
//------------------------------------------------------------------------------
pub(super) fn render(bytes: &[u8], page: u32, width: u32) -> io::Result<Bitmap> {
	// 0 始まりのページ番号への変換と、描画寸法の自動選択を防ぐための検査
	if page == 0 || width == 0 {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	with_document(bytes, |document| {
		let output = InMemoryRandomAccessStream::new()?;
		// 選択中のページを取得できない場合に別のページで代用しない
		if page > document.PageCount()? {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let page = document.GetPage(page - 1)?;
		let result = draw(&page, width, &output);
		// 描画の失敗時にもページを閉じ、最初のエラーを優先する
		let closed = page.Close();
		result?;
		closed?;
		decode(&output, MAX_SIDE)
	})
}

//------------------------------------------------------------------------------
/** 作業スレッド上で原本を開き、処理結果を返してから同じスレッドで WinRT を終了します */
//------------------------------------------------------------------------------
pub(super) fn with_document<T>(
	bytes: &[u8],
	action: impl FnOnce(&PdfDocument) -> io::Result<T>,
) -> io::Result<T> {
	// SAFETY: 現在の作業スレッドを MTA として初期化し、成功時だけ解除を予約する
	unsafe { RoInitialize(RO_INIT_MULTITHREADED) }?;
	let _apartment = Apartment {
		thread: PhantomData,
	};
	let input = InMemoryRandomAccessStream::new()?;
	let writer = DataWriter::CreateDataWriter(&input)?;
	// WinRT の書き込み長は u32。全体を二重に蓄積せず 1 MiB ずつ転送する
	for chunk in bytes.chunks(1024 * 1024) {
		writer.WriteBytes(chunk)?;
		// 欠落した文書を描画しない
		if writer.StoreAsync()?.join()? as usize != chunk.len() {
			return Err(io::ErrorKind::WriteZero.into());
		}
	}
	writer.DetachStream()?;
	input.Seek(0)?;
	let document = PdfDocument::LoadFromStreamAsync(&input)?.join()?;
	action(&document)
}

//------------------------------------------------------------------------------
/** 分割用の一面を指定画素数で描画し、描画寸法の不一致や過大な用紙は出力前に拒否します */
//------------------------------------------------------------------------------
pub(super) fn raster(page: &PdfPage, w: u32, h: u32) -> io::Result<Bitmap> {
	if w == 0 || h == 0 || w > 16000 || h > 16000 || w * h > 40000000 {
		return Err(io::Error::other(
			"用紙サイズが範囲外です。解像度を下げてください。",
		));
	}
	let output = InMemoryRandomAccessStream::new()?;
	paint(page, w, h, &output)?;
	let result = decode(&output, 16000)?;
	if (result.width, result.height) != (w as i32, h as i32) {
		return Err(io::ErrorKind::InvalidData.into());
	}
	Ok(result)
}

//------------------------------------------------------------------------------
/** 指定した辺長の上限を確認して BGRA の画素だけを取り出します */
//------------------------------------------------------------------------------
fn decode(output: &InMemoryRandomAccessStream, limit: u32) -> io::Result<Bitmap> {
	output.Seek(0)?;
	let decoder = BitmapDecoder::CreateAsync(output)?.join()?;
	let (width, height) = (decoder.PixelWidth()?, decoder.PixelHeight()?);
	// OS の返した実寸法でも上限を確認してから画素を展開する
	if !(1..=limit).contains(&width) || !(1..=limit).contains(&height) {
		return Err(io::ErrorKind::InvalidData.into());
	}
	let pixels = decoder
		.GetPixelDataTransformedAsync(
			BitmapPixelFormat::Bgra8,
			BitmapAlphaMode::Straight,
			&BitmapTransform::new()?,
			ExifOrientationMode::IgnoreExifOrientation,
			ColorManagementMode::DoNotColorManage,
		)?
		.join()?
		.DetachPixelData()?;
	// 両辺は最大 16000 のため、バイト数は u32、各辺は i32 に収まる
	if pixels.len() != (width * height * 4) as usize {
		return Err(io::ErrorKind::InvalidData.into());
	}
	Ok(Bitmap {
		width: width as i32,
		height: height as i32,
		pixels: pixels.to_vec(),
	})
}

//------------------------------------------------------------------------------
/**
 * 借用した `page` を希望幅 `width`（画素）に合わせて `output` に描画します
 *
 * # Errors
 *
 * 用紙寸法が不正な場合や描画が失敗した場合は、呼び出し元が出力を破棄します。
 * 非同期描画の完了を待つため、作業スレッドで実行します
 */
//------------------------------------------------------------------------------
fn draw(page: &PdfPage, width: u32, output: &InMemoryRandomAccessStream) -> io::Result<()> {
	let Size {
		Width: w,
		Height: h,
	} = page.Size()?;
	// 外部文書の寸法を使う前に、ゼロ除算や非有限の倍率を排除する
	if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
		return Err(io::ErrorKind::InvalidData.into());
	}
	let scale =
		(f64::from(width.min(MAX_SIDE)) / f64::from(w)).min(f64::from(MAX_SIDE) / f64::from(h));
	let dimension = |side: f32| (f64::from(side) * scale).round().max(1.0) as u32;
	paint(page, dimension(w), dimension(h), output)
}

//------------------------------------------------------------------------------
/** 背景を白に固定し、指定した寸法でメモリ上のストリームに描きます */
//------------------------------------------------------------------------------
fn paint(
	page: &PdfPage,
	width: u32,
	height: u32,
	output: &InMemoryRandomAccessStream,
) -> io::Result<()> {
	let options = PdfPageRenderOptions::new()?;
	options.SetDestinationWidth(width)?;
	options.SetDestinationHeight(height)?;
	options.SetBackgroundColor(Color {
		A: 255,
		R: 255,
		G: 255,
		B: 255,
	})?;
	page.RenderWithOptionsToStreamAsync(output, &options)?
		.join()?;
	Ok(())
}

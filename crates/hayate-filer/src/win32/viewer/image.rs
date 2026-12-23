//------------------------------------------------------------------------------
/*!
 * - ファイル: image.rs
 * - 概要: GDI+ で画像の先頭フレームを読み、画面と印刷先に描画します。
 * - バージョン: 01.01.01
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

use std::{
	io,
	path::Path,
	ptr::{null, null_mut},
};
use windows_sys::Win32::Graphics::{Gdi as gdi, GdiPlus as gp};

use super::{print::Printer, transform::View};
use crate::win32::shell_menu::shell_path;

// GDI+ の PixelFormat32bppPARGB。外部コーデックを使わず、1 画素 4 バイトに変換する。
const PARGB: i32 =
	(11 | (32 << 8) | gp::PixelFormatGDI | gp::PixelFormatAlpha | gp::PixelFormatPAlpha) as i32;
// 画像一枚の展開先を 256 MiB 以内に留める。過大な辺も描画座標の計算前に除外する。
const MAX_PIXELS: u32 = 64 * 1024 * 1024;
const MAX_SIDE: u32 = 65_535;
const WHITE: u32 = 0xffff_ffff;

/// 初期化したスレッドで最後に解放する GDI+ のトークンです。
struct Session(usize);

impl Drop for Session {
	//------------------------------------------------------------------------------
	/** 作成した GDI+ オブジェクトの破棄後に、対応する初期化一回分を終了します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 初期化成功時だけ保持するトークンで、ワーカー内の全オブジェクトより長く生存する。
		unsafe { gp::GdiplusShutdown(self.0) };
	}
}

/// 生成済みの GDI+ ビットマップを作業スレッド内で単独所有します。
struct Raster(*mut gp::GpBitmap);

impl Raster {
	//------------------------------------------------------------------------------
	/** 指定寸法の独立した画像を指定した背景色から描きます。描画が失敗した場合は空の画像を残しません。 */
	//------------------------------------------------------------------------------
	fn render(
		area: (i32, i32),
		background: u32,
		draw: impl FnOnce(Graphics) -> io::Result<()>,
	) -> io::Result<Self> {
		let mut bitmap = null_mut();
		// SAFETY: 検査済みの画像または表示枠だけを確保し、空の Scan0 で GDI+ が画素を所有する。
		check(unsafe {
			gp::GdipCreateBitmapFromScan0(area.0, area.1, 0, PARGB, null(), &mut bitmap)
		})?;
		let target = Self(bitmap);
		let mut raw = null_mut();
		// SAFETY: 出力ビットマップは Graphics の解放まで保持する。
		check(unsafe { gp::GdipGetImageGraphicsContext(target.0.cast(), &mut raw) })?;
		let graphics = Graphics(raw);
		// SAFETY: 描画前の画像を不透明な指定色にし、透過画素の下地も揃える。
		check(unsafe { gp::GdipGraphicsClear(graphics.0, background) })?;
		draw(graphics)?;
		Ok(target)
	}
}

impl Drop for Raster {
	//------------------------------------------------------------------------------
	/** 描画終了後に画像を一度だけ破棄し、読み込み元のファイルを閉じます。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: GpBitmap は GpImage の派生型。生存しているセッション内で所有分だけ破棄する。
		unsafe { gp::GdipDisposeImage(self.0.cast()) };
	}
}

/// 描画対象を処理中だけ借用する GDI+ のグラフィックスです。
struct Graphics(*mut gp::GpGraphics);

impl Drop for Graphics {
	//------------------------------------------------------------------------------
	/** ビットマップの転送や印刷ページの終了より前に描画を完了します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: GDI+ が正常に返したオブジェクトを描画元スレッドで一度だけ返す。
		unsafe { gp::GdipDeleteGraphics(self.0) };
	}
}

/// 画像境界で元の画素を折り返して補間する GDI+ の描画属性です。
struct Edges(*mut gp::GpImageAttributes);

impl Drop for Edges {
	//------------------------------------------------------------------------------
	/** ワーカー上で最後の描画に使用した後、GDI+ の終了前に属性を解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 生成済みで他の描画から参照されていない属性を一度だけ破棄する。
		unsafe { gp::GdipDisposeImageAttributes(self.0) };
	}
}

/// 画面サイズに描画済みで、どの DC にも選択されていない GDI ビットマップです。
pub(super) struct Preview(pub(super) gdi::HBITMAP);

// SAFETY: GDI+ と別個に作成した HBITMAP の単独所有権だけを渡す。
// 作業スレッドは送信後にアクセスせず、UI では STATIC から取り外した後で破棄する。
unsafe impl Send for Preview {}

impl Drop for Preview {
	//------------------------------------------------------------------------------
	/** 未表示の結果またはコントロールから取り外した画像を、現在の所有スレッドで解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 生成または STATIC からの回収時に取得した参照のないハンドルを一度だけ解放する。
		unsafe { gdi::DeleteObject(self.0) };
	}
}

/// 元のファイルを閉じた後で繰り返し表示・印刷する画像です。
pub(super) struct Image {
	/// 表示画素のコピーです。セッションより先に破棄します。
	bitmap: Raster,
	/// 拡大時の端の色抜けを防ぐ描画属性です。
	edges: Edges,
	/// 回転前の幅と高さをピクセル単位で保持します。
	pub(super) size: (i32, i32),
	/// 読み込みから最終描画まで有効な GDI+ 環境です。
	_session: Session,
}

//------------------------------------------------------------------------------
/** GDI+ の失敗を OS 独自の状態番号とともに返します。成功時だけ出力値を使用できます。 */
//------------------------------------------------------------------------------
fn check(status: gp::Status) -> io::Result<()> {
	// GDI+ は GetLastError とは別の状態番号を返す。
	if status != gp::Ok {
		return Err(io::Error::other(format!("GDI+ ({status})")));
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 展開上限とゼロ寸法を検査し、安全に座標として扱える画像サイズだけを返します。 */
//------------------------------------------------------------------------------
fn dimensions(width: u32, height: u32) -> io::Result<(i32, i32)> {
	// 過大な画像は作業用ビットマップを作る前に拒否する。
	if !(1..=MAX_SIDE).contains(&width)
		|| !(1..=MAX_SIDE).contains(&height)
		|| width
			.checked_mul(height)
			.is_none_or(|count| count > MAX_PIXELS)
	{
		return Err(io::ErrorKind::InvalidData.into());
	}
	Ok((width as i32, height as i32))
}

impl Image {
	//------------------------------------------------------------------------------
	/** 作業スレッドで絶対パスの画像を複製します。成否にかかわらず元ファイルはここで閉じます。 */
	//------------------------------------------------------------------------------
	pub(super) fn load(path: &Path) -> io::Result<Self> {
		let name = shell_path(path)?;
		let input = gp::GdiplusStartupInput {
			GdiplusVersion: 1,
			SuppressExternalCodecs: 1,
			..Default::default()
		};
		let mut token = 0;
		// SAFETY: 入出力は同期中有効。既定のバックグラウンド処理を使いコールバックを渡さない。
		check(unsafe { gp::GdiplusStartup(&mut token, &input, null_mut()) })?;
		let session = Session(token);
		let mut source = null_mut();
		// SAFETY: 検査済みの UTF-16 絶対パスを同期中保持し、成功時だけ所有権を得る。
		check(unsafe { gp::GdipCreateBitmapFromFile(name.as_ptr(), &mut source) })?;
		let original = Raster(source);
		let (mut width, mut height) = (0, 0);
		// SAFETY: 生存中の GpBitmap を GpImage として借用し、それぞれ一つの u32 を受け取る。
		unsafe {
			check(gp::GdipGetImageWidth(original.0.cast(), &mut width))?;
			check(gp::GdipGetImageHeight(original.0.cast(), &mut height))?;
		}
		let size = dimensions(width, height)?;
		// GDI+ の領域複製はファイルを参照し続けるため、独立した全画素を描画して確定する。
		let bitmap = Raster::render(size, WHITE, |graphics| {
			// SAFETY: 検査済みの元画像と同じ寸法へ同期描画する。両方とも呼び出し中有効。
			check(unsafe {
				gp::GdipDrawImageRectI(graphics.0, original.0.cast(), 0, 0, size.0, size.1)
			})
		})?;
		drop(original);
		let mut attributes = null_mut();
		// SAFETY: 初期化済み GDI+ を同じスレッドから呼び、新規属性を単独所有する。
		check(unsafe { gp::GdipCreateImageAttributes(&mut attributes) })?;
		let edges = Edges(attributes);
		// SAFETY: 属性はまだ描画に使われておらず、反転補間用に設定する。
		check(unsafe {
			gp::GdipSetImageAttributesWrapMode(edges.0, gp::WrapModeTileFlipXY, 0, 0)
		})?;
		Ok(Self {
			bitmap,
			edges,
			size,
			_session: session,
		})
	}

	//------------------------------------------------------------------------------
	/** 確定した表示条件を出力先へ描きます。失敗時も描画を終了し、元の画像を維持します。 */
	//------------------------------------------------------------------------------
	fn draw(&self, graphics: Graphics, area: (i32, i32), view: View) -> io::Result<()> {
		let points = view
			.corners(self.size, area)
			.map(|(x, y)| gp::Point { X: x, Y: y });
		// SAFETY: このワーカーが持つ描画先と元画像を同期中保持し、物理単位をピクセルに統一する。
		unsafe {
			check(gp::GdipSetPageUnit(graphics.0, gp::UnitPixel))?;
			check(gp::GdipSetPixelOffsetMode(
				graphics.0,
				gp::PixelOffsetModeHalf,
			))?;
			check(gp::GdipSetInterpolationMode(
				graphics.0,
				gp::InterpolationModeHighQualityBicubic,
			))?;
		}
		// SAFETY: 出力先は 3 点、入力は検査済みの元画像全域。同期中に描画属性も保持する。
		check(unsafe {
			gp::GdipDrawImagePointsRectI(
				graphics.0,
				self.bitmap.0.cast(),
				points.as_ptr(),
				3,
				0,
				0,
				self.size.0,
				self.size.1,
				gp::UnitPixel,
				self.edges.0,
				0,
				null_mut(),
			)
		})
	}

	//------------------------------------------------------------------------------
	/** 表示枠と同じ寸法で画像を用意し、成功時だけ独立した HBITMAP を呼び出し元へ移します。 */
	//------------------------------------------------------------------------------
	pub(super) fn preview(&self, area: (i32, i32), view: View) -> io::Result<Preview> {
		let target = Raster::render(
			area,
			// 暗色時は画像の余白にもプレビュー用の背景を使う
			if view.dark {
				super::super::theme::PREVIEW
			} else {
				WHITE
			},
			|graphics| self.draw(graphics, area, view),
		)?;
		let mut result = null_mut();
		// SAFETY: 描画終了後の画像を GDI に複製する。戻り値は GDI+ の終了後も独立して有効。
		check(unsafe { gp::GdipCreateHBITMAPFromBitmap(target.0, &mut result, WHITE) })?;
		Ok(Preview(result))
	}

	//------------------------------------------------------------------------------
	/** 印刷を確定した一ページの DC に回転後の全体を描きます。失敗時は印刷側が中止します。 */
	//------------------------------------------------------------------------------
	pub(super) fn print(&self, printer: Printer, view: View) -> io::Result<()> {
		printer.page(|dc, area| self.draw_page(dc, area, view))
	}

	//------------------------------------------------------------------------------
	/** 借用した一ページの描画先に、表示中の回転だけを反映します。失敗時は呼び出し元が中止します。 */
	//------------------------------------------------------------------------------
	fn draw_page(&self, dc: gdi::HDC, area: (i32, i32), view: View) -> io::Result<()> {
		let mut raw = null_mut();
		// SAFETY: 一ページの処理中だけ借用する DC。終了処理の前に Graphics を解放する。
		check(unsafe { gp::GdipCreateFromHDC(dc, &mut raw) })?;
		self.draw(Graphics(raw), area, view.page(self.size, area))
	}
}

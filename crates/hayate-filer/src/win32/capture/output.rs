//------------------------------------------------------------------------------
/*!
 * - ファイル: output.rs
 * - 概要: 編集した画面画像のクリップボード転送と PNG・JPEG・PDF 保存を行います。
 * - バージョン: 01.02.00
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

mod jpeg;
mod pdf;

use super::Shot;
use flate2::{Compression, Crc, write::ZlibEncoder};
use std::{
	cell::RefCell,
	ffi::OsString,
	fs::{self, File},
	io::{self, Write},
	os::windows::ffi::{OsStrExt, OsStringExt},
	path::{Path, PathBuf},
	rc::Rc,
	thread::{self, JoinHandle},
	time::SystemTime,
};
use windows_sys::{
	Win32::{
		Foundation::{GlobalFree, HWND},
		Graphics::Gdi::BITMAPINFOHEADER,
		Storage::FileSystem::MoveFileW,
		System::{DataExchange as clip, Memory as mem, Ole::CF_DIB},
		UI::Controls::Dialogs as dlg,
	},
	core::w,
};

thread_local! {
	/// UI スレッドで開始した保存要求を、編集画面の寿命と独立に管理します。
	static WRITER: RefCell<Option<JoinHandle<io::Result<PathBuf>>>> = const {RefCell::new(None)};
}

//------------------------------------------------------------------------------
/** 画像の幅、高さと実データの一致を調べ、一行のバイト数を返します。 */
//------------------------------------------------------------------------------
fn stride(shot: &Shot) -> io::Result<usize> {
	let row = shot.width.max(0) as usize * 4;
	// ヘッダーの寸法と画素領域の不一致による範囲外の転送を防ぐ。
	if shot.width <= 0
		|| shot.height <= 0
		|| row.checked_mul(shot.height as usize) != Some(shot.pixels.len())
	{
		return Err(io::ErrorKind::InvalidInput.into());
	}
	Ok(row)
}

//------------------------------------------------------------------------------
/** UI スレッドで owner の画像を下から順に並べた 32 ビット DIB として転送します。失敗しても編集内容は維持します。 */
//------------------------------------------------------------------------------
pub(super) fn copy(owner: HWND, shot: &Shot) -> io::Result<()> {
	let row = stride(shot)?;
	let offset = size_of::<BITMAPINFOHEADER>();
	let header = BITMAPINFOHEADER {
		biSize: offset as u32,
		biWidth: shot.width,
		biHeight: shot.height,
		biPlanes: 1,
		biBitCount: 32,
		..Default::default()
	};
	// SAFETY: 検査済みの行数とヘッダー分を確保し、ロック中だけ末尾まで一行ずつ書き込む。
	unsafe {
		let data = mem::GlobalAlloc(mem::GMEM_MOVEABLE, offset + shot.pixels.len());
		// クリップボード用の領域がなければロックや書き込みを行わない。
		if data.is_null() {
			return Err(io::Error::last_os_error());
		}
		let dest = mem::GlobalLock(data).cast::<u8>();
		// 固定できなかった領域を返し、解放前に取得したエラーを伝える。
		if dest.is_null() {
			let error = io::Error::last_os_error();
			GlobalFree(data);
			return Err(error);
		}
		dest.cast::<BITMAPINFOHEADER>().write_unaligned(header);
		// 正の高さを持つ DIB に合わせ、画像の最下行から順に格納する。
		for (index, line) in shot.pixels.rchunks_exact(row).enumerate() {
			std::ptr::copy_nonoverlapping(line.as_ptr(), dest.add(offset + index * row), row);
		}
		mem::GlobalUnlock(data);
		// SAFETY: 転送に成功した場合だけ所有権が OS に移る。開いた場合は必ず同じスレッドで閉じる。
		let opened = clip::OpenClipboard(owner) != 0;
		let transferred = opened
			&& clip::EmptyClipboard() != 0
			&& !clip::SetClipboardData(u32::from(CF_DIB), data).is_null();
		let error = io::Error::last_os_error();
		// 開けたクリップボードは登録に失敗した場合も閉じる。
		if opened {
			clip::CloseClipboard();
		}
		// OS に所有権を移せなかった場合だけ自分で領域を解放する。
		if !transferred {
			GlobalFree(data);
			return Err(error);
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** UI スレッドで caption を見出しに形式と保存先を選び、確定時点の複製を専用スレッドに渡します。取消時には何も作りません。 */
//------------------------------------------------------------------------------
pub(super) fn save(owner: HWND, shot: &Shot, caption: &str) -> io::Result<()> {
	save_as(owner, caption, std::iter::once(shot), false)
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで `owner` に見出し `caption` の PDF 保存先選択を表示し、
 * `shots` の並び順を維持して一つの保存ジョブを開始します。
 * 取消は成功扱いとし、未選択、保存中、起動失敗時は画像や保存先を変更せずエラーを返します。
 * 開始後の結果は [`completed`] で回収します。
 */
//------------------------------------------------------------------------------
pub(super) fn save_pdf(owner: HWND, shots: &[Rc<Shot>], caption: &str) -> io::Result<()> {
	save_as(owner, caption, shots.iter().map(Rc::as_ref), true)
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで `owner` の保存画面に `caption` を表示し、確定後だけ `shots` を複製します。
 * `pdf_only` の場合は一枚でも PDF に限定します。取消時は何も作らず正常終了し、
 * 入力不正、メモリ確保や保存の開始失敗では既存ファイルを変更しません。
 */
//------------------------------------------------------------------------------
fn save_as<'a>(
	owner: HWND,
	caption: &str,
	shots: impl ExactSizeIterator<Item = &'a Shot>,
	pdf_only: bool,
) -> io::Result<()> {
	// 対象のない要求では保存先を尋ねない。
	if shots.len() == 0 {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	// 先の保存結果を取りこぼさないよう同時に二件目を開始しない。
	if saving() {
		return Err(io::ErrorKind::WouldBlock.into());
	}
	let title = super::super::wide(&format!("{caption} — {}", crate::TITLE));
	// 標準ダイアログで選んだ種類に応じて拡張子を補完し、最終名で上書きを確認する。
	let (filter, extension) = if pdf_only {
		(w!("PDF (*.pdf)\0*.pdf\0"), w!("pdf"))
	} else {
		(
			w!("PNG (*.png)\0*.png\0JPEG (*.jpg, *.jpeg)\0*.jpg;*.jpeg\0PDF (*.pdf)\0*.pdf\0"),
			w!("png"),
		)
	};
	let mut name: Vec<_> = "Screenshot".encode_utf16().collect();
	name.resize(32768, 0);
	let mut dialog = dlg::OPENFILENAMEW {
		lStructSize: size_of::<dlg::OPENFILENAMEW>() as u32,
		hwndOwner: owner,
		lpstrTitle: title.as_ptr(),
		lpstrFilter: filter,
		nFilterIndex: 1,
		lpstrDefExt: extension,
		lpstrFile: name.as_mut_ptr(),
		nMaxFile: name.len() as u32,
		Flags: dlg::OFN_EXPLORER
			| dlg::OFN_DONTADDTORECENT
			| dlg::OFN_NOCHANGEDIR
			| dlg::OFN_PATHMUSTEXIST
			| dlg::OFN_OVERWRITEPROMPT
			| dlg::OFN_HIDEREADONLY
			| dlg::OFN_NOTESTFILECREATE,
		..Default::default()
	};
	// SAFETY: 呼び出し中は親と書き込み先が有効で、選択後はパスを所有する。
	unsafe {
		// 保存先が確定しない場合は作業スレッドを起動しない。
		if dlg::GetSaveFileNameW(&mut dialog) == 0 {
			// 利用者の取消は正常終了とし、ダイアログの失敗と区別する。
			return if dlg::CommDlgExtendedError() == 0 {
				Ok(())
			} else {
				Err(io::ErrorKind::Other.into())
			};
		}
	}
	let end = name
		.iter()
		.position(|&v| v == 0)
		.ok_or(io::ErrorKind::InvalidInput)?;
	let path = PathBuf::from(OsString::from_wide(&name[..end]));
	// 相対パスや代替データストリームを出力先に使わない。
	if !path.is_absolute()
		|| path
			.file_name()
			.is_none_or(|n| n.encode_wide().any(|c| c == 58))
	{
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let format = Format::from_path(&path)?;
	// 別形式の拡張子が直接入力されても、複数画像を一枚に切り詰めない。
	if pdf_only && format != Format::Pdf {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	// モーダル表示中の再入で別の保存が始まった場合も、その完了通知を保持する。
	if saving() {
		return Err(io::ErrorKind::WouldBlock.into());
	}
	let mut snapshots = Vec::new();
	snapshots
		.try_reserve_exact(shots.len())
		.map_err(|_| io::ErrorKind::OutOfMemory)?;
	// UI 所有の Rc は渡さず、選択された画素の複製だけを作業スレッドに移す。
	for shot in shots {
		stride(shot)?;
		let mut pixels = Vec::new();
		pixels
			.try_reserve_exact(shot.pixels.len())
			.map_err(|_| io::ErrorKind::OutOfMemory)?;
		pixels.extend_from_slice(&shot.pixels);
		snapshots.push(Shot {
			width: shot.width,
			height: shot.height,
			pixels,
		});
	}
	let handle = thread::Builder::new()
		.name("screenshot-save".into())
		.spawn(move || {
			write_images(&path, &snapshots, format)?;
			Ok(path)
		})?;
	WRITER.with(|job| job.replace(Some(handle)));
	Ok(())
}

//------------------------------------------------------------------------------
/** UI スレッドが未回収の保存処理を持つときだけ真です。 */
//------------------------------------------------------------------------------
pub(super) fn saving() -> bool {
	WRITER.with(|job| job.borrow().is_some())
}

//------------------------------------------------------------------------------
/** UI タイマーで終了済みの保存結果だけを一度回収し、作業中は即座に戻ります。 */
//------------------------------------------------------------------------------
pub(super) fn completed() -> Option<io::Result<PathBuf>> {
	WRITER.with(|job| {
		// 未完了の保存は次のタイマー通知で調べ、UI を待たせない。
		if !job.borrow().as_ref()?.is_finished() {
			return None;
		}
		Some(
			job.take()?
				.join()
				.unwrap_or_else(|_| Err(io::ErrorKind::Other.into())),
		)
	})
}

//------------------------------------------------------------------------------
/** 保存先が通常ファイルのときだけサイズと更新日時を取得します。リンク等の置換は拒否します。 */
//------------------------------------------------------------------------------
fn stamp(path: &Path) -> io::Result<Option<(u64, SystemTime)>> {
	match fs::symlink_metadata(path) {
		Ok(m) if m.is_file() => Ok(Some((m.len(), m.modified()?))),
		Ok(_) => Err(io::ErrorKind::InvalidInput.into()),
		Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
		Err(e) => Err(e),
	}
}

/// スクリーンショットの保存形式です。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
	/// 原寸の可逆圧縮画像です。
	Png,
	/// 写真向けの非可逆圧縮画像です。
	Jpeg,
	/// 元画像ごとに一ページを割り当てます。
	Pdf,
}

impl Format {
	//------------------------------------------------------------------------------
	/** 上書き確認を済ませた path の拡張子から形式を決め、未対応の名前は書き込む前に拒否します。 */
	//------------------------------------------------------------------------------
	fn from_path(path: &Path) -> io::Result<Self> {
		match path
			.extension()
			.and_then(|ext| ext.to_str())
			.map(str::to_ascii_lowercase)
			.as_deref()
		{
			Some("png") => Ok(Self::Png),
			Some("jpg" | "jpeg") => Ok(Self::Jpeg),
			Some("pdf") => Ok(Self::Pdf),
			_ => Err(io::ErrorKind::InvalidInput.into()),
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 作業スレッドで `shots` を `format` 形式の一時ファイルに出力し、完成後に `path` へ公開します。
 * PDF 以外は一枚だけを受け付けます。競合・失敗時には自分の一時ファイルだけを除去します。
 */
//------------------------------------------------------------------------------
fn write_images(path: &Path, shots: &[Shot], format: Format) -> io::Result<()> {
	let before = stamp(path)?;
	let temp = path.with_added_extension(format!("{}.tmp", std::process::id()));
	let mut file = File::create_new(&temp)?;
	let commit = || {
		// 保存形式ごとに対象枚数を守り、画像の欠落した出力を公開しない。
		match (format, shots) {
			(Format::Png, [shot]) => encode_png(&mut file, shot)?,
			(Format::Jpeg, [shot]) => jpeg::encode(&mut file, shot)?,
			(Format::Pdf, _) => pdf::encode(&mut file, shots)?,
			_ => return Err(io::ErrorKind::InvalidInput.into()),
		}
		file.sync_all()?;
		drop(file);
		// 出力中に保存先の有無、長さ、更新時刻が変わったら上書きを中止する。
		if stamp(path)? != before {
			return Err(io::ErrorKind::AlreadyExists.into());
		}
		// 既存ファイルを置換する経路と新しい名前を確保する経路を分ける。
		if before.is_some() {
			return fs::rename(&temp, path);
		}
		let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
		// SAFETY: 二つの終端付きパスを同期処理中保持し、競合した新規ファイルは置換しない。
		super::super::frame::check(unsafe { MoveFileW(wide(&temp).as_ptr(), wide(path).as_ptr()) })
	};
	// 確定できなかった作業ファイルを回収し、回収の失敗も伝える。
	if let Err(e) = commit() {
		fs::remove_file(&temp)?;
		return Err(e);
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** PNG の一チャンクを長さ、種類、内容、検査値の順に出力します。 */
//------------------------------------------------------------------------------
fn chunk(out: &mut impl Write, kind: &[u8; 4], data: &[u8]) -> io::Result<()> {
	let mut crc = Crc::new();
	crc.update(kind);
	crc.update(data);
	let size = u32::try_from(data.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
	out.write_all(&size.to_be_bytes())?;
	out.write_all(kind)?;
	out.write_all(data)?;
	out.write_all(&crc.sum().to_be_bytes())
}

//------------------------------------------------------------------------------
/** 不透明な画素を RGB 順に変換し、上の行から PNG の非インターレース形式で圧縮します。 */
//------------------------------------------------------------------------------
fn encode_png(out: &mut impl Write, shot: &Shot) -> io::Result<()> {
	let row = stride(shot)?;
	let mut header = [0; 13];
	header[..4].copy_from_slice(&shot.width.to_be_bytes());
	header[4..8].copy_from_slice(&shot.height.to_be_bytes());
	header[8] = 8;
	header[9] = 2;
	out.write_all(b"\x89PNG\r\n\x1a\n")?;
	chunk(out, b"IHDR", &header)?;
	let mut rgb = Vec::with_capacity(1 + row / 4 * 3);
	let mut stream = ZlibEncoder::new(Vec::new(), Compression::fast());
	// PNG の各走査行の先頭にフィルターなしの指定を置く。
	for line in shot.pixels.chunks_exact(row) {
		rgb.clear();
		rgb.push(0);
		// 各画素を BGRA から RGB に並べ替えて不透明な画像として保存する。
		for pixel in line.as_chunks::<4>().0 {
			rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
		}
		stream.write_all(&rgb)?;
	}
	chunk(out, b"IDAT", &stream.finish()?)?;
	chunk(out, b"IEND", &[])
}

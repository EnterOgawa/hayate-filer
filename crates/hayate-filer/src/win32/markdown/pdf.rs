//------------------------------------------------------------------------------
/*!
 * - ファイル: pdf.rs
 * - 概要: Markdown の表示内容を PDF に保存します。
 * - バージョン: 01.01.01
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

mod print;

use super::{format, rich, wide};
use crate::win32::drag_copy::Apartment;
use std::{
	ffi::OsString,
	fs::{self, File},
	io::{self, Read, Seek, SeekFrom},
	os::windows::ffi::{OsStrExt, OsStringExt},
	path::{Path, PathBuf},
	ptr::{null, null_mut},
	time::{Duration, Instant, SystemTime},
};
use windows_sys::{
	Win32::{
		Foundation::HWND,
		UI::{Controls::Dialogs as dlg, WindowsAndMessaging as wm},
	},
	core::w,
};

//------------------------------------------------------------------------------
/** UI スレッドで source と同じフォルダの同名 PDF を提案し、取消では None を返します。書き込みは行いません。 */
//------------------------------------------------------------------------------
pub(in crate::win32) fn choose(
	owner: HWND,
	source: &Path,
	caption: &str,
) -> io::Result<Option<PathBuf>> {
	let mut buffer: Vec<u16> = source
		.with_extension("pdf")
		.as_os_str()
		.encode_wide()
		.collect();
	// 初期パスと終端 NUL が選択用バッファに収まらなければ表示しない。
	if buffer.len() >= 32768 {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	buffer.resize(32768, 0);
	let title = wide(&format!("{caption} — {}", crate::TITLE));
	let mut dialog = dlg::OPENFILENAMEW {
		lStructSize: size_of::<dlg::OPENFILENAMEW>() as u32,
		hwndOwner: owner,
		lpstrTitle: title.as_ptr(),
		lpstrFilter: w!("PDF (*.pdf)\0*.pdf\0"),
		lpstrDefExt: w!("pdf"),
		lpstrFile: buffer.as_mut_ptr(),
		nMaxFile: buffer.len() as u32,
		Flags: dlg::OFN_EXPLORER
			| dlg::OFN_NOCHANGEDIR
			| dlg::OFN_PATHMUSTEXIST
			| dlg::OFN_OVERWRITEPROMPT
			| dlg::OFN_HIDEREADONLY
			| dlg::OFN_DONTADDTORECENT
			| dlg::OFN_NOTESTFILECREATE,
		..Default::default()
	};
	// SAFETY: 本文の親は同期表示中も有効で、書込み先と各終端付き文字列を復帰まで保持する。
	unsafe {
		// 確定していないバッファから出力先を組み立てない。
		if dlg::GetSaveFileNameW(&mut dialog) == 0 {
			// 共通ダイアログの拡張エラーがない場合だけ利用者による取消として扱う。
			return if dlg::CommDlgExtendedError() == 0 {
				Ok(None)
			} else {
				Err(io::ErrorKind::Other.into())
			};
		}
	}
	let end = buffer
		.iter()
		.position(|&v| v == 0)
		.ok_or(io::ErrorKind::InvalidInput)?;
	let path = PathBuf::from(OsString::from_wide(&buffer[..end]));
	// 通常の PDF ファイルへ出力するため、相対パスや別拡張子、代替データストリームを除く。
	if !path.is_absolute()
		|| !path
			.extension()
			.is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
		|| path
			.file_name()
			.is_none_or(|n| n.encode_wide().any(|v| v == u16::from(b':')))
	{
		return Err(io::ErrorKind::InvalidInput.into());
	}
	Ok(Some(path))
}

/// 作業スレッドで作成し、OLE と DLL の解放より前に破棄する非表示の本文欄です。
struct Body(HWND);
impl Drop for Body {
	//------------------------------------------------------------------------------
	/** 作成したスレッドで本文と画像の参照を解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: このスレッドだけが所有し、外部に公開しないハンドルを一度だけ破棄する。
		unsafe {
			wm::DestroyWindow(self.0);
		}
	}
}

//------------------------------------------------------------------------------
/** 作業スレッドで表示時点の本文を明色で組版し、作業用 file だけに出力します。 */
//------------------------------------------------------------------------------
fn render(source: &str, points: u8, file: &Path) -> io::Result<()> {
	let rtf = format::render(source, false, points)?;
	let _apartment = Apartment::open()?;
	let _library = rich::Library::load()?;
	// SAFETY: 登録済みのシステムクラスと固定文字列を使い、非表示のウィンドウを現在のスレッドだけで扱う。
	let hwnd = unsafe {
		wm::CreateWindowExW(
			0,
			w!("RICHEDIT50W"),
			w!(""),
			wm::WS_POPUP | (wm::ES_MULTILINE | wm::ES_READONLY) as u32,
			0,
			0,
			800,
			1100,
			null_mut(),
			null_mut(),
			null_mut(),
			null(),
		)
	};
	// 印刷専用の本文欄を作れない場合は印刷処理へ進めない。
	if hwnd.is_null() {
		return Err(io::Error::last_os_error());
	}
	let body = Body(hwnd);
	rich::configure(body.0, false)?;
	rich::display(body.0, &rtf, false)?;
	print::print(body.0, file)
}

/// この出力処理が作成した一時ディレクトリ。既知の一件以外は削除しません。
struct Stage(PathBuf);
impl Stage {
	//------------------------------------------------------------------------------
	/** parent 直下に一意の作業場を作り、既存の同名項目には触れません。 */
	//------------------------------------------------------------------------------
	fn new(parent: &Path) -> io::Result<Self> {
		let id = SystemTime::now()
			.duration_since(SystemTime::UNIX_EPOCH)
			.map_err(io::Error::other)?
			.as_nanos();
		let path = parent.join(format!(".hayate-pdf-{}-{id}", std::process::id()));
		fs::create_dir(&path)?;
		Ok(Self(path))
	}

	//------------------------------------------------------------------------------
	/** 印刷・転送に使用するこの処理専用のパスです。 */
	//------------------------------------------------------------------------------
	fn file(&self) -> PathBuf {
		self.0.join("document.pdf")
	}
}
impl Drop for Stage {
	//------------------------------------------------------------------------------
	/** 失敗時にもこの処理のファイルと空の作業場だけを取り除きます。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		let _ = fs::remove_file(self.file());
		let _ = fs::remove_dir(&self.0);
	}
}

//------------------------------------------------------------------------------
/** ドライバーが出力した PDF の先頭と末尾を読み、未完了ならエラーを返します。 */
//------------------------------------------------------------------------------
fn validate(file: &Path) -> io::Result<()> {
	let mut reader = File::open(file)?;
	let mut head = [0; 5];
	reader.read_exact(&mut head)?;
	let length = reader.metadata()?.len();
	reader.seek(SeekFrom::Start(length.saturating_sub(1024)))?;
	let mut tail = Vec::new();
	reader.take(1024).read_to_end(&mut tail)?;
	// 先頭の識別子と終端記号を照合し、印刷途中のデータの公開を防ぐ。
	if head != *b"%PDF-" || !tail.trim_ascii_end().ends_with(b"%%EOF") {
		return Err(io::ErrorKind::InvalidData.into());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 保存先の容量と更新日時を記録します。通常ファイル以外への置換は拒否します。 */
//------------------------------------------------------------------------------
fn stamp(path: &Path) -> io::Result<Option<(u64, SystemTime)>> {
	// リンク先を追わずに対象の種別を調べ、存在しない場合だけ新規保存と判定する。
	match fs::symlink_metadata(path) {
		Ok(m) if m.is_file() => Ok(Some((m.len(), m.modified()?))),
		Ok(_) => Err(io::ErrorKind::InvalidInput.into()),
		Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
		Err(e) => Err(e),
	}
}

//------------------------------------------------------------------------------
/**
 * 作業スレッドで完成した `file` の複製を保存先と同じボリュームで検証し、`target` に移します。
 * 移動前の照合で `before` と宛先の有無、容量、更新日時が異なる場合は置換せず競合を返します。
 * 既存ファイルの照合と置換は別操作であり、照合後の変更は検出できません。
 */
//------------------------------------------------------------------------------
fn publish(file: &Path, target: &Path, before: Option<(u64, SystemTime)>) -> io::Result<()> {
	let stage = Stage::new(target.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
	let copy = stage.file();
	fs::copy(file, &copy)?;
	validate(&copy)?;
	// 印刷開始時と保存先の有無、容量、更新日時が異なる場合は競合を報告する。
	if stamp(target)? != before {
		return Err(io::ErrorKind::AlreadyExists.into());
	}
	// 既存ファイルの更新時だけ置換を伴う名前変更を使う。
	if before.is_some() {
		return fs::rename(copy, target);
	}
	// 新規保存時は最後の確認直後に作られた同名ファイルも置換しない。
	let wide_path = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
	let from = wide_path(&copy);
	let to = wide_path(target);
	// SAFETY: 同期処理中、ファイルシステムと標準ダイアログ由来の終端付きパスを保持する。
	super::check(unsafe {
		windows_sys::Win32::Storage::FileSystem::MoveFileW(from.as_ptr(), to.as_ptr())
	})
}

//------------------------------------------------------------------------------
/** source のスナップショットを points で PDF に変換します。作業スレッドだけで完了を待ち、失敗時は既存 PDF を残します。 */
//------------------------------------------------------------------------------
pub(super) fn save(source: &str, points: u8, target: &Path) -> io::Result<()> {
	let before = stamp(target)?;
	let local = Stage::new(&std::env::temp_dir())?;
	let file = local.file();
	render(source, points, &file)?;
	let start = Instant::now();
	// スプーラーの書き出しを待ち、一時 PDF の検証が通るか待機の上限に達するまで再確認する。
	while let Err(error) = validate(&file) {
		// ドライバーが出力を完了しない場合は直近の検証エラーで待機を打ち切る。
		if start.elapsed() > Duration::from_secs(30) {
			return Err(error);
		}
		std::thread::sleep(Duration::from_millis(100));
	}
	publish(&file, target, before)
}

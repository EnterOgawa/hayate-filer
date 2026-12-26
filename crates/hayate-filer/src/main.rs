//------------------------------------------------------------------------------
/*!
 * - ファイル: main.rs
 * - 概要: HayateFiler の基本画面を起動します
 * - バージョン: 01.21.00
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
 *
 * 備考: Windows 版の基本表示用。
 */
//------------------------------------------------------------------------------

#![windows_subsystem = "windows"]

mod language;
mod layout;
mod listing;
mod search;
mod settings;
mod shortcuts;
mod sort;
// Win32 のハンドルとイベントは Windows 版の内部に限定する
mod favorites;
#[cfg(windows)]
mod win32;
mod worksets;
mod zip_settings;

use std::io;
use std::path::{Path, PathBuf};

const TITLE: &str = concat!("HayateFiler v", env!("CARGO_PKG_VERSION"));

//------------------------------------------------------------------------------
/**
 * 起動スレッドで path の個別画面設定を読みます。未作成なら None で画面固有の初期寸法を使います。
 * 存在確認または読み込みの失敗時はエラーを返し、呼び出し側で保存先を無効にします
 */
//------------------------------------------------------------------------------
fn load_optional_size(path: &Path) -> io::Result<Option<settings::WindowSize>> {
	path.try_exists()?
		.then(|| settings::load_window(path))
		.transpose()
}

//------------------------------------------------------------------------------
/**
 * 最初の引数のフォルダ、または実行ファイルのあるフォルダを開きます
 *
 * # Returns
 *
 * ウィンドウを閉じた場合は成功です
 *
 * # Errors
 *
 * 起動・画面処理・保存・更新引き渡しの失敗を返します。読めない設定は保護し、既定の一面で起動します
 *
 * # Notes
 *
 * 設定を扱う起動スレッドと UI を分け、正常終了後に変更された主画面と編集画面の外寸、最大化状態、配置、
 * 文字サイズ、一覧の表示上限、キー設定、ZIP 設定とロック済みタブを保存します。
 * 作業セットの選択名は配置と別に読み込み、読み込み失敗時は対象ごとに元のファイルを保持します。
 * シェル画像処理用のシステム DLL は存在すればプロセス終了まで保持します
 */
//------------------------------------------------------------------------------
fn main() -> io::Result<()> {
	use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
	// SAFETY: 起動スレッドで一度だけ、固定の終端付き DLL 名を System32 に限定して解決する
	// シェル内部の非同期処理中に最後の COM 参照が消えても実行コードを解放しないよう、
	// 参照はプロセス終了時に OS が回収する。未搭載の環境では標準のアイコン取得を続ける
	unsafe {
		LoadLibraryExW(
			windows_sys::w!("thumbcache.dll"),
			std::ptr::null_mut(),
			LOAD_LIBRARY_SEARCH_SYSTEM32,
		);
	}
	// 明示された開始位置を優先し、作業ディレクトリを変更しない
	let mut args = std::env::args_os().skip(1);
	let first = args.next();
	if first.as_deref() == Some(std::ffi::OsStr::new("--read-onenote")) {
		return win32::one_bridge::serve(args);
	}
	let notes = first.as_deref() == Some(std::ffi::OsStr::new("--notes"));
	if notes && args.next().is_some() {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let path = match first.filter(|_| !notes) {
		Some(arg) if arg == "--import-sites" => {
			let file = args.next().ok_or(io::ErrorKind::InvalidInput)?;
			// 余分な引数を無視して別の対象を開かない
			if args.next().is_some() {
				return Err(io::ErrorKind::InvalidInput.into());
			}
			return win32::ftp::import_sites(&PathBuf::from(file));
		}
		Some(arg) => std::path::absolute(PathBuf::from(arg))?,
		None => {
			let mut path = std::env::current_exe()?;
			path.pop();
			path
		}
	};
	let file = std::env::var_os("LOCALAPPDATA")
		.map(PathBuf::from)
		.filter(|base| base.is_absolute())
		.map(|base| base.join("HayateFiler").join("layout.ini"));
	let saved = file.as_deref().and_then(|file| settings::load(file).ok());
	let initial = saved.unwrap_or_default();
	let tab_file = file.as_ref().map(|p| p.with_file_name("locked-tabs"));
	let previous = tab_file
		.as_deref()
		.and_then(|p| settings::load_tabs(p).ok());
	// 保存済みの状態は終了時に変更の有無を照合するため起動側にも残す
	let tabs = previous.clone();
	// UI は I/O や終了待ちを行わず、設定担当の起動スレッドに最終配置を返す
	let key_file = file.as_ref().map(|p| p.with_file_name("shortcuts.ini"));
	let original = key_file.as_deref().and_then(|p| shortcuts::load(p).ok());
	let theme_file = file.as_ref().map(|p| p.with_file_name("theme.ini"));
	let dark = theme_file
		.as_deref()
		.and_then(|p| settings::load_theme(p).ok());
	let font_file = file.as_ref().map(|p| p.with_file_name("font.ini"));
	let font = font_file
		.as_deref()
		.and_then(|p| settings::load_font(p).ok());
	let window_file = file.as_ref().map(|p| p.with_file_name("window.ini"));
	let size = window_file
		.as_deref()
		.and_then(|p| settings::load_window(p).ok());
	// 未作成なら初回保存を許可し、読めない設定は保存先ごと除外する
	let editor_window = file.as_ref().and_then(|file| {
		let path = file.with_file_name("editor-window.ini");
		let saved = load_optional_size(&path).ok()?;
		Some((path, saved))
	});
	let viewers = win32::viewer_size::Settings::load(file.as_deref());
	let sizes = viewers.initial();
	let editor_size = editor_window.as_ref().and_then(|(_, saved)| *saved);
	let listing_file = file.as_ref().map(|p| p.with_file_name("listing.ini"));
	let limit = listing_file
		.as_deref()
		.and_then(|p| settings::load_listing(p).ok());
	let zip_file = file.as_ref().map(|p| p.with_file_name("zip.ini"));
	let zip = zip_file.as_deref().and_then(|p| zip_settings::load(p).ok());
	let favorites = favorites::Favorites::load().ok();
	let sets = file
		.as_ref()
		.and_then(|p| worksets::open(p.with_file_name("worksets.dat")).ok());
	let (
		(
			layout,
			locked,
			bindings,
			points,
			(final_size, final_editor_size, final_limit, final_zip, final_dark),
			installer,
			restore,
		),
		final_viewers,
	) = std::thread::Builder::new()
		.name("window".into())
		.spawn(move || {
			win32::viewer_size::session(sizes, || {
				win32::run(
					path,
					initial,
					saved.is_some(),
					tabs,
					original,
					font,
					win32::Initial {
						notes,
						dark: dark.unwrap_or(false),
						size: size.unwrap_or(settings::WindowSize::INITIAL),
						editor_size,
						limit,
						favorites,
						sets,
						zip,
					},
				)
			})
		})?
		.join()
		.map_err(|_| io::Error::other("画面スレッドが異常終了しました"))??;
	// 一つの保存に失敗しても他の変更を失わないようにする
	let window_result = match (window_file, size) {
		(Some(path), Some(before)) if before != final_size => {
			settings::save_window(&path, final_size)
		}
		_ => Ok(()),
	};
	// 編集画面を開かなかった場合や寸法が不変の場合は、他プロセスの保存結果を保持する
	let editor_result = match (editor_window, final_editor_size) {
		(Some((path, before)), Some(after)) if before != Some(after) => {
			settings::save_window(&path, after)
		}
		_ => Ok(()),
	};
	let viewer_result = viewers.save(final_viewers);
	let theme_result = match (theme_file, dark) {
		(Some(path), Some(before)) if before != final_dark => {
			settings::save_theme(&path, final_dark)
		}
		_ => Ok(()),
	};
	let font_result = match (font_file, font) {
		(Some(path), Some(before)) if before != points => settings::save_font(&path, points),
		_ => Ok(()),
	};
	let listing_result = match (listing_file, limit) {
		(Some(path), Some(before)) if before != final_limit => {
			settings::save_listing(&path, final_limit)
		}
		_ => Ok(()),
	};
	let zip_result = match (zip_file, zip) {
		(Some(path), Some(before)) if before != final_zip => zip_settings::save(&path, final_zip),
		_ => Ok(()),
	};
	let tabs_result = match (tab_file, previous) {
		(Some(path), Some(before)) if locked != before => settings::save_tabs(&path, &locked),
		_ => Ok(()),
	};
	// 読めない設定や変更のない配置では、他の起動中の画面が保存した状態も保持する
	let layout_result = if let Some(file) = file
		&& saved.is_some()
		&& layout != initial
	{
		settings::save(&file, layout)
	} else {
		Ok(())
	};
	// 読めなかった設定は保持し、利用者が変更した場合だけ書き出す
	if let (Some(path), Some(before)) = (key_file, original)
		&& before != bindings
	{
		shortcuts::save(&path, bindings)?;
	}
	tabs_result
		.and(layout_result)
		.and(theme_result)
		.and(font_result)
		.and(window_result)
		.and(editor_result)
		.and(viewer_result)
		.and(listing_result)
		.and(zip_result)?;
	// 保存が完了した状態を復旧元にし、取り込んだ設定は次回起動時から利用する
	if let Some(restore) = restore {
		restore.apply()?;
	}
	// 保存失敗時には承認済みの更新も起動しない
	if let Some(verified) = installer {
		verified.launch()?;
	}
	Ok(())
}

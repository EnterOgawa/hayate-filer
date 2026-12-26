//------------------------------------------------------------------------------
/*!
 * - ファイル: activate.rs
 * - 概要: ファイルの種類から開く方法を決定します
 * - バージョン: 01.10.00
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
	path::{Path, PathBuf},
};
use windows_sys::Win32::{
	Foundation::POINT,
	UI::{Controls as cc, Shell, WindowsAndMessaging as wm},
};

use super::{
	Screen, archive, archive_dialog, file_job::Jobs, list, markdown, pdf_viewer, rename, status,
	viewer,
};

/// ファイルを表示する担当です
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Handler {
	/// 作業スレッドで判定した編集対象です
	Text,
	/// 内容の閲覧と選択コピーに対応する書庫です
	Archive,
	/// アプリ内で閲覧する画像です
	Image,
	/// Windows 標準のデコーダーで再生する動画と音声です
	Media,
	/// 読み取り専用で整形する Markdown 文書です
	Markdown,
	/// テキスト選択に対応した PDF 文書です
	Pdf,
	/// サイトの入口を専用エディターで開きます
	Html,
	/// Windows の既定アプリへ渡す項目です
	Associated,
}

//------------------------------------------------------------------------------
/** ファイル名と拡張子で処理先を決めます。読込失敗時に別のアプリを重ねて起動しません */
//------------------------------------------------------------------------------
pub(super) fn handler(path: &Path) -> Handler {
	// サイトの入口から編集用のルートを確定する
	if path.file_name().is_some_and(|n| {
		n.eq_ignore_ascii_case("index.html") || n.eq_ignore_ascii_case("index.htm")
	}) {
		Handler::Html
	// 書庫は内容の一覧を優先する
	} else if archive::readable(path) {
		Handler::Archive
	// Markdown は整形表示で開く
	} else if path
		.extension()
		.is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
	{
		Handler::Markdown
	// PDF は内蔵の閲覧画面で開く
	} else if path
		.extension()
		.is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
	{
		Handler::Pdf
	// 再生対象は関連付けより内蔵プレーヤーを優先する
	} else if super::media::supports(path) {
		Handler::Media
	// 画像は一覧の選択に追従できる画面を使う
	} else if viewer::supports(path) {
		Handler::Image
	} else {
		Handler::Associated
	}
}

//------------------------------------------------------------------------------
/** 一覧で内容判定が必要な形式を選びます。TS はソースと動画で拡張子が共通です */
//------------------------------------------------------------------------------
pub(super) fn needs_probe(path: &Path, kind: Handler) -> bool {
	kind == Handler::Associated
		|| (kind == Handler::Media
			&& path
				.extension()
				.is_some_and(|s| s.eq_ignore_ascii_case("ts") || s.eq_ignore_ascii_case("mts")))
}

//------------------------------------------------------------------------------
/** 作業スレッドで先頭の最大 8 KiB を調べます。既知のスクリプトは復号の可否にかかわらず実行しません */
//------------------------------------------------------------------------------
pub(super) fn resolve(path: &Path) -> io::Result<Handler> {
	use std::io::Read;
	let kind = handler(path);
	if !needs_probe(path, kind) {
		return Ok(kind);
	}
	let ext = path
		.extension()
		.unwrap_or_default()
		.to_string_lossy()
		.to_ascii_lowercase();
	if [
		"txt", "log", "csv", "tsv", "glsl", "vert", "frag", "geom", "tesc", "tese", "comp", "hlsl",
		"wgsl", "java", "rs", "c", "cpp", "h", "hpp", "cs", "xml", "json", "ini", "toml", "yaml",
		"yml", "css", "sql", "go", "kt", "sh", "bash", "zsh", "fish", "bat", "cmd", "ps1", "psm1",
		"psd1", "vbs", "vbe", "wsf", "wsh", "hta", "reg", "js", "jse", "mjs", "cjs", "py", "pyw",
		"rb", "pl", "php", "lua", "ahk", "au3",
	]
	.contains(&ext.as_str())
	{
		return Ok(Handler::Text);
	}
	// Windows のバイナリと書式付き文書は先頭に文字列が並ぶ場合もある
	if [
		"exe", "com", "dll", "msi", "lnk", "scr", "sys", "rtf", "doc", "docx", "xls", "xlsx",
		"ppt", "pptx", "odt", "ods", "odp",
	]
	.contains(&ext.as_str())
	{
		return Ok(kind);
	}
	const LIMIT: usize = 8192;
	let mut sample = Vec::with_capacity(LIMIT + 1);
	std::fs::File::open(path)?
		.take((LIMIT + 1) as u64)
		.read_to_end(&mut sample)?;
	let more = sample.len() > LIMIT;
	sample.truncate(LIMIT);
	// 全体を読めた場合は末尾の不正バイトを除外しない。途中なら分断された多バイト文字だけを考慮する
	for trim in 0..=if more { 3 } else { 0 } {
		if super::compare::text::decode(&sample[..sample.len() - trim], 0).is_some() {
			return Ok(Handler::Text);
		}
	}
	Ok(kind)
}

//------------------------------------------------------------------------------
/**
 * 一覧で実際に操作した一件を開きます。空欄、複数選択、キーの自動反復は無視します。
 * 貼り付け中の関連付け起動は opening に渡し、書庫の操作は jobs の完了後に受け付けます。
 * UI スレッドで選択確定後に呼び出し、起動要求に失敗しても一覧を変更しません
 */
//------------------------------------------------------------------------------
pub(super) fn file(
	ui: &mut Screen,
	viewer: &mut Option<viewer::Viewer>,
	jobs: &mut Jobs,
	opening: &mut Jobs,
	msg: &wm::MSG,
) -> io::Result<()> {
	let pane = &ui.panes[ui.active];
	// 空欄からの起動要求を無視する
	let Some((row, index)) = list::selected_entry(pane) else {
		return Ok(());
	};
	let entry = &pane.entries[index];
	// フォルダの二重処理とキー長押しによる連続起動を防ぐ
	if entry.is_dir || (msg.message == wm::WM_KEYDOWN && msg.lParam & (1 << 30) != 0) {
		return Ok(());
	}
	// SAFETY: 現在の UI スレッドが所有する表示中の一覧から選択数を取得する
	if unsafe { wm::SendMessageW(pane.list, cc::LVM_GETSELECTEDCOUNT, 0, 0) } != 1 {
		return Ok(());
	}
	// クリックした位置が選択項目と一致するか調べる
	if msg.message == wm::WM_LBUTTONDBLCLK {
		let mut hit = cc::LVHITTESTINFO {
			pt: POINT {
				x: msg.lParam as i16 as i32,
				y: (msg.lParam >> 16) as i16 as i32,
			},
			..Default::default()
		};
		// SAFETY: 一覧のクライアント座標を指定し、同期呼び出し中だけ出力領域を貸す
		if unsafe { wm::SendMessageW(pane.list, cc::LVM_SUBITEMHITTEST, 0, &raw mut hit as isize) }
			!= row as isize
		{
			return Ok(());
		}
	}
	let labels = ui.layout.language.labels();
	let transferring = jobs.transferring();
	// 転送以外の変更中は対象を開かない
	if (jobs.busy() && !transferring) || rename::busy(ui) {
		return status::notice(ui, labels.context_busy);
	}
	let path = pane.tabs[pane.current].path.join(&entry.name);
	// 編集サイト内の遷移は既存の画面に任せる
	if super::html_editor::route(ui, &path) {
		return Ok(());
	}
	let kind = handler(&path);
	if needs_probe(&path, kind) {
		return (if transferring { opening } else { jobs }).open_document(ui, path);
	}
	match kind {
		Handler::Html => match super::html_editor::open(ui, path) {
			Ok(()) => Ok(()),
			Err(_) => status::notice(ui, labels.html_failed),
		},
		Handler::Archive if transferring => status::notice(ui, labels.context_busy),
		Handler::Archive => archive_dialog::open(ui, &path),
		Handler::Pdf => match pdf_viewer::open(ui, path) {
			Ok(()) => Ok(()),
			Err(_) => status::notice(ui, labels.pdf_failed),
		},
		Handler::Markdown => match markdown::open(ui, path) {
			Ok(()) => Ok(()),
			Err(_) => status::notice(ui, labels.markdown_failed),
		},
		Handler::Media => match super::media::open(ui, &path) {
			Ok(()) => Ok(()),
			Err(_) => status::notice(ui, labels.media_error),
		},
		Handler::Image => match viewer::open(viewer, ui, &path) {
			Ok(()) => Ok(()),
			Err(_) => status::notice(ui, labels.viewer_failed),
		},
		Handler::Text | Handler::Associated => unreachable!(),
	}
}

//------------------------------------------------------------------------------
/**
 * 専用 STA で絶対パス一件を Windows の既定動作に渡します。
 * パスをコマンド文字列に連結せず、関連付けがない場合や起動失敗は呼び出し元へ返します。
 * 外部アプリの終了は待たず、プロセスハンドルも取得しません
 */
//------------------------------------------------------------------------------
pub(super) fn associated(paths: &[PathBuf]) -> io::Result<()> {
	// 関連付けで開く対象を一件に限定する
	let [path] = paths else {
		return Err(io::ErrorKind::InvalidInput.into());
	};
	// ルートを通常のファイルとして起動しない
	if path.file_name().is_none() {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let wide = super::shell_menu::shell_path(path)?;
	let mut info = Shell::SHELLEXECUTEINFOW {
		cbSize: size_of::<Shell::SHELLEXECUTEINFOW>() as u32,
		fMask: Shell::SEE_MASK_NOASYNC | Shell::SEE_MASK_FLAG_NO_UI,
		lpFile: wide.as_ptr(),
		nShow: wm::SW_SHOWNORMAL,
		..Default::default()
	};
	// SAFETY: OLE 初期化済みの STA で、終端付きの絶対パスを同期引き渡しの完了まで保持する
	if unsafe { Shell::ShellExecuteExW(&mut info) } == 0 {
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

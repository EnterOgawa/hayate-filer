//------------------------------------------------------------------------------
/*!
 * - ファイル: status.rs
 * - 概要: 操作中の一覧と選択項目の情報を状態欄に表示します。
 * - バージョン: 01.09.01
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
use std::os::windows::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::mpsc::{self, Receiver, SyncSender};

use windows_sys::Win32::Storage::FileSystem as fs;
use windows_sys::Win32::UI::WindowsAndMessaging::SetWindowTextW;

use super::{Key, Language, Screen, frame::check, list, timestamp, wide};
use crate::language::Labels;
use crate::listing::Entry;

/// ペイン・タブ・一覧世代に、選択項目と表示言語を組み合わせます。
type Selection = (Key, Option<usize>, Language);

/// 一覧を再取得しない行移動にも独立した世代を割り当てます。
type Ticket = (Key, u64);

/// UI の参照やハンドルを含まない、確定済みの照会対象です。
struct Request {
	/// 結果を照合する宛先と世代。
	ticket: Ticket,
	/// 未選択時は表示中のフォルダ、選択時はその項目の絶対パス。
	path: PathBuf,
	/// 一覧で項目が選択されている場合だけ真。
	selected: bool,
	/// 照会開始時の表示言語。
	labels: &'static Labels,
}

/// ウィンドウと独立したワーカーです。通信路の破棄で終了し、UI は終了を待ちません。
struct Worker {
	/// 受信待ちのときだけ要求を渡し、古い要求を蓄積しません。
	requests: SyncSender<Request>,
	/// UI に渡す追加情報を一件まで保持します。
	results: Receiver<(Ticket, String)>,
}

/// UI スレッドが所有する状態欄の更新状態です。
pub(super) struct Info {
	/// 表示中の項目。列挙中と失敗時は未確定です。
	current: Option<Selection>,
	/// 最後に表示対象が切り替わったときの通し番号。
	serial: u64,
	/// 全ワーカーが使用中の場合も、未送信の最新一件だけを残します。
	pending: Option<Request>,
	/// 選択変更または明示解除まで案内を優先する対象。
	notice: Option<Selection>,
	/// 起動時に画面取得キーを一つでも登録できなかった場合は通常の状態表示に案内を添えます。
	capture_unavailable: bool,
	/// 現行世代で取得済みの追加情報。
	extra: String,
	/// 切断された共有への応答待ちが一件あっても次の照会を開始できます。
	workers: Vec<Worker>,
}

impl Default for Info {
	//------------------------------------------------------------------------------
	/** 最大二つの照会先を用意します。起動できなければ一覧の既知の情報だけを使います。 */
	//------------------------------------------------------------------------------
	fn default() -> Self {
		Self {
			current: None,
			serial: 0,
			pending: None,
			notice: None,
			capture_unavailable: false,
			extra: String::new(),
			workers: (0..2).filter_map(|_| worker().ok()).collect(),
		}
	}
}

//------------------------------------------------------------------------------
/** 一件ずつ照会するワーカーを起動します。起動失敗時は作成した通信路を閉じます。 */
//------------------------------------------------------------------------------
fn worker() -> io::Result<Worker> {
	let (requests, incoming) = mpsc::sync_channel::<Request>(0);
	let (completed, results) = mpsc::sync_channel(1);
	std::thread::Builder::new().spawn(move || {
		// ウィンドウが閉じるまでパスを所有し、完了した分だけを UI に送る
		for request in incoming {
			let text = details(&request);
			// UI が終了したら未受領の文字列を解放する
			if completed.send((request.ticket, text)).is_err() {
				break;
			}
		}
	})?;
	Ok(Worker { requests, results })
}

//------------------------------------------------------------------------------
/** UI スレッドで操作中の一覧の選択行から列挙時の位置を取得し、未選択なら位置を省きます。 */
//------------------------------------------------------------------------------
fn selection(ui: &Screen) -> Selection {
	let pane = &ui.panes[ui.active];
	let row = list::selected_entry(pane).map(|(_, index)| index);
	(pane.key, row, ui.layout.language)
}

//------------------------------------------------------------------------------
/** UI の状態欄に text を複製し、表示失敗時も一覧と選択状態は変更しません。 */
//------------------------------------------------------------------------------
fn show(ui: &Screen, text: &str) -> io::Result<()> {
	// SAFETY: 所有スレッド上の有効な子に同期呼び出し中だけ NUL 終端文字列を渡す
	check(unsafe { SetWindowTextW(ui.status, wide(text).as_ptr()) })
}

//------------------------------------------------------------------------------
/**
 * 現在の選択に対する案内 message を優先します。UI の表示失敗時は以前の更新状態を保ちます。
 */
//------------------------------------------------------------------------------
pub(super) fn notice(ui: &mut Screen, message: &str) -> io::Result<()> {
	show(ui, message)?;
	ui.info.notice = Some(selection(ui));
	ui.info.pending = None;
	ui.info.current = None;
	ui.info.extra.clear();
	Ok(())
}

//------------------------------------------------------------------------------
/** 貼り付け先の自動選択にだけ直前の完了案内を引き継ぎます。 */
//------------------------------------------------------------------------------
pub(super) fn retain_notice(ui: &mut Screen) {
	if ui.info.notice.is_some() {
		ui.info.notice = Some(selection(ui));
	}
}

//------------------------------------------------------------------------------
/** UI で案内を取り消し、次の同期で現在の選択に対応する情報へ戻します。 */
//------------------------------------------------------------------------------
pub(super) fn clear_notice(ui: &mut Screen) {
	ui.info.notice = None;
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで画面取得キーの登録失敗を記録し、ui の状態欄に代替操作を併記します。
 * 件数や空き容量の更新は継続し、表示できない場合はエラーを返します。
 */
//------------------------------------------------------------------------------
pub(super) fn capture_unavailable(ui: &mut Screen) -> io::Result<()> {
	ui.info.capture_unavailable = true;
	sync(ui, true)
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで選択変更と非同期の完了を反映します。
 *
 * # Arguments
 *
 * ui は表示先です。force が真のときは一覧の読込状態や設定・画面取得キーの案内も再描画します。
 *
 * # Errors
 *
 * 世代の枯渇や表示失敗は画面へ返します。照会できない項目は省略し、一覧自体は維持します。
 */
//------------------------------------------------------------------------------
pub(super) fn sync(ui: &mut Screen, force: bool) -> io::Result<()> {
	let target @ (key, row, language) = selection(ui);
	// 遅れて届いた結果で入力エラーを消さない
	if ui.info.notice == Some(target) {
		return Ok(());
	}
	clear_notice(ui);
	let pane = &ui.panes[ui.active];
	let ready = !pane.pending && pane.request.is_none() && pane.error.is_none();
	let current = ready.then_some(target);
	let entry = row.map(|i| &pane.entries[i]);
	let info = &mut ui.info;
	let changed = info.current != current;
	// 照会は対象の変更時だけ予約し、タイマーごとのパス複製を避ける
	if changed {
		info.serial = info
			.serial
			.checked_add(1)
			.ok_or_else(|| io::Error::other("世代上限"))?;
		info.current = current;
		info.extra.clear();
		info.pending = current.map(|_| {
			let folder = &pane.tabs[pane.current].path;
			Request {
				ticket: (key, info.serial),
				path: entry.map_or_else(|| folder.clone(), |item| folder.join(&item.name)),
				selected: entry.is_some(),
				labels: language.labels(),
			}
		});
	}
	let arrived = poll(info, key);
	// タイマーだけでは同じ文字列を設定し直さない
	if !changed && !arrived && !force {
		return Ok(());
	}
	let t = language.labels();
	// 読み込み中や失敗時に、前のフォルダの情報を混ぜない
	let mut text = match &pane.error {
		Some(err) => err.raw_os_error().map_or_else(
			|| t.error.to_owned(),
			|code| format!("{} ({code})", t.error),
		),
		None if !ready => t.loading.to_owned(),
		None => summary(entry, pane.order.len(), ui.scanner.limit, t),
	};
	text.push_str(&info.extra);
	// 保護している設定ファイルや未登録の画面取得キーの案内を選択変更後にも残す
	for (available, warning) in [
		(ui.can_save, t.settings_error),
		(ui.can_bind, t.key_error),
		(ui.can_lock, t.lock_error),
		(ui.can_font, t.font_error),
		(ui.can_limit, t.listing_error),
		(ui.can_zip, t.zip_error),
		(ui.sets.available(), t.workset_error),
		(!info.capture_unavailable, t.capture_unavailable),
	] {
		// 利用できない項目だけ復旧方法や代替操作を示す
		if !available {
			text.push_str("    ");
			text.push_str(warning);
		}
	}
	show(ui, &text)
}

//------------------------------------------------------------------------------
/** 宛先 key の現在の選択結果を受領したときだけ真を返し、空きがあれば最新要求を渡します。 */
//------------------------------------------------------------------------------
fn poll(info: &mut Info, key: Key) -> bool {
	let mut arrived = false;
	// ワーカーごとに一件だけ回収し、古い結果は所有権ごと破棄する
	for worker in &info.workers {
		// 同じ一覧で別の行を経由した場合も世代を照合する
		if let Ok((ticket, text)) = worker.results.try_recv()
			&& info.current.is_some()
			&& ticket == (key, info.serial)
		{
			info.extra = text;
			arrived = true;
		}
		// 受け取り手がいないときは次のワーカーまたは次回の同期へ持ち越す
		if let Some(request) = info.pending.take()
			&& let Err(
				mpsc::TrySendError::Full(request) | mpsc::TrySendError::Disconnected(request),
			) = worker.requests.try_send(request)
		{
			info.pending = Some(request);
		}
	}
	arrived
}

//------------------------------------------------------------------------------
/** entry の名前を省き、ファイルのサイズまたはフォルダの種類を示します。未選択時は count と表示上限を示します。 */
//------------------------------------------------------------------------------
fn summary(entry: Option<&Entry>, count: usize, limit: usize, t: &Labels) -> String {
	// 未選択時は実際に表示できている件数を使う
	let Some(item) = entry else {
		let mut text = format!("{count} {}", t.items);
		// 表示上限に達した件数を総数と誤認させない
		if count == limit {
			text.push_str(&format!(" ({})", t.limit));
		}
		return text;
	};
	// フォルダは種類だけを示し、サイズ不明のファイルをゼロバイトと区別する
	match (item.is_dir, item.size) {
		(true, _) => t.folder.to_owned(),
		(false, Some(bytes)) => format!("{} {bytes} B", t.size),
		(false, None) => t.file.to_owned(),
	}
}

//------------------------------------------------------------------------------
/**
 * ワーカーで選択項目の属性または現在のフォルダの空き容量を照会します。
 * request のパスは変更しません。取得できない項目は省略します。
 */
//------------------------------------------------------------------------------
fn details(request: &Request) -> String {
	let t = request.labels;
	// 未選択時には利用者に割り当てられた空き容量を示す
	if !request.selected {
		return free_space(&request.path)
			.map_or_else(String::new, |size| format!("    {} {size}", t.free_space));
	}
	// 列挙後の削除や切断でも、他のパスへ照会を切り替えない
	let Ok(metadata) = std::fs::symlink_metadata(&request.path) else {
		return String::new();
	};
	let mut text = String::new();
	// OS が返した有効な日時だけを、一覧と同じローカル時刻で表示する
	for (label, time) in [
		(t.created, metadata.created()),
		(t.modified, metadata.modified()),
	] {
		let value = timestamp(time.ok());
		// 空欄の項目名を省く
		if !value.is_empty() {
			text.push_str(&format!("    {label} {value}"));
		}
	}
	// 表示のためにリンク先を開いたりクラウド上のデータを取り寄せたりしない
	let skip = fs::FILE_ATTRIBUTE_REPARSE_POINT
		| fs::FILE_ATTRIBUTE_OFFLINE
		| fs::FILE_ATTRIBUTE_RECALL_ON_OPEN
		| fs::FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
	// 版情報を持つ通常ファイルから取得できた項目だけを追加する
	if metadata.is_file()
		&& metadata.file_attributes() & skip == 0
		&& let Some(version) = Version::read(&request.path)
	{
		version.append(&mut text, t);
	}
	text
}

//------------------------------------------------------------------------------
/** ワーカーで path の利用可能な空き容量を表示単位付きで返します。取得失敗時は None です。 */
//------------------------------------------------------------------------------
fn free_space(path: &Path) -> Option<String> {
	// UNC の共有ルートを含めて末尾の区切り文字を保証する
	let mut folder = path.to_path_buf();
	folder.push("");
	let name: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
	let mut bytes = 0;
	// SAFETY: 終端付きのパスと u64 一件の出力先は呼び出し中有効。不要な出力は NULL
	if unsafe { fs::GetDiskFreeSpaceExW(name.as_ptr(), &mut bytes, null_mut(), null_mut()) } == 0 {
		return None;
	}
	let mut value = bytes as f64;
	// 1024 倍ごとに表示単位を上げ、u64 の最大値まで扱う
	for unit in ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"] {
		// 単位を上げた結果は小数第 1 位まで表示する
		if value < 1024.0 {
			return Some(format!("{value:.1} {unit}"));
		}
		value /= 1024.0;
	}
	None
}

//------------------------------------------------------------------------------
/** ワーカーで絶対パス path のファイル版を上位から四つの数値で返します。欠落・読込失敗なら None です。 */
//------------------------------------------------------------------------------
pub(super) fn file_version(path: &Path) -> Option<[u16; 4]> {
	Version::read(path)?.number()
}

/// OS が読み込んだ版情報を DWORD 境界に配置し、各値の参照より長く保持します。
struct Version(Vec<u32>);

impl Version {
	//------------------------------------------------------------------------------
	/** ワーカーで絶対パスの版情報を取得します。未収録・過大・読込失敗なら None です。 */
	//------------------------------------------------------------------------------
	fn read(path: &Path) -> Option<Self> {
		let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
		let mut handle = 0;
		// SAFETY: NUL 終端パスと予約値の書き込み先は照会中有効
		let bytes = unsafe { fs::GetFileVersionInfoSizeW(name.as_ptr(), &mut handle) };
		// 外部のファイルに応じた版情報用の確保をワーカーごとに 1 MiB までに制限する
		if !(1..=1024 * 1024).contains(&bytes) {
			return None;
		}
		let mut block = vec![0u32; bytes.div_ceil(4) as usize];
		// SAFETY: 終端付きの名前と bytes バイト以上の整列済み領域を同期呼び出し中保持する
		let ok =
			unsafe { fs::GetFileVersionInfoW(name.as_ptr(), 0, bytes, block.as_mut_ptr().cast()) };
		(ok != 0).then_some(Self(block))
	}

	//------------------------------------------------------------------------------
	/** 指定された版情報の値を WORD 列で借用します。欠落や範囲外の値は使用しません。 */
	//------------------------------------------------------------------------------
	fn value(&self, key: &str) -> Option<&[u16]> {
		let mut ptr = null_mut();
		let mut size = 0;
		// SAFETY: 正常に読み込んだ版情報を保持し、NUL 終端キーと各一件の出力先を渡す
		let ok = unsafe {
			fs::VerQueryValueW(
				self.0.as_ptr().cast(),
				wide(key).as_ptr(),
				&mut ptr,
				&mut size,
			)
		};
		// 失敗時に出力ポインターを参照しない
		if ok == 0 || ptr.is_null() {
			return None;
		}
		// 文字列だけは戻り値がバイト数ではなく UTF-16 符号単位数
		let bytes = if key.starts_with(r"\StringFileInfo\") {
			size.checked_mul(2)?
		} else {
			size
		} as usize;
		let offset = ptr.addr().checked_sub(self.0.as_ptr().addr())?;
		// 外部の値が示す位置と長さを所有バッファ内の整列した範囲に限定する
		if !offset.is_multiple_of(2)
			|| !bytes.is_multiple_of(2)
			|| offset.checked_add(bytes)? > self.0.len() * 4
		{
			return None;
		}
		// SAFETY: 整列・範囲を検査済みの初期化済み領域を self の借用期間だけ WORD として読む
		Some(unsafe {
			std::slice::from_raw_parts(self.0.as_ptr().cast::<u16>().add(offset / 2), bytes / 2)
		})
	}

	//------------------------------------------------------------------------------
	/** 固定部のファイル版を上位 WORD から順に返します。署名や長さが不正なら None です。 */
	//------------------------------------------------------------------------------
	fn number(&self) -> Option<[u16; 4]> {
		// 署名と構造体版の後の二つの DWORD に格納された四つの WORD を取り出す。
		let [0x04bd, 0xfeef, _, _, minor, major, revision, build, ..] = self.value("\\")? else {
			return None;
		};
		Some([*major, *minor, *build, *revision])
	}

	//------------------------------------------------------------------------------
	/** 取得できた説明・会社名・バージョンを表示言語 t の項目名で text に追記します。 */
	//------------------------------------------------------------------------------
	fn append(&self, text: &mut String, t: &Labels) {
		let languages = self.value(r"\VarFileInfo\Translation").unwrap_or_default();
		// 翻訳表の順で探し、不完全な表なら一般的な英語リソースも確認する
		let translations = languages
			.as_chunks::<2>()
			.0
			.iter()
			.take(16)
			.map(|pair| (pair[0], pair[1]))
			.chain([(0x0409, 1200), (0x0409, 1252)]);
		// 項目ごとに最初の有効な値を採用する
		for (field, label) in [
			("FileDescription", t.description),
			("CompanyName", t.company),
			("FileVersion", t.version),
		] {
			let value = translations.clone().find_map(|(lang, page)| {
				let key = format!(r"\StringFileInfo\{lang:04x}{page:04x}\{field}");
				let words = self.value(&key)?.split(|&word| word == 0).next()?;
				let value = String::from_utf16_lossy(&words[..words.len().min(256)]);
				let value = value.trim().replace(char::is_control, " ");
				(!value.is_empty()).then_some(value)
			});
			// 文字列の版がないファイルでは固定部にある数値を使用する
			if let Some(value) = value {
				text.push_str(&format!("    {label} {value}"));
			// 文字列がなければ数値版からバージョンを組み立てる
			} else if field == "FileVersion"
				&& let Some([major, minor, build, revision]) = self.number()
			{
				text.push_str(&format!("    {label} {major}.{minor}.{build}.{revision}"));
			}
		}
	}
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: sync_set.rs
 * - 概要: 手動の同期セットを管理し、差分の確認後に一方向で反映します
 * - バージョン: 01.13.00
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

pub(super) mod catalog;
mod engine;
mod newer;
mod table;
mod volume;

use super::{
	Screen,
	copy_dialog::amount,
	frame::{self, Frame},
	status,
	view::place,
	wide, workset_dialog,
};
use crate::language::Labels;
use catalog::{Item, Pair};
use engine::{Kind, Phase, Plan, ScanProgress, ScanStatus};
use std::{
	ffi::OsString,
	fmt::Write,
	io,
	os::windows::ffi::OsStringExt,
	path::PathBuf,
	sync::{
		Arc,
		atomic::{AtomicBool, AtomicUsize, Ordering},
	},
	thread::{self, JoinHandle},
	time::{Duration, Instant},
};
use windows_sys::{
	Win32::{
		Foundation::HWND,
		System::{
			Com::CoTaskMemFree,
			SystemServices::{SS_CENTERIMAGE, SS_NOPREFIX, SS_PATHELLIPSIS},
		},
		UI::{Controls as cc, Input::KeyboardAndMouse as kb, Shell, WindowsAndMessaging as wm},
	},
	core::w,
};

const LIST: usize = 2401;
const NAME: usize = 2402;
const SOURCE: usize = 2403;
const TARGET: usize = 2404;
const NEW: usize = 2405;
const SAVE: usize = 2406;
const REMOVE: usize = 2407;
const SCAN: usize = 2408;
const RUN: usize = 2409;
const DIFF: usize = 2410;
const STATUS: usize = 2411;
const STOP: usize = 2412;
const FROM: usize = 2413;
const TO: usize = 2414;
const EDIT_PAIR: usize = 2415;
const SCAN_PATH: usize = 2416;
const SCAN_BAR: usize = 2417;
const MIRROR_BAR: usize = 2418;
const SOURCE_VOLUME: usize = 2424;
const TARGET_VOLUME: usize = 2425;

//------------------------------------------------------------------------------
/** 確定件数 done の総件数 total に対する割合を百分率の小数第 2 位まで切り捨てて返します。総件数が 0 の場合は 0 です */
//------------------------------------------------------------------------------
fn mirror_position(done: usize, total: usize) -> usize {
	(done.min(total) as u128 * 10_000 / total.max(1) as u128) as usize
}

// 大量の小ファイルでも表示更新を毎秒 5 回以内にまとめる
const SCAN_INTERVAL: Duration = Duration::from_millis(200);

/// ツールバーから開始する操作です
#[derive(Clone, Copy)]
pub(super) enum Request {
	/// 新しい登録です
	New,
	/// 選んだ登録の編集です
	Edit,
	/// 選んだ登録の比較です。書き込みには別途確認を必要とします
	Run,
	/// 候補一覧の指定位置の登録を解除します
	Remove(usize),
}

//------------------------------------------------------------------------------
/** 登録ファイルの位置を求めます。環境変数がなければ保存を禁止します */
//------------------------------------------------------------------------------
fn catalog_path() -> io::Result<PathBuf> {
	Ok(std::env::var_os("LOCALAPPDATA")
		.map(PathBuf::from)
		.filter(|p| p.is_absolute())
		.ok_or(io::ErrorKind::InvalidInput)?
		.join("HayateFiler")
		.join("sync-sets.dat"))
}

/// 表示中のコンボボックスと登録情報の対応を保持します
pub(super) struct Startup {
	/// 初回読込の結果を待つワーカーです
	job: Option<JoinHandle<io::Result<Vec<Item>>>>,
	/// ツールバーに表示した順の確定済み一覧です
	items: Vec<Item>,
	/// 読込中に要求された新規登録を保留します
	pending: bool,
}
impl Startup {
	//------------------------------------------------------------------------------
	/** フォルダーにはアクセスせず、登録だけを別スレッドで読みます */
	//------------------------------------------------------------------------------
	pub(super) fn new() -> Self {
		Self {
			job: thread::Builder::new()
				.name("sync-list".into())
				.spawn(|| catalog::load(&catalog_path()?))
				.ok(),
			items: Vec::new(),
			pending: false,
		}
	}
}

//------------------------------------------------------------------------------
/** 確定した登録だけをバーに反映し、表示順と登録の対応を保ちます */
//------------------------------------------------------------------------------
fn publish(ui: &mut Screen, items: Vec<Item>, index: Option<usize>) -> io::Result<()> {
	let names: Vec<_> = items.iter().map(|r| r.name.as_str()).collect();
	super::workset_bar::sync_list(ui, &names, index)?;
	ui.sync_catalog.items = items;
	Ok(())
}

/// 比較時に対象と表示内容を固定します
struct Preview {
	/// ペアごとの見出し行番号です
	offsets: Vec<usize>,
	/// 確認画面の表示言語です
	labels: &'static Labels,
	/// 実行する操作の一覧です
	plans: Vec<Plan>,
	/// 差分確認時の割り当てを実行直前にも照合します
	resolved: Vec<Pair>,
	/// 追加・更新・削除の件数です
	counts: [usize; 3],
	/// 同期先が新しい更新候補を一覧の順に保持します
	newer: Vec<newer::Row>,
}

/// 作業スレッドから UI に返す一回限りの結果です
enum Done {
	/// 名前と識別番号を取得したペアと、続けて一括保存するかどうかです
	Identified(Pair, bool),
	/// 初回読込または保存の成功です
	Catalog(Vec<Item>, Option<usize>),
	/// 全件の差分と表示用の文字列です
	Compared(Box<Preview>, Vec<u16>),
	/// 完了時に報告するスキップ件数です
	Mirrored(usize),
}

/// 読み書きと中止の扱いを区別します
#[derive(Clone, Copy, PartialEq)]
enum Action {
	/// 名前で追跡する媒体の登録情報を取得します
	Identify,
	/// 登録一覧を読み込みます
	Load,
	/// 登録一覧を保存します
	Store,
	/// ファイルを変更せずに差分を調べます
	Compare,
	/// 確認済みの変更だけを反映します
	Mirror,
}

impl Action {
	//------------------------------------------------------------------------------
	/** 表示言語 t から作業開始時の案内を返します。同期の実行は再照合から始まります */
	//------------------------------------------------------------------------------
	fn heading(self, t: &Labels) -> &str {
		match self {
			Self::Load | Self::Identify | Self::Store => t.loading,
			Self::Compare => t.sync_scanning,
			Self::Mirror => t.sync_rechecking,
		}
	}
}

/// UI スレッドが一回の差分確認または再照合の間だけ保持する表示状態です
struct ScanDisplay {
	/// ワーカーと共有する最新の進捗です。終了結果は別途ジョブから受け取ります
	shared: Arc<ScanProgress>,
	/// 今回の作業を開始した時点です
	started: Instant,
	/// 前回の進捗取得時の経過時間です
	sampled: Duration,
	/// 変化した項目だけを再描画するための前回値です
	previous: Option<ScanStatus>,
}

impl ScanDisplay {
	//------------------------------------------------------------------------------
	/** UI タイマーで dialog のパスと経過時間を含む進捗を更新し、取得競合時は前回の表示を保ちます */
	//------------------------------------------------------------------------------
	fn refresh(&mut self, dialog: &Dialog) {
		let elapsed = self.started.elapsed();
		// 初回は直ちに表示し、以後は短時間に変わるパスの通知をまとめる
		if self.previous.is_some() && elapsed.saturating_sub(self.sampled) < SCAN_INTERVAL {
			return;
		}
		// 未開始や更新中は待たず、次のタイマーで取り直す
		let Some(current) = self.shared.snapshot() else {
			return;
		};
		let second_changed = elapsed.as_secs() != self.sampled.as_secs();
		self.sampled = elapsed;
		// 確認中のパスが同じ間は描き直さない
		if self
			.previous
			.as_ref()
			.is_none_or(|p| p.path != current.path)
		{
			dialog.set(SCAN_PATH, &current.path);
		}
		// 件数・段階・確認済みサイズと時刻が変化しないときは状態欄を維持する
		if second_changed || self.previous.as_ref() != Some(&current) {
			dialog.set(
				STATUS,
				scan_summary(dialog.t, dialog.action, &current, elapsed),
			);
		}
		self.previous = Some(current);
	}
}

//------------------------------------------------------------------------------
/**
 * 言語 t と操作 action に合わせ、今回の進捗 current と開始からの経過時間 elapsed を
 * 二行の状態表示にします。件数とサイズは全ペアの両側の確認済み項目の合計です。
 * 組番号は処理位置を表し、未確定の総量から割合を推定しません
 */
//------------------------------------------------------------------------------
fn scan_summary(t: &Labels, action: Action, current: &ScanStatus, elapsed: Duration) -> String {
	// 両側の調査が並行するときは表示中のパスに対応する段階を示す
	let phase = match current.phase {
		Phase::Source => t.sync_scan_source,
		Phase::Target => t.sync_scan_target,
		Phase::Compare => t.sync_compare,
		Phase::Overlap => t.sync_overlap,
	};
	let seconds = elapsed.as_secs();
	format!(
		"{}    {} {} / {}    {phase}    {} {:02}:{:02}:{:02}\r\n{}    {} {}    {} {}    {} {}",
		action.heading(t),
		t.sync_pair,
		current.pair,
		current.total,
		t.sync_elapsed,
		seconds / 3600,
		seconds / 60 % 60,
		seconds % 60,
		t.sync_totals,
		t.search_files,
		current.files,
		t.folders,
		current.folders,
		t.sync_checked_size,
		amount(current.bytes)
	)
}

/// 画面と一つのバックグラウンド作業を UI スレッドが所有します
pub(super) struct Dialog {
	/// 初回読み込み後に行う操作です
	request: Request,
	/// OKまで登録に反映しない作業用のペアです
	pairs: Vec<Pair>,
	/// 編集開始時の行を固定し、追加操作と区別します
	editing_pair: Option<usize>,
	/// バーで選択した登録を読み込み後に照合します
	selected: Option<Item>,
	/// 操作欄と差分一覧を持つウィンドウです
	frame: Frame,
	/// 画面を開いた時点の表示言語です
	t: &'static Labels,
	/// 登録ファイルの絶対パスです
	path: PathBuf,
	/// 読み込み成功後にだけ編集できる登録一覧です
	items: Option<Vec<Item>>,
	/// 編集中の登録位置です。新規は None です
	index: Option<usize>,
	/// 再比較や編集時に破棄する実行候補です
	preview: Option<std::rc::Rc<Preview>>,
	/// 追加の確認一覧を閉じるときに戻す差分欄の幅と高さです
	diff_size: (i32, i32),
	/// 比較結果の説明を表示中の行番号です
	hovered_action: Option<usize>,
	/// 実行を承認した時点の同期先です。終了時の再表示に使います
	mirror_targets: Vec<PathBuf>,
	/// 同時には一つだけ実行するジョブです
	job: Option<JoinHandle<io::Result<Done>>>,
	/// 現在の作業の種類です
	action: Action,
	/// 作業ごとにリセットする中止要求です
	cancel: Arc<AtomicBool>,
	/// 差分確認と実行前の再照合でだけ表示する進捗です
	scanning: Option<ScanDisplay>,
	/// 反映済みの件数です
	progress: Arc<AtomicUsize>,
	/// 実行時に固定した総件数です
	total: usize,
	/// 最後に表示した件数です
	last: usize,
}

//------------------------------------------------------------------------------
/** 現在のタブのフォルダーを返します */
//------------------------------------------------------------------------------
fn current(ui: &Screen) -> PathBuf {
	let pane = &ui.panes[ui.active];
	pane.tabs[pane.current].path.clone()
}

//------------------------------------------------------------------------------
/** ワーカーで pairs の指定媒体を検索します。中止、未接続、重複、別媒体の場合は登録済み文字へ戻さず失敗します */
//------------------------------------------------------------------------------
fn resolve_pairs(pairs: &mut [Pair], t: &Labels, cancel: &AtomicBool) -> io::Result<()> {
	// 呼び出し側が所有する作業用の複製だけを更新する
	for pair in pairs {
		// 元と先で独立した登録を尊重し、通常の文字指定や UNC はそのまま使う
		for (path, binding) in [
			(&mut pair.source, &pair.source_volume),
			(&mut pair.target, &pair.target_volume),
		] {
			// 媒体検索の合間に停止を受け付ける
			if cancel.load(Ordering::Relaxed) {
				return Err(io::ErrorKind::Interrupted.into());
			}
			// 登録名と識別番号が一致する場合だけ現在の絶対パスに差し替える
			if let Some((label, serial)) = binding {
				*path = volume::resolve(label, *serial, path).map_err(|_| {
					io::Error::other(format!(
						"{}  [{}]  {}",
						t.sync_volume_missing,
						label,
						path.display()
					))
				})?;
			}
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 登録一覧では path の古いドライブ文字を名前に置き換え、preview では実際に使う文字も表示します */
//------------------------------------------------------------------------------
fn display_path(path: &std::path::Path, binding: &Option<(String, u32)>, preview: bool) -> String {
	let text = path.to_string_lossy();
	match binding {
		Some((label, _)) if preview => format!("[{label}]  {text}"),
		Some((label, _)) => format!("[{label}]{}", text.get(2..).unwrap_or(&text)),
		None => text.into_owned(),
	}
}

//------------------------------------------------------------------------------
/**
 * ワーカーで登録 item の調査状況を progress に通知し、言語 t で全件の相対パスと件数を返します。
 * cancel による中止や調査失敗では、ファイルを変更せず途中の実行候補を破棄します
 */
//------------------------------------------------------------------------------
fn compare(
	mut item: Item,
	t: &'static Labels,
	cancel: &AtomicBool,
	progress: &ScanProgress,
) -> io::Result<Done> {
	resolve_pairs(&mut item.pairs, t, cancel)?;
	let plans = engine::scan_with_progress(&item.pairs, cancel, progress)?;
	let labels = [t.workset_add, t.workset_update, t.favorite_delete];
	let mut counts = [0usize; 3];
	let mut newer = Vec::new();
	let mut lines = String::new();
	let mut offsets = Vec::with_capacity(plans.len());
	// 登録された順に全ペアの差分を並べ、同名の相対パスでも同期先を区別できるようにする
	for (pi, (pair, plan)) in item.pairs.iter().zip(&plans).enumerate() {
		offsets.push(pi + counts.iter().sum::<usize>());
		let _ = write!(
			lines,
			"{}  {}\r\n{}  {}\r\n\r\n",
			t.sync_source,
			display_path(&pair.source, &pair.source_volume, true),
			t.sync_target,
			display_path(&pair.target, &pair.target_volume, true)
		);
		// このペアの変更を一件ずつ一覧に加え、操作別の総数にも含める
		for (ei, e) in plan.entries.iter().enumerate() {
			// 中止された比較では途中までの一覧を承認候補として返さない
			if cancel.load(Ordering::Relaxed) {
				return Err(io::ErrorKind::Interrupted.into());
			}
			let i = match e.kind {
				Kind::Add => 0,
				Kind::Update => 1,
				Kind::Delete => 2,
			};
			counts[i] += 1;
			let path = e.path.to_str().ok_or(io::ErrorKind::InvalidData)?;
			// 制御文字で項目が複数行や別の列に見えるパスを拒否する
			if path.chars().any(char::is_control) {
				return Err(io::ErrorKind::InvalidData.into());
			}
			// 比較時の属性を使い、一覧表示のための再アクセスを避ける
			if let Some(times) = plan.newer_times(ei) {
				newer.push(newer::Row::new(
					(pi, ei),
					times,
					&pair.target.join(&e.path),
					t,
				));
			}
			let _ = write!(
				lines,
				"[{}]\t{}{}\r\n",
				labels[i],
				path,
				if e.is_dir { "\\" } else { "" }
			);
		}
		lines.push_str("\r\n");
	}
	Ok(Done::Compared(
		Box::new(Preview {
			offsets,
			labels: t,
			plans,
			counts,
			newer,
			resolved: item.pairs,
		}),
		wide(&lines),
	))
}

//------------------------------------------------------------------------------
/** フォルダー選択を開き、キャンセル時は元の入力を変更しません */
//------------------------------------------------------------------------------
pub(super) fn browse(owner: HWND, caption: &str) -> Option<OsString> {
	let title = wide(caption);
	let mut display = [0u16; 260];
	let info = Shell::BROWSEINFOW {
		hwndOwner: owner,
		pszDisplayName: display.as_mut_ptr(),
		lpszTitle: title.as_ptr(),
		ulFlags: Shell::BIF_RETURNONLYFSDIRS | Shell::BIF_NEWDIALOGSTYLE | Shell::BIF_EDITBOX,
		..Default::default()
	};
	let mut buffer = vec![0u16; 32768];
	// SAFETY: 画面の STA で同期呼び出し中のバッファを保持し、返却された PIDL を一回だけ解放します
	unsafe {
		let pidl = Shell::SHBrowseForFolderW(&info);
		// 選択の取消ではフォルダの入力欄を維持する
		if pidl.is_null() {
			return None;
		}
		let ok = Shell::SHGetPathFromIDListEx(
			pidl,
			buffer.as_mut_ptr(),
			buffer.len() as u32,
			Shell::GPFIDL_DEFAULT,
		);
		CoTaskMemFree(pidl.cast());
		// ファイルシステムのパスを取得できなければ選択を反映しない
		if ok == 0 {
			return None;
		}
	}
	Some(OsString::from_wide(
		&buffer[..buffer.iter().position(|c| *c == 0)?],
	))
}

impl Dialog {
	//------------------------------------------------------------------------------
	/** 親 ui のスレッドで request と selected を固定し、登録の読込を開始します。作成失敗時は画面を破棄します */
	//------------------------------------------------------------------------------
	fn new(ui: &Screen, request: Request, selected: Option<Item>) -> io::Result<Self> {
		let t = ui.layout.language.labels();
		let path = catalog_path()?;
		let u = ui.frame.px.max(12);
		let run = matches!(request, Request::Run);
		// SAFETY: 主画面の表示領域に収まるように画面寸法を値で参照します
		let (width, height) = unsafe {
			(
				// 実行時は差分の相対パスを確認できるよう登録画面より広く取る
				((if run { 104 } else { 63 }) * u)
					.min((wm::GetSystemMetrics(wm::SM_CXSCREEN) - 48).max(560)),
				// 差分一覧に行数を確保しつつ、下部の操作欄も画面内に収める
				((if run { 53 } else { 30 }) * u)
					.min((wm::GetSystemMetrics(wm::SM_CYSCREEN) - 100).max(360)),
			)
		};
		let frame = frame::popup(
			&ui.frame,
			"HayateFiler.SyncSet",
			&format!(
				"{} — {} — {}",
				t.sync_title,
				match request {
					Request::New => t.workset_add,
					Request::Edit => t.workset_update,
					_ => selected
						.as_ref()
						.map_or(t.sync_execute, |r| r.name.as_str()),
				},
				crate::TITLE
			),
			width,
			height,
		)?;
		let h = 2 * u;
		let bottom = height - 3 * u;
		let right = width - u;
		let w = width - 2 * u;
		let button = |id, label, x, y, len| {
			place(
				frame::child(&frame, w!("BUTTON"), label, wm::WS_TABSTOP, id)?,
				x,
				y,
				len,
				h,
			)
		};
		let label = |id, text, x, y, len| {
			place(
				frame::child(&frame, w!("STATIC"), text, 0, id)?,
				x,
				y,
				len,
				h,
			)
		};
		// 実行画面では同期先の変更に関する警告と確認用の一覧を先に示す
		if matches!(request, Request::Run) {
			label(2426, t.sync_warning, u, u, w - 13 * u)?;
			button(table::TOGGLE, t.compare_text, right - 12 * u, u / 2, 12 * u)?;
			table::create(&frame, t, w, u)?;
			let output = frame::child(
				&frame,
				w!("EDIT"),
				"",
				wm::WS_TABSTOP
					| wm::WS_BORDER
					| wm::WS_HSCROLL
					| wm::WS_VSCROLL
					| (wm::ES_MULTILINE | wm::ES_READONLY | wm::ES_AUTOHSCROLL) as u32,
				DIFF,
			)?;
			// 一覧の上に動作中のバーを置き、総量の事前走査を省く
			let bar = frame::child(&frame, cc::PROGRESS_CLASSW, "", cc::PBS_MARQUEE, SCAN_BAR)?;
			place(bar, u, 3 * u, w, u)?;
			// 同じ場所に件数用の標準バーを用意し、調査と同期で片方だけを表示する
			let mirror = frame::child(&frame, cc::PROGRESS_CLASSW, "", 0, MIRROR_BAR)?;
			place(mirror, u, 3 * u, w, u)?;
			// SAFETY: 親の表示前に所有する標準バーの範囲と初期表示を設定する
			unsafe {
				wm::ShowWindow(bar, wm::SW_HIDE);
				wm::ShowWindow(mirror, wm::SW_HIDE);
				wm::SendMessageW(mirror, cc::PBM_SETRANGE32, 0, 10_000);
			}
			place(output, u, 4 * u + u / 2, w, bottom - 9 * u - u / 2)?;
			newer::create(&frame, t, w, bottom, u)?;
			// 長いパスは途中を省略し、名前に含む & をアクセスキーにしない
			place(
				frame::child(
					&frame,
					w!("STATIC"),
					"",
					SS_CENTERIMAGE | SS_NOPREFIX | SS_PATHELLIPSIS,
					SCAN_PATH,
				)?,
				u,
				bottom - 5 * u,
				w,
				h,
			)?;
			place(
				frame::child(&frame, w!("STATIC"), t.loading, SS_NOPREFIX, STATUS)?,
				u,
				bottom - 3 * u,
				w,
				3 * u,
			)?;
			// 比較から終了までの四操作を下端に等間隔で並べる
			for (i, (id, text)) in [
				(SCAN, t.sync_scan),
				(RUN, t.sync_run),
				(STOP, t.ed_cancel),
				(2, t.search_close),
			]
			.into_iter()
			.enumerate()
			{
				button(id, text, u + i as i32 * w / 4, bottom, w / 4 - 4)?;
			}
			// SAFETY: 画面が所有する差分欄の表示可能な文字数を広げます
			unsafe {
				wm::SendMessageW(output, cc::EM_SETLIMITTEXT, 0, 0);
			}
		} else {
			// 名前と二つのパス入力欄を上から一行ずつ同じ基準で配置する
			for (i, (id, caption, btn)) in [
				(NAME, t.name, None),
				(SOURCE, t.sync_source, Some(FROM)),
				(TARGET, t.sync_target, Some(TO)),
			]
			.into_iter()
			.enumerate()
			{
				let top = (1 + 3 * i as i32) * u;
				place(
					frame::child(&frame, w!("STATIC"), caption, SS_CENTERIMAGE, 2421 + i)?,
					u,
					top,
					8 * u,
					h,
				)?;
				let edit_height = (frame.px + 5).min(h);
				let edit = frame::child(
					&frame,
					w!("EDIT"),
					"",
					wm::WS_TABSTOP | wm::WS_BORDER | wm::ES_AUTOHSCROLL as u32,
					id,
				)?;
				place(
					edit,
					9 * u,
					top + (h - edit_height) / 2,
					// フォルダ欄では参照ボタンとドライブ名指定欄を確保する
					right - 9 * u - if btn.is_some() { 19 * u } else { 0 },
					edit_height,
				)?;
				// フォルダを指定する欄だけに参照操作を設ける
				if let Some(btn) = btn {
					button(btn, t.ftp_browse, right - 18 * u, top, 7 * u)?;
					let option = if id == SOURCE {
						SOURCE_VOLUME
					} else {
						TARGET_VOLUME
					};
					place(
						frame::child(
							&frame,
							w!("BUTTON"),
							t.sync_volume,
							wm::WS_TABSTOP | wm::BS_AUTOCHECKBOX as u32,
							option,
						)?,
						right - 10 * u,
						top,
						10 * u,
						h,
					)?;
				}
			}
			label(2420, t.sync_hint, u, 10 * u + u / 3, w - 36 * u)?;
			button(NEW, t.sync_new, right - 35 * u, 10 * u, 11 * u)?;
			button(EDIT_PAIR, t.sync_edit, right - 23 * u, 10 * u, 11 * u)?;
			button(REMOVE, t.sync_remove, right - 11 * u, 10 * u, 11 * u)?;
			place(
				frame::child(
					&frame,
					w!("LISTBOX"),
					"",
					wm::WS_TABSTOP
						| wm::WS_BORDER
						| wm::WS_VSCROLL
						| wm::WS_HSCROLL
						| (wm::LBS_NOTIFY | wm::LBS_NOINTEGRALHEIGHT) as u32,
					LIST,
				)?,
				u,
				13 * u,
				w,
				bottom - 14 * u,
			)?;
			// SAFETY: 作成済みの固定行高リストに、文字と上下の余白を収める高さを指定します
			unsafe {
				wm::SendMessageW(
					wm::GetDlgItem(frame.handle, LIST as i32),
					wm::LB_SETITEMHEIGHT,
					0,
					(frame.px + 6).max(18) as isize,
				);
			}
			label(STATUS, t.loading, u, bottom, w - 19 * u)?;
			button(SAVE, t.key_ok, right - 18 * u, bottom, 8 * u)?;
			button(2, t.key_cancel, right - 9 * u, bottom, 9 * u)?;
		}
		let mut d = Self {
			pairs: Vec::new(),
			editing_pair: None,
			request,
			selected,
			frame,
			t,
			path: path.clone(),
			items: None,
			index: None,
			preview: None,
			hovered_action: None,
			diff_size: (w, bottom - 9 * u - u / 2),
			mirror_targets: Vec::new(),
			job: None,
			action: Action::Load,
			cancel: Arc::default(),
			scanning: None,
			progress: Arc::default(),
			total: 0,
			last: 0,
		};
		d.start(Action::Load, move |_, _, _| {
			Ok(Done::Catalog(catalog::load(&path)?, None))
		})?;
		Ok(d)
	}

	//------------------------------------------------------------------------------
	/** この画面の子を取得します */
	//------------------------------------------------------------------------------
	fn child(&self, id: usize) -> HWND {
		// SAFETY: 作成済みの子を親の存続中だけ参照します
		unsafe { wm::GetDlgItem(self.frame.handle, id as i32) }
	}

	//------------------------------------------------------------------------------
	/** 入力値を終端なしの Windows 文字列として複製します */
	//------------------------------------------------------------------------------
	fn read(&self, id: usize) -> OsString {
		let h = self.child(id);
		// SAFETY: UI スレッド上で終端を含むバッファを確保し、取得した長さだけ使います
		unsafe {
			let mut buf = vec![0; wm::GetWindowTextLengthW(h) as usize + 1];
			let n = wm::GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32);
			OsString::from_wide(&buf[..n as usize])
		}
	}

	//------------------------------------------------------------------------------
	/** パスの UTF-16 を変換せずに表示します */
	//------------------------------------------------------------------------------
	fn set(&self, id: usize, value: impl AsRef<std::ffi::OsStr>) {
		use std::os::windows::ffi::OsStrExt;
		let data: Vec<_> = value.as_ref().encode_wide().chain([0]).collect();
		// SAFETY: 同期呼び出しが完了するまで文字列を保持します
		unsafe {
			wm::SetWindowTextW(self.child(id), data.as_ptr());
		}
	}
	//------------------------------------------------------------------------------
	/** UI から action の worker に今回の進捗と中止要求を貸します。起動失敗時はジョブも表示も残しません */
	//------------------------------------------------------------------------------
	fn start(
		&mut self,
		action: Action,
		worker: impl FnOnce(&AtomicBool, &AtomicUsize, &ScanProgress) -> io::Result<Done>
		+ Send
		+ 'static,
	) -> io::Result<()> {
		self.action = action;
		self.cancel.store(false, Ordering::Relaxed);
		self.progress.store(0, Ordering::Relaxed);
		self.last = usize::MAX;
		let cancel = self.cancel.clone();
		let progress = self.progress.clone();
		let shared = Arc::<ScanProgress>::default();
		let scanning = matches!(action, Action::Compare | Action::Mirror).then(|| ScanDisplay {
			shared: shared.clone(),
			started: Instant::now(),
			sampled: Duration::ZERO,
			previous: None,
		});
		self.job = Some(
			thread::Builder::new()
				.name("sync-set".into())
				.spawn(move || worker(&cancel, &progress, &shared))?,
		);
		self.scanning = scanning;
		// 調査ワーカーの起動に成功した場合だけアニメーションを開始する
		if self.scanning.is_some() {
			self.scan_bar(true);
		}
		self.set(STATUS, action.heading(self.t));
		self.enable();
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで実行画面のバーを active の間だけ動かします。描画は標準部品に任せます */
	//------------------------------------------------------------------------------
	fn scan_bar(&self, active: bool) {
		let bar = self.child(SCAN_BAR);
		// SAFETY: 所有するバーのタイマーと表示だけを切り替え、フォーカスを変更しない
		unsafe {
			wm::SendMessageW(bar, cc::PBM_SETMARQUEE, usize::from(active), 50);
			// 完了時には確認中と誤解しないようにバーを消す
			wm::ShowWindow(bar, if active { wm::SW_SHOWNA } else { wm::SW_HIDE });
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで調査・同期のバーを隠し、調査中のパスと前回値を破棄します。登録画面では何もしません */
	//------------------------------------------------------------------------------
	fn clear_progress(&mut self) {
		// 中止と正常終了、失敗のどの場合も古い進捗を次回に残さない
		if self.action == Action::Mirror {
			let bar = self.child(MIRROR_BAR);
			// SAFETY: 実行画面の所有する子を非表示にしてから位置を初期化する
			unsafe {
				wm::ShowWindow(bar, wm::SW_HIDE);
				wm::SendMessageW(bar, cc::PBM_SETPOS, 0, 0);
			}
		}
		// 登録画面や転送中はパス欄を更新しない
		if self.scanning.take().is_some() {
			self.scan_bar(false);
			self.set(SCAN_PATH, "");
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで中止を要求し、再照合中も終了結果の回収までは次の操作を禁止します */
	//------------------------------------------------------------------------------
	fn stop(&mut self) {
		// 独立した中止要求だけを伝え、処理結果はジョブから受け取る
		self.cancel.store(true, Ordering::Relaxed);
		// 同期の中止後は更新の止まったパスや件数を残さない
		if matches!(self.request, Request::Run) {
			self.clear_progress();
			self.set(STATUS, self.t.sync_stopping);
			self.enable();
		}
	}

	//------------------------------------------------------------------------------
	/** UI タイマーで調査状況を表示し、再照合後は確定した件数とその割合を同期バーと状態欄に表示します */
	//------------------------------------------------------------------------------
	fn refresh_progress(&mut self) {
		// 中止要求後はワーカーから遅れて届いた途中経過を表示しない
		if self.cancel.load(Ordering::Relaxed) {
			return;
		}
		// 進捗の一時的な取得失敗と転送への切り替わりを区別する
		if self
			.scanning
			.as_ref()
			.is_some_and(|scan| scan.shared.finished())
		{
			self.clear_progress();
		// 調査中だけ表示状態を借り直し、反映件数に切り替えずに戻る
		} else if let Some(mut scan) = self.scanning.take() {
			scan.refresh(self);
			self.scanning = Some(scan);
			return;
		}
		// 再照合を通過してからは実際に反映した件数だけを示す
		if self.action == Action::Mirror {
			let n = self.progress.load(Ordering::Relaxed);
			// 件数が変わらない間は再描画を避ける
			if n != self.last {
				let position = mirror_position(n, self.total);
				let bar = self.child(MIRROR_BAR);
				// SAFETY: 自画面の標準バーに対して同期的に数値だけを渡す
				unsafe {
					wm::SendMessageW(bar, cc::PBM_SETPOS, position, 0);
					// 再照合直後の最初の更新でだけ、フォーカスを移さずに表示する
					if self.last == usize::MAX {
						wm::ShowWindow(bar, wm::SW_SHOWNA);
					}
				}
				self.last = n;
				self.set(
					STATUS,
					format!(
						"{}  {} / {}  ({}%)",
						self.t.sync_working,
						n,
						self.total,
						position / 100
					),
				);
			}
		}
	}
	//------------------------------------------------------------------------------
	/** 選択中の行が有効なときだけ編集用ベクターの位置を返します */
	//------------------------------------------------------------------------------
	fn row(&self) -> Option<usize> {
		// SAFETY: 同じ UI スレッドが所有する一覧から選択位置を照会します
		let i = unsafe { wm::SendMessageW(self.child(LIST), wm::LB_GETCURSEL, 0, 0) } as usize;
		(i < self.pairs.len()).then_some(i)
	}

	//------------------------------------------------------------------------------
	/** 未確定の全ペアを一覧に表示します。表示できない場合は登録を禁止します */
	//------------------------------------------------------------------------------
	fn show_pairs(&mut self, selected: Option<usize>) -> io::Result<()> {
		let list = self.child(LIST);
		let mut extent = 0;
		// SAFETY: LISTBOX は同期呼び出し中に文字列を複製します。選択位置は現在の一覧内に限定します
		unsafe {
			wm::SendMessageW(list, wm::LB_RESETCONTENT, 0, 0);
			// 編集途中の全ペアを登録順に表示し、最長行から横スクロールの幅を求める
			for (i, pair) in self.pairs.iter().enumerate() {
				let row = wide(&format!(
					"  {}   →   {}",
					display_path(&pair.source, &pair.source_volume, false),
					display_path(&pair.target, &pair.target_volume, false)
				));
				extent = extent.max(row.len() * self.frame.px as usize);
				// 実際の表示位置が編集用の番号とずれた場合は誤ったペアの保存を防ぐ
				if wm::SendMessageW(list, wm::LB_ADDSTRING, 0, row.as_ptr() as isize) != i as isize
				{
					self.items = None;
					return Err(io::ErrorKind::OutOfMemory.into());
				}
			}
			wm::SendMessageW(list, wm::LB_SETHORIZONTALEXTENT, extent, 0);
			// 削除や再表示の後も存在する行だけ選択を戻す
			if let Some(i) = selected.filter(|i| *i < self.pairs.len()) {
				wm::SendMessageW(list, wm::LB_SETCURSEL, i, 0);
			}
		}
		self.set(STATUS, "");
		self.enable();
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 動作中は登録と比較対象を固定し、比較結果が空のときは同期を禁止します */
	//------------------------------------------------------------------------------
	fn enable(&self) {
		let ready = self.job.is_none() && self.items.is_some();
		// SAFETY: この画面で作成した子だけを UI スレッドから更新します
		unsafe {
			// 実行画面では比較結果が確定するまで適用を許可しない
			if matches!(self.request, Request::Run) {
				kb::EnableWindow(self.child(SCAN), (ready && self.index.is_some()).into());
				kb::EnableWindow(
					self.child(table::TOGGLE),
					(ready && self.preview.is_some()).into(),
				);
				kb::EnableWindow(self.child(RUN), (ready && self.preview.is_some()).into());
				kb::EnableWindow(
					self.child(STOP),
					(self.job.is_some() && !self.cancel.load(Ordering::Relaxed)).into(),
				);
			} else {
				// 読み込みや保存中はすべての編集欄と登録操作をまとめて無効にする
				for id in [
					NAME,
					SOURCE,
					TARGET,
					NEW,
					SAVE,
					FROM,
					TO,
					SOURCE_VOLUME,
					TARGET_VOLUME,
				] {
					kb::EnableWindow(self.child(id), ready.into());
				}
				let editing = self.editing_pair.is_some();
				kb::EnableWindow(self.child(LIST), (ready && !editing).into());
				kb::EnableWindow(
					self.child(EDIT_PAIR),
					(ready && (editing || self.row().is_some())).into(),
				);
				kb::EnableWindow(
					self.child(REMOVE),
					(ready && !editing && self.row().is_some()).into(),
				);
			}
		}
	}

	//------------------------------------------------------------------------------
	/** ペアを編集欄に展開します。解除時には仮一覧の内容を変えず、入力をクリアします */
	//------------------------------------------------------------------------------
	fn edit_pair(&mut self, index: Option<usize>) {
		self.editing_pair = index;
		let previous = index.and_then(|i| self.pairs.get(i));
		// SAFETY: 所有するチェック欄の状態を元の行に合わせ、新しい行では両方を解除する
		unsafe {
			wm::SendMessageW(
				self.child(SOURCE_VOLUME),
				wm::BM_SETCHECK,
				usize::from(previous.is_some_and(|p| p.source_volume.is_some())),
				0,
			);
			wm::SendMessageW(
				self.child(TARGET_VOLUME),
				wm::BM_SETCHECK,
				usize::from(previous.is_some_and(|p| p.target_volume.is_some())),
				0,
			);
		}
		// 編集する行が有効な場合だけ元のペアを入力欄に展開する
		if let Some(pair) = previous {
			self.set(SOURCE, &pair.source);
			self.set(TARGET, &pair.target);
			self.set(NEW, self.t.favorite_apply);
			self.set(EDIT_PAIR, self.t.key_cancel);
		} else {
			self.set(SOURCE, "");
			self.set(TARGET, "");
			self.set(NEW, self.t.sync_new);
			self.set(EDIT_PAIR, self.t.sync_edit);
		}
		self.set(STATUS, "");
		self.enable();
	}

	//------------------------------------------------------------------------------
	/** 入力した組を仮一覧へ反映します。媒体照会中と入力不備では false を返し、save が真なら照会後に保存を再開します */
	//------------------------------------------------------------------------------
	fn add_pair(&mut self, save: bool) -> io::Result<bool> {
		let mut pair = Pair {
			source_volume: None,
			target_volume: None,
			source: self.read(SOURCE).into(),
			target: self.read(TARGET).into(),
		};
		// 基準の定まらないパスは登録前に除外する
		if [&pair.source, &pair.target].iter().any(|p| {
			!p.is_absolute() || p.components().any(|c| c == std::path::Component::ParentDir)
		}) {
			self.set(STATUS, self.t.sync_invalid);
			return Ok(false);
		}
		// SAFETY: UI スレッドが所有するチェック欄から値だけを読み取る
		let checked = |id| unsafe {
			wm::SendMessageW(self.child(id), wm::BM_GETCHECK, 0, 0) == cc::BST_CHECKED as isize
		};
		let source = checked(SOURCE_VOLUME);
		let target = checked(TARGET_VOLUME);
		// 名前を指定した場合は確認中の入力を固定し、媒体へのアクセスはワーカーに任せる
		if source || target {
			let previous = self.editing_pair.and_then(|i| self.pairs.get(i)).cloned();
			self.start(Action::Identify, move |cancel, _, _| {
				// 元と先は別々のドライブを指定できる。未変更の登録を古い文字の別媒体へ結び直さない
				for (enabled, path, binding, old) in [
					(
						source,
						&pair.source,
						&mut pair.source_volume,
						previous.as_ref().map(|p| (&p.source, &p.source_volume)),
					),
					(
						target,
						&pair.target,
						&mut pair.target_volume,
						previous.as_ref().map(|p| (&p.target, &p.target_volume)),
					),
				] {
					// 文字での指定は接続を要求しない
					if !enabled {
						continue;
					}
					// 閉じる操作を受け付けたら次の照会へ進まない
					if cancel.load(Ordering::Relaxed) {
						return Err(io::ErrorKind::Interrupted.into());
					}
					// 編集でフォルダだけを変えたときは登録済みのドライブ名を維持する
					if let Some((old_path, Some((label, serial)))) = old
						&& old_path.components().next() == path.components().next()
					{
						// 変更したフォルダが現在の同じ媒体に存在するかも照合する
						if old_path != path {
							volume::resolve(label, *serial, path)?;
						}
						*binding = Some((label.clone(), *serial));
					} else {
						*binding = Some(volume::identify(path)?);
					}
				}
				Ok(Done::Identified(pair, save))
			})?;
			return Ok(false);
		}
		self.apply_pair(pair)
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで確認済みの pair を仮一覧に反映します。重複時は入力を保ち false を返します */
	//------------------------------------------------------------------------------
	fn apply_pair(&mut self, pair: Pair) -> io::Result<bool> {
		// 同じ同期元と同期先、重複する組は再編集を求める
		if pair.source == pair.target
			|| self
				.pairs
				.iter()
				.enumerate()
				.any(|(i, p)| Some(i) != self.editing_pair && p == &pair)
		{
			self.set(STATUS, self.t.sync_invalid);
			return Ok(false);
		}
		let i = self.editing_pair.unwrap_or(self.pairs.len());
		// 追加は末尾へ、編集は操作開始時に固定した位置へ反映する
		if i == self.pairs.len() {
			self.pairs.push(pair);
		} else {
			self.pairs[i] = pair;
		}
		self.edit_pair(None);
		self.show_pairs(Some(i))?;
		Ok(true)
	}

	//------------------------------------------------------------------------------
	/** OK で全ペアを一括保存します。失敗時は編集内容と元の登録を保持します */
	//------------------------------------------------------------------------------
	fn store(&mut self) -> io::Result<()> {
		// 編集前の登録を取得できなければ保存による置換を行わない
		let Some(before) = self.items.clone() else {
			return Ok(());
		};
		let name = self.read(NAME).to_string_lossy().trim().to_owned();
		let i = self.index.unwrap_or(before.len());
		// 制御文字を含む名前や他の登録と区別できない名前では保存しない
		if name.is_empty()
			|| name.chars().any(char::is_control)
			|| before
				.iter()
				.enumerate()
				.any(|(j, r)| j != i && r.name.to_lowercase() == name.to_lowercase())
		{
			self.set(STATUS, self.t.sync_invalid);
			return Ok(());
		}
		// 入力中のペアも OK で反映し、不完全なまま他のペアだけ保存しない
		if (self.editing_pair.is_some()
			|| !self.read(SOURCE).is_empty()
			|| !self.read(TARGET).is_empty())
			&& !self.add_pair(true)?
		{
			return Ok(());
		}
		// 同期対象が一組もないセットは登録しない
		if self.pairs.is_empty() {
			self.set(STATUS, self.t.sync_invalid);
			return Ok(());
		}
		let item = Item {
			name,
			pairs: self.pairs.clone(),
		};
		let mut after = before.clone();
		// 新規登録では既存の順序を保って末尾に加える
		if i == after.len() {
			after.push(item)
		} else {
			after[i] = item
		}
		let path = self.path.clone();
		self.start(Action::Store, move |_, _, _| {
			catalog::save(&path, &before, &after)?;
			Ok(Done::Catalog(after, Some(i)))
		})
	}

	//------------------------------------------------------------------------------
	/** UI で保存済みの全ペアを固定し、進捗付きの比較を始めます。起動失敗時も古い候補は破棄します */
	//------------------------------------------------------------------------------
	fn scan(&mut self) -> io::Result<()> {
		// 比較対象が固定されていなければ画面の選択を取り直さない
		let Some(item) = self.selected.clone() else {
			return Ok(());
		};
		self.preview = None;
		self.reset_table();
		self.show_newer(&[])?;
		self.set(DIFF, "");
		let t = self.t;
		self.start(Action::Compare, move |cancel, _, progress| {
			compare(item, t, cancel, progress)
		})
	}

	//------------------------------------------------------------------------------
	/** 親 ui から word を処理し、承認した全ペアの再照合後だけ変更を適用します。開始失敗はエラーで返します */
	//------------------------------------------------------------------------------
	fn command(&mut self, ui: &Screen, word: usize) -> io::Result<()> {
		// 受理済みの作業がある間は次の保存や実行を始めない
		if self.job.is_some() {
			// 停止要求はワーカーに伝え、結果の到着まで画面に状態を残す
			if word == STOP {
				self.stop();
			}
			return Ok(());
		}
		// 登録一覧が利用できない状態で編集や比較に進まない
		if self.items.is_none() {
			return Ok(());
		}
		// 登録画面のコマンドは未確定の一覧とその保存だけを扱う
		if !matches!(self.request, Request::Run) {
			match word {
				NEW => {
					self.add_pair(false)?;
				}
				SAVE => self.store()?,
				EDIT_PAIR => {
					// 編集の取消では元のペアを変更せず入力欄を戻す
					if self.editing_pair.is_some() {
						self.edit_pair(None);
					// 選択行の位置を固定してから編集を開始する
					} else if let Some(i) = self.row() {
						self.edit_pair(Some(i));
					}
				}
				REMOVE if self.editing_pair.is_none() => {
					// 登録解除では選んだ一組だけを仮一覧から取り除く
					if let Some(i) = self.row() {
						self.pairs.remove(i);
						self.show_pairs(Some(i.min(self.pairs.len().saturating_sub(1))))?;
					}
				}
				FROM | TO => {
					// フォルダ選択が確定した場合にだけ入力中のパスを置き換える
					if let Some(path) = browse(
						self.frame.handle,
						// 選択画面の見出しで同期元と同期先の取り違えを防ぐ
						if word == FROM {
							self.t.sync_source
						} else {
							self.t.sync_target
						},
					) {
						// 参照を始めた側の入力欄だけに選択結果を戻す
						self.set(if word == FROM { SOURCE } else { TARGET }, path);
					}
				}
				_ if word & 0xffff == LIST => self.enable(),
				_ => {}
			}
			return Ok(());
		}
		match word {
			table::DETAIL => self.table_detail(),
			table::TOGGLE if self.preview.is_some() => self.toggle_table(),
			SCAN if self.index.is_some() => self.scan()?,
			_ if word & 0xffff == newer::LIST => self.update_summary()?,
			newer::SKIP_ALL | newer::OVERWRITE_ALL if self.preview.is_some() => {
				self.select_newer(word == newer::SKIP_ALL)?
			}
			RUN => {
				// 差分のない状態や比較に失敗した状態では同期を始めない
				let Some(p) = &self.preview else {
					return Ok(());
				};
				let skip = self.skipped_rows(p)?;
				// 全ペアの変更件数を提示し、承認されなければファイルに触れない
				if !workset_dialog::question_for(
					ui,
					self.frame.handle,
					self.t.sync_title,
					&format!("{}\n{}", p.summary(self.t, skip.len()), self.t.sync_confirm),
				)? {
					return Ok(());
				}
				// 承認された計画を一度だけ取り出してワーカーへ移す
				if let Some(p) = self.preview.take() {
					self.reset_table();
					let p = std::rc::Rc::try_unwrap(p).map_err(|_| io::ErrorKind::InvalidData)?;
					let t = self.t;
					self.show_newer(&[])?;
					self.mirror_targets =
						p.resolved.iter().map(|pair| pair.target.clone()).collect();
					self.total = p.counts.iter().sum::<usize>() - skip.len();
					self.start(Action::Mirror, move |cancel, progress, scan| {
						let mut current = p.resolved.clone();
						resolve_pairs(&mut current, t, cancel)?;
						// プレビュー後の文字の変更は新たな差分確認を必要とする
						if current != p.resolved {
							return Err(io::ErrorKind::AlreadyExists.into());
						}
						engine::execute_with_progress(p.plans, cancel, progress, scan, &skip)
							.map(|_| Done::Mirrored(skip.len()))
					})?;
				}
			}
			_ => {}
		}
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** 結果 result を親 ui と同期画面に反映します。中止と行き違った比較や一覧の切り詰めはエラーで返します */
	//------------------------------------------------------------------------------
	fn finish(&mut self, ui: &mut Screen, result: Done) -> io::Result<()> {
		match result {
			Done::Identified(pair, save) => {
				// 照会中のキャンセルは仮一覧にも登録ファイルにも反映しない
				if self.cancel.load(Ordering::Relaxed) {
					self.set(STATUS, "");
					return Ok(());
				}
				// 編集欄を初期化した後だけ、一括保存の処理に戻る
				if self.apply_pair(pair)? && save {
					self.store()?;
				}
			}
			Done::Catalog(items, index) => {
				let previous = super::workset_bar::sync_selection(ui)
					.and_then(|i| ui.sync_catalog.items.get(i));
				let position = index
					.or_else(|| previous.and_then(|old| items.iter().position(|item| item == old)))
					.or_else(|| (!items.is_empty()).then_some(0));
				publish(ui, items.clone(), position)?;
				self.items = Some(items);

				// 保存済みの登録を再編集せず、主画面への通知で処理を終える
				if self.action == Action::Store {
					status::notice(ui, self.t.sync_saved)?;
					return Ok(());
				}
				// 読み直した登録の中で操作開始時と同じ内容を探す
				if let Some(item) = &self.selected {
					self.index = self
						.items
						.as_ref()
						.and_then(|v| v.iter().position(|r| r == item));
					// 削除や別の編集で内容が変わった場合は比較も上書きも禁止する
					if self.index.is_none() {
						self.items = None;
						self.set(STATUS, self.t.sync_changed);
						return Ok(());
					}
					// 実行を選んだときは登録の照合後に自動で比較を始める
					if matches!(self.request, Request::Run) {
						// 登録を読み込む間に中止された場合は、手動の再比較を待つ
						if self.cancel.load(Ordering::Relaxed) {
							self.set(STATUS, self.t.sync_scan_stopped);
							return Ok(());
						}
						return self.scan();
					}
					self.set(NAME, &item.name);
					self.pairs = item.pairs.clone();
				} else {
					self.set(SOURCE, current(ui));
				}
				self.show_pairs(None)?;
			}
			Done::Compared(p, lines) => {
				// ワーカー終了から UI の結果受領までの間に要求された中止も有効にする
				if self.cancel.load(Ordering::Relaxed) {
					return Err(io::ErrorKind::Interrupted.into());
				}
				let field = self.child(DIFF);
				// SAFETY: 一覧の終端付き文字列を同期的に複製し、UTF-16 の文字数で照合します
				unsafe {
					// 項目が途中で切れている一覧を利用者が承認できないようにする
					if wm::SetWindowTextW(field, lines.as_ptr()) == 0
						|| wm::GetWindowTextLengthW(field) as usize + 1 != lines.len()
					{
						return Err(io::ErrorKind::InvalidData.into());
					}
				}
				// 全ペアが一致しているときは実行候補を作らず結果だけを示す
				if p.plans.iter().all(|p| p.entries.is_empty()) {
					self.set(STATUS, self.t.sync_same)
				} else {
					self.show_newer(&p.newer)?;
					self.set(STATUS, p.summary(self.t, p.newer.len()));
					let p = std::rc::Rc::new(*p);
					self.publish_table(&p)?;
					self.preview = Some(p);
				}
			}
			Done::Mirrored(n) => {
				self.set(DIFF, "");
				let mut result = self.t.sync_complete.to_owned();
				// スキップ分は同期先に残ったことを明示する
				if n > 0 {
					let _ = write!(result, "    {} {n}", self.t.sync_skipped);
				}
				self.set(STATUS, &result);
			}
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで失敗 e を示し、差分確認の中止と反映済みの変更が残り得る同期の中止を区別します */
	//------------------------------------------------------------------------------
	fn error(&mut self, e: io::Error) {
		self.preview = None;
		// 失敗した比較で使った選択は再利用しない
		if matches!(self.request, Request::Run) {
			self.reset_table();
			let _ = self.show_newer(&[]);
		}
		// 承認前の差分確認では、取り消した一覧も更新済みファイルの案内も残さない
		if self.action == Action::Compare && e.kind() == io::ErrorKind::Interrupted {
			self.set(STATUS, self.t.sync_scan_stopped);
			self.set(DIFF, "");
			return;
		}
		let msg = match self.action {
			Action::Load | Action::Store => self.t.sync_catalog_error,
			Action::Identify => self.t.sync_volume_invalid,
			_ if e.kind() == io::ErrorKind::Interrupted => self.t.sync_stopped,
			Action::Compare => self.t.sync_failed,
			Action::Mirror
				if e.kind() == io::ErrorKind::AlreadyExists
					&& self.progress.load(Ordering::Relaxed) == 0 =>
			{
				self.t.sync_changed
			}
			Action::Mirror => self.t.sync_write_error,
		};
		self.set(STATUS, msg);
		// 実行画面では古い差分に代えて失敗箇所を表示する
		if matches!(self.request, Request::Run) {
			self.set(DIFF, format!("{msg}\r\n\r\n{e}"));
		}
	}
}

//------------------------------------------------------------------------------
/** 選択位置から対象を固定し、実行ボタンでは比較までを自動で行います */
//------------------------------------------------------------------------------
pub(super) fn request(ui: &mut Screen, action: Request) -> io::Result<()> {
	// 一覧の処理中は選択に依存しない新規登録だけを保留する
	if ui.sync_catalog.job.is_some() {
		ui.sync_catalog.pending |= matches!(action, Request::New);
		return Ok(());
	}
	let index = match action {
		Request::New => None,
		Request::Remove(i) => Some(i),
		_ => super::workset_bar::sync_selection(ui),
	};
	let selected = index.and_then(|i| ui.sync_catalog.items.get(i)).cloned();
	// 対象を特定できない編集・実行・解除を他の登録に適用しない
	if !matches!(action, Request::New) && selected.is_none() {
		return Ok(());
	}

	// 他の編集画面がない場合だけ固定した登録を解除対象にする
	if ui.sync.is_none()
		&& let Request::Remove(i) = action
		&& let Some(item) = &selected
	{
		let t = ui.layout.language.labels();
		// 登録名を確認して承認されたときだけ登録ファイルの更新を依頼する
		if workset_dialog::question_for(
			ui,
			ui.frame.handle,
			t.sync_title,
			&t.sync_remove_confirm.replace("{name}", &item.name),
		)? {
			let before = ui.sync_catalog.items.clone();
			ui.sync_catalog.job = Some(thread::Builder::new().name("sync-remove".into()).spawn(
				move || {
					let mut after = before.clone();
					after.remove(i);
					catalog::save(&catalog_path()?, &before, &after)?;
					Ok(after)
				},
			)?);
		}
		return Ok(());
	}
	// 同じ画面を二重に開いて実行対象が入れ替わるのを防ぐ
	if ui.sync.is_none() {
		match Dialog::new(ui, action, selected) {
			Ok(d) => ui.sync = Some(d),
			Err(e) => {
				return status::notice(
					ui,
					&format!("{} {e}", ui.layout.language.labels().sync_catalog_error),
				);
			}
		}
	}
	// 既存の画面も最小化から戻し、進行中の操作を続けられるようにする
	if let Some(d) = &ui.sync {
		// SAFETY: UI 所有の生存中の画面を表示します
		unsafe {
			wm::ShowWindow(d.frame.handle, wm::SW_RESTORE);
			wm::SetForegroundWindow(d.frame.handle);
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 作業中は親の終了を保留し、利用者が中止操作できるようにします */
//------------------------------------------------------------------------------
pub(super) fn can_close(ui: &Screen) -> bool {
	// 登録解除の結果が返る前に主画面を閉じない
	if ui.sync_catalog.job.is_some() && !ui.sync_catalog.items.is_empty() {
		return false;
	}
	// 同期中は画面を前面に戻して中止操作を受け付けられるようにする
	if let Some(d) = &ui.sync
		&& d.job.is_some()
	{
		// SAFETY: 所有中の画面を前面に戻します
		unsafe {
			wm::ShowWindow(d.frame.handle, wm::SW_RESTORE);
			wm::SetForegroundWindow(d.frame.handle);
		}
		return false;
	}
	true
}

//------------------------------------------------------------------------------
/**
 * UI タイマーから ui に調査または同期の進捗を反映し、終了済みの作業だけを回収します。
 * 成否にかかわらず途中の進捗を消し、同期の部分反映時も同期先を再読込します
 */
//------------------------------------------------------------------------------
pub(super) fn poll(ui: &mut Screen) -> io::Result<()> {
	// 既に終了した登録一覧の作業だけを回収し、UI で終了を待たない
	if let Some(job) = ui.sync_catalog.job.take_if(|j| j.is_finished()) {
		match job.join() {
			Ok(Ok(items)) => {
				let index = super::workset_bar::sync_selection(ui)
					.and_then(|i| ui.sync_catalog.items.get(i))
					.and_then(|old| items.iter().position(|r| r == old))
					.or_else(|| (!items.is_empty()).then_some(0));
				publish(ui, items, index)?;
			}
			_ => status::notice(ui, ui.layout.language.labels().sync_catalog_error)?,
		}
		// 一覧の処理中に保留した新規登録を一度だけ再開する
		if std::mem::take(&mut ui.sync_catalog.pending) {
			request(ui, Request::New)?;
		}
	}
	// 同期画面を閉じていれば登録一覧の反映だけで終える
	let Some(d) = ui.sync.as_mut() else {
		return Ok(());
	};
	// 終了した作業は途中の表示を挟まず確定結果へ切り替える
	let Some(job) = d.job.take_if(|j| j.is_finished()) else {
		// 作業中だけ、UI スレッドを待たせず最新の進捗を取り出す
		if d.job.is_some() {
			d.refresh_progress();
		}
		return Ok(());
	};
	// 完了結果の反映中は画面の所有権を一時的に取り出す
	let Some(mut d) = ui.sync.take() else {
		return Ok(());
	};
	d.clear_progress();
	let refresh = d.action == Action::Mirror;
	let saving = d.action == Action::Store;
	// ワーカーの終了異常と画面への反映失敗も再比較が必要な状態に戻す
	if let Err(e) = job
		.join()
		.unwrap_or_else(|_| Err(io::ErrorKind::Other.into()))
		.and_then(|done| d.finish(ui, done))
	{
		d.error(e);
	// 登録の保存が完了したら編集画面を閉じる
	} else if saving {
		return Ok(());
	}
	d.enable();
	// 同期先に変更が残り得るため中止や失敗でも再読込の対象を探す
	if refresh {
		// 全ペインの表示中のタブを調べ、同期の影響を受ける場所を絞る
		for pane in &mut ui.panes {
			// いずれかの同期先やその配下を表示している場合だけ再列挙する
			if d.mirror_targets
				.iter()
				.any(|path| pane.tabs[pane.current].path.starts_with(path))
			{
				super::advance(pane)?;
			}
		}
	}
	ui.sync = Some(d);
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで ui の管理画面と子の入力 msg を処理したら真を返します。
 * 作業中の終了要求では進捗表示を中止処理中に切り替え、終了結果はタイマーで受け取ります
 */
//------------------------------------------------------------------------------
pub(super) fn input(ui: &mut Screen, msg: &wm::MSG) -> bool {
	// 同期画面が存在しなければ入力を主画面の処理へ返す
	let Some(d) = &ui.sync else { return false };
	let hwnd = d.frame.handle;
	// SAFETY: UI スレッド上で画面の親子関係だけを調べます
	if msg.hwnd != hwnd && unsafe { wm::IsChild(hwnd, msg.hwnd) } == 0 {
		return false;
	}
	// 操作中の画面を取り出せなければ受信した入力を消費しない
	let Some(mut d) = ui.sync.take() else {
		return false;
	};
	// 比較結果のアイコンを指す間だけ下欄に操作名を添えます
	if msg.message == wm::WM_MOUSEMOVE && d.preview.is_some() {
		d.hover_action(msg);
	}
	// 閉じる操作と Esc を同じ終了手順に揃える
	if (msg.message == frame::COMMAND && msg.wParam == 2)
		|| (msg.message == wm::WM_KEYDOWN && msg.wParam == kb::VK_ESCAPE as usize)
	{
		// 未完了の処理がなければ画面を戻さずに破棄する
		if d.job.is_none() {
			return true;
		}
		d.stop();
	// 登録一覧上の Delete はペアの解除に限定し、実ファイルに触れない
	} else if msg.message == wm::WM_KEYDOWN
		&& msg.wParam == kb::VK_DELETE as usize
		&& !matches!(d.request, Request::Run)
		&& msg.hwnd == d.child(LIST)
	{
		// 解除後の一覧再表示に失敗したら編集画面で知らせる
		if let Err(e) = d.command(ui, REMOVE) {
			d.error(e);
		}
	// ボタンなどからの操作はキーと共通の実行条件で判定する
	} else if msg.message == frame::COMMAND {
		// 操作の開始に失敗した場合は画面を維持して原因を示す
		if let Err(e) = d.command(ui, msg.wParam) {
			d.error(e);
		}
	} else {
		// SAFETY: この画面のメッセージを同じスレッドで配送し、Tab のみ標準のフォーカス移動を使います
		unsafe {
			// Tab 移動に使用されたキーを通常入力として重ねて送らない
			if msg.message != wm::WM_KEYDOWN
				|| msg.wParam != kb::VK_TAB as usize
				|| wm::IsDialogMessageW(hwnd, msg) == 0
			{
				wm::TranslateMessage(msg);
				wm::DispatchMessageW(msg);
			}
		}
	}
	ui.sync = Some(d);
	true
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: operation_history.rs
 * - 概要: 主画面の操作履歴を表示し、照合可能な改名と移動を元に戻すか、やり直します。
 * - バージョン: 01.01.00
 * - 作成日: 2026/12/23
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

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use crate::language::Labels;
use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::{
	SystemInformation::GetLocalTime,
	SystemServices::{SS_NOPREFIX, SS_PATHELLIPSIS},
};
use windows_sys::Win32::UI::{Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm};
use windows_sys::core::w;

use super::{
	Screen, list, reconcile,
	rename::{
		self,
		batch_worker::{self, Outcome, Undo},
	},
	status, viewer, workset_dialog,
};

// 表示する直近の操作数と、複数回の一括改名で保持する項目数の目安。最新の一操作は分割しない。
const LIMIT: usize = 50;
const ITEM_LIMIT: usize = 16_384;

// 履歴画面で操作ボタンと閉じるボタンを区別する。
const UNDO: usize = 8711;
const REDO: usize = 8712;
const CLOSE: usize = 2;

/// 元の操作に応じてメニュー、結果通知と一覧更新を選びます。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
	/// 名前欄、日付追加、サムネイルからの一件の改名です。
	Rename,
	/// プレビューを確認した一括改名です。
	Batch,
	/// 同じボリュームで同一実体のまま移動した項目です。
	Move,
}

/// 新規の一括改名と、履歴をたどる方向を区別します。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
	/// 承認された一括改名を新たに実行します。
	Apply,
	/// 直前の操作を取り消し、成功分をやり直しへ送ります。
	Undo,
	/// 取り消した操作をやり直し、成功分を再び取り消せるようにします。
	Redo,
}

/// 履歴に結果だけを残す操作です。
pub(super) enum NotedOperation {
	/// ファイルやフォルダの新規作成です。
	Create,
	/// 項目のコピーです。
	Copy,
	/// 圧縮ファイルの作成です。
	Compress,
	/// PDF の分割または結合による出力です。
	PdfOutput,
	/// 項目の完全削除です。
	Delete,
	/// 項目をごみ箱へ移動する操作です。
	Recycle,
}

/// 操作名を表示時に選べる分類です。
enum Operation {
	/// 逆操作の対象となる種類です。
	Change(Kind),
	/// 表示専用として記録した種類です。
	Note(NotedOperation),
}

/// 一件の操作を元パスと必要な変更先で表し、ロケールに依存せず保持します。
struct Summary {
	/// 表示する操作名の分類です。
	operation: Operation,
	/// 一括操作の総数です。名前だけを記録した改名では省きます。
	count: Option<usize>,
	/// 一件目のパスです。改名・移動では変更前を示します。
	path: PathBuf,
	/// 変更後のパスまたは名前です。
	destination: Option<OsString>,
}

impl Summary {
	//------------------------------------------------------------------------------
	/** 操作種別と件数を保持し、名前の変更では同じ親フォルダーを変更先の表示から省きます。 */
	//------------------------------------------------------------------------------
	fn change(kind: Kind, count: usize, (before, after): (PathBuf, PathBuf)) -> Self {
		let destination = if kind == Kind::Move {
			after.into_os_string()
		} else {
			after.file_name().unwrap_or_default().to_owned()
		};
		Self {
			operation: Operation::Change(kind),
			count: Some(count),
			path: before,
			destination: Some(destination),
		}
	}

	//------------------------------------------------------------------------------
	/** labels の操作名と件数、および保存済みのパスから一行の表示を組み立てます。 */
	//------------------------------------------------------------------------------
	fn display(&self, labels: &Labels) -> String {
		let name = match self.operation {
			Operation::Change(Kind::Move) => labels.history_move,
			Operation::Change(Kind::Rename) => labels.rename,
			Operation::Change(Kind::Batch) => labels.batch_title,
			Operation::Note(NotedOperation::Create) => labels.history_create,
			Operation::Note(NotedOperation::Copy) => labels.capture_copy,
			Operation::Note(NotedOperation::Compress) => labels.history_compress,
			Operation::Note(NotedOperation::PdfOutput) => labels.history_pdf_output,
			Operation::Note(NotedOperation::Delete) => labels.capture_delete,
			Operation::Note(NotedOperation::Recycle) => labels.recycle_title,
		};
		let title = self.count.map_or_else(
			|| name.to_owned(),
			|count| {
				labels
					.history_count
					.replace("{name}", name)
					.replace("{count}", &count.to_string())
			},
		);
		let path = self.path.display();
		match &self.destination {
			Some(destination) => format!("{title}    {path} → {}", destination.to_string_lossy()),
			None => format!("{title}    {path}"),
		}
	}
}

/// 操作時刻と、表示時に翻訳する一件の記録です。
struct Entry {
	/// 記録した時点のローカル時刻です。
	time: SYSTEMTIME,
	/// 取り消しとやり直しの実行方向です。
	action: Action,
	/// 実行内容と表示する対象です。
	summary: Summary,
}

impl Entry {
	//------------------------------------------------------------------------------
	/** 記録時の時刻と、現在の labels で表示する実行内容を返します。 */
	//------------------------------------------------------------------------------
	fn display(&self, labels: &Labels) -> String {
		let summary = self.summary.display(labels);
		let detail = match self.action {
			Action::Apply => summary,
			Action::Undo => format!("{}    {summary}", labels.capture_undo),
			Action::Redo => format!("{}    {summary}", labels.capture_redo),
		};
		format!(
			"{:02}:{:02}:{:02}    {detail}",
			self.time.wHour, self.time.wMinute, self.time.wSecond
		)
	}
}

/// 変更が残っている項目だけを一操作としてまとめます。
struct Step {
	/// 最初に変更した操作の種類です。
	kind: Kind,
	/// 次の操作で再照合する変更と親フォルダです。
	record: Undo,
}

/// 一覧の世代と独立して主画面が一件だけ所有し、確定通知まで終了を延期します。
struct Active {
	/// 作業を開始したときの操作です。
	action: Action,
	/// 一括改名と個別の操作を区別します。
	kind: Kind,
	/// 実行前に対象が存在した親フォルダです。
	folder: PathBuf,
	/// 移動の場合だけ、実行先の親フォルダも再照合します。
	destination: Option<PathBuf>,
	/// 専用ワーカーが一度だけ送る確定結果です。
	result: Receiver<Outcome>,
}

/// UI スレッドだけが管理する、この起動中の操作と確定結果です。
#[derive(Default)]
pub(super) struct History {
	/// 完了済みの変更を新しいものから取り消します。
	undo: VecDeque<Step>,
	/// 取り消した操作を逆順にやり直します。新たな変更が成立すると破棄します。
	redo: VecDeque<Step>,
	/// 破壊的な操作を再実行せずに確認できる、表示専用の記録です。
	messages: VecDeque<Entry>,
	/// 一括改名、取り消し、やり直しを直列に処理します。
	active: Option<Active>,
}

impl History {
	//------------------------------------------------------------------------------
	/** ワーカーの完了を回収するまで真を返し、重複操作と主画面の終了を保留します。 */
	//------------------------------------------------------------------------------
	pub(super) fn running(&self) -> bool {
		self.active.is_some()
	}

	//------------------------------------------------------------------------------
	/** 表示専用の summary に実行方向と操作時刻を付け、古い記録を先に破棄します。 */
	//------------------------------------------------------------------------------
	fn log(&mut self, action: Action, summary: Summary) {
		let mut time = SYSTEMTIME::default();
		// SAFETY: 同期呼び出し中だけ書き込み可能な構造体全体を貸す。
		unsafe { GetLocalTime(&mut time) };
		self.messages.push_front(Entry {
			time,
			action,
			summary,
		});
		self.messages.truncate(LIMIT);
	}

	//------------------------------------------------------------------------------
	/** 元に戻せない確定操作の種別と先頭の path、総数 count だけを記録し、やり直しを破棄します。 */
	//------------------------------------------------------------------------------
	pub(super) fn note(&mut self, operation: NotedOperation, path: &Path, count: usize) {
		self.redo.clear();
		self.log(
			Action::Apply,
			Summary {
				operation: Operation::Note(operation),
				count: Some(count),
				path: path.to_owned(),
				destination: None,
			},
		);
	}

	//------------------------------------------------------------------------------
	/** 個別の改名が成功したときだけ呼び、実体情報 record を得られない場合は表示用の名前だけを残します。 */
	//------------------------------------------------------------------------------
	pub(super) fn renamed(
		&mut self,
		record: Option<Undo>,
		folder: &Path,
		from: &OsStr,
		to: &OsStr,
	) {
		// 実体を識別できなかった媒体では名前だけから逆操作を作らない。
		if let Some(record) = record {
			self.remember(Kind::Rename, record);
		} else {
			self.redo.clear();
			self.log(
				Action::Apply,
				Summary {
					operation: Operation::Change(Kind::Rename),
					count: None,
					path: folder.join(from),
					destination: Some(to.to_owned()),
				},
			);
		}
	}

	//------------------------------------------------------------------------------
	/** ワーカーが移動前後に全件を照合した record だけを受け取ります。 */
	//------------------------------------------------------------------------------
	pub(super) fn moved(&mut self, record: Undo) {
		self.remember(Kind::Move, record);
	}

	//------------------------------------------------------------------------------
	/** 新たな変更の確定時に、逆操作 record と操作種別 kind を記録し古いやり直しを破棄します。 */
	//------------------------------------------------------------------------------
	fn remember(&mut self, kind: Kind, record: Undo) {
		self.redo.clear();
		self.log(
			Action::Apply,
			Summary::change(kind, record.len(), record.paths()),
		);
		push(&mut self.undo, Step { kind, record });
	}

	//------------------------------------------------------------------------------
	/** 方向 action ごとに実際に残った変更だけを移します。失敗で全件復旧できた場合は両方の履歴を保ちます。 */
	//------------------------------------------------------------------------------
	fn finish(&mut self, action: Action, kind: Kind, outcome: &mut Outcome) {
		// 未着手、競合、途中失敗からの完全復旧では同じ履歴を再試行できる。
		if outcome.changes.is_empty() {
			return;
		}
		// 一件だけ受理し、ワーカーから戻るまで別の逆操作を開始しない。
		let (current, opposite) = match action {
			Action::Undo => (&mut self.undo, &mut self.redo),
			Action::Redo => (&mut self.redo, &mut self.undo),
			Action::Apply => {
				// 新しい一括改名では、部分復旧できなかった分も取り消し可能な履歴として記録する。
				if let Some(record) = outcome.undo.take() {
					self.remember(kind, record);
				}
				return;
			}
		};
		current.pop_back();
		// 途中失敗で履歴が分かれた場合、未完の項目だけを同じ方向に残す。
		if let Some(record) = outcome.undo.take() {
			push(current, Step { kind, record });
		}
		// 完了分は反対向きにだけ再実行できるようにする。
		if let Some(record) = outcome.inverse.take() {
			let summary = Summary::change(kind, record.len(), record.paths());
			push(opposite, Step { kind, record });
			self.log(action, summary);
		}
	}
}

//------------------------------------------------------------------------------
/** stack の末尾へ step を追加し、件数または複数操作の合計項目数を超えたら古い操作単位で捨てます。 */
//------------------------------------------------------------------------------
fn push(stack: &mut VecDeque<Step>, step: Step) {
	stack.push_back(step);
	let mut items = stack.iter().map(|step| step.record.len()).sum::<usize>();
	// 新しい一括改名だけで上限を超えた場合も、途中の行で復元情報を切らない。
	while stack.len() > LIMIT || (stack.len() > 1 && items > ITEM_LIMIT) {
		// 末尾の最新分は常に残るため、ここでは古い記録だけを回収する。
		if let Some(old) = stack.pop_front() {
			items -= old.record.len();
		}
	}
}

//------------------------------------------------------------------------------
/** stack の直近の一操作で、現在の一覧が操作元か操作先である場合だけ候補を返します。 */
//------------------------------------------------------------------------------
fn eligible<'a>(ui: &Screen, stack: &'a VecDeque<Step>) -> Option<&'a Step> {
	let pane = &ui.panes[ui.active];
	let folder = &pane.tabs[pane.current].path;
	stack.back().filter(|step| {
		!rename::editing(ui)
			&& (step.record.folder() == folder || step.record.origin() == Some(folder.as_path()))
	})
}

//------------------------------------------------------------------------------
/** 現在の一覧で最新の変更を取り消せるときだけ真を返します。ファイル照合は開始後に行います。 */
//------------------------------------------------------------------------------
pub(super) fn can_undo(ui: &Screen) -> bool {
	eligible(ui, &ui.rename.history.undo).is_some()
}

//------------------------------------------------------------------------------
/** 現在の一覧で最後に取り消した変更をやり直せるときだけ真を返します。 */
//------------------------------------------------------------------------------
pub(super) fn can_redo(ui: &Screen) -> bool {
	eligible(ui, &ui.rename.history.redo).is_some()
}

//------------------------------------------------------------------------------
/** 一括改名の既存のメニューとアクセスキーを保ち、ほかの操作は対象が分かる名前を返します。 */
//------------------------------------------------------------------------------
pub(super) fn undo_label(ui: &Screen) -> &'static str {
	// 直近の操作で対象の種別を示す。
	let labels = ui.layout.language.labels();
	match ui.rename.history.undo.back().map(|step| step.kind) {
		Some(Kind::Batch) => labels.batch_undo,
		Some(Kind::Move) => labels.history_undo_move,
		Some(Kind::Rename) => labels.history_undo_rename,
		None => labels.history_undo_menu,
	}
}

//------------------------------------------------------------------------------
/** UI で一括改名のプレビューを確定した folder と pairs を引き取り、起動失敗時は変更せず案内します。 */
//------------------------------------------------------------------------------
pub(super) fn batch(
	ui: &mut Screen,
	folder: PathBuf,
	pairs: Vec<(OsString, OsString, bool)>,
) -> io::Result<()> {
	launch(ui, Action::Apply, Kind::Batch, folder, pairs, None)
}

//------------------------------------------------------------------------------
/** UI で対象の場所を確認後、取り消しを非同期で開始します。対象外や失敗時は履歴を維持します。 */
//------------------------------------------------------------------------------
pub(super) fn undo(ui: &mut Screen) -> io::Result<()> {
	replay(ui, Action::Undo)
}

//------------------------------------------------------------------------------
/** UI で対象の場所を確認後、やり直しを非同期で開始します。対象外や失敗時は履歴を維持します。 */
//------------------------------------------------------------------------------
pub(super) fn redo(ui: &mut Screen) -> io::Result<()> {
	replay(ui, Action::Redo)
}

//------------------------------------------------------------------------------
/** 選択や現在地を再利用せずに action の履歴から一件だけ開始し、受理失敗時は両方向の履歴を維持します。 */
//------------------------------------------------------------------------------
fn replay(ui: &mut Screen, action: Action) -> io::Result<()> {
	let history = &ui.rename.history;
	// 成功が確定するまでは実行元の履歴を残す。
	let stack = match action {
		Action::Undo => &history.undo,
		Action::Redo => &history.redo,
		Action::Apply => return Ok(()),
	};
	// 画面を移動した場合や履歴のない場合は別の操作へ読み替えない。
	let Some(step) = eligible(ui, stack) else {
		return status::notice(ui, ui.layout.language.labels().history_unavailable);
	};
	launch(
		ui,
		action,
		step.kind,
		step.record.folder().to_owned(),
		Vec::new(),
		Some(step.record.clone()),
	)
}

//------------------------------------------------------------------------------
/**
 * UI で固定した folder と pairs または record を一度だけワーカーへ渡します。
 * 完了まで action と kind ごとに結果の宛先を保持し、起動失敗時は変更を開始しません。
 */
//------------------------------------------------------------------------------
fn launch(
	ui: &mut Screen,
	action: Action,
	kind: Kind,
	folder: PathBuf,
	pairs: Vec<(OsString, OsString, bool)>,
	record: Option<Undo>,
) -> io::Result<()> {
	let t = ui.layout.language.labels();
	// 直接呼び出された場合も、既存の変更を確定する前に次の操作へ進まない。
	if rename::editing(ui) {
		return status::notice(ui, t.context_busy);
	}
	let destination = record.as_ref().and_then(Undo::origin).map(Path::to_owned);
	let path = folder.clone();
	let (tx, result) = mpsc::sync_channel(1);
	// 起動失敗なら待機状態を作らず、操作履歴もそのままにする。
	if let Err(error) = std::thread::Builder::new().spawn(move || {
		// 結果の回収前は終了を保留する。UI 自体の異常終了後には表示先がない。
		let _ = tx.send(batch_worker::execute_localized(&path, pairs, record, t));
	}) {
		return status::notice(ui, &format!("{} ({error})", t.context_error));
	}
	ui.rename.history.active = Some(Active {
		action,
		kind,
		folder,
		destination,
		result,
	});
	// 新規の一括改名では従来の進捗表示を維持する。
	let message = match action {
		Action::Apply => t.rename_pending,
		Action::Undo => t.history_undo_busy,
		Action::Redo => t.history_redo_busy,
	};
	status::notice(ui, message)
}

//------------------------------------------------------------------------------
/** UI スレッドで結果を一度だけ回収して実際に変更された項目を記録し、途中失敗時は残った件数と原因を表示します。 */
//------------------------------------------------------------------------------
pub(super) fn poll(ui: &mut Screen) -> io::Result<()> {
	// 処理中の要求がなければ履歴も表示も維持する。
	let Some(active) = ui.rename.history.active.take() else {
		return Ok(());
	};
	let t = ui.layout.language.labels();
	// 未完了なら次のタイマーで再度確認する。
	let mut outcome = match active.result.try_recv() {
		Ok(value) => value,
		Err(TryRecvError::Empty) => {
			ui.rename.history.active = Some(active);
			return Ok(());
		}
		Err(TryRecvError::Disconnected) => {
			reconcile(ui, Some(&active.folder), active.destination.as_deref())?;
			return status::notice(ui, t.history_result_missing);
		}
	};
	ui.rename
		.history
		.finish(active.action, active.kind, &mut outcome);
	// 画像のパスと各ペインは現在の選択にかかわらず、実際の変更だけを更新する。
	if !outcome.changes.is_empty() {
		let folder = &active.folder;
		let target = active.destination.as_ref().unwrap_or(folder);
		// サムネイルが開いている場合に限り、変更した項目のキャッシュを更新する。
		if ui.gallery.is_some() {
			// 成功した全項目の旧パスに一致する画像だけが更新される。
			for (old, new) in &outcome.changes {
				viewer::gallery::renamed(ui, &folder.join(old), target.join(new));
			}
		}
		// 移動では両側を再列挙し、同じ親の改名では同じ行と選択を維持する。
		if active.destination.is_some() {
			reconcile(ui, Some(folder), Some(target))?;
		} else {
			list::renamed_many(ui, folder, &outcome.changes)?;
		}
	}
	// 中断時は実際に変更が残った件数を明示し、履歴を再試行できるようにする。
	if let Some(error) = outcome.error {
		let message = match (outcome.changes.len(), active.kind) {
			(0, Kind::Batch) => t.batch_failed.to_owned(),
			(0, _) => t.history_failed.to_owned(),
			(count, _) => format!("{} {count}", t.batch_partial),
		};
		return status::notice(ui, &format!("{message} ({error})"));
	}
	// 一括改名の完了と復元は、既存の言語設定と案内を維持する。
	let message = match (active.action, active.kind) {
		(Action::Apply, _) => t.batch_done,
		(Action::Undo, Kind::Batch) => t.batch_restored,
		(Action::Undo, _) => t.history_undo_done,
		(Action::Redo, _) => t.history_redo_done,
	};
	status::notice(ui, message)
}

//------------------------------------------------------------------------------
/**
 * UI スレッドでこの起動中の履歴を新しい順に表示します。閉じる操作や画面作成失敗では何も変更しません。
 * 操作ボタンは一覧と同じ履歴を使い、対象のない操作や処理中の再実行を受け付けません。
 */
//------------------------------------------------------------------------------
pub(super) fn show(ui: &mut Screen) -> io::Result<()> {
	let labels = ui.layout.language.labels();
	// ワーカーや名前の入力が完了するまでモーダル画面を開かない。
	if rename::editing(ui) {
		return status::notice(ui, labels.context_busy);
	}
	let history = &ui.rename.history;
	let enabled = (can_undo(ui), can_redo(ui));
	let action = workset_dialog::with_modal(ui, labels.history_title, (610, 347), |modal| {
		let messages = history
			.messages
			.iter()
			.map(|entry| entry.display(labels))
			.collect::<Vec<_>>()
			.join("\r\n");
		// 空の一覧にもこの起動中だけを対象にすることを示す。
		let text = if messages.is_empty() {
			labels.history_empty
		} else {
			&messages
		};
		modal.place(
			w!("STATIC"),
			&labels.history_hint.replace("{max}", &LIMIT.to_string()),
			0,
			8710,
			(12, 12, 586, 34),
		)?;
		modal.place(
			w!("EDIT"),
			text,
			wm::WS_TABSTOP
				| wm::WS_BORDER
				| wm::WS_VSCROLL
				| (wm::ES_MULTILINE | wm::ES_READONLY | wm::ES_AUTOVSCROLL) as u32,
			8713,
			(12, 50, 586, 194),
		)?;
		// 実行対象の一件をボタンと紐付け、任意の行を選んで再実行できるという誤解を防ぐ。
		for (top, label, stack, available) in [
			(252, labels.capture_undo, &history.undo, enabled.0),
			(274, labels.capture_redo, &history.redo, enabled.1),
		] {
			// 現在の一覧で実行できない場合も、対象のフォルダーへ戻れるようにする。
			let detail = match stack.back() {
				Some(step) if available => {
					// 過去の記録と反対の向きで、これから行う変更を表示する。
					let (to, from) = step.record.paths();
					Summary::change(step.kind, step.record.len(), (from, to)).display(labels)
				}
				Some(step) => labels
					.history_folder
					.replace("{name}", &step.record.folder().to_string_lossy()),
				None => labels.history_none.to_owned(),
			};
			modal.place(
				w!("STATIC"),
				&format!("{label}    {detail}"),
				SS_NOPREFIX | SS_PATHELLIPSIS,
				top as usize,
				(12, top, 586, 18),
			)?;
		}
		// 表示した時点で対象がない操作は選べないようにする。
		for (id, left, title, available) in [
			(UNDO, 260, labels.capture_undo, enabled.0),
			(REDO, 376, labels.capture_redo, enabled.1),
		] {
			let button = modal.place(
				w!("BUTTON"),
				title,
				wm::WS_TABSTOP,
				id,
				(left, 307, 106, 26),
			)?;
			// SAFETY: 直前に同じ UI スレッドで生成したボタンの有効状態だけを変更する。
			unsafe { kb::EnableWindow(button, i32::from(available)) };
		}
		let close = modal.place(
			w!("BUTTON"),
			labels.search_close,
			wm::WS_TABSTOP | wm::BS_DEFPUSHBUTTON as u32,
			CLOSE,
			(492, 307, 106, 26),
		)?;
		modal.show(close);
		modal.next_action(close, None, &[UNDO, REDO])
	});
	// モーダル画面を破棄してから操作を開始し、確定前の取消では一覧と履歴を維持する。
	match action {
		Ok(UNDO) if enabled.0 => undo(ui),
		Ok(REDO) if enabled.1 => redo(ui),
		Ok(_) => Ok(()),
		Err(error) => status::notice(ui, &format!("{} ({error})", labels.history_display_failed)),
	}
}

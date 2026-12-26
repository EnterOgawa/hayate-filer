//------------------------------------------------------------------------------
/*!
 * - ファイル: live.rs
 * - 概要: 表示フォルダの変更通知から一覧の該当行だけを更新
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

use super::{
	Entry, Language, Pane, Position, ROWS, SendMessageW, cc, patch, register, remaining_rows,
};
use crate::win32::{self, Screen, watch::Watch};
use std::{
	collections::{HashMap, VecDeque},
	ffi::OsString,
	io,
	path::{Path, PathBuf},
	rc::{Rc, Weak},
	thread::JoinHandle,
};
type Batch = (PathBuf, Option<Vec<OsString>>);
type Changes = Vec<(OsString, Option<Entry>)>;

/// 通知受信と、同時に一件だけ実行する属性照会を管理します
pub(in crate::win32) struct Live {
	/// 表示中のローカルフォルダの通知元
	watch: Watch,
	/// 入力中や操作中はフォルダ別に保留します
	queue: VecDeque<Batch>,
	/// 終了を待たずに回収する照会
	job: Option<Job>,
}
/// 照会開始後の表示変更を検出するため、一覧の弱参照だけを保持します
struct Job {
	/// 再照会に使う通知
	batch: Batch,
	/// 照会開始時の対象一覧
	targets: Vec<Weak<Vec<Entry>>>,
	/// 通知欠落時だけ全項目を返すワーカー
	handle: JoinHandle<io::Result<Changes>>,
}

impl Live {
	//------------------------------------------------------------------------------
	/** UI スレッドで空の監視状態を作成します */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn new() -> Self {
		Self {
			watch: Watch::new(),
			queue: VecDeque::new(),
			job: None,
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで監視とコピーから同じフォルダの通知をまとめ、保留上限を超えたら一度だけ再照合します */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn push(&mut self, (path, names): Batch) {
		// 同じパスの未反映通知をまとめて再照会を減らす
		if let Some((_, pending)) = self.queue.iter_mut().find(|(p, _)| *p == path) {
			match (pending.as_mut(), names) {
				(Some(a), Some(b)) if a.len() + b.len() <= 2048 => a.extend(b),
				_ => *pending = None,
			}
		} else {
			self.queue.push_back((path, names))
		}
	}

	//------------------------------------------------------------------------------
	/** UI タイマーから呼び、対象未確定の操作や名前入力の間は反映を延期します。照会失敗時は元の一覧を残し、表示更新の失敗だけを返します */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn poll(&mut self, ui: &mut Screen, busy: bool) -> io::Result<()> {
		let panes = &ui.panes[..ui.layout.count];
		let mut paths = [Path::new(""); 3];
		// 表示中の各ペインから監視対象の現在地を集める
		for (path, pane) in paths.iter_mut().zip(panes) {
			*path = &pane.tabs[pane.current].path;
		}
		let paths = &paths[..panes.len().min(paths.len())];
		self.queue.retain(|(p, _)| paths.contains(&p.as_path()));
		// 今回到着した変更通知だけを保留一覧へ渡す
		for batch in self.watch.poll(paths) {
			// 移動前のフォルダの通知を取り込まない
			if paths.contains(&batch.0.as_path()) {
				self.push(batch);
			}
		}
		// 操作中の対象や改名欄が差し替わるのを防ぐ
		if busy || win32::rename::editing(ui) {
			return Ok(());
		}
		// 起動済みの照合処理を次の要求より先に調べる
		if let Some(job) = self.job.take() {
			// 待機せず次回の確認までハンドルを戻す
			if !job.handle.is_finished() {
				self.job = Some(job);
				return Ok(());
			}
			let folder = &job.batch.0;
			let mut targets = job.targets.iter();
			let mut current = true;
			// 同じフォルダを開いた各面で要求時の世代を確かめる
			for pane in panes.iter().filter(|p| p.tabs[p.current].path == *folder) {
				current &= !pane.pending
					&& pane.request.is_none()
					&& targets
						.next()
						.is_some_and(|t| t.ptr_eq(&Rc::downgrade(&pane.entries)));
			}
			// 対象が変わった場合は古い照合結果を捨てる
			if !current || targets.next().is_some() {
				// 表示中のフォルダだけ最新状態で再試行する
				if paths.contains(&folder.as_path()) {
					self.push(job.batch);
				}
			// 正常に回収できた変更だけを現行の一覧へ渡す
			} else if let Ok(Ok(changes)) = job.handle.join() {
				let mut updated = false;
				// 表示中のペインを順に照合して共通の結果を使う
				for (i, pane) in ui.panes[..ui.layout.count].iter_mut().enumerate() {
					// 列挙に成功している同一フォルダだけを更新する
					if pane.tabs[pane.current].path == *folder && pane.error.is_none() {
						updated |= apply(
							pane,
							&changes,
							job.batch.1.is_none(),
							ui.scanner.limit,
							ui.layout.language,
						)? && i == ui.active;
					}
				}
				// 表示が変わった場合だけステータスを再計算する
				if updated {
					win32::status::sync(ui, true)?;
				}
			}
			return Ok(());
		}
		// 未処理の通知がなければワーカーを起こさない
		let Some(batch) = self.queue.pop_front() else {
			return Ok(());
		};
		let mut targets = Vec::new();
		// 対象パスを表示する全ペインで列挙の状態を確認する
		for pane in panes.iter().filter(|p| p.tabs[p.current].path == batch.0) {
			// 全体更新と部分更新を重ねず通知を次回に回す
			if pane.pending || pane.request.is_some() {
				self.push(batch);
				return Ok(());
			}
			targets.push(Rc::downgrade(&pane.entries));
		}
		let (path, names) = batch.clone();
		let limit = ui.scanner.limit;
		// 起動した照合処理の完了先を記録する
		if let Ok(handle) = std::thread::Builder::new().spawn(move || read(&path, names, limit)) {
			self.job = Some(Job {
				batch,
				targets,
				handle,
			});
		}
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** ワーカーで変更された名前を重複なく照会します。通知欠落時の列挙エラーは呼び出し側へ返します */
//------------------------------------------------------------------------------
fn read(path: &Path, names: Option<Vec<OsString>>, limit: usize) -> io::Result<Changes> {
	// 変更名が欠落している場合だけ一覧全体を読み直す
	let Some(names) = names else {
		return Ok(crate::listing::read_entries(path, limit)?
			.into_iter()
			.map(|e| (e.name.clone(), Some(e)))
			.collect());
	};
	let mut changes = Vec::new();
	let mut seen = std::collections::HashSet::new();
	// 通知された名前ごとに現在の属性を問い合わせる
	for name in names {
		// 同じ名前の再照会と下位階層へのパス解決を避ける
		if !seen.insert(name.clone()) || Path::new(&name).file_name() != Some(name.as_os_str()) {
			continue;
		}
		// 照会に失敗しただけの項目を削除扱いしない
		if let Ok(value) = attribute(&path.join(&name), &name) {
			changes.push((name, value));
		}
	}
	Ok(changes)
}

//------------------------------------------------------------------------------
/** 通知名一件の実際の表記と属性を一度に取得します。大小文字だけの改名でも旧表記は消します。
 * 削除済みなら None、アクセス拒否など判定不能ならエラーを返します
 */
//------------------------------------------------------------------------------
fn attribute(path: &Path, name: &OsString) -> io::Result<Option<Entry>> {
	use std::os::windows::ffi::OsStrExt;
	use windows_sys::Win32::{Foundation::INVALID_HANDLE_VALUE, Storage::FileSystem::*};
	let mut wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
	// 長いドライブパスを拡張構文で照会する
	if wide.len() >= 260 && wide.get(1) == Some(&58) {
		// 拡張構文で使えるよう全コード単位を走査する
		for ch in &mut wide {
			// 区切り文字だけを Windows 形式に直す
			if *ch == 47 {
				*ch = 92;
			}
		}
		wide.splice(..0, [92, 92, 63, 92]);
	}
	let mut data = WIN32_FIND_DATAW::default();
	// SAFETY: 終端付きの絶対パスと書き込み可能な構造体を呼び出し中保持する
	let handle = unsafe { FindFirstFileW(wide.as_ptr(), &mut data) };
	// ハンドルを得られない原因を直ちに取り出す
	if handle == INVALID_HANDLE_VALUE {
		let e = io::Error::last_os_error();
		// 対象の消失を他の照会エラーと分ける
		return if e.kind() == io::ErrorKind::NotFound {
			Ok(None)
		} else {
			Err(e)
		};
	}
	// SAFETY: この呼び出しで取得した検索ハンドルを一度だけ解放する
	unsafe {
		FindClose(handle);
	}
	// 短縮名や大小文字だけが違う旧名を一覧に残さない
	if !name
		.encode_wide()
		.eq(data.cFileName.iter().copied().take_while(|&c| c != 0))
	{
		return Ok(None);
	}
	let is_dir = data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
	let link = data.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
		&& data.dwReserved0 & 0x20000000 != 0;
	let time = data.ftLastWriteTime;
	let ticks = (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
	// FILETIME は 1601 年からの 100ns 単位
	let modified = std::time::UNIX_EPOCH
		.checked_sub(std::time::Duration::from_secs(11_644_473_600))
		.and_then(|epoch| {
			epoch.checked_add(std::time::Duration::new(
				ticks / 10_000_000,
				(ticks % 10_000_000) as u32 * 100,
			))
		});
	Ok(Some(Entry {
		name: name.clone(),
		is_dir: is_dir && !link,
		size: (!is_dir && !link)
			.then_some((u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow)),
		modified,
	}))
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで changes を pane に反映し、変更があれば真を返します。
 * full のときだけ通知にない行も削除し、新着は limit 件の範囲で末尾へ追加します。
 * 新着時は末尾までスクロールします。削除後も残存行の順序と選択を保ち、選択が消えたときは削除位置の行へ移します。
 * language での表示に切り替え、仮想一覧の件数設定に失敗した場合はエラーを返します
 */
//------------------------------------------------------------------------------
fn apply(
	pane: &mut Pane,
	changes: &Changes,
	full: bool,
	limit: usize,
	language: Language,
) -> io::Result<bool> {
	// 差分が空のときは既存行の走査を省く
	if !full && changes.is_empty() {
		return Ok(false);
	}
	let mut lookup: HashMap<_, _> = changes.iter().map(|(n, e)| (n, e)).collect();
	let mut edits = Vec::new();
	let mut removed = std::collections::HashSet::new();
	// 現在の行をたどり属性変更と削除位置を特定する
	for (row, &index) in pane.order.iter().enumerate() {
		let old = &pane.entries[index];
		// 少数の通知では無関係な行の検索コストを抑える
		if !full && changes.len() <= 4 && !changes.iter().any(|(name, _)| *name == old.name) {
			continue;
		}
		match lookup.remove(&old.name) {
			Some(Some(e)) if old != e => edits.push((row, index, e)),
			Some(None) => {
				removed.insert(index);
			}
			None if full => {
				removed.insert(index);
			}
			_ => {}
		}
		// 部分照合で対象が尽きたら残りの走査を省く
		if lookup.is_empty() && !full {
			break;
		}
	}
	let mut added = changes
		.iter()
		.filter(|(n, _)| lookup.contains_key(n))
		.filter_map(|(_, e)| e.as_ref())
		.take(limit.saturating_sub(pane.order.len() - removed.len()))
		.peekable();
	let append = added.peek().is_some();
	// 表示内容に差がなければ再描画を省く
	if edits.is_empty() && !append && removed.is_empty() {
		return Ok(false);
	}
	// 旧行の参照を外す前に、このペインのスクロール位置と削除されたカーソル位置を確定する
	let mut deletion =
		(!removed.is_empty()).then(|| remaining_rows(pane, |i| removed.contains(&i)));
	ROWS.with_borrow_mut(|all| all[pane.key.pane as usize] = None);
	let entries = Rc::make_mut(&mut pane.entries);
	// 変更された項目の属性だけを書き戻す
	for &(_, i, e) in &edits {
		entries[i] = e.clone();
	}
	// 新着がある場合だけ未使用の列挙位置を探す
	if append {
		let mut free = Vec::new();
		// 同時に消える項目は選択の復元で旧名を参照するため、以前から空いた位置だけを再利用する
		if entries.len() > pane.order.len() {
			let mut used = vec![false; entries.len()];
			// 旧表示順に含まれる列挙位置すべてを再利用の対象から外す
			for &i in pane.order.iter() {
				used[i] = true;
			}
			free.extend((0..used.len()).filter(|&i| !used[i]));
		}
		// 削除時には旧表示順を patch に残し、削除後の行順へ新着を追加する
		let next = match &mut deletion {
			Some((order, _)) => order,
			None => Rc::make_mut(&mut pane.order),
		};
		// 通知順を保ち、上限内の新着だけを末尾に加える
		for e in added {
			// 再利用した位置のアイコンは新しい名前で取り直す
			if let Some(i) = free.pop() {
				entries[i] = e.clone();
				win32::file_icons::forget(pane.key, i);
				next.push(i);
			} else {
				next.push(entries.len());
				entries.push(e.clone());
			}
		}
	}
	register(pane, language);
	// 件数が変わらない改名通知でも、削除した行の選択とフォーカスを復元する
	if let Some((order, position)) = deletion {
		patch(
			pane,
			Rc::clone(&pane.entries),
			order.into(),
			Position::Deleted(position),
			language,
		)?;
		if append {
			super::show_last(pane);
		}
		return Ok(true);
	}
	// 行が増えたときだけ仮想一覧に新件数を知らせる
	if append {
		// SAFETY: 自スレッドの仮想一覧へ登録済みの新件数だけを渡す
		win32::frame::check(unsafe {
			SendMessageW(
				pane.list,
				cc::LVM_SETITEMCOUNT,
				pane.order.len(),
				(cc::LVSICF_NOSCROLL | cc::LVSICF_NOINVALIDATEALL) as isize,
			)
		} as i32)?;
		super::show_last(pane);
	}
	// 影響を受けた既存行に再描画を限定する
	for (row, _, _) in edits {
		// SAFETY: 追加や属性更新で位置が変わっていない既存行だけを再描画する
		unsafe {
			SendMessageW(pane.list, cc::LVM_REDRAWITEMS, row, row as isize);
		}
	}
	Ok(true)
}

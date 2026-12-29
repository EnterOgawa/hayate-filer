//------------------------------------------------------------------------------
/*!
 * - ファイル: newer.rs
 * - 概要: 同期先の方が新しいファイルの確認とスキップ選択を扱います
 * - バージョン: 01.01.00
 * - 作成日: 2026/12/21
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

use super::{DIFF, Dialog, Frame, Labels, Preview, STATUS, frame, place, w, wide, wm};
use std::{
	collections::HashSet,
	io,
	path::Path,
	time::{Duration, UNIX_EPOCH},
};

pub(super) const LIST: usize = 2430;
pub(super) const SKIP_ALL: usize = 2431;
pub(super) const OVERWRITE_ALL: usize = 2432;
const HINT: usize = 2433;

/// 同期先が新しいファイルの選択と計画の対応です
pub(super) struct Row {
	/// ペア番号とその中の差分番号です
	pub(super) key: (usize, usize),
	/// 両側の更新日時と同期先の絶対パスです
	text: Vec<u16>,
}

impl Row {
	//------------------------------------------------------------------------------
	/** 比較ワーカーで差分 key の更新日時 times と同期先 path を言語 t で整形し、画面用の行を返します */
	//------------------------------------------------------------------------------
	pub(super) fn new(key: (usize, usize), times: (u64, u64), path: &Path, t: &Labels) -> Self {
		let (a, b) = times;
		let fine = a / 10_000_000 == b / 10_000_000;
		let text = wide(&format!(
			"  {} {}   →   {} {}      {}",
			t.sync_source,
			local_time(a, fine),
			t.sync_target,
			local_time(b, fine),
			path.display()
		));
		Self { key, text }
	}
}

//------------------------------------------------------------------------------
/** FILETIME 値 ticks を現地時刻にし、fine なら秒未満も示します。変換範囲外では元の値を表示します */
//------------------------------------------------------------------------------
pub(super) fn local_time(ticks: u64, fine: bool) -> String {
	const EPOCH: u64 = 116_444_736_000_000_000;
	let delta = ticks.abs_diff(EPOCH);
	let duration = Duration::new(delta / 10_000_000, (delta % 10_000_000) as u32 * 100);
	let time = if ticks >= EPOCH {
		UNIX_EPOCH.checked_add(duration)
	} else {
		UNIX_EPOCH.checked_sub(duration)
	};
	let date = super::super::timestamp(time);
	// 同じ秒に更新された場合も新旧の差を読み取れるようにする
	if date.is_empty() {
		format!("FILETIME {ticks}")
	} else if fine {
		format!("{date}.{:07}", ticks % 10_000_000)
	} else {
		date
	}
}

impl Preview {
	//------------------------------------------------------------------------------
	/** 確認画面と状態欄に使う件数を言語 t で返します。skipped は選択済みの更新件数に限ります */
	//------------------------------------------------------------------------------
	pub(super) fn summary(&self, t: &Labels, skipped: usize) -> String {
		let [add, update, delete] = self.counts;
		let mut text = format!(
			"{} {}     {} {}     {} {}",
			t.workset_add,
			add,
			t.workset_update,
			update - skipped,
			t.favorite_delete,
			delete
		);
		// 上書きする新しいファイルの件数は更新内訳として示す
		if !self.newer.is_empty() {
			text.push_str(&format!(
				"\r\n{} {}     {} {}",
				t.sync_newer_overwrite,
				self.newer.len() - skipped,
				t.sync_skipped,
				skipped
			));
		}
		text
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで親 frame に言語 t の確認欄を幅 width、下端 bottom、単位 u から配置します。失敗時は親とともに破棄します */
//------------------------------------------------------------------------------
pub(super) fn create(frame: &Frame, t: &Labels, width: i32, bottom: i32, u: i32) -> io::Result<()> {
	let y = bottom - 5 * u - (bottom - 9 * u - u / 2) / 2;
	let right = width + u;
	let list = frame::child(
		frame,
		w!("LISTBOX"),
		"",
		wm::WS_TABSTOP
			| wm::WS_BORDER
			| wm::WS_VSCROLL
			| wm::WS_HSCROLL
			| (wm::LBS_MULTIPLESEL | wm::LBS_NOTIFY | wm::LBS_NOINTEGRALHEIGHT) as u32,
		LIST,
	)?;
	place(list, u, y + 3 * u, width, bottom - 8 * u - y)?;
	let hint = frame::child(frame, w!("STATIC"), t.sync_newer_hint, 0, HINT)?;
	place(hint, u, y + u / 2, width - 22 * u, 2 * u)?;
	// 初回比較が終わるまでは一覧用の場所も差分表示に使う
	for (id, text, x) in [
		(SKIP_ALL, t.sync_skip_all, right - 21 * u),
		(OVERWRITE_ALL, t.sync_overwrite_all, right - 10 * u),
	] {
		let button = frame::child(frame, w!("BUTTON"), text, wm::WS_TABSTOP, id)?;
		place(button, x, y + u / 2, 10 * u, 2 * u)?;
		// SAFETY: 表示前の親に属する作成済みのボタンです
		unsafe {
			wm::ShowWindow(button, wm::SW_HIDE);
		}
	}
	// SAFETY: いずれもこのスレッドが所有する子で、固定行高を指定します
	unsafe {
		wm::ShowWindow(hint, wm::SW_HIDE);
		wm::ShowWindow(list, wm::SW_HIDE);
		wm::SendMessageW(list, wm::LB_SETITEMHEIGHT, 0, (u + 6) as isize);
	}
	Ok(())
}

impl Dialog {
	//------------------------------------------------------------------------------
	/** UI スレッドで rows を差分欄の下半分に表示し、初期状態で全件を保護します。登録失敗時は同期を許可しません */
	//------------------------------------------------------------------------------
	pub(super) fn show_newer(&self, rows: &[Row]) -> io::Result<()> {
		let list = self.child(LIST);
		let (width, height) = self.diff_size;
		let u = self.frame.px.max(12);
		let visible = !rows.is_empty();
		// SAFETY: 画面が所有する子のみ操作し、各文字列は同期呼び出し中有効です
		unsafe {
			wm::ShowWindow(list, wm::SW_HIDE);
			wm::SendMessageW(list, wm::LB_RESETCONTENT, 0, 0);
			let mut extent = 0;
			// 一部だけ登録された一覧で上書き判断が行われることを防ぐ
			for (i, row) in rows.iter().enumerate() {
				extent = extent.max(row.text.len() * u as usize);
				if wm::SendMessageW(list, wm::LB_ADDSTRING, 0, row.text.as_ptr() as isize)
					!= i as isize
				{
					return Err(io::ErrorKind::OutOfMemory.into());
				}
			}
			wm::SendMessageW(list, wm::LB_SETHORIZONTALEXTENT, extent, 0);
			// スキップを明示的に解除された行だけ上書きする
			if visible {
				self.select_newer(true)?;
			}
			for id in [HINT, SKIP_ALL, OVERWRITE_ALL, LIST] {
				wm::ShowWindow(
					self.child(id),
					if visible { wm::SW_SHOWNA } else { wm::SW_HIDE },
				);
			}
		}
		let rows_height = if visible { height - height / 2 } else { height };
		place(
			self.child(super::table::LIST),
			u,
			4 * u + u / 2,
			width,
			rows_height,
		)?;
		place(self.child(DIFF), u, 4 * u + u / 2, width, rows_height)
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで全行の選択を skip に揃えます。失敗時は実行せずエラーを返します */
	//------------------------------------------------------------------------------
	pub(super) fn select_newer(&self, skip: bool) -> io::Result<()> {
		// SAFETY: 複数選択リストの全行を表す -1 を渡します
		if unsafe { wm::SendMessageW(self.child(LIST), wm::LB_SETSEL, skip as usize, -1) } < 0 {
			return Err(io::ErrorKind::InvalidData.into());
		}
		self.update_summary()
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで選択件数を表示に反映し、件数が計画外なら実行候補を無効にするため失敗を返します */
	//------------------------------------------------------------------------------
	pub(super) fn update_summary(&self) -> io::Result<()> {
		// 表示準備中は比較結果を受け取る処理で初期件数を設定する
		if let Some(p) = &self.preview {
			self.redraw_table();
			self.set(STATUS, p.summary(self.t, self.selection_count(p)?));
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで計画 p と行数を照合し、選択件数を返します。不整合時は失敗します */
	//------------------------------------------------------------------------------
	fn selection_count(&self, p: &Preview) -> io::Result<usize> {
		let list = self.child(LIST);
		// SAFETY: 同じ画面のリストから同期的に件数だけを取得します
		unsafe {
			let n = wm::SendMessageW(list, wm::LB_GETSELCOUNT, 0, 0) as usize;
			if n > p.newer.len()
				|| wm::SendMessageW(list, wm::LB_GETCOUNT, 0, 0) as usize != p.newer.len()
			{
				return Err(io::ErrorKind::InvalidData.into());
			}
			Ok(n)
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで計画 p の選択行をペアと差分の番号に変換します。取得漏れや重複があれば実行を拒否します */
	//------------------------------------------------------------------------------
	pub(super) fn skipped_rows(&self, p: &Preview) -> io::Result<HashSet<(usize, usize)>> {
		let n = self.selection_count(p)?;
		let mut rows = vec![0i32; n];
		// SAFETY: 選択番号を受け取る i32 配列は n 件あり、同期呼び出しが終わるまで有効です
		if n > 0
			&& unsafe {
				wm::SendMessageW(
					self.child(LIST),
					wm::LB_GETSELITEMS,
					n,
					rows.as_mut_ptr() as isize,
				)
			} != n as isize
		{
			return Err(io::ErrorKind::InvalidData.into());
		}
		let skip = rows
			.into_iter()
			.filter_map(|i| p.newer.get(i as usize).map(|r| r.key))
			.collect::<HashSet<_>>();
		// 行番号の範囲外や重複を暗黙の上書きにしない
		if skip.len() != n {
			return Err(io::ErrorKind::InvalidData.into());
		}
		Ok(skip)
	}
}

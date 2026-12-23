//------------------------------------------------------------------------------
/*!
 * - ファイル: dialog.rs
 * - 概要: 一括リネームの条件、行ごとの選択、変更前後を表示します。
 * - バージョン: 01.00.01
 * - 作成日: 2026/12/20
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
	Pair,
	preview::{Item, Options, Plan, Status, Worker},
};
use crate::{
	language::Labels,
	win32::{
		Screen,
		frame::check,
		theme, wide,
		workset_dialog::{Modal, with_modal},
	},
};
use std::{
	io,
	sync::{Arc, atomic::Ordering, mpsc::TryRecvError},
};
use windows_sys::{
	Win32::{
		Foundation::HWND,
		UI::{Controls as cc, Input::KeyboardAndMouse as kb, Shell, WindowsAndMessaging as wm},
	},
	core::w,
};

const LIST: usize = 301;
const MODE: usize = 302;
const ALL: usize = 315;
const NONE: usize = 316;
const TICK: usize = 317;
thread_local! {
	/// 一括選択で数万件の通知が来ても、次の入力確認では一度だけ状態を読み直します。
	static DIRTY: std::cell::Cell<bool> = const {std::cell::Cell::new(false)};
}

/// 画面が所有するコントロールです。親が閉じるまで同じ UI スレッドだけで使います。
struct Controls {
	/// 方式です。
	mode: HWND,
	/// 文字列と数値の入力欄です。
	fields: [HWND; 5],
	/// 方式で切り替わる項目名です。
	labels: [HWND; 2],
	/// 大文字と小文字の区別です。
	case: HWND,
	/// 拡張子を含める指定です。
	extension: HWND,
	/// 入力例と説明です。
	hint: HWND,
	/// 変更前後の一覧です。
	list: HWND,
	/// 対象とエラーの件数です。
	status: HWND,
	/// 実行ボタンです。
	ok: HWND,
	/// 取消ボタンです。
	cancel: HWND,
}

//------------------------------------------------------------------------------
/** 親画面と同じフォント・配色で条件と結果を配置します。失敗時の子の解放は親に任せます。 */
//------------------------------------------------------------------------------
fn controls(modal: &Modal<'_>, t: &Labels, items: &[Item]) -> io::Result<Controls> {
	let label = |text: &str, x, y, w| modal.place(w!("STATIC"), text, 0, 0, (x, y, w, 18));
	let button =
		|id, text, x, y, w| modal.place(w!("BUTTON"), text, wm::WS_TABSTOP, id, (x, y, w, 25));
	let edit = |id, text, x, y, w| {
		modal.place(
			w!("EDIT"),
			text,
			wm::WS_TABSTOP | wm::WS_BORDER | wm::ES_AUTOHSCROLL as u32,
			id,
			(x, y, w, 19),
		)
	};
	let toggle = |id, text, x, w| {
		modal.place(
			w!("BUTTON"),
			text,
			wm::WS_TABSTOP | wm::BS_AUTOCHECKBOX as u32,
			id,
			(x, 13, w, 20),
		)
	};
	label(t.batch_method, 12, 16, 88)?;
	let mode = modal.place(
		w!("COMBOBOX"),
		"",
		wm::WS_TABSTOP | wm::CBS_DROPDOWNLIST as u32 | wm::WS_VSCROLL,
		MODE,
		(102, 11, 238, 330),
	)?;
	// SAFETY: 同じ画面に生成した選択欄へ、終端付きのラベルを同期的に複製する。
	unsafe {
		// 表示順の番号を各変換規則に対応させるため、言語別の全方式を順に追加する。
		for name in t.batch_modes.split('|') {
			check(i32::from(
				wm::SendMessageW(mode, wm::CB_ADDSTRING, 0, wide(name).as_ptr() as isize) >= 0,
			))?;
		}
		wm::SendMessageW(mode, wm::CB_SETCURSEL, 0, 0);
	}
	let case = toggle(303, t.batch_case, 363, 170)?;
	let extension = toggle(304, t.batch_include, 543, 223)?;
	let labels = [
		label(t.batch_prefix, 12, 49, 88)?,
		label(t.batch_suffix, 406, 49, 95)?,
	];
	let fields = [
		edit(305, "", 102, 46, 285)?,
		edit(306, "", 502, 46, 266)?,
		edit(307, "1", 102, 79, 85)?,
		edit(308, "3", 270, 79, 65)?,
		edit(309, "1", 414, 79, 70)?,
	];
	label(t.batch_start, 12, 82, 88)?;
	label(t.batch_digits, 210, 82, 58)?;
	label(t.batch_step, 350, 82, 62)?;
	button(ALL, t.batch_all, 542, 76, 110)?;
	button(NONE, t.batch_none, 658, 76, 110)?;
	let hint = label(t.batch_hint, 12, 112, 756)?;
	let list = modal.place(
		cc::WC_LISTVIEWW,
		"",
		wm::WS_TABSTOP
			| wm::WS_BORDER
			| cc::LVS_REPORT
			| cc::LVS_SHOWSELALWAYS
			| cc::LVS_NOSORTHEADER,
		LIST,
		(12, 134, 756, 310),
	)?;
	let status = label(t.batch_pending, 12, 464, 523)?;
	let ok = button(1, t.sync_execute, 544, 457, 106)?;
	let cancel = button(2, t.key_cancel, 660, 457, 108)?;
	let styles = cc::LVS_EX_FULLROWSELECT
		| cc::LVS_EX_CHECKBOXES
		| cc::LVS_EX_DOUBLEBUFFER
		| cc::LVS_EX_GRIDLINES
		| cc::LVS_EX_LABELTIP;
	// SAFETY: 一覧はまだ非表示。文字列、列、行構造体は同期呼び出しから戻るまで有効。
	unsafe {
		kb::EnableWindow(ok, 0);
		wm::SendMessageW(
			list,
			cc::LVM_SETEXTENDEDLISTVIEWSTYLE,
			styles as usize,
			styles as isize,
		);
		// 元の名前、変更後の名前、状態を同じ行で比較できるように列を設ける。
		for (i, (name, width)) in [
			(t.batch_before, 305),
			(t.batch_after, 301),
			(t.batch_state, 122),
		]
		.into_iter()
		.enumerate()
		{
			let mut text = wide(name);
			let column = cc::LVCOLUMNW {
				mask: cc::LVCF_WIDTH | cc::LVCF_TEXT,
				cx: width * modal.units / 12,
				pszText: text.as_mut_ptr(),
				..Default::default()
			};
			check(i32::from(
				wm::SendMessageW(list, cc::LVM_INSERTCOLUMNW, i, &raw const column as isize) >= 0,
			))?;
		}
		wm::SendMessageW(list, cc::LVM_SETITEMCOUNT, items.len(), 0);
		// 操作開始時の表示順を保ち、全行の旧名を一覧に固定する。
		for (i, item) in items.iter().enumerate() {
			let mut text = wide(&item.name.to_string_lossy());
			let row = cc::LVITEMW {
				mask: cc::LVIF_TEXT,
				iItem: i as i32,
				pszText: text.as_mut_ptr(),
				..Default::default()
			};
			check(i32::from(
				wm::SendMessageW(list, cc::LVM_INSERTITEMW, 0, &raw const row as isize) >= 0,
			))?;
		}
		set_all(list, true);
		check(Shell::SetWindowSubclass(
			modal.handle,
			Some(notify),
			LIST,
			list as usize,
		))?;
		check(i32::from(wm::SetTimer(modal.handle, TICK, 80, None) != 0))?;
	}
	Ok(Controls {
		mode,
		fields,
		labels,
		case,
		extension,
		hint,
		list,
		status,
		ok,
		cancel,
	})
}

//------------------------------------------------------------------------------
/** UI スレッド上で一覧のチェックだけを一括設定します。 */
//------------------------------------------------------------------------------
fn set_all(list: HWND, value: bool) {
	let state = cc::LVITEMW {
		stateMask: cc::LVIS_STATEIMAGEMASK,
		// 標準のチェック画像の番号で選択と解除を区別する。
		state: if value { 2 << 12 } else { 1 << 12 },
		..Default::default()
	};
	// SAFETY: すべての行に対する指定で、同期送信中だけ状態を貸す。
	unsafe {
		wm::SendMessageW(
			list,
			cc::LVM_SETITEMSTATE,
			usize::MAX,
			&raw const state as isize,
		);
	}
}

//------------------------------------------------------------------------------
/**
 * チェック状態の変更を親へ通知し、競合と不正な行を色で示します。
 * # Safety
 * 一覧を所有する親の UI スレッドで、通知中のみ OS の構造体を参照します。
 */
//------------------------------------------------------------------------------
unsafe extern "system" fn notify(
	hwnd: HWND,
	msg: u32,
	wp: usize,
	lp: isize,
	_id: usize,
	list: usize,
) -> isize {
	// SAFETY: 送信元の一覧と通知番号を確認してから対応する型を同期参照する。
	unsafe {
		// この一覧からの有効な通知だけを型別に処理する。
		if msg == wm::WM_NOTIFY
			&& wp == LIST
			&& lp != 0
			&& (*(lp as *const cc::NMHDR)).hwndFrom as usize == list
		{
			match (*(lp as *const cc::NMHDR)).code {
				cc::LVN_ITEMCHANGED => {
					let event = &*(lp as *const cc::NMLISTVIEW);
					// 行選択だけの変更を除き、チェックが変わった場合に再計算を求める。
					if (event.uNewState ^ event.uOldState) & cc::LVIS_STATEIMAGEMASK != 0 {
						DIRTY.set(true);
					}
				}
				cc::NM_CUSTOMDRAW => {
					let draw = &mut *(lp as *mut cc::NMLVCUSTOMDRAW);
					// 描画開始時に各行の通知を要求し、エラーのある行を判別できるようにする。
					if draw.nmcd.dwDrawStage == cc::CDDS_PREPAINT {
						return cc::CDRF_NOTIFYITEMDRAW as isize;
					}
					// 競合や無効な名前を含む行だけを警告色で描く。
					if draw.nmcd.dwDrawStage == cc::CDDS_ITEMPREPAINT && draw.nmcd.lItemlParam == 1
					{
						// 通常と暗色の各背景で警告の文字を読み取れる色に切り替える。
						draw.clrText = if theme::dark() { 0x9999ff } else { 0x2020ba };
						return cc::CDRF_NEWFONT as isize;
					}
				}
				_ => {}
			}
		}
		Shell::DefSubclassProc(hwnd, msg, wp, lp)
	}
}

//------------------------------------------------------------------------------
/** 所有する入力欄から UTF-16 を読み取り、読み取り失敗時は実行を中止します。 */
//------------------------------------------------------------------------------
fn read(field: HWND) -> io::Result<String> {
	// SAFETY: 文字数を確認して終端を含むバッファを同期呼び出しに貸す。
	unsafe {
		let n = wm::GetWindowTextLengthW(field);
		let mut buf = vec![0; n as usize + 1];
		// 取得した長さが異なるときは不完全な変換条件で改名を開始しない。
		if wm::GetWindowTextW(field, buf.as_mut_ptr(), n + 1) != n {
			return Err(io::Error::last_os_error());
		}
		String::from_utf16(&buf[..n as usize]).map_err(io::Error::other)
	}
}

//------------------------------------------------------------------------------
/** 画面のラベルや編集欄に指定文字列を設定します。 */
//------------------------------------------------------------------------------
fn text(hwnd: HWND, value: &str) -> io::Result<()> {
	// SAFETY: コントロールが文字列を同期的に複製する。
	check(unsafe { wm::SetWindowTextW(hwnd, wide(value).as_ptr()) })
}

//------------------------------------------------------------------------------
/** モードに応じて入力の意味を切り替え、他の方式の置換条件を流用しません。 */
//------------------------------------------------------------------------------
fn configure(c: &Controls, t: &Labels, mode: usize) -> io::Result<()> {
	let (first, second) = match mode {
		1 | 2 => (t.batch_find, t.batch_replace),
		4 => (t.batch_left, t.batch_right),
		12 => (t.batch_ext, ""),
		_ => (t.batch_prefix, t.batch_suffix),
	};
	text(c.labels[0], first)?;
	text(c.labels[1], second)?;
	text(
		c.hint,
		match mode {
			2 => t.batch_regex,
			5..=7 => t.batch_date,
			12 => t.batch_ext_hint,
			_ => t.batch_hint,
		},
	)?;
	text(c.fields[0], "")?;
	// 日付方式だけは元の名前との区切りを初期値にする。
	text(c.fields[1], if (5..=7).contains(&mode) { "_" } else { "" })?;
	// SAFETY: 画面の生存中だけ子の有効状態を設定する。
	unsafe {
		// 全入力欄を調べ、選択した規則で使う欄だけを編集可能にする。
		for (i, &field) in c.fields.iter().enumerate() {
			let enabled = match i {
				0 => !matches!(mode, 8..=11),
				1 => !matches!(mode, 8..=12),
				_ => matches!(mode, 0 | 13),
			};
			kb::EnableWindow(field, enabled.into());
		}
		kb::EnableWindow(c.case, matches!(mode, 1 | 2).into());
		kb::EnableWindow(c.extension, (!matches!(mode, 5..=7 | 12)).into());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** チェックを全行から読み、今回の変換対象を確定します。 */
//------------------------------------------------------------------------------
fn checked(list: HWND, count: usize) -> Arc<Vec<bool>> {
	Arc::new(
		(0..count)
			.map(|i| {
				// SAFETY: 所有する一覧へ整数の状態マスクだけを渡す。
				unsafe {
					wm::SendMessageW(
						list,
						cc::LVM_GETITEMSTATE,
						i,
						cc::LVIS_STATEIMAGEMASK as isize,
					) == 2 << 12
				}
			})
			.collect(),
	)
}

//------------------------------------------------------------------------------
/** 編集中の条件を取得します。画面の未確定文字は変換先として実行しません。 */
//------------------------------------------------------------------------------
fn options(c: &Controls, mode: usize, checked: Arc<Vec<bool>>) -> io::Result<Options> {
	let [a, b, start, width, step] = c.fields;
	// SAFETY: 自画面のチェックボックスから値だけを取得する。
	let on = |h| unsafe { wm::SendMessageW(h, wm::BM_GETCHECK, 0, 0) == 1 };
	Ok(Options {
		mode,
		fields: [read(a)?, read(b)?, read(start)?, read(width)?, read(step)?],
		case: on(c.case),
		extension: !matches!(mode, 5..=7 | 12) && on(c.extension),
		checked,
	})
}

//------------------------------------------------------------------------------
/** 同一条件の変換結果だけを表示し、重複や無効な名前がある間は確定できなくします。 */
//------------------------------------------------------------------------------
fn render(c: &Controls, t: &Labels, plan: &Plan, previous: &[(String, Status)]) -> io::Result<()> {
	// 現在の計画を行ごとに前回表示と照合し、変更箇所に絞って描画する。
	for (i, (name, state)) in plan.rows.iter().enumerate() {
		let old = previous.get(i);
		// 名前と状態の両方が同じ行では一覧の更新を省く。
		if old == Some(&plan.rows[i]) {
			continue;
		}
		let label = match state {
			Status::Ready => t.batch_change,
			Status::Conflict => t.batch_conflict,
			Status::Invalid => t.batch_invalid,
			Status::Skip => t.batch_excluded,
			Status::Same => t.batch_same,
		};
		// 変更後の名前と状態欄を個別に比較して表示する。
		for (column, value) in [(1, name.as_str()), (2, label)] {
			// 他の列だけが変わったときに同じ文字列を送り直さない。
			if let Some((old_name, old_state)) = old
				&& ((column == 1 && old_name == name) || (column == 2 && old_state == state))
			{
				continue;
			}
			let mut value = wide(value);
			let item = cc::LVITEMW {
				mask: cc::LVIF_TEXT,
				iItem: i as i32,
				iSubItem: column,
				pszText: value.as_mut_ptr(),
				..Default::default()
			};
			check(
				// SAFETY: 同期送信中は item と終端付き UTF-16 を保持し、一覧が文字列を複製する。
				unsafe { wm::SendMessageW(c.list, cc::LVM_SETITEMW, 0, &raw const item as isize) }
					as i32,
			)?;
		}
		// 状態が変わらなければ警告色を決める情報は前回の値を保つ。
		if old.is_some_and(|(_, old_state)| old_state == state) {
			continue;
		}
		let item = cc::LVITEMW {
			mask: cc::LVIF_PARAM,
			iItem: i as i32,
			lParam: matches!(state, Status::Invalid | Status::Conflict) as isize,
			..Default::default()
		};
		check(
			// SAFETY: 同期送信中は item を保持し、一覧にはエラーフラグだけを値で保存する。
			unsafe { wm::SendMessageW(c.list, cc::LVM_SETITEMW, 0, &raw const item as isize) }
				as i32,
		)?;
	}
	let summary = format!(
		"{}  {}    /    {}  {}",
		t.batch_change,
		plan.pairs.len(),
		t.batch_errors,
		plan.errors
	);
	text(
		c.status,
		// 規則を解釈できないときは件数よりも入力条件の修正を促す。
		if plan.bad_rule {
			t.batch_rule_error
		} else {
			&summary
		},
	)?;
	// SAFETY: 現在表示している画面の実行ボタンにだけ適用する。
	unsafe {
		kb::EnableWindow(c.ok, (plan.errors == 0 && !plan.pairs.is_empty()).into());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 表示順を固定して条件を受け付けます。取り消しと閉じる操作では変更を返しません。
 * 読み取り・計算・表示の失敗や古い世代の結果からは実行要求を作りません。
 */
//------------------------------------------------------------------------------
pub(super) fn show(
	ui: &Screen,
	items: &[Item],
	worker: io::Result<Worker>,
) -> io::Result<Option<Vec<Pair>>> {
	let worker = worker?;
	let t = ui.layout.language.labels();
	with_modal(ui, t.batch_title, (780, 494), |modal| {
		let c = controls(modal, t, items)?;
		let mut selection = checked(c.list, items.len());
		let mut prev: Option<Options> = None;
		let mut plan: Option<Plan> = None;
		let mut action = 0;
		DIRTY.set(false);
		let mut displayed = Vec::new();
		modal.show(c.mode);
		// 取消か有効な計画の確定まで、入力の変更と計算の完了を交互に調べる。
		loop {
			// 閉じる操作で表示中の候補を適用しない。
			if action == 2 {
				return Ok(None);
			}
			// 一括操作後はチェック一覧を再取得するよう印を付ける。
			if matches!(action, ALL | NONE) {
				set_all(c.list, action == ALL);
				DIRTY.set(true);
			}
			// 確定操作では変更通知の有無にかかわらず最新の選択を照合する。
			if DIRTY.replace(false) || action == 1 {
				selection = checked(c.list, items.len());
			}
			// SAFETY: 画面が所有するコンボボックスに選択番号だけを問い合わせる。
			let mode = unsafe { wm::SendMessageW(c.mode, wm::CB_GETCURSEL, 0, 0) } as usize;
			// 初回と方式を変えたときだけ入力欄の役割と初期値を切り替える。
			if prev.as_ref().is_none_or(|o| o.mode != mode) {
				configure(&c, t, mode)?;
			}
			let current = options(&c, mode, Arc::clone(&selection))?;
			// 条件が変わったら古い計画を破棄し、新しい結果を表示するまで実行を禁止する。
			if prev.as_ref() != Some(&current) {
				plan = None;
				// SAFETY: 新しい結果を表示し終わるまで実行を許可しない。
				unsafe {
					kb::EnableWindow(c.ok, 0);
				}
				text(c.status, t.batch_pending)?;
				let id = worker.generation.fetch_add(1, Ordering::Relaxed) + 1;
				worker
					.send
					.send((id, current.clone()))
					.map_err(|_| io::ErrorKind::BrokenPipe)?;
				prev = Some(current);
			// 現在の入力と一致し、エラーがなく改名対象が残る計画だけを確定する。
			} else if action == 1
				&& let Some(p) = plan.take()
				&& p.errors == 0
				&& !p.pairs.is_empty()
			{
				return Ok(Some(p.pairs));
			}
			// 届いている結果を待たずに回収し、最新の世代だけを表示する。
			loop {
				match worker.receive.try_recv() {
					Ok((id, mut result)) if id == worker.generation.load(Ordering::Relaxed) => {
						render(&c, t, &result, &displayed)?;
						displayed = std::mem::take(&mut result.rows);
						plan = Some(result);
					}
					Ok(_) => continue,
					Err(TryRecvError::Empty) => break,
					Err(TryRecvError::Disconnected) => return Err(io::ErrorKind::BrokenPipe.into()),
				}
			}
			action =
				modal.next_filtered(c.cancel, &c.fields, Some(c.mode), &[ALL, NONE], |msg| {
					// 親画面に届いた再計算のきっかけだけを拾う。
					if msg.hwnd == modal.handle {
						// 方式が変わったらタイマーを待たずに条件を読み直す。
						if msg.message == crate::win32::frame::COMMAND
							&& msg.wParam == MODE | ((wm::CBN_SELCHANGE as usize) << 16)
						{
							return Some(TICK);
						}
						// プレビュー用タイマーだけを受信結果の確認に使う。
						if msg.message == wm::WM_TIMER && msg.wParam == TICK {
							return Some(TICK);
						}
					}
					None
				})?;
		}
	})
}

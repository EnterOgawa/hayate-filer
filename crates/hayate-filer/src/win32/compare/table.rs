//------------------------------------------------------------------------------
/*!
 * - ファイル: table.rs
 * - 概要: 比較結果を仮想一覧に表示し、差分行の着色と選択を処理します。
 * - バージョン: 01.03.01
 * - 作成日: 2026/12/18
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

use super::super::theme;
use super::{
	Labels,
	data::Status,
	frame,
	report::{Kind, Report, Row},
	wide,
};
use std::{cell::RefCell, io, rc::Rc};
use windows_sys::Win32::{
	Foundation::HWND,
	Graphics::Gdi as gdi,
	UI::{Controls as cc, Shell, WindowsAndMessaging as wm},
};

/// 仮想一覧の通知番号です。
pub(super) const LIST: usize = 1400;
/// 選択変更後に詳細表示を同期します。
pub(super) const DETAIL: u32 = wm::WM_APP + 82;

// 差分行の背景色。順に通常表示とダークモードの COLORREF
const LEFT_BACKGROUND: [u32; 2] = [0xe1e1ff, 0x2e2849];
const RIGHT_BACKGROUND: [u32; 2] = [0xe3f6dc, 0x2a3d29];
const ERROR_BACKGROUND: [u32; 2] = [0xe6ddee, 0x482c3b];
// 差分行の文字色。順に通常表示とダークモードの COLORREF
const DIFF_TEXT: [u32; 2] = [0x262626, theme::TEXT];
/// 変更行の背景色。通常表示、ダークモードの順で、行内の差分描画でも使用します。
pub(super) const CHANGED_BACKGROUND: [u32; 2] = [0xcaf2ff, 0x293b48];

/// 表示する元行番号と差分ブロックの開始位置です。
pub(super) struct Table {
	/// 仮想一覧の全行を保持します。
	pub report: Rc<Report>,
	/// フィルター適用後の一覧順です。
	pub indices: Vec<usize>,
	/// F7 / F8 の移動先です。
	pub targets: Vec<usize>,
	/// 表示中の一覧にだけ有効なツリーの対応表です。
	pub branches: super::tree::Branches,
}

impl Table {
	//------------------------------------------------------------------------------
	/** 絞り込み後も元の行番号と差分ブロックの境界を保持します。 */
	//------------------------------------------------------------------------------
	pub fn new(report: Rc<Report>, only: bool) -> Self {
		let mut indices = Vec::new();
		let mut targets = Vec::new();
		let mut same = true;
		// 絞り込み後の行番号と元の比較結果との対応を作る。
		for (i, r) in report.rows.iter().enumerate() {
			let changed = r.state != Status::Same;
			// テキストは連続する差分の先頭、他の形式では差分ごとに移動先を作る。
			if changed && (same || report.kind != Kind::Text) {
				targets.push(indices.len())
			}
			// 差分のみの表示では一致行を一覧の行数に含めない。
			if changed || !only {
				indices.push(i)
			}
			same = !changed;
		}
		Self {
			branches: super::tree::Branches::new(&report, &indices),
			report,
			indices,
			targets,
		}
	}

	//------------------------------------------------------------------------------
	/** 画面上の行番号から比較行を返します。未選択や古い通知には None を返します。 */
	//------------------------------------------------------------------------------
	pub fn row(&self, index: usize) -> Option<&Row> {
		self.report.rows.get(*self.indices.get(index)?)
	}
}

thread_local! {
	/// 同期通知は読み取り専用の行だけを参照し、画面の可変参照を保持しません。
	static DISPLAY:RefCell<Option<(HWND,Rc<Table>)>>=const{ RefCell::new(None) };
}

//------------------------------------------------------------------------------
/** UI スレッドで一覧の全行を交換します。破棄時には参照を残しません。 */
//------------------------------------------------------------------------------
pub(super) fn publish(list: HWND, table: Option<Rc<Table>>) {
	let count = table.as_ref().map_or(0, |t| t.indices.len());
	// SAFETY: UI 所有の仮想一覧へ件数だけを伝え、同期描画前に参照先を交換する。
	unsafe {
		wm::SendMessageW(list, cc::LVM_SETITEMCOUNT, 0, 0);
		DISPLAY.with(|d| d.replace(table.map(|t| (list, t))));
		wm::SendMessageW(list, cc::LVM_SETITEMCOUNT, count, 0);
		gdi::InvalidateRect(list, std::ptr::null(), 0);
	}
}

//------------------------------------------------------------------------------
/** 同期描画用の列と通知手順を初期化します。失敗時は所有者とともに破棄します。 */
//------------------------------------------------------------------------------
pub(super) fn init(parent: HWND, list: HWND) -> io::Result<()> {
	let styles = cc::LVS_EX_FULLROWSELECT
		| cc::LVS_EX_DOUBLEBUFFER
		| cc::LVS_EX_GRIDLINES
		| cc::LVS_EX_LABELTIP;
	// SAFETY: 同一 UI スレッドで通知元ハンドルだけを登録し、列定義は同期送信中だけ貸す。
	unsafe {
		frame::check(Shell::SetWindowSubclass(
			parent,
			Some(notify),
			1,
			list as usize,
		))?;
		wm::SendMessageW(
			list,
			cc::LVM_SETEXTENDEDLISTVIEWSTYLE,
			styles as usize,
			styles as isize,
		);
		// 挿入時から文字列列として登録し、後から変更する見出しも表示させる。
		for i in 0..5 {
			let mut title = wide(" ");
			let column = cc::LVCOLUMNW {
				mask: cc::LVCF_FMT | cc::LVCF_WIDTH | cc::LVCF_TEXT,
				pszText: title.as_mut_ptr(),
				cx: 100,
				// 左右の内容を分ける判定列だけを中央揃えにする。
				fmt: if i == 2 {
					cc::LVCFMT_CENTER
				} else {
					cc::LVCFMT_LEFT
				},
				..Default::default()
			};
			frame::check(i32::from(
				wm::SendMessageW(list, cc::LVM_INSERTCOLUMNW, i, &raw const column as isize) >= 0,
			))?;
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 方式に合う左右の見出しと列幅を設定します。 */
//------------------------------------------------------------------------------
pub(super) fn columns(list: HWND, kind: Kind, t: &Labels, width: i32, u: i32) {
	let (name, n) = match kind {
		Kind::Text => (t.compare_lines, 5 * u),
		Kind::Folder => (t.size, 10 * u),
		Kind::Binary => (t.hex_address, 10 * u),
	};
	let middle = 10 * u;
	let side = ((width - 2 * n - middle - 2 * u) / 2).max(10 * u);
	// 左右の見出しと判定列に比較方式に対応する幅を適用する。
	for (i, (label, w)) in [
		(name, n),
		(t.compare_left, side),
		(t.compare_state, middle),
		(name, n),
		(t.compare_right, side),
	]
	.into_iter()
	.enumerate()
	{
		let mut title = wide(label);
		let column = cc::LVCOLUMNW {
			mask: cc::LVCF_TEXT | cc::LVCF_WIDTH,
			cx: w,
			pszText: title.as_mut_ptr(),
			..Default::default()
		};
		// SAFETY: 同期呼出し中に列定義と終端付きの表題を維持する。
		unsafe {
			wm::SendMessageW(list, cc::LVM_SETCOLUMNW, i, &raw const column as isize);
		}
	}
}

//------------------------------------------------------------------------------
/** 選択行の内容を返します。同期通知の借用は呼び出し外へ持ち出しません。 */
//------------------------------------------------------------------------------
pub(super) fn selected(list: HWND) -> usize {
	// SAFETY: UI スレッドの一覧に対する整数引数だけの同期照会。
	unsafe {
		wm::SendMessageW(
			list,
			cc::LVM_GETNEXTITEM,
			usize::MAX,
			cc::LVNI_SELECTED as isize,
		) as usize
	}
}

//------------------------------------------------------------------------------
/** 行を選択し、左右をまとめてスクロールします。 */
//------------------------------------------------------------------------------
pub(super) fn select(list: HWND, row: usize) {
	// 選択に成功した項目だけを表示範囲に収める。
	if super::super::context::select(list, row, cc::LVIS_FOCUSED | cc::LVIS_SELECTED).is_ok() {
		// SAFETY: 選択成功した一覧へ整数の行番号だけを通知する。
		unsafe {
			wm::SendMessageW(list, cc::LVM_ENSUREVISIBLE, row, 0);
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 仮想一覧への表示要求を同期処理し、画面変更は数値通知に分離します。
 * 差分行には現在のテーマに対応する色を適用し、ダークモードの選択行には標準の選択表示を使います。
 * # Safety
 * UI スレッドで登録した親と一覧が存続し、OS が通知種別に対応した構造体を渡すこと。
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
	// SAFETY: 通知元と通知種別を確認し、呼び出し中だけ対応する領域へアクセスする。
	unsafe {
		// 登録したツリーからの同期通知だけを階層の処理へ渡す。
		if msg == wm::WM_NOTIFY
			&& wp == super::tree::ID
			&& lp != 0
			&& (*(lp as *const cc::NMHDR)).hwndFrom == wm::GetDlgItem(hwnd, wp as i32)
		{
			let view = DISPLAY.with_borrow(|slot| {
				slot.as_ref()
					.filter(|(h, _)| *h as usize == list)
					.map(|(_, t)| t.clone())
			});
			// 有効な比較結果がある間だけツリーの項目番号を解釈する。
			if let Some(view) = view {
				return std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
					super::tree::notify(list as HWND, &view, lp)
				}))
				.unwrap_or(0);
			}
			return 0;
		}
		// 他の子や別の一覧からの通知を専用の構造体として参照しない。
		if msg != wm::WM_NOTIFY
			|| wp != LIST
			|| lp == 0
			|| (*(lp as *const cc::NMHDR)).hwndFrom as usize != list
		{
			return Shell::DefSubclassProc(hwnd, msg, wp, lp);
		}
		let code = (*(lp as *const cc::NMHDR)).code;
		// 選択処理の再入を避け、詳細欄は通知が戻った後で更新する。
		if matches!(code, cc::LVN_ITEMCHANGED | cc::LVN_ODSTATECHANGED) {
			wm::PostMessageW(hwnd, DETAIL, 0, 0);
			return 0;
		}
		let table = DISPLAY.with_borrow(|slot| {
			slot.as_ref()
				.filter(|(h, _)| *h as usize == list)
				.map(|(_, t)| t.clone())
		});
		// 比較の切替中は旧データの行番号で表示を要求しない。
		let Some(table) = table else { return 0 };
		// 仮想一覧からの表示要求に限って行の文字列を書き込む。
		if code == cc::LVN_GETDISPINFOW {
			let item = &mut (*(lp as *mut cc::NMLVDISPINFOW)).item;
			// 文字列用の領域と終端用の容量がある場合だけ出力する。
			if item.mask & cc::LVIF_TEXT != 0 && !item.pszText.is_null() && item.cchTextMax > 0 {
				let text = table
					.row(item.iItem as usize)
					.and_then(|r| r.cells.get(item.iSubItem as usize))
					.map_or("", String::as_str);
				let mut len = 0;
				// 通知先の UTF-16 容量から終端一文字を引いた範囲に収める。
				for unit in text.encode_utf16().take(item.cchTextMax as usize - 1) {
					item.pszText
						.add(len)
						// 差分の独自描画と同じ幅になるようタブを空白にする。
						.write(if unit == 9 { 32 } else { unit });
					len += 1;
				}
				// 末尾が上位サロゲートならその直前で終端する。
				if len > 0 && (0xd800..=0xdbff).contains(&*item.pszText.add(len - 1)) {
					len -= 1
				}
				item.pszText.add(len).write(0);
			}
			return 0;
		}
		// 描画通知だけを独自の色と下線の処理へ渡す。
		if code == cc::NM_CUSTOMDRAW {
			let draw = &mut *(lp as *mut cc::NMLVCUSTOMDRAW);
			// 行ごとに比較判定を反映するため項目単位の通知を求める。
			if draw.nmcd.dwDrawStage == cc::CDDS_PREPAINT {
				return cc::CDRF_NOTIFYITEMDRAW as isize;
			}
			// 描画対象の行が現在の結果にある場合に限り判定色を使う。
			if draw.nmcd.dwDrawStage == cc::CDDS_ITEMPREPAINT
				&& let Some(row) = table.row(draw.nmcd.dwItemSpec)
			{
				// 判定別の背景色を選び、一致行は一覧既定の配色に任せる。
				let backgrounds = match row.state {
					Status::Same => return 0,
					Status::Left => LEFT_BACKGROUND,
					Status::Right => RIGHT_BACKGROUND,
					Status::Different | Status::Type => CHANGED_BACKGROUND,
					Status::Error | Status::Skipped => ERROR_BACKGROUND,
				};
				let dark = theme::dark();
				// ダークモードでは選択色を一覧に任せ、差分の文字強調だけを後から重ねる。
				if !dark || draw.nmcd.uItemState & cc::CDIS_SELECTED == 0 {
					let palette = usize::from(dark);
					draw.clrTextBk = backgrounds[palette];
					draw.clrText = DIFF_TEXT[palette];
				}
				// 行内の文字差分がある場合だけ標準描画後の通知を追加する。
				if !row.highlight.is_empty() {
					return cc::CDRF_NOTIFYPOSTPAINT as isize;
				}
			}
			// 標準の行背景と文字が描かれた後で差分範囲を強調する。
			if draw.nmcd.dwDrawStage == cc::CDDS_ITEMPOSTPAINT
				&& let Some(row) = table.row(draw.nmcd.dwItemSpec)
				&& !row.highlight.is_empty()
			{
				// 通知構造体はコピーし、同期照会時の再入をまたいで可変借用を保持しない。
				let header = draw.nmcd;
				let _ =
					std::panic::catch_unwind(|| super::inline::paint(list as HWND, header, row));
			}
		}
		0
	}
}

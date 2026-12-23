//------------------------------------------------------------------------------
/*!
 * - ファイル: tree.rs
 * - 概要: フォルダー比較で差分の階層を表示し、一覧と選択を同期します。
 * - バージョン: 01.01.01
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

use super::super::{icons, theme};
use super::{Status, Table, report::Report, table, wide};
use std::{cell::Cell, io, path::Path};
use windows_sys::Win32::{
	Foundation::HWND,
	UI::{Controls as cc, WindowsAndMessaging as wm},
};

/// 比較画面内のツリー番号です。
pub(super) const ID: usize = 1415;

// 判定ごとの文字色。順に通常表示とダークモードの COLORREF
const LEFT_TEXT: [u32; 2] = [0x2920a8, 0xb1a6ff];
const RIGHT_TEXT: [u32; 2] = [0x306400, 0xb0dda0];
const CHANGED_TEXT: [u32; 2] = [0x004e9a, 0x89c4f4];
const ERROR_TEXT: [u32; 2] = [0x812a73, 0xe6baf0];

/// 表示行に対応する枝です。ハンドルは対応する一覧の表示期間だけ有効です。
#[derive(Default)]
struct Node {
	/// 絞り込み後の親行です。
	parent: Option<usize>,
	/// 表示順を保持する直下の行です。
	children: Vec<usize>,
	/// 初回展開時にツリーが所有する項目を記録します。
	handle: Cell<cc::HTREEITEM>,
}

/// フォルダー比較の表示行とツリーを相互に対応付けます。
#[derive(Default)]
pub(super) struct Branches {
	/// 比較起点の直下にある表示行です。
	roots: Vec<usize>,
	/// 一覧と同じ並びの枝です。
	nodes: Vec<Node>,
}

impl Branches {
	//------------------------------------------------------------------------------
	/** 比較ワーカーが返した親子関係を表示順に変換します。ファイル比較では枝を確保しません。 */
	//------------------------------------------------------------------------------
	pub fn new(report: &Report, indices: &[usize]) -> Self {
		let mut result = Self::default();
		// ファイル比較の結果にはツリーの枝を作らない。
		if report.hierarchy.is_empty() {
			return result;
		}
		let mut visible = vec![None; report.rows.len()];
		// 表示対象の行だけを階層に登録し、元の親番号を表示行へ変換する。
		for (row, &source) in indices.iter().enumerate() {
			let parent = report.hierarchy[source].0.and_then(|p| visible[p]);
			visible[source] = Some(row);
			result.nodes.push(Node {
				parent,
				..Node::default()
			});
			// 表示中の親がある項目はその子として順序を保つ。
			if let Some(p) = parent {
				result.nodes[p].children.push(row);
			} else {
				result.roots.push(row);
			}
		}
		result
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで旧一覧の項目をすべて破棄します。以後は旧ハンドルを参照しません。 */
//------------------------------------------------------------------------------
pub(super) fn clear(tree: HWND) {
	// SAFETY: 親が所有する有効なツリーへ全項目を表す定数だけを渡す。
	unsafe {
		wm::SendMessageW(tree, cc::TVM_DELETEITEM, 0, cc::TVI_ROOT);
	}
}

//------------------------------------------------------------------------------
/** 親行の直下だけを追加します。起点は None です。失敗時も挿入済みの項目を保持します。 */
//------------------------------------------------------------------------------
pub(super) fn populate(tree: HWND, view: &Table, parent: Option<usize>) -> io::Result<()> {
	let branches = &view.branches;
	let (handle, children) = match parent {
		Some(i) => {
			let node = branches.nodes.get(i).ok_or(io::ErrorKind::InvalidInput)?;
			(node.handle.get(), &node.children)
		}
		None => (cc::TVI_ROOT, &branches.roots),
	};
	// 兄弟が多い場合も末尾探索を繰り返さず、逆順で先頭へ挿入する。
	for &i in children.iter().rev() {
		let node = &branches.nodes[i];
		// 再展開のたびに登録済みの枝を重複させない。
		if node.handle.get() != 0 {
			continue;
		}
		let index = view.indices[i];
		let row = &view.report.rows[index];
		// 左側に存在しない項目は右の相対パスから名前を取り出す。
		let path = Path::new(if row.cells[1].is_empty() {
			&row.cells[4]
		} else {
			&row.cells[1]
		});
		let name = path.file_name().unwrap_or_default().to_string_lossy();
		// 一致した枝の名前には判定を付加しない。
		let mut title = if row.state == Status::Same {
			wide(&name)
		} else {
			wide(&format!("{name}  [{}]", row.cells[2]))
		};
		// フォルダ以外は拡張子から画像の種類を決める。
		let image = if view.report.hierarchy[index].1 {
			0
		} else {
			icons::file_index(path.extension().unwrap_or_default())
		};
		let mut item = cc::TVINSERTSTRUCTW {
			hParent: handle,
			hInsertAfter: cc::TVI_FIRST,
			Anonymous: cc::TVINSERTSTRUCTW_0 {
				item: cc::TVITEMW {
					mask: cc::TVIF_TEXT
						| cc::TVIF_PARAM
						| cc::TVIF_IMAGE
						| cc::TVIF_SELECTEDIMAGE
						| cc::TVIF_CHILDREN
						| cc::TVIF_STATE,
					pszText: title.as_mut_ptr(),
					lParam: i as isize,
					iImage: image,
					// フォルダだけは選択時に開いた図柄へ切り替える。
					iSelectedImage: if image == 0 { icons::OPEN_IMAGE } else { image },
					cChildren: i32::from(!node.children.is_empty()),
					stateMask: cc::TVIS_BOLD,
					// 差分や未確認の枝は名前の太さでも識別できるようにする。
					state: if row.state == Status::Same {
						0
					} else {
						cc::TVIS_BOLD
					},
					..Default::default()
				},
			},
		};
		// SAFETY: 同期呼び出しの間だけ項目定義と終端付き文字列を貸し、整数の行番号だけを保存する。
		let h = unsafe { wm::SendMessageW(tree, cc::TVM_INSERTITEMW, 0, &raw mut item as isize) };
		// 挿入できなかった枝に無効なハンドルを記録しない。
		if h == 0 {
			return Err(io::Error::last_os_error());
		}
		node.handle.set(h);
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 一覧の選択行までの経路を上から展開します。既に選択中の枝や別の枝の開閉状態を維持します。 */
//------------------------------------------------------------------------------
pub(super) fn follow(tree: HWND, view: &Table, row: usize) -> io::Result<()> {
	let nodes = &view.branches.nodes;
	// 一覧に対応する枝がなければ現状のツリーを維持する。
	let Some(node) = nodes.get(row) else {
		return Ok(());
	};
	// SAFETY: 同一 UI スレッドのツリーに現在の選択を問い合わせる。
	let current =
		unsafe { wm::SendMessageW(tree, cc::TVM_GETNEXTITEM, cc::TVGN_CARET as usize, 0) };
	// ツリーから一覧に移した選択を同じ枝へ送り返さない。
	if current != 0 && current == node.handle.get() {
		return Ok(());
	}
	let mut path = Vec::new();
	let mut parent = node.parent;
	// 選択対象から最上位まで親をたどり、展開する経路だけを集める。
	while let Some(index) = parent {
		path.push(index);
		parent = nodes[index].parent;
	}
	// 親より先に子を参照しないようルート側から順に展開する。
	for index in path.into_iter().rev() {
		let ancestor = &nodes[index];
		// 初めて開く階層だけ子の項目を追加する。
		if nodes[ancestor.children[0]].handle.get() == 0 {
			populate(tree, view, Some(index))?;
		}
		// SAFETY: 根から順に登録済みの親項目だけを展開する。
		unsafe {
			wm::SendMessageW(
				tree,
				cc::TVM_EXPAND,
				cc::TVE_EXPAND as usize,
				ancestor.handle.get(),
			);
		}
	}
	let item = node.handle.get();
	// 対象を登録できなければ別の項目を選ばず失敗を返す。
	if item == 0 {
		return Err(io::ErrorKind::NotFound.into());
	}
	// SAFETY: 表示中の行に対応するツリー所有の項目を同期選択する。
	unsafe {
		wm::SendMessageW(tree, cc::TVM_SELECTITEM, cc::TVGN_CARET as usize, item);
		wm::SendMessageW(tree, cc::TVM_ENSUREVISIBLE, 0, item);
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** ツリーの同期通知を処理します。展開失敗時はその枝を閉じたままにします。
 * 未選択の差分項目には現在のテーマに対応する文字色を適用します。
 * # Safety
 * 親の通知処理中だけ呼び出し、lp はツリーから届いた通知種別どおりの構造体を指すこと。
 */
//------------------------------------------------------------------------------
pub(super) unsafe fn notify(list: HWND, view: &Table, lp: isize) -> isize {
	// SAFETY: 通知ヘッダーから種別を確定し、再入前に必要な値だけコピーする。
	let hdr = unsafe { *(lp as *const cc::NMHDR) };
	match hdr.code {
		cc::TVN_ITEMEXPANDINGW | cc::TVN_SELCHANGEDW => {
			// SAFETY: ツリーの展開と選択の通知は NMTREEVIEWW。
			let event = unsafe { *(lp as *const cc::NMTREEVIEWW) };
			let i = event.itemNew.lParam as usize;
			// 一覧の再構築前に発行された古い項目の通知を捨てる。
			if !view
				.branches
				.nodes
				.get(i)
				.is_some_and(|n| n.handle.get() != 0 && n.handle.get() == event.itemNew.hItem)
			{
				return 0;
			}
			// 展開操作による通知と選択の同期を区別する。
			if hdr.code == cc::TVN_ITEMEXPANDINGW {
				// 展開時だけ子を作り、追加失敗時は開く操作を止める。
				if event.action == cc::TVE_EXPAND {
					return isize::from(populate(hdr.hwndFrom, view, Some(i)).is_err());
				}
			// 一覧から届いた選択を再び同じ行に適用しない。
			} else if table::selected(list) != i {
				table::select(list, i);
			}
		}
		cc::NM_CUSTOMDRAW => {
			// SAFETY: カスタム描画中だけ、通知元が貸した色指定欄を変更する。
			let draw = unsafe { &mut *(lp as *mut cc::NMTVCUSTOMDRAW) };
			// 枝ごとの文字色を指定するため項目単位の通知を求める。
			if draw.nmcd.dwDrawStage == cc::CDDS_PREPAINT {
				return cc::CDRF_NOTIFYITEMDRAW as isize;
			}
			// 選択中は標準の反転色を保ち、未選択の枝だけ判定色を使う。
			if draw.nmcd.dwDrawStage == cc::CDDS_ITEMPREPAINT
				&& draw.nmcd.uItemState & cc::CDIS_SELECTED == 0
				&& let Some(row) = view.row(draw.nmcd.lItemlParam as usize)
			{
				// 選択中の枝を除き、判定別の文字色を現在の背景に合わせる。
				let colors = match row.state {
					Status::Same => return 0,
					Status::Left => LEFT_TEXT,
					Status::Right => RIGHT_TEXT,
					Status::Different | Status::Type => CHANGED_TEXT,
					Status::Error | Status::Skipped => ERROR_TEXT,
				};
				draw.clrText = colors[usize::from(theme::dark())];
			}
		}
		_ => {}
	}
	0
}

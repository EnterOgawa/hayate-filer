//------------------------------------------------------------------------------
/*!
 * - ファイル: tree.rs
 * - 概要: お気に入りの階層と所属先の候補を登録順に表示します。
 * - バージョン: 01.03.01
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

use std::io;

use windows_sys::Win32::{
	Foundation::{HWND, POINT, RECT},
	UI::{Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
};

use super::wide;
use crate::favorites::Favorites;

/// 同じ UI スレッドの管理画面から借りるツリーと項目の対応です。
pub(super) struct Tree {
	/// 項目の所有者です。管理画面とともに破棄されます。
	pub(super) handle: HWND,
	/// 登録の深さ優先順に並ぶ項目で、一覧の更新ごとに入れ替わります。
	items: Vec<cc::HTREEITEM>,
}

impl Tree {
	//------------------------------------------------------------------------------
	/** UI スレッドで管理画面より長く生存する主ツリーの画像を借り、未取得時は文字だけにします。 */
	//------------------------------------------------------------------------------
	pub(super) fn attach(&self, source: HWND) {
		// SAFETY: 両ツリーは同一スレッドに属し、画像リストを所有する主画面は管理画面より後に閉じる。
		unsafe {
			let images =
				wm::SendMessageW(source, cc::TVM_GETIMAGELIST, cc::TVSIL_NORMAL as usize, 0);
			// 共用画像を借用できる場合だけツリーに設定する
			if images != 0 {
				wm::SendMessageW(
					self.handle,
					cc::TVM_SETIMAGELIST,
					cc::TVSIL_NORMAL as usize,
					images,
				);
			}
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドの空のツリーを借りて、登録との対応付けを開始します。 */
	//------------------------------------------------------------------------------
	pub(super) fn new(handle: HWND) -> Self {
		Self {
			handle,
			items: Vec::new(),
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで data を展開表示します。生成途中の失敗時は管理画面の破棄で全項目を回収します。 */
	//------------------------------------------------------------------------------
	pub(super) fn refresh(&mut self, data: &Favorites) -> io::Result<()> {
		self.items.clear();
		// SAFETY: 所有元のツリーで既存の全項目を同期削除し、以降は新しいハンドルだけを使う。
		unsafe { wm::SendMessageW(self.handle, cc::TVM_DELETEITEM, 0, cc::TVI_ROOT) };
		// 親が先に挿入される深さ優先順を使い、空グループも太字で区別する。
		for index in 0..data.len() {
			let mut name = wide(data.name(index));
			let group = data.path(index).is_none();
			let item = cc::TVINSERTSTRUCTW {
				hParent: data.parent(index).map_or(cc::TVI_ROOT, |i| self.items[i]),
				hInsertAfter: cc::TVI_LAST,
				Anonymous: cc::TVINSERTSTRUCTW_0 {
					item: cc::TVITEMW {
						mask: cc::TVIF_TEXT
							| cc::TVIF_STATE
							| cc::TVIF_IMAGE
							| cc::TVIF_SELECTEDIMAGE,
						// グループは開いたフォルダで示す
						iImage: if group {
							crate::win32::icons::OPEN_IMAGE
						} else {
							0
						},
						iSelectedImage: crate::win32::icons::OPEN_IMAGE,
						pszText: name.as_mut_ptr(),
						stateMask: cc::TVIS_BOLD | cc::TVIS_EXPANDED,
						// グループの見出しと配下の項目を区別する
						state: if group {
							cc::TVIS_BOLD | cc::TVIS_EXPANDED
						} else {
							0
						},
						..Default::default()
					},
				},
			};
			// SAFETY: ツリーが名前を複製する同期通知の間、終端付きの文字列と構造体を保持する。
			let node = unsafe {
				wm::SendMessageW(
					self.handle,
					cc::TVM_INSERTITEMW,
					0,
					&raw const item as isize,
				)
			};
			// 中途半端な対応表を次の選択操作で使わない。
			if node == 0 {
				return Err(io::Error::other("お気に入りの一覧を作成できません。"));
			}
			self.items.push(node);
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 選択通知の配送後に現在の項目を UI スレッドで照合し、未選択なら None を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn selected(&self) -> Option<usize> {
		// SAFETY: 現在のツリー内の選択項目を値で取得し、指し先にはアクセスしない。
		let node = unsafe {
			wm::SendMessageW(self.handle, cc::TVM_GETNEXTITEM, cc::TVGN_CARET as usize, 0)
		};
		self.items.iter().position(|&item| item == node)
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで指定行を選び直し、None の場合は新規入力のために選択を外します。 */
	//------------------------------------------------------------------------------
	pub(super) fn select(&self, index: Option<usize>) {
		let node = index.map_or(0, |i| self.items[i]);
		// SAFETY: 同じツリーの最新の項目、または選択解除を表す 0 を同期的に渡す。
		unsafe {
			wm::SendMessageW(
				self.handle,
				cc::TVM_SELECTITEM,
				cc::TVGN_CARET as usize,
				node,
			)
		};
	}
}

//------------------------------------------------------------------------------
/**
 * 所属候補 index を先祖からの名前で区別します。編集中のグループ edit 自身と配下は除きます。
 * 実際の移動先は登録番号のまま扱い、表示文字列を解析しません。
 */
//------------------------------------------------------------------------------
fn group_label(data: &Favorites, index: usize, edit: Option<usize>) -> Option<String> {
	let mut parts = Vec::new();
	let mut current = Some(index);
	// 最上位までさかのぼり、移動すると循環する部分木を候補から外す。
	while let Some(i) = current {
		// 自分の子孫または自分自身の下には移動できない。
		if Some(i) == edit {
			return None;
		}
		parts.push(data.name(i));
		current = data.parent(i);
	}
	parts.reverse();
	Some(parts.join(" > "))
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで combo に最上位 root と移動できるグループを登録し、parent を選択します。
 * edit は編集中の登録番号です。返す対応表では最上位を None とし、失敗時は画面を閉じます。
 */
//------------------------------------------------------------------------------
pub(super) fn groups(
	combo: HWND,
	root: &str,
	data: &Favorites,
	edit: Option<usize>,
	parent: Option<usize>,
) -> io::Result<Vec<Option<usize>>> {
	let mut choices = Vec::new();
	// SAFETY: 同じ UI スレッドでこのコンボボックスの古い候補を破棄する。
	unsafe { wm::SendMessageW(combo, wm::CB_RESETCONTENT, 0, 0) };
	let mut insert = |index: Option<usize>, label: &str| -> io::Result<()> {
		// SAFETY: 並べ替えなしの標準コンボボックスが同期通知中に終端付きの名前を複製する。
		let row =
			unsafe { wm::SendMessageW(combo, wm::CB_ADDSTRING, 0, wide(label).as_ptr() as isize) };
		// 追加に失敗した行の登録番号を採用しない。
		if row < 0 {
			return Err(io::Error::other("所属グループを表示できません。"));
		}
		choices.push(index);
		Ok(())
	};
	insert(None, root)?;
	// ツリーと同じ並びで、選択可能なグループのみを追加する。
	for index in 0..data.len() {
		// 所属先候補を選択可能なグループに絞る
		if data.path(index).is_none()
			&& let Some(label) = group_label(data, index, edit)
		{
			insert(Some(index), &label)?;
		}
	}
	let row = choices
		.iter()
		.position(|&item| item == parent)
		.ok_or(io::ErrorKind::InvalidData)?;
	// SAFETY: 同じスレッドで登録した候補の範囲内の行番号を渡す。
	unsafe { wm::SendMessageW(combo, wm::CB_SETCURSEL, row, 0) };
	Ok(choices)
}

/// 表示と移動で共有する変更前の挿入位置です。
#[derive(Clone, Copy)]
pub(super) struct Target {
	/// 所属グループ。最上位では None です。
	pub(super) parent: Option<usize>,
	/// 挿入直後の項目番号。末尾は項目数です。
	pub(super) gap: usize,
	/// 標準挿入線を表示する行です。
	row: usize,
	/// 行の下に線を引く場合は真です。
	after: bool,
	/// グループ中央へのドロップではグループ名も強調します。
	group: Option<usize>,
}

/// 管理画面の一操作中だけ有効なドラッグです。ツリーの再構築前に破棄します。
pub(super) struct Drag<'a> {
	/// 同じ UI スレッドが所有するツリーです。
	tree: &'a Tree,
	/// 押下時の登録番号です。グループからの開始は受け付けません。
	source: Option<usize>,
	/// 有効な行で離した場合だけ、移動前の登録番号と挿入位置を保持します。
	pub(super) moved: Option<(usize, Target)>,
}

impl<'a> Drag<'a> {
	//------------------------------------------------------------------------------
	/** 操作中に再構築しない tree を借りて、押下待ちの状態を作ります。 */
	//------------------------------------------------------------------------------
	pub(super) fn new(tree: &'a Tree) -> Self {
		Self {
			tree,
			source: None,
			moved: None,
		}
	}

	//------------------------------------------------------------------------------
	/** ツリー内の座標 param にある行を返します。余白や展開ボタンは対象外です。 */
	//------------------------------------------------------------------------------
	fn hit(&self, param: isize, dragging: bool) -> Option<usize> {
		let mut hit = cc::TVHITTESTINFO {
			pt: POINT {
				x: param as i16 as i32,
				y: (param >> 16) as i16 as i32,
			},
			..Default::default()
		};
		// SAFETY: 同一スレッドのツリーへの同期送信中、hit は書き込み可能です。
		unsafe { wm::SendMessageW(self.tree.handle, cc::TVM_HITTEST, 0, &raw mut hit as isize) };
		// ドラッグ中だけ行の余白にも挿入を許す
		let flags = if dragging {
			cc::TVHT_ONITEM | cc::TVHT_ONITEMRIGHT | cc::TVHT_ONITEMINDENT
		} else {
			cc::TVHT_ONITEM
		};
		// 行と無関係な位置を候補から外す
		if hit.flags & flags == 0 {
			return None;
		}
		self.tree.items.iter().position(|&node| node == hit.hItem)
	}

	//------------------------------------------------------------------------------
	/** ポインターの縦位置 y から行 row の前後、またはグループ末尾を求めます。座標取得失敗時は移動しません。 */
	//------------------------------------------------------------------------------
	fn target(&self, data: &Favorites, row: usize, y: i32) -> Option<Target> {
		let hwnd = self.tree.handle;
		let mut rect = RECT::default();
		// SAFETY: TVM_GETITEMRECT の入力は RECT 先頭のハンドルです。サイズ内に非整列書込みし同期送信中だけ貸します。
		unsafe {
			(&raw mut rect)
				.cast::<cc::HTREEITEM>()
				.write_unaligned(self.tree.items[row]);
			// 座標を取得できない行に挿入先を推測しない
			if wm::SendMessageW(hwnd, cc::TVM_GETITEMRECT, 0, &raw mut rect as isize) == 0 {
				return None;
			}
		}
		let height = rect.bottom - rect.top;
		let offset = y - rect.top;
		// 行外の座標で上下の挿入を誤判定しない
		if !(0..height).contains(&offset) {
			return None;
		}
		let after = offset * 2 >= height;
		let mut gap = row + usize::from(after);
		// グループへの所属とグループ間の挿入を分ける
		if data.path(row).is_none() {
			let end = data.subtree_end(row);
			// 展開中は見えている子孫の末尾に線を引き、折り畳み中はグループ行に示す。
			let mut last = row;
			// 最後の可視子孫までたどってグループ下端を求める
			while last + 1 < end {
				// SAFETY: 同じツリーの後続の表示項目を値だけで照合します。
				let next = unsafe {
					wm::SendMessageW(
						hwnd,
						cc::TVM_GETNEXTITEM,
						cc::TVGN_NEXTVISIBLE as usize,
						self.tree.items[last],
					)
				};
				// 次の可視行が対象の枝を外れたら探索を終える
				let Some(i) = self.tree.items[last + 1..end]
					.iter()
					.position(|&item| item == next)
				else {
					break;
				};
				last += i + 1;
			}
			// 中央へのドロップはグループ内への移動とみなす
			if offset * 4 >= height && offset * 4 < height * 3 {
				return Some(Target {
					parent: Some(row),
					gap: end,
					row: last,
					after: true,
					group: Some(row),
				});
			}
			// 下端への挿入では配下の項目を飛び越す
			if after {
				// 子が見えている場合は最後の子を目印にする
				if last != row {
					return Some(Target {
						parent: Some(row),
						gap: row + 1,
						row: row + 1,
						after: false,
						group: None,
					});
				}
				gap = end;
			}
		}
		Some(Target {
			parent: data.parent(row),
			gap,
			row,
			after,
			group: None,
		})
	}

	//------------------------------------------------------------------------------
	/** 標準ツリーに移動先と挿入線を表示し、None なら両方を解除します。 */
	//------------------------------------------------------------------------------
	fn highlight(&self, target: Option<Target>) {
		let node = target
			.and_then(|t| t.group)
			.map_or(0, |i| self.tree.items[i]);
		let anchor = target.map_or(0, |t| self.tree.items[t.row]);
		let after = usize::from(target.is_some_and(|t| t.after));
		// SAFETY: 借用中のツリーの項目または解除を示す 0 だけを渡します。
		unsafe {
			// 有効な移動先にだけ挿入線を出す
			if target.is_some() {
				// 背景とのコントラストが取れる線色を選ぶ
				let color = if crate::win32::theme::dark() {
					0xffc171
				} else {
					0xd96b00
				};
				wm::SendMessageW(self.tree.handle, cc::TVM_SETINSERTMARKCOLOR, 0, color);
			}
			wm::SendMessageW(self.tree.handle, cc::TVM_SETINSERTMARK, after, anchor);
			wm::SendMessageW(
				self.tree.handle,
				cc::TVM_SELECTITEM,
				cc::TVGN_DROPHILITE as usize,
				node,
			)
		};
	}

	//------------------------------------------------------------------------------
	/** 自分が開始したキャプチャと強調だけを解除します。中止時には登録を変更しません。 */
	//------------------------------------------------------------------------------
	fn cancel(&mut self) {
		// ドラッグ開始後の取消では挿入表示を消す
		if self.source.take().is_some() {
			self.highlight(None);
			// SAFETY: 現在の UI スレッドで対象ツリーがまだ所有する場合だけ解除します。
			unsafe {
				// 他の操作が取得したキャプチャを解放しない
				if kb::GetCapture() == self.tree.handle {
					kb::ReleaseCapture();
				}
			}
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで data に対する入力 msg を処理し、移動確定は TREE、消費は 0、通常配送は None を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn input(&mut self, data: &Favorites, msg: &wm::MSG) -> Option<usize> {
		let hwnd = self.tree.handle;
		// SAFETY: 同一 UI スレッドのマウス所有者の照合だけを行います。
		if self.source.is_some() && unsafe { kb::GetCapture() } != hwnd {
			self.cancel();
		}
		// ドラッグ操作中はツリーの通常キー操作と分ける
		if self.source.is_some() && msg.message == wm::WM_KEYDOWN {
			// Esc では元の並び順を維持する
			if msg.wParam == kb::VK_ESCAPE as usize {
				self.cancel();
			}
			return Some(0);
		}
		// 別部品のマウス操作を対象にしない
		if msg.hwnd != hwnd {
			return None;
		}
		match msg.message {
			wm::WM_LBUTTONDOWN => {
				let index = self.hit(msg.lParam, false)?;
				data.path(index)?;
				// SAFETY: 管理画面が所有するツリーに限り、同じスレッド内で捕捉を開始します。
				unsafe {
					kb::SetFocus(hwnd);
					kb::SetCapture(hwnd);
					// キャプチャが移っていたらドロップを確定しない
					if kb::GetCapture() != hwnd {
						return None;
					}
				}
				self.source = Some(index);
			}
			wm::WM_MOUSEMOVE | wm::WM_LBUTTONUP => {
				let source = self.source?;
				let row = self.hit(msg.lParam, true);
				let target = row
					.filter(|&i| i != source)
					.and_then(|i| self.target(data, i, (msg.lParam >> 16) as i16 as i32));
				// 移動中は挿入先の予告だけを変える
				if msg.message == wm::WM_MOUSEMOVE {
					self.highlight(target);
				} else {
					self.cancel();
					// 有効な挿入先を確定してから移動を通知する
					if let Some(target) = target {
						self.moved = Some((source, target));
						return Some(super::TREE);
					}
					// 同じ行への操作は選択として扱う
					if row == Some(source) {
						self.tree.select(row);
					}
				}
			}
			wm::WM_RBUTTONDOWN if self.source.is_some() => self.cancel(),
			_ => return None,
		}
		Some(0)
	}
}

impl Drop for Drag<'_> {
	//------------------------------------------------------------------------------
	/** 終了や入力取得失敗の場合も、借用中のツリーに強調と捕捉を残しません。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		self.cancel();
	}
}

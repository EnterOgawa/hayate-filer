//------------------------------------------------------------------------------
/*!
 * - ファイル: images.rs
 * - 概要: ツリーとタブに表示するフォルダの固有画像を取得します。
 * - バージョン: 01.01.01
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

use super::super::{Pane, Tab, file_icons, icons, tabs::Image};
use super::Branch;
use std::{
	cell::OnceCell,
	collections::HashMap,
	path::{Component, Path, Prefix},
};
use windows_sys::Win32::{
	Foundation::HWND,
	UI::{Controls as cc, WindowsAndMessaging::SendMessageW},
};

/// ツリーの画像番号は他のコントロールと共有するため追加後に再利用しません。
const COPY_LIMIT: usize = 4096;

/// ワーカーに渡さず、受信時に現在の表示先を照合します。
enum Target {
	/// ツリーの枝はハンドルと要求番号の両方で照合します。
	Branch(cc::HTREEITEM),
	/// タブはペイン間を移動できるため、画面内で一意な要求番号を使います。
	Tab,
}

/// 一覧のファイル照会と独立して動作するツリーとタブの画像取得窓口です。
#[derive(Default)]
pub(super) struct Loader {
	/// 最初の照会時に起動し、スレッドの生成失敗時は従来画像を維持します。
	worker: OnceCell<Option<file_icons::Loader<()>>>,
	/// 古い結果を同じハンドルの別の枝に適用しないための通し番号です。
	serial: usize,
	/// ワーカーには枝のハンドルを渡さず、要求番号で元の表示先に戻します。
	pending: HashMap<usize, Target>,
	/// システム小画像の番号から共用の私有リスト上の複製先を引きます。
	copies: HashMap<i32, i32>,
	/// 固有画像とドライブ画像ごとの鍵付き複製です。通常の画像数を上限とします。
	locked: HashMap<i32, i32>,
}

//------------------------------------------------------------------------------
/** ドライブや UNC のルートだけに、接続確認不要の起動時の画像番号を返します。 */
//------------------------------------------------------------------------------
fn root_image(path: &Path) -> Option<i32> {
	// 子フォルダにはドライブの画像を流用しない。
	if !path.is_absolute() || path.parent().is_some() {
		return None;
	}
	// 共有ルートとドライブルートは専用の標準画像を持つ。
	let Component::Prefix(prefix) = path.components().next()? else {
		return None;
	};
	match prefix.kind() {
		Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Some(icons::drive_image(
			usize::from(letter.to_ascii_uppercase() - b'A'),
		)),
		Prefix::UNC(..) | Prefix::VerbatimUNC(..) => Some(icons::SHARE_IMAGE),
		_ => None,
	}
}

impl Loader {
	//--------------------------------------------------------------------------
	/** UI スレッドでローカルの path を予約し、target に対する要求番号を返します。満杯や起動失敗では None です。 */
	//--------------------------------------------------------------------------
	fn request(&mut self, path: &Path, target: Target) -> Option<usize> {
		// 標準画像を維持したままワーカーの空きを待ち、要求番号を再利用しない。
		if self.pending.len() >= 64 {
			return None;
		}
		let worker = self
			.worker
			.get_or_init(|| file_icons::Loader::start(false).ok())
			.as_ref()?;
		let serial = self.serial.checked_add(1)?;
		// 送信できなかった項目は次のタイマーで再試行する。
		if !worker.request((), serial, file_icons::Source::TreeFolder(path.to_owned())) {
			return None;
		}
		self.serial = serial;
		self.pending.insert(serial, target);
		Some(serial)
	}

	//--------------------------------------------------------------------------
	/** UI スレッドで通常画像 normal とその鍵付き画像を tab に記録し、タブ列 strip の index の絵だけを更新します。 */
	//--------------------------------------------------------------------------
	fn apply_tab(
		&mut self,
		icons: &icons::Icons,
		strip: HWND,
		index: usize,
		tab: &mut Tab,
		normal: i32,
	) {
		let locked = *self
			.locked
			.entry(normal)
			.or_insert_with(|| icons.locked_tab(normal));
		tab.image = Image::Custom { normal, locked };
		let item = cc::TCITEMW {
			mask: cc::TCIF_IMAGE,
			iImage: tab.image.index(tab.locked, false),
			..Default::default()
		};
		// SAFETY: UI 所有のタブ列へ同期的に番号だけを渡す。選択と名前を保持し、失敗時も次回の再表示で更新する。
		unsafe { SendMessageW(strip, cc::TCM_SETITEMW, index, &raw const item as isize) };
	}

	//--------------------------------------------------------------------------
	/** 表示中の panes の新しいタブにルート画像を設定し、固定ドライブ等のフォルダだけを予約します。 */
	//--------------------------------------------------------------------------
	fn tabs(&mut self, icons: &icons::Icons, panes: &mut [Pane]) {
		// 表示面で未照会のタブだけを調べ、応答済みのタブに再照会を行わない。
		for pane in panes {
			// 登録順に各タブの画像要求を準備する
			for (index, tab) in pane.tabs.iter_mut().enumerate() {
				// 処理中または取得済みの画像を再要求しない
				if tab.image != Image::New {
					continue;
				}
				// ルートを再照会しない。切断された共有や媒体のフォルダには標準画像を残す。
				if let Some(normal) = root_image(&tab.path) {
					self.apply_tab(icons, pane.strip, index, tab, normal);
				// 共有先へのアクセスを避けて標準画像を使う
				} else if !icons::local_path(&tab.path) {
					tab.image = Image::Standard;
				// 要求を受理した場合だけ応答照合用の番号を残す
				} else if let Some(serial) = self.request(&tab.path, Target::Tab) {
					tab.image = Image::Pending(serial);
				}
			}
		}
	}

	//--------------------------------------------------------------------------
	/** UI スレッドで tree と先頭 visible 面のタブを予約し、要求番号の一致する表示先だけを更新します。失敗時は標準画像を保ちます。 */
	//--------------------------------------------------------------------------
	pub(super) fn poll(
		&mut self,
		tree: HWND,
		branches: &mut HashMap<cc::HTREEITEM, Branch>,
		panes: &mut [Pane],
		visible: usize,
		icons: &icons::Icons,
	) {
		self.tabs(icons, &mut panes[..visible]);
		// SAFETY: UI 所有のツリーから表示中の先頭と画面内の行数だけを同期的に取得する。
		let (mut item, count) = unsafe {
			(
				SendMessageW(tree, cc::TVM_GETNEXTITEM, cc::TVGN_FIRSTVISIBLE as usize, 0),
				SendMessageW(tree, cc::TVM_GETVISIBLECOUNT, 0, 0),
			)
		};
		// 折り畳んだ枝や画面外の項目は先読みしない。下端の一部だけ見える行までを対象とする。
		for _ in 0..=count {
			// 保留件数はワーカーの予約枠に合わせる。
			if item == 0 || self.pending.len() >= 64 {
				break;
			}
			// PC、ドライブルート、仮項目、ネットワーク上のパスは照会しない。
			if let Some(branch) = branches.get_mut(&item)
				&& branch.image_request == 0
				&& branch.path.file_name().is_some()
				&& icons::local_path(&branch.path)
				&& let Some(serial) = self.request(&branch.path, Target::Branch(item))
			{
				branch.image_request = serial;
			}
			// SAFETY: 項目ハンドルはこのツリーの同期照会の結果で、同じ UI スレッドから参照する。
			item = unsafe {
				SendMessageW(
					tree,
					cc::TVM_GETNEXTITEM,
					cc::TVGN_NEXTVISIBLE as usize,
					item,
				)
			};
		}
		// 到着済みの複製を回収する。未完了の画像のために UI を待たせない。
		while let Some((serial, number, copy)) = self
			.worker
			.get()
			.and_then(Option::as_ref)
			.and_then(file_icons::Loader::tree_result)
		{
			// ペイン間移動や非表示化の後も、同じ要求を保持するタブにだけ反映する。
			let (branch, tab) = match self.pending.remove(&serial) {
				Some(Target::Branch(handle))
					if branches
						.get(&handle)
						.is_some_and(|branch| branch.image_request == serial) =>
				{
					(Some(handle), None)
				}
				Some(Target::Tab) => {
					let found = panes.iter_mut().find_map(|pane| {
						let strip = pane.strip;
						pane.tabs
							.iter_mut()
							.enumerate()
							.find(|(_, tab)| tab.image == Image::Pending(serial))
							.map(|(index, tab)| (strip, index, tab))
					});
					// タブを閉じたときやフォルダを切り替えたときは複製を解放する。
					let Some((strip, index, tab)) = found else {
						continue;
					};
					tab.image = Image::Standard;
					(None, Some((strip, index, tab)))
				}
				_ => continue,
			};
			// 標準フォルダは選択時に開く既存の画像を使う。
			let Some(copy) = copy else { continue };
			// 同じ画像を繰り返し追記せず、専用画像の件数にも上限を設ける。
			let index = if let Some(&index) = self.copies.get(&number) {
				index
			// 共有画像の複製数に上限を設ける
			} else if self.copies.len() < COPY_LIMIT
				&& let Some(index) = icons.add_folder(&copy)
			{
				self.copies.insert(number, index);
				index
			} else {
				continue;
			};
			// タブにはロック状態に合う画像を重ね、ツリーには通常の画像を設定する。
			if let Some((strip, position, tab)) = tab {
				self.apply_tab(icons, strip, position, tab, index);
				continue;
			}
			// 結果が届く前に消えた枝を更新しない
			let Some(handle) = branch else { continue };
			let image = cc::TVITEMW {
				mask: cc::TVIF_IMAGE | cc::TVIF_SELECTEDIMAGE,
				hItem: handle,
				iImage: index,
				iSelectedImage: index,
				..Default::default()
			};
			// SAFETY: 現存する枝を照合済みで、同期呼出し中だけ画像番号を渡す。選択や開閉状態は触らない。
			unsafe {
				SendMessageW(tree, cc::TVM_SETITEMW, 0, &raw const image as isize);
			}
		}
	}
}

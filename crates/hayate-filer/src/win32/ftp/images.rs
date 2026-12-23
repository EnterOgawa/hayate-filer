//------------------------------------------------------------------------------
/*!
 * - ファイル: images.rs
 * - 概要: 転送画面の可視行にシステムのファイル画像を割り当てます。
 * - バージョン: 01.00.01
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

use super::super::file_icons::{self, Images, Source};
use super::{LOCAL, REMOTE, ROWS, Rows};
use std::{
	cell::{Cell, RefCell},
	collections::HashMap,
	io,
	path::Path,
	sync::Arc,
};
use windows_sys::Win32::{
	Foundation::HWND,
	UI::{Controls as cc, WindowsAndMessaging as wm},
};

/// 同じ一覧を再列挙するたびに取り替える UI スレッド専用の画像情報です。
#[derive(Default)]
pub(super) struct Cache {
	/// 応答を受け取るまで旧世代の識別子も保持し、アドレスの再利用を防ぎます。
	generation: Arc<()>,
	/// この一覧が共有画像に切り替わったときだけ有効です。
	system: Cell<Option<Images>>,
	/// 表示行ごとの画像番号です。None は照会中を表します。
	indices: RefCell<HashMap<usize, Option<i32>>>,
}

impl Cache {
	//--------------------------------------------------------------------------
	/** 同期描画で行 index の画像を返します。dir はフォルダを示し、切り替え前は従来の画像に委ねます。 */
	//--------------------------------------------------------------------------
	pub(super) fn image(&self, index: usize, dir: bool) -> Option<i32> {
		let system = self.system.get()?;
		// フォルダは列挙済みの種類だけで表示できる。
		if dir {
			return Some(system.folder);
		}
		Some(
			self.indices
				.borrow()
				.get(&index)
				.copied()
				.flatten()
				.unwrap_or(system.file),
		)
	}

	//--------------------------------------------------------------------------
	/** リンクのときだけ画像に重ねる矢印を返します。切り替え前は従来画像に含まれるため 0 を返します。 */
	//--------------------------------------------------------------------------
	pub(super) fn overlay(&self, link: bool) -> u32 {
		self.system
			.get()
			.filter(|_| link)
			.map_or(0, |s| s.link_overlay)
	}

	//--------------------------------------------------------------------------
	/** 世代 generation の要求行 index に画像番号 value を反映したときだけ true を返します。 */
	//--------------------------------------------------------------------------
	fn apply(&self, generation: &Arc<()>, index: usize, value: i32) -> bool {
		// 一覧を更新して同じ位置に別の明細がある場合は、古い応答を破棄する。
		if Arc::ptr_eq(generation, &self.generation)
			&& let Some(slot) = self.indices.borrow_mut().get_mut(&index)
		{
			*slot = Some(value);
			return true;
		}
		false
	}
}

/// 画面の生存中だけ取得用通信路と、両一覧が借用する画像の情報を保持します。
pub(super) struct Loader {
	/// 送信も結果の取得も UI スレッドを待たせません。
	worker: file_icons::Loader<Arc<()>>,
	/// ローカル、リモートの順です。未設定なら元の種類別画像を維持します。
	active: [Option<Images>; 2],
}

//------------------------------------------------------------------------------
/** ローカルは folder 配下の実ファイル、リモートは name の安全な拡張子のみを返します。 */
//------------------------------------------------------------------------------
fn source(folder: &Path, name: &str, remote: bool) -> Option<Source> {
	// ローカルは専用ワーカーで列挙済みの実名を使用する。
	if !remote {
		return Some(Source::File(folder.join(name)));
	}
	let ext = Path::new(name).extension()?.to_str()?;
	// 空の拡張子やパスの構成要素になり得る文字列は標準画像を維持する。
	if ext.is_empty() || ext.contains([':', '/', '\\', '\0']) {
		return None;
	}
	Some(Source::Extension(ext.to_owned()))
}

impl Loader {
	//--------------------------------------------------------------------------
	/** 転送とは別の画像取得スレッドを起動します。失敗時は種類別画像を引き続き使います。 */
	//--------------------------------------------------------------------------
	pub(super) fn new() -> io::Result<Self> {
		Ok(Self {
			worker: file_icons::Loader::start(true)?,
			active: [None; 2],
		})
	}

	//--------------------------------------------------------------------------
	/** 一覧 id に設定済みの画像情報を引き継ぎ、行の照会結果は空に戻します。id は LOCAL または REMOTE です。 */
	//--------------------------------------------------------------------------
	pub(super) fn cache(&self, id: usize) -> Cache {
		Cache {
			system: Cell::new(self.active[id - LOCAL]),
			..Default::default()
		}
	}

	//--------------------------------------------------------------------------
	/** UI スレッドで frame 内の両一覧を確認し、ローカルの基準 folder に対応する行だけを更新します。 */
	//--------------------------------------------------------------------------
	pub(super) fn poll(&mut self, frame: HWND, folder: &Path) {
		let rows = ROWS.with_borrow(Clone::clone);
		let mut dirty = [false; 2];
		// 画像リストの用意ができたときに一度だけ、表示側と取得側を切り替える。
		if let Some(images) = self.worker.ready() {
			// 列挙の完了を待たず、両方の一覧で同じ小画像リストを借用する。
			for id in [LOCAL, REMOTE] {
				let side = id - LOCAL;
				let kind = cc::LVSIL_SMALL as usize;
				// SAFETY: frame と共有指定の子一覧は UI スレッドが所有し、画像は OS から借用する。
				unsafe {
					let list = wm::GetDlgItem(frame, id as i32);
					// リンク矢印を表示できない環境では、サーバー側は従来の画像を維持する。
					if id == REMOTE
						&& (images.link_overlay == 0
							|| wm::SendMessageW(
								list,
								cc::LVM_SETCALLBACKMASK,
								cc::LVIS_OVERLAYMASK as usize,
								0,
							) == 0)
					{
						continue;
					}
					wm::SendMessageW(list, cc::LVM_SETIMAGELIST, kind, images.handle);
					// 設定失敗時は従来の画像番号を使い続ける。
					if wm::SendMessageW(list, cc::LVM_GETIMAGELIST, kind, 0) != images.handle {
						continue;
					}
				}
				self.active[side] = Some(images);
				// 既に明細が届いていれば標準画像もまとめて描画し直す。
				if let Some(data) = &rows[side] {
					data.images.system.set(Some(images));
					dirty[side] = true;
				}
			}
		}
		// 他方のペインや更新前の一覧から届いた応答は反映しない。
		while let Some((generation, index, value)) = self.worker.result() {
			// 照会元を現在の左右の一覧から探す。
			for (side, row) in rows.iter().enumerate() {
				// 現在の一覧に反映できたときだけ再描画する。
				if let Some(data) = row
					&& data.images.apply(&generation, index, value)
				{
					dirty[side] = true;
				}
			}
		}
		// 表示位置が異なる左右の一覧を個別に処理する。
		for (side, row) in rows.iter().enumerate() {
			// 画像を切り替える前や行がない間は照会しない。
			if let Some(data) = row
				&& self.active[side].is_some()
				&& !data.items.is_empty()
			{
				self.visible(data, folder, side == REMOTE - LOCAL, dirty[side]);
			}
		}
	}

	//--------------------------------------------------------------------------
	/** data の可視行を folder 配下またはリモートとして予約し、満杯なら次回に回します。dirty ならその範囲を再描画します。 */
	//--------------------------------------------------------------------------
	fn visible(&self, data: &Rows, folder: &Path, remote: bool, dirty: bool) {
		// SAFETY: UI スレッドで表示中の仮想一覧を同期照会する。
		let (first, lines) = unsafe {
			(
				wm::SendMessageW(data.list, cc::LVM_GETTOPINDEX, 0, 0) as usize,
				wm::SendMessageW(data.list, cc::LVM_GETCOUNTPERPAGE, 0, 0) as usize,
			)
		};
		let end = first
			.saturating_add(lines.saturating_add(1))
			.min(data.items.len());
		// 無効な表示範囲を配列や再描画に渡さない。
		if first >= end {
			return;
		}
		let mut indices = data.images.indices.borrow_mut();
		// スクロールで保持する履歴を本体の各ペインと同じ上限に抑える。
		if indices.len() > 4096 {
			indices.clear();
		}
		// 下端の一部だけ見える行までを予約し、予約枠を使い切ったら打ち切る。
		for index in first..end {
			let entry = &data.items[index];
			// 共通フォルダ画像と、画像を取得中または取得済みの行は再要求しない。
			if entry.dir || indices.contains_key(&index) {
				continue;
			}
			// 関連付けが使えない名前には標準ファイル画像を残す。
			let Some(source) = source(folder, &entry.name, remote) else {
				continue;
			};
			// 未送信の行は照会待ちにせず、次のタイマーでもう一度試す。
			if !self
				.worker
				.request(data.images.generation.clone(), index, source)
			{
				break;
			}
			indices.insert(index, None);
		}
		drop(indices);
		// 画面の画像を更新できたときだけ再描画する。
		if dirty {
			// SAFETY: 画像情報の可変借用を終えた後で、確定済みの可視行だけを無効化する。
			unsafe {
				wm::SendMessageW(data.list, cc::LVM_REDRAWITEMS, first, (end - 1) as isize);
			}
		}
	}
}

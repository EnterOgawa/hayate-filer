//------------------------------------------------------------------------------
/*!
 * - ファイル: images.rs
 * - 概要: 書庫一覧の可視ファイルに、拡張子で取得したシステム画像を割り当てます。
 * - バージョン: 01.00.00
 * - 作成日: 2026/12/22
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

use std::{borrow::Cow, cell::RefCell, collections::HashMap, path::Path};
use windows_sys::Win32::{
	Foundation::HWND,
	UI::{Controls as cc, WindowsAndMessaging as wm},
};

use super::super::{archive::Member, file_icons, icons};
use super::ROWS;

const CACHE_LIMIT: usize = 4096;

/// 同じ書庫画面で使うシステム画像と拡張子ごとの照会状態です。
#[derive(Default)]
struct Cache {
	/// 主画面のツリーが借用する小画像リストです。フォルダの開閉画像を共有します。
	stock: isize,
	/// 一覧を切り替えた後に使用する、OS が所有する共有画像です。
	system: Option<file_icons::Images>,
	/// None は照会中、Some は取得済みの画像番号です。
	indices: HashMap<String, Option<i32>>,
}

thread_local! {
	/// 存在中の一画面に対応し、同期表示通知から読み取る UI スレッド上のキャッシュです。
	static CACHE: RefCell<Cache> = RefCell::default();
}

/// 書庫画面単位の受信口です。閉じた画面の結果は次の画面に届きません。
pub(super) struct Loader(file_icons::Loader<String>);

//------------------------------------------------------------------------------
/** ファイル名の最終拡張子だけを照会に使います。フォルダ、空の拡張子、不正な拡張子は None です。 */
//------------------------------------------------------------------------------
fn extension(member: &Member) -> Option<Cow<'_, str>> {
	// フォルダ名にピリオドがあってもファイルとして照会しない。
	if member.directory {
		return None;
	}
	let ext = Path::new(&member.name).extension()?.to_str()?;
	// 拡張子を合成名に付けたときにパスやストリームになり得る文字を除く。
	if ext.is_empty() || ext.contains([':', '/', '\\', '\0']) {
		return None;
	}
	// 大文字小文字が異なる同じ関連付けを一件にまとめる。
	Some(if ext.bytes().any(|byte| byte.is_ascii_uppercase()) {
		Cow::Owned(ext.to_ascii_lowercase())
	} else {
		Cow::Borrowed(ext)
	})
}

impl Cache {
	//--------------------------------------------------------------------------
	/** 一覧が借用中の画像リスト内で、項目を表す番号を返します。照会中や失敗時は汎用画像を使用します。 */
	//--------------------------------------------------------------------------
	fn index(&self, member: &Member, expanded: Option<bool>) -> i32 {
		// システム画像への切り替え前には、主画面と共通の種類別画像を使う。
		let Some(system) = self.system else {
			return stock_index(member, expanded);
		};
		// システム画像ではフォルダを常に共通のフォルダ番号で参照する。
		if member.directory {
			return system.folder;
		}
		extension(member)
			.and_then(|ext| self.indices.get(ext.as_ref()).copied().flatten())
			.unwrap_or(system.file)
	}
}

//------------------------------------------------------------------------------
/** `member` と開閉状態に対応する、主画面の小画像リスト内の番号を返します。 */
//------------------------------------------------------------------------------
fn stock_index(member: &Member, expanded: Option<bool>) -> i32 {
	match (member.directory, expanded) {
		(true, Some(true)) => icons::OPEN_IMAGE,
		(true, _) => 0,
		(false, _) => Path::new(&member.name)
			.extension()
			.map_or(1, icons::file_index),
	}
}

//------------------------------------------------------------------------------
/** 同期表示通知から、一覧に現在割り当てられたリストの画像番号を取得します。 */
//------------------------------------------------------------------------------
pub(super) fn index(member: &Member, expanded: Option<bool>) -> i32 {
	CACHE.with_borrow(|cache| cache.index(member, expanded))
}

//------------------------------------------------------------------------------
/** 独自描画で使う借用画像リストと番号を返します。既存の開閉フォルダ画像は主画面から借用します。 */
//------------------------------------------------------------------------------
pub(super) fn picture(member: &Member, expanded: Option<bool>) -> (isize, i32) {
	CACHE.with_borrow(|cache| {
		// フォルダは取得済みの開閉画像を優先する。
		if member.directory && cache.stock != 0 {
			return (cache.stock, stock_index(member, expanded));
		}
		(
			cache.system.map_or(cache.stock, |system| system.handle),
			cache.index(member, expanded),
		)
	})
}

//------------------------------------------------------------------------------
/** UI スレッドで `tree` の画像を借用し、システム画像の準備前だけ `list` に設定します。 */
//------------------------------------------------------------------------------
pub(super) fn attach_stock(list: HWND, tree: HWND) {
	// SAFETY: 両ウィンドウは同じ UI スレッドに属し、主画面が画像を借用先より長く保持する。
	let stock =
		unsafe { wm::SendMessageW(tree, cc::TVM_GETIMAGELIST, cc::TVSIL_NORMAL as usize, 0) };
	// ツリーに画像が届く前は既存の設定を維持する。
	if stock == 0 {
		return;
	}
	let primary = CACHE.with_borrow_mut(|cache| {
		cache.stock = stock;
		cache.system.is_none()
	});
	// 画像キャッシュの借用を終えてから、同期描画を起こし得る通知を送る。
	if primary {
		// SAFETY: 生存中の LVS_SHAREIMAGELISTS 付きの子は借用画像を解放しない。
		unsafe { wm::SendMessageW(list, cc::LVM_SETIMAGELIST, cc::LVSIL_SMALL as usize, stock) };
	} else {
		// SAFETY: 両リストを利用する表示行のうち、画面内にある行を OS に再描画させる。
		unsafe { windows_sys::Win32::Graphics::Gdi::InvalidateRect(list, std::ptr::null(), 0) };
	}
}

//------------------------------------------------------------------------------
/** 書庫の画面を破棄する UI スレッドで、借用画像と拡張子の対応を破棄します。 */
//------------------------------------------------------------------------------
pub(super) fn clear() {
	CACHE.take();
}

impl Loader {
	//--------------------------------------------------------------------------
	/** 既存のシェル照会ワーカーを起動します。起動失敗時は種類別画像を維持します。 */
	//--------------------------------------------------------------------------
	pub(super) fn start() -> Option<Self> {
		file_icons::Loader::start(false).ok().map(Self)
	}

	//--------------------------------------------------------------------------
	/** `list` の表示範囲を UI スレッドで確認し、拡張子だけを予約して取得済みの画像で再描画します。 */
	//--------------------------------------------------------------------------
	pub(super) fn poll(&self, list: HWND) {
		let mut dirty = false;
		// 最初に共有リストを切り替え、画像番号とリストの組をそろえる。
		if let Some(system) = self.0.ready() {
			CACHE.with_borrow_mut(|cache| cache.system = Some(system));
			// SAFETY: UI スレッドが所有する共有指定の一覧へ、OS から借りた画像を貸す。
			let attached = unsafe {
				let kind = cc::LVSIL_SMALL as usize;
				wm::SendMessageW(list, cc::LVM_SETIMAGELIST, kind, system.handle);
				wm::SendMessageW(list, cc::LVM_GETIMAGELIST, kind, 0) == system.handle
			};
			// 切り替え失敗時は番号体系ごと従来の表示に戻す。
			if !attached {
				CACHE.with_borrow_mut(|cache| cache.system = None);
				return;
			}
			dirty = true;
		}
		// 初期化できない場合は従来画像を維持する。
		if !CACHE.with_borrow(|cache| cache.system.is_some()) {
			return;
		}
		// SAFETY: 生存中の一覧から UI スレッドで可視範囲を同期取得する。
		let (first, lines) = unsafe {
			(
				wm::SendMessageW(list, cc::LVM_GETTOPINDEX, 0, 0) as usize,
				wm::SendMessageW(list, cc::LVM_GETCOUNTPERPAGE, 0, 0) as usize,
			)
		};
		let end = first
			.saturating_add(lines.saturating_add(1))
			.min(ROWS.with_borrow(|rows| rows.len()));
		CACHE.with_borrow_mut(|cache| {
			// スクロールで使われた履歴が上限に達していれば、取得中の予約だけを残す。
			if cache.indices.len() >= CACHE_LIMIT {
				cache.indices.retain(|_, index| index.is_none());
				dirty = true;
			}
			// この画面から要求した拡張子だけを、表示位置に依存せず更新する。
			while let Some((extension, _, icon)) = self.0.result() {
				// 予約中の拡張子に結果が届けば同じ拡張子の全行に反映する。
				if let Some(slot) = cache.indices.get_mut(&extension) {
					*slot = Some(icon);
					dirty = true;
				}
			}
			ROWS.with_borrow(|rows| {
				// 仮想一覧で現在見える行と、一部だけ見える下端の行を予約する。
				for row in first..end {
					// フォルダと拡張子がない項目は共通画像をそのまま使う。
					let Some(ext) = rows.get(row).and_then(extension) else {
						continue;
					};
					// 同じ種類は別の階層や行でも照会済みの結果を共有する。
					if cache.indices.contains_key(ext.as_ref()) {
						continue;
					}
					let ext = ext.into_owned();
					let source = file_icons::Source::Extension(ext.clone());
					// 拡張子自体が識別子なので行番号は使わない。満杯なら次のタイマーで再試行する。
					if !self.0.request(ext.clone(), 0, source) {
						break;
					}
					cache.indices.insert(ext, None);
				}
			});
		});
		// 表示位置や選択は動かさず、現在の可視範囲だけを再描画する。
		if dirty && first < end {
			// SAFETY: 参照の借用は終了済みで、同一 UI スレッドの一覧に有効な行の範囲を渡す。
			unsafe { wm::SendMessageW(list, cc::LVM_REDRAWITEMS, first, (end - 1) as isize) };
		}
	}
}

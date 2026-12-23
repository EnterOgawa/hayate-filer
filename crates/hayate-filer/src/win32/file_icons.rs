//------------------------------------------------------------------------------
/*!
 * - ファイル: file_icons.rs
 * - 概要: 表示中のファイルの小アイコンをシェルから非同期で取得します。
 * - バージョン: 01.04.01
 * - 作成日: 2026/12/17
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

use super::{Key, Pane, icons};
use std::{
	cell::RefCell,
	collections::HashMap,
	io,
	os::windows::ffi::OsStrExt,
	path::{Path, PathBuf},
	ptr::null,
	sync::mpsc::{self, Receiver, SyncSender},
};
use windows_sys::Win32::{
	Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL},
	System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
	UI::{Controls as cc, Shell as sh, WindowsAndMessaging::SendMessageW},
};

/// プロセス共有のシステムイメージリスト。OS から借用し、変更・解放しません。
#[derive(Clone, Copy)]
pub(super) struct Images {
	/// LVS_SHAREIMAGELISTS 付きの一覧だけに貸す HIMAGELIST。
	pub(super) handle: isize,
	/// 照会中と取得失敗時のファイル画像。
	pub(super) file: i32,
	/// フォルダの標準画像。
	pub(super) folder: i32,
	/// リンクの矢印を示す一覧の状態ビットです。未要求または取得失敗時は 0 です。
	pub(super) link_overlay: u32,
}

/// 並べ替え前の列挙位置をキーに、要求中と取得済みを区別します。
#[derive(Default)]
struct Cache {
	/// タブの移動・更新前の画像は異なる世代に適用しません。
	key: Option<Key>,
	/// None はワーカーの応答待ちです。
	indices: HashMap<usize, Option<i32>>,
}

thread_local! {
	/// 一覧の同期描画中にのみ参照する UI スレッドのキャッシュ。
	static CACHE: RefCell<[Cache;3]> = RefCell::new(Default::default());
	/// UI スレッドでシステム画像に切り替え済みのときだけ使用します。
	static IMAGES: std::cell::Cell<Option<Images>> = const { std::cell::Cell::new(None) };
}

/// 実ファイルの照会と、関連付けだけを使う照会を区別します。
pub(super) enum Source {
	/// ローカルで列挙された実ファイルのパスです。
	File(PathBuf),
	/// 一覧で表示するローカルフォルダのパスです。
	Folder(PathBuf),
	/// 専用画像リストへの複製を必要とするツリーのローカルフォルダです。
	TreeFolder(PathBuf),
	/// サーバー上のファイルから取り出した拡張子だけを渡します。
	Extension(String),
}

/// 仮想一覧の座標と操作元を切り離した画像取得要求です。
struct Request<K> {
	/// 要求先の一覧と世代を示す識別子です。
	key: K,
	/// 列挙時の項目位置。
	index: usize,
	/// ワーカーが照会するパスまたは拡張子です。
	source: Source,
}

/// 一覧には画像番号、ツリーには専用画像の複製も渡します。
struct Completion<K> {
	/// 要求元の識別子です。
	key: K,
	/// 一覧の行番号またはツリーが発行した要求番号です。
	index: usize,
	/// システム小画像リストの画像番号です。
	icon: i32,
	/// 標準フォルダと異なるツリー画像だけを所有します。
	copy: Option<icons::StockIcon>,
}

/// 最大64件ずつを保持し、UI 終了時に通信路を閉じます。
pub(super) struct Loader<K = Key> {
	/// システム画像の初回取得結果。
	ready: Receiver<Images>,
	/// 照会待ちのパス。
	send: SyncSender<Request<K>>,
	/// 完了した画像番号と元の項目。
	results: Receiver<Completion<K>>,
}

//------------------------------------------------------------------------------
/** COM 初期化済みのワーカーで小画像番号を取得します。属性指定時は実ファイルを開きません。 */
//------------------------------------------------------------------------------
fn lookup(path: &Path, attributes: u32) -> Option<(isize, i32)> {
	let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
	let mut info = sh::SHFILEINFOW::default();
	let mut flags = sh::SHGFI_SMALLICON | sh::SHGFI_SYSICONINDEX;
	// 既知の属性を使い実体への不要な照会を防ぐ
	if attributes != 0 {
		flags |= sh::SHGFI_USEFILEATTRIBUTES;
	}
	// SAFETY: UTF-16 終端と出力構造体のバイト数を保証し、所有する HICON は要求しない。
	let handle = unsafe {
		sh::SHGetFileInfoW(
			name.as_ptr(),
			attributes,
			&mut info,
			size_of::<sh::SHFILEINFOW>() as u32,
			flags,
		)
	} as isize;
	(handle != 0 && info.iIcon >= 0).then_some((handle, info.iIcon))
}

//------------------------------------------------------------------------------
/** 標準画像を同じ小画像リストから取得し、links が真ならリンク用の重ね合わせ番号も照会します。 */
//------------------------------------------------------------------------------
fn defaults(links: bool) -> Option<Images> {
	let (handle, file) = lookup(Path::new("file"), FILE_ATTRIBUTE_NORMAL)?;
	let (other, folder) = lookup(Path::new("folder"), FILE_ATTRIBUTE_DIRECTORY)?;
	let mut link_overlay = 0;
	// 転送先の仮想一覧でのみ、ファイルの種類にリンク矢印を重ねる。
	if links {
		// SAFETY: シェル定義のリンク画像を指定するため、ファイル名は不要です。
		let index = unsafe { sh::SHGetIconOverlayIndexW(null(), sh::IDO_SHGIOI_LINK as i32) };
		// 一覧のオーバーレイ番号は 1 から 15 まで。
		if (1..=15).contains(&index) {
			link_overlay = (index as u32) << 8;
		}
	}
	(handle == other).then_some(Images {
		handle,
		file,
		folder,
		link_overlay,
	})
}

//------------------------------------------------------------------------------
/** 改名後の UI スレッドで該当世代の一件だけを外し、次回の可視範囲照会に委ねます。 */
//------------------------------------------------------------------------------
pub(super) fn forget(key: Key, index: usize) {
	CACHE.with_borrow_mut(|all| {
		let cache = &mut all[key.pane as usize];
		// 無効化する索引を通知元の世代に限定する
		if cache.key == Some(key) {
			cache.indices.remove(&index);
		}
	});
}

//------------------------------------------------------------------------------
/** 描画時はメモリだけを読み、準備前は従来の種類別画像に委ねます。 */
//------------------------------------------------------------------------------
pub(super) fn image(key: Key, index: usize, folder: bool) -> Option<i32> {
	let images = IMAGES.get()?;
	Some(CACHE.with_borrow(|all| {
		let cache = &all[key.pane as usize];
		// 現行の一覧で解決済みの画像を再利用する
		if cache.key == Some(key)
			&& let Some(&Some(value)) = cache.indices.get(&index)
		{
			return value;
		}
		// フォルダ固有の画像が届くまでは標準のフォルダを使う。
		if folder { images.folder } else { images.file }
	}))
}

impl<K: Send + 'static> Loader<K> {
	//--------------------------------------------------------------------------
	/** links で矢印の要否を指定します。専用スレッドの起動に失敗した場合は元の画像リストを維持します。 */
	//--------------------------------------------------------------------------
	pub(super) fn start(links: bool) -> io::Result<Self> {
		let (init, ready) = mpsc::sync_channel(1);
		let (send, requests) = mpsc::sync_channel::<Request<K>>(64);
		let (done, results) = mpsc::sync_channel(64);
		std::thread::Builder::new().spawn(move || {
			// SAFETY: 専用スレッドで COM を初期化し、成功時だけ同じスレッドで解放する。
			if unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) } < 0 {
				return;
			}
			// 起動直後はシェル側の画像リストがまだ利用できない場合がある。
			let images = defaults(links).or_else(|| {
				[50, 100, 200, 400, 800].into_iter().find_map(|delay| {
					std::thread::sleep(std::time::Duration::from_millis(delay));
					defaults(links)
				})
			});
			// 画像を準備でき、かつ表示先がまだ生存しているときにだけ照会を始める。
			if let Some(images) = images
				&& init.send(images).is_ok()
			{
				// 画面を閉じて通信路が切れるまで、到着した要求を順に処理する。
				for request in requests {
					let tree = matches!(request.source, Source::TreeFolder(_));
					// サーバーの名前を実在のパスとして扱わず、合成名の関連付けだけを調べる。
					let (found, fallback) = match request.source {
						Source::File(path) => (
							lookup(&path, 0).or_else(|| lookup(&path, FILE_ATTRIBUTE_NORMAL)),
							images.file,
						),
						Source::Extension(ext) => (
							lookup(Path::new(&format!("file.{ext}")), FILE_ATTRIBUTE_NORMAL),
							images.file,
						),
						Source::Folder(path) | Source::TreeFolder(path) => {
							(lookup(&path, 0), images.folder)
						}
					};
					let icon = found
						.filter(|(handle, _)| *handle == images.handle)
						.map_or(fallback, |(_, i)| i);
					// 遅延取得の可能性があるシェル画像の複製もワーカー上で完了させる。
					let copy = (tree && icon != images.folder)
						.then(|| icons::copy_folder(images.handle, icon))
						.flatten();
					let response = Completion {
						key: request.key,
						index: request.index,
						icon,
						copy,
					};
					// 表示先を失ったら残りの要求を破棄する。
					if done.send(response).is_err() {
						break;
					}
				}
			}
			// SAFETY: このスレッドでの CoInitializeEx 成功に対応する。
			unsafe {
				CoUninitialize();
			}
		})?;
		Ok(Self {
			ready,
			send,
			results,
		})
	}

	//--------------------------------------------------------------------------
	/** 初期化済みの画像情報を一度だけ取り出します。未完了や失敗時は待たずに None を返します。 */
	//--------------------------------------------------------------------------
	pub(super) fn ready(&self) -> Option<Images> {
		self.ready.try_recv().ok()
	}

	//--------------------------------------------------------------------------
	/** 世代 key の行 index に対する source の照会を予約します。満杯や終了時は待たずに false を返します。 */
	//--------------------------------------------------------------------------
	pub(super) fn request(&self, key: K, index: usize, source: Source) -> bool {
		self.send.try_send(Request { key, index, source }).is_ok()
	}

	//--------------------------------------------------------------------------
	/** 完了した世代、行位置と画像番号を返します。未完了や終了時は待たずに None を返します。 */
	//--------------------------------------------------------------------------
	pub(super) fn result(&self) -> Option<(K, usize, i32)> {
		let r = self.results.try_recv().ok()?;
		Some((r.key, r.index, r.icon))
	}
}

impl Loader<()> {
	//--------------------------------------------------------------------------
	/** ツリーの要求番号、システム画像番号と複製の所有権を返します。未完了や終了時は None です。 */
	//--------------------------------------------------------------------------
	pub(super) fn tree_result(&self) -> Option<(usize, i32, Option<icons::StockIcon>)> {
		let r = self.results.try_recv().ok()?;
		Some((r.index, r.icon, r.copy))
	}
}

impl Loader {
	//--------------------------------------------------------------------------
	/** ファイラー本体の各ペイン用に画像取得を開始します。起動失敗時は従来の画像を維持します。 */
	//--------------------------------------------------------------------------
	pub(super) fn new() -> io::Result<Self> {
		Self::start(false)
	}

	//------------------------------------------------------------------------------
	/** UI タイマーから完了を回収し、表示範囲だけを要求します。古い応答は破棄し、満杯なら次回に回します。 */
	//------------------------------------------------------------------------------
	pub(super) fn poll(&self, panes: &[Pane], count: usize) {
		// 準備が整ったときだけ従来画像から切り替える。
		if let Some(images) = self.ready() {
			IMAGES.set(Some(images));
		}
		// 共有リストがない場合は標準表示を続ける
		let Some(images) = IMAGES.get() else {
			return;
		};
		let mut dirty: [std::collections::HashSet<usize>; 3] = Default::default();
		CACHE.with_borrow_mut(|all| {
			// 未完了の照会は待たずに、届いた結果だけを適用する。
			while let Some((key, index, value)) = self.result() {
				let cache = &mut all[key.pane as usize];
				// 要求済みの同じ世代の枠にだけ結果を格納する
				if cache.key == Some(key)
					&& let Some(slot) = cache.indices.get_mut(&index)
				{
					*slot = Some(value);
					dirty[key.pane as usize].insert(index);
				}
			}
		});
		// 各ペインの可視範囲ごとに画像の要求をまとめる
		for (number, pane) in panes.iter().enumerate() {
			let list = pane.list;
			let kind = cc::LVSIL_SMALL as usize;
			// SAFETY: 一覧はすべて UI スレッド所有。システム画像は共有指定で借用し、ツリーとタブには触れない。
			unsafe {
				// 同じリストの再設定による描画を避ける
				if SendMessageW(list, cc::LVM_GETIMAGELIST, kind, 0) != images.handle {
					SendMessageW(list, cc::LVM_SETIMAGELIST, kind, images.handle);
				}
			}
			// 非表示や列挙中の一覧には画像を要求しない
			if number >= count || pane.pending || pane.request.is_some() || pane.order.is_empty() {
				continue;
			}
			// SAFETY: 有効な仮想一覧の可視範囲を同期照会する。
			let (first, lines) = unsafe {
				(
					SendMessageW(list, cc::LVM_GETTOPINDEX, 0, 0) as usize,
					SendMessageW(list, cc::LVM_GETCOUNTPERPAGE, 0, 0) as usize,
				)
			};
			let end = first
				.saturating_add(lines.saturating_add(1))
				.min(pane.order.len());
			// 可視行がなくなったら範囲参照を省く
			if first >= end {
				continue;
			}
			let id = pane.key.pane as usize;
			let folder = &pane.tabs[pane.current].path;
			let local = icons::local_path(folder);
			CACHE.with_borrow_mut(|all| {
				let cache = &mut all[id];
				// 世代交代と件数上限を境に古い画像番号を解放する
				if cache.key != Some(pane.key) || cache.indices.len() > 4096 {
					cache.indices.clear();
					cache.key = Some(pane.key);
				}
				// 可視範囲の行から対応する実体だけを照会する
				for &index in &pane.order[first..end] {
					let entry = &pane.entries[index];
					// ネットワークと着脱式媒体のフォルダには新たな照会を行わない。
					if (entry.is_dir && !local) || cache.indices.contains_key(&index) {
						continue;
					}
					let path = folder.join(&entry.name);
					// フォルダの照会失敗時にファイル画像へ切り替えない。
					let source = if entry.is_dir {
						Source::Folder(path)
					} else {
						Source::File(path)
					};
					// 予約枠を使い切ったときは次のタイマーで続きを試す。
					if !self.request(pane.key, index, source) {
						break;
					}
					cache.indices.insert(index, None);
				}
			});
			// 画像が届いた面だけに再描画を絞る
			if !dirty[id].is_empty() {
				// 現在見える行を順に更新対象と照合する
				for row in first..end {
					// 画像が変わった行だけを無効化する
					if dirty[id].contains(&pane.order[row]) {
						// SAFETY: 画像キャッシュの借用を終え、可視範囲内の更新対象だけを再描画する。
						unsafe {
							SendMessageW(list, cc::LVM_REDRAWITEMS, row, row as isize);
						}
					}
				}
			}
		}
	}
}

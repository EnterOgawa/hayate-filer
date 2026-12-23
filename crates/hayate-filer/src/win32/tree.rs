//------------------------------------------------------------------------------
/*!
 * - ファイル: tree.rs
 * - 概要: 共通のフォルダツリーを構築し、項目の選択をフォルダ移動に変換します。
 * - バージョン: 01.09.00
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
//------------------------------------------------------------------------------

mod images;

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf, Prefix};

use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::UI::Controls::{self as cc, HTREEITEM};
use windows_sys::Win32::UI::WindowsAndMessaging::{self as wm, SendMessageW};

use super::{Pane, icons};
use crate::listing::{Entry, Key, LIMIT, Scanner};

thread_local! {
	/// 同期通知の発生中だけ、現在地の自動展開と利用者の展開操作を区別します。
	static SYNCING: Cell<bool> = const { Cell::new(false) };
}

//------------------------------------------------------------------------------
/** ツリーの同期通知が自動展開によるものなら真です。親の通知処理で参照します。 */
//------------------------------------------------------------------------------
pub(super) fn syncing() -> bool {
	SYNCING.get()
}

/// 同じ親の中で小文字名順を保ち、大小文字だけ異なる別の項目も区別します。
type Name = (String, OsString);

/// ツリーが所有する項目の移動先と、既に追加した直下の枝です。
#[derive(Default)]
struct Branch {
	/// PC のみ空です。他は操作に使用する元の絶対パスです。
	path: PathBuf,
	/// 表示順に並べた直下の実項目。展開用の仮項目を含みません。
	children: BTreeMap<Name, HTREEITEM>,
	/// 初回の展開操作を可能にする仮項目。取得後は 0 です。
	placeholder: HTREEITEM,
	/// 固有画像の要求番号です。未照会の枝では 0 です。
	image_request: usize,
}

/// このツリー専用の列挙要求です。枝を削除すると同時に失効します。
struct Request {
	/// UI スレッドだけで参照する展開対象。
	parent: HTREEITEM,
	/// 項目ハンドルが再利用されても以前の結果を適用しない通し番号。
	generation: u64,
	/// 満杯で未送信の場合は次のタイマーで再試行します。
	sent: bool,
}

/// ドライブ文字ごとに、割当を確認した枝と初回から未接続の経路を区別します。
#[derive(Clone, Copy, Default)]
enum Drive {
	/// 一度も割当を確認していません。復元したタブの経路をそのまま表示します。
	#[default]
	Unknown,
	/// 割当済みで、PC 直下の枝をツリーから借用しています。
	Connected(HTREEITEM),
	/// 取り外しを確認しました。再接続まで一覧の同期で枝を作り直しません。
	Removed,
}

/// 左側の共通ツリー。選択変更では他の枝やその開閉状態を破棄しません。
#[derive(Default)]
pub(super) struct Tree {
	/// PC の項目。初回の同期時に作成します。
	pc: HTREEITEM,
	/// A から Z までの割当状態。共有パスは管理対象外です。
	drives: [Drive; 26],
	/// 現在地を含むドライブが外れた間だけ、再選択するパスを保持します。
	detached: Option<PathBuf>,
	/// アクティブな一覧が表示しているフォルダ。取り外し中は PC を選択します。
	current: HTREEITEM,
	/// 移動直後の列挙結果で直下を開く必要がある場合に真。
	waiting: bool,
	/// PC と全ての実項目。ハンドルの解放はツリーが行います。
	branches: HashMap<HTREEITEM, Branch>,
	/// 枝の展開とは別に、画面内のフォルダ画像を取得します。
	images: images::Loader,
	/// 一覧とは独立した上限付きの列挙窓口。最初の手動展開時に起動します。
	scanner: Option<Scanner>,
	/// 発行済みの最終世代。
	serial: u64,
	/// 応答待ちと送信待ちの要求。枝ごとに一件だけ保持します。
	requests: Vec<Request>,
}

impl Tree {
	//------------------------------------------------------------------------------
	/** UI スレッドで tree の position（client が真なら子の座標、偽なら画面座標、キーボード指定は -1）からパスと表示点を返します。PC は空パス、展開ボタン・行のない余白や失敗は None とし選択を保ちます。 */
	//------------------------------------------------------------------------------
	pub(super) fn menu_target(
		&self,
		tree: HWND,
		position: isize,
		client: bool,
	) -> Option<(PathBuf, POINT)> {
		use windows_sys::Win32::{Foundation::RECT, Graphics::Gdi};

		let mut point = POINT {
			x: position as i16 as i32,
			y: (position >> 16) as i16 as i32,
		};
		// キーボード操作ではマウス位置を参照しない。
		let item = if !client && position == -1 {
			let mut rect = RECT::default();
			// SAFETY: 同一スレッドのツリーに選択行を照会し、RECT 先頭に入力ハンドルを格納して同期で貸す。
			unsafe {
				let selected = SendMessageW(tree, cc::TVM_GETNEXTITEM, cc::TVGN_CARET as usize, 0);
				(&raw mut rect)
					.cast::<HTREEITEM>()
					.write_unaligned(selected);
				// 非表示の選択行ではメニューを開かない。
				if selected == 0
					|| SendMessageW(tree, cc::TVM_GETITEMRECT, 1, &raw mut rect as isize) == 0
				{
					return None;
				}
				point = POINT {
					x: rect.left,
					y: rect.bottom,
				};
				// 表示位置を特定できない場合は中止する。
				if Gdi::ClientToScreen(tree, &raw mut point) == 0 {
					return None;
				}
				selected
			}
		} else {
			let mut hit = cc::TVHITTESTINFO {
				pt: point,
				..Default::default()
			};
			// SAFETY: 画面座標の複製を変換し、所有するツリーへ照会中だけ結果の格納先を渡す。
			unsafe {
				// 短い親フォルダー名の左右も同じ行とし、展開ボタンや項目のない余白は除く。
				if (client && Gdi::ClientToScreen(tree, &raw mut point) == 0)
					|| (!client && Gdi::ScreenToClient(tree, &raw mut hit.pt) == 0)
					|| SendMessageW(tree, cc::TVM_HITTEST, 0, &raw mut hit as isize) == 0
					|| hit.flags & (cc::TVHT_ONITEM | cc::TVHT_ONITEMRIGHT | cc::TVHT_ONITEMINDENT)
						== 0
				{
					return None;
				}
			}
			hit.hItem
		};
		self.branches
			.get(&item)
			.map(|branch| (branch.path.clone(), point))
	}

	//------------------------------------------------------------------------------
	/** UI スレッドでツリー上の対象フォルダを取得し、PC、余白、展開ボタンは除外します。 */
	//------------------------------------------------------------------------------
	pub(super) fn drop_folder(&self, tree: HWND, point: POINT) -> Option<PathBuf> {
		let mut hit = cc::TVHITTESTINFO {
			pt: point,
			..Default::default()
		};
		// SAFETY: 所有するツリーの同期呼び出しの間だけ照会結果の書き込み先を渡す。
		unsafe { SendMessageW(tree, cc::TVM_HITTEST, 0, &raw mut hit as isize) };
		// 実際のフォルダを示さない位置へのドロップを除外する
		if hit.flags & cc::TVHT_ONITEM == 0 || hit.hItem == self.pc {
			return None;
		}
		self.branches
			.get(&hit.hItem)
			.map(|branch| branch.path.clone())
	}

	//------------------------------------------------------------------------------
	/** 配送済みの入力 msg により tree で現在地以外を選択したときだけ移動先を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn changed(&self, tree: HWND, msg: &wm::MSG) -> Option<PathBuf> {
		// 祖先の折り畳みで Windows が選択を移しても、展開ボタンでは一覧を移動しない
		if matches!(msg.message, wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK) {
			let mut hit = cc::TVHITTESTINFO {
				pt: POINT {
					x: msg.lParam as i16 as i32,
					y: (msg.lParam >> 16) as i16 as i32,
				},
				..Default::default()
			};
			// SAFETY: 所有スレッドで一覧と同じ親のツリーに一件の入出力領域を同期で渡す
			unsafe { SendMessageW(tree, cc::TVM_HITTEST, 0, &raw mut hit as isize) };
			// 余白、展開ボタン、行外のクリックは移動対象を持たない
			if hit.flags & cc::TVHT_ONITEM == 0 {
				return None;
			}
		}
		// SAFETY: 同一スレッドの有効なコントロールへ数値だけを送る
		let selected =
			unsafe { SendMessageW(tree, cc::TVM_GETNEXTITEM, cc::TVGN_CARET as usize, 0) };
		// PC と現在地はフォルダ移動の対象外とする
		if selected == self.pc || selected == self.current {
			return None;
		}
		self.branches.get(&selected).map(|node| node.path.clone())
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで tree のドライブを全割当 items に合わせ、失敗時は完了済みの変更を残します。 */
	//------------------------------------------------------------------------------
	pub(super) fn drives(&mut self, tree: HWND, items: &[(usize, u32)]) -> io::Result<()> {
		self.root(tree)?;
		// 文字ごとに増減を判定し、重複通知や種別の確定だけでは枝を作り直さない
		for (index, previous) in self.drives.into_iter().enumerate() {
			let present = items.iter().any(|&(letter, _)| letter == index);
			// 初回から未接続のパスは、割当が消滅したものとして扱わない
			match (previous, present) {
				(Drive::Unknown | Drive::Removed, true) => {
					let path = PathBuf::from(format!("{}:\\", char::from(b'A' + index as u8)));
					self.drives[index] = Drive::Connected(self.add(tree, self.pc, &path)?);
				}
				(Drive::Connected(handle), false) => {
					delete(tree, handle)?;
					let pc = self.branches.get_mut(&self.pc).expect("登録済みの PC");
					pc.children.retain(|_, child| *child != handle);
					self.forget(handle);
					self.drives[index] = Drive::Removed;
				}
				(Drive::Connected(_), true) | (Drive::Unknown | Drive::Removed, false) => {}
			}
		}
		// 取り外し時は PC へ、再接続時は現在地へ戻す。古い媒体の子は復元しない
		if let Some(path) = self.detached.take() {
			self.sync(tree, 0, &path, std::iter::empty(), false)?;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** path を選び、ready なら上限 limit 件の entries を反映します。取り外し中は PC を選びます。 */
	//------------------------------------------------------------------------------
	pub(super) fn sync<'a>(
		&mut self,
		tree: HWND,
		limit: usize,
		path: &Path,
		entries: impl ExactSizeIterator<Item = &'a Entry>,
		ready: bool,
	) -> io::Result<()> {
		// 不正な経路で既存の選択を変えない
		if !path.is_absolute() {
			return Err(io::Error::new(
				io::ErrorKind::InvalidInput,
				"ツリーには絶対パスが必要です。",
			));
		}
		self.root(tree)?;
		let mut target = self.pc;
		// 取り外し後に別のタブへ移動した場合は、再接続時に古い選択を復元しない
		if drive_index(path).is_some_and(|index| matches!(self.drives[index], Drive::Removed)) {
			self.detached = Some(path.to_owned());
		} else {
			self.detached = None;
			// 経路上の不足項目だけを補い、自動的に開く祖先の中身は列挙しない
			for ancestor in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
				target = self.add(tree, target, ancestor)?;
			}
		}
		let open = target != self.current || self.waiting;
		self.current = target;
		self.waiting = !ready && target != self.pc;
		let ready = ready && target != self.pc;
		// 読込中・失敗時の空配列で既存の枝を削除しない
		if ready {
			self.requests.retain(|request| request.parent != target);
			self.update(tree, target, entries, limit)?;
		}
		// 言語や面数だけの変更で閉じた枝を開き直さない
		if open {
			// 経路上の TVN_ITEMEXPANDINGW を利用者の列挙要求に変換しない
			let previous = SYNCING.replace(true);
			// SAFETY: 有効な項目を所有スレッドで指定する。通知先は値だけを参照する
			let selected = unsafe {
				let result =
					SendMessageW(tree, cc::TVM_SELECTITEM, cc::TVGN_CARET as usize, target);
				// 直下が確定する前に仮項目を現在地の内容として表示しない
				if ready {
					SendMessageW(tree, cc::TVM_EXPAND, cc::TVE_EXPAND as usize, target);
				}
				SendMessageW(tree, cc::TVM_ENSUREVISIBLE, 0, target);
				// 長い祖先名で自動スクロールしても、現在地の先頭が収まる場合は PC から見せる
				let mut area = windows_sys::Win32::Foundation::RECT::default();
				let indent = SendMessageW(tree, cc::TVM_GETINDENT, 0, 0) as usize;
				// 階層と名前が幅に収まる場合だけ横位置を整える
				if wm::GetClientRect(tree, &raw mut area) != 0
					&& indent * (path.ancestors().count() + 1) + 64 < area.right as usize
				{
					SendMessageW(tree, wm::WM_HSCROLL, wm::SB_LEFT as usize, 0);
				}
				result
			};
			SYNCING.set(previous);
			// 選択に失敗しても作成済みの対応表を壊さない
			if selected == 0 {
				return Err(io::Error::other("現在のフォルダをツリーで選択できません。"));
			}
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 手動展開した parent の照会を予約します。起動不能や満杯時は折り畳んで再試行を可能にします。 */
	//------------------------------------------------------------------------------
	pub(super) fn expand(&mut self, tree: HWND, parent: HTREEITEM) -> io::Result<()> {
		// PC、仮項目、削除済みの枝、照会中の同一項目は列挙しない
		if parent == self.pc
			|| !self.branches.contains_key(&parent)
			|| self.requests.iter().any(|request| request.parent == parent)
		{
			return Ok(());
		}
		// 全ての UI 操作で使う一覧のワーカーを、ツリーの共有先照会で占有しない
		if self.scanner.is_none() {
			self.scanner = Scanner::new().ok();
		}
		// 列挙中・送信待ちを合わせた上限で、連続展開による蓄積を防ぐ
		if self.scanner.is_none() || self.requests.len() >= 16 {
			collapse(tree, parent);
			return Ok(());
		}
		self.serial = self
			.serial
			.checked_add(1)
			.ok_or_else(|| io::Error::other("ツリーの世代上限"))?;
		self.requests.push(Request {
			parent,
			generation: self.serial,
			sent: false,
		});
		self.submit();
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 満杯で送れなかった要求を投入順に再試行します。待機は UI スレッドに持ち込みません。 */
	//------------------------------------------------------------------------------
	fn submit(&mut self) {
		// 手動操作の前はワーカーを必要としない
		let Some(scanner) = &self.scanner else { return };
		// 専用の通信路のためペインとタブは固定し、世代から UI 内の宛先を復元する
		for request in self.requests.iter_mut().filter(|request| !request.sent) {
			let key = Key {
				pane: 0,
				tab: 0,
				generation: request.generation,
			};
			request.sent = scanner.request(key, self.branches[&request.parent].path.clone());
			// 一件が満杯なら後続も次のタイマーまで保留する
			if !request.sent {
				break;
			}
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで tree の列挙を回収し、画像割当後は先頭 count 面のタブも照会します。画像失敗時は標準表示を保ちます。 */
	//------------------------------------------------------------------------------
	pub(super) fn poll(
		&mut self,
		tree: HWND,
		panes: &mut [Pane],
		count: usize,
		icons: Option<&icons::Icons>,
	) -> io::Result<()> {
		// 完了済みだけを回収し、削除済み・更新済みの枝の応答は破棄する
		while let Some((key, result)) = self.scanner.as_ref().and_then(Scanner::poll) {
			let position = self
				.requests
				.iter()
				.position(|request| request.generation == key.generation);
			// 応答前に枝が変わった場合は以前のハンドルを使用しない
			let Some(position) = position else { continue };
			let parent = self.requests.remove(position).parent;
			// 遅れて届いた結果でも利用者が閉じた枝を自動では開かない
			match result {
				Ok(entries) => self.update(tree, parent, entries.iter(), LIMIT)?,
				Err(_) => collapse(tree, parent),
			}
		}
		self.submit();
		// 共用の私有画像リストを割り当ててから、ツリーとタブの画像を追加する。
		if let Some(icons) = icons {
			self.images
				.poll(tree, &mut self.branches, panes, count, icons);
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** PC を一度だけ作成します。追加できなければ未作成のままエラーを返します。 */
	//------------------------------------------------------------------------------
	fn root(&mut self, tree: HWND) -> io::Result<()> {
		// 起動時の経路追加とドライブ取得の到着順に依存しない
		if self.pc == 0 {
			self.pc = insert(
				tree,
				cc::TVI_ROOT,
				cc::TVI_FIRST,
				"PC".as_ref(),
				icons::PC_IMAGE,
			)?;
			self.branches.insert(self.pc, Branch::default());
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** path の枝を再利用するか、parent 内の名前順に挿入します。失敗時は既存の枝を残します。 */
	//------------------------------------------------------------------------------
	fn add(&mut self, tree: HWND, parent: HTREEITEM, path: &Path) -> io::Result<HTREEITEM> {
		let (name, image) = label(path);
		let key = (name.to_string_lossy().to_lowercase(), name);
		let parent_node = &self.branches[&parent];
		// 開閉状態や取得済みの子孫を保持する
		if let Some(&handle) = parent_node.children.get(&key) {
			return Ok(handle);
		}
		let after = parent_node
			.children
			.range(..&key)
			.next_back()
			.map_or(cc::TVI_FIRST, |(_, &handle)| handle);
		let handle = insert(tree, parent, after, &key.1, image)?;
		// Win32 は実際の子が一件もないと展開できないため、読込前の仮項目を一件置く
		let placeholder = insert(tree, handle, cc::TVI_FIRST, "…".as_ref(), 0)?;
		self.branches.insert(
			handle,
			Branch {
				path: path.to_path_buf(),
				placeholder,
				..Default::default()
			},
		);
		let parent_node = self.branches.get_mut(&parent).expect("登録済みの親項目");
		parent_node.children.insert(key, handle);
		// 最初の実項目を追加した時点で「…」を取り除く
		remove_placeholder(tree, parent_node)?;
		Ok(handle)
	}

	//------------------------------------------------------------------------------
	/** parent 直下だけを照合します。列挙上限以降の既存項目や、現在地への経路は保持します。 */
	//------------------------------------------------------------------------------
	fn update<'a>(
		&mut self,
		tree: HWND,
		parent: HTREEITEM,
		entries: impl ExactSizeIterator<Item = &'a Entry>,
		limit: usize,
	) -> io::Result<()> {
		let folder = self.branches[&parent].path.clone();
		let mut live = HashSet::new();
		// 表示列の並べ替えとは独立に、フォルダを名前順へ統合する
		let count = entries.len();
		// 現在も存在するフォルダの枝を集める
		for item in entries.filter(|item| item.is_dir) {
			live.insert(self.add(tree, parent, &folder.join(&item.name))?);
		}
		// 先行して開いた祖先の応答が遅れても、移動後の現在地の枝まで消さない
		if parent != self.current
			&& let Some(current) = self.branches.get(&self.current)
		{
			live.extend(
				self.branches[&parent]
					.children
					.values()
					.copied()
					.filter(|child| current.path.starts_with(&self.branches[child].path)),
			);
		}
		let node = self.branches.get_mut(&parent).expect("登録済みの親項目");
		remove_placeholder(tree, node)?;
		// 上限に届いた結果だけでは消滅を判定できない
		if count < limit {
			let mut removed = Vec::new();
			node.children.retain(|_, child| {
				let keep = live.contains(child);
				// 削除する枝のハンドルを対応表から外した後に回収する
				if !keep {
					removed.push(*child);
				}
				keep
			});
			// 直下から消えた枝だけを削除し、他の展開状態は変更しない
			for child in removed {
				delete(tree, child)?;
				self.forget(child);
			}
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 削除済みの child と全子孫の列挙要求を失効させ、現在地が含まれればパスだけを退避します。 */
	//------------------------------------------------------------------------------
	fn forget(&mut self, child: HTREEITEM) {
		let mut stack = vec![child];
		// OS が親と共に破棄した子孫の照合情報を再帰を使わずに解放する
		while let Some(handle) = stack.pop() {
			self.requests.retain(|req| req.parent != handle);
			// 遅れて到着した結果を、同じハンドルを再利用した別の枝に反映しない
			if let Some(branch) = self.branches.remove(&handle) {
				stack.extend(branch.children.into_values());
				// 現在地のドライブが外れた場合は、無効になった選択を引き継がない
				if handle == self.current {
					self.current = 0;
					self.detached = Some(branch.path);
				}
			}
		}
	}
}

//------------------------------------------------------------------------------
/** path の通常・拡張形式のドライブ文字を A 起点の番号へ変換します。UNC などは None です。 */
//------------------------------------------------------------------------------
pub(super) fn drive_index(path: &Path) -> Option<usize> {
	// 共有名やデバイス名をドライブの増減に連動させない
	if let Some(Component::Prefix(prefix)) = path.components().next()
		&& let Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) = prefix.kind()
	{
		return Some(usize::from(letter.to_ascii_uppercase() - b'A'));
	}
	None
}

//------------------------------------------------------------------------------
/** ドライブのルートは大文字の文字とコロンで、それ以外は元の項目名または共有名で表示します。 */
//------------------------------------------------------------------------------
fn label(path: &Path) -> (OsString, i32) {
	// フォルダには選択時に開いたフォルダの画像を使う
	if let Some(name) = path.file_name() {
		return (name.to_owned(), 0);
	}
	// 通常のドライブと長いパスのドライブに同じ画像番号を割り当てる
	if let Some(index) = drive_index(path) {
		return (
			format!("{}:", char::from(b'A' + index as u8)).into(),
			icons::drive_image(index),
		);
	}
	(path.as_os_str().to_owned(), 0)
}

//------------------------------------------------------------------------------
/** 未取得を示す仮項目を消去します。失敗時は枝にそのハンドルを残します。 */
//------------------------------------------------------------------------------
fn remove_placeholder(tree: HWND, node: &mut Branch) -> io::Result<()> {
	// 実項目のないフォルダは子なしへ確定し、展開ボタンも消す
	if node.placeholder != 0 {
		delete(tree, node.placeholder)?;
		node.placeholder = 0;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 所有スレッド上で登録済みの項目を子孫と共に削除し、失敗を呼び出し元へ返します。 */
//------------------------------------------------------------------------------
fn delete(tree: HWND, handle: HTREEITEM) -> io::Result<()> {
	// SAFETY: このツリーが所有する実項目または仮項目のハンドルだけを渡す
	if unsafe { SendMessageW(tree, cc::TVM_DELETEITEM, 0, handle) } == 0 {
		return Err(io::Error::other("フォルダツリーの項目を削除できません。"));
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 読み込みを再試行できるように、子の内容を破棄せず対象の枝だけを折り畳みます。 */
//------------------------------------------------------------------------------
fn collapse(tree: HWND, handle: HTREEITEM) {
	// SAFETY: 登録済みの項目に値だけを送る。既に閉じている場合もそのままでよい
	unsafe { SendMessageW(tree, cc::TVM_EXPAND, cc::TVE_COLLAPSE as usize, handle) };
}

//------------------------------------------------------------------------------
/** 親の指定位置に一件追加し、ツリー所有の項目を返します。失敗時は既存の項目を残します。 */
//------------------------------------------------------------------------------
fn insert(
	tree: HWND,
	parent: HTREEITEM,
	after: HTREEITEM,
	name: &std::ffi::OsStr,
	image: i32,
) -> io::Result<HTREEITEM> {
	let mut label: Vec<_> = name.encode_wide().chain([0]).collect();
	let mut item = cc::TVINSERTSTRUCTW {
		hParent: parent,
		hInsertAfter: after,
		Anonymous: cc::TVINSERTSTRUCTW_0 {
			item: cc::TVITEMW {
				mask: cc::TVIF_TEXT | cc::TVIF_IMAGE | cc::TVIF_SELECTEDIMAGE,
				pszText: label.as_mut_ptr(),
				iImage: image,
				// 標準フォルダだけを選択時に開いた絵柄に替える
				iSelectedImage: if image == 0 { icons::OPEN_IMAGE } else { image },
				..Default::default()
			},
		},
	};
	// SAFETY: 同一スレッドのツリーが同期呼出し中に構造体と NUL 終端の表示文字列を複製する
	let handle = unsafe { SendMessageW(tree, cc::TVM_INSERTITEMW, 0, &raw mut item as isize) };
	// NULL 項目を後続の親や選択対象にしない
	if handle == 0 {
		return Err(io::Error::other("フォルダツリーに項目を追加できません。"));
	}
	Ok(handle)
}

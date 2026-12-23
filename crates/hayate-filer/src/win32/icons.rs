//------------------------------------------------------------------------------
/*!
 * - ファイル: icons.rs
 * - 概要: Windows の標準アイコンと各コントロールで共用するイメージリストを管理します。
 * - バージョン: 01.07.00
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

use std::cell::Cell;
use std::ffi::c_void;
use std::io;
use std::path::{Component, Path, Prefix};
use std::ptr::{NonNull, null};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::UI::Controls as cc;
use windows_sys::Win32::UI::Shell;
use windows_sys::Win32::UI::WindowsAndMessaging::{
	CopyImage, DestroyIcon, GetSystemMetrics, HICON, IMAGE_ICON, IsWindow, SM_CXSMICON,
	SM_CYSMICON, SendMessageW,
};

use super::tools::{self, Glyph, ICON_SIZE};

/// ロック済みタブに表示する鍵付きフォルダのイメージリスト内の位置です。
pub(super) const LOCKED_IMAGE: i32 = 2 + FILE_TYPES.len() as i32;
/// 展開または選択されたフォルダ画像のイメージリスト内の位置です。
pub(super) const OPEN_IMAGE: i32 = LOCKED_IMAGE + 1;
/// 左ツリーの PC 項目に表示する画像の位置です。
pub(super) const PC_IMAGE: i32 = OPEN_IMAGE + 1;

// GetDriveTypeW の戻り値。媒体待ちやネットワークアクセスがない種類だけ照会する。
const DRIVE_FIXED: u32 = 3;
const DRIVE_RAMDISK: u32 = 6;
const DRIVE_COUNT: usize = 26;

thread_local! {
	/// 起動時のドライブ照会結果です。画像の設定前は照会可能なドライブを持ちません。
	static LOCAL_DRIVES: Cell<u32> = const { Cell::new(0) };
}

// PC の直後に A～Z を並べ、範囲外の番号用に汎用画像を一件置く。
const FIRST_DRIVE_IMAGE: i32 = PC_IMAGE + 1;
const GENERIC_DRIVE_IMAGE: i32 = FIRST_DRIVE_IMAGE + DRIVE_COUNT as i32;
// 既存の画像の後ろにフォルダリンク、ファイルリンクの順に置く。
const LINK_FOLDER_IMAGE: i32 = GENERIC_DRIVE_IMAGE + 1;
const LINK_FILE_IMAGE: i32 = LINK_FOLDER_IMAGE + 1;
/// UNC 共有のルートに使うネットワークドライブ画像の位置です。
pub(super) const SHARE_IMAGE: i32 = LINK_FILE_IMAGE + 1;

// 黄色いフォルダと区別できるよう、右下の錠を不透明な濃青にする。
const LOCK_COLOR: u32 = 0xff13_3b76;
const LOCK_OFFSET: usize = 4;
// オーバーレイ番号1を INDEXTOOVERLAYMASK と同じ方法で指定する。
const LOCK_OVERLAY_MASK: u32 = 1 << 8;
const LOCK_GLYPH: Glyph = [
	b"............",
	b"....####....",
	b"...##..##...",
	b"...##..##...",
	b"...##..##...",
	b"..########..",
	b"..###..###..",
	b"..###..###..",
	b"..####.###..",
	b"..########..",
	b"..########..",
	b"............",
];

/// 共有されていないアイコンを一つ所有し、`DestroyIcon` で解放します。
pub(super) struct StockIcon(
	/// 呼出し元に所有権が移された、非 NULL のハンドル。
	NonNull<c_void>,
);

// SAFETY: HICON はプロセス内のハンドルで生成スレッドに依存しない。移動で所有権も移り、
// worker は譲渡後にハンドルを使用しない。
unsafe impl Send for StockIcon {}

//------------------------------------------------------------------------------
/** list の index 番を複製します。シェル画像はワーカーで、私有画像は UI スレッドで扱い、失敗時は None を返します。 */
//------------------------------------------------------------------------------
pub(super) fn copy_folder(list: cc::HIMAGELIST, index: i32) -> Option<StockIcon> {
	// SAFETY: 呼び出し中有効な小画像リストと対応する番号を同期参照し、取得した複製だけを所有する。
	let icon = unsafe { cc::ImageList_GetIcon(list, index, cc::ILD_NORMAL) };
	NonNull::new(icon).map(StockIcon)
}

//------------------------------------------------------------------------------
/** UI スレッドで既知の固定ドライブと RAM ディスクの絶対パスだけに画像照会を許します。 */
//------------------------------------------------------------------------------
pub(super) fn local_path(path: &Path) -> bool {
	// UNC、デバイス、相対パスではネットワークや媒体への新たなアクセスを起こさない。
	if path.is_absolute()
		&& let Some(Component::Prefix(prefix)) = path.components().next()
		&& let Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) = prefix.kind()
	{
		return LOCAL_DRIVES.get() & (1 << (drive.to_ascii_uppercase() - b'A')) != 0;
	}
	false
}

impl Drop for StockIcon {
	//------------------------------------------------------------------------------
	/** 所有するアイコンを一度だけ解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 取得した HICON を一度だけ解放する。呼び出し元は参照するボタンを先に破棄する。
		unsafe { DestroyIcon(self.0.as_ptr()) };
	}
}

/// 作成 API から取得したイメージリストを所有します。
struct ImageList(
	/// Windows へ貸し出す、0 以外のリストハンドル。
	cc::HIMAGELIST,
);

impl Drop for ImageList {
	//------------------------------------------------------------------------------
	/** 全利用先の破棄後にイメージリストを解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: Win32 API から所有権を取得したリストを一度だけ破棄する。
		unsafe { cc::ImageList_Destroy(self.0) };
	}
}

/// ウィンドウの子コントロールに貸し出す表示資源を所有します。
/// worker で作成してから UI スレッドへ所有権を移し、子の破棄後に解放します。
pub(super) struct Icons {
	/// フォルダ、ファイル、リンク、およびツリーの PC と各ドライブの画像を共用します。
	list: ImageList,
	/// アイコン照会のために接続や媒体待ちを伴わないドライブのビット集合です。
	local_drives: u32,
	/// 不明、着脱可能、固定、ネットワーク、光学、RAM の順のドライブ画像。
	drives: [StockIcon; 6],
	/// A～Z の各ドライブルートから取得した固有画像。取得できなかった位置は未設定です。
	drive_icons: [Option<StockIcon>; DRIVE_COUNT],
	/// フォルダやドライブの画像へ重ねる濃青色の錠です。
	badge: Option<StockIcon>,
}

impl Icons {
	//------------------------------------------------------------------------------
	/** UI スレッドで items に対応する画像だけを更新します。旧ボタンが参照する画像は交換先の next にボタン更新完了まで保持し、複製失敗時はツリーの旧画像を残します。 */
	//------------------------------------------------------------------------------
	pub(super) fn refresh_drives(&mut self, next: &mut Self, items: &[(usize, u32)]) {
		self.local_drives = next.local_drives;
		LOCAL_DRIVES.set(self.local_drives);
		std::mem::swap(&mut self.drive_icons, &mut next.drive_icons);
		// フォルダやタブが参照中の画像番号は変えない。
		for &(index, kind) in items {
			let icon = self.drive(index, kind);
			// SAFETY: 初期化済みの固定スロットへ生存中のアイコンを同期的に複製する。
			unsafe { cc::ImageList_ReplaceIcon(self.list.0, drive_image(index), icon) };
		}
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで共用の私有リストへ icon を追加します。既存の番号は変えず、失敗時は None です。 */
	//------------------------------------------------------------------------------
	pub(super) fn add_folder(&self, icon: &StockIcon) -> Option<i32> {
		// SAFETY: リストと画像はともに有効で、同期呼び出し中に複製する。OS のリストは変更しない。
		let index = unsafe { cc::ImageList_ReplaceIcon(self.list.0, -1, icon.0.as_ptr()) };
		(index >= 0).then_some(index)
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで取得済みの画像 index に錠を重ねます。合成失敗時は標準の鍵付き画像を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn locked_tab(&self, index: i32) -> i32 {
		let mut width = 0;
		let mut height = 0;
		// SAFETY: 所有中の私有リストの寸法だけを同期取得し、OS のシェルには照会しない。
		if unsafe { cc::ImageList_GetIconSize(self.list.0, &mut width, &mut height) } == 0 {
			return LOCKED_IMAGE;
		}
		self.badge
			.as_ref()
			.and_then(|badge| {
				locked_folder(&copy_folder(self.list.0, index)?, badge, width, height)
			})
			.and_then(|merged| self.add_folder(&merged))
			.unwrap_or(LOCKED_IMAGE)
	}

	//------------------------------------------------------------------------------
	/**
	 * `tree`、`lists`、`tabs` に同じイメージリストを割り当てます。
	 *
	 * # Errors
	 *
	 * コントロールが無効なら設定前に `Err` を返します。設定失敗時は以前の割り当てに戻します。
	 *
	 * # Notes
	 *
	 * 所有 UI スレッドで呼び出します。一覧には `LVS_SHAREIMAGELISTS` が必要です。
	 * 各コントロールの破棄が済むまで、この所有値を保持します。
	 */
	//------------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "契約コメントをタブで字下げします。"
	)]
	pub(super) fn attach(&self, tree: HWND, lists: &[HWND], tabs: &[HWND]) -> io::Result<()> {
		let controls = std::iter::once((
			tree,
			cc::TVM_SETIMAGELIST,
			cc::TVM_GETIMAGELIST,
			cc::TVSIL_NORMAL as usize,
		))
		.chain(lists.iter().map(|&list| {
			(
				list,
				cc::LVM_SETIMAGELIST,
				cc::LVM_GETIMAGELIST,
				cc::LVSIL_SMALL as usize,
			)
		}))
		.chain(
			tabs.iter()
				.map(|&tab| (tab, cc::TCM_SETIMAGELIST, cc::TCM_GETIMAGELIST, 0)),
		);
		// SAFETY: IsWindow は値として渡した HWND の有効性を照会する。
		let has_invalid_handle = controls
			.clone()
			.any(|(handle, ..)| unsafe { IsWindow(handle) == 0 });
		// 無効な入力で途中まで割り当てることを避ける
		if has_invalid_handle {
			return Err(io::Error::other("アイコンの設定先が無効です。"));
		}
		let mut previous = Vec::with_capacity(1 + lists.len() + tabs.len());
		// ツリーと、すべての一覧およびタブへの設定を確認する
		for (handle, set, get, kind) in controls {
			// SAFETY: 有効な自画面のコントロールに、所有中のイメージリストを同期的に貸す。
			let old = unsafe { SendMessageW(handle, set, kind, self.list.0) };
			previous.push((handle, set, kind, old));
			// SAFETY: 同じコントロールに設定済みのハンドル値だけを照会する。
			let actual = unsafe { SendMessageW(handle, get, kind, 0) };
			// 一部だけでリストを参照しないよう、失敗箇所までの更新を戻す
			if actual != self.list.0 {
				// 更新順の逆順で旧リストに戻す
				for (handle, set, kind, old) in previous.into_iter().rev() {
					// SAFETY: 設定前にコントロールから取得した、解放していないハンドルを戻す。
					unsafe { SendMessageW(handle, set, kind, old) };
				}
				return Err(io::Error::other("イメージリストを設定できません。"));
			}
		}
		LOCAL_DRIVES.set(self.local_drives);
		Ok(())
	}

	//------------------------------------------------------------------------------
	/**
	 * `index`（A の 0 から Z の 25）に対応するドライブ画像を返します。
	 * 固有画像を取得できなかった場合は `GetDriveTypeW` が返した `drive_type` を使います。
	 *
	 * # Returns
	 *
	 * ボタンへ設定できる借用ハンドルです。種類を判別できない場合は汎用ドライブ画像を返します。
	 * ボタンが参照している間はこの所有値を保持します。
	 */
	//------------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "契約コメントをタブで字下げします。"
	)]
	pub(super) fn drive(&self, index: usize, drive_type: u32) -> HICON {
		self.drive_icon(index, drive_type).0.as_ptr()
	}

	//------------------------------------------------------------------------------
	/** `index` の固有画像、または `drive_type` に対応する種別画像を借用します。 */
	//------------------------------------------------------------------------------
	fn drive_icon(&self, index: usize, drive_type: u32) -> &StockIcon {
		// GetDriveTypeW の 0 と 1 はどちらも汎用画像。2 から 6 は配列の並びに対応する。
		let kind_index = drive_type.saturating_sub(1) as usize;
		let fallback = self.drives.get(kind_index).unwrap_or(&self.drives[0]);
		self.drive_icons
			.get(index)
			.and_then(Option::as_ref)
			.unwrap_or(fallback)
	}

	//------------------------------------------------------------------------------
	/**
	 * タイトル用の製品アイコンを返します。
	 *
	 * # Returns
	 *
	 * 実行モジュールの共有ハンドルです。取得できなかった場合は NULL です。
	 */
	//------------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "契約コメントをタブで字下げします。"
	)]
	pub(super) fn title(&self) -> HICON {
		super::frame::app_icon(true)
	}
}

//------------------------------------------------------------------------------
/**
 * 起動時のワーカーでフォルダ、ファイル、リンク、ロック済みタブ、PC、ドライブの画像を準備します。
 *
 * # Arguments
 *
 * - `items`: ドライブ番号（A が 0）と `GetDriveTypeW` の値の組。呼び出し中だけ借用します。
 *
 * # Returns
 *
 * UI へ移動できる所有値を返します。フォルダ固有の画像は UI で準備済み画像の末尾へ追加します。
 *
 * # Errors
 *
 * 必須画像または共用イメージリストの作成に失敗すると `Err` を返し、取得済み資源を解放します。
 * 各画像を取得できない場合は代替画像を使います。錠を重ねられない場合は錠単体を試します。
 * リンク矢印付きの画像を取得できない場合は、対応する標準画像を格納します。
 */
//------------------------------------------------------------------------------
pub(super) fn load(items: &[(usize, u32)]) -> io::Result<Icons> {
	let drives = [
		load_stock(Shell::SIID_DRIVEUNKNOWN)?,
		load_stock(Shell::SIID_DRIVEREMOVE)?,
		load_stock(Shell::SIID_DRIVEFIXED)?,
		load_stock(Shell::SIID_DRIVENET)?,
		load_stock(Shell::SIID_DRIVECD)?,
		load_stock(Shell::SIID_DRIVERAM)?,
	];
	let folder = load_stock(Shell::SIID_FOLDER)?;
	let file = load_stock(Shell::SIID_DOCNOASSOC)?;
	// ツリーで開いたフォルダの画像が取得できない場合は通常のフォルダを使う。
	let open_folder = load_stock(Shell::SIID_FOLDEROPEN).ok();
	// SAFETY: ポインターを渡さず、シェルの小アイコンと同じシステム寸法を取得する。
	let (width, height) = unsafe { (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON)) };
	let list = create_list(width, height, SHARE_IMAGE + 1)?;
	append_icon(&list, &folder)?;
	append_icon(&list, &file)?;
	// 先頭二件はフォルダと汎用ファイル。種別画像がない OS でも添字を崩さない
	for (id, _) in FILE_TYPES {
		let icon = load_stock(*id).ok();
		append_icon(&list, icon.as_ref().unwrap_or(&file))?;
	}
	let badge = tools::create(LOCK_GLYPH, LOCK_COLOR, LOCK_OFFSET)
		.ok()
		.and_then(NonNull::new)
		.map(StockIcon);
	let locked = badge
		.as_ref()
		.and_then(|badge| locked_folder(&folder, badge, width, height));
	// 合成に失敗した場合は濃青の錠だけを表示し、使える画像がなければフォルダに戻す。
	append_icon(&list, locked.as_ref().or(badge.as_ref()).unwrap_or(&folder))?;
	append_icon(&list, open_folder.as_ref().unwrap_or(&folder))?;
	let computer = load_stock(Shell::SIID_DESKTOPPC).ok();
	append_icon(&list, computer.as_ref().unwrap_or(&folder))?;
	let icons = Icons {
		list,
		local_drives: items
			.iter()
			.filter(|&&(index, kind)| {
				index < DRIVE_COUNT && matches!(kind, DRIVE_FIXED | DRIVE_RAMDISK)
			})
			.fold(0, |mask, &(index, _)| mask | (1 << index)),
		drives,
		drive_icons: load_drive_icons(items),
		badge,
	};
	let mut kinds = [0; DRIVE_COUNT];
	// ドライブ情報を文字順の固定位置に対応付け、割当のない位置は汎用画像を使う。
	for &(index, kind) in items {
		// 範囲内の入力だけを受け入れ、画像位置のずれを防ぐ。
		if let Some(slot) = kinds.get_mut(index) {
			*slot = kind;
		}
	}
	// ドライブバーと同じ画像を A～Z の順に複製する。
	for (index, kind) in kinds.into_iter().enumerate() {
		append_icon(&icons.list, icons.drive_icon(index, kind))?;
	}
	append_icon(&icons.list, &icons.drives[0])?;
	let link_folder = load_stock_with_flags(Shell::SIID_FOLDER, Shell::SHGSI_LINKOVERLAY);
	let link_file = load_stock_with_flags(Shell::SIID_DOCNOASSOC, Shell::SHGSI_LINKOVERLAY);
	append_icon(&icons.list, link_folder.as_ref().unwrap_or(&folder))?;
	append_icon(&icons.list, link_file.as_ref().unwrap_or(&file))?;
	// 共有ルートには取得済みのネットワーク種別画像を使い、共有先へ接続しない。
	append_icon(&icons.list, &icons.drives[3])?;
	Ok(icons)
}

//------------------------------------------------------------------------------
/**
 * `index`（A の 0 から Z の 25）に対応するツリー画像の位置を返します。
 * 範囲外の番号には汎用ドライブ画像の位置を返します。
 */
//------------------------------------------------------------------------------
pub(super) fn drive_image(index: usize) -> i32 {
	// 有効でない番号にも、作成済みの画像位置だけを返す。
	if index >= DRIVE_COUNT {
		return GENERIC_DRIVE_IMAGE;
	}
	FIRST_DRIVE_IMAGE + index as i32
}

//------------------------------------------------------------------------------
/**
 * リンク矢印付きの標準画像の位置を返します。
 * `dir` が `true` のときはフォルダ、`false` のときはファイルの画像を指定します。
 */
//------------------------------------------------------------------------------
pub(super) fn link_index(dir: bool) -> i32 {
	// リンク先の種類に対応する位置を選ぶ。
	if dir {
		LINK_FOLDER_IMAGE
	} else {
		LINK_FILE_IMAGE
	}
}

//------------------------------------------------------------------------------
/**
 * `width`、`height` ピクセルで `capacity` 件を予約したイメージリストを生成します。
 * 作成できなければエラーを、成功時は解放を管理する所有値を返します。
 */
//------------------------------------------------------------------------------
fn create_list(width: i32, height: i32, capacity: i32) -> io::Result<ImageList> {
	// SAFETY: シェルの小アイコンに合わせた寸法と、格納予定件数を値で渡す。
	let handle =
		unsafe { cc::ImageList_Create(width, height, cc::ILC_COLOR32 | cc::ILC_MASK, capacity, 1) };
	// NULL のリストを後続の処理に使わない。
	if handle == 0 {
		return Err(io::Error::other("イメージリストを作成できません。"));
	}
	Ok(ImageList(handle))
}

//------------------------------------------------------------------------------
/**
 * 所有中の `icon` を `list` の末尾にコピーします。追加できなければエラーを返します。
 */
//------------------------------------------------------------------------------
fn append_icon(list: &ImageList, icon: &StockIcon) -> io::Result<()> {
	// SAFETY: リストとアイコンは所有中で、API は同期的に画像データをコピーする。
	let index = unsafe { cc::ImageList_ReplaceIcon(list.0, -1, icon.0.as_ptr()) };
	// アイコン番号と用途の対応が崩れたリストは使用しない。
	if index == -1 {
		return Err(io::Error::other("標準アイコンをリストに追加できません。"));
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * `folder` に `badge` を重ね、`width`、`height` の所有アイコンを返します。
 * 合成できなければ `None` を返し、作成した一時資源は解放します。
 */
//------------------------------------------------------------------------------
fn locked_folder(
	folder: &StockIcon,
	badge: &StockIcon,
	width: i32,
	height: i32,
) -> Option<StockIcon> {
	// 小アイコンが標準の16ピクセルと異なる場合だけ、合成先と同じ寸法の画像を作る。
	let scaled = if (width, height) != (ICON_SIZE as i32, ICON_SIZE as i32) {
		// SAFETY: 既存アイコンを複製し、共有や元の削除を指定するフラグは渡さない。
		let resized = unsafe { CopyImage(badge.0.as_ptr(), IMAGE_ICON, width, height, 0) };
		Some(StockIcon(NonNull::new(resized)?))
	} else {
		None
	};
	let images = create_list(width, height, 2).ok()?;
	append_icon(&images, folder).ok()?;
	append_icon(&images, scaled.as_ref().unwrap_or(badge)).ok()?;
	// SAFETY: 錠を格納した位置は1。一時リスト上でフォルダに重ねて使えるようにする。
	let registered = unsafe { cc::ImageList_SetOverlayImage(images.0, 1, 1) };
	// 合成に失敗した場合は呼出し元の単独の鍵画像へ切り替える。
	if registered == 0 {
		return None;
	}
	// SAFETY: 有効なフォルダと登録済みの錠を合成する。結果は新たに所有するアイコン。
	let icon = unsafe { cc::ImageList_GetIcon(images.0, 0, cc::ILD_NORMAL | LOCK_OVERLAY_MASK) };
	NonNull::new(icon).map(StockIcon)
}

//------------------------------------------------------------------------------
/**
 * `items` の固定ディスクと RAM ディスクの割当済みルートから画像を取得します。
 * 接続や媒体の応答を待つ種類は照会せず、未取得の位置を空のまま返します。
 * この関数の COM 初期化と解放は、呼び出したワーカー内で完結します。
 */
//------------------------------------------------------------------------------
fn load_drive_icons(items: &[(usize, u32)]) -> [Option<StockIcon>; DRIVE_COUNT] {
	let mut icons = std::array::from_fn(|_| None);
	// SAFETY: Shell API を呼び出すワーカー自身で、予約済み引数を NULL にして COM を初期化する。
	let initialized = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
	// COM が使えなければドライブ種別の標準アイコンを使う。
	if initialized < 0 {
		return icons;
	}
	let local = items.iter().filter(|&&(index, kind)| {
		index < DRIVE_COUNT && matches!(kind, DRIVE_FIXED | DRIVE_RAMDISK)
	});
	// ドライブごとの取得失敗を独立に扱い、他のルートの結果は保持する。
	for &(index, _) in local {
		icons[index] = load_drive_icon(index as u8);
	}
	// SAFETY: 同じスレッドで成功した CoInitializeEx と一対一に対応する。
	unsafe { CoUninitialize() };
	icons
}

//------------------------------------------------------------------------------
/**
 * `index`（0～25）のドライブルートをシェルに照会し、所有アイコンを返します。
 * 呼び出すワーカーで COM の初期化が必要です。画像取得に失敗した場合は `None` です。
 */
//------------------------------------------------------------------------------
fn load_drive_icon(index: u8) -> Option<StockIcon> {
	let root = [
		u16::from(b'A' + index),
		u16::from(b':'),
		u16::from(b'\\'),
		0,
	];
	let mut info = Shell::SHFILEINFOW::default();
	// SAFETY: 小アイコンを取得するため、NUL 終端ルートと寸法付き構造体を同期的に渡す。
	let found = unsafe {
		Shell::SHGetFileInfoW(
			root.as_ptr(),
			0,
			&mut info,
			size_of::<Shell::SHFILEINFOW>() as u32,
			Shell::SHGFI_ICON | Shell::SHGFI_SMALLICON | Shell::SHGFI_ADDOVERLAYS,
		)
	};
	let icon = NonNull::new(info.hIcon).map(StockIcon);
	// 取得結果が失敗なら部分的に得られたハンドルを解放し、種別画像に戻す。
	if found == 0 {
		return None;
	}
	icon
}

// 第三者のシェル拡張で個別ファイルを開かず、種別ごとに共用できる図柄を使う
const FILE_TYPES: &[(Shell::SHSTOCKICONID, &[&str])] = &[
	(Shell::SIID_APPLICATION, &["exe", "com", "msi"]),
	(Shell::SIID_ZIPFILE, &["zip", "7z", "rar", "tar", "gz"]),
	(
		Shell::SIID_IMAGEFILES,
		&["png", "jpg", "jpeg", "bmp", "gif", "ico", "webp", "svg"],
	),
	(
		Shell::SIID_AUDIOFILES,
		&["mp3", "wav", "flac", "m4a", "ogg"],
	),
	(Shell::SIID_VIDEOFILES, &["mp4", "avi", "mkv", "mov", "wmv"]),
	(
		Shell::SIID_DOCASSOC,
		&[
			"txt", "md", "csv", "pdf", "doc", "docx", "xlsx", "pptx", "rs", "toml",
		],
	),
];

//------------------------------------------------------------------------------
/** 拡張子を借用して標準画像の位置を返します。未分類のときは汎用画像の 1 を返します。 */
//------------------------------------------------------------------------------
pub(super) fn file_index(extension: &std::ffi::OsStr) -> i32 {
	FILE_TYPES
		.iter()
		.position(|(_, items)| {
			items
				.iter()
				.any(|s| extension.eq_ignore_ascii_case(std::ffi::OsStr::new(s)))
		})
		.map_or(1, |i| i as i32 + 2)
}

//------------------------------------------------------------------------------
/**
 * `id` で指定したシェルの標準小アイコンを取得し、解放責任を持つアイコンを返します。
 *
 * # Errors
 *
 * シェルが取得に失敗した場合は `Err` を返します。返されたハンドルがあれば解放します。
 */
//------------------------------------------------------------------------------
fn load_stock(id: Shell::SHSTOCKICONID) -> io::Result<StockIcon> {
	load_stock_with_flags(id, 0)
}

//------------------------------------------------------------------------------
/**
 * `id` の標準小アイコンを `flags` の追加指定付きで取得し、解放責任を持つ値を返します。
 * 取得に失敗した場合は `Err` を返し、返されたハンドルがあれば解放します。
 */
//------------------------------------------------------------------------------
fn load_stock_with_flags(id: Shell::SHSTOCKICONID, flags: u32) -> io::Result<StockIcon> {
	let mut info = Shell::SHSTOCKICONINFO {
		cbSize: size_of::<Shell::SHSTOCKICONINFO>() as u32,
		..Shell::SHSTOCKICONINFO::default()
	};
	// SAFETY: サイズを設定した有効な構造体を呼出し中だけ書込み用に渡す。
	let result = unsafe {
		Shell::SHGetStockIconInfo(
			id,
			Shell::SHGSI_SMALLICON | Shell::SHGSI_ICON | flags,
			&mut info,
		)
	};
	let icon = NonNull::new(info.hIcon).map(StockIcon);
	// HRESULT が失敗なら取得時のエラー情報を呼出し元へ渡す
	if result < 0 {
		return Err(io::Error::other(format!(
			"標準アイコン {id} の取得に失敗しました (HRESULT 0x{result:08X})。"
		)));
	}
	icon.ok_or_else(|| io::Error::other(format!("標準アイコン {id} のハンドルが空です。")))
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: tools.rs
 * - 概要: ツールバー用の 16 ピクセルの操作アイコンを生成します
 * - バージョン: 01.13.00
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

use std::io;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{
	BM_GETIMAGE, BM_SETIMAGE, CreateIcon, DestroyIcon, HICON, IMAGE_ICON, IsWindow, SendMessageW,
};

/// 生成する正方形アイコンの一辺の長さ（ピクセル）です
pub(super) const ICON_SIZE: usize = 16;
// 操作の図柄は外周に 2 ピクセルずつの余白をとる
const GLYPH_SIZE: usize = 12;
const MARGIN: usize = (ICON_SIZE - GLYPH_SIZE) / 2;

// 不透明な ARGB の描画色
const BLUE: u32 = 0xff22_5898;
const GREEN: u32 = 0xff20_792c;
const RED: u32 = 0xffc0_3131;

/// 上端から順に図柄の各行を表します。`#` が描画点です
pub(super) type Glyph = [&'static [u8; GLYPH_SIZE]; GLYPH_SIZE];

// 左右、上下、ペイン追加、ペイン削除の順
const GLYPHS: [(Glyph, u32); 4] = [
	(
		[
			b"############",
			b"############",
			b"##...##...##",
			b"##...##...##",
			b"##...##...##",
			b"##...##...##",
			b"##...##...##",
			b"##...##...##",
			b"##...##...##",
			b"##...##...##",
			b"############",
			b"############",
		],
		BLUE,
	),
	(
		[
			b"############",
			b"############",
			b"##........##",
			b"##........##",
			b"##........##",
			b"############",
			b"############",
			b"##........##",
			b"##........##",
			b"##........##",
			b"############",
			b"############",
		],
		BLUE,
	),
	(
		[
			b"............",
			b".....##.....",
			b".....##.....",
			b".....##.....",
			b".....##.....",
			b".##########.",
			b".##########.",
			b".....##.....",
			b".....##.....",
			b".....##.....",
			b".....##.....",
			b"............",
		],
		GREEN,
	),
	(
		[
			b"............",
			b"............",
			b"............",
			b"............",
			b"............",
			b".##########.",
			b".##########.",
			b"............",
			b"............",
			b"............",
			b"............",
			b"............",
		],
		RED,
	),
];

// 固定の分割操作に、配色切替、バスケット、ノートを加える
const COUNT: usize = GLYPHS.len() + 3;

/// ボタンに貸し出したアイコンを所有します。ボタンの破棄後に解放します
pub(super) struct Tools<const N: usize = COUNT> {
	/// 作成済みアイコンのハンドル。作成途中で失敗した場合、残りは NULL です
	icons: [HICON; N],
}

impl<const N: usize> Drop for Tools<N> {
	//------------------------------------------------------------------------------
	/**
	 * 作成済みのアイコンを UI スレッドで解放します
	 */
	//------------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "契約コメントをタブで字下げします。"
	)]
	fn drop(&mut self) {
		// 作成した分だけを解放する。設定先は破棄済みか以前の画像に戻っている
		for &icon in self.icons.iter().filter(|icon| !icon.is_null()) {
			// SAFETY: CreateIcon により所有したハンドルを一度だけ解放する
			unsafe { DestroyIcon(icon) };
		}
	}
}

//------------------------------------------------------------------------------
/**
 * ツールバーのボタンに操作アイコンを設定します
 *
 * # Arguments
 *
 * - `buttons`: 左右分割、上下分割、ペイン追加、ペイン削除、配色切替、バスケット、ノートの順です。
 *   呼び出し元と同じ UI スレッドに属する、標準のボタンコントロールを指定します
 *
 * # Returns
 *
 * アイコンの所有値です。ボタンが破棄されるまで、呼び出し元が保持します
 *
 * # Errors
 *
 * 個数、ハンドル、画像生成に問題がある場合、ボタンを変更せずに失敗します。
 * 画像設定が失敗した場合は以前の画像に戻し、作成したアイコンを解放します
 *
 * # Notes
 *
 * `BS_ICON` を付けたボタンに設定します。方向ボタンの選択状態は呼び出し側が管理します
 */
//------------------------------------------------------------------------------
pub(super) fn attach(buttons: &[HWND]) -> io::Result<Tools> {
	// 途中まで設定して失敗しないよう、ボタンの個数と有効性を先に確認する
	if buttons.len() != COUNT
		|| buttons.iter().enumerate().any(|(index, &button)| {
			// SAFETY: IsWindow はハンドル値を照会し、参照を要求しない
			let invalid = unsafe { IsWindow(button) } == 0;
			invalid || buttons[..index].contains(&button)
		}) {
		return Err(io::Error::other("ツールバーのアイコン設定先が無効です。"));
	}
	let mut tools = Tools {
		icons: [null_mut(); COUNT],
	};
	// すべてのアイコンを揃えてから、ボタンを更新する
	for (icon, (glyph, color)) in tools.icons.iter_mut().zip(GLYPHS) {
		// 暗色のツールバーで埋もれない色に置き換える
		let ink = if super::theme::dark() {
			match color {
				BLUE => 0xff85_bfff,
				GREEN => 0xff70_d991,
				_ => 0xffff_8787,
			}
		} else {
			color
		};
		*icon = create(glyph, ink, MARGIN)?;
	}

	tools.icons[GLYPHS.len()] = icon_from_pixels(&moon(super::theme::dark()))?;
	tools.icons[GLYPHS.len() + 1] = pictogram([
		"................",
		".....bb..bb.....",
		"....bb....bb....",
		"...bb......bb...",
		"..bb........bb..",
		"bbbbbbbbbbbbbbbb",
		"bbbbbbbbbbbbbbbb",
		".b............b.",
		".bb..bb..bb..bb.",
		".bb..bb..bb..bb.",
		"..b..bb..bb..b..",
		"..b..bb..bb..b..",
		"..bb........bb..",
		"...bbbbbbbbbb...",
		"...bbbbbbbbbb...",
		"................",
	])?;
	tools.icons[GLYPHS.len() + 2] = pictogram([
		"................",
		"...bbbbbbbbbbb..",
		"..bbbbbbbbbyyb..",
		"..bwbbbbbbbyyb..",
		".kkkbbbbbbbyyb..",
		"..bwbbbbbbbbbb..",
		"..bwbbwwwwwwbb..",
		".kkkbbbbbbbbbb..",
		"..bwbbwwwwbbbb..",
		"..bwbbbbbbbbbb..",
		".kkkbbbbbbbbbb..",
		"..bwbbbbbbbbbb..",
		"..bbbbbbbbbbbb..",
		"..bwwwwwwwwwwb..",
		"...bbbbbbbbbbb..",
		"................",
	])?;
	install(buttons, tools)
}

//------------------------------------------------------------------------------
/** UI スレッドで 16 行の図柄を配色に応じて変換します。生成失敗時はハンドルを返しません */
//------------------------------------------------------------------------------
fn pictogram(rows: [&str; ICON_SIZE]) -> io::Result<HICON> {
	let dark = super::theme::dark();
	let mut pixels = [0; ICON_SIZE * ICON_SIZE];
	for (line, row) in pixels.as_chunks_mut::<ICON_SIZE>().0.iter_mut().zip(rows) {
		debug_assert_eq!(row.len(), ICON_SIZE);
		for (pixel, key) in line.iter_mut().zip(row.bytes()) {
			*pixel = match key {
				b'b' => {
					if dark {
						0xff85_bfff
					} else {
						BLUE
					}
				}
				b'g' => {
					if dark {
						0xff70_d991
					} else {
						GREEN
					}
				}
				b'r' => {
					if dark {
						0xffff_8787
					} else {
						RED
					}
				}
				b'y' => 0xffff_b52e,
				b'w' => 0xffff_ffff,
				b'k' => 0xff53_4650,
				_ => 0,
			};
		}
	}
	icon_from_pixels(&pixels)
}

//------------------------------------------------------------------------------
/** 同一 UI スレッドの ZIP、FTP、PDF ボタンに図柄を貸します。失敗時は既存の画像を保ちます */
//------------------------------------------------------------------------------
pub(super) fn basket_icons(buttons: [HWND; 3]) -> io::Result<Tools<3>> {
	let mut images = Tools {
		icons: [null_mut(); 3],
	};
	// ファスナー付きフォルダ、上向き矢印とサーバー、重ねた文書の順
	for (icon, rows) in images.icons.iter_mut().zip([
		[
			"................",
			".yyyyy..........",
			"yyyyyyy.........",
			"yyyyyyyyykyyyyy.",
			"yyyyyyyyyykyyyyy",
			"yyyyyyyyykyyyyyy",
			"yyyyyyyyyykyyyyy",
			"yyyyyyyyykyyyyyy",
			"yyyyyyyyykkkyyyy",
			"yyyyyyyyykwkyyyy",
			"yyyyyyyyykkkyyyy",
			"yyyyyyyyyyyyyyyy",
			"yyyyyyyyyyyyyyyy",
			".yyyyyyyyyyyyyy.",
			"................",
			"................",
		],
		[
			".......gg.......",
			"......gggg......",
			".....gggggg.....",
			"....gg.gg.gg....",
			"...gg..gg..gg...",
			".......gg.......",
			".......gg.......",
			".......gg.......",
			".bbbb..gg..bbbb.",
			".bwww..gg..bwwb.",
			".bbbbbbbbbbbbbb.",
			"................",
			".bbbbbbbbbbbbbb.",
			".bwwwwwwwwwbwwb.",
			".bbbbbbbbbbbbbb.",
			"................",
		],
		[
			".rrrrrrrrr......",
			".rwwwwwwwr......",
			".rwwwwwwwr......",
			".rwwwrrrrrrr....",
			".rwwwrwwwwwrr...",
			".rwwwrwwwwwrrr..",
			".rwwwrwwwwwrrrr.",
			".rwwwrwwwwwwwwr.",
			".rwwwrwwwrrwwwr.",
			".rwwwrwwwrrwwwr.",
			".rwwwrwrrrrrrwr.",
			".rrrrrwwwrrwwwr.",
			".....rwwwrrwwwr.",
			".....rwwwwwwwwr.",
			".....rrrrrrrrrr.",
			"................",
		],
	]) {
		*icon = pictogram(rows)?;
	}
	install(&buttons, images)
}

//------------------------------------------------------------------------------
/** UI スレッドで owner が所有する説明欄を作り、そのハンドルを返します。生成失敗時はヌルを返します */
//------------------------------------------------------------------------------
pub(super) fn hints(owner: HWND, items: &[(HWND, &'static str)]) -> HWND {
	use windows_sys::Win32::UI::{Controls as cc, WindowsAndMessaging as wm};
	// SAFETY: 表示文は TTM_ADDTOOLW が同期コピーする。説明欄も所有元とともに破棄される
	unsafe {
		let tips = wm::CreateWindowExW(
			wm::WS_EX_TOPMOST,
			cc::TOOLTIPS_CLASSW,
			std::ptr::null(),
			wm::WS_POPUP | cc::TTS_ALWAYSTIP | cc::TTS_NOPREFIX,
			0,
			0,
			0,
			0,
			owner,
			null_mut(),
			null_mut(),
			std::ptr::null(),
		);
		set_hints(tips, owner, items, cc::TTM_ADDTOOLW);
		tips
	}
}

//------------------------------------------------------------------------------
/** UI スレッドで owner が所有する生成済みの説明欄を更新します。未生成の説明欄は処理しません */
//------------------------------------------------------------------------------
pub(super) fn update_hints(tips: HWND, owner: HWND, items: &[(HWND, &'static str)]) {
	set_hints(
		tips,
		owner,
		items,
		windows_sys::Win32::UI::Controls::TTM_UPDATETIPTEXTW,
	);
}

//------------------------------------------------------------------------------
/** UI スレッドで各ボタンの説明を同期処理で登録または更新します。各ハンドルは呼び出し中だけ借用します */
//------------------------------------------------------------------------------
fn set_hints(tips: HWND, owner: HWND, items: &[(HWND, &'static str)], message: u32) {
	use windows_sys::Win32::UI::{Controls as cc, WindowsAndMessaging as wm};
	if tips.is_null() {
		return;
	}
	for &(button, label) in items {
		let label = super::wide(label);
		let tool = cc::TTTOOLINFOW {
			cbSize: size_of::<cc::TTTOOLINFOW>() as u32,
			uFlags: cc::TTF_IDISHWND | cc::TTF_SUBCLASS,
			hwnd: owner,
			uId: button as usize,
			lpszText: label.as_ptr().cast_mut(),
			..Default::default()
		};
		// SAFETY: 同一スレッドの説明欄に登録・更新用の構造体を同期処理の間だけ貸す
		unsafe { wm::SendMessageW(tips, message, 0, &tool as *const _ as isize) };
	}
}

const EDIT: Glyph = [
	b".........#..",
	b"........###.",
	b".......#####",
	b"......#.###.",
	b".....###.#..",
	b"....#####...",
	b"...#####....",
	b"..#####.....",
	b".#####......",
	b".#..#.......",
	b"#..#........",
	b"###.........",
];

//------------------------------------------------------------------------------
/** UI スレッドで Markdown の操作ボタンに透過アイコンを貸します。生成失敗時は以前の画像を保ちます */
//------------------------------------------------------------------------------
pub(super) fn markdown_icons(buttons: [HWND; 3]) -> io::Result<Tools<3>> {
	const RELOAD: Glyph = [
		b"...######...",
		b"..########.#",
		b".###....####",
		b"###......###",
		b"##......####",
		b"##..........",
		b"##..........",
		b"##........##",
		b"###......###",
		b".###....###.",
		b"..########..",
		b"...######...",
	];
	let mut icons = Tools {
		icons: [null_mut(); 3],
	};
	icons.icons[0] = pictogram([
		"..rrrrrrrrr.....",
		"..rwwwwwwwrr....",
		"..rwwwwwwwrwr...",
		"..rwwwwwwwrrrr..",
		"..rwwwwwwwwwwr..",
		".rrrrrrrrrrrrrr.",
		".rwwwrwwrrwwwrr.",
		".rwrwrwrwrwrrrr.",
		".rwwwrwrwrwwrrr.",
		".rwrrrwrwrwrrrr.",
		".rwrrrwwrrwrrrr.",
		".rrrrrrrrrrrrrr.",
		"..rwwwwwwwwwwr..",
		"..rwwwwwwwwwwr..",
		"..rrrrrrrrrrrr..",
		"................",
	])?;
	let (blue, green) = if super::theme::dark() {
		(0xff85_bfff, 0xff70_d991)
	} else {
		(BLUE, GREEN)
	};
	icons.icons[1] = create(RELOAD, green, MARGIN)?;
	icons.icons[2] = create(EDIT, blue, MARGIN)?;
	install(&buttons, icons)
}

//------------------------------------------------------------------------------
/** PDF ビューアーの上部ボタンに透過画像を貸します。失敗時は以前の画像に戻します */
//------------------------------------------------------------------------------
pub(super) fn pdf_icons(buttons: [HWND; 3], editing: bool) -> io::Result<Tools<3>> {
	const DONE: Glyph = [
		b"............",
		b"..........#.",
		b".........###",
		b"........###.",
		b".......###..",
		b".#....###...",
		b"###..###....",
		b".######.....",
		b"..####......",
		b"...##.......",
		b"............",
		b"............",
	];
	const SPLIT: Glyph = [
		b"............",
		b"#####..#####",
		b"#...#..#...#",
		b"#...#..#...#",
		b"#...#..#...#",
		b"#...#..#...#",
		b"#...#..#...#",
		b"#...#..#...#",
		b"#...#..#...#",
		b"#...#..#...#",
		b"#####..#####",
		b"............",
	];

	let (blue, green, red) = if super::theme::dark() {
		(0xff85_bfff, 0xff70_d991, 0xffff_9090)
	} else {
		(BLUE, GREEN, RED)
	};
	let mut icons = Tools {
		icons: [null_mut(); 3],
	};
	icons.icons[0] = if editing {
		create(DONE, green, MARGIN)?
	} else {
		create(EDIT, blue, MARGIN)?
	};
	icons.icons[1] = create(SPLIT, red, MARGIN)?;
	const COPY: Glyph = [
		b"########....",
		b"#......#....",
		b"#......#....",
		b"#..########.",
		b"#..#......#.",
		b"#..#.####.#.",
		b"#..#......#.",
		b"####.####.#.",
		b"...#......#.",
		b"...#.####.#.",
		b"...#......#.",
		b"...########.",
	];
	icons.icons[2] = create(COPY, blue, MARGIN)?;

	install(&buttons, icons)
}

//------------------------------------------------------------------------------
/** UI スレッドで作業・同期セットの順に追加、更新、最後に実行の画像を設定します。失敗時は元の画像を維持します */
//------------------------------------------------------------------------------
pub(super) fn set_icons(buttons: [HWND; 5]) -> io::Result<Tools<5>> {
	const RUN: Glyph = [
		b"..#.........",
		b"..###.......",
		b"..#####.....",
		b"..#######...",
		b"..########..",
		b"..##########",
		b"..##########",
		b"..########..",
		b"..#######...",
		b"..#####.....",
		b"..###.......",
		b"..#.........",
	];
	// 暗色背景では追加と編集の両色を明るくする
	let (green, blue) = if super::theme::dark() {
		(0xff70_d991, 0xff85_bfff)
	} else {
		(GREEN, BLUE)
	};
	let mut icons = Tools {
		icons: [null_mut(); 5],
	};
	// セットの各操作と所有する画像枠を対応させる
	for (slot, glyph) in icons
		.icons
		.iter_mut()
		.zip([GLYPHS[2].0, EDIT, GLYPHS[2].0, EDIT, RUN])
	{
		// 更新操作を追加・実行とは異なる色で示す
		*slot = create(glyph, if glyph == EDIT { blue } else { green }, MARGIN)?;
	}
	install(&buttons, icons)
}

//------------------------------------------------------------------------------
/** 既存のボタン配色の上で判読できる青色の矢印を作ります。右向きは左向きを反転します */
//------------------------------------------------------------------------------
fn arrow(right: bool) -> [u32; ICON_SIZE * ICON_SIZE] {
	let mut pixels = [0; ICON_SIZE * ICON_SIZE];
	// 各走査線で上下対称になる矢印の幅を求める
	for y in 0..GLYPH_SIZE {
		let inset = y.min(GLYPH_SIZE - 1 - y);
		let begin = 5 - inset;
		// 中央の行を矢印の軸まで延ばす
		let end = if inset == 5 { GLYPH_SIZE } else { begin + 3 };
		// 走査線の内側だけを着色して外側を透過させる
		for x in begin..end {
			// 右向きは同じ原図を水平反転して生成する
			let column = if right { GLYPH_SIZE - 1 - x } else { x };
			pixels[(MARGIN + y) * ICON_SIZE + MARGIN + column] = 0xff30_82d2;
		}
	}
	pixels
}

//------------------------------------------------------------------------------
/** UI スレッドの前・次ボタンに画像を貸し出します。失敗時は旧画像に戻し、生成した画像を解放します */
//------------------------------------------------------------------------------
pub(super) fn page_icons(buttons: [HWND; 2]) -> io::Result<Tools<2>> {
	let mut tools = Tools {
		icons: [null_mut(); 2],
	};
	// ページ移動の両方向に対になる図柄を設定する
	for (index, icon) in tools.icons.iter_mut().enumerate() {
		*icon = icon_from_pixels(&arrow(index == 1))?;
	}
	install(&buttons, tools)
}

//------------------------------------------------------------------------------
/** 同じ UI スレッドで所有する各ボタンに画像を設定し、失敗した場合は設定前に戻します */
//------------------------------------------------------------------------------
fn install<const N: usize>(buttons: &[HWND], tools: Tools<N>) -> io::Result<Tools<N>> {
	let mut previous = [0; N];
	let image_type = IMAGE_ICON as usize;
	// ボタンの設定を一件ずつ確認し、最初の設定失敗で打ち切る
	for (index, (&button, &icon)) in buttons.iter().zip(&tools.icons).enumerate() {
		// SAFETY: 同一 UI スレッドの有効な標準ボタンに所有中の画像を貸し出す
		let (old, actual) = unsafe {
			let old = SendMessageW(button, BM_SETIMAGE, image_type, icon as isize);
			let actual = SendMessageW(button, BM_GETIMAGE, image_type, 0);
			(old, actual)
		};
		previous[index] = old;
		// 途中で失敗した場合は、成功済みのボタンも以前の画像に戻してから解放する
		if actual != icon as isize {
			// 設定を試みた順の逆順で旧画像の割り当てを復元する
			for (&button, old) in buttons[..=index].iter().zip(previous).rev() {
				// SAFETY: 旧画像は解放しておらず、同じボタンへハンドルを戻す
				unsafe { SendMessageW(button, BM_SETIMAGE, image_type, old) };
			}
			return Err(io::Error::other("ボタンにアイコンを設定できませんでした。"));
		}
	}
	Ok(tools)
}

//------------------------------------------------------------------------------
/**
 * 単色の図柄を、透過マスク付きの 16×16 ピクセルのアイコンに変換します
 *
 * # Arguments
 *
 * - `glyph`: 上端から並べた図柄の各行
 * - `color`: 描画する ARGB 色
 * - `offset`: アイコンの左端と上端から画像までの余白（ピクセル）。最大4です
 *
 * # Returns
 *
 * 呼び出し元が `DestroyIcon` で解放するハンドルです
 *
 * # Errors
 *
 * 図柄が境界を超える場合や Win32 でアイコンを生成できない場合にエラーを返します
 */
//------------------------------------------------------------------------------
pub(super) fn create(glyph: Glyph, color: u32, offset: usize) -> io::Result<HICON> {
	// 描画点を処理する前に、図柄が16ピクセル内に収まることを確認する
	if offset > ICON_SIZE - GLYPH_SIZE {
		return Err(io::Error::new(
			io::ErrorKind::InvalidInput,
			"アイコンの図柄が領域を超えています。",
		));
	}

	let mut pixels = [0_u32; ICON_SIZE * ICON_SIZE];
	// 図柄を余白の内側に貼り付け、背景と描画点の透過を区別する
	for (y, row) in glyph.iter().enumerate() {
		let y = y + offset;
		// 行内の描画点だけを不透明にする
		for (x, _) in row.iter().enumerate().filter(|(_, bit)| **bit == b'#') {
			let x = x + offset;

			pixels[y * ICON_SIZE + x] = color;
		}
	}
	icon_from_pixels(&pixels)
}

//------------------------------------------------------------------------------
/** 明暗に合わせて月と四芒星を描きます。各画素の被覆率を乗算済み ARGB に変換します */
//------------------------------------------------------------------------------
fn moon(dark: bool) -> [u32; ICON_SIZE * ICON_SIZE] {
	// 背景に応じて月の明暗と星の色を決める
	let (top, bottom, star) = if dark {
		([255, 248, 194], [255, 186, 68], [228, 247, 255])
	} else {
		([78, 114, 218], [44, 48, 126], [32, 126, 205])
	};
	const SCALE: u32 = 8;
	const SAMPLES: u32 = SCALE * SCALE;
	std::array::from_fn(|i| {
		let (x, y) = ((i % ICON_SIZE) as u32, (i / ICON_SIZE) as u32);
		let mut sums = [0u32; 4];
		// 小さな月の輪郭を滑らかにするため画素内を細分する
		for j in 0..SAMPLES {
			let u = x as f32 + ((j % SCALE) as f32 + 0.5) / SCALE as f32;
			let v = y as f32 + ((j / SCALE) as f32 + 0.5) / SCALE as f32;
			// 二つの円の差で月の輪郭を作り、内側の余白に光をひとつ置く
			let rgb = if (u - 7.7).powi(2) + (v - 8.1).powi(2) <= 6.95_f32.powi(2)
				&& (u - 11.0).powi(2) + (v - 5.0).powi(2) > 6.0_f32.powi(2)
			{
				std::array::from_fn::<_, 3, _>(|k| (top[k] * (15 - y) + bottom[k] * y + 7) / 15)
			// 月の外側にある菱形の範囲を星として描く
			} else if (u - 11.0).abs() / 2.8 + (v - 5.0).abs() / 3.6 <= 1.0 {
				star
			} else {
				continue;
			};
			// 各色と透明度を同じ比率で積算する
			for (sum, value) in sums.iter_mut().zip([255, rgb[0], rgb[1], rgb[2]]) {
				*sum += value;
			}
		}
		sums.into_iter().fold(0, |argb, value| {
			(argb << 8) | ((value + SAMPLES / 2) / SAMPLES)
		})
	})
}

//------------------------------------------------------------------------------
/** 16×16 の ARGB から所有アイコンを作ります。失敗時は OS のエラーを返します */
//------------------------------------------------------------------------------
pub(super) fn icon_from_pixels(pixels: &[u32; ICON_SIZE * ICON_SIZE]) -> io::Result<HICON> {
	let mut and_mask = [0xff_u8; ICON_SIZE * (ICON_SIZE / 8)];
	// 画素順に透過マスクの対応ビットを決める
	for (i, pixel) in pixels.iter().enumerate() {
		// 色がある画素だけマスクの透過指定を外す
		if pixel >> 24 != 0 {
			and_mask[i / 8] &= !(0x80 >> (i % 8));
		}
	}
	// SAFETY: 1 ビットと 32 ビットの配列は寸法どおりで、同期呼び出しが内容を複製する
	let icon = unsafe {
		CreateIcon(
			null_mut(),
			ICON_SIZE as i32,
			ICON_SIZE as i32,
			1,
			32,
			and_mask.as_ptr(),
			pixels.as_ptr().cast(),
		)
	};
	// 生成に失敗した NULL を所有値として保存しない
	if icon.is_null() {
		return Err(io::Error::last_os_error());
	}
	Ok(icon)
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: compact.rs
 * - 概要: PC とドライブの簡易メニューに、対象のシェル操作を結び付けます。
 * - バージョン: 01.01.01
 * - 作成日: 2026/12/21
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

use windows_sys::Win32::{Foundation::POINT, UI::WindowsAndMessaging as wm};
use windows_sys::core::{PCSTR, PCWSTR, s, w};

use super::{FIRST_COMMAND, Interface, LAST_COMMAND, MenuTable, Owner, Popup};
use crate::language::Labels;
use crate::win32::{frame, theme, wide};

// 簡易メニュー内だけの識別子。シェルの相対番号とは別に管理し、取消の 0 は使わない。
const EXPLORER: i32 = 1;
const UNLOCK: i32 = 2;
const EJECT: i32 = 3;
const PROPERTIES: i32 = 4;
const NATIVE: i32 = 5;

/// 構築済みの標準メニューが提供する操作の相対番号です。PC では常に両方とも未指定です。
#[derive(Default)]
struct DriveCommands {
	/// BitLocker のロック解除。認証は Windows が扱います。
	unlock: Option<usize>,
	/// 取り出し。安全に取り外せるかは Windows が判定します。
	eject: Option<usize>,
}

impl DriveCommands {
	//------------------------------------------------------------------------------
	/** 専用 STA で popup 直下の有効な項目を name の正規名で識別し、照合できた相対番号だけを返します。 */
	//------------------------------------------------------------------------------
	fn available(popup: &Popup, name: impl Fn(usize) -> Option<String>) -> Self {
		let mut commands = Self::default();
		// SAFETY: 同じ STA で構築したメニューを走査終了まで借用する。
		let count = unsafe { wm::GetMenuItemCount(popup.0) };
		// 取得失敗時は該当なしとし、標準メニューへの入口を残す。
		for position in 0..u32::try_from(count).unwrap_or_default() {
			let mut item = wm::MENUITEMINFOW {
				cbSize: size_of::<wm::MENUITEMINFOW>() as u32,
				fMask: wm::MIIM_ID | wm::MIIM_FTYPE | wm::MIIM_STATE | wm::MIIM_SUBMENU,
				..Default::default()
			};
			// 区切りや親項目、無効項目、シェルへ貸し出していない番号をコマンドに変換しない。
			// SAFETY: 出力領域は呼び出し中有効。取得した子メニューは親が所有し、個別に解放しない。
			if unsafe { wm::GetMenuItemInfoW(popup.0, position, 1, &mut item) } == 0
				|| item.fType & wm::MFT_SEPARATOR != 0
				|| item.fState & wm::MFS_DISABLED != 0
				|| !item.hSubMenu.is_null()
				|| !(FIRST_COMMAND..=LAST_COMMAND).contains(&item.wID)
			{
				continue;
			}
			let offset = (item.wID - FIRST_COMMAND) as usize;
			// 登録された動詞との完全一致に限り、最初の一件を表示時と実行時で共有する。
			match name(offset).as_deref() {
				Some(verb) if verb.eq_ignore_ascii_case("unlock-bde") => {
					commands.unlock.get_or_insert(offset);
				}
				Some(verb) if verb.eq_ignore_ascii_case("eject") => {
					commands.eject.get_or_insert(offset);
				}
				_ => {}
			}
		}
		commands
	}

	//------------------------------------------------------------------------------
	/** 専用 STA で labels の言語とドライブ文字の有無、USB 機器の操作に合わせた簡易メニューを返し、失敗時は作成途中のメニューを破棄します。 */
	//------------------------------------------------------------------------------
	fn popup(&self, labels: &Labels, drive: Option<u8>, usb: bool) -> io::Result<Popup> {
		let popup = Popup::new()?;
		let add = |id: i32, label: &str| {
			// SAFETY: アプリ内の正の定数だけを渡し、同期呼び出し中に終端付きの表示名を複製させる。
			frame::check(unsafe {
				wm::AppendMenuW(popup.0, wm::MF_STRING, id as usize, wide(label).as_ptr())
			})
		};
		if drive.is_none() {
			// エクスプローラーで開く操作はツリーの PC にだけ残す。
			add(EXPLORER, labels.context_explorer)?;
		}
		// ロック解除を提供しないドライブには認証操作を表示しない。
		if self.unlock.is_some() {
			add(UNLOCK, labels.context_unlock)?;
		}
		// ドライブ種別だけから取り出しの可否を推測しない。
		if self.eject.is_some() || usb {
			add(EJECT, labels.context_eject)?;
		}
		add(PROPERTIES, labels.context_properties)?;
		add(NATIVE, labels.context_native)?;
		Ok(popup)
	}
}

/// 画面で選んだシェル動詞または再確認する USB 機器です。
pub(super) enum Selection {
	/// シェルに渡す ANSI と Unicode の操作識別子です。
	Shell(PCSTR, PCWSTR),
	/// デバイスを一意に識別できた取り外し要求です。
	Usb(super::usb::Device),
}

//------------------------------------------------------------------------------
/**
 * `owner` の STA で画面座標 `point` に `labels` の簡易メニューを表示し、実行する動詞を返します。
 * `drive` にドライブ文字があるときだけ `menu` と標準メニュー `popup` からドライブ固有の操作を照合します。
 * 取消時は Interrupted、未提示の操作は InvalidData とし、実行と割り当ての再検査は呼び出し元に任せます。
 */
//------------------------------------------------------------------------------
pub(super) fn choose(
	menu: &Interface<MenuTable>,
	owner: &Owner,
	popup: &Popup,
	point: POINT,
	labels: &Labels,
	drive: Option<u8>,
) -> io::Result<Selection> {
	// PC 自体にはドライブ固有の操作を提示しない。
	let commands = if drive.is_some() {
		DriveCommands::available(popup, |offset| super::command_name(menu, offset))
	} else {
		DriveCommands::default()
	};
	let usb = drive
		.filter(|_| commands.eject.is_none())
		.and_then(super::usb::Device::find);
	let compact = commands.popup(labels, drive, usb.is_some())?;
	let selected = theme::menu::track(owner.0, compact.0, || super::track(owner, &compact, point));
	// シェルの標準メニューへの切替時は、構築済みの同じ対象と通知先を使う。
	let offset = match selected {
		0 => return Err(io::ErrorKind::Interrupted.into()),
		EXPLORER if drive.is_none() => return Ok(Selection::Shell(s!("open"), w!("open"))),
		PROPERTIES => return Ok(Selection::Shell(s!("properties"), w!("properties"))),
		NATIVE => {
			return super::choose(menu, owner, popup, point).map(|(a, w)| Selection::Shell(a, w));
		}
		UNLOCK => commands.unlock,
		EJECT => {
			// シェルに取り出しがない USB ディスクだけを機器の操作へ渡す。
			if let Some(device) = usb {
				return Ok(Selection::Usb(device));
			}
			commands.eject
		}
		_ => None,
	}
	.ok_or(io::ErrorKind::InvalidData)?;
	// MAKEINTRESOURCE と同じ表現で確認済みの相対番号を返す。ポインターとして逆参照しない。
	Ok(Selection::Shell(offset as PCSTR, offset as PCWSTR))
}

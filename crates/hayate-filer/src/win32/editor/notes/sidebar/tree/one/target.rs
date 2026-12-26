//------------------------------------------------------------------------------
/*!
 * - ファイル: target.rs
 * - 概要: OneNote のドロップを OLE で受け取る
 * - バージョン: 01.02.00
 * - 作成日: 2026/12/25
 * - 制作者: Shunji Ogawa
 * - 著作権: Copyright (c) 2026 EnterSystem CO.,LTD.
 *
 * ライセンス:
 * SPDX-License-Identifier: Apache-2.0
 * 本ファイルには Apache License, Version 2.0 が適用されます。
 * <https://www.apache.org/licenses/LICENSE-2.0>
 *
 * 会社名: EnterSystem
 */
//------------------------------------------------------------------------------
use super::*;
use std::{cell::Cell, rc::Rc};
use windows::Win32::{
	Foundation::{HWND as Handle, POINTL},
	System::{
		Com::IDataObject,
		Ole::{
			DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl,
			RegisterDragDrop, RevokeDragDrop,
		},
		SystemServices::MODIFIERKEYS_FLAGS,
	},
};
use windows_core::{Ref, Result as ComResult};

/// OLE 通知中に編集画面を借りず、確定した座標だけを UI に返します
#[derive(Default)]
pub(super) struct Signals {
	/// 現在の OneNote フレームです
	pub source: Cell<usize>,
	/// OLE が処理中のドラッグ元です
	active: Cell<usize>,
	/// ドロップ結果です
	pub dropped: Cell<Option<(usize, POINT)>>,
	/// OLE でキャンセルされた操作を二重に処理しないための印です
	pub cancelled: Cell<bool>,
	/// 検索や別の操作を実行中は受け付けません
	pub blocked: Cell<bool>,
	/// コピー不可の OLE 通知を独自ドラッグとして扱わないための印です
	pub rejected: Cell<bool>,
}

impl Signals {
	//------------------------------------------------------------------------------
	/** 標準のコピー効果をドラッグ元へ返せる間だけ真です */
	//------------------------------------------------------------------------------
	pub(super) fn ole_active(&self) -> bool {
		self.active.get() != 0
	}
}

/// 登録したツリーの存続中にだけ使用する STA の受け口です
#[windows_core::implement(IDropTarget)]
struct Target(Rc<Signals>);

impl Target_Impl {
	//------------------------------------------------------------------------------
	/** 元のページの移動や削除を要求せず、コピーが許可された場合だけ受け付けます */
	//------------------------------------------------------------------------------
	fn effect(&self, effect: *mut DROPEFFECT) -> ComResult<bool> {
		// SAFETY: OLE が各通知の間だけ読み書きできる効果の格納先を渡す
		let effect = unsafe { effect.as_mut() }.ok_or_else(|| {
			windows_core::Error::from_hresult(windows::Win32::Foundation::E_POINTER)
		})?;
		let accept =
			!self.0.blocked.get() && self.0.active.get() != 0 && effect.0 & DROPEFFECT_COPY.0 != 0;
		self.0.rejected.set(!accept);
		*effect = if accept {
			DROPEFFECT_COPY
		} else {
			DROPEFFECT_NONE
		};
		Ok(accept)
	}
}

impl IDropTarget_Impl for Target_Impl {
	//------------------------------------------------------------------------------
	/** OneNote が所有するドラッグだけを受け付け、外部データの展開は行いません */
	//------------------------------------------------------------------------------
	fn DragEnter(
		&self,
		_: Ref<IDataObject>,
		_: MODIFIERKEYS_FLAGS,
		_: &POINTL,
		effect: *mut DROPEFFECT,
	) -> ComResult<()> {
		self.0.cancelled.set(false);
		let source = self.0.source.get();
		self.0
			.active
			.set(if source != 0 { source } else { foreground() });
		self.effect(effect).map(|_| ())
	}
	//------------------------------------------------------------------------------
	/** ドラッグ中のカーソルへ可能な処理を返します */
	//------------------------------------------------------------------------------
	fn DragOver(
		&self,
		_: MODIFIERKEYS_FLAGS,
		_: &POINTL,
		effect: *mut DROPEFFECT,
	) -> ComResult<()> {
		if self.0.active.get() == 0 {
			self.0.active.set(self.0.source.get());
		}
		self.effect(effect).map(|_| ())
	}
	//------------------------------------------------------------------------------
	/** ツリーを離れたか中止された場合は読込要求を残しません */
	//------------------------------------------------------------------------------
	fn DragLeave(&self) -> ComResult<()> {
		self.0.cancelled.set(self.0.active.replace(0) != 0);
		Ok(())
	}
	//------------------------------------------------------------------------------
	/** 確定した画面座標だけを次の UI 処理へ引き渡します */
	//------------------------------------------------------------------------------
	fn Drop(
		&self,
		_: Ref<IDataObject>,
		_: MODIFIERKEYS_FLAGS,
		pt: &POINTL,
		effect: *mut DROPEFFECT,
	) -> ComResult<()> {
		if self.effect(effect)? {
			self.0
				.dropped
				.set(Some((self.0.active.get(), POINT { x: pt.x, y: pt.y })));
		}
		self.0.active.set(0);
		Ok(())
	}
}

/// ツリー破棄前に登録を解除するための所有権です
pub(super) struct Registration(Handle);

impl Drop for Registration {
	//------------------------------------------------------------------------------
	/** 登録した STA から OLE の参照を一度だけ解放します */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 登録成功時だけ生成し、所有するウィンドウより先に破棄する
		unsafe {
			let _ = RevokeDragDrop(self.0);
		}
	}
}

//------------------------------------------------------------------------------
/** OLE 初期化済みの UI スレッドでツリーを登録します。失敗しても独自ドラッグは使用できます */
//------------------------------------------------------------------------------
pub(super) fn register(tree: HWND, signals: Rc<Signals>) -> Option<Registration> {
	let target: IDropTarget = Target(signals).into();
	let hwnd = Handle(tree);
	// SAFETY: 呼び出し時はツリーが生存し、登録成功時は OLE が参照を保持する
	unsafe { RegisterDragDrop(hwnd, &target) }.ok()?;
	Some(Registration(hwnd))
}

//------------------------------------------------------------------------------
/** ツリーのクライアント領域で共有の手形を使います。システムの設定は変更しません */
//------------------------------------------------------------------------------
pub(super) fn pointer() {
	// SAFETY: OS 所有の共有カーソルは解放せず、取得できなければ既定の表示を維持する
	unsafe {
		let cursor = wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_HAND);
		if !cursor.is_null() {
			wm::SetCursor(cursor);
		}
	}
}

//------------------------------------------------------------------------------
/** 取り込み中だけツリーのカーソル再設定を処理します。ボタン解放後は標準処理に戻します */
//------------------------------------------------------------------------------
unsafe extern "system" fn cursor_proc(
	tree: HWND,
	msg: u32,
	wp: usize,
	lp: isize,
	_: usize,
	_: usize,
) -> isize {
	// SAFETY: 所有するツリーの通知中のみ呼び出され、外部のウィンドウには転送しない
	unsafe {
		if msg == wm::WM_SETCURSOR
			&& wp == tree as usize
			&& lp as u16 == wm::HTCLIENT as u16
			&& kb::GetAsyncKeyState(kb::VK_LBUTTON as i32) < 0
			&& kb::GetAsyncKeyState(kb::VK_ESCAPE as i32) >= 0
		{
			pointer();
			return 1;
		}
		windows_sys::Win32::UI::Shell::DefSubclassProc(tree, msg, wp, lp)
	}
}

//------------------------------------------------------------------------------
/** 取り込み先だけを強調します。項目が 0 ならカーソル処理も解除します */
//------------------------------------------------------------------------------
pub(super) fn highlight(tree: HWND, item: isize) {
	use windows_sys::Win32::UI::Shell;
	// SAFETY: 同じ UI スレッド上のツリーに静的な手続きのみを渡し、状態への参照を残さない
	unsafe {
		wm::SendMessageW(tree, cc::TVM_SELECTITEM, cc::TVGN_DROPHILITE as usize, item);
		if item != 0 {
			Shell::SetWindowSubclass(tree, Some(cursor_proc), 9240, 0);
		} else {
			Shell::RemoveWindowSubclass(tree, Some(cursor_proc), 9240);
			if wm::GetCursor() == wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_HAND) {
				wm::SetCursor(wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_ARROW));
			}
		}
	}
}

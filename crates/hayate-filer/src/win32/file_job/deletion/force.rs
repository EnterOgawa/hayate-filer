//------------------------------------------------------------------------------
/*!
 * - ファイル: force.rs
 * - 概要: 削除時の読み取り専用と共有違反の確認
 * - バージョン: 01.03.00
 * - 作成日: 2026/12/26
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
use windows_sys::{
	Win32::{Foundation::HWND, UI::WindowsAndMessaging as wm},
	core::w,
};

//------------------------------------------------------------------------------
/** UI で対象パスと理由を提示します。ロックの一括承認は許しません */
//------------------------------------------------------------------------------
pub(in crate::win32::file_job) fn prompt(
	ui: &Screen,
	owner: HWND,
	path: &Path,
	issue: Issue,
) -> io::Result<Answer> {
	let t = ui.layout.language.labels();
	let (title, warning, button) = match issue {
		Issue::ReadOnly => (t.local_delete_title, t.delete_readonly, t.delete_once),
		Issue::Locked => (t.favorite_delete, t.delete_locked, t.delete_retry),
	};
	workset_dialog::with_modal_owner(ui, owner, title, (480, 192), |m| {
		let readonly = issue == Issue::ReadOnly;
		if readonly {
			m.place(
				w!("BUTTON"),
				t.delete_all,
				wm::WS_TABSTOP,
				1066,
				(164, 152, 142, 28),
			)?;
		}

		m.place(w!("STATIC"), warning, 0, 1062, (12, 10, 456, 72))?;
		m.place(
			w!("EDIT"),
			&path.to_string_lossy(),
			wm::WS_TABSTOP | wm::WS_VSCROLL | (wm::ES_MULTILINE | wm::ES_READONLY) as u32,
			1065,
			(12, 85, 456, 52),
		)?;
		m.place(
			w!("BUTTON"),
			button,
			wm::WS_TABSTOP,
			1,
			if readonly {
				(12, 152, 148, 28)
			} else {
				(92, 152, 210, 28)
			},
		)?;
		let cancel = m.place(
			w!("BUTTON"),
			t.key_cancel,
			wm::WS_TABSTOP | wm::BS_DEFPUSHBUTTON as u32,
			2,
			(310, 152, 158, 28),
		)?;
		m.show(cancel);
		Ok(match m.next_action_fields(cancel, &[], None, &[1, 1066])? {
			1 => Answer::Once,
			1066 if readonly => Answer::All,
			_ => Answer::Cancel,
		})
	})
}

//------------------------------------------------------------------------------
/** 親ハンドルを保持したまま深さ優先で処理し、再解析ポイントの参照先には入りません。成功分を completed に加算し、失敗時は残りを保持します */
//------------------------------------------------------------------------------
pub(super) fn tree(
	path: &Path,
	expected: &Identity,
	all: &mut bool,
	ask: &Ask<'_>,
	completed: &AtomicUsize,
) -> io::Result<()> {
	let root = retry(path, ask, || expected.verify(path, true))?;
	if expected.kind != FILE_ATTRIBUTE_DIRECTORY {
		erase(path, &root, all, ask)?;
		drop(root);
		completed.fetch_add(1, Ordering::Relaxed);
		return Ok(());
	}
	let mut stack = vec![(path.to_owned(), root, fs::read_dir(path)?)];
	while let Some((_, _, entries)) = stack.last_mut() {
		if let Some(entry) = entries.next() {
			let child = entry?.path();
			let (file, id) = reserve(&child, ask).map_err(|e| detail(&child, e))?;
			if id.kind == FILE_ATTRIBUTE_DIRECTORY {
				let children = fs::read_dir(&child).map_err(|e| detail(&child, e))?;
				stack.push((child, file, children));
			} else {
				erase(&child, &file, all, ask).map_err(|e| detail(&child, e))?;
				drop(file);
				completed.fetch_add(1, Ordering::Relaxed);
			}
		} else if let Some((name, file, finished)) = stack.pop() {
			drop(finished);
			erase(&name, &file, all, ask).map_err(|e| detail(&name, e))?;
			drop(file);
			completed.fetch_add(1, Ordering::Relaxed);
		}
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 失敗した項目名と OS の理由を返します。ファイルの内容は読みません */
//------------------------------------------------------------------------------
fn detail(path: &Path, e: io::Error) -> io::Error {
	io::Error::new(
		e.kind(),
		format!(
			"{} ({e})",
			path.file_name().unwrap_or_default().to_string_lossy()
		),
	)
}

//------------------------------------------------------------------------------
/** 通常の削除を優先し、読み取り専用が原因になり得る場合だけ同じ実体を再試行します */
//------------------------------------------------------------------------------
fn erase(path: &Path, file: &File, all: &mut bool, ask: &Ask<'_>) -> io::Result<()> {
	let Err(error) = retry(path, ask, || dispose(file)) else {
		return Ok(());
	};
	if error.kind() != io::ErrorKind::PermissionDenied || !file.metadata()?.permissions().readonly()
	{
		return Err(error);
	}
	if !*all {
		match ask(path, Issue::ReadOnly) {
			Answer::Cancel => return Err(io::ErrorKind::Interrupted.into()),
			Answer::Once => {}
			Answer::All => *all = true,
		}
	}
	let flags = win::FILE_DISPOSITION_INFO_EX {
		Flags: win::FILE_DISPOSITION_FLAG_DELETE
			| win::FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
	};
	// SAFETY: 所有中のハンドルへ初期化した削除フラグを同期的に渡します
	if unsafe {
		win::SetFileInformationByHandle(
			file.as_raw_handle(),
			win::FileDispositionInfoEx,
			(&raw const flags).cast(),
			size_of::<win::FILE_DISPOSITION_INFO_EX>() as u32,
		)
	} != 0
	{
		return Ok(());
	}
	retry(path, ask, || clear_and_delete(path, file, dispose))
}

//------------------------------------------------------------------------------
/** 拡張削除が使えない共有では同一実体に限り属性を変更します。削除失敗時は読み取り専用を復元します */
//------------------------------------------------------------------------------
fn clear_and_delete(
	path: &Path,
	file: &File,
	delete: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<()> {
	let mut info = win::BY_HANDLE_FILE_INFORMATION::default();
	// SAFETY: file の保持中だけ出力領域を API に貸します
	if unsafe { win::GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
		return Err(io::Error::last_os_error());
	}
	if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
		|| (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 && info.nNumberOfLinks != 1)
	{
		return Err(io::ErrorKind::PermissionDenied.into());
	}
	let writer = File::options()
		.access_mode(win::FILE_READ_ATTRIBUTES | win::FILE_WRITE_ATTRIBUTES)
		.custom_flags(win::FILE_FLAG_BACKUP_SEMANTICS | win::FILE_FLAG_OPEN_REPARSE_POINT)
		.open(path)?;
	if Identity::from_file(file)? != Identity::from_file(&writer)? {
		return Err(io::ErrorKind::InvalidData.into());
	}
	let original = writer.metadata()?.permissions();
	if !original.readonly() {
		return delete(file);
	}
	let mut changed = original.clone();
	#[expect(
		clippy::permissions_set_readonly_false,
		reason = "Win32 専用で読み取り専用属性のみを解除し ACL は変更しない"
	)]
	changed.set_readonly(false);
	writer.set_permissions(changed)?;
	if let Err(err) = delete(file) {
		writer.set_permissions(original)?;
		return Err(err);
	}
	Ok(())
}

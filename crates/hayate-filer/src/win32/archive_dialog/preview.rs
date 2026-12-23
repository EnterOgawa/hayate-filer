//------------------------------------------------------------------------------
/*!
 * - ファイル: preview.rs
 * - 概要: 書庫の選択ファイルを一時領域から開きます。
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

use super::{Dialog, Member, Screen, Stage, archive, workset_dialog};
use crate::win32::{
	activate::{self, Handler},
	file_job::{self, Jobs, Request},
	markdown, media, pdf_viewer, viewer,
};
use std::{fs, io, path::Path, sync::mpsc, thread};
use windows_sys::Win32::Foundation::POINT;

/// 画面を閉じた後に届く結果は受信口とともに破棄します。
pub(super) struct Pending {
	/// 再入力時にも最初の対象を使います。
	member: Member,
	/// 一件の展開結果です。
	rx: mpsc::Receiver<io::Result<Stage>>,
}

/// 閲覧中に利用者が別名保存したファイルは回収対象に含めません。
struct Opened {
	/// 作業領域の境界です。
	stage: Stage,
	/// 一時展開したファイルの相対名です。
	name: String,
}

impl Drop for Opened {
	//------------------------------------------------------------------------------
	/** 閲覧用のファイルと空になった親だけを削除し、使用中の場合は残します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		self.stage.preserve = true;
		let mut path = self.stage.path.join(&self.name);
		if fs::remove_file(&path).is_err() {
			return;
		}
		while path.pop() && path.starts_with(&self.stage.path) {
			if fs::remove_dir(&path).is_err() || path == self.stage.path {
				break;
			}
		}
	}
}

/// 各ビューアーの利用中だけ閲覧用の一時領域を保持します。
#[derive(Default)]
pub(in crate::win32) struct Previews {
	/// 外部アプリの終了は判定できないため、本体終了まで保持します。
	active: Vec<(Handler, Opened)>,
}

//------------------------------------------------------------------------------
/** 内蔵表示と一般文書だけを許可します。実行形式やリンクは関連付けに渡しません。 */
//------------------------------------------------------------------------------
fn supported(path: &Path) -> bool {
	match activate::handler(path) {
		Handler::Image | Handler::Pdf | Handler::Media | Handler::Markdown => true,
		Handler::Associated => path.extension().is_some_and(|ext| {
			[
				"txt", "log", "csv", "tsv", "rtf", "doc", "docx", "xls", "xlsx", "ppt", "pptx",
				"odt", "ods", "odp",
			]
			.iter()
			.any(|name| ext.eq_ignore_ascii_case(name))
		}),
		_ => false,
	}
}

//------------------------------------------------------------------------------
/** 作業スレッドで検証済みの一件だけを一時展開します。失敗時は作業領域を破棄します。 */
//------------------------------------------------------------------------------
fn extract(source: &Path, member: &Member) -> io::Result<Stage> {
	let unique = std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.unwrap_or_default()
		.as_nanos();
	let path =
		std::env::temp_dir().join(format!("HayateFiler-view-{}-{unique}", std::process::id()));
	fs::create_dir(&path)?;
	let stage = Stage {
		path,
		preserve: false,
	};
	archive::copy_members(source, std::slice::from_ref(member), &stage.path)?;
	let file = stage.path.join(&member.name);
	if !file.is_file() {
		return Err(io::ErrorKind::NotFound.into());
	}
	// 外部アプリが保護ビューを判断できるよう一時文書に出所を付ける。
	if activate::handler(&file) == Handler::Associated {
		let mut zone = file.into_os_string();
		zone.push(":Zone.Identifier");
		fs::write(zone, b"[ZoneTransfer]\r\nZoneId=3\r\n")?;
	}
	Ok(stage)
}

//------------------------------------------------------------------------------
/** UI で確定した対象を専用スレッドへ渡します。受付失敗時も一覧と選択を保ちます。 */
//------------------------------------------------------------------------------
pub(super) fn start(dialog: &mut Dialog, member: Member, t: &crate::language::Labels) {
	if dialog.opening.is_some() || dialog.copying {
		dialog.tell(t.context_busy);
		return;
	}
	if member.directory || !supported(Path::new(&member.name)) {
		dialog.tell(t.archive_unsupported);
		return;
	}
	let source = dialog.path.clone();
	let key = dialog.secret.clone();
	let item = member.clone();
	let (tx, rx) = mpsc::channel();
	let worker = thread::Builder::new().spawn(move || {
		let task = || extract(&source, &item);
		let result = match key {
			Some(key) => archive::with_password(&key, task),
			None => task(),
		};
		let _ = tx.send(result);
	});
	if worker.is_ok() {
		dialog.opening = Some(Pending { member, rx });
		dialog.tell(t.archive_opening);
	} else {
		dialog.tell(t.archive_failed);
	}
}

impl Previews {
	//------------------------------------------------------------------------------
	/** UI スレッドで完了分だけを表示し、閉じたビューアーの一時領域を解放します。 */
	//------------------------------------------------------------------------------
	pub(in crate::win32) fn poll(
		&mut self,
		ui: &mut Screen,
		viewer: &mut Option<viewer::Viewer>,
		opening: &mut Jobs,
	) {
		let released: Vec<_> = self
			.active
			.extract_if(.., |(kind, _)| match kind {
				Handler::Pdf => ui.pdf.is_none(),
				Handler::Image => viewer.is_none(),
				Handler::Media => ui.media.is_none(),
				Handler::Markdown => ui.markdown.is_none(),
				_ => false,
			})
			.collect();
		if !released.is_empty() {
			let _ = thread::Builder::new().spawn(move || drop(released));
		}
		let Some(dialog) = ui.archive.as_mut() else {
			return;
		};
		let Some(pending) = dialog.opening.as_ref() else {
			return;
		};
		let response = match pending.rx.try_recv() {
			Ok(value) => value,
			Err(mpsc::TryRecvError::Empty) => return,
			Err(mpsc::TryRecvError::Disconnected) => Err(io::ErrorKind::BrokenPipe.into()),
		};
		let Some(Pending { member, .. }) = dialog.opening.take() else {
			return;
		};
		let t = ui.layout.language.labels();
		let stage = match response {
			Ok(stage) => stage,
			Err(error) if archive::needs_password(&error) => {
				let name = dialog
					.path
					.file_name()
					.unwrap_or_default()
					.to_string_lossy()
					.into_owned();
				let owner = dialog.frame.handle;
				let retry = dialog.secret.take().is_some();
				let key = workset_dialog::archive_password(ui, owner, &name, None, retry);
				if let Some(dialog) = ui.archive.as_mut().filter(|d| d.frame.handle == owner) {
					match key {
						Ok(Some(value)) => {
							dialog.secret = Some(value);
							start(dialog, member, t);
						}
						Ok(None) => dialog.tell(""),
						Err(_) => dialog.tell(t.archive_failed),
					}
				}
				return;
			}
			Err(_) => {
				dialog.tell(t.archive_failed);
				return;
			}
		};
		let path = stage.path.join(&member.name);
		let kind = activate::handler(&path);
		let result = match kind {
			Handler::Pdf => pdf_viewer::open(ui, path),
			Handler::Image => viewer::open(viewer, ui, &path),
			Handler::Media => media::open(ui, &path),
			Handler::Markdown => markdown::open(ui, path),
			Handler::Associated => {
				let request = Request {
					id: file_job::OPEN,
					paths: vec![path],
					point: POINT::default(),
					zip: ui.zip,
					members: Vec::new(),
					sequence: 0,
				};
				if opening.start(request) {
					Ok(())
				} else {
					Err(io::ErrorKind::WouldBlock.into())
				}
			}
			_ => Err(io::ErrorKind::Unsupported.into()),
		};
		let message = if result.is_ok() {
			self.active.push((
				kind,
				Opened {
					stage,
					name: member.name,
				},
			));
			t.archive_viewing
		} else {
			t.open_failed
		};
		if let Some(dialog) = ui.archive.as_ref() {
			dialog.tell(message);
		}
	}
}

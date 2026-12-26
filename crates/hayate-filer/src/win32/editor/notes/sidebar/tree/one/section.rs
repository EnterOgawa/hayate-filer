//------------------------------------------------------------------------------
/*!
 * - ファイル: section.rs
 * - 概要: セクションの全ページを検査して新規フォルダに保存する
 * - バージョン: 01.01.00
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

/// セクション名と元の表示順で並んだページです
pub(in crate::win32::editor::notes::sidebar::tree) struct Section {
	/// フォルダに使用する名前です
	name: String,
	/// 取得に成功したページです
	pub(super) pages: Vec<Page>,
}

//------------------------------------------------------------------------------
/** 長さ付きの文字列を切り出し、途中で切れたデータは拒否します */
//------------------------------------------------------------------------------
fn field<'a>(data: &mut &'a str) -> io::Result<&'a str> {
	let (n, rest) = data.split_once('\n').ok_or(io::ErrorKind::InvalidData)?;
	let (field, tail) = rest
		.split_at_checked(n.parse().map_err(io::Error::other)?)
		.ok_or(io::ErrorKind::InvalidData)?;
	*data = tail;
	Ok(field)
}

//------------------------------------------------------------------------------
/** 全ページが読めるまで保存を開始しません。空白ページにも一覧側のタイトルを使用します */
//------------------------------------------------------------------------------
pub(super) fn decode(data: &str) -> io::Result<Import> {
	let Some(mut rest) = data.strip_prefix("SECTION\n") else {
		return parse(data).map(Import::Page);
	};
	let name = field(&mut rest)?.to_owned();
	let mut pages = Vec::new();
	while !rest.is_empty() {
		let title = field(&mut rest)?;
		let xml = field(&mut rest)?;
		let mut page = parse_with_title(xml, Some(title))?;
		if !title.trim().is_empty() {
			page.title = title.to_owned()
		}
		pages.push(page);
	}
	Ok(Import::Section(Section { name, pages }))
}

impl Section {
	//------------------------------------------------------------------------------
	/** 単一のフォルダ名に整え、管理領域やデバイス名との衝突を防ぎます */
	//------------------------------------------------------------------------------
	fn folder(&self) -> String {
		let name: String = self
			.name
			.trim()
			.chars()
			.take(60)
			.map(|c| {
				if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
					'_'
				} else {
					c
				}
			})
			.collect();
		let name = name.trim_end_matches([' ', '.']);
		if name.is_empty() || book::reserved(name) || !valid_name(name.as_ref()) {
			"OneNote".into()
		} else {
			name.into()
		}
	}

	//------------------------------------------------------------------------------
	/** 新規作業フォルダに全ページを書き、完了時に上書きなしで公開します。失敗時は作成済みのページだけを片付けます */
	//------------------------------------------------------------------------------
	pub(in crate::win32::editor::notes::sidebar::tree) fn save(
		self,
		mut book: book::Book,
		parent: &Path,
	) -> io::Result<Updated> {
		let root = &book.profile.root;
		if book.rows.len() + 1 + self.pages.len() > 10000
			|| parent
				.strip_prefix(root)
				.map_err(io::Error::other)?
				.components()
				.count()
				>= 48
		{
			return Err(io::Error::other(
				"ノートの項目数または階層が上限を超えます。",
			));
		}
		let name = self.folder();
		let partial = self.pages.iter().any(|p| p.partial);
		let tmp = parent.join(format!(
			".import-{:032x}",
			windows_core::GUID::new()?.to_u128()
		));
		fs::create_dir(&tmp)?;
		let mut created = vec![];
		let mut assets = vec![];
		let result = (|| -> io::Result<PathBuf> {
			for page in self.pages {
				created.push(page.save_tracked(root, &tmp, &mut assets)?);
			}
			for n in 1..=10000 {
				let path = parent.join(if n == 1 {
					name.clone()
				} else {
					format!("{name} ({n})")
				});
				match move_item(&tmp, &path) {
					Ok(()) => return Ok(path),
					Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
					Err(e) => return Err(e),
				}
			}
			Err(io::ErrorKind::AlreadyExists.into())
		})();
		let folder = match result {
			Ok(p) => p,
			Err(err) => {
				let mut remain = false;
				for page in created.into_iter().chain(assets) {
					if page
						.canonicalize()
						.is_ok_and(|p| root.canonicalize().is_ok_and(|r| p.starts_with(r)))
					{
						remain |= fs::remove_file(page).is_err();
					} else {
						remain = true;
					}
				}
				if fs::remove_dir(&tmp).is_err() {
					return Err(io::Error::other(format!(
						"{err} 作業フォルダが残りました。{}",
						tmp.display()
					)));
				}
				if remain {
					return Err(io::Error::other(format!(
						"{err} 一部の作業ファイルを削除できませんでした。"
					)));
				}
				return Err(err);
			}
		};
		book.rows.push((folder.clone(), true));
		for p in &created {
			book.rows
				.push((folder.join(p.file_name().unwrap_or_default()), false));
		}
		let select = created
			.first()
			.and_then(|p| p.file_name())
			.map(|name| folder.join(name))
			.unwrap_or(folder);
		if !created.is_empty() {
			book.page = select.clone()
		}
		Ok(Updated {
			book,
			select,
			open: None,
			warning: partial.then(|| "添付ファイル・手書きなどを除いて取り込みました。".into()),
		})
	}
}

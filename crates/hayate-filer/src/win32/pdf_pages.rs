//------------------------------------------------------------------------------
/*!
 * - ファイル: pdf_pages.rs
 * - 概要: PDF のページを指定区間ごとに分割し、複数の PDF を選択順に結合します
 * - バージョン: 01.01.00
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

use std::{
	collections::{HashMap, HashSet},
	fs::{self, File},
	io::{self, Read, Write},
	ops::Range,
	os::windows::ffi::OsStrExt,
	path::{Path, PathBuf},
};

use lopdf::{Document, LoadOptions, Object, ObjectId, dictionary};
use windows_sys::Win32::Storage::FileSystem::MoveFileW;

// 入力を順次解放しても結合結果は保持するため、一回の操作で読む総量を制限する
pub(super) const MAX_INPUT_BYTES: u64 = 256 * 1024 * 1024;

//------------------------------------------------------------------------------
/**
 * 作業スレッドで PDF を分割または結合し、先頭の入力と同じ場所へ新規保存します
 *
 * # Arguments
 *
 * - `paths`: 操作開始時に確定した順序の入力。複数なら全ページを結合します
 * - `ranges`: 単一入力のときの 1 起算の区間列。空欄では各ページを個別に保存します
 *
 * # Returns
 *
 * 公開したファイルのパスを指定順に返します
 *
 * # Errors
 *
 * 対象や区間の不正、保護文書、読込・保存失敗では原本と既存項目を保ちます。
 * 途中で失敗した場合は公開済みの件数を報告し、そのファイルは削除しません
 */
//------------------------------------------------------------------------------
pub(super) fn run(paths: &[PathBuf], ranges: &str) -> io::Result<Vec<PathBuf>> {
	let first = paths.first().ok_or(io::ErrorKind::InvalidInput)?;
	let mut remaining = MAX_INPUT_BYTES;
	// 結合時はすべての入力を取り込むまで出力ファイルを作らない
	if paths.len() > 1 {
		let mut output = Output::new();
		// 入力ごとに参照番号の対応を作り直し、読み込み済みの原本を順次解放する
		for path in paths {
			let (doc, pages) = load(path, &mut remaining)?;
			output.append(&doc, &pages).map_err(invalid)?;
		}
		return Ok(vec![output.save(first, "結合")?]);
	}

	let (doc, pages) = load(first, &mut remaining)?;
	let groups = intervals(ranges, pages.len())?;
	let mut saved = Vec::new();
	// 全区間を検証してから順に一つずつ確定し、失敗後は次の区間へ進まない
	for group in groups {
		let mut suffix = format!("{:03}", group.start + 1);
		// 複数ページなら末尾のページ番号も名前で確認できるようにする
		if group.len() > 1 {
			suffix.push_str(&format!("-{:03}", group.end));
		}
		let mut output = Output::new();
		let result = output
			.append(&doc, &pages[group])
			.map_err(invalid)
			.and_then(|()| output.save(first, &suffix));
		saved.push(result.map_err(|error| {
			io::Error::new(
				error.kind(),
				format!("{} 件を保存後に停止しました。{error}", saved.len()),
			)
		})?);
	}
	Ok(saved)
}

//------------------------------------------------------------------------------
/**
 * `text` の各区間を `count` ページ以内のスライス範囲へ変換します。
 * 空区間、逆順、範囲外、数値不正では途中結果を返しません
 */
//------------------------------------------------------------------------------
pub(super) fn intervals(text: &str, count: usize) -> io::Result<Vec<Range<usize>>> {
	// 空白だけの場合も全ページの個別保存として扱う
	if text.trim().is_empty() {
		return Ok((0..count).map(|index| index..index + 1).collect());
	}
	let invalid_range = || {
		io::Error::new(
			io::ErrorKind::InvalidInput,
			format!("1～{count} ページの範囲を 1-3,4,5-6 の形式で指定してください。"),
		)
	};
	let number = |value: &str| {
		let value = value.trim();
		// 数字以外を符号や省略した境界として受け付けない
		if !value.bytes().all(|byte| byte.is_ascii_digit()) {
			return Err(invalid_range());
		}
		value.parse::<usize>().map_err(|_| invalid_range())
	};
	let mut result = Vec::new();
	// 連続する区間も別の出力として入力順を保つ
	for part in text.split(',') {
		let (start, end) = part.split_once('-').unwrap_or((part, part));
		let (start, end) = (number(start)?, number(end)?);
		// 減算前に下限を確認し、スライスの両端を保証する
		if start == 0 || end < start || end > count {
			return Err(invalid_range());
		}
		result.push(start - 1..end);
	}
	Ok(result)
}

//------------------------------------------------------------------------------
/** PDF の解析失敗を、内容や秘密情報を含まない利用者向けエラーに変換します */
//------------------------------------------------------------------------------
fn invalid(error: lopdf::Error) -> io::Error {
	// 暗号化のために構造を読み取れない場合も保護文書として案内する
	match error {
		lopdf::Error::InvalidPassword
		| lopdf::Error::Decryption(_)
		| lopdf::Error::UnsupportedSecurityHandler(_) => protected(),
		_ => io::Error::new(
			io::ErrorKind::InvalidData,
			"PDF のページ構造を読み取れません。",
		),
	}
}

//------------------------------------------------------------------------------
/** 保護や署名の失われる複製を拒否した理由を返します */
//------------------------------------------------------------------------------
fn protected() -> io::Error {
	io::Error::new(
		io::ErrorKind::PermissionDenied,
		"暗号化または署名済みの PDF は分割・結合できません。",
	)
}

//------------------------------------------------------------------------------
/**
 * `remaining` バイト以内で `path` を読み、文書と表示順のページ番号表を返します。
 * 予算を消費した後の解析失敗でもファイルを変更せず、後続の読み込みを中止します
 */
//------------------------------------------------------------------------------
fn load(path: &Path, remaining: &mut u64) -> io::Result<(Document, Vec<ObjectId>)> {
	let (_, doc, pages) = snapshot(path, remaining)?;
	Ok((doc, pages))
}

//------------------------------------------------------------------------------
/** 上限内で一度だけ原本を読み込み、検証したバイト列と文書、ページ順を返します */
//------------------------------------------------------------------------------
pub(super) fn snapshot(
	path: &Path,
	remaining: &mut u64,
) -> io::Result<(Vec<u8>, Document, Vec<ObjectId>)> {
	let mut bytes = Vec::new();
	File::open(path)?
		.take(*remaining + 1)
		.read_to_end(&mut bytes)?;
	*remaining = remaining.checked_sub(bytes.len() as u64).ok_or_else(|| {
		io::Error::new(
			io::ErrorKind::FileTooLarge,
			"PDF の合計が 256 MiB を超えています。",
		)
	})?;
	let doc = Document::load_mem_with_options(
		&bytes,
		LoadOptions {
			strict: true,
			..Default::default()
		},
	)
	.map_err(invalid)?;

	// 空パスワードで読み込めた場合も暗号化されていた原本を除外する
	if doc.was_encrypted()
		|| doc.trailer.has(b"Encrypt")
		|| doc.objects.values().any(|obj| {
			obj.as_dict().is_ok_and(|dict| {
				dict.has(b"ByteRange")
					|| dict.has_type(b"Sig")
					|| dict.get_deref(b"FT", &doc).and_then(Object::as_name).ok() == Some(b"Sig")
			})
		}) {
		return Err(protected());
	}
	let pages = page_ids(&doc).map_err(invalid)?;
	Ok((bytes, doc, pages))
}

//------------------------------------------------------------------------------
/**
 * `doc` のページツリーを表示順でたどります。
 * 空文書、親子関係の矛盾、循環やページ数の不一致があれば部分的な一覧を返しません
 */
//------------------------------------------------------------------------------
fn page_ids(doc: &Document) -> lopdf::Result<Vec<ObjectId>> {
	let root = doc.catalog()?.get(b"Pages")?.as_reference()?;
	let count = doc
		.get_dictionary(root)?
		.get_deref(b"Count", doc)?
		.as_i64()?;
	let mut seen = HashSet::new();
	let mut pending = vec![(root, None)];
	let mut pages = Vec::new();
	// 外部の Count を確保量に使わず、実際に存在する子だけを一度たどる
	while let Some((id, parent)) = pending.pop() {
		let node = doc.get_dictionary(id)?;
		// 同一ノードの重複と親参照の矛盾を検出し、継承属性の探索を有限にする
		if !seen.insert(id)
			|| node
				.get(b"Parent")
				.ok()
				.map(Object::as_reference)
				.transpose()?
				!= parent
		{
			return Err(lopdf::Error::ReferenceCycle(id));
		}
		// 子を逆順で積み、オブジェクト番号とは独立したページ順を保つ
		match node.get_type()? {
			b"Pages" => {
				let kids = node.get_deref(b"Kids", doc)?.as_array()?;
				// 同一の子配列を参照する不正なツリーで作業領域の増大を防ぐ
				if kids.len() + pending.len() > doc.objects.len() {
					return Err(lopdf::Error::ReferenceLimit);
				}
				// 葉を取り出すときに照合する親の番号も記録する
				for kid in kids.iter().rev() {
					pending.push((kid.as_reference()?, Some(id)));
				}
			}
			b"Page" if parent.is_some() => pages.push(id),
			_ => {
				return Err(lopdf::Error::Syntax(
					"ページツリーの種類が不正です。".into(),
				));
			}
		}
	}
	// 読めた部分だけを保存して成功とみなさない
	if pages.is_empty() || usize::try_from(count)? != pages.len() {
		return Err(lopdf::Error::PageNumberNotFound(1));
	}
	Ok(pages)
}

/// 一つの出力に属するページと、参照するオブジェクトを所有します
struct Output {
	/// 元のカタログや選択外ページを含まない新規文書です
	doc: Document,
	/// 全入力に共通の新しい親です
	root: ObjectId,
	/// 出力順の子ページ参照です
	kids: Vec<Object>,
}

impl Output {
	//------------------------------------------------------------------------------
	/** 新規文書のカタログとページツリーのルートを予約します */
	//------------------------------------------------------------------------------
	fn new() -> Self {
		let mut doc = Document::with_version("1.7");
		let root = doc.new_object_id();
		let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
		doc.trailer.set("Root", catalog);
		Self {
			doc,
			root,
			kids: Vec::new(),
		}
	}

	//------------------------------------------------------------------------------
	/** 検証済みの `source` から `pages` と参照先を複製し、参照切れなら呼び出し側で出力を破棄します */
	//------------------------------------------------------------------------------
	fn append(&mut self, source: &Document, pages: &[ObjectId]) -> lopdf::Result<()> {
		// 新しい形式を使うページの版数を下げない
		if source.version > self.doc.version {
			self.doc.version.clone_from(&source.version);
		}
		let mut ids = HashMap::new();
		let mut pending = Vec::new();
		// ページ同士の参照も解決できるよう、先に対象ページの番号をすべて割り当てる
		for &id in pages {
			let new_id = self.doc.try_new_object_id()?;
			ids.insert(id, new_id);
			self.kids.push(Object::Reference(new_id));
			pending.push((id, new_id));
		}
		// 辞書や画像、書体を再帰呼び出しせずに、発見した参照先がなくなるまで取り込む
		while let Some((id, new_id)) = pending.pop() {
			let mut object = source
				.objects
				.get(&id)
				.ok_or(lopdf::Error::ObjectNotFound(id))?
				.clone();
			let is_page = object.type_name().ok() == Some(b"Page");
			// 元の親参照が旧ページツリー全体を引き込まないようにする
			if is_page {
				let page = object.as_dict_mut()?;
				let mut node = source.get_dictionary(id)?;
				// 事前に循環を検証した親をたどり、最も近い定義だけを引き継ぐ
				while let Ok(parent) = node.get(b"Parent") {
					node = source.get_dictionary(parent.as_reference()?)?;
					// ページツリーで継承される属性を独立したページに移す
					for key in [b"MediaBox".as_slice(), b"CropBox", b"Rotate", b"Resources"] {
						// 子による上書きを優先する
						if !page.has(key)
							&& let Ok(value) = node.get(key)
						{
							page.set(key, value.clone());
						}
					}
				}
				page.remove(b"Parent");
				page.get_deref(b"MediaBox", source)?.as_array()?;
			}
			let mut values = vec![&mut object];
			// 直接オブジェクト内の参照番号も、元の入力ごとに対応付け直す
			while let Some(value) = values.pop() {
				// ストリームは辞書だけを処理し、圧縮された描画データには触れない
				match value {
					Object::Array(items) => values.extend(items),
					Object::Dictionary(dict) => {
						values.extend(dict.iter_mut().map(|(_, item)| item))
					}
					Object::Stream(stream) => {
						values.extend(stream.dict.iter_mut().map(|(_, item)| item))
					}
					Object::Reference(old) => {
						// 未処理の資源だけを登録し、選択外のページへのリンクは切り離す
						if let Some(&mapped) = ids.get(old) {
							*old = mapped;
						} else {
							let target = source
								.objects
								.get(old)
								.ok_or(lopdf::Error::ObjectNotFound(*old))?;
							// 注釈から旧カタログや非選択ページを複製しない
							if matches!(target.type_name(), Ok(b"Page" | b"Pages" | b"Catalog")) {
								*value = Object::Null;
								continue;
							}
							let mapped = self.doc.try_new_object_id()?;
							ids.insert(*old, mapped);
							pending.push((*old, mapped));
							*old = mapped;
						}
					}
					_ => {}
				}
			}
			// 変換済みの番号を元の番号と取り違えないよう最後に親を設定する
			if is_page {
				object.as_dict_mut()?.set("Parent", self.root);
			}
			self.doc.objects.insert(new_id, object);
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** `source` に `suffix` を加えた新規名で公開し、失敗時は自分の一時ファイルを回収します */
	//------------------------------------------------------------------------------
	fn save(mut self, source: &Path, suffix: &str) -> io::Result<PathBuf> {
		let count = i64::try_from(self.kids.len()).map_err(|_| io::ErrorKind::FileTooLarge)?;
		self.doc.objects.insert(
			self.root,
			dictionary! {
				"Type" => "Pages", "Kids" => self.kids, "Count" => count
			}
			.into(),
		);
		let temp = source.with_file_name(format!(
			".hayate-pdf-{}-{:?}.part",
			std::process::id(),
			std::thread::current().id()
		));
		let mut file = File::create_new(&temp)?;
		let result = (|| {
			let mut writer = io::BufWriter::new(&mut file);
			self.doc.save_to(&mut writer)?;
			writer.flush()?;
			drop(writer);
			file.sync_all()?;
			drop(file);
			publish(&temp, source, suffix)
		})();
		// 移動済みのパスは再利用され得るため失敗時だけ回収する
		if let Err(error) = &result
			&& let Err(cleanup) = fs::remove_file(&temp)
		{
			return Err(io::Error::new(
				error.kind(),
				format!(
					"{error} 一時ファイル {} を削除できません。{cleanup}",
					temp.display()
				),
			));
		}
		result
	}
}

//------------------------------------------------------------------------------
/** 圧縮済み RGB 画像一枚と用紙寸法だけで文書を新規作成します。保存失敗時も既存ファイルを保ちます */
//------------------------------------------------------------------------------
pub(super) fn save_image(
	source: &Path,
	suffix: &str,
	[w, h]: [usize; 2],
	dpi: u32,
	rgb: Vec<u8>,
) -> io::Result<PathBuf> {
	let mut out = Output::new();
	let image = out.doc.add_object(lopdf::Stream::new(
		dictionary! {
		"Type"=>"XObject","Subtype"=>"Image","Width"=>w as i64,"Height"=>h as i64,
		"BitsPerComponent"=>8,"ColorSpace"=>"DeviceRGB","Filter"=>"FlateDecode"
		},
		rgb,
	));
	let [x, y] = [w, h].map(|n| n as f32 * 72.0 / dpi as f32);
	let command = format!("q {x:.5} 0 0 {y:.5} 0 0 cm /Im Do Q");
	let contents = out
		.doc
		.add_object(lopdf::Stream::new(dictionary! {}, command.into_bytes()));
	let page = out.doc.add_object(dictionary! {
	"Type"=>"Page","Parent"=>out.root,"Contents"=>contents,
	"MediaBox"=>vec![0.into(),0.into(),x.into(),y.into()],
	"Resources"=>dictionary!{"XObject"=>dictionary!{"Im"=>image}}
	});
	out.kids.push(page.into());
	out.save(source, suffix)
}

//------------------------------------------------------------------------------
/**
 * 完成済みの `temp` を `source` の基底名に `suffix` を加えた名前で確定します。
 * 同名競合時だけ連番で再試行し、失敗時は一時ファイルを呼び出し元に残します
 */
//------------------------------------------------------------------------------
fn publish(temp: &Path, source: &Path, suffix: &str) -> io::Result<PathBuf> {
	let wide = |path: &Path| {
		path.as_os_str()
			.encode_wide()
			.chain([0])
			.collect::<Vec<_>>()
	};
	let from = wide(temp);
	let mut base = source
		.file_stem()
		.ok_or(io::ErrorKind::InvalidInput)?
		.to_owned();
	base.push(format!("_{suffix}"));
	// 保存直前の競合にも対処するため、宛先の存在確認と確定を OS に任せる
	for number in 1..=u32::MAX {
		let mut name = base.clone();
		// 最初の候補では連番を省略する
		if number > 1 {
			name.push(format!(" ({number})"));
		}
		name.push(".pdf");
		let path = source.with_file_name(name);
		let to = wide(&path);
		// SAFETY: 開けたパスに由来する NUL 終端済みの両パスを同期呼び出し中保持する
		let result = super::frame::check(unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) });
		// 既存項目は置換せず、権限不足や接続断では直ちに停止する
		match result {
			Ok(()) => return Ok(path),
			Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
			Err(error) => return Err(error),
		}
	}
	Err(io::ErrorKind::AlreadyExists.into())
}

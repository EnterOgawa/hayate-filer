//------------------------------------------------------------------------------
/*!
 * - ファイル: exchange.rs
 * - 概要: FileZilla の XML と HayateFiler の登録ファイルを読み、設定だけを移行します。
 * - バージョン: 01.01.01
 * - 作成日: 2026/12/18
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

use super::sites::{self, Site};
use quick_xml::{Reader, events::Event};
use std::{
	collections::{HashMap, HashSet},
	fs::File,
	io::{self, Read},
	path::Path,
};
use zeroize::Zeroizing;

//------------------------------------------------------------------------------
/** 元の XML や資格情報を含まない形式エラーを返します。 */
//------------------------------------------------------------------------------
fn invalid() -> io::Error {
	io::ErrorKind::InvalidData.into()
}

//------------------------------------------------------------------------------
/** FileZilla の Unix 用開始ディレクトリを復元します。曖昧な長さや他形式を推測しません。 */
//------------------------------------------------------------------------------
fn directory(text: &str) -> io::Result<String> {
	// 開始フォルダが未指定のときはサーバー既定の位置を使う。
	if text.is_empty() {
		return Ok(String::new());
	}
	let mut rest = text.strip_prefix("1 0").ok_or_else(invalid)?;
	let mut parts = Vec::new();
	// 残りの文字列が尽きるまで文字数とフォルダ名を組にして読む。
	while !rest.is_empty() {
		let (count, path) = rest
			.strip_prefix(' ')
			.and_then(|s| s.split_once(' '))
			.ok_or_else(invalid)?;
		let n = count.parse::<usize>().map_err(|_| invalid())?;
		// 空の要素や過大な長さの指定で後続の階層を誤って読まない。
		if n == 0 || n > 1024 {
			return Err(invalid());
		}
		let bytes = path.chars().take(n).map(char::len_utf8).sum();
		let (part, next) = path.split_at(bytes);
		// 長さの不足や別階層への移動を含む要素は取り込みを拒否する。
		if part.chars().count() != n || part.contains('/') || matches!(part, "." | "..") {
			return Err(invalid());
		}
		parts.push(part);
		rest = next;
	}
	Ok(format!("/{}", parts.join("/")))
}

//------------------------------------------------------------------------------
/** 明示した項目だけを接続設定へ移します。自動 TLS と暗号化必須を区別します。 */
//------------------------------------------------------------------------------
fn site(mut fields: HashMap<String, String>) -> io::Result<Site> {
	let mut take = |key: &str| fields.remove(key).unwrap_or_default();
	let protocol = take("Protocol");
	let login = take("Logontype");
	let sftp = protocol == "1";
	let key = take("Keyfile");
	// 対応していない通信方式や認証方式、基準が不明な相対鍵パスで接続しない。
	if !matches!(protocol.as_str(), "0" | "1" | "4" | "6")
		|| !matches!(login.as_str(), "1" | "2" | "5")
		|| (login == "5" && (!sftp || !Path::new(&key).is_absolute()))
	{
		return Err(io::ErrorKind::Unsupported.into());
	}
	let item = Site {
		name: take("Name"),
		host: take("Host"),
		port: take("Port").parse().map_err(|_| invalid())?,
		user: take("User"),
		secure: protocol != "6",
		prefer_tls: protocol == "0",
		sftp,
		// 鍵認証以外の登録には XML の鍵ファイル欄を持ち込まない。
		key: if login == "5" { key } else { String::new() },
		fingerprint: String::new(),
		remote: directory(&take("RemoteDir"))?,
	};
	// 取り込んだ値にも手動登録と同じ制約を適用する。
	if !sites::valid(&item) {
		return Err(invalid());
	}
	Ok(item)
}

//------------------------------------------------------------------------------
/** UTF-8 XML の Server 直下だけを解析します。外部実体や欠落、重複項目は全体を拒否します。 */
//------------------------------------------------------------------------------
fn parse(xml: &str) -> io::Result<Vec<Site>> {
	let mut reader = Reader::from_str(xml.trim_start_matches('\u{feff}'));
	reader.config_mut().expand_empty_elements = true;
	let mut stack = Vec::<String>::new();
	let mut rows = Vec::new();
	let mut fields = HashMap::new();
	let mut server = None;
	let mut field = None;
	let mut root = false;
	// XML の終端まで要素の階層を追い、不正な構造を見つけたら取り込み全体を中止する。
	loop {
		match reader.read_event().map_err(|_| invalid())? {
			Event::Start(start) => {
				let name = start.name().0;
				// 過大な階層や要素名、値の途中にある子要素を拒否する。
				if stack.len() >= 64 || name.len() > 128 || field.is_some() {
					return Err(invalid());
				}
				// 最上位の開始要素で登録ファイルの形式を判定する。
				if stack.is_empty() {
					// ルートの重複や他形式の XML を受け付けない。
					if root || name != "FileZilla3" {
						return Err(invalid());
					}
					root = true;
				}
				// Servers 配下の登録またはフォルダ内の登録だけを対象にする。
				if name == "Server"
					&& stack.len() >= 2
					&& stack[1] == "Servers"
					&& stack[2..].iter().all(|s| s == "Folder")
				{
					server = Some(stack.len() + 1);
				// Server 直下の接続条件に絞り、パスワードなどを取り込まない。
				} else if server == Some(stack.len())
					&& matches!(
						name,
						"Name"
							| "Host"
							| "Port"
							| "User"
							| "Protocol"
							| "Logontype"
							| "Keyfile"
							| "RemoteDir"
					) {
					// 同じ設定に複数の値がある場合はどちらも採用しない。
					if fields.insert(name.to_owned(), String::new()).is_some() {
						return Err(invalid());
					}
					field = Some(name.to_owned());
				}
				stack.push(name.to_owned());
			}
			Event::End(_) => {
				field = None;
				// 一件分の終了要素で入力を検査し、次の登録と混在させない。
				if server == Some(stack.len()) {
					// XML 内の登録数が上限を超えた場合は途中まで採用しない。
					if rows.len() >= 256 {
						return Err(invalid());
					}
					rows.push(site(std::mem::take(&mut fields))?);
					server = None;
				}
				stack.pop().ok_or_else(invalid)?;
			}
			Event::DocType(_) => return Err(invalid()),
			Event::Text(t) if stack.is_empty() && !t.trim().is_empty() => return Err(invalid()),
			Event::Eof => break,
			event => {
				// 取り込み対象の値だけ文字参照や CDATA を連結する。
				if let Some(value) = field.as_ref().and_then(|f| fields.get_mut(f)) {
					match event {
						Event::Text(t) => value.push_str(&t),
						Event::CData(t) => value.push_str(&t),
						Event::GeneralRef(r) => {
							let reference = format!("&{};", &*r);
							value.push_str(
								&quick_xml::escape::unescape(&reference).map_err(|_| invalid())?,
							);
						}
						_ => {}
					}
					// 分割して届いた値も連結後のバイト数で制限する。
					if value.len() > 4096 {
						return Err(invalid());
					}
				}
			}
		}
	}
	// 途中で切れたデータや登録のない XML を成功として扱わない。
	if !stack.is_empty() || rows.is_empty() {
		return Err(invalid());
	}
	Ok(rows)
}

//------------------------------------------------------------------------------
/** 明示されたファイルだけをワーカーで読みます。XML のパスワードは転記せず読み込み領域を消去します。 */
//------------------------------------------------------------------------------
fn read(path: &Path) -> io::Result<Vec<Site>> {
	// XML を指定した場合だけ FileZilla の移行用解析処理を使う。
	if path
		.extension()
		.is_some_and(|e| e.eq_ignore_ascii_case("xml"))
	{
		const MAX: u64 = 16 * 1024 * 1024;
		let file = File::open(path)?;
		let size = file.metadata()?.len();
		// 入力全体の領域を確保する前に上限を検査する。
		if size > MAX {
			return Err(invalid());
		}
		// パスワードを含むことがあるため、再確保を避けて読み込み後に全体を消去します。
		let mut xml = Zeroizing::new(String::with_capacity(size as usize + 1));
		file.take(size + 1).read_to_string(&mut xml)?;
		// 読み込み中にファイルサイズが変わった場合は解析しない。
		if xml.len() as u64 != size {
			return Err(invalid());
		}
		parse(&xml)
	} else {
		let items = sites::load_from(path)?;
		// 空の登録ファイルで取り込み完了と表示しない。
		if items.is_empty() {
			return Err(invalid());
		}
		Ok(items)
	}
}

//------------------------------------------------------------------------------
/** 同名は既存優先とし全件検証後に一度だけ保存します。失敗時は登録を変更しません。 */
//------------------------------------------------------------------------------
pub(super) fn import(path: &Path) -> io::Result<(Vec<Site>, usize, usize)> {
	let mut items = sites::load()?;
	let before = items.len();
	let mut names: HashSet<_> = items.iter().map(|s| s.name.to_lowercase()).collect();
	let other = read(path)?;
	let total = other.len();
	items.extend(
		other
			.into_iter()
			.filter(|s| names.insert(s.name.to_lowercase())),
	);
	let added = items.len() - before;
	// 全件が重複していたときは保存済みファイルを更新しない。
	if added != 0 {
		sites::save(&items)?;
	}
	Ok((items, added, total - added))
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: directory.rs
 * - 概要: SSH の端末出力から作業ディレクトリの通知を読み取ります。
 * - バージョン: 01.00.00
 * - 作成日: 2026/12/23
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

/// 制御列がパケット境界をまたぐ場合も、上限を超えた文字列を保持しません。
#[derive(Default)]
pub(super) struct Directory {
	/// 受信中の OSC 本文です。
	bytes: Vec<u8>,
	/// OSC 本文を受信しています。
	active: bool,
	/// 直前に ESC を受け取りました。
	escape: bool,
	/// 直近の有効な絶対パスです。
	pub(super) path: Option<String>,
}

impl Directory {
	//------------------------------------------------------------------------------
	/** 直前の出力で始まった制御列に続きを渡す必要がある場合に真を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn receiving(&self) -> bool {
		self.escape || self.active
	}

	//------------------------------------------------------------------------------
	/** 出力は端末にそのまま渡し、送信先の候補だけを更新します。キー入力は発行しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn feed(&mut self, data: &[u8]) {
		for &b in data {
			if self.escape {
				self.escape = false;
				if b == b']' {
					self.active = true;
					self.bytes.clear();
					continue;
				}
				if self.active && b == b'\\' {
					self.finish();
					continue;
				}
				self.active = false;
			}
			if b == 27 {
				self.escape = true;
			} else if self.active {
				if b == 7 {
					self.finish();
				} else if self.bytes.len() < 16384 {
					self.bytes.push(b);
				} else {
					self.active = false;
					self.path = None;
				}
			}
		}
	}

	//------------------------------------------------------------------------------
	/** OSC の作業場所とシェルの利用者名・ホスト名付きタイトルを識別し、無関係な通知は無視します。 */
	//------------------------------------------------------------------------------
	fn finish(&mut self) {
		self.active = false;
		let bytes = self.bytes.as_slice();
		let path = if let Some(uri) = bytes.strip_prefix(b"7;") {
			file_uri(uri)
		} else if let Some(raw) = bytes
			.strip_prefix(b"1337;CurrentDir=")
			.or_else(|| bytes.strip_prefix(b"9;9;"))
		{
			std::str::from_utf8(raw)
				.ok()
				.map(|s| s.trim_matches('"').to_owned())
		} else if let Some(title) = bytes
			.strip_prefix(b"0;")
			.or_else(|| bytes.strip_prefix(b"2;"))
		{
			// 一般的な Bash のタイトルだけを候補にする。通常の出力や入力行は解析しない。
			let Some((user_host, location)) = std::str::from_utf8(title)
				.ok()
				.and_then(|s| s.split_once(':'))
			else {
				return;
			};
			let Some((user, host)) = user_host.split_once('@') else {
				return;
			};
			if user.is_empty() || host.is_empty() || user_host.chars().any(char::is_whitespace) {
				return;
			}
			Some(location.trim_start().to_owned())
		} else {
			return;
		};
		self.path = path.filter(|s| {
			(s.starts_with('/') || s.starts_with("~/")) && !s.chars().any(char::is_control)
		});
	}
}

//------------------------------------------------------------------------------
/** file URI のホスト部は接続先に使用せず、絶対パス部だけを UTF-8 に戻します。 */
//------------------------------------------------------------------------------
fn file_uri(uri: &[u8]) -> Option<String> {
	let body = uri.strip_prefix(b"file://")?;
	let mut path = body[body.iter().position(|&b| b == b'/')?..]
		.iter()
		.copied();
	let mut bytes = Vec::new();
	while let Some(b) = path.next() {
		bytes.push(if b == b'%' {
			let hi = char::from(path.next()?).to_digit(16)?;
			let lo = char::from(path.next()?).to_digit(16)?;
			(hi * 16 + lo) as u8
		} else {
			b
		});
	}
	String::from_utf8(bytes).ok()
}

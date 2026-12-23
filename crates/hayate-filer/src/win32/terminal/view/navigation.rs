//------------------------------------------------------------------------------
/*!
 * - ファイル: navigation.rs
 * - 概要: SSH 端末の一覧から青色のフォルダ名を取り出し、シェル入力を組み立てます。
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

use super::View;
use vt100::{Color, Screen};

//------------------------------------------------------------------------------
/** 通常画面の Bash 形式のプロンプトを検査し、空欄または cd だけの行に補う文字列を返します。 */
//------------------------------------------------------------------------------
fn prefix(screen: &Screen) -> Option<&'static str> {
	let (row, col) = screen.cursor_position();
	if screen.alternate_screen()
		|| screen.hide_cursor()
		|| screen.scrollback() != 0
		|| (row > 0 && screen.row_wrapped(row - 1))
		|| screen.row_wrapped(row)
		|| (col..screen.size().1.get())
			.any(|x| screen.cell(row, x).is_some_and(|c| c.has_contents()))
	{
		return None;
	}
	let line = screen.contents_between(row, 0, row, col);
	let (prompt, tail) = line.split_once(['$', '#'])?;
	if !prompt.is_empty() {
		let (user, rest) = prompt.split_once('@')?;
		let (host, path) = rest.split_once(':')?;
		if user.is_empty()
			|| host.is_empty()
			|| user.contains(char::is_whitespace)
			|| host.contains(char::is_whitespace)
			|| !path.starts_with(['~', '/'])
		{
			return None;
		}
	}
	let input = tail.strip_prefix(' ')?.trim_start_matches(' ');
	match input {
		"" => Some("cd "),
		"cd" => Some(" "),
		_ if input.starts_with("cd ") && input.trim_end_matches(' ') == "cd" => Some(""),
		_ => None,
	}
}

impl View {
	//------------------------------------------------------------------------------
	/** 表示中の座標 x、y が同一行の青い名前なら、単一引数で相対移動する入力を返します。判定不能時は入力しません。 */
	//------------------------------------------------------------------------------
	pub(in crate::win32::terminal) fn directory_command(&self, x: i32, y: i32) -> Option<Vec<u8>> {
		let screen = self.parser.screen();
		let cell = self.display.cell;
		let row = u16::try_from(y.div_euclid(cell.cy)).ok()?;
		let mut start = u16::try_from(x.div_euclid(cell.cx)).ok()?;
		if row >= screen.cursor_position().0
			|| screen.row_wrapped(row)
			|| (row > 0 && screen.row_wrapped(row - 1))
		{
			return None;
		}
		let prefix = prefix(screen)?;
		let blue = |col| {
			screen.cell(row, col).is_some_and(|c| {
				c.has_contents() && matches!(c.fgcolor(), Color::Idx(4 | 12)) && !c.inverse()
			})
		};
		// 全角の右半分も、左のセルと同じ文字を指す。
		if screen.cell(row, start)?.is_wide_continuation() {
			start = start.checked_sub(1)?;
		}
		if !blue(start) {
			return None;
		}
		let mut end = start;
		while start > 0 {
			let prev = start - 1;
			let left = if screen.cell(row, prev)?.is_wide_continuation() {
				prev.checked_sub(1)?
			} else {
				prev
			};
			if !blue(left) {
				break;
			}
			start = left;
		}
		while end < screen.size().1.get() && blue(end) {
			end += 1 + u16::from(screen.cell(row, end)?.is_wide());
		}
		let raw = screen.contents_between(row, start, row, end);
		let name = raw.strip_suffix('/').unwrap_or(&raw);
		// ls が空白を含む名前に付ける外側の引用符だけを取り除く。
		let name = name
			.strip_prefix('\'')
			.and_then(|s| s.strip_suffix('\''))
			.or_else(|| name.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
			.unwrap_or(name);
		if name.trim().is_empty()
			|| name.contains(['/', '\\'])
			|| name.chars().any(char::is_control)
		{
			return None;
		}
		// ./ で CDPATH とオプション解釈を避け、引用符を含む名前もシェルの一引数に限定する。
		Some(format!("{prefix}'./{}'\r", name.replace('\'', "'\\''")).into_bytes())
	}
}

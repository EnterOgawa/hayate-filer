//------------------------------------------------------------------------------
/*!
 * - ファイル: view.rs
 * - 概要: SSH 端末の VT 制御列、表示位置、選択とコピーを管理します。
 * - バージョン: 01.02.00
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

mod navigation;
mod render;

use std::{io, num::NonZeroU16, ops::Range};
use vt100::{Cell, Parser, Screen};
use windows_sys::Win32::Foundation::{HWND, POINT};

// 履歴は通常画面だけに保持し、全画面アプリの出力は混ぜない。
const HISTORY: usize = 2_000;
// 端末一つのセル領域と、一回の受信で生成する制御応答の上限。
const MAX_COLUMNS: i32 = 1_024;
const MAX_ROWS: i32 = 512;
const MAX_REPLY: usize = 4_096;

/// 行、列の順のゼロ起点座標です。選択終端の列だけは最終列の一つ先を許します。
type Position = (u16, u16);

/// 一度の受信で端末側から返す制御応答です。タイトル変更やクリップボード操作は受け付けません。
#[derive(Default)]
struct Replies {
	/// 固定書式の状態応答だけを受信順に保持し、処理後に呼び出し元へ渡します。
	bytes: Vec<u8>,
}

impl vt100::Callbacks for Replies {
	//------------------------------------------------------------------------------
	/** 問い合わせ完了時の端末状態と機種だけに応答し、過剰な連続要求は無視します。 */
	//------------------------------------------------------------------------------
	fn unhandled_csi(
		&mut self,
		screen: &mut Screen,
		first: Option<u8>,
		second: Option<u8>,
		params: &[&[u16]],
		command: char,
	) {
		// 定型応答の最長分を先に確保できない場合は一件全体を返さない。
		if second.is_some() || self.bytes.len() + 16 > MAX_REPLY {
			return;
		}
		// 受け取った文字列を直接入力側へ送り返さず、端末自身の値だけで応答する。
		match (first, command, params) {
			(None, 'n', [[5]]) => self.bytes.extend_from_slice(b"\x1b[0n"),
			(None | Some(b'?'), 'n', [[6]]) => {
				let (row, column) = cursor(screen);
				// 拡張位置報告には主画面のページ番号を付ける。
				let reply = if first.is_some() {
					format!("\x1b[?{};{};1R", row + 1, column + 1)
				} else {
					format!("\x1b[{};{}R", row + 1, column + 1)
				};
				self.bytes.extend_from_slice(reply.as_bytes());
			}
			(None, 'c', [[0]] | []) => self.bytes.extend_from_slice(b"\x1b[?1;2c"),
			(Some(b'>'), 'c', [[0]] | []) => self.bytes.extend_from_slice(b"\x1b[>0;0;0c"),
			_ => {}
		}
	}
}

//------------------------------------------------------------------------------
/** 折り返し待ちでも最終列を超えないように、端末のカーソル位置を行と列で返します。 */
//------------------------------------------------------------------------------
fn cursor(screen: &Screen) -> Position {
	let (row, column) = screen.cursor_position();
	(row, column.min(screen.size().1.get() - 1))
}

//------------------------------------------------------------------------------
/** 画素数 pixels をセル寸法 pitch で割り、全角文字を収められる最小寸法から上限 limit に収めます。 */
//------------------------------------------------------------------------------
fn dimension(pixels: i32, pitch: i32, limit: i32) -> NonZeroU16 {
	// 列数・行数の上限はどちらも u16 に収まり、2 以上に丸めている。
	let cells = (pixels / pitch).clamp(2, limit) as u16;
	NonZeroU16::new(cells).unwrap_or(NonZeroU16::MIN)
}

/// UI スレッドが所有する一端末分の画面です。接続先の変更や入出力待ちは行いません。
pub(super) struct View {
	/// SSH の受信境界をまたいで UTF-8 と制御列の解析状態を保ちます。
	parser: Parser<Replies>,
	/// ウィンドウごとの等幅書体と、実測した半角セルの寸法です。
	display: render::Display,
	/// 表示中のテキスト上の押下位置とドラッグ先です。移動の向きを保ちます。
	selection: Option<(Position, Position)>,
}

impl View {
	//------------------------------------------------------------------------------
	/** UI スレッドで window の DPI に合わせて端末を作り、失敗時は書体を解放します。 */
	//------------------------------------------------------------------------------
	pub(super) fn new(window: HWND) -> io::Result<Self> {
		Ok(Self {
			parser: Parser::new_with_callbacks(
				dimension(30, 1, MAX_ROWS),
				dimension(100, 1, MAX_COLUMNS),
				HISTORY,
				Replies::default(),
			),
			display: render::Display::new(window)?,
			selection: None,
		})
	}

	//------------------------------------------------------------------------------
	/** 本文の幅と高さ（画素）から列数と行数を返し、セルの再配置時だけ選択を解除します。 */
	//------------------------------------------------------------------------------
	pub(super) fn resize(&mut self, width: i32, height: i32) -> (u16, u16) {
		let screen = self.parser.screen();
		// 最小化で画面を狭めると、隠れている行の末尾が失われる。
		if width <= 0 || height <= 0 {
			let (rows, cols) = screen.size();
			return (cols.get(), rows.get());
		}
		let cols = dimension(width, self.display.cell.cx, MAX_COLUMNS);
		let rows = dimension(height, self.display.cell.cy, MAX_ROWS);
		// 同じセル数への再通知で全画面アプリのスクロール範囲を初期化しない。
		if screen.size() != (rows, cols) {
			self.selection = None;
			self.parser.set_size(rows, cols);
		}
		(cols.get(), rows.get())
	}

	//------------------------------------------------------------------------------
	/** 受信順に bytes を解析して必要な応答を返します。選択中の文字が変わると選択を解除します。 */
	//------------------------------------------------------------------------------
	pub(super) fn process(&mut self, bytes: &[u8]) -> Vec<u8> {
		let alternate = self.parser.screen().alternate_screen();
		let selected = self.selected_text();
		self.parser.process(bytes);
		// プロンプトの点滅や選択外の更新はコピーの途中でも許可する。
		if self.selection.is_some()
			&& (alternate != self.parser.screen().alternate_screen()
				|| selected != self.selected_text())
		{
			self.clear_selection();
		}
		std::mem::take(&mut self.parser.callbacks_mut().bytes)
	}

	//------------------------------------------------------------------------------
	/** IME の入力位置に使うカーソルの左上をクライアント座標（画素）で返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn cursor_point(&self) -> POINT {
		let (row, column) = cursor(self.parser.screen());
		POINT {
			x: i32::from(column) * self.display.cell.cx,
			y: i32::from(row) * self.display.cell.cy,
		}
	}

	//------------------------------------------------------------------------------
	/** IME の候補位置に使う一行の高さを画素単位で返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn cell_height(&self) -> i32 {
		self.display.cell.cy
	}

	//------------------------------------------------------------------------------
	/** 接続先がアプリケーション用のカーソルキー制御列を要求している間だけ true を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn application_cursor(&self) -> bool {
		self.parser.screen().application_cursor()
	}

	//------------------------------------------------------------------------------
	/** 貼り付けの前後に開始・終了の制御列が必要な間だけ true を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn bracketed_paste(&self) -> bool {
		self.parser.screen().bracketed_paste()
	}

	//------------------------------------------------------------------------------
	/** マウスのクライアント座標 x、y を最寄りの文字境界へ寄せ、画面外は端に収めます。 */
	//------------------------------------------------------------------------------
	fn boundary(&self, x: i32, y: i32) -> Position {
		let (rows, columns) = self.parser.screen().size();
		let cell = self.display.cell;
		// 丸め後の上下限は画面の行列数で制限され、負数や u16 の超過はない。
		let row = (y / cell.cy).clamp(0, i32::from(rows.get() - 1));
		let column = (x.saturating_add(cell.cx / 2) / cell.cx).clamp(0, i32::from(columns.get()));
		(row as u16, column as u16)
	}

	//------------------------------------------------------------------------------
	/** 押下位置 x、y（画素）を新しい選択の起点とし、クリックだけでは文字を選びません。 */
	//------------------------------------------------------------------------------
	pub(super) fn begin_selection(&mut self, x: i32, y: i32) {
		let anchor = self.boundary(x, y);
		self.selection = Some((anchor, anchor));
	}

	//------------------------------------------------------------------------------
	/** ドラッグ位置 x、y（画素）まで選択を広げます。開始していないときは何もしません。 */
	//------------------------------------------------------------------------------
	pub(super) fn extend_selection(&mut self, x: i32, y: i32) {
		// 選択の取消後に届いた移動通知では範囲を復元しない。
		if let Some((anchor, _)) = self.selection {
			self.selection = Some((anchor, self.boundary(x, y)));
		}
	}

	//------------------------------------------------------------------------------
	/** 描画とコピーに共通の半開区間を返します。逆方向の選択も全角文字の両端にそろえます。 */
	//------------------------------------------------------------------------------
	fn range(&self) -> Option<Range<Position>> {
		let (anchor, end) = self.selection?;
		// 全角文字の中央でクリックしただけなら、文字全体の選択へ広げない。
		if anchor == end {
			return None;
		}
		let screen = self.parser.screen();
		let continuation = |(row, col)| {
			screen
				.cell(row, col)
				.is_some_and(Cell::is_wide_continuation)
		};
		let mut start = anchor.min(end);
		let mut limit = anchor.max(end);
		start.1 = start.1.saturating_sub(u16::from(continuation(start)));
		limit.1 += u16::from(continuation(limit));
		Some(start..limit)
	}

	//------------------------------------------------------------------------------
	/** 空白のドラッグも選択として扱い、右クリック時の意図しない貼り付けを防ぎます。 */
	//------------------------------------------------------------------------------
	pub(super) fn has_selection(&self) -> bool {
		self.range().is_some()
	}

	//------------------------------------------------------------------------------
	/** 強制改行だけを CRLF に直して返します。空選択ではクリップボードを変更しないよう None を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn selected_text(&self) -> Option<String> {
		let Range { start, end } = self.range()?;
		let text = self
			.parser
			.screen()
			.contents_between(start.0, start.1, end.0, end.1);
		(!text.is_empty()).then(|| text.replace('\n', "\r\n"))
	}

	//------------------------------------------------------------------------------
	/** 端末内容や表示位置を変えず選択だけを解除します。 */
	//------------------------------------------------------------------------------
	pub(super) fn clear_selection(&mut self) {
		self.selection = None;
	}

	//------------------------------------------------------------------------------
	/** lines が正なら過去、負なら最新へ指定行分スクロールします。履歴のない代替画面では移動しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn scroll(&mut self, lines: i32) {
		let screen = self.parser.screen_mut();
		let offset = screen.scrollback();
		// Windows x64 では i32 の全域が isize に収まり、最下端を 0 に制限できる。
		screen.set_scrollback(offset.saturating_add_signed(lines as isize));
		// 表示対象が移動した時だけ、古い位置の選択を無効化する。
		if offset != screen.scrollback() {
			self.clear_selection();
		}
	}

	//------------------------------------------------------------------------------
	/** キー入力の送信前に最新の出力位置へ戻り、選択を解除します。 */
	//------------------------------------------------------------------------------
	pub(super) fn bottom(&mut self) {
		self.parser.screen_mut().set_scrollback(0);
		self.clear_selection();
	}
}

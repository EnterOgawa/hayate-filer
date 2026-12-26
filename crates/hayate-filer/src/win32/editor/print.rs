//------------------------------------------------------------------------------
/*!
 * - ファイル: print.rs
 * - 概要: 編集中の本文を等幅で折り返し、選択したプリンターへ全ページを送ります
 * - バージョン: 01.01.00
 * - 作成日: 2026/12/24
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
 *
 * 備考: 印刷先は UI スレッドで選び、本文の取得、組版、印刷は作業スレッドで行います
 */
//------------------------------------------------------------------------------

use std::{io, iter::repeat_n, os::windows::ffi::OsStrExt, path::Path, ptr::null};

use windows_sys::{
	Win32::{
		Foundation::{GlobalFree, HWND, SIZE},
		Graphics::Gdi as gdi,
		Storage::Xps as spool,
		UI::Controls::Dialogs as dlg,
	},
	core::w,
};

use super::{model::next, wide};

// ExtTextOutW が一度に受理する UTF-16 単位数
const MAX_UNITS: usize = 8192;

/// 標準ダイアログから引き継いだ専用 DC を所有し、印刷の確定まで中止責任を持ちます
pub(super) struct Printer {
	/// 画面と共有しないプリンター DC です
	dc: gdi::HDC,
	/// 作業スレッドで作成し、DC の破棄で選択を解除してから解放する書体です
	font: gdi::HFONT,
	/// 文書開始後、正常終了までの失敗で中止要求を送ります
	active: bool,
}

// SAFETY: PrintDlgW で取得した専用 DC の所有権だけを作業スレッドへ移す。
// UI の参照を持たず、フォント作成と印刷は self を消費した後に同じスレッドで完結する
unsafe impl Send for Printer {}

impl Drop for Printer {
	//------------------------------------------------------------------------------
	/** 未確定の印刷を中止し、未送信や途中失敗でも取得済みの資源を一度だけ解放します */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 単独所有の DC を最後に使ったスレッドで処分する。中止処理で元の失敗を上書きしない
		unsafe {
			// 文書開始前や確定後は印刷キューに触れない
			if self.active {
				spool::AbortDoc(self.dc);
			}
			gdi::DeleteDC(self.dc);
			// 書体の作成前に送信を断念した場合は解放対象がない
			if !self.font.is_null() {
				gdi::DeleteObject(self.font);
			}
		}
	}
}

impl Printer {
	//------------------------------------------------------------------------------
	/** 新規に取得した印刷用 dc を引き取ります。無効な場合は所有権を作りません */
	//------------------------------------------------------------------------------
	fn from_dc(dc: gdi::HDC) -> io::Result<Self> {
		// 確定後の DC 取得失敗をダイアログの取消と区別する
		if dc.is_null() {
			return Err(io::Error::other("Printer DC"));
		}
		Ok(Self {
			dc,
			font: std::ptr::null_mut(),
			active: false,
		})
	}

	//------------------------------------------------------------------------------
	/**
	 * UI スレッドで owner を親にして標準印刷ダイアログを開きます
	 *
	 * # Returns
	 *
	 * 確定時は専用 DC の所有者、取消時は None を返します。部数と丁合はドライバーへ委ねます
	 *
	 * # Errors
	 *
	 * ダイアログまたは DC の取得に失敗すると、付属メモリーを解放し、文書を開始せずに返します
	 */
	//------------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "規約第8章の関数契約を rustfmt がタブで字下げするため"
	)]
	pub(super) fn choose(owner: HWND) -> io::Result<Option<Self>> {
		let mut dialog = dlg::PRINTDLGW {
			lStructSize: size_of::<dlg::PRINTDLGW>() as u32,
			hwndOwner: owner,
			Flags: dlg::PD_RETURNDC
				| dlg::PD_USEDEVMODECOPIESANDCOLLATE
				| dlg::PD_NOSELECTION
				| dlg::PD_NOPAGENUMS
				| dlg::PD_HIDEPRINTTOFILE
				| dlg::PD_NOWARNING,
			nCopies: 1,
			nMinPage: 1,
			nMaxPage: u16::MAX,
			..Default::default()
		};
		// SAFETY: 再入可能な同期表示にローカルの設定だけを貸し、直後に同じスレッドで結果を確認する
		let result = unsafe {
			// 確定時にのみドライバー設定を反映済みの DC を引き取る
			if dlg::PrintDlgW(&mut dialog) != 0 {
				Self::from_dc(dialog.hDC).map(Some)
			} else {
				// 拡張エラーのない中断だけが利用者による取消
				match dlg::CommDlgExtendedError() {
					0 => Ok(None),
					code => Err(io::Error::other(format!("PrintDlgW (0x{code:X})"))),
				}
			}
		};
		// 取消も含め、ダイアログが割り当てた付属メモリーをこの場で回収する
		for block in [dialog.hDevMode, dialog.hDevNames] {
			// 未割り当ての設定は解放対象から外す
			if !block.is_null() {
				// SAFETY: 入力時は NULL であり、返された各ブロックを単独で所有している
				unsafe { GlobalFree(block) };
			}
		}
		result
	}

	//------------------------------------------------------------------------------
	/** 印刷用書体を選択し、半角一桁の実測幅と高さを画素で返します。失敗時は文書を開始しません */
	//------------------------------------------------------------------------------
	fn select_font(&mut self, dpi: i32, points: u8) -> io::Result<SIZE> {
		let pixels = ((i64::from(dpi) * i64::from(points) + 36) / 72).max(1) as i32;
		// SAFETY: 正の解像度に対して ポイント指定の文字高と終端付き固定名を渡す
		self.font = unsafe {
			gdi::CreateFontW(
				-pixels,
				0,
				0,
				0,
				gdi::FW_NORMAL as i32,
				0,
				0,
				0,
				u32::from(gdi::SHIFTJIS_CHARSET),
				0,
				0,
				0,
				u32::from(gdi::FIXED_PITCH | gdi::FF_MODERN),
				w!("MS Gothic"),
			)
		};
		let mut size = SIZE::default();
		// SAFETY: DC と書体は同一所有者が印刷終了まで保持し、計測用の一文字と出力領域は同期中有効
		let measured = unsafe {
			!self.font.is_null()
				&& !gdi::SelectObject(self.dc, self.font).is_null()
				&& gdi::GetTextExtentPoint32W(self.dc, w!("0"), 1, &mut size) != 0
		};
		// 計測不能のまま桁数や行数を算出しない
		if !measured || size.cx <= 0 || size.cy <= 0 {
			return Err(io::Error::other("Printer font"));
		}
		Ok(size)
	}

	//------------------------------------------------------------------------------
	/** 印刷先の実測値と指定ポイント数で版面を確定します。失敗や取消では印刷を開始しません */
	//------------------------------------------------------------------------------
	pub(super) fn prepare(mut self, points: u8) -> io::Result<Prepared> {
		if !super::menu::POINTS.contains(&points) {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		// SAFETY: ワーカーが専有する印刷用 DC から解像度と印刷可能範囲だけを照会する
		let cap = |index: u32| unsafe { gdi::GetDeviceCaps(self.dc, index as i32) };
		let (dpi_x, dpi_y) = (cap(gdi::LOGPIXELSX), cap(gdi::LOGPIXELSY));
		let (width, height) = (cap(gdi::HORZRES), cap(gdi::VERTRES));
		// 各辺に半インチの余白を確保できなければ範囲外に描画しない
		if dpi_x <= 0 || dpi_y <= 0 || width <= dpi_x || height <= dpi_y {
			return Err(io::ErrorKind::InvalidData.into());
		}
		let cell = self.select_font(dpi_y, points)?;
		let pitch = cell.cy.saturating_add(cell.cy / 5);
		let columns = (width - dpi_x) / cell.cx;
		let rows = (height - dpi_y) / pitch;
		// 全角一文字が入る幅と一行分の高さを保証し、送り幅の計算も i32 の範囲内に収める
		if columns < 2 || rows == 0 {
			return Err(io::ErrorKind::InvalidData.into());
		}

		Ok(Prepared {
			printer: self,
			dpi_x,
			dpi_y,
			pitch,
			columns,
			rows,
			cell,
		})
	}
}

/// 印刷前の判定と描画で同じ書体と用紙寸法を共有します
pub(super) struct Prepared {
	/// 書体を選択した印刷先です
	printer: Printer,
	/// 水平解像度です
	dpi_x: i32,
	/// 垂直解像度です
	dpi_y: i32,
	/// 行送りの画素数です
	pitch: i32,
	/// 一段に入る半角文字数です
	columns: i32,
	/// 用紙一枚の最大行数です
	rows: i32,
	/// 半角一文字の寸法です
	cell: SIZE,
}

impl Prepared {
	//------------------------------------------------------------------------------
	/** 最初に折り返す行まで読みます。失敗時は印刷を開始せずエラーを返します */
	//------------------------------------------------------------------------------
	pub(super) fn needs_wrap(
		&self,
		tab: usize,
		lines: impl Iterator<Item = io::Result<String>>,
	) -> io::Result<bool> {
		for line in lines {
			if overflows(&line?, tab, self.columns as usize) {
				return Ok(true);
			}
		}
		Ok(false)
	}

	//------------------------------------------------------------------------------
	/**
	 * 作業スレッドで本文を順に取得し、印刷用 DC を消費して全ページを印刷します
	 *
	 * # Arguments
	 *
	 * - `title`: 印刷キューに表示する文書名です
	 * - `tab`: 印刷開始時のタブ幅（半角桁数）です
	 * - `lines`: 改行を除く論理行を順に渡すイテレーターです。空行も一行として扱います
	 *
	 * # Returns
	 *
	 * 最終ページまでスプーラーへ送信し、文書を確定できたときに成功します
	 *
	 * # Errors
	 *
	 * 読み取り、組版、印刷の失敗を返します。開始済みの文書は中止を要求します。
	 * 既に機器へ出力されたページは取り消せないことがあります
	 */
	//------------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "規約第8章の関数契約を rustfmt がタブで字下げするため"
	)]
	pub(super) fn print(
		self,
		title: &str,
		tab: usize,
		lines: impl Iterator<Item = io::Result<String>>,
	) -> io::Result<()> {
		self.print_to(title, tab, lines, None)
	}

	//------------------------------------------------------------------------------
	/** 通常はドライバー既定の出力、PDF 試験時だけ指定の絶対パスへ印刷し、失敗時は中止を要求します */
	//------------------------------------------------------------------------------
	fn print_to(
		self,
		title: &str,
		tab: usize,
		lines: impl Iterator<Item = io::Result<String>>,
		output: Option<&Path>,
	) -> io::Result<()> {
		// 誤った出力先や不正なタブ間隔で印刷を始めない
		if title.contains('\0')
			|| !matches!(tab, 2 | 4 | 8)
			|| output
				.is_some_and(|p| !p.is_absolute() || p.as_os_str().encode_wide().any(|u| u == 0))
		{
			return Err(io::ErrorKind::InvalidInput.into());
		}
		let Self {
			mut printer,
			dpi_x,
			dpi_y,
			pitch,
			columns,
			rows,
			cell,
		} = self;
		let title = wide(title);
		let path = output.map(|p| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>());
		let info = spool::DOCINFOW {
			cbSize: size_of::<spool::DOCINFOW>() as i32,
			lpszDocName: title.as_ptr(),
			lpszOutput: path.as_ref().map_or(null(), |p| p.as_ptr()),
			..Default::default()
		};
		// SAFETY: 文書名と任意の出力パスは終端済みであり、文書の送信中は生存する
		check(unsafe { spool::StartDocW(printer.dc, &info) })?;
		printer.active = true;
		// SAFETY: 文書開始済みの専用 DC へ最初の一枚を送る。空の文書でも白紙一枚にする
		check(unsafe { spool::StartPage(printer.dc) })?;
		let mut row = 0;
		wrap_lines(lines, tab, columns as usize, cell.cx, |text, advances| {
			// 次の行が実際に存在する場合だけ改ページし、用紙末尾に余分な白紙を加えない
			if row == rows {
				// SAFETY: 開始済みページへの描画を終え、同じ文書内で次の一枚だけを開始する
				unsafe {
					check(spool::EndPage(printer.dc))?;
					check(spool::StartPage(printer.dc))?;
				}
				row = 0;
			}
			let y = dpi_y / 2 + row * pitch;
			row += 1;
			// 空行は行高だけを消費し、GDI へ空の文字列を渡さない
			if !text.is_empty() {
				// SAFETY: UTF-16 長は MAX_UNITS 以下。同期描画中だけ同数の送り幅と共に借用する
				check(unsafe {
					gdi::ExtTextOutW(
						printer.dc,
						dpi_x / 2,
						y,
						0,
						null(),
						text.as_ptr(),
						text.len() as u32,
						advances.as_ptr(),
					)
				})?;
			}
			Ok(())
		})?;
		// SAFETY: 未完了の描画がなく、最後の一枚と文書を順番に一度だけ確定する
		unsafe {
			check(spool::EndPage(printer.dc))?;
			check(spool::EndDoc(printer.dc))?;
		}
		printer.active = false;
		Ok(())
	}
}

//------------------------------------------------------------------------------
/** 印刷 API の正の戻り値を成功とし、失敗時は後続 API の呼び出し前に OS エラーを取得します */
//------------------------------------------------------------------------------
fn check(status: i32) -> io::Result<()> {
	// 文書開始時はジョブ ID、ページ処理と描画では成功値が正になる
	if status <= 0 {
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 論理行を半角 columns 桁で折り返し、各行の UTF-16 と画素単位の送り幅を draw に貸します。
 * tab は設定済みのタブ間隔、step は半角一桁の幅です。読込や描画の失敗で以降の取得を止めます
 */
//------------------------------------------------------------------------------
fn wrap_lines(
	lines: impl Iterator<Item = io::Result<String>>,
	tab: usize,
	columns: usize,
	step: i32,
	mut draw: impl FnMut(&[u16], &[i32]) -> io::Result<()>,
) -> io::Result<()> {
	let mut text = Vec::new();
	let mut advances = Vec::new();
	// 各論理行の取得後、用紙一行分の領域だけを繰り返し使い、最初のエラーで停止する
	for line in lines {
		let line = line?;
		let mut position = 0;
		let mut used = 0;
		// 元の行頭を基準に空白へ展開する。長い行でもタブ間隔内の位置だけを保持する
		let expanded = line.chars().flat_map(|ch| {
			let end = next(position, ch, tab);
			let width = end - position;
			position = end % tab;
			// タブは途中で折り返せるよう半角空白に分ける
			match ch {
				'\t' => repeat_n((' ', 1), width),
				_ => repeat_n((ch, width), 1),
			}
		});
		// 文字単位で収容し、全角文字やサロゲートペアを用紙の左右に分割しない
		for (ch, width) in expanded {
			// 次の一文字が収まらないときだけ現在の行を確定する
			if used + width > columns || text.len() + ch.len_utf16() > MAX_UNITS {
				draw(&text, &advances)?;
				text.clear();
				advances.clear();
				used = 0;
			}
			text.extend_from_slice(ch.encode_utf16(&mut [0; 2]));
			// サロゲートペアは末尾の単位にだけ送り幅を持たせる
			advances.resize(text.len() - 1, 0);
			advances.push(step * width as i32);
			used += width;
		}
		draw(&text, &advances)?;
		text.clear();
		advances.clear();
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 印刷時と同じ桁送りと GDI の長さ制限で、用紙に収まらない最初の文字を判定します */
//------------------------------------------------------------------------------
fn overflows(line: &str, tab: usize, columns: usize) -> bool {
	let mut col = 0;
	let mut units = 0;
	for ch in line.chars() {
		let end = next(col, ch, tab);
		units += if ch == '\t' {
			end - col
		} else {
			ch.len_utf16()
		};
		if end > columns || units > MAX_UNITS {
			return true;
		}
		col = end;
	}
	false
}

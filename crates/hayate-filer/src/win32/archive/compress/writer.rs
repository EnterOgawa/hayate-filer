//------------------------------------------------------------------------------
/*!
 * - ファイル: writer.rs
 * - 概要: Windows の libarchive 3 で検査済みの項目を作業ファイルへ順次出力します。
 * - バージョン: 01.01.00
 * - 作成日: 2026/12/17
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
	ffi::{CStr, c_char, c_void},
	fs::{File, Metadata},
	io::{self, Read, Write},
	os::windows::fs::MetadataExt,
	panic::{AssertUnwindSafe, catch_unwind},
	slice,
};

use super::super::formats::{Library, symbol};

/// libarchive が所有する書庫または項目を示す不透明なポインターです。
type Handle = *mut c_void;
/// 書庫または項目を一つ生成する C 関数です。
type New = unsafe extern "C" fn() -> Handle;
/// 項目の属性を一つ設定する C 関数です。
type Set<T> = unsafe extern "C" fn(Handle, T);
/// 項目の更新時刻を秒・ナノ秒で設定する C 関数です。
type SetTime = unsafe extern "C" fn(Handle, i64, i32);
/// 現在の項目のヘッダーを出力する C 関数です。
type Header = unsafe extern "C" fn(Handle, Handle) -> i32;
/// 本文から指定した byte 数までを読み取る C 関数です。
type Data = unsafe extern "C" fn(Handle, *const c_void, usize) -> isize;
/// 書庫一つを受け取る終了処理です。
type Action = unsafe extern "C" fn(Handle) -> i32;
/// 書庫と終端付きの形式名またはオプションを受け取る設定処理です。
type Configure = unsafe extern "C" fn(Handle, *const c_char) -> i32;
/// 開始・終了用の省略可能なコールバックです。
type Hook = Option<unsafe extern "C" fn(Handle, *mut c_void) -> i32>;
/// 出力バッファを同期的に書き込むコールバックです。
type WriteCallback = unsafe extern "C" fn(Handle, *mut c_void, *const c_void, usize) -> isize;
/// 書庫とコールバック用の借用データを関連付ける関数です。
type Open = unsafe extern "C" fn(Handle, *mut c_void, Hook, WriteCallback, Hook, Hook) -> i32;

/// 書庫を解放するまで同一ワーカーで保持するコールバックの出力先です。
struct Output<'a> {
	/// 呼び出し元が排他的に作成した作業ファイルです。
	file: &'a File,
	/// DLL の汎用エラーで失わないよう、最初の書き込みエラーを記録します。
	error: Option<io::Error>,
}

//------------------------------------------------------------------------------
/**
 * 圧縮済みの一ブロックを書き込み、成功時は byte 数、失敗時は -1 を返します。
 *
 * # Safety
 *
 * context は write の所有する有効な Output を指し、同一スレッドで再入せずに呼び出します。
 * length が正なら、data は呼び出し中に length byte を読み取れる別領域を指す必要があります。
 */
//------------------------------------------------------------------------------
unsafe extern "C" fn output_block(
	_archive: Handle,
	context: *mut c_void,
	data: *const c_void,
	length: usize,
) -> isize {
	// 空のブロックではデータポインターを参照しない。
	if length == 0 {
		return 0;
	}
	// Rust のスライスと la_ssize_t で表現できない長さは拒否する。
	let Ok(count) = isize::try_from(length) else {
		return -1;
	};
	// SAFETY: 出力先の排他的な借用と入力の読み取りはこのコールバック内だけで終了する。
	let output = unsafe { &mut *context.cast::<Output<'_>>() };
	// SAFETY: 正の長さを検査済み。DLL は同期呼び出しの完了まで有効なバッファを渡す。
	let bytes = unsafe { slice::from_raw_parts(data.cast::<u8>(), length) };
	// 最初の失敗を保持し、失敗後に残りの書き込みを続けない。
	if output.error.is_some() {
		return -1;
	}
	// panic は呼び出し元の C 側に伝播させず、以後は作業ファイルごと破棄する。
	match catch_unwind(AssertUnwindSafe(|| output.file.write_all(bytes))) {
		Ok(Ok(())) => return count,
		Ok(Err(error)) => output.error = Some(error),
		Err(_) => output.error = Some(io::ErrorKind::Other.into()),
	}
	-1
}

/// 一つの書庫と、項目ごとに繰り返し使用する libarchive 3 の関数です。
/// write の内部でのみ生成し、DLL と出力先の存続中に処理・解放します。
struct Writer<'a> {
	/// 関数ポインターと書庫が有効な間、呼び出し元から借用する DLL です。
	library: &'a Library,
	/// archive_write_new の所有権を受け取った書庫です。
	archive: Handle,
	/// 終端書き込みに成功した後だけ真です。
	closed: bool,
	/// 失敗時の暗黙の終端出力を防ぎます。
	fail: Action,
	/// 書庫のバッファを解放します。
	free: Action,
	/// 現在の診断文を借用します。
	error: unsafe extern "C" fn(Handle) -> *const c_char,
	/// 新しい項目を生成します。
	new_entry: New,
	/// 生成した項目を解放します。
	free_entry: unsafe extern "C" fn(Handle),
	/// UTF-16 の相対パスを項目内に複製します。
	set_path: Set<*const u16>,
	/// ファイル種別と属性を設定します。
	set_mode: Set<u16>,
	/// 元データの byte 数を設定します。
	set_size: Set<i64>,
	/// 最終更新時刻を秒とナノ秒で設定します。
	set_time: SetTime,
	/// 項目のヘッダーを記録します。
	header: Header,
	/// 通常ファイルの本文を順次記録します。
	data: Data,
	/// 項目の終端を書き込みます。
	finish: Action,
	/// 全項目で再利用する本文の読み取り領域です。
	buffer: Vec<u8>,
}

impl<'a> Writer<'a> {
	//------------------------------------------------------------------------------
	/** DLL から書き込みと解放の関数を取得し、全取得に成功した場合だけ書庫の所有権を受け取ります。 */
	//------------------------------------------------------------------------------
	fn new(library: &'a Library) -> io::Result<Self> {
		// SAFETY: libarchive 3 の archive.h と archive_entry.h の Windows 用 C ABI に対応させる。
		// DLL は返却する書庫より長く生存し、初期化中の失敗ではまだ書庫を所有していない。
		let mut writer = unsafe {
			Self {
				library,
				archive: std::ptr::null_mut(),
				closed: false,
				fail: symbol!(library, c"archive_write_fail", Action),
				free: symbol!(library, c"archive_write_free", Action),
				error: symbol!(
					library,
					c"archive_error_string",
					unsafe extern "C" fn(Handle) -> *const c_char
				),
				new_entry: symbol!(library, c"archive_entry_new", New),
				free_entry: symbol!(library, c"archive_entry_free", unsafe extern "C" fn(Handle)),
				set_path: symbol!(library, c"archive_entry_copy_pathname_w", Set<*const u16>),
				set_mode: symbol!(library, c"archive_entry_set_mode", Set<u16>),
				set_size: symbol!(library, c"archive_entry_set_size", Set<i64>),
				set_time: symbol!(library, c"archive_entry_set_mtime", SetTime),
				header: symbol!(library, c"archive_write_header", Header),
				data: symbol!(library, c"archive_write_data", Data),
				finish: symbol!(library, c"archive_write_finish_entry", Action),
				buffer: vec![0; 64 * 1024],
			}
		};
		// SAFETY: 解放関数を先に確保し、同じ DLL の引数なしの生成関数を一度呼ぶ。
		writer.archive = unsafe { symbol!(library, c"archive_write_new", New)() };
		// 割り当て失敗時には無効なハンドルを使用しない。
		if writer.archive.is_null() {
			return Err(io::ErrorKind::OutOfMemory.into());
		}
		Ok(writer)
	}

	//------------------------------------------------------------------------------
	/** 開く前の書庫に形式と内蔵圧縮方式を設定します。未対応の方式では外部コマンドを使用せず中止します。 */
	//------------------------------------------------------------------------------
	fn configure(&self, format: &CStr, filter: Option<&CStr>, zip_level: u8) -> io::Result<()> {
		let library = self.library;
		let archive = self.archive;
		// 圧縮方式を登録する前に、DLL に内蔵された対応ライブラリだけを使用できることを確認する。
		let version = match (format.to_bytes(), filter.map(CStr::to_bytes)) {
			(b"zip", None) | (_, Some(b"gzip")) => Some(c"archive_zlib_version"),
			(_, Some(b"xz")) => Some(c"archive_liblzma_version"),
			(_, Some(b"bzip2")) => Some(c"archive_bzlib_version"),
			(_, Some(b"zstd")) => Some(c"archive_libzstd_version"),
			(b"paxr", None) => None,
			_ => return Err(super::invalid()),
		};
		// 非圧縮 TAR には追加のライブラリを要求しない。
		if let Some(version) = version {
			// SAFETY: 上記の関数はいずれも引数を持たず、版情報への借用ポインターまたは NULL を返す。
			let embedded =
				unsafe { symbol!(library, version, unsafe extern "C" fn() -> *const c_char)() };
			// DLL が圧縮方式を内蔵していなければ、名前から外部プログラムを探さない。
			if embedded.is_null() {
				return Err(io::ErrorKind::Unsupported.into());
			}
		}
		// SAFETY: 開始前の書庫と NUL 終端名を libarchive 3 の形式指定関数に渡す。
		self.check(unsafe {
			symbol!(library, c"archive_write_set_format_by_name", Configure)(
				archive,
				format.as_ptr(),
			)
		})?;
		// ZIP は圧縮レベルを明示し、Windows のコードページを経由しない。
		if format == c"zip" {
			// 保存値から無圧縮、速度優先、標準、高圧縮の DEFLATE 設定に対応付ける。
			let zip = match zip_level {
				0 => c"zip:compression=store,zip:hdrcharset=UTF-8",
				1 => c"zip:compression-level=1,zip:hdrcharset=UTF-8",
				2 => c"zip:compression-level=6,zip:hdrcharset=UTF-8",
				3 => c"zip:compression-level=9,zip:hdrcharset=UTF-8",
				_ => return Err(super::invalid()),
			};
			// SAFETY: ZIP に設定済みの書庫と静的な NUL 終端文字列を使用する。
			self.check(unsafe {
				symbol!(library, c"archive_write_set_options", Configure)(archive, zip.as_ptr())
			})?;
		}
		// 内蔵圧縮方式を一つだけ追加する。警告でも開始しない。
		if let Some(filter) = filter {
			// SAFETY: 開始前の書庫と、呼び出し中有効な終端付きのフィルター名を使用する。
			self.check(unsafe {
				symbol!(library, c"archive_write_add_filter_by_name", Configure)(
					archive,
					filter.as_ptr(),
				)
			})?;
		}
		// SAFETY: 開始前の書庫で最終ブロックの単位を 1 byte にし、末尾のゼロ埋めを防ぐ。
		self.check(unsafe {
			symbol!(
				library,
				c"archive_write_set_bytes_in_last_block",
				unsafe extern "C" fn(Handle, i32) -> i32
			)(archive, 1)
		})
	}

	//------------------------------------------------------------------------------
	/** 成功以外の戻り値を警告も含めて失敗に変換し、解放前に書庫の診断文を複製します。 */
	//------------------------------------------------------------------------------
	fn check(&self, status: i32) -> io::Result<()> {
		// 警告には名前の欠落なども含まれるので、完全な成功だけを許可する。
		if status == 0 {
			return Ok(());
		}
		// SAFETY: この書庫と DLL は呼び出し中有効。エラー文字列の所有権は DLL にある。
		let message = unsafe { (self.error)(self.archive) };
		// 詳細を持たない失敗でも、正常終了にはしない。
		if message.is_null() {
			return Err(io::Error::other("書庫の書き込みに失敗しました。"));
		}
		// SAFETY: 次の API 呼び出しより前に、NULL 以外の終端付き診断文を読み取る。
		let reason = unsafe { CStr::from_ptr(message) }.to_string_lossy();
		Err(io::Error::other(format!(
			"書庫の書き込みに失敗しました。{reason}"
		)))
	}
}

impl super::ItemWriter for Writer<'_> {
	//------------------------------------------------------------------------------
	/**
	 * 検査済みの相対名と、読み取り専用ハンドルから取得した属性・本文を記録します。
	 * 読み書きの失敗、または宣言した byte 数との不一致では書庫を未完成のまま返します。
	 */
	//------------------------------------------------------------------------------
	#[expect(
		clippy::tabs_in_doc_comments,
		reason = "契約コメントをタブで字下げします。"
	)]
	fn add(&mut self, name: &str, mut source: &File, metadata: &Metadata) -> io::Result<()> {
		let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
		let mut left = super::payload_size(metadata);
		let size = i64::try_from(left).map_err(|_| super::invalid())?;
		// 種別を明示し、フォルダには走査可能な権限を記録する。
		let mode = if metadata.is_dir() {
			0o040755
		} else {
			0o100644
		};
		// FILETIME は 1601 年からの 100 ns 単位。秒の商とナノ秒の剰余はいずれも変換先に収まる。
		let ticks = metadata.last_write_time();
		let seconds = (ticks / 10_000_000) as i64 - 11_644_473_600;
		let nanos = (ticks % 10_000_000 * 100) as i32;
		// SAFETY: 同じ DLL の entry_free で後始末する独立した項目を一つ取得する。
		let entry = unsafe { (self.new_entry)() };
		// 割り当て失敗時には項目を参照しない。
		if entry.is_null() {
			return Err(io::ErrorKind::OutOfMemory.into());
		}
		// SAFETY: 項目と NUL 終端の UTF-16 名はヘッダー出力中有効。設定関数は値を複製する。
		// 途中に Rust の早期 return はなく、成否にかかわらず同じ DLL で項目を一度だけ解放する。
		let status = unsafe {
			(self.set_path)(entry, wide.as_ptr());
			(self.set_mode)(entry, mode);
			(self.set_size)(entry, size);
			(self.set_time)(entry, seconds, nanos);
			let status = (self.header)(self.archive, entry);
			(self.free_entry)(entry);
			status
		};
		self.check(status)?;
		// 宣言した長さを読み切るまで分割し、短い入力をライブラリにゼロ埋めさせない。
		while left != 0 {
			let length = left.min(self.buffer.len() as u64) as usize;
			source.read_exact(&mut self.buffer[..length])?;
			// SAFETY: 同期処理中だけ確保済みの length byte を読み取らせる。
			let count = unsafe { (self.data)(self.archive, self.buffer.as_ptr().cast(), length) };
			// 書き込みが途中で止まった場合、その項目を完了扱いしない。
			if count != length as isize {
				return Err(io::Error::other("項目を最後まで書き込めませんでした。"));
			}
			left -= length as u64;
		}
		// SAFETY: ヘッダーに続く全データを送出済みで、対象書庫は未終了。
		self.check(unsafe { (self.finish)(self.archive) })
	}
}

impl Drop for Writer<'_> {
	//------------------------------------------------------------------------------
	/** 失敗時は残りの項目を出力せず、所有する書庫を生成したワーカーで一度だけ解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// 初期化途中では書庫自体を取得できていない場合がある。
		if self.archive.is_null() {
			return;
		}
		// 中止時は free による暗黙の close で入力不足分を埋めない。
		if !self.closed {
			// SAFETY: 取得した書庫はまだ解放しておらず、DLL と出力先も有効。
			unsafe { (self.fail)(self.archive) };
		}
		// SAFETY: 終了処理または中止済みで、後続の書庫アクセスはない。
		unsafe { (self.free)(self.archive) };
	}
}

//------------------------------------------------------------------------------
/**
 * 書庫形式と圧縮方式を設定し、呼び出し元が列挙した項目をワーカー上で同期出力します。
 * 作業ファイルの所有権は呼び出し元にあり、全項目と終端が成功した場合にだけ確定できます。
 * 途中失敗時には DLL の資源を解放し、書き込み先の OS エラーを優先して返します。
 */
//------------------------------------------------------------------------------
pub(super) fn write(
	file: &File,
	format: &CStr,
	filter: Option<&CStr>,
	zip_level: u8,
	visit: impl FnOnce(&mut dyn super::ItemWriter) -> io::Result<()>,
) -> io::Result<()> {
	let library = Library::load()?;
	let mut output = Output { file, error: None };
	let mut writer = Writer::new(&library)?;
	writer.configure(format, filter, zip_level)?;
	let archive = writer.archive;
	// SAFETY: libarchive 3 の開始・終了関数に対応する C ABI を指定する。
	let (open, close) = unsafe {
		(
			symbol!(library, c"archive_write_open2", Open),
			symbol!(library, c"archive_write_close", Action),
		)
	};
	let context = (&raw mut output).cast();
	let result = (|| {
		// SAFETY: 出力先を移動・再借用せず、同一ワーカーで同期コールバックを完了してから書庫を解放する。
		writer.check(unsafe { open(archive, context, None, output_block, None, None) })?;
		visit(&mut writer)?;
		// SAFETY: 全項目の出力完了後、有効な書庫を一度だけ閉じる。出力先も保持中。
		writer.check(unsafe { close(archive) })?;
		writer.closed = true;
		Ok(())
	})();
	drop(writer);
	// コールバックで発生した I/O エラーがあれば、呼び出し元に OS の失敗理由を残す。
	match output.error {
		Some(error) => Err(error),
		None => result,
	}
}

//------------------------------------------------------------------------------
/*!
 * - ファイル: reader.rs
 * - 概要: ZIP と圧縮ストリームを検査し、暗号化 ZIP を 7z.dll に渡します。
 * - バージョン: 01.02.00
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
	ffi::{CStr, CString, c_char, c_void},
	fs::File,
	io::{self, Read, Seek, SeekFrom, Write},
	panic::{AssertUnwindSafe, catch_unwind},
	ptr,
	time::{Duration, UNIX_EPOCH},
};

use flate2::Crc;
use windows_sys::Win32::Globalization::GetACP;

use super::{Library, Target, invalid, seven_read, symbol, zip};

// libarchive 3 の archive.h が定義する書庫形式と内蔵デコーダの識別子。
const FORMAT_RAW: i32 = 0x90000;
const FILTER_BZIP2: i32 = 2;
const FILTER_XZ: i32 = 6;
const FILTER_ZSTD: i32 = 14;

// archive_entry.h の Windows 版 __LA_MODE_T は unsigned short。
const REGULAR_FILE: u16 = 0o100000;
const DIRECTORY: u16 = 0o040000;

// 次項目がないときの返却値と、シークできなかった場合の通知値。
const ARCHIVE_EOF: i32 = 1;
const ARCHIVE_FATAL: i64 = -30;

// 入出力にはワーカーごとに固定長の領域を確保し、各項目で再利用する。
const BUFFER_SIZE: usize = 64 * 1024;

/// libarchive が管理する不透明なポインターです。
type Handle = *mut c_void;
/// 設定、終了、状態取得など、単一の不透明なポインターを受け取る C 関数です。
type Status = unsafe extern "C" fn(Handle) -> i32;
/// 書庫形式または圧縮方式を指定する C 関数です。
type Configure = unsafe extern "C" fn(Handle, i32) -> i32;
/// 書庫内の文字コードが明示されなかった場合の既定値を指定する C 関数です。
type FormatOption =
	unsafe extern "C" fn(Handle, *const c_char, *const c_char, *const c_char) -> i32;
/// 書庫の次の入力ブロックのアドレスと長さを返すコールバックです。
type ReadBlock = unsafe extern "C" fn(Handle, Handle, *mut *const c_void) -> isize;
/// ZIP の中央ディレクトリと本文を読むために入力位置を変更するコールバックです。
type SeekBlock = unsafe extern "C" fn(Handle, Handle, i64, i32) -> i64;
/// 入力を開く C 関数です。ファイルの開閉は Rust が行うため両端の通知は登録しません。
type Open = unsafe extern "C" fn(
	Handle,
	Handle,
	Option<unsafe extern "C" fn(Handle, Handle) -> i32>,
	ReadBlock,
	Option<unsafe extern "C" fn(Handle, Handle) -> i32>,
) -> i32;
/// 次の項目のヘッダーを返す C 関数です。
type Next = unsafe extern "C" fn(Handle, *mut Handle) -> i32;
/// 項目の展開データを呼び出し側のバッファに読み出す C 関数です。
type ReadData = unsafe extern "C" fn(Handle, Handle, usize) -> isize;

/// DLL に同期的に貸す入力です。読み取りオブジェクトを解放するまで移動しません。
struct Input<'a> {
	/// 指紋を確認した元のハンドルを排他的に借用します。
	file: &'a mut File,
	/// 次の読み取り通知まで DLL に貸すバイト列です。
	buffer: Vec<u8>,
	/// DLL の汎用エラーに変換される前のファイル操作エラーです。
	error: Option<io::Error>,
}

//------------------------------------------------------------------------------
/**
 * 書庫の次の入力ブロックを貸し、読み取ったバイト数、末尾なら 0、失敗なら -1 を返します。
 *
 * # Safety
 *
 * data は with_reader が貸している有効な Input です。buffer はポインター 1 個を
 * 書き込める領域です。同一ワーカーでのみ呼び、前回のブロックと同時に使用しません。
 */
//------------------------------------------------------------------------------
unsafe extern "C" fn read_block(_: Handle, data: Handle, buffer: *mut *const c_void) -> isize {
	// SAFETY: 登録時の Input が生存し、この同期コールバックだけが読み書きする。
	let input = unsafe { &mut *data.cast::<Input<'_>>() };
	let result = catch_unwind(AssertUnwindSafe(|| input.file.read(&mut input.buffer)));
	// 読み取り失敗を EOF にせず、panic も C の呼び出し境界を越えさせない。
	match result {
		Ok(Ok(count)) => {
			// SAFETY: 呼び出し元が用意した出力先に、次の読み取りまで有効な領域を設定する。
			unsafe { *buffer = input.buffer.as_ptr().cast() };
			// 読み込み量は固定バッファの長さ以下で、isize に収まる。
			count as isize
		}
		Ok(Err(error)) => {
			input.error = Some(error);
			-1
		}
		Err(_) => {
			input.error = Some(io::Error::other("書庫入力の読み取りを中断しました。"));
			-1
		}
	}
}

//------------------------------------------------------------------------------
/**
 * 指定の起点とバイト変位へファイル位置を移し、先頭からの位置または失敗値を返します。
 *
 * # Safety
 *
 * data は with_reader の生存中の Input を指し、他のコールバックと重ねずに呼びます。
 */
//------------------------------------------------------------------------------
unsafe extern "C" fn seek_block(_: Handle, data: Handle, offset: i64, origin: i32) -> i64 {
	// C の SEEK_SET、SEEK_CUR、SEEK_END のみを認め、先頭より前の絶対位置を拒否する。
	let from = match origin {
		0 if offset >= 0 => SeekFrom::Start(offset as u64),
		1 => SeekFrom::Current(offset),
		2 => SeekFrom::End(offset),
		_ => return ARCHIVE_FATAL,
	};
	// SAFETY: 読み取りと同じワーカー上で、登録時の Input を排他的に使用する。
	let input = unsafe { &mut *data.cast::<Input<'_>>() };
	// 位置変更の失敗時に古い位置で継続せず、C の失敗値で中断させる。
	match catch_unwind(AssertUnwindSafe(|| input.file.seek(from))) {
		Ok(Ok(position)) => i64::try_from(position).unwrap_or(ARCHIVE_FATAL),
		Ok(Err(error)) => {
			input.error = Some(error);
			ARCHIVE_FATAL
		}
		Err(_) => {
			input.error = Some(io::Error::other("書庫入力のシークを中断しました。"));
			ARCHIVE_FATAL
		}
	}
}

/// with_reader 内でのみ所有し、入力と DLL を解放する前に破棄する読み取りオブジェクトです。
struct Reader {
	/// archive_read_new の成功値です。
	handle: Handle,
	/// 次のヘッダーを取得します。
	next_header: Next,
	/// 項目の本文を読み出します。
	read_data: ReadData,
	/// 途中の失敗時も入力を閉じてオブジェクトを解放します。
	free: Status,
}

impl Drop for Reader {
	//------------------------------------------------------------------------------
	/** 開始途中の失敗も含め、所有する読み取りオブジェクトを一度だけ解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 確保済みのオブジェクトと、入力・関数を提供する DLL が有効な間に解放する。
		unsafe { (self.free)(self.handle) };
	}
}

impl Read for Reader {
	//------------------------------------------------------------------------------
	/** 現在の項目から指定領域の長さまで読み出し、デコーダの異常を I/O エラーにします。 */
	//------------------------------------------------------------------------------
	fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
		// SAFETY: 有効な現在項目があり、buffer.len() byte の書き込み先は呼び出し中だけ貸す。
		let count =
			unsafe { (self.read_data)(self.handle, buffer.as_mut_ptr().cast(), buffer.len()) };
		usize::try_from(count)
			.ok()
			.filter(|&n| n <= buffer.len())
			.ok_or_else(invalid)
	}
}

impl Reader {
	//------------------------------------------------------------------------------
	/** 次のヘッダーを次回の読み取りまで借用します。正常な末尾だけを None として返します。 */
	//------------------------------------------------------------------------------
	fn next(&mut self) -> io::Result<Option<Handle>> {
		let mut entry = ptr::null_mut();
		// SAFETY: 有効なリーダーと、借用する項目のポインターを一つ受け取れる領域を渡す。
		let status = unsafe { (self.next_header)(self.handle, &mut entry) };
		// 警告でも名前変換やデータの欠落があり得るため、継続しない。
		match status {
			0 if !entry.is_null() => Ok(Some(entry)),
			ARCHIVE_EOF => Ok(None),
			_ => Err(invalid()),
		}
	}
}

//------------------------------------------------------------------------------
/** libarchive の処理結果のうち、警告もない正常終了だけを認めます。 */
//------------------------------------------------------------------------------
fn check(status: i32) -> io::Result<()> {
	// 不完全な読み取りを成功扱いしない。
	if status != 0 {
		return Err(invalid());
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 拡張子で許可した形式だけを登録します。外部プログラムによるフィルタは許可しません。 */
//------------------------------------------------------------------------------
fn configure(library: &Library, reader: &Reader, extension: &str) -> io::Result<()> {
	// ZIP は中央ディレクトリの外部属性・CRC を取得できる方式に限定する。
	if extension == "zip" {
		// SAFETY: リーダーを開く前に、対応する 3.x の登録関数を一度だけ呼ぶ。
		check(unsafe {
			symbol!(library, c"archive_read_support_format_zip_seekable", Status)(reader.handle)
		})?;
		// SAFETY: GetACP は引数なしで旧形式用のコードページを取得し、ロケールを変更しない。
		let code_page = unsafe { GetACP() };
		let charset = CString::new(format!("CP{code_page}")).map_err(|_| invalid())?;
		// SAFETY: 開始前のリーダーと有効な NUL 終端文字列を貸す。NULL は登録済みの全形式を示す。
		return check(unsafe {
			symbol!(library, c"archive_read_set_format_option", FormatOption)(
				reader.handle,
				ptr::null(),
				c"hdrcharset".as_ptr(),
				charset.as_ptr(),
			)
		});
	}

	// 外部コマンドへ委譲し得る構成を避けるため、内蔵ライブラリの存在も確認する。
	let (filter, version) = match extension {
		"bz2" | "tar.bz2" | "tbz" | "tbz2" => (FILTER_BZIP2, c"archive_bzlib_version"),
		"xz" | "tar.xz" | "txz" => (FILTER_XZ, c"archive_liblzma_version"),
		"zst" | "tar.zst" | "tzst" => (FILTER_ZSTD, c"archive_libzstd_version"),
		_ => return Err(invalid()),
	};
	// SAFETY: 上記三関数はすべて引数なしで const char * を返し、DLL を解放する前に呼ぶ。
	let embedded = unsafe { symbol!(library, version, unsafe extern "C" fn() -> *const c_char)() };
	// 外部プログラムしか利用できないときはフィルタ自体を初期化しない。
	if embedded.is_null() {
		return Err(io::ErrorKind::Unsupported.into());
	}
	// SAFETY: 両関数とも 3.x の archive.h と同じ署名。未開始のリーダーに既知の値だけを渡す。
	unsafe {
		check(symbol!(library, c"archive_read_set_format", Configure)(
			reader.handle,
			FORMAT_RAW,
		))?;
		check(symbol!(library, c"archive_read_append_filter", Configure)(
			reader.handle,
			filter,
		))
	}
}

//------------------------------------------------------------------------------
/**
 * 拡張子に対応するデコーダを準備し、開いたファイルのまま同じワーカーで処理を呼び出します。
 *
 * # Arguments
 *
 * - `file`: 検査済みの書庫の先頭にあるファイル。位置を排他的に使用します。
 * - `extension`: 親モジュールで判定した小文字の拡張子。
 * - `process`: DLL とリーダーの借用中に、入力を最後まで検査する処理です。
 *
 * # Errors
 *
 * 初期化・走査・終了の失敗を返し、途中結果を確定しません。入力の I/O エラーを優先します。
 */
//------------------------------------------------------------------------------
fn with_reader(
	file: &mut File,
	extension: &str,
	process: impl FnOnce(&Library, &mut Reader) -> io::Result<()>,
) -> io::Result<()> {
	let library = Library::load()?;
	let mut input = Input {
		file,
		buffer: vec![0; BUFFER_SIZE],
		error: None,
	};
	// SAFETY: 3.x の archive.h の署名で、リーダーを確保する前に解放関数を含めて解決する。
	let (new, free, next_header, read_data, set_seek, open, close) = unsafe {
		(
			symbol!(
				&library,
				c"archive_read_new",
				unsafe extern "C" fn() -> Handle
			),
			symbol!(&library, c"archive_read_free", Status),
			symbol!(&library, c"archive_read_next_header", Next),
			symbol!(&library, c"archive_read_data", ReadData),
			symbol!(
				&library,
				c"archive_read_set_seek_callback",
				unsafe extern "C" fn(Handle, SeekBlock) -> i32
			),
			symbol!(&library, c"archive_read_open", Open),
			symbol!(&library, c"archive_read_close", Status),
		)
	};
	// SAFETY: ロード済みの DLL の引数なしの生成関数を呼ぶ。
	let handle = unsafe { new() };
	// 無効なポインターは所有型へ入れない。
	if handle.is_null() {
		return Err(io::ErrorKind::OutOfMemory.into());
	}
	let mut reader = Reader {
		handle,
		next_header,
		read_data,
		free,
	};
	configure(&library, &reader, extension)?;
	let result = (|| {
		// SAFETY: Input は reader の解放まで移動・参照せず、通知はこのスレッド内で直列に行う。
		// 関数と DLL もその間生存し、C のコールバックの署名および NULL 可否に従う。
		unsafe {
			check(set_seek(handle, seek_block))?;
			check(open(
				handle,
				(&raw mut input).cast(),
				None,
				read_block,
				None,
			))?;
		}
		process(&library, &mut reader)?;
		// SAFETY: この経路では開いた状態であり、後続の解放時まで関数と入力を保持する。
		check(unsafe { close(handle) })
	})();
	drop(reader);
	input.error.map_or(result, Err)
}

//------------------------------------------------------------------------------
/** 生の圧縮ストリームを一段だけ展開し、処理の完了後に未消費の入力があれば拒否します。 */
//------------------------------------------------------------------------------
pub(super) fn stream(
	file: &mut File,
	extension: &str,
	process: impl FnOnce(&mut dyn Read) -> io::Result<()>,
) -> io::Result<()> {
	let length = i64::try_from(file.metadata()?.len()).map_err(|_| invalid())?;
	// 展開後が空の圧縮データでも、入力ファイルには必ずヘッダーがある。
	if length == 0 {
		return Err(invalid());
	}
	with_reader(file, extension, |library, reader| {
		// RAW は空データを含めて一件の通常ファイルとして開く。
		if reader.next()?.is_none() {
			return Err(invalid());
		}
		process(reader)?;
		// SAFETY: archive_filter_bytes は 3.x の定義どおりに入力側 (-1) の消費量を返す。
		let consumed = unsafe {
			symbol!(
				library,
				c"archive_filter_bytes",
				unsafe extern "C" fn(Handle, i32) -> i64
			)(reader.handle, -1)
		};
		// 余分なデータや、フィルタが認識できず消費しなかった入力を拒否する。
		if consumed != length || reader.next()?.is_some() {
			return Err(invalid());
		}
		Ok(())
	})
}

//------------------------------------------------------------------------------
/**
 * ZIP の全ヘッダーと本文を走査し、指定項目だけに本文を書き込みます。
 *
 * # Arguments
 *
 * - `file`: 書庫先頭の読み取り専用ファイル。
 * - `target`: 検査結果を追加する一覧または今回の展開先です。
 *
 * # Errors
 *
 * 危険な項目、復号失敗、形式不正、上限超過、I/O エラーを検出した場合は中断します。
 * 途中出力の削除は呼び出し側が担当します。
 */
//------------------------------------------------------------------------------
pub(super) fn entries(file: &mut File, mut target: Target<'_>) -> io::Result<()> {
	// ZIP は DLL がディスク属性や名前の差を正規化する前に、元の両方のヘッダーを照合する。
	let mut records = zip::inspect(file)?;
	// 混在する場合も一つの DLL で全件を読み、中央ディレクトリ順の項目と対応付ける。
	if records.iter().any(|record| record.encrypted) {
		records.sort_unstable_by_key(|record| record.order);
		return seven_read::encrypted_zip(file, target, &records);
	}
	// 正常な空 ZIP は終端だけで構成され、シーク可能な DLL の形式検出では認識されない。
	if !records.is_empty() {
		plain(file, records, &mut target)?;
	}
	// 選択した項目が見つからなければ、部分的な出力を確定しない。
	if let Target::Export(output) = target {
		output.finish()?;
	}
	Ok(())
}

//------------------------------------------------------------------------------
/** 暗号化のない file を libarchive で読み、検査済み records と照合して target へ渡します。異常時は中止します。 */
//------------------------------------------------------------------------------
fn plain(file: &mut File, records: Vec<zip::Entry>, target: &mut Target<'_>) -> io::Result<()> {
	with_reader(file, "zip", |library, reader| {
		// SAFETY: 3.x の archive_entry.h の署名。関数は DLL を借用している間だけ使用する。
		let (kind, hardlink, symlink, encrypted, has_size, size, pathname, has_time, mtime) = unsafe {
			(
				symbol!(
					library,
					c"archive_entry_filetype",
					unsafe extern "C" fn(Handle) -> u16
				),
				symbol!(library, c"archive_entry_hardlink_is_set", Status),
				symbol!(
					library,
					c"archive_entry_symlink_w",
					unsafe extern "C" fn(Handle) -> *const u16
				),
				symbol!(library, c"archive_entry_is_encrypted", Status),
				symbol!(library, c"archive_entry_size_is_set", Status),
				symbol!(
					library,
					c"archive_entry_size",
					unsafe extern "C" fn(Handle) -> i64
				),
				symbol!(
					library,
					c"archive_entry_pathname_utf8",
					unsafe extern "C" fn(Handle) -> *const c_char
				),
				symbol!(library, c"archive_entry_mtime_is_set", Status),
				symbol!(
					library,
					c"archive_entry_mtime",
					unsafe extern "C" fn(Handle) -> i64
				),
			)
		};
		let mut buffer = vec![0; BUFFER_SIZE];
		// 事前に上限を検査した中央ディレクトリの全項目と DLL の読み取り結果を照合する。
		for record in records {
			let entry = reader.next()?.ok_or_else(invalid)?;
			// SAFETY: 読み取った直後の項目だけを問い合わせ、以降のデータ取得時に保持しない。
			let (directory, length, bytes, modified) = unsafe {
				// ファイルの種別に加え、リンク属性や暗号化の有無も検査する。
				if hardlink(entry) != 0 || !symlink(entry).is_null() || encrypted(entry) != 0 {
					return Err(invalid());
				}
				// 中央ディレクトリにしかないフォルダ属性も尊重する。
				let directory = match kind(entry) {
					REGULAR_FILE if has_size(entry) != 0 => false,
					DIRECTORY => true,
					_ => return Err(invalid()),
				} || record.directory;
				let length = u64::try_from(size(entry)).map_err(|_| invalid())?;
				let modified = (has_time(entry) != 0).then(|| mtime(entry));
				let path = pathname(entry);
				// 名前の欠損や変換失敗では作業先を推測しない。
				if path.is_null() || (directory && length != 0) || record.size != length {
					return Err(invalid());
				}
				// DLL が所有する NUL 終端名を、次の読み取りを開始する前まで借用する。
				(directory, length, CStr::from_ptr(path).to_bytes(), modified)
			};
			// ZIP は空の階層と "." も残して共通の名前検査で拒否する。末尾の区切りだけを除く。
			let mut name = std::str::from_utf8(bytes)
				.map_err(|_| invalid())?
				.replace('\\', "/");
			// 明示的なフォルダの最後の区切り一つは名前に含めない。
			if directory && name.ends_with('/') {
				name.pop();
			}
			// フォルダのレコードをファイルの本文として扱わない。
			if directory {
				target.open(&name, true, 0)?;
				continue;
			}
			let mut output = target.open(&name, false, length)?;
			let mut remaining = length;
			let mut crc = Crc::new();
			// 項目終端まで読み、選択しなかった本文でもデコーダの破損通知を検査する。
			loop {
				let count = reader.read(&mut buffer)?;
				// 短い本文のまま確定しない。
				if count == 0 {
					// 宣言されたサイズと実測が一致する場合だけ次項目へ進む。
					if remaining != 0 {
						return Err(invalid());
					}
					break;
				}
				remaining = remaining.checked_sub(count as u64).ok_or_else(invalid)?;
				// ZIP は DLL の検査に加え、流した本文そのものを中央ディレクトリの CRC と照合する。
				crc.update(&buffer[..count]);
				// 選択済みの通常ファイルだけへ、検査した量のデータを書き込む。
				if let Some(file) = &mut output {
					file.write_all(&buffer[..count])?;
				}
			}
			// ファイル全体が正しい場合に限り、従来の ZIP と同様に更新日時を反映する。
			if record.crc != crc.sum() {
				return Err(invalid());
			}
			// ZIP の DOS 日付が表現できる UNIX 時間だけを適用する。
			if let (Some(file), Some(seconds)) = (output, modified)
				&& let Ok(seconds) = u64::try_from(seconds)
				&& let Some(time) = UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
			{
				file.set_modified(time)?;
			}
		}
		// 中央ディレクトリにない項目や不正な終端を見落とさない。
		if reader.next()?.is_some() {
			return Err(invalid());
		}
		Ok(())
	})
}

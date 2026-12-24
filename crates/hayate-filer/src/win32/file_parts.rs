//------------------------------------------------------------------------------
/*!
 * - ファイル: file_parts.rs
 * - 概要: 通常ファイルを指定した個数に分割し、分割片または選択したファイルを連結します
 * - バージョン: 01.03.00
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
 * 備考:
 *
 * 分割片にヘッダーは付けません。番号と長さから判定できない内容の変更は検出しません
 */
//------------------------------------------------------------------------------

use std::{
	fs::File,
	io::{self, ErrorKind, Read, Write},
	os::windows::{
		fs::{MetadataExt, OpenOptionsExt},
		io::AsRawHandle,
	},
	path::{Component, Path, PathBuf, Prefix},
};

use windows_sys::Win32::Storage::FileSystem as win;

use super::{
	frame, rename,
	transfer::{Progress, work_name},
};

// 番号と総数は同じ桁数で、最小 3 桁から最大 5 桁までを使う
pub(super) const MAX_PARTS: u64 = 99_999;
// 分割サイズや入力総量にかかわらず、一つのバッファを繰り返し使う
const BUFFER_BYTES: usize = 1024 * 1024;

//------------------------------------------------------------------------------
/** 拡張子だけを調べ、分割名の候補から十進表記の番号と総数を借用します。通常名は None です */
//------------------------------------------------------------------------------
fn part_numbers(path: &Path) -> Option<(&str, &str)> {
	let (number, total) = path
		.extension()?
		.to_str()?
		.strip_prefix("part")?
		.split_once("-of-")?;
	// 単に「part-of-」などを含む一般の名前は番号付きの一式として扱わない
	let decimal =
		|value: &str| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit());
	(decimal(number) && decimal(total)).then_some((number, total))
}

//------------------------------------------------------------------------------
/**
 * 同じフォルダの `paths` が分割一式なら true、通常の選択なら false を返します。
 * `ordered` では表示後に変更された番号順も検査します。欠落・重複・混在は InvalidData、
 * 通常の選択の件数や場所の不正は InvalidInput で返し、入力順を変更しません
 */
//------------------------------------------------------------------------------
fn validate_merge(paths: &[PathBuf], ordered: bool) -> io::Result<bool> {
	let first = paths.first().ok_or(ErrorKind::InvalidInput)?;
	let parent = first.parent().ok_or(ErrorKind::InvalidInput)?;
	// 先頭が通常名でも、後続に分割片があれば独立したファイルとして連結しない
	if !paths.iter().any(|path| part_numbers(path).is_some()) {
		// 操作対象を同じ一覧の複数ファイルに限る
		if paths.len() < 2 || paths.iter().any(|path| path.parent() != Some(parent)) {
			return Err(ErrorKind::InvalidInput.into());
		}
		return Ok(false);
	}

	// 復元名がデバイスや別ストリームを指さないことも確認する
	if !(2..=MAX_PARTS).contains(&(paths.len() as u64))
		|| !first.file_stem().is_some_and(rename::valid_name)
	{
		return Err(ErrorKind::InvalidData.into());
	}
	let total = format!("{:03}", paths.len());
	let mut seen = vec![false; paths.len()];
	// 選択件数と各総数が等しく、全番号が範囲内で一度ずつあれば欠番はない
	for (index, path) in paths.iter().enumerate() {
		let (number, count) = part_numbers(path).ok_or(ErrorKind::InvalidData)?;
		// 同じ元名・桁数に限定し、文字列順と番号順を一致させる
		if path.parent() != Some(parent)
			|| path.file_stem() != first.file_stem()
			|| count != total
			|| number.len() != total.len()
		{
			return Err(ErrorKind::InvalidData.into());
		}
		let position = number
			.parse::<usize>()
			.map_err(|_| ErrorKind::InvalidData)?;
		// 1 起算の範囲を確かめてから使用済みの番号を照合する
		if !(1..=paths.len()).contains(&position)
			|| seen[position - 1]
			|| (ordered && position != index + 1)
		{
			return Err(ErrorKind::InvalidData.into());
		}
		seen[position - 1] = true;
	}
	Ok(true)
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで `paths` の名前だけを検査し、分割一式なら番号順に整えて true を返します。
 * 通常の複数選択では指定順を保って false を返します。不正な組は順序を変えずに失敗します
 */
//------------------------------------------------------------------------------
pub(super) fn prepare_merge(paths: &mut [PathBuf]) -> io::Result<bool> {
	let numbered = validate_merge(paths, false)?;
	// 同じ元名の固定桁番号だけを並べ替え、通常のファイルは利用者の順序を維持する
	if numbered {
		paths.sort_unstable();
	}
	Ok(numbered)
}

//------------------------------------------------------------------------------
/**
 * 作業スレッドで `folder` をルートから順に固定し、各フォルダのハンドルを返します。
 * `progress` の中止、再解析ポイント、通常の絶対パス以外では取得分を閉じて失敗します
 */
//------------------------------------------------------------------------------
fn pin_folder(folder: &Path, progress: &Progress) -> io::Result<Vec<File>> {
	// ドライブと UNC に限定し、別名への正規化や親への遡行で検査を回避させない
	if !folder.is_absolute()
		|| !matches!(folder.components().next(), Some(Component::Prefix(p))
			if matches!(p.kind(), Prefix::Disk(_) | Prefix::UNC(..) |
				Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(..)))
		|| folder
			.components()
			.skip(2)
			.any(|part| !matches!(part, Component::Normal(name) if rename::valid_name(name)))
	{
		return Err(ErrorKind::InvalidInput.into());
	}
	let mut pins = Vec::new();
	// OPEN_REPARSE_POINT が対象とする末尾の要素を一段ずつ確認し、改名を共有しない
	for ancestor in folder.ancestors().collect::<Vec<_>>().into_iter().rev() {
		progress.check()?;
		let directory = File::options()
			.access_mode(win::FILE_READ_ATTRIBUTES | win::FILE_TRAVERSE)
			.share_mode(win::FILE_SHARE_READ | win::FILE_SHARE_WRITE)
			.custom_flags(win::FILE_FLAG_BACKUP_SEMANTICS | win::FILE_FLAG_OPEN_REPARSE_POINT)
			.open(ancestor)?;
		let meta = directory.metadata()?;
		// リンクの下位へは進まない
		if !meta.is_dir() || meta.file_attributes() & win::FILE_ATTRIBUTE_REPARSE_POINT != 0 {
			return Err(ErrorKind::Unsupported.into());
		}
		pins.push(directory);
	}
	Ok(pins)
}

//------------------------------------------------------------------------------
/**
 * 固定済みフォルダの `path` を読み取り専用で開き、ハンドルとバイト数を返します。
 * 書き込み・改名は共有せず、通常ファイル以外や属性の取得失敗では閉じて終了します
 */
//------------------------------------------------------------------------------
fn open_input(path: &Path) -> io::Result<(File, u64)> {
	// 別ストリームやデバイスを開かない
	if !path.file_name().is_some_and(rename::valid_name) {
		return Err(ErrorKind::Unsupported.into());
	}
	let file = File::options()
		.read(true)
		.share_mode(win::FILE_SHARE_READ)
		.custom_flags(win::FILE_FLAG_OPEN_REPARSE_POINT | win::FILE_FLAG_SEQUENTIAL_SCAN)
		.open(path)?;
	let meta = file.metadata()?;
	// 開いたハンドルで実体を確認してから本文を読む
	if !meta.is_file()
		|| meta.file_attributes() & (win::FILE_ATTRIBUTE_REPARSE_POINT | win::FILE_ATTRIBUTE_DEVICE)
			!= 0
	{
		return Err(ErrorKind::Unsupported.into());
	}
	Ok((file, meta.len()))
}

//------------------------------------------------------------------------------
/**
 * `input` の現在位置から `bytes` バイトだけを `buffer` 経由で `output` へ移します。
 * `progress` には書き込めた分を加算します。中止、短い入力、I/O 失敗時の出力は呼出元が回収します
 */
//------------------------------------------------------------------------------
fn copy_bytes(
	input: &mut File,
	output: &mut File,
	mut bytes: u64,
	buffer: &mut [u8],
	progress: &Progress,
) -> io::Result<()> {
	// 各回を共通バッファの長さ以内に抑え、分割境界を越えて読み込まない
	while bytes != 0 {
		progress.check()?;
		let length = bytes.min(buffer.len() as u64) as usize;
		input.read_exact(&mut buffer[..length])?;
		progress.check()?;
		output.write_all(&buffer[..length])?;
		bytes -= length as u64;
		progress.advance_parts(length as u64, 0);
	}
	Ok(())
}

/// 一式の完了まで作成した実体を保持します。失敗時も名前では削除しません
struct Output {
	/// 作成時の排他ハンドル。改名と削除の両方に使います
	file: File,
	/// 改名前は作業名、改名後は完成名です
	path: PathBuf,
}

//------------------------------------------------------------------------------
/**
 * `cause` で中断した `outputs` の全件を作成時のハンドルで削除予約して閉じます。
 * 回収できた場合は元の原因を保ち、失敗した場合は原因に残存件数と先頭のパス・理由を添えます
 */
//------------------------------------------------------------------------------
fn rollback(outputs: Vec<Output>, cause: io::Error) -> io::Error {
	let info = win::FILE_DISPOSITION_INFO { DeleteFile: true };
	let mut first = None;
	let mut remaining = 0;
	// 一つの回収が失敗しても他の分割片は可能な限り回収する
	for output in outputs {
		// SAFETY: DELETE 権限のある排他ハンドルと初期化済みの要求全体を同期処理中だけ貸す
		let result = unsafe {
			win::SetFileInformationByHandle(
				output.file.as_raw_handle(),
				win::FileDispositionInfo,
				(&raw const info).cast(),
				size_of::<win::FILE_DISPOSITION_INFO>() as u32,
			)
		};
		// 回収失敗時は中止だけを表示して残存先が失われるのを防ぐ
		if let Err(error) = frame::check(result) {
			first.get_or_insert((output.path, error));
			remaining += 1;
		}
	}
	// 残存がないときは Interrupted などの分類を変更しない
	match first {
		Some((path, error)) => io::Error::other(format!(
			"{cause}\n[1/{remaining}] {}  {error}",
			path.display()
		)),
		None => cause,
	}
}

//------------------------------------------------------------------------------
/**
 * 完成先候補 `path` が既にあればリンクをたどらず true を返します。
 * 不在を確認できない場合は照会エラーを返し、最終的な競合検査は改名時にも行います
 */
//------------------------------------------------------------------------------
fn occupied(path: &Path) -> io::Result<bool> {
	// 壊れたリンク、フォルダ、通常ファイルのどれも既存の項目として扱う
	match path.symlink_metadata() {
		Ok(_) => Ok(true),
		Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
		Err(error) => Err(error),
	}
}

//------------------------------------------------------------------------------
/**
 * `directory` 内で `target` と同じ場所に排他作成し、`write` 成功後に上書き禁止で確定します。
 * `alternate` の場合だけ競合時に別名を試します。`progress` の中止や保存失敗を含め、
 * 作成済みの全ハンドルを呼出元の `outputs` に残して一式での回収を可能にします
 */
//------------------------------------------------------------------------------
fn save(
	directory: &File,
	target: &Path,
	alternate: bool,
	progress: &Progress,
	outputs: &mut Vec<Output>,
	write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
	progress.check()?;
	// 保存前に確定先の名前の長さを検査し、無効な名前では作業ファイルも作らない
	if !target.file_name().is_some_and(rename::valid_name) {
		return Err(ErrorKind::Unsupported.into());
	}
	let path = target.with_file_name(work_name()?);
	let file = File::options()
		.create_new(true)
		.write(true)
		.access_mode(win::FILE_GENERIC_WRITE | win::DELETE)
		.share_mode(0)
		.open(&path)?;
	outputs.push(Output { file, path });
	let output = outputs.last_mut().ok_or(ErrorKind::Other)?;
	write(&mut output.file)?;
	progress.check()?;
	output.file.sync_all()?;
	let mut candidate = target.to_owned();
	// 新規作成の競合だけを再試行し、処理中に同名が増え続けても中止できるようにする
	for number in 1..=u32::MAX {
		progress.check()?;
		// 元名の拡張子を維持し、通常結合では .joined を末尾に残す
		if number > 1 {
			let mut name = target
				.file_stem()
				.ok_or(ErrorKind::InvalidInput)?
				.to_owned();
			name.push(format!(" ({number})"));
			// 元から拡張子がない場合はピリオドを追加しない
			if let Some(extension) = target.extension() {
				name.push(".");
				name.push(extension);
			}
			candidate.set_file_name(name);
		}
		let name = candidate
			.file_name()
			.filter(|name| rename::valid_name(name))
			.ok_or(ErrorKind::Unsupported)?;
		// 既存のフォルダも別名への切り替え対象にする
		if alternate && occupied(&candidate)? {
			continue;
		}
		progress.check()?;
		// 事前照会後に競合した場合でも他者の項目は置き換えない
		match rename::rename_open_file(&output.file, directory, name) {
			Ok(()) => {
				output.path = candidate;
				return Ok(());
			}
			Err(error) if alternate && error.kind() == ErrorKind::AlreadyExists => continue,
			Err(error) => return Err(error),
		}
	}
	Err(ErrorKind::AlreadyExists.into())
}

//------------------------------------------------------------------------------
/** 元の `path` に総数 `count` と同じ桁幅の 1 起算の `number` を含む拡張子を追加します */
//------------------------------------------------------------------------------
fn part_path(path: &Path, number: u64, count: u64) -> PathBuf {
	let total = format!("{count:03}");
	let width = total.len();
	let mut name = path.as_os_str().to_owned();
	name.push(format!(".part{number:0width$}-of-{total}"));
	PathBuf::from(name)
}

//------------------------------------------------------------------------------
/** 入力 bytes を count 個に分けるときの基本バイト数と、先頭から1バイトずつ加える件数を返します。空の断片や件数超過は None です */
//------------------------------------------------------------------------------
pub(super) fn distribution(bytes: u64, count: u64) -> Option<(u64, u64)> {
	(2..=MAX_PARTS.min(bytes))
		.contains(&count)
		.then(|| (bytes / count, bytes % count))
}

//------------------------------------------------------------------------------
/**
 * 入力 source の名前と分割条件 count、base、extra から復元用バッチを組み立てます。
 * 実行は行いません。既存のバッチや表現できない名前がある場合は書き込み前に失敗します
 */
//------------------------------------------------------------------------------
fn restore_script(
	source: &Path,
	count: u64,
	base: u64,
	extra: u64,
) -> io::Result<(PathBuf, String)> {
	use base64ct::{Base64, Encoding};

	let mut name = source
		.file_name()
		.ok_or(ErrorKind::InvalidInput)?
		.to_owned();
	// 利用者のファイル名をコマンドとして解釈させず、日本語もコードページに依存させない
	let encoded = Base64::encode_string(name.to_str().ok_or(ErrorKind::Unsupported)?.as_bytes());
	name.push(".restore.bat");
	let path = source.with_file_name(name);
	if occupied(&path)? {
		return Err(ErrorKind::AlreadyExists.into());
	}
	// 標準の Windows PowerShell で逐次連結し、全片がそろった場合だけ元名に確定する
	let total = format!("{count:03}");
	let command = format!(
		r#"
		$ErrorActionPreference='Stop';
		$target=[IO.Path]::Combine($env:HAYATE_PARTS_DIR,[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{encoded}')));
		$tmp=[IO.Path]::Combine($env:HAYATE_PARTS_DIR,[IO.Path]::GetRandomFileName());
		$created=$false;
		try {{
			if ([IO.File]::Exists($target) -or [IO.Directory]::Exists($target)) {{ throw ('Already exists: '+$target) }};
			$out=[IO.File]::Open($tmp,'CreateNew','Write','None');
			$created=$true;
			try {{
				for ($i=1; $i -le {count}; $i++) {{
					$part=$target+'.part'+$i.ToString('D{width}')+'-of-{total}';
					if (([IO.File]::GetAttributes($part) -band [IO.FileAttributes]::ReparsePoint) -ne 0) {{ throw ('Invalid link: '+$part) }};
					$src=[IO.File]::OpenRead($part);
					try {{
						$expected=[long]{base};
						if ($i -le {extra}) {{ $expected++ }};
						if ($src.Length -ne $expected) {{ throw ('Unexpected size: '+$part) }};
						$src.CopyTo($out,1048576);
					}} finally {{ $src.Dispose() }};
				}}
			}} finally {{ $out.Dispose() }};
			[IO.File]::Move($tmp,$target);
			$created=$false;
			[Console]::WriteLine('Restored: '+$target);
		}} finally {{ if ($created) {{ [IO.File]::Delete($tmp) }} }}
	"#,
		width = total.len()
	);
	// 固定の ASCII コマンドだけを一行にまとめ、バッチ自身の場所は環境変数から取得する
	let command = command
		.split_ascii_whitespace()
		.collect::<Vec<_>>()
		.join(" ");
	let script = format!(
		r#"@echo off
setlocal DisableDelayedExpansion
set "HAYATE_PARTS_DIR=%~dp0"
"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -NonInteractive -Command "{command}"
if errorlevel 1 (
	echo Restore failed.
	pause
	exit /b 1
)
exit /b 0
"#
	);
	Ok((path, script.replace('\n', "\r\n")))
}

//------------------------------------------------------------------------------
/**
 * ワーカーで `source` を `count` 個に均等に分割し、固定先 `directory` に確定します。
 * restore_bat が真なら最後に復元用バッチを同じ場所に保存します。
 * `progress` には分割数と転送量を通知し、失敗・中止時は `outputs` に回収対象を残します
 */
//------------------------------------------------------------------------------
fn split(
	source: &Path,
	count: u64,
	restore_bat: bool,
	directory: &File,
	progress: &Progress,
	outputs: &mut Vec<Output>,
) -> io::Result<()> {
	let (mut input, length) = open_input(source)?;
	let (base, extra) = distribution(length, count).ok_or(ErrorKind::InvalidInput)?;
	let script = restore_bat
		.then(|| restore_script(source, count, base, extra))
		.transpose()?;
	progress.begin_parts(length, count + u64::from(restore_bat));
	// 末尾付近の同名ファイルも大容量の書き込みを始める前に検出する
	for number in 1..=count {
		progress.check()?;
		let target = part_path(source, number, count);
		// 長すぎる分割名を OS による切り詰めに任せない
		if !target.file_name().is_some_and(rename::valid_name) {
			return Err(ErrorKind::Unsupported.into());
		}
		// 番号を付け替えると異なる分割一式が混在するため、既存名はすべて拒否する
		if occupied(&target)? {
			return Err(io::Error::new(
				ErrorKind::AlreadyExists,
				target.display().to_string(),
			));
		}
	}
	let mut buffer = vec![0; BUFFER_BYTES];
	// 余りは先頭から1バイトずつ割り振り、指定された個数を必ず作る
	for number in 1..=count {
		let target = part_path(source, number, count);
		let bytes = base + u64::from(number <= extra);
		save(directory, &target, false, progress, outputs, |output| {
			copy_bytes(&mut input, output, bytes, &mut buffer, progress)
		})?;
		progress.advance_parts(0, 1);
	}
	if let Some((path, data)) = script {
		save(directory, &path, false, progress, outputs, |output| {
			output.write_all(data.as_bytes())
		})?;
		progress.advance_parts(0, 1);
	}
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * `paths` の入力を全件固定し、`directory` に選択順で連結します。`numbered` では分割片の
 * 長さも検査します。`progress` の中止や I/O 失敗では作成した実体を `outputs` に残します
 */
//------------------------------------------------------------------------------
fn merge(
	paths: &[PathBuf],
	numbered: bool,
	directory: &File,
	progress: &Progress,
	outputs: &mut Vec<Output>,
) -> io::Result<()> {
	let first = paths.first().ok_or(ErrorKind::InvalidInput)?;
	// 元名が判明しない通常の連結では、先頭の名前を拡張子ごと残す
	let target = if numbered {
		first.with_extension("")
	} else {
		let mut name = first.as_os_str().to_owned();
		name.push(".joined");
		PathBuf::from(name)
	};
	let mut inputs = Vec::with_capacity(paths.len());
	let mut total = 0_u64;
	// サイズ確認と本文読み込みに同じハンドルを使い、後続ファイルの差し替えを防ぐ
	for path in paths {
		progress.check()?;
		let (input, bytes) = open_input(path)?;
		total = total.checked_add(bytes).ok_or(ErrorKind::FileTooLarge)?;
		inputs.push((input, bytes));
	}
	if numbered {
		// 新しい均等分割と、最終片だけが短い旧サイズ指定形式のいずれか一式に限る
		let (base, extra) =
			distribution(total, paths.len() as u64).ok_or(ErrorKind::InvalidData)?;
		let balanced = inputs
			.iter()
			.enumerate()
			.all(|(i, (_, length))| *length == base + u64::from((i as u64) < extra));
		let first_size = inputs[0].1;
		let legacy = inputs.iter().enumerate().all(|(i, (_, length))| {
			*length > 0
				&& if i + 1 == paths.len() {
					*length <= first_size
				} else {
					*length == first_size
				}
		});
		if !balanced && !legacy {
			return Err(ErrorKind::InvalidData.into());
		}
	}
	progress.begin_parts(total, paths.len() as u64);
	let mut buffer = vec![0; BUFFER_BYTES];
	save(directory, &target, true, progress, outputs, |output| {
		// 区切りや追加情報を入れず、指定順に各入力の全バイトを書く
		for (index, (input, bytes)) in inputs.iter_mut().enumerate() {
			progress.check()?;
			copy_bytes(input, output, *bytes, &mut buffer, progress)?;
			// 最終件の完了通知は保存が確定するまで待つ
			if index + 1 < paths.len() {
				progress.advance_parts(0, 1);
			}
		}
		Ok(())
	})?;
	progress.advance_parts(0, 1);
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 作業スレッドで通常ファイルを分割または結合し、同じフォルダに新規保存します
 *
 * # Arguments
 *
 * - `paths` は操作開始時に確定した絶対パスです。分割片の結合では番号順を再検査します
 * - `count` は分割後のファイル数です。None では複数件を指定順に連結します
 * - `restore_bat` は分割時に限り復元用バッチを作成する指定です
 * - `progress` は今回のジョブだけが更新する進捗と停止要求です
 *
 * # Returns
 *
 * 番号順の分割片と指定時の復元用バッチ、または結合結果一件の完成パスを返します
 *
 * # Errors
 *
 * 不正な指定、競合、I/O 失敗、中止では原本・既存項目を保ち、作成分だけを回収します。
 * 回収失敗時には残存先を返します。強制終了時の複数件一括の復旧は保証しません
 */
//------------------------------------------------------------------------------
pub(super) fn run(
	paths: &[PathBuf],
	count: Option<u64>,
	restore_bat: bool,
	progress: &Progress,
) -> io::Result<Vec<PathBuf>> {
	progress.check()?;
	let first = paths.first().ok_or(ErrorKind::InvalidInput)?;
	// ファイルを開く前に、操作と選択件数・分割番号の整合性を確かめる
	let numbered = match count {
		Some(0) => return Err(ErrorKind::InvalidInput.into()),
		Some(_) if paths.len() != 1 => return Err(ErrorKind::InvalidInput.into()),
		Some(_) => false,
		None => validate_merge(paths, true)?,
	};
	let pins = pin_folder(first.parent().ok_or(ErrorKind::InvalidInput)?, progress)?;
	let directory = pins.last().ok_or(ErrorKind::InvalidInput)?;
	let mut outputs = Vec::new();
	// 再解析ポイントの検査済み経路を、出力の確定または回収終了まで固定する
	let result = match count {
		Some(number) => split(
			first,
			number,
			restore_bat,
			directory,
			progress,
			&mut outputs,
		),
		None => merge(paths, numbered, directory, progress, &mut outputs),
	};
	// 全件が揃う前の中止・失敗では、確定名の分割片も今回の作成分だけ回収する
	if let Err(error) = result {
		return Err(rollback(outputs, error));
	}
	Ok(outputs.into_iter().map(|output| output.path).collect())
}

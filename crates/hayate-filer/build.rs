//------------------------------------------------------------------------------
/*!
 * - ファイル: build.rs
 * - 概要: 翻訳を検証して組み込み、MSVC 版の標準コントロールにテーマを適用します。
 * - バージョン: 01.04.00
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

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

// 言語コードのフィールドと Rust 2024 のキーワード・予約語は翻訳キーに使えない
const RESERVED_KEYS: &[&str] = &[
	"code", "web", "as", "break", "const", "continue", "crate", "else", "enum", "extern", "false",
	"fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
	"return", "self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use",
	"where", "while", "async", "await", "dyn", "abstract", "become", "box", "do", "final", "gen",
	"macro", "override", "priv", "try", "typeof", "unsized", "virtual", "yield",
];

//------------------------------------------------------------------------------
/**
 * 一言語分の翻訳を検証します。
 *
 * # Arguments
 *
 * - `path`: UTF-8 の翻訳ファイルです。読み取り中だけ借用します。
 *
 * # Returns
 *
 * キー順の対訳を返します。値に含まれる空白と二つ目以降の等号を保持します。
 *
 * # Errors
 *
 * 読み取り失敗、不正なキー、重複、空の訳文、NUL は出力前にエラーとします。
 */
//------------------------------------------------------------------------------
fn labels(path: &Path) -> io::Result<BTreeMap<String, String>> {
	let mut fields = BTreeMap::new();
	// 空行とコメントを除く全行を確認し、最初の不正箇所を報告する
	for (index, line) in fs::read_to_string(path)?.lines().enumerate() {
		let invalid = |reason: &str| {
			io::Error::new(
				io::ErrorKind::InvalidData,
				format!("{} の {} 行目 {reason}", path.display(), index + 1),
			)
		};
		// NUL は Win32 の表示文字列を途中で終端する
		if line.contains('\0') {
			return Err(invalid("NUL を含みます。"));
		}
		// 空白だけの行と説明行は翻訳項目に含めない
		if line.trim().is_empty() || line.trim_start().starts_with('#') {
			continue;
		}
		// 最初の等号だけをキーと訳文の区切りとする
		let Some((key, value)) = line.split_once('=') else {
			return Err(invalid("key=value 形式で指定してください。"));
		};
		// 生成コードに直接入るキーは英小文字始まりの識別子に限り、言語コードは予約する
		if RESERVED_KEYS.contains(&key)
			|| !key.starts_with(|c: char| c.is_ascii_lowercase())
			|| !key
				.bytes()
				.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
		{
			return Err(invalid("翻訳キーが不正です。"));
		}
		// 空白だけの訳文で操作部のラベルが消えるのを防ぐ
		if value.trim().is_empty() {
			return Err(invalid("訳文が空です。"));
		}
		// 同じキーに複数の訳文があれば、どちらも採用しない
		if fields.insert(key.to_owned(), value.to_owned()).is_some() {
			return Err(invalid("翻訳キーが重複しています。"));
		}
	}
	Ok(fields)
}

//------------------------------------------------------------------------------
/**
 * 全翻訳から `Labels` のスライス式を生成します。
 *
 * # Returns
 *
 * 日本語を先頭、ほかを言語コード順にした UTF-8 の Rust ソースを返します。
 *
 * # Errors
 *
 * 日本語の欠落、言語コードや翻訳の不備、キー・置換記号・選択肢の過不足は生成物を書かずに報告します。
 */
//------------------------------------------------------------------------------
fn catalog() -> io::Result<Vec<u8>> {
	let mut languages = BTreeMap::new();
	// 直下の翻訳ファイルだけを読み、ディレクトリの列挙順に依存しない並びを作る
	for entry in fs::read_dir("languages")? {
		let path = entry?.path();
		// 翻訳以外の説明文や作業ファイルを埋め込まない
		if path.extension().and_then(|s| s.to_str()) != Some("lang") {
			continue;
		}
		let code = path
			.file_stem()
			.and_then(|s| s.to_str())
			.unwrap_or_default();
		// 設定に保存するコードは英数字とハイフンだけに制限する
		if code.is_empty() || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
			return Err(io::Error::new(
				io::ErrorKind::InvalidData,
				format!("{} の言語コードが不正です。", path.display()),
			));
		}
		languages.insert(code.to_owned(), labels(&path)?);
	}
	let ja = languages
		.remove("ja")
		.filter(|fields| !fields.is_empty())
		.ok_or_else(|| {
			io::Error::new(
				io::ErrorKind::InvalidData,
				"基準となる ja.lang の翻訳がありません。",
			)
		})?;
	let mut output = b"&[\n".to_vec();
	let others = languages
		.iter()
		.map(|(code, fields)| (code.as_str(), fields));
	// 日本語と各言語のキーを照合してから文字列を Rust のリテラルとして出力する
	for (code, fields) in std::iter::once(("ja", &ja)).chain(others) {
		// 誤ったキーを無視して翻訳が欠けたまま出荷しない
		if fields.keys().ne(ja.keys()) {
			return Err(io::Error::new(
				io::ErrorKind::InvalidData,
				format!("{code}.lang のキーが ja.lang と一致しません。"),
			));
		}
		writeln!(output, "\tLabels {{\n\t\tcode: {code:?},")?;
		// 表示言語を変更しても件数や対象名、選択肢のインデックスが欠けないようにする。
		let mut web = Vec::new();
		for (key, value) in fields {
			let reference = &ja[key];
			for token in [
				"{name}",
				"{version}",
				"{count}",
				"{max}",
				"{groups}",
				"{checked}",
				"{date}",
				"{skipped}",
				"{path}",
				"{error}",
				"$1",
				"$2",
				"|",
			] {
				if value.matches(token).count() != reference.matches(token).count() {
					return Err(io::Error::new(
						io::ErrorKind::InvalidData,
						format!("{code}.lang の {key} で {token} の数が ja.lang と異なります。"),
					));
				}
			}
			// WebView 用の辞書は言語ごとにまとめ、通常のラベルと同じ検査を適用する。
			if let Some(name) = key.strip_prefix("web_") {
				web.push((name, value));
			} else {
				writeln!(output, "\t\t{key}: {value:?},")?;
			}
		}
		writeln!(output, "\t\tweb: &{web:?},")?;
		writeln!(output, "\t}},")?;
	}
	writeln!(output, "]")?;
	Ok(output)
}

//------------------------------------------------------------------------------
/** Windows SDK のリソースコンパイラを探します。明示指定、標準配置、PATH の順に利用します。 */
//------------------------------------------------------------------------------
fn resource_compiler() -> PathBuf {
	// SDKの探索条件が変わったらリソースを作り直す
	for key in ["RC", "WindowsSdkDir", "ProgramFiles(x86)"] {
		println!("cargo::rerun-if-env-changed={key}");
	}
	// 明示したコンパイラを標準配置より優先する
	if let Some(rc) = env::var_os("RC") {
		return rc.into();
	}
	let sdk = env::var_os("WindowsSdkDir").map(PathBuf::from).or_else(|| {
		env::var_os("ProgramFiles(x86)").map(|p| PathBuf::from(p).join("Windows Kits/10"))
	});
	sdk.and_then(|root| fs::read_dir(root.join("bin")).ok())
		.into_iter()
		.flatten()
		.flatten()
		.map(|entry| entry.path().join("x64/rc.exe"))
		.filter(|path| path.is_file())
		.max()
		.unwrap_or_else(|| "rc.exe".into())
}

//------------------------------------------------------------------------------
/** out に主アイコンと製品版の Windows リソースを生成します。版番号の範囲外や生成失敗時はリンクを中止します。 */
//------------------------------------------------------------------------------
fn embed_resources(out: &Path) -> io::Result<()> {
	println!("cargo::rerun-if-changed=assets/HayateFiler.ico");
	println!("cargo::rerun-if-changed=assets/HayateFiler.rc");
	let version = env!("CARGO_PKG_VERSION");
	// インストーラーと同じ数値3要素を使い、Windows の各16ビット欄の桁あふれを防ぐ。
	if version.split('.').count() != 3
		|| version.split('.').any(|part| part.parse::<u16>().is_err())
	{
		return Err(io::Error::other(
			"Windows の版番号には 0～65535 の整数を3つ指定してください。",
		));
	}
	let script = out.join("HayateFiler.rc");
	let source = include_str!("assets/HayateFiler.rc")
		.replace("@NUMERIC@", &format!("{},0", version.replace('.', ",")))
		.replace("@VERSION@", version);
	fs::write(&script, source)?;
	let resource = out.join("HayateFiler.res");
	let result = std::process::Command::new(resource_compiler())
		.current_dir("assets")
		.args(["/nologo", "/fo"])
		.arg(&resource)
		.arg(&script)
		.status()?;
	// 古いアイコンを誤ってリンクしない
	if !result.success() {
		return Err(io::Error::other(
			"HayateFiler の Windows リソース生成に失敗しました。",
		));
	}
	println!("cargo::rustc-link-arg-bins={}", resource.display());
	Ok(())
}

//------------------------------------------------------------------------------
/**
 * 翻訳を生成し、MSVC リンク時に製品アイコンと共通コントロール第6版の依存を埋め込みます。
 *
 * # Returns
 *
 * Cargo の出力先への生成とリンク設定が完了すれば成功します。
 *
 * # Errors
 *
 * 翻訳の検証失敗、出力先の未設定、書き込み失敗時はビルドを中断します。
 * 書き込み途中の生成物は次回の成功時に置き換えます。
 */
//------------------------------------------------------------------------------
fn main() -> io::Result<()> {
	println!("cargo::rerun-if-changed=build.rs");
	println!("cargo::rerun-if-changed=languages");
	let out = env::var_os("OUT_DIR").ok_or(io::ErrorKind::NotFound)?;
	let out = PathBuf::from(out);
	fs::write(out.join("languages.rs"), catalog()?)?;
	// MSVC のリンカーだけにマニフェストの生成を指示する
	if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
		embed_resources(&out)?;
		println!("cargo::rustc-link-arg-bins=/MANIFEST:EMBED");
		println!(
			"cargo::rustc-link-arg-bins=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
		);
	}
	Ok(())
}

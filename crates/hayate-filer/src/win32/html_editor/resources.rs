//------------------------------------------------------------------------------
/*!
 * - ファイル: resources.rs
 * - 概要: ローカルの参照ファイルを検査して WebView2 に非同期で配信します。
 * - バージョン: 01.01.01
 * - 作成日: 2026/12/19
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

use super::{ComResult, HSTRING, Interface, edge, site, web};
use std::{
	cell::RefCell,
	collections::VecDeque,
	io,
	path::{Path, PathBuf},
	sync::mpsc,
	thread,
};
use windows::Win32::System::Com::IStream;

/// コールバックを抜けた後に応答を確定するためのSTA所有参照です。
struct Pending {
	/// 元の要求。
	request: edge::ICoreWebView2WebResourceRequestedEventArgs,
	/// 応答までブラウザーの処理を保留する参照。
	wait: edge::ICoreWebView2Deferral,
	/// 拡張子から決めた応答の種類。
	mime: &'static str,
}
impl Drop for Pending {
	//------------------------------------------------------------------------------
	/** 応答失敗時やウィンドウ破棄時も保留を一度だけ解除します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 取得したSTA上で所有する保留を完了する。
		unsafe {
			let _ = self.wait.Complete();
		}
	}
}

/// 画像とスタイルシートをファイル操作とは別のワーカーで一件ずつ読みます。
pub(super) struct Resources {
	/// 順序を保った保留中の要求。
	pending: RefCell<VecDeque<Pending>>,
	/// 許可したパスだけを送信する。
	tx: mpsc::Sender<String>,
	/// 大きな画像を蓄積しない同期通信路。
	rx: mpsc::Receiver<Option<Vec<u8>>>,
	/// UI上で応答を作るための環境。
	env: edge::ICoreWebView2Environment,
}

/// 読取完了を通知する専用メッセージです。
pub(super) const READY: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 385;

//------------------------------------------------------------------------------
/** 仮想サイト内の通常の相対パスだけを一回デコードし、許可した種類を返します。JS は解析指定時の平文に限定します。 */
//------------------------------------------------------------------------------
fn decode(uri: &str) -> Option<(String, &'static str)> {
	let path = uri
		.strip_prefix("https://site.hayate.invalid/")?
		.split(['?', '#'])
		.next()?;
	let mut bytes = path.bytes();
	let mut raw = Vec::new();
	// 復号後に現れるパーセント記号を再解釈しないよう入力だけを一度たどる。
	while let Some(b) = bytes.next() {
		// エスケープされた一バイトには十六進数二桁がそろっていることを求める。
		raw.push(if b == b'%' {
			let digit = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
			let decoded = digit(bytes.next()?)? * 16 + digit(bytes.next()?)?;
			// 復号によってパスの階層が増える表記は受け付けない。
			if decoded == b'/' {
				return None;
			}
			decoded
		} else {
			b
		});
	}
	let name = String::from_utf8(raw).ok()?;
	// 復号した名前から親参照や Windows 固有の区切り、ストリーム指定を除く。
	if name.contains(['\\', ':', '\0']) || name.split('/').any(|p| matches!(p, "" | "." | "..")) {
		return None;
	}
	// プレビューに使う種類だけを許可し、スクリプトはレイアウト解析用の平文に限る。
	let mime = match Path::new(&name)
		.extension()?
		.to_str()?
		.to_ascii_lowercase()
		.as_str()
	{
		"js" if uri.ends_with("?layout-source") => "text/plain",
		"css" => "text/css",
		"htm" | "html" => "text/html",
		"jpg" | "jpeg" => "image/jpeg",
		"png" => "image/png",
		"gif" => "image/gif",
		"avif" => "image/avif",
		"bmp" => "image/bmp",
		"ico" => "image/x-icon",
		"webp" => "image/webp",
		"svg" => "image/svg+xml",
		"woff" => "font/woff",
		"woff2" => "font/woff2",
		"ttf" => "font/ttf",
		"otf" => "font/otf",
		"mp3" => "audio/mpeg",
		"mp4" => "video/mp4",
		"webm" => "video/webm",
		_ => return None,
	};
	Some((name, mime))
}

impl Resources {
	//------------------------------------------------------------------------------
	/** ウィンドウへの値通知だけをワーカーに渡します。起動失敗時はサイトを公開しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn new(
		root: PathBuf,
		owner: usize,
		env: edge::ICoreWebView2Environment,
	) -> io::Result<Self> {
		let (tx, paths) = mpsc::channel::<String>();
		let (out, rx) = mpsc::sync_channel(2);
		thread::Builder::new()
			.name("html-resource".into())
			.spawn(move || {
				// 保留した要求に同じ順序で応答できるよう、一つのワーカーで順番に読み込む。
				for path in paths {
					// 画面が応答を受け取れなくなったら残りのファイルは開かない。
					if out.send(site::resource(&root, &path).ok()).is_err() {
						break;
					}
					// SAFETY: 画面にはポインターを渡さず完了の合図だけを投稿する。
					unsafe {
						windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
							owner as _, READY, 0, 0,
						);
					}
				}
			})?;
		Ok(Self {
			tx,
			rx,
			pending: RefCell::default(),
			env,
		})
	}

	//------------------------------------------------------------------------------
	/** STA で要求元のURLを検査し、許可しない場合は直ちに空の応答を返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn request(
		&self,
		args: edge::ICoreWebView2WebResourceRequestedEventArgs,
	) -> ComResult<()> {
		let mut uri = windows_core::PWSTR::null();
		// SAFETY: イベント引数から取得する文字列の所有権は一度だけ回収する。
		unsafe {
			args.Request()?.Uri(&mut uri)?;
		}
		let uri = web::take_pwstr(uri);
		// 許可した相対パスで保留数にも余裕がある場合だけ非同期で読み込む。
		if let Some((path, mime)) = decode(&uri)
			&& self.pending.borrow().len() < 1024
		{
			// SAFETY: イベント内で保留を取得し、同一STAのPendingが完了する。
			let wait = unsafe { args.GetDeferral()? };
			let pending = Pending {
				request: args,
				wait,
				mime,
			};
			// 送信できた要求だけを応答順の待ち行列に登録する。
			if self.tx.send(path).is_ok() {
				self.pending.borrow_mut().push_back(pending);
				return Ok(());
			}
			return self.respond(&pending.request, "text/plain", None);
		}
		self.respond(&args, "text/plain", None)
	}

	//------------------------------------------------------------------------------
	/** 読み込み完了分だけを要求順にブラウザーに渡します。 */
	//------------------------------------------------------------------------------
	pub(super) fn poll(&self) {
		// 連続する画像の受信で UI を占有しないよう一度の回収数を制限する。
		for bytes in self.rx.try_iter().take(8) {
			let pending = self.pending.borrow_mut().pop_front();
			// ブラウザーへ応答する前に要求を取り出し、再入時に待ち行列の借用を残さない。
			if let Some(p) = pending {
				let _ = self.respond(&p.request, p.mime, bytes);
			}
		}
	}

	//------------------------------------------------------------------------------
	/** 外部通信を行わず、許可されたデータまたは404を同期設定します。 */
	//------------------------------------------------------------------------------
	fn respond(
		&self,
		args: &edge::ICoreWebView2WebResourceRequestedEventArgs,
		mime: &str,
		bytes: Option<Vec<u8>>,
	) -> ComResult<()> {
		// 対象外や読込失敗は同じ 404 とし、空のファイルの読込成功とは区別する。
		let (code, message) = if bytes.is_some() {
			(200, "OK")
		} else {
			(404, "Not Found")
		};
		let data = bytes.unwrap_or_default();
		let headers = format!(
			"Content-Type: {mime}\r\nAccess-Control-Allow-Origin: *\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: script-src 'none'"
		);
		// SAFETY: 32 MiB 以下の領域を同期コピーし、生成した所有参照を一度だけ IStream に移す。
		unsafe {
			let raw =
				windows_sys::Win32::UI::Shell::SHCreateMemStream(data.as_ptr(), data.len() as u32);
			// 有効な所有参照を取得できなければ COM ストリームへの変換を中止する。
			if raw.is_null() {
				return Err(windows::Win32::Foundation::E_OUTOFMEMORY.into());
			}
			let stream = IStream::from_raw(raw);
			let response = self.env.CreateWebResourceResponse(
				&stream,
				code,
				&HSTRING::from(message),
				&HSTRING::from(headers),
			)?;
			args.SetResponse(&response)
		}
	}
}

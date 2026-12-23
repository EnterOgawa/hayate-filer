//------------------------------------------------------------------------------
/*!
 * - ファイル: terminal.rs
 * - 概要: SSH の対話チャネルを専用の Win32 端末へ接続します。
 * - バージョン: 01.04.00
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

mod directory;
mod keys;
mod screen;
mod view;

use crate::language::Labels;
use russh::{Channel, ChannelMsg, client};
use std::{
	io,
	path::PathBuf,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
		mpsc as sync,
	},
	thread,
	time::Duration,
};
use tokio::{runtime::Runtime, sync::mpsc, task::JoinHandle};

/// 端末が独自の UI スレッドで読み取る主画面の配色です。
static DARK: AtomicBool = AtomicBool::new(false);

/// 接続済み SSH セッションだけを使う、端末ごとの送信処理です。
pub(in crate::win32) type Uploader = Box<dyn FnMut(Upload) + Send>;

/// ドロップ時に確定した送信条件です。
pub(in crate::win32) struct Upload {
	/// シェルが通知した絶対パスまたはホーム相対パスです。取得できなければログインホームを使います。
	pub directory: Option<String>,
	/// ローカルの選択順に並ぶ絶対パスです。
	pub files: Vec<PathBuf>,
	/// 画面を閉じた場合も中止を通知します。
	pub stop: Arc<AtomicBool>,
	/// 該当する送信画面だけに進捗を返します。
	pub events: sync::Sender<Transfer>,
}

/// 確認要求に対して UI の明示操作で応答します。
pub(in crate::win32) enum Transfer {
	/// 解決後の送信先と確認応答です。
	Destination(String, sync::Sender<bool>),
	/// 同名の対象と上書きの確認応答です。
	Overwrite(String, sync::Sender<bool>),
	/// 1 始まりの順番と送信済みバイト数です。
	Progress(usize, u64),
	/// 追加の警告を必要としない利用者による中止です。
	Cancelled(String),
	/// 送信件数またはメッセージボックスで知らせるエラー内容です。
	Finished(Result<usize, String>),
}

/// 文字入力と寸法変更を分離して SSH に通知します。
pub(super) enum Input {
	/// UTF-8 の文字と制御列です。
	Data(Vec<u8>),
	/// 列数と行数です。
	Resize(u32, u32),
}

//------------------------------------------------------------------------------
/** 主画面から全端末へ最新の配色だけを通知します。 */
//------------------------------------------------------------------------------
pub(super) fn set_dark(value: bool) {
	DARK.store(value, Ordering::Relaxed);
}

//------------------------------------------------------------------------------
/** SSH ワーカーから host の端末を表示言語 t で開き、作成成功後に中継を開始します。失敗時はチャネルを解放します。 */
//------------------------------------------------------------------------------
pub(super) fn start(
	runtime: &Runtime,
	channel: Channel<client::Msg>,
	mut uploader: Uploader,
	host: &str,
	t: &'static Labels,
) -> io::Result<JoinHandle<()>> {
	let (tx, input) = mpsc::channel(256);
	let (output, rx) = mpsc::channel(32);
	let (ready, opened) = sync::sync_channel(1);
	let (send, requests) = sync::channel::<Upload>();
	let host = host.to_owned();
	thread::Builder::new()
		.name("ssh-upload".into())
		.spawn(move || {
			for request in requests {
				uploader(request);
			}
		})?;
	thread::Builder::new()
		.name("ssh-window".into())
		.spawn(move || match screen::Screen::new(&host, tx, rx, send, t) {
			Ok(mut screen) => {
				if ready.send(Ok(())).is_ok() {
					let _ = screen.run();
				}
			}
			Err(error) => {
				let _ = ready.send(Err(error));
			}
		})?;
	opened
		.recv_timeout(Duration::from_secs(10))
		.map_err(|_| io::ErrorKind::TimedOut)??;
	Ok(runtime.spawn(relay(channel, input, output)))
}

//------------------------------------------------------------------------------
/**
 * 対話用 channel と端末の input・output を双方向に中継します。
 * シェル終了やパイプ切断、送受信失敗時は対話チャネルだけを閉じ、転送接続は維持します。
 */
//------------------------------------------------------------------------------
pub(super) async fn relay(
	channel: Channel<client::Msg>,
	mut input: mpsc::Receiver<Input>,
	output: mpsc::Sender<Vec<u8>>,
) {
	let (mut reader, writer) = channel.split();
	let send = async {
		// 入力側が閉じるかサーバーへの送信に失敗するまで、順番に送る。
		while let Some(value) = input.recv().await {
			// 端末サイズはキー入力に混ぜず、SSH の専用要求で通知する。
			let result = match value {
				Input::Data(bytes) => writer.data_bytes(bytes).await,
				Input::Resize(cols, rows) => writer.window_change(cols, rows, 0, 0).await,
			};
			// 入力が一部だけ相手に届いた可能性があるため再送しない。
			if result.is_err() {
				break;
			}
		}
	};
	let receive = async {
		// 出力の受け手とシェルの両方が生きている間だけ受信する。
		while let Some(message) = reader.wait().await {
			// 通常出力と標準エラーを受信順に表示し、終了通知後は次の入力を待たない。
			match message {
				ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => {
					// 子が終了したらチャネルを閉じる。
					if output.send(data.to_vec()).await.is_err() {
						break;
					}
				}
				ChannelMsg::Close
				| ChannelMsg::Eof
				| ChannelMsg::ExitStatus { .. }
				| ChannelMsg::ExitSignal { .. } => break,
				_ => {}
			}
		}
	};
	// 相手の送信枠が空くのを待つ間もシェルの終了通知を受け取る。
	tokio::select! {
		() = send => {}
		() = receive => {}
	}
	// 既に切断済みなら追加の終了通知は不要で、このチャネルは再利用しない。
	let _ = writer.close().await;
}

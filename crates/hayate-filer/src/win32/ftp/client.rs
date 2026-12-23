//------------------------------------------------------------------------------
/*!
 * - ファイル: client.rs
 * - 概要: FTP 系と SFTP の転送操作を同じワーカーから利用します。
 * - バージョン: 01.03.00
 * - 作成日: 2026/12/18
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

use super::{
	protocol::{self, Entry},
	sftp,
	sites::Site,
};
use std::{
	fs::File,
	io,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
};

/// 一度選んだ方式は接続中に切り替えません。
pub(super) enum Client {
	/// 明示的 FTPS または利用者が明示した平文 FTP です。
	Ftp(Box<protocol::Client>),
	/// SSH のホスト鍵を照合済みの接続です。
	Sftp(Box<sftp::Client>),
}

/// サーバーから報告された使用量と上限または総容量をバイト単位で区別します。
pub(super) enum Space {
	/// アカウントの使用量と上限です。
	Quota(u64, u64),
	/// 現在のディスクの使用量と総容量です。
	Disk(u64, u64),
}

impl Client {
	//------------------------------------------------------------------------------
	/** ワーカーが通信時に参照する中止要求の格納先を排他的に借ります。 */
	//------------------------------------------------------------------------------
	fn stop_mut(&mut self) -> &mut Arc<AtomicBool> {
		// FTP と SFTP のどちらでもワーカーが所有する接続だけを切り替える。
		match self {
			Self::Ftp(c) => c.stop_mut(),
			Self::Sftp(c) => c.stop_mut(),
		}
	}

	//------------------------------------------------------------------------------
	/** ワーカーで中止前なら commit を復旧まで一度実行して結果を返し、途中の中止要求は次の操作へ引き継ぎます。 */
	//------------------------------------------------------------------------------
	pub(super) fn commit(
		&mut self,
		commit: impl FnOnce(&mut Self) -> io::Result<()>,
	) -> io::Result<()> {
		let stop = std::mem::take(self.stop_mut());
		// 中止要求だけが共有され、他のデータの可視化を伴わないので Relaxed で確認する。
		let result = if stop.load(Ordering::Relaxed) {
			Err(io::ErrorKind::Interrupted.into())
		} else {
			commit(self)
		};
		*self.stop_mut() = stop;
		result
	}

	//------------------------------------------------------------------------------
	/** 方式ごとに認証し開始位置に移動します。途中失敗時は接続を破棄します。 */
	//------------------------------------------------------------------------------
	pub(super) fn connect(site: &Site, password: &str, stop: Arc<AtomicBool>) -> io::Result<Self> {
		// 指定された方式のクライアントを一つだけ作り、他方式への切り替えを防ぐ。
		let mut client = if site.sftp {
			Self::Sftp(Box::new(sftp::Client::connect(site, password, stop)?))
		} else {
			Self::Ftp(Box::new(protocol::Client::connect(
				&site.host,
				site.port,
				&site.user,
				password,
				site.secure,
				stop,
			)?))
		};
		// 開始フォルダの指定があれば接続直後に移動を済ませる。
		if !site.remote.is_empty() {
			client.cwd(&site.remote)?;
		}
		Ok(client)
	}
	//------------------------------------------------------------------------------
	/** 応答待ちのない接続かを返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn synchronized(&self) -> bool {
		match self {
			Self::Ftp(c) => c.synchronized(),
			Self::Sftp(c) => c.synchronized(),
		}
	}
	//------------------------------------------------------------------------------
	/** 現在のディレクトリを取得し失敗時には表示を確定しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn pwd(&mut self) -> io::Result<String> {
		match self {
			Self::Ftp(c) => c.pwd(),
			Self::Sftp(c) => c.pwd(),
		}
	}
	//------------------------------------------------------------------------------
	/** 指定先への移動に失敗した場合はエラーを返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn cwd(&mut self, path: &str) -> io::Result<()> {
		match self {
			Self::Ftp(c) => c.cwd(path),
			Self::Sftp(c) => c.cwd(path),
		}
	}
	//------------------------------------------------------------------------------
	/** 一覧の一部しか取得できない場合は失敗します。 */
	//------------------------------------------------------------------------------
	pub(super) fn list(&mut self) -> io::Result<Vec<Entry>> {
		match self {
			Self::Ftp(c) => c.list(),
			Self::Sftp(c) => c.list(),
		}
	}
	//------------------------------------------------------------------------------
	/** 同名検査用に、リンク先を照会せず現在地の一覧を取得します。 */
	//------------------------------------------------------------------------------
	pub(super) fn conflicts(&mut self) -> io::Result<Vec<Entry>> {
		match self {
			Self::Ftp(c) => c.list(),
			Self::Sftp(c) => c.conflicts(),
		}
	}
	//------------------------------------------------------------------------------
	/** 作業名へ送信し、転送量を通知します。失敗時は確定しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn upload(
		&mut self,
		name: &str,
		file: &mut File,
		progress: impl FnMut(u64),
	) -> io::Result<()> {
		match self {
			Self::Ftp(c) => c.upload(name, file, progress),
			Self::Sftp(c) => c.upload(name, file, progress),
		}
	}
	//------------------------------------------------------------------------------
	/** 選択時の項目を指定して作業ファイルへ受信し転送量を通知します。失敗時の破棄は呼び出し側が行います。 */
	//------------------------------------------------------------------------------
	pub(super) fn download(
		&mut self,
		entry: &Entry,
		file: &mut File,
		progress: impl FnMut(u64),
	) -> io::Result<()> {
		match self {
			Self::Ftp(c) => c.download(&entry.name, file, progress),
			Self::Sftp(c) => c.download(entry, file, progress),
		}
	}
	//------------------------------------------------------------------------------
	/** 確定、退避または復旧のため from を空き名 to へ変更します。失敗時の後始末は呼び出し元に任せます。 */
	//------------------------------------------------------------------------------
	pub(super) fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
		match self {
			Self::Ftp(c) => c.rename(from, to),
			Self::Sftp(c) => c.rename(from, to),
		}
	}
	//------------------------------------------------------------------------------
	/** 呼び出し元が再照合した通常ファイル name を削除し、失敗を呼び出し元に返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn remove(&mut self, name: &str) -> io::Result<()> {
		match self {
			Self::Ftp(c) => c.remove(name),
			Self::Sftp(c) => c.remove(name),
		}
	}

	//------------------------------------------------------------------------------
	/** ワーカーで現在地の直下に name を一度だけ作成し、拒否や応答の途絶を呼び出し側に返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn mkdir(&mut self, name: &str) -> io::Result<()> {
		match self {
			Self::Ftp(c) => c.mkdir(name),
			Self::Sftp(c) => c.mkdir(name),
		}
	}

	//------------------------------------------------------------------------------
	/** ワーカーで容量を照会します。非対応は値なし、通信失敗時は次の操作に先立って接続を再確認します。 */
	//------------------------------------------------------------------------------
	pub(super) fn space(&mut self) -> io::Result<Option<Space>> {
		match self {
			Self::Ftp(c) => Ok(c.quota()?.map(|(used, total)| Space::Quota(used, total))),
			Self::Sftp(c) => Ok(c.space()?.map(|(used, total)| Space::Disk(used, total))),
		}
	}

	//------------------------------------------------------------------------------
	/** ワーカーで再照合済みの単一名 name の権限を mode に設定し、拒否や応答の途絶を呼び出し側に返します。 */
	//------------------------------------------------------------------------------
	pub(super) fn chmod(&mut self, name: &str, mode: u32) -> io::Result<()> {
		match self {
			Self::Ftp(c) => c.chmod(name, mode),
			Self::Sftp(c) => c.chmod(name, mode),
		}
	}
}

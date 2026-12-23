//------------------------------------------------------------------------------
/*!
 * - ファイル: selection.rs
 * - 概要: 作業セットの選択名を配置と別に保存し、起動時の表示位置を求めます。
 * - バージョン: 01.00.00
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

use std::{
	io::{self, Read, Write},
	path::{Path, PathBuf},
	sync::mpsc::{self, Receiver, TryRecvError},
};

use super::{Workset, valid_name};
use crate::settings;

// UTF-16 で最大 64 単位の名前と版、キー、改行を含む UTF-8 ファイルの上限
const MAX_BYTES: u64 = 256;

/// 最後に確定した名前を保持し、同じ保存先への書き込みを一件ずつ処理します。
pub(crate) struct Selection {
	/// 読み込みに成功した選択設定の絶対パスです。
	path: PathBuf,
	/// 起動時の選択名または操作で確定した最新の名前です。未選択も記録します。
	name: Option<String>,
	/// UI が終了前に回収する現在の保存結果です。
	pending: Option<Receiver<io::Result<()>>>,
	/// 保存中に名前が変わった場合は、完了時に最新の名前だけを保存します。
	changed: bool,
}

//------------------------------------------------------------------------------
/**
 * path の版と選択名を確認します。未作成または空の名前なら未選択を返します。
 * 未知の版、不正な名前、余分な項目、容量超過や読込失敗では元の設定を残して失敗します。
 */
//------------------------------------------------------------------------------
fn read(path: &Path) -> io::Result<Option<String>> {
	// 従来の作業セットに選択設定はないため、初回は未選択から開始する
	let Some(file) = settings::open_settings(path)? else {
		return Ok(None);
	};
	let mut text = String::new();
	file.take(MAX_BYTES + 1).read_to_string(&mut text)?;
	let mut lines = text.lines();
	// 未知の項目や途中までしか読めなかった名前を上書きしない
	if text.len() as u64 > MAX_BYTES || lines.next() != Some("version=1") {
		return Err(io::ErrorKind::InvalidData.into());
	}
	let name = lines.next().and_then(|line| line.strip_prefix("name="));
	// 登録時と同じ条件で一行分の名前だけを許可する
	match (name, lines.next()) {
		(Some(""), None) => Ok(None),
		(Some(name), None) if valid_name(name) => Ok(Some(name.to_owned())),
		_ => Err(io::ErrorKind::InvalidData.into()),
	}
}

impl Selection {
	//------------------------------------------------------------------------------
	/** 起動スレッドで path の設定を復元します。読込失敗時は保存用の状態を作りません。 */
	//------------------------------------------------------------------------------
	pub(super) fn load(path: PathBuf) -> io::Result<Self> {
		Ok(Self {
			name: read(&path)?,
			path,
			pending: None,
			changed: false,
		})
	}

	//------------------------------------------------------------------------------
	/** 登録名の重複検査と同じ条件で表示位置を求めます。該当しないときは未選択を返します。 */
	//------------------------------------------------------------------------------
	pub(crate) fn index(&self, items: &[Workset]) -> Option<usize> {
		let name = self.name.as_deref()?.to_lowercase();
		items
			.iter()
			.position(|item| item.name.to_lowercase() == name)
	}

	//------------------------------------------------------------------------------
	/** UI が終了前に保存結果を回収する必要がある場合に真を返します。 */
	//------------------------------------------------------------------------------
	pub(crate) fn busy(&self) -> bool {
		self.pending.is_some()
	}

	//------------------------------------------------------------------------------
	/** 確定した名前だけを受け取ります。名前不正や保存開始失敗時も現在の配置を保ちます。 */
	//------------------------------------------------------------------------------
	pub(crate) fn remember(&mut self, name: Option<&str>) -> io::Result<()> {
		// 選択解除は None だけで表し、改行などを含む不正な名前で前の選択を置き換えない
		if name.is_some_and(|name| !valid_name(name)) {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		self.name = name.map(str::to_owned);
		// 操作の連続時も書き込みを並行させず、最後に確定した名前にまとめる
		if self.busy() {
			self.changed = true;
			return Ok(());
		}
		self.start()
	}

	//------------------------------------------------------------------------------
	/** 最新の選択名だけをワーカーへ渡します。失敗時は元の設定を維持します。 */
	//------------------------------------------------------------------------------
	fn start(&mut self) -> io::Result<()> {
		self.changed = false;
		let path = self.path.clone();
		let name = self.name.clone().unwrap_or_default();
		let (tx, rx) = mpsc::sync_channel(1);
		std::thread::Builder::new()
			.name("workset-selection".into())
			.spawn(move || {
				let result =
					settings::replace(&path, read, |file| writeln!(file, "version=1\nname={name}"));
				// 置換と後始末は終了済み。異常終了で通知先がない場合は結果だけを破棄する
				let _ = tx.send(result);
			})?;
		self.pending = Some(rx);
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** UI で完了だけを回収し、後続の変更があれば保存を継続します。書込失敗と切断は呼出側へ返します。 */
	//------------------------------------------------------------------------------
	pub(crate) fn poll(&mut self) -> io::Result<()> {
		// 保存要求がない場合はファイルに触れない
		let Some(rx) = &self.pending else {
			return Ok(());
		};
		// 通知が届くまでは終了待ち中もメッセージの処理を続ける
		let result = match rx.try_recv() {
			Err(TryRecvError::Empty) => return Ok(()),
			Err(TryRecvError::Disconnected) => Err(io::ErrorKind::BrokenPipe.into()),
			Ok(result) => result,
		};
		self.pending = None;
		// 先行する保存が失敗しても、新しい操作の保存は一度だけ試す
		if self.changed {
			self.start()?;
		}
		result
	}
}

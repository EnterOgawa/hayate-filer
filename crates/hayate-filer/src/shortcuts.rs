//------------------------------------------------------------------------------
/*!
 * - ファイル: shortcuts.rs
 * - 概要: 一覧のショートカット割り当てを検証し、操作番号と対応付けます。
 * - バージョン: 01.08.01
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

use std::io::{self, Read, Write};
use std::path::Path;

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
	VK_0, VK_9, VK_A, VK_B, VK_BACK, VK_C, VK_DELETE, VK_E, VK_F1, VK_F4, VK_F5, VK_F10, VK_F12,
	VK_M, VK_P, VK_R, VK_T, VK_Z,
};

use crate::settings;

/// 選択項目をコピーします。
pub(crate) const COPY: usize = 50;
/// 選択項目を切り取ります。
pub(crate) const CUT: usize = 51;
/// 現在のフォルダに貼り付けます。
pub(crate) const PASTE: usize = 52;
/// 一覧の全項目を選択します。
pub(crate) const SELECT_ALL: usize = 53;
/// 選択項目をごみ箱に移します。
pub(crate) const RECYCLE: usize = 54;
/// 現在のフォルダを検索して容量を集計します。
pub(crate) const SEARCH: usize = 55;
/// 選択したファイルをバイナリエディターで開きます。
pub(crate) const HEX: usize = 56;
/// 選択したファイル二件またはフォルダ二件を比較します。
pub(crate) const COMPARE: usize = 57;
/// 選択したファイルをテキストエディターで開きます。
pub(crate) const EDITOR: usize = 58;
/// 現在のフォルダでコマンドプロンプトを開きます。
pub(crate) const COMMAND_PROMPT: usize = 59;
/// 現在のフォルダで PowerShell を開きます。
pub(crate) const POWERSHELL: usize = 60;
/// 設定ファイルの記録順で並べた操作番号です。
pub(crate) const COMMANDS: [usize; 21] = [
	1,
	2,
	3,
	4,
	5,
	6,
	7,
	8,
	10,
	14,
	COPY,
	CUT,
	PASTE,
	SELECT_ALL,
	RECYCLE,
	SEARCH,
	HEX,
	COMPARE,
	EDITOR,
	COMMAND_PROMPT,
	POWERSHELL,
];
// 全操作に修飾キーを設定した場合より大きい読み取り上限（バイト）
const READ_LIMIT_BYTES: u64 = 512;

/// 一回のキー入力で照合する仮想キーと修飾状態です。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Key {
	/// Windows の仮想キーコードです。
	pub code: u16,
	/// Ctrl を押している場合は真です。
	pub ctrl: bool,
	/// Shift を押している場合は真です。
	pub shift: bool,
	/// Alt を押している場合は真です。
	pub alt: bool,
}

#[expect(
	clippy::tabs_in_doc_comments,
	reason = "規約第8章のブロック形式の関数契約に rustfmt がタブを挿入するため"
)]
impl Key {
	//------------------------------------------------------------------------------
	/**
	 * 一覧に割り当てられるキーか判定します。
	 *
	 * # Returns
	 *
	 * Backspace、Delete、英字、数字、F1～F12 と修飾キーを組み合わせた入力なら真です。
	 * 標準メニュー用の F10、Shift+F10 と終了用の Alt+F4、対象外のキーは偽です。
	 */
	//------------------------------------------------------------------------------
	pub(crate) fn valid(self) -> bool {
		// システムのメニューと終了操作を先に除外する
		match self.code {
			VK_F10 => self.ctrl || self.alt,
			VK_F4 if self.alt && !self.ctrl && !self.shift => false,
			VK_BACK | VK_DELETE | VK_A..=VK_Z | VK_0..=VK_9 | VK_F1..=VK_F12 => true,
			_ => false,
		}
	}

	//------------------------------------------------------------------------------
	/**
	 * 画面と設定の両方で使用するキー名を組み立てます。
	 *
	 * # Returns
	 *
	 * Ctrl、Shift、Alt、主キーの順で連結した名前を返します。対象外の主キーは空です。
	 */
	//------------------------------------------------------------------------------
	pub(crate) fn label(self) -> String {
		let mut label = String::new();
		// 修飾キーは押下順にかかわらず一定の順に並べる
		for (pressed, prefix) in [
			(self.ctrl, "Ctrl+"),
			(self.shift, "Shift+"),
			(self.alt, "Alt+"),
		] {
			// 押されていない修飾キーは省略する
			if pressed {
				label.push_str(prefix);
			}
		}
		// 英数字の仮想キーは ASCII と同じ値で、範囲内なら u8 に収まる
		match self.code {
			VK_A..=VK_Z | VK_0..=VK_9 => label.push(char::from(self.code as u8)),
			VK_BACK => label.push_str("Backspace"),
			VK_DELETE => label.push_str("Delete"),
			VK_F1..=VK_F12 => label.push_str(&format!("F{}", self.code - VK_F1 + 1)),
			_ => return String::new(),
		}
		label
	}

	//------------------------------------------------------------------------------
	/**
	 * 設定のキー名を入力時と同じキーに変換します。
	 *
	 * # Arguments
	 *
	 * - `text`: 修飾キーを含む一件の名前です。
	 *
	 * # Returns
	 *
	 * 表記が正しければキー、重複や未知の修飾キーを含む場合は `None` です。
	 * システム予約の判定は [`Bindings::assign`] が行います。
	 */
	//------------------------------------------------------------------------------
	fn parse(text: &str) -> Option<Self> {
		let mut parts = text.rsplit('+');
		let main = parts.next()?;
		// 修飾キーの右端にある主キーを復元する
		let code = match main.as_bytes() {
			b"Backspace" => VK_BACK,
			b"Delete" => VK_DELETE,
			[ch @ (b'A'..=b'Z' | b'0'..=b'9')] => u16::from(*ch),
			_ => (VK_F1 - 1).checked_add(main.strip_prefix('F')?.parse().ok()?)?,
		};
		let mut key = Self {
			code,
			ctrl: false,
			shift: false,
			alt: false,
		};
		// 残りはすべて修飾キーでなければならない
		for part in parts {
			// 未知の語を無視して別のキーに置き換えない
			match part {
				"Ctrl" => key.ctrl = true,
				"Shift" => key.shift = true,
				"Alt" => key.alt = true,
				_ => return None,
			}
		}
		(key.label() == text).then_some(key)
	}
}

/// 操作ごとに保持する重複のない割り当てです。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Bindings {
	/// [`COMMANDS`] 順のキーです。未割り当ては `None` です。
	keys: [Option<Key>; COMMANDS.len()],
}

impl Default for Bindings {
	//------------------------------------------------------------------------------
	/** コマンドプロンプトの C と PowerShell の P を含む一覧操作の初期キーを割り当てます。 */
	//------------------------------------------------------------------------------
	fn default() -> Self {
		let keys = COMMANDS.map(|id| {
			// 文字編集時は一覧の割り当てを参照しない。
			let code = match id {
				1 => VK_BACK,
				14 => VK_R,
				2 => VK_F5,
				3 => VK_T,
				COPY | COMMAND_PROMPT => VK_C,
				POWERSHELL => VK_P,
				CUT => u16::from(b'X'),
				PASTE => u16::from(b'V'),
				SELECT_ALL => VK_A,
				RECYCLE => VK_DELETE,
				SEARCH => u16::from(b'F'),
				HEX => VK_B,
				COMPARE => VK_M,
				EDITOR => VK_E,
				_ => return None,
			};
			Some(Key {
				code,
				ctrl: matches!(id, COPY | CUT | PASTE | SELECT_ALL | SEARCH),
				shift: false,
				alt: false,
			})
		});
		Self { keys }
	}
}

#[expect(
	clippy::tabs_in_doc_comments,
	reason = "規約第8章のブロック形式の関数契約に rustfmt がタブを挿入するため"
)]
impl Bindings {
	//------------------------------------------------------------------------------
	/** 操作番号 `id` の割り当てを返します。未設定または対象外なら `None` です。 */
	//------------------------------------------------------------------------------
	pub(crate) fn get(&self, id: usize) -> Option<Key> {
		let index = COMMANDS.iter().position(|&command| command == id)?;
		self.keys[index]
	}

	//------------------------------------------------------------------------------
	/** 修飾状態も含めて `key` に一致する操作番号を返します。該当しなければ `None` です。 */
	//------------------------------------------------------------------------------
	pub(crate) fn command(&self, key: Key) -> Option<usize> {
		let index = self
			.keys
			.iter()
			.position(|&assigned| assigned == Some(key))?;
		Some(COMMANDS[index])
	}

	//------------------------------------------------------------------------------
	/**
	 * 一つの操作のキーを割り当て直すか、解除します。
	 *
	 * # Arguments
	 *
	 * - `id`: 変更対象の操作番号です。
	 * - `key`: 新しいキーです。`None` は解除を表します。
	 *
	 * # Returns
	 *
	 * 同じ設定の再指定を含む成功時は真です。対象外の操作、不正なキー、
	 * 他の操作との重複では一切変更せず偽を返します。
	 */
	//------------------------------------------------------------------------------
	#[must_use]
	pub(crate) fn assign(&mut self, id: usize, key: Option<Key>) -> bool {
		// 割り当てを許可した操作以外は変更しない
		let Some(index) = COMMANDS.iter().position(|&command| command == id) else {
			return false;
		};
		// 既存のキーを消す前に、使用可否と他操作との競合を調べる
		if let Some(key) = key
			&& (!key.valid() || self.command(key).is_some_and(|other| other != id))
		{
			return false;
		}
		self.keys[index] = key;
		true
	}
}

//------------------------------------------------------------------------------
/**
 * 保存した割り当てを復元します。
 *
 * # Arguments
 *
 * - `path`: ショートカット設定の読み取り先です。
 *
 * # Returns
 *
 * 旧版には競合しない新規キーを補い、ファイルがなければ初期設定を返します。
 *
 * # Errors
 *
 * 読み取り失敗や不正な設定ではファイルを変更せず、途中の結果も返しません。
 */
//------------------------------------------------------------------------------
pub(crate) fn load(path: &Path) -> io::Result<Bindings> {
	// 未作成の初回は保存せずに既定値を使用する
	let Some(file) = settings::open_settings(path)? else {
		return Ok(Bindings::default());
	};
	let invalid = || io::Error::new(io::ErrorKind::InvalidData, "ショートカット設定が不正です。");
	let mut text = String::new();
	file.take(READ_LIMIT_BYTES).read_to_string(&mut text)?;
	let mut lines = text.lines();
	// 未対応の版や読み取り上限で切れた設定を採用しない
	let version = match lines.next() {
		Some("version=1") => 1,
		Some("version=2") => 2,
		Some("version=3") => 3,
		Some("version=4") => 4,
		Some("version=5") => 5,
		Some("version=6") => 6,
		Some("version=7") => 7,
		Some("version=8") => 8,
		Some("version=9") => 9,
		_ => return Err(invalid()),
	};
	// 切り詰めたキー定義を有効な設定と誤認しない
	if text.len() as u64 == READ_LIMIT_BYTES {
		return Err(invalid());
	}
	let mut bindings = Bindings {
		keys: [None; COMMANDS.len()],
	};
	// 既定キーの交換も許可するため、空の表から全操作を順に復元する
	for id in COMMANDS {
		let added_in = match id {
			14 => 2,
			COPY | CUT | PASTE | SELECT_ALL => 3,
			RECYCLE => 4,
			SEARCH => 5,
			HEX => 6,
			COMPARE => 7,
			EDITOR => 8,
			COMMAND_PROMPT | POWERSHELL => 9,
			_ => 1,
		};
		// 既存の割り当てを優先し、旧版にない操作だけに既定キーを補う
		if version < added_in {
			let defaults = Bindings::default();
			// 版 1 の未割り当ての「上へ移動」には Backspace も補う
			if id == 14 && bindings.get(1).is_none() {
				let _ = bindings.assign(1, defaults.get(1));
			}
			let _ = bindings.assign(id, defaults.get(id));
			continue;
		}
		let (number, label) = lines
			.next()
			.and_then(|line| line.split_once('='))
			.ok_or_else(invalid)?;
		// 未割り当てを明示し、記録の欠落と区別する
		let key = match label {
			"-" => None,
			// 旧版で不正だった Delete の記録は復元しない
			_ => Some(
				Key::parse(label)
					.filter(|key| version >= 4 || key.code != VK_DELETE)
					.ok_or_else(invalid)?,
			),
		};
		// 操作の欠落、重複、キーの競合を最初に見つけた時点で破棄する
		if number != id.to_string() || !bindings.assign(id, key) {
			return Err(invalid());
		}
	}
	// 未知の追加操作を消して保存することを防ぐ
	if lines.next().is_some() {
		return Err(invalid());
	}
	Ok(bindings)
}

//------------------------------------------------------------------------------
/**
 * 全操作の割り当てを版付きの UTF-8 設定へ保存します。
 *
 * # Arguments
 *
 * - `path`: 保存先です。親ディレクトリがない場合は作成します。
 * - `bindings`: 画面で確定した割り当てです。
 *
 * # Returns
 *
 * 一時ファイルからの置換が完了した場合に成功します。
 *
 * # Errors
 *
 * 既存設定の破損、競合、書き込み・置換失敗時は元の設定を残します。
 */
//------------------------------------------------------------------------------
pub(crate) fn save(path: &Path, bindings: Bindings) -> io::Result<()> {
	settings::replace(path, load, |file| {
		writeln!(file, "version=9")?;
		// 解除済みの初期キーを次回復活させないよう、未設定も含めて記録する
		for id in COMMANDS {
			let label = bindings.get(id).map(Key::label);
			writeln!(file, "{id}={}", label.as_deref().unwrap_or("-"))?;
		}
		Ok(())
	})
}

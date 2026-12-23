//------------------------------------------------------------------------------
/*!
 * - ファイル: font.rs
 * - 概要: テキストエディター本文の等幅フォントと利用者ごとの設定を管理します。
 * - バージョン: 01.02.02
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

use std::{
	io::{self, Read, Write},
	path::{Path, PathBuf},
	ptr::null_mut,
	rc::Rc,
	sync::mpsc::{self, Receiver, TryRecvError},
	thread,
};

use windows_sys::{
	Win32::{
		Foundation::{HWND, SIZE},
		Graphics::Gdi as g,
		UI::{Controls::Dialogs as dlg, WindowsAndMessaging as wm},
	},
	core::w,
};

use crate::settings;

// 標準ダイアログと保存値の許容範囲（ポイント）。
const MIN_POINTS: i32 = 6;
const MAX_POINTS: i32 = 72;
// 本文専用の設定名と、版 1 の読み込み上限（バイト）。
const FILE_NAME: &str = "editor-font.ini";
const MAX_BYTES: u64 = 512;

/// ダイアログと設定ファイルの間で共有する横書き用の指定です。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Style {
	/// 終端を含めて LOGFONTW の書体名欄に収まる名前です。
	name: String,
	/// CHOOSEFONTW の iPointSize と同じ 0.1 ポイント単位の大きさです。
	size_tenths: i32,
	/// GDI のウェイトです。
	weight: i32,
	/// 標準を 0、斜体を 1 で記録します。
	italic: u8,
}

impl Style {
	//------------------------------------------------------------------------------
	/** 主画面の文字高 px を 96 DPI のポイント数へ戻し、本文の初期値を作ります。 */
	//------------------------------------------------------------------------------
	fn initial(px: i32) -> Self {
		Self {
			name: "MS Gothic".into(),
			size_tenths: ((px * 72 + 48) / 96) * 10,
			weight: g::FW_NORMAL as i32,
			italic: 0,
		}
	}

	//------------------------------------------------------------------------------
	/** 書体名、文字サイズ、書式を検証し、不正時は GDI に渡さずエラーを返します。 */
	//------------------------------------------------------------------------------
	fn log_font(&self) -> io::Result<g::LOGFONTW> {
		let mut spec = g::LOGFONTW::default();
		// 不正値の丸め込みと、縦書き名や埋め込み NUL による書体の読み替えを防ぐ。
		if !(MIN_POINTS * 10..=MAX_POINTS * 10).contains(&self.size_tenths)
			|| !(1..=1000).contains(&self.weight)
			|| self.italic > 1
			|| self.name.trim().is_empty()
			|| self.name.starts_with('@')
			|| self.name.chars().any(char::is_control)
			|| self.name.encode_utf16().count() >= spec.lfFaceName.len()
		{
			return Err(io::ErrorKind::InvalidData.into());
		}
		// 設定名を UTF-16 で転記し、残りのゼロを終端として残す。
		for (unit, value) in spec.lfFaceName.iter_mut().zip(self.name.encode_utf16()) {
			*unit = value;
		}
		spec.lfHeight = -((self.size_tenths * 96 + 360) / 720);
		spec.lfWeight = self.weight;
		spec.lfItalic = self.italic;
		spec.lfCharSet = g::DEFAULT_CHARSET;
		spec.lfPitchAndFamily = g::FIXED_PITCH | g::FF_MODERN;
		Ok(spec)
	}

	//------------------------------------------------------------------------------
	/** UI 所有の owner に標準選択画面を開きます。取消は None、失敗時は元の指定を保ちます。 */
	//------------------------------------------------------------------------------
	fn pick(&self, owner: HWND) -> io::Result<Option<Self>> {
		let mut spec = self.log_font()?;
		let mut dialog = dlg::CHOOSEFONTW {
			lStructSize: size_of::<dlg::CHOOSEFONTW>() as u32,
			hwndOwner: owner,
			lpLogFont: &mut spec,
			Flags: dlg::CF_SCREENFONTS
				| dlg::CF_FIXEDPITCHONLY
				| dlg::CF_FORCEFONTEXIST
				| dlg::CF_NOVERTFONTS
				| dlg::CF_NOSCRIPTSEL
				| dlg::CF_INITTOLOGFONTSTRUCT
				| dlg::CF_LIMITSIZE,
			nSizeMin: MIN_POINTS,
			nSizeMax: MAX_POINTS,
			..Default::default()
		};
		// 取消と共通ダイアログの失敗を直後に区別する。
		// SAFETY: 同期呼び出し中はローカルの構造体だけを貸し、UI 状態への参照は渡さない。
		if unsafe { dlg::ChooseFontW(&mut dialog) } == 0 {
			// SAFETY: 同じ UI スレッドで最後の共通ダイアログのエラーを取得する。
			let code = unsafe { dlg::CommDlgExtendedError() };
			// 取消時は設定の読み書きや描画先の変更を行わない。
			if code == 0 {
				return Ok(None);
			}
			return Err(io::Error::other(format!("ChooseFontW (0x{code:X})")));
		}
		let end = spec
			.lfFaceName
			.iter()
			.position(|&v| v == 0)
			.ok_or(io::ErrorKind::InvalidData)?;
		let name =
			String::from_utf16(&spec.lfFaceName[..end]).map_err(|_| io::ErrorKind::InvalidData)?;
		Ok(Some(Self {
			name,
			size_tenths: dialog.iPointSize,
			weight: spec.lfWeight,
			italic: u8::from(spec.lfItalic != 0),
		}))
	}
}

//------------------------------------------------------------------------------
/**
 * ワーカーで path の版 1 を読み、未作成なら None を返します。
 * 不正な形式、上限超過、読み取り失敗では設定をそのまま残します。
 */
//------------------------------------------------------------------------------
fn load(path: &Path) -> io::Result<Option<Style>> {
	// 初回は主画面の文字高をそのまま使い、初期値をファイルへ書き込まない。
	let Some(file) = settings::open_settings(path)? else {
		return Ok(None);
	};
	let mut text = String::new();
	file.take(MAX_BYTES + 1).read_to_string(&mut text)?;
	let mut lines = text.lines();
	let invalid = io::ErrorKind::InvalidData;
	// 未知の版や途中で欠けた設定を現行版で上書きしない。
	if text.len() as u64 > MAX_BYTES || lines.next() != Some("version=1") {
		return Err(invalid.into());
	}
	let mut value = |key: &str| {
		lines
			.next()
			.and_then(|s| s.strip_prefix(key))
			.ok_or(invalid)
	};
	let style = Style {
		name: value("name=")?.to_owned(),
		size_tenths: value("size_tenths=")?.parse().map_err(|_| invalid)?,
		weight: value("weight=")?.parse().map_err(|_| invalid)?,
		italic: value("italic=")?.parse().map_err(|_| invalid)?,
	};
	// 追加行がある場合も未知の情報を失わないよう保存対象から除外する。
	if lines.next().is_some() {
		return Err(invalid.into());
	}
	style.log_font()?;
	Ok(Some(style))
}

//------------------------------------------------------------------------------
/**
 * ワーカーで style の検証後に path へ保存します。
 * 書き込みや既存設定の検証に失敗した場合は元ファイルを保持します。
 */
//------------------------------------------------------------------------------
fn save(path: &Path, style: &Style) -> io::Result<()> {
	style.log_font()?;
	settings::replace(path, load, |file| {
		writeln!(
			file,
			"version=1\nname={}\nsize_tenths={}\nweight={}\nitalic={}",
			style.name, style.size_tenths, style.weight, style.italic
		)
	})
}

/// 設定の読み込みまたは一件の保存結果を受け取る窓口です。
struct Pending {
	/// 保存の完了を回収するまでは編集画面を閉じません。
	saving: bool,
	/// 読み込み時だけ書体の指定が届き、ウィンドウや GDI 資源を受け渡しません。
	result: Receiver<io::Result<Option<Style>>>,
}

impl Pending {
	//------------------------------------------------------------------------------
	/** path への保存または復元を開始します。起動失敗時はファイルに触れません。 */
	//------------------------------------------------------------------------------
	fn start(path: Option<PathBuf>, change: Option<Style>) -> io::Result<Self> {
		let saving = change.is_some();
		let (tx, result) = mpsc::sync_channel(1);
		thread::Builder::new()
			.name("hayate-editor-font".into())
			.spawn(move || {
				// 一件の処理後に終了する。設定先がなければ初期表示だけを許可する。
				let outcome = match (path, change) {
					(Some(path), Some(style)) => save(&path, &style).map(|()| None),
					(Some(path), None) => load(&path),
					(None, Some(_)) => Err(io::ErrorKind::NotFound.into()),
					(None, None) => Ok(None),
				};
				// 初回復元は画面終了や選択の確定で失効する。保存時は完了まで画面を維持する。
				let _ = tx.send(outcome);
			})?;
		Ok(Self { saving, result })
	}
}

//------------------------------------------------------------------------------
/**
 * UI スレッドで借用した font の文字高と半角 0 の幅をピクセルで返します。
 * 計測不能または実体が可変幅のときはエラーとし、借用フォントを解放しません。
 */
//------------------------------------------------------------------------------
pub(super) fn metrics(font: g::HFONT) -> io::Result<(i32, i32)> {
	measure(font, None)
}

//------------------------------------------------------------------------------
/** UI スレッドで本文書体を実測し、必要な場合だけ OS の言語での書体名も取得します。失敗時は DC を解放します。 */
//------------------------------------------------------------------------------
fn measure(font: g::HFONT, mut name: Option<&mut [u16; 32]>) -> io::Result<(i32, i32)> {
	let mut info = g::TEXTMETRICW::default();
	let mut digit = SIZE::default();
	// SAFETY: 表示互換の一時 DC を独占し、借用したフォントを選択解除してから DC を破棄する。
	let measured = unsafe {
		let dc = g::CreateCompatibleDC(null_mut());
		// DC がなければ所有資源はない。
		if dc.is_null() {
			return Err(io::Error::other("CreateCompatibleDC"));
		}
		let previous = g::SelectObject(dc, font);
		let ok = !previous.is_null()
			&& name
				.as_mut()
				.is_none_or(|buf| g::GetTextFaceW(dc, buf.len() as i32, buf.as_mut_ptr()) > 0)
			&& g::GetTextMetricsW(dc, &mut info) != 0
			&& g::GetTextExtentPoint32W(dc, w!("0"), 1, &mut digit) != 0;
		// 計測中の失敗時も借用前の選択へ戻す。
		if !previous.is_null() {
			g::SelectObject(dc, previous);
		}
		g::DeleteDC(dc);
		ok
	};
	// TMPF_FIXED_PITCH はビットが立っている場合に可変幅を示す。
	if !measured
		|| info.tmPitchAndFamily & g::TMPF_FIXED_PITCH != 0
		|| info.tmHeight <= 0
		|| digit.cx <= 0
	{
		return Err(io::ErrorKind::InvalidData.into());
	}
	Ok((info.tmHeight, digit.cx))
}

/// 予約語用の太字です。描画中は画面が所有権を共有し、書体変更後も解放を遅らせます。
pub(super) struct Bold {
	/// UI スレッドの描画処理だけが選択し、使用後は元の書体に戻します。
	pub handle: g::HFONT,
}

impl Drop for Bold {
	//------------------------------------------------------------------------------
	/** 最後の描画情報が破棄されたら所有ハンドルを一度解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: Rc を持つ描画処理で選択解除済みの非 NULL ハンドルだけを返す。
		unsafe {
			g::DeleteObject(self.handle);
		}
	}
}

/// UI スレッドで生成する本文書体です。子が参照しなくなった時点で解放します。
struct Typeface {
	/// ダイアログを次に開くときの初期指定です。
	style: Style,
	/// 生成できないときは本文の書体で代替します。
	bold: Option<Rc<Bold>>,
	/// CreateFontIndirectW が返した非 NULL の所有ハンドルです。
	handle: g::HFONT,
}

impl Drop for Typeface {
	//------------------------------------------------------------------------------
	/** UI スレッドで未使用になった所有フォントを一度だけ解放します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		// SAFETY: 本文の両面の切替後、または親と子の破棄後にのみ解放する。
		unsafe { g::DeleteObject(self.handle) };
	}
}

impl Typeface {
	//------------------------------------------------------------------------------
	/** style を実体化し、生成や等幅の検証に失敗した場合は既存画面を保ちます。 */
	//------------------------------------------------------------------------------
	fn new(style: Style) -> io::Result<Self> {
		let spec = style.log_font()?;
		// SAFETY: 検証済みの終端付き書体名を含む構造体は同期呼び出し中有効。
		let handle = unsafe { g::CreateFontIndirectW(&spec) };
		// 作成できたフォントだけを所有型に移す。
		if handle.is_null() {
			return Err(io::Error::other("CreateFontIndirectW"));
		}
		let mut emphasis = spec;
		// 元の書体が既に太い場合も強調箇所を見分けられるようにする。
		emphasis.lfWeight = if spec.lfWeight >= 700 { 900 } else { 700 };
		// SAFETY: 元の書体と文字高を保ち太さだけを変えた設定を同期的に渡す。
		let heavy = unsafe { g::CreateFontIndirectW(&emphasis) };
		let bold = (!heavy.is_null()).then(|| Rc::new(Bold { handle: heavy }));
		let mut face = Self {
			style,
			handle,
			bold,
		};
		// 例として日本語環境の選択欄は MS Gothic を「ＭＳ ゴシック」として列挙する。
		let mut name = [0u16; 32];
		measure(face.handle, Some(&mut name))?;
		let end = name
			.iter()
			.position(|&c| c == 0)
			.ok_or(io::ErrorKind::InvalidData)?;
		face.style.name =
			String::from_utf16(&name[..end]).map_err(|_| io::ErrorKind::InvalidData)?;
		Ok(face)
	}

	//------------------------------------------------------------------------------
	/** UI スレッドで grids の全本文欄にこの書体を貸し、操作欄の書体は保ちます。 */
	//------------------------------------------------------------------------------
	fn attach(&self, grids: &[HWND]) {
		// 両面で旧書体の借用が終わってから呼び出し側で旧書体を解放する。
		for &grid in grids {
			// SAFETY: 所有中の子だけへ同期設定し、次の画面更新まで再描画を遅らせる。
			unsafe { wm::SendMessageW(grid, wm::WM_SETFONT, self.handle as usize, 0) };
		}
	}
}

/// 本文だけの等幅フォントです。Window では子を所有する Frame の後に配置します。
pub(super) struct Font {
	/// 現在左右が借用している書体です。
	current: Typeface,
	/// 初期化時に確定した利用者別の保存先です。
	path: Option<PathBuf>,
	/// 初期復元または保存中だけ保持する結果の受け取り先です。
	pending: Option<Pending>,
}

impl Font {
	//------------------------------------------------------------------------------
	/** UI の表示情報に本文と対になる太字の所有権を共有します。 */
	//------------------------------------------------------------------------------
	pub fn bold(&self) -> Option<Rc<Bold>> {
		self.current.bold.clone()
	}

	//------------------------------------------------------------------------------
	/** UI 上で文字高 px の MS Gothic を作り、設定の復元を開始します。失敗時は資源を返します。 */
	//------------------------------------------------------------------------------
	pub fn new(px: i32) -> io::Result<Self> {
		let path = std::env::var_os("LOCALAPPDATA")
			.map(PathBuf::from)
			.filter(|base| base.is_absolute())
			.map(|base| base.join("HayateFiler").join(FILE_NAME));
		Ok(Self {
			current: Typeface::new(Style::initial(px))?,
			pending: Some(Pending::start(path.clone(), None)?),
			path,
		})
	}

	//------------------------------------------------------------------------------
	/** UI 作成時に左右の本文欄 grids へ現在の書体を貸します。 */
	//------------------------------------------------------------------------------
	pub fn attach(&self, grids: &[HWND]) {
		self.current.attach(grids);
	}

	//------------------------------------------------------------------------------
	/** 保存完了が未回収で、編集画面の終了を延期する場合だけ真を返します。 */
	//------------------------------------------------------------------------------
	pub fn is_saving(&self) -> bool {
		self.pending.as_ref().is_some_and(|job| job.saving)
	}

	//------------------------------------------------------------------------------
	/** UI 所有の owner で書体を選び、確定時に grids を切り替えます。取消は偽、失敗時は元の書体を保ちます。 */
	//------------------------------------------------------------------------------
	pub fn choose(&mut self, owner: HWND, grids: &[HWND]) -> io::Result<bool> {
		// 保存完了を読み落としたり保存順が逆転したりしないよう同時実行を防ぐ。
		if self.is_saving() {
			return Err(io::ErrorKind::WouldBlock.into());
		}
		// 取消では初期復元の受信先も維持する。
		let Some(style) = self.current.style.pick(owner)? else {
			return Ok(false);
		};
		let next = Typeface::new(style)?;
		// 先着した選択を後から初期設定で戻さないよう、保存開始と同時に復元を失効させる。
		self.pending = Some(Pending::start(self.path.clone(), Some(next.style.clone()))?);
		next.attach(grids);
		self.current = next;
		Ok(true)
	}

	//------------------------------------------------------------------------------
	/** UI 上で完了を一度回収し、復元による grids の切替時だけ真を返します。保存失敗時も表示中の書体を保ちます。 */
	//------------------------------------------------------------------------------
	pub fn poll(&mut self, grids: &[HWND]) -> io::Result<bool> {
		// 初回と設定変更以外のタイマーでは処理しない。
		let Some(job) = &self.pending else {
			return Ok(false);
		};
		// ワーカーを待たずに終端結果だけを取り出す。
		let result = match job.result.try_recv() {
			Ok(result) => result,
			Err(TryRecvError::Empty) => return Ok(false),
			Err(TryRecvError::Disconnected) => Err(io::ErrorKind::BrokenPipe.into()),
		};
		self.pending = None;
		// 保存完了と設定未作成は表示を変更しない。エラーには対象の設定名を添える。
		let Some(style) =
			result.map_err(|e| io::Error::new(e.kind(), format!("{FILE_NAME} ({e})")))?
		else {
			return Ok(false);
		};
		let next = Typeface::new(style)?;
		next.attach(grids);
		self.current = next;
		Ok(true)
	}
}

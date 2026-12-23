//------------------------------------------------------------------------------
/*!
 * - ファイル: engine.rs
 * - 概要: Windows の MFPlay で一つの動画または音声を非同期に開き、再生を制御します。
 * - バージョン: 01.00.01
 * - 作成日: 2026/12/20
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
	ffi::c_void,
	io, mem,
	os::windows::ffi::OsStrExt,
	path::Path,
	ptr,
	sync::{
		OnceLock,
		atomic::{
			AtomicBool, AtomicI32,
			Ordering::{Acquire, Relaxed, Release},
		},
	},
};

use windows::Win32::{
	Foundation::{E_FAIL, E_POINTER, ERROR_NOT_FOUND},
	Media::{Audio, MediaFoundation as mf},
	System::Com::{
		CLSCTX_INPROC_SERVER, CoCreateInstance,
		StructuredStorage::{PROPVARIANT, PropVariantToGUID},
	},
};
use windows_core::{BOOL, ComObject, Error, HRESULT, Interface, PCWSTR};
use windows_sys::Win32::{
	Foundation::{FreeLibrary, HWND},
	System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
};

// MFPlay の時刻単位は 100 ナノ秒。
const TICKS_PER_MS: u64 = 10_000;

/// mfplay.h の MFPCreateMediaPlayer と同じ引数・戻り値を持つ生成関数です。
type CreatePlayer = unsafe extern "system" fn(
	PCWSTR,
	BOOL,
	mf::MFP_CREATION_OPTIONS,
	*mut c_void,
	HWND,
	*mut *mut c_void,
) -> HRESULT;

//------------------------------------------------------------------------------
/**
 * 最初の再生要求でシステムの MFPlay を解決します。未搭載時は再生だけを失敗させます。
 *
 * # Returns
 *
 * プロセスの終了まで有効な関数を返します。最後の再生画面を閉じてから届く通知にも
 * 対応できるよう、成功時は DLL 一参照を保持し、終了時に OS が回収します。
 *
 * # Errors
 *
 * 読み込みまたは関数の取得に失敗した場合は取得済みの DLL 参照を返し、原因を保持します。
 */
//------------------------------------------------------------------------------
fn factory() -> windows_core::Result<CreatePlayer> {
	static CREATE: OnceLock<windows_core::Result<CreatePlayer>> = OnceLock::new();
	CREATE
		.get_or_init(|| {
			// SAFETY: 終端付きの固定名でシステムディレクトリだけを検索する。
			let module = unsafe {
				LoadLibraryExW(
					windows_sys::w!("mfplay.dll"),
					ptr::null_mut(),
					LOAD_LIBRARY_SEARCH_SYSTEM32,
				)
			};
			// 未搭載の環境では追加の DLL 探索を行わない。
			if module.is_null() {
				return Err(Error::from_thread());
			}
			// SAFETY: 取得した DLL はロード済みで、関数名は末尾 NUL 付きの固定文字列。
			let addr = unsafe { GetProcAddress(module, c"MFPCreateMediaPlayer".as_ptr().cast()) };
			// 関数を利用できなければ通知も発生しないため、ここで DLL を解放できる。
			let Some(addr) = addr else {
				let error = Error::from_thread();
				// SAFETY: この初期化で得た一参照だけを返す。
				unsafe { FreeLibrary(module) };
				return Err(error);
			};
			// SAFETY: 取得した関数の ABI は mfplay.h の宣言に一致し、モジュールも保持する。
			Ok(unsafe {
				mem::transmute::<unsafe extern "system" fn() -> isize, CreatePlayer>(addr)
			})
		})
		.clone()
}

/// 一つの再生要求に専属する通知先です。画面やプレーヤーへの参照を保持しません。
///
/// MFPlay の作業スレッドと UI が共有します。設定完了と終了の境界は Release と Acquire で
/// 公開し、単独で読み書きする終端状態と失敗コードには Relaxed を使用します。
#[windows_core::implement(mf::IMFPMediaPlayerCallback)]
#[derive(Default)]
struct Events {
	/// 破棄開始後に遅れて届いた通知を無視します。
	closed: AtomicBool,
	/// プレーヤーに再生項目が設定された後だけ真です。
	loaded: AtomicBool,
	/// 音声出力がないため映像だけを選んだ場合に真です。
	silent: AtomicBool,
	/// 終端に達してから再生または位置指定を受け付けるまで真です。
	ended: AtomicBool,
	/// 最初の非同期エラーの HRESULT。正常時はゼロです。
	failure: AtomicI32,
}

impl mf::IMFPMediaPlayerCallback_Impl for Events_Impl {
	//------------------------------------------------------------------------------
	/** 通知中だけイベントを借り、失敗や panic は同じ要求のポーリングで回収できるようにします。 */
	//------------------------------------------------------------------------------
	#[allow(
		non_snake_case,
		reason = "Windows の COM インターフェイスのメソッド名に合わせる"
	)]
	fn OnMediaPlayerEvent(&self, header: *const mf::MFP_EVENT_HEADER) {
		// Shutdown 中の再入でも新たな項目を設定しない。
		if self.closed.load(Acquire) {
			return;
		}
		// SAFETY: MFPlay が通知中保持するイベントを同じ呼び出し内でのみ参照する。
		let result = std::panic::catch_unwind(|| unsafe { self.receive(header) });
		// 後続の失敗で原因を置き換えない。既に記録されていれば書き込む必要はない。
		if let Err(error) = result.unwrap_or(Err(E_FAIL)) {
			let _ = self.failure.compare_exchange(0, error.0, Relaxed, Relaxed);
		}
	}
}

#[expect(
	clippy::tabs_in_doc_comments,
	reason = "規約第8章のブロック形式の関数契約に rustfmt がタブを挿入するため"
)]
impl Events {
	//------------------------------------------------------------------------------
	/**
	 * 非同期作成された項目を通知元のプレーヤーだけに設定し、成功時は次の通知を待ちます。
	 * 通知の異常または設定失敗では HRESULT を返し、再生を開始しません。
	 *
	 * # Safety
	 *
	 * header は NULL または通知種別に対応した MFPlay イベントの先頭を指し、
	 * 含まれる COM 参照を含めて呼び出し中有効である必要があります。
	 */
	//------------------------------------------------------------------------------
	unsafe fn receive(&self, header: *const mf::MFP_EVENT_HEADER) -> Result<(), HRESULT> {
		// SAFETY: 非 NULL なら通知中の有効なヘッダを共有借用する。
		let event = unsafe { header.as_ref() }.ok_or(E_POINTER)?;
		// 失敗した作成通知には項目が含まれないため、種別固有の領域に先立って調べる。
		if event.hrEvent.is_err() {
			return Err(event.hrEvent);
		}
		// 画面側は次のタイマーで設定完了・終端・失敗を読み取る。
		match event.eEventType {
			mf::MFP_EVENT_TYPE_MEDIAITEM_CREATED => {
				// SAFETY: この通知種別では先頭がヘッダの MFP_MEDIAITEM_CREATED_EVENT になる。
				let created = unsafe { &*header.cast::<mf::MFP_MEDIAITEM_CREATED_EVENT>() };
				let player = event.pMediaPlayer.as_ref().ok_or(E_POINTER)?;
				let item = created.pMediaItem.as_ref().ok_or(E_POINTER)?;
				let silent = select_streams(item).map_err(|error| error.code())?;
				self.silent.store(silent, Release);
				// 音声出力を照会している間に閉じられた項目を再設定しない。
				if self.closed.load(Acquire) {
					return Ok(());
				}
				// SAFETY: 同じ通知の有効な COM 参照を借り、設定に必要な参照は MFPlay が取得する。
				unsafe { player.SetMediaItem(item) }.map_err(|error| error.code())?;
			}
			mf::MFP_EVENT_TYPE_MEDIAITEM_SET => self.loaded.store(true, Release),
			mf::MFP_EVENT_TYPE_PLAYBACK_ENDED => self.ended.store(true, Relaxed),
			mf::MFP_EVENT_TYPE_PLAY | mf::MFP_EVENT_TYPE_POSITION_SET => {
				self.ended.store(false, Relaxed)
			}
			mf::MFP_EVENT_TYPE_ERROR => return Err(E_FAIL),
			_ => {}
		}
		Ok(())
	}
}

//------------------------------------------------------------------------------
/**
 * MFPlay の作業スレッドで再生前の項目を借り、既定の音声出力がなければ映像だけを選択します。
 *
 * # Returns
 *
 * 音声を外して映像だけを再生するときに真、初期の選択を維持するときに偽を返します。
 *
 * # Errors
 *
 * 音声しかない項目で出力先がなければ MF_E_NO_AUDIO_PLAYBACK_DEVICE を返します。
 * 照会・変更失敗時もこの項目は再生に使いません。システムの出力設定は変更しません。
 */
//------------------------------------------------------------------------------
fn select_streams(item: &mf::IMFPMediaItem) -> windows_core::Result<bool> {
	let mut audio = BOOL::default();
	// SAFETY: 作成完了通知の項目を借り、音声の選択状態の出力先を貸す。
	unsafe { item.HasAudio(None, Some(&mut audio)) }?;
	// 音声を含まない映像では機器の照会を省く。
	if !audio.as_bool() {
		return Ok(false);
	}
	// SAFETY: COM 初期化済みの作業スレッドで既定の再生機器だけを照会し、同じスレッドで解放する。
	let devices: Audio::IMMDeviceEnumerator =
		unsafe { CoCreateInstance(&Audio::MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }?;
	// SAFETY: 同じ COM アパートメントで利用し、取得した機器を保持しない。
	let output = unsafe { devices.GetDefaultAudioEndpoint(Audio::eRender, Audio::eMultimedia) };
	// 既定の再生機器が存在しないと Windows が明示した場合だけ、音声の選択を変更する。
	match output {
		Ok(_) => return Ok(false),
		Err(error) if error.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0) => {}
		Err(error) => return Err(error),
	}

	let mut video = BOOL::default();
	// SAFETY: 同じ項目の映像の選択状態だけをローカル変数に受け取る。
	unsafe { item.HasVideo(None, Some(&mut video)) }?;
	// 映像がなければ利用者に再生機器の接続を促す。
	if !video.as_bool() {
		return Err(mf::MF_E_NO_AUDIO_PLAYBACK_DEVICE.into());
	}
	// SAFETY: まだプレーヤーに設定していない項目のストリーム数を確認する。
	let count = unsafe { item.GetNumberOfStreams() }?;
	// ファイルごとに音声と映像の順序が異なるので、選択中の全ストリームの種類を調べる。
	for index in 0..count {
		// SAFETY: 同じ項目から取得した範囲内の番号だけを使う。
		if !unsafe { item.GetStreamSelection(index) }?.as_bool() {
			continue;
		}
		// SAFETY: 有効な番号と標準の属性キーを渡し、返された値の生存中に GUID に変換する。
		let kind = unsafe {
			let value = item.GetStreamAttribute(index, &mf::MF_MT_MAJOR_TYPE)?;
			PropVariantToGUID(&value)?
		};
		// 映像などの選択を維持し、音声だけを無効にする。
		if kind == mf::MFMediaType_Audio {
			// SAFETY: 種類を確認した同じ番号を、再生開始前の項目に指定する。
			unsafe { item.SetStreamSelection(index, false) }?;
		}
	}
	Ok(true)
}

/// 再生画面に渡す一時点の状態です。時間の単位はミリ秒です。
#[derive(Clone, Copy, Default)]
pub(super) struct Snapshot {
	/// 読み込みを終えて再生操作ができます。
	pub(super) ready: bool,
	/// 実際の再生が進行中です。
	pub(super) playing: bool,
	/// 最後まで再生しました。
	pub(super) ended: bool,
	/// 先頭からの再生位置です。
	pub(super) position: u64,
	/// 全体の長さです。不明ならゼロです。
	pub(super) duration: u64,
	/// 表示対象の映像ストリームがあります。
	pub(super) video: bool,
	/// 既定の音声出力がないため音声トラックを外し、映像だけを再生しています。
	pub(super) silent: bool,
}

/// COM 初期化済みの UI スレッドが作成・操作し、映像枠を破棄する前に解放します。
pub(super) struct Engine {
	/// このファイル専用の再生オブジェクトです。
	player: mf::IMFPMediaPlayer,
	/// MFPlay と参照を共有し、遅れた通知も同じ要求の中で処理します。
	events: ComObject<Events>,
	/// 直前の正常な再生位置と、読み込み時に確認した項目の情報です。
	state: Snapshot,
	/// 音量を適用できる音声ストリームが選ばれています。
	audio: bool,
	/// 読み込み中に受け付けた音量を百分率で保持します。
	volume: u32,
}

#[expect(
	clippy::tabs_in_doc_comments,
	reason = "規約第8章のブロック形式の関数契約に rustfmt がタブを挿入するため"
)]
impl Engine {
	//------------------------------------------------------------------------------
	/**
	 * COM 初期化済みの UI スレッドで path の非同期読み込みを開始します。
	 * 映像用の子画面 canvas は呼び出し側が所有し、再生中は維持します。
	 *
	 * # Returns
	 *
	 * 要求を受理したプレーヤーを返します。完了後の自動再生は poll で行います。
	 *
	 * # Errors
	 *
	 * 絶対パスの検証、DLL の取得、生成または要求に失敗すると取得済みの COM 参照を解放します。
	 */
	//------------------------------------------------------------------------------
	pub(super) fn open(canvas: HWND, path: &Path) -> io::Result<Self> {
		let mut wide: Vec<_> = path.as_os_str().encode_wide().collect();
		// URL や NUL で途切れる別のパスを開かない。
		if !path.is_absolute() || wide.contains(&0) {
			return Err(io::ErrorKind::InvalidInput.into());
		}
		wide.push(0);
		let create = factory()?;
		let events = ComObject::new(Events::default());
		let callback = events.as_interface::<mf::IMFPMediaPlayerCallback>();
		let mut raw = ptr::null_mut();
		// SAFETY: 初期化済みの UI スレッドから有効な通知先と出力先を貸す。
		// URL なし・再生開始なしで生成し、ファイルの読み込みは別途非同期で要求する。
		unsafe {
			create(
				PCWSTR::null(),
				false.into(),
				mf::MFP_OPTION_FREE_THREADED_CALLBACK,
				callback.as_raw(),
				canvas,
				&mut raw,
			)
			.ok()?;
		}
		// 無効な COM ポインターから所有値を作らない。
		if raw.is_null() {
			return Err(io::ErrorKind::InvalidData.into());
		}
		let engine = Self {
			// SAFETY: 生成成功時の IMFPMediaPlayer 一参照を引き取り、Drop 後に一度だけ解放する。
			player: unsafe { mf::IMFPMediaPlayer::from_raw(raw) },
			events,
			state: Snapshot::default(),
			audio: false,
			volume: 100,
		};
		// SAFETY: 終端付きパスは要求中有効。非同期指定のため出力先は NULL で項目は通知で受け取る。
		unsafe {
			engine
				.player
				.CreateMediaItemFromURL(PCWSTR(wide.as_ptr()), false, 0, None)
		}?;
		Ok(engine)
	}

	//------------------------------------------------------------------------------
	/**
	 * 読み込み完了後、一度だけ映像・音声の選択を調べて現在の音量で再生を開始します。
	 * 総時間が不明なら位置指定を無効にして再生し、その他の設定失敗時は準備中のまま返します。
	 */
	//------------------------------------------------------------------------------
	fn start(&mut self) -> io::Result<()> {
		let (mut video, mut audio) = (BOOL::default(), BOOL::default());
		// SAFETY: 項目設定完了後の同じプレーヤーから参照を取得し、選択状態の出力先だけを貸す。
		unsafe {
			let item = self.player.GetMediaItem()?;
			item.HasVideo(None, Some(&mut video))?;
			item.HasAudio(None, Some(&mut audio))?;
		}
		self.audio = audio.as_bool();
		self.volume(self.volume)?;
		// SAFETY: 設定済みの項目について標準時刻単位を指定し、独立した値を受け取る。
		let duration = unsafe { self.player.GetDuration(&mf::MFP_POSITIONTYPE_100NS) };
		self.state.duration = duration
			.and_then(|value| u64::try_from(&value))
			.unwrap_or(0)
			/ TICKS_PER_MS;
		self.state.video = video.as_bool();
		self.state.silent = self.events.silent.load(Acquire);
		self.play()?;
		self.state.ready = true;
		Ok(())
	}

	//------------------------------------------------------------------------------
	/**
	 * UI タイマーから再生状態を待機せずに取得します。準備中は ready が偽です。
	 * 非同期失敗または再生制御の失敗はエラーで返し、呼び出し側がプレーヤーを破棄します。
	 */
	//------------------------------------------------------------------------------
	pub(super) fn poll(&mut self) -> io::Result<Snapshot> {
		let result = HRESULT(self.events.failure.load(Relaxed));
		// 音声出力を接続すれば再生できる場合は、壊れたファイルと区別して知らせる。
		if result == mf::MF_E_NO_AUDIO_PLAYBACK_DEVICE {
			return Err(io::Error::new(
				io::ErrorKind::NotConnected,
				Error::from_hresult(result),
			));
		}
		result.ok()?;
		// 項目を設定する前に再生位置などを問い合わせない。
		if !self.events.loaded.load(Acquire) {
			return Ok(self.state);
		}
		// 読み込み中に指定された音量を自動再生に先立って反映する。
		if !self.state.ready {
			self.start()?;
		}
		self.state.ended = self.events.ended.load(Relaxed);
		// SAFETY: UI スレッドで生存中のプレーヤーの現在状態を値で受け取る。
		let state = unsafe { self.player.GetState() }?;
		self.state.playing = state == mf::MFP_MEDIAPLAYER_STATE_PLAYING && !self.state.ended;
		// 再生終了時に MFPlay 内部の位置が先頭に戻っても、画面には終端を表示する。
		if self.state.ended && self.state.duration > 0 {
			self.state.position = self.state.duration;
		// 再生中と一時停止中は実際の位置を取得する
		} else if self.state.playing || state == mf::MFP_MEDIAPLAYER_STATE_PAUSED {
			// SAFETY: 現在の項目の再生時刻を標準の 100 ナノ秒単位で受け取る。
			let position = unsafe { self.player.GetPosition(&mf::MFP_POSITIONTYPE_100NS) }?;
			self.state.position = u64::try_from(&position)? / TICKS_PER_MS;
		}
		Ok(self.state)
	}

	//------------------------------------------------------------------------------
	/**
	 * 再生を開始・再開します。終端での再生は先頭から開始します。
	 * 要求に失敗するとエラーを返し、受理済みの位置変更は維持します。
	 */
	//------------------------------------------------------------------------------
	pub(super) fn play(&mut self) -> io::Result<()> {
		// 最後まで再生した項目は改めて先頭から再生する。
		if self.events.ended.load(Relaxed) {
			self.seek(0)?;
		}
		// SAFETY: 項目を設定した同じ UI スレッドで要求する。完了は通知で確認する。
		unsafe { self.player.Play() }?;
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 再生中だけ一時停止を要求します。停止中と終端では成功とし、失敗時は位置を変更しません。 */
	//------------------------------------------------------------------------------
	pub(super) fn pause(&mut self) -> io::Result<()> {
		// SAFETY: この画面で所有するプレーヤーにだけ状態を問い合わせる。
		let state = unsafe { self.player.GetState() }?;
		// 停止や終端からさらに一時停止を要求すると失敗するため、再生中に限る。
		if state == mf::MFP_MEDIAPLAYER_STATE_PLAYING && !self.events.ended.load(Relaxed) {
			// SAFETY: 生存中の再生オブジェクトに非同期の一時停止を要求する。
			unsafe { self.player.Pause() }?;
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 先頭から ms ミリ秒の位置へ移動を要求します。変換・要求に失敗した場合は表示位置を保持します。 */
	//------------------------------------------------------------------------------
	pub(super) fn seek(&mut self, ms: u64) -> io::Result<()> {
		let ticks = ms
			.checked_mul(TICKS_PER_MS)
			.and_then(|n| i64::try_from(n).ok())
			.ok_or(io::ErrorKind::InvalidInput)?;
		let position = PROPVARIANT::from(ticks);
		// SAFETY: 標準単位に対応する VT_I8 の値を要求中だけ貸す。
		unsafe {
			self.player
				.SetPosition(&mf::MFP_POSITIONTYPE_100NS, &position)
		}?;
		self.events.ended.store(false, Relaxed);
		self.state.position = ms;
		Ok(())
	}

	//------------------------------------------------------------------------------
	/**
	 * 音量を 0～100 パーセントに収めます。準備中や音声なしの場合は希望値だけを保持し、
	 * 設定に失敗した場合は保持値を変更せずにエラーを返します。
	 */
	//------------------------------------------------------------------------------
	pub(super) fn volume(&mut self, value: u32) -> io::Result<()> {
		let value = value.min(100);
		// 音声ストリームのない動画にも同じ画面を利用できるようにする。
		if self.audio {
			// SAFETY: 音声を選択したプレーヤーに 0～1 の範囲の実数を渡す。
			unsafe { self.player.SetVolume(value as f32 / 100.0) }?;
		}
		self.volume = value;
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 映像枠の BeginPaint と EndPaint の間に最新フレームの再描画を依頼します。 */
	//------------------------------------------------------------------------------
	pub(super) fn repaint(&self) {
		// 準備中や音声のみの項目では映像の描画先がない。
		if self.state.video {
			// 一時的に描画できなくても次の描画で回復でき、再生失敗は別途通知される。
			// SAFETY: UI スレッドで映像用の子画面が有効な間に限り要求する。
			let _ = unsafe { self.player.UpdateVideo() };
		}
	}
}

impl Drop for Engine {
	//------------------------------------------------------------------------------
	/** UI スレッドでこの要求を失効させ、子画面の破棄前にプレーヤーを終了します。 */
	//------------------------------------------------------------------------------
	fn drop(&mut self) {
		self.events.closed.store(true, Release);
		// 終了済みでも COM 参照の解放は可能で、画面破棄時に再生をやり直す必要はない。
		// SAFETY: 唯一の所有者として子画面と通知先を保持したまま一度だけ終了する。
		let _ = unsafe { self.player.Shutdown() };
	}
}

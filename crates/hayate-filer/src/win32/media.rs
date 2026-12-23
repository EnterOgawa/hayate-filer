//------------------------------------------------------------------------------
/*!
 * - ファイル: media.rs
 * - 概要: 一覧で開いた動画・音声をファイラーと並行して再生します。
 * - バージョン: 01.01.01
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

use super::{Screen, frame, keys, wide};
use crate::language::Labels;
use std::{cell::RefCell, io, path::Path, rc::Rc};
use windows_sys::Win32::{
	Foundation::HWND,
	Graphics::Gdi as gdi,
	UI::{Controls as cc, Input::KeyboardAndMouse as kb, WindowsAndMessaging as wm},
};

mod engine;
mod icons;
mod layout;
use engine::Engine;
use layout::Window;

const PLAY: usize = 1941;
const STOP: usize = 1942;
const SEEK: usize = 1943;
const VOLUME: usize = 1944;
const STATUS: usize = 1945;
const MUTE: usize = 1946;
const FULL: usize = 1947;
const CLOSE: usize = 2;
const POLL: usize = 1950;
const SLIDER: u32 = wm::WM_APP + 196;
const RANGE: u64 = 10000;

//------------------------------------------------------------------------------
/** 映像枠の初期サイズを決めます。実際の再生可否は Windows のデコーダーが判定します。 */
//------------------------------------------------------------------------------
fn video(path: &Path) -> bool {
	path.extension().is_some_and(|ext| {
		[
			"mp4", "m4v", "mov", "avi", "wmv", "mkv", "webm", "mpg", "mpeg", "ts", "m2ts", "mts",
			"3gp", "asf",
		]
		.iter()
		.any(|s| ext.eq_ignore_ascii_case(s))
	})
}

//------------------------------------------------------------------------------
/** ファイルを開かずに専用プレーヤーの対象を判定します。 */
//------------------------------------------------------------------------------
pub(super) fn supports(path: &Path) -> bool {
	video(path)
		|| path.extension().is_some_and(|ext| {
			[
				"mp3", "wav", "wave", "m4a", "aac", "wma", "flac", "ogg", "opus", "aif", "aiff",
			]
			.iter()
			.any(|s| ext.eq_ignore_ascii_case(s))
		})
}

/// 画面の所有スレッドだけで使い、映像枠を破棄する前にエンジンを解放します。
pub(super) struct Player {
	/// 描画時に限り映像枠も一時参照するプレーヤーです。
	engine: Option<Rc<RefCell<Engine>>>,
	/// 画面と操作部の所有者です。
	window: Window,
	/// 選択時の表示言語です。
	t: &'static Labels,
	/// 操作可能になったかどうかです。
	ready: bool,
	/// 再生中のときに一時停止ボタンを表示します。
	playing: bool,
	/// 現在位置をミリ秒で保持します。
	position: u64,
	/// 総時間をミリ秒で保持します。未確定ならゼロです。
	duration: u64,
	/// 消音解除時に復元する音量です。
	volume: u32,
	/// 消音中だけ真です。
	muted: bool,
	/// シークつまみを操作中は位置の自動更新を保留します。
	dragging: bool,
	/// 直前に表示した秒数と総秒数です。
	clock: Option<(u64, u64)>,
}

//------------------------------------------------------------------------------
/**
 * 選択時の絶対パスだけを再生します。以前の再生を止めてから新しい画面を開きます。
 * 読み込み失敗時は画面内に案内し、一覧と元ファイルを変更しません。
 */
//------------------------------------------------------------------------------
pub(super) fn open(ui: &mut Screen, path: &Path) -> io::Result<()> {
	let volume = ui.media.as_ref().map_or(70, |p| p.volume);
	let muted = ui.media.as_ref().is_some_and(|p| p.muted);
	ui.media = None;
	let t = ui.layout.language.labels();
	let window = Window::create(ui, path, video(path))?;
	let mut player = Player {
		window,
		t,
		engine: None,
		ready: false,
		playing: false,
		position: 0,
		duration: 0,
		volume,
		muted,
		dragging: false,
		clock: None,
	};
	player.window.enable(false);
	player.window.show();
	match Engine::open(player.window.canvas, path) {
		Ok(engine) => {
			let engine = Rc::new(RefCell::new(engine));
			layout::attach(player.window.canvas, &engine);
			player.engine = Some(engine);
			// 出力設定に失敗した状態で再生を続けない
			if let Err(error) = player.update_volume() {
				player.fail(error);
			}
		}
		Err(error) => player.fail(error),
	}
	ui.media = Some(player);
	Ok(())
}

//------------------------------------------------------------------------------
/** プレーヤー宛ての入力だけを消費します。閉じた後もファイラーのメッセージ処理を続けます。 */
//------------------------------------------------------------------------------
pub(super) fn input(slot: &mut Option<Player>, msg: &wm::MSG) -> bool {
	// 再生画面がなければ通常の入力処理に任せる
	let Some(player) = slot else { return false };
	let owner = player.window.owner;
	// SAFETY: UI スレッドで所有する親子関係だけを確認する。
	if msg.hwnd != owner && unsafe { wm::IsChild(owner, msg.hwnd) } == 0 {
		return false;
	}
	match player.process(msg) {
		Ok(false) => *slot = None,
		Ok(true) => {}
		Err(error) => player.fail(error),
	}
	true
}

//------------------------------------------------------------------------------
/** 位置を 0 から上限までの別単位に丸め、長い映像でも積があふれないようにします。 */
//------------------------------------------------------------------------------
fn scale(value: u64, from: u64, to: u64) -> u64 {
	// 総時間が未確定の間は先頭位置を返す
	if from == 0 {
		return 0;
	}
	((u128::from(value.min(from)) * u128::from(to) + u128::from(from / 2)) / u128::from(from))
		as u64
}

//------------------------------------------------------------------------------
/** 24 時間を超える音源にも対応する経過時間を表示します。 */
//------------------------------------------------------------------------------
fn time(seconds: u64) -> String {
	format!(
		"{:02}:{:02}:{:02}",
		seconds / 3600,
		seconds / 60 % 60,
		seconds % 60
	)
}

//------------------------------------------------------------------------------
/** 同じスレッドが所有する操作部のラベルを置き換えます。 */
//------------------------------------------------------------------------------
fn label(handle: HWND, text: &str) {
	// SAFETY: 終端付きテキストは同期呼び出し中有効。
	unsafe {
		wm::SetWindowTextW(handle, wide(text).as_ptr());
	}
}

//------------------------------------------------------------------------------
/** つまみを指定値に移動します。プログラムによる変更では操作通知を発生させません。 */
//------------------------------------------------------------------------------
fn slider(handle: HWND, value: u64) {
	// SAFETY: 所有中のトラックバーへ範囲内の整数を渡す。
	unsafe {
		wm::SendMessageW(handle, cc::TBM_SETPOS, 1, value as isize);
	}
}

impl Player {
	//------------------------------------------------------------------------------
	/** 失敗時は停止し、閉じる操作とファイラーを使用可能なままにします。 */
	//------------------------------------------------------------------------------
	fn fail(&mut self, error: io::Error) {
		self.engine = None;
		self.ready = false;
		self.window.enable(false);
		label(
			self.window.status,
			// 出力先がない環境には接続方法を案内する
			if error.kind() == io::ErrorKind::NotConnected {
				self.t.media_no_device
			} else {
				self.t.media_error
			},
		);
	}

	//------------------------------------------------------------------------------
	/** 表示済みの秒数が変化したときだけ時刻欄を更新します。 */
	//------------------------------------------------------------------------------
	fn show_time(&mut self, position: u64) {
		let key = (position / 1000, self.duration / 1000);
		// 秒単位の表示が変わるときだけ時刻欄を書き換える
		if self.clock != Some(key) {
			label(
				self.window.time,
				&format!("{} / {}", time(key.0), time(key.1)),
			);
			self.clock = Some(key);
		}
	}

	//------------------------------------------------------------------------------
	/** 状態通知を回収します。読み込み完了まで再生操作は無効にします。 */
	//------------------------------------------------------------------------------
	fn poll(&mut self) -> io::Result<()> {
		// 初期化失敗後に再生状態を照会しない
		let Some(engine) = &self.engine else {
			return Ok(());
		};
		let snapshot = engine.borrow_mut().poll()?;
		// 読込完了前は操作ボタンを有効にしない
		if !snapshot.ready {
			return Ok(());
		}
		// 初めて操作可能になった時点で表示領域を確定する
		if !self.ready {
			self.ready = true;
			self.window.enable(true);
			self.window.video(snapshot.video)?;
			label(
				self.window.status,
				// 音声を外して再生した場合は理由を示す
				if snapshot.silent {
					self.t.media_silent
				// 動画だけに全画面キーを案内する
				} else if snapshot.video {
					self.t.media_video_hint
				} else {
					self.t.media_hint
				},
			);
			// SAFETY: 映像枠は表示中で、描画は所有スレッドに任せる。
			unsafe {
				gdi::InvalidateRect(self.window.canvas, std::ptr::null(), 0);
			}
		}
		let playing = snapshot.playing && !snapshot.ended;
		// 再生状態が切り替わったときだけボタンを更新する
		if self.playing != playing {
			self.playing = playing;
			self.window.icons.update(
				self.window.play,
				playing,
				// ボタンには現在の状態から実行できる操作を示す
				if playing {
					self.t.media_pause
				} else {
					self.t.media_play
				},
			);
		}
		// 総時間が判明したらシークの可否を再判定する
		if self.duration != snapshot.duration {
			self.duration = snapshot.duration;
			// SAFETY: 総時間を取得できた場合のみ位置指定を許可する。
			unsafe {
				kb::EnableWindow(self.window.seek, (self.duration != 0).into());
			}
		}
		// 再生終了時にはつまみを終端で止める
		self.position = if snapshot.ended && self.duration > 0 {
			self.duration
		} else {
			snapshot.position
		};
		// ドラッグしているつまみを定期更新で引き戻さない
		if !self.dragging {
			slider(self.window.seek, scale(self.position, self.duration, RANGE));
			self.show_time(self.position);
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 消音時も復元用音量を保持し、再生開始前にも音量を設定します。 */
	//------------------------------------------------------------------------------
	fn update_volume(&mut self) -> io::Result<()> {
		// 消音中も復帰用の音量は書き換えない
		let value = if self.muted { 0 } else { self.volume };
		// 再生機を保持していれば実際の出力にも反映する
		if let Some(engine) = &self.engine {
			engine.borrow_mut().volume(value)?;
		}
		slider(self.window.volume, u64::from(value));
		self.window.icons.update(
			self.window.mute,
			self.muted,
			// 消音中は音を戻す操作を案内する
			if self.muted {
				self.t.media_sound
			} else {
				self.t.media_mute
			},
		);
		label(self.window.level, &format!("{value}%"));
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** キーとボタンで同じ再生処理を使います。停止後は先頭から再開できます。 */
	//------------------------------------------------------------------------------
	fn command(&mut self, id: usize) -> io::Result<()> {
		// 再生機がなければ操作要求を捨てる
		let Some(engine) = &self.engine else {
			return Ok(());
		};
		// 準備前の操作で再生状態を変えない
		if !self.ready {
			return Ok(());
		}
		match id {
			PLAY if self.playing => engine.borrow_mut().pause()?,
			PLAY => engine.borrow_mut().play()?,
			STOP => {
				let mut e = engine.borrow_mut();
				e.pause()?;
				// 位置を指定できる場合は停止時に先頭へ戻す
				if self.duration > 0 {
					e.seek(0)?;
				}
			}
			MUTE => {
				self.muted = !self.muted;
				self.update_volume()?;
			}
			FULL => self.window.fullscreen(self.t)?,
			_ => {}
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** 操作中は予定時刻を表示し、指を離した位置で一度だけシークします。 */
	//------------------------------------------------------------------------------
	fn scroll(&mut self, id: usize, value: u64, tracking: bool) -> io::Result<()> {
		// 読込中のスライダー通知は適用しない
		if !self.ready {
			return Ok(());
		}
		// 音量の入力値を出力可能な範囲に抑える
		if id == VOLUME {
			self.volume = value.min(100) as u32;
			self.muted = false;
			self.update_volume()?;
		// 位置を求められるメディアだけでシークを受け付ける
		} else if id == SEEK && self.duration > 0 {
			self.dragging = tracking;
			let target = scale(value, RANGE, self.duration);
			self.show_time(target);
			// つまみを離したときだけデコーダーを移動する
			if !tracking && let Some(engine) = &self.engine {
				engine.borrow_mut().seek(target)?;
			}
		}
		Ok(())
	}

	//------------------------------------------------------------------------------
	/** プレーヤーのキー入力とタイマーを処理します。閉じる操作なら false を返します。 */
	//------------------------------------------------------------------------------
	fn process(&mut self, msg: &wm::MSG) -> io::Result<bool> {
		let w = &self.window;
		match msg.message {
			wm::WM_TIMER if msg.hwnd == w.owner && msg.wParam == POLL => self.poll()?,
			frame::COMMAND if msg.hwnd == w.owner => {
				// 閉じる要求を所有者に返して再生機を解放する
				if msg.wParam == CLOSE {
					return Ok(false);
				}
				self.command(msg.wParam)?;
			}
			SLIDER if msg.hwnd == w.owner => self.scroll(
				msg.wParam,
				(msg.lParam.unsigned_abs() as u64).saturating_sub(1),
				msg.lParam < 0,
			)?,
			wm::WM_KEYDOWN => {
				let key = keys::pressed(msg.wParam);
				// Esc は全画面の解除を優先する
				if key.code == kb::VK_ESCAPE {
					// 通常表示ではプレーヤー自体を閉じる
					if !w.is_full() {
						return Ok(false);
					}
					self.window.fullscreen(self.t)?;
				// 修飾キー付き操作を再生キーとして消費しない
				} else if !key.ctrl && !key.alt {
					let once = msg.lParam & (1 << 30) == 0;
					match key.code {
						kb::VK_SPACE | kb::VK_F11 | kb::VK_M => {
							// 長押しで再生や消音の切り替えを繰り返さない
							if once {
								self.command(match key.code {
									kb::VK_M => MUTE,
									kb::VK_F11 => FULL,
									_ => PLAY,
								})?;
							}
						}
						kb::VK_UP | kb::VK_DOWN if self.ready => {
							// 音量は上下キーで五段階ずつ動かす
							let next = if key.code == kb::VK_UP {
								self.volume + 5
							} else {
								self.volume.saturating_sub(5)
							};
							self.scroll(VOLUME, next.into(), false)?;
						}
						kb::VK_LEFT | kb::VK_RIGHT if self.duration > 0 => {
							// 後退時は先頭より前に移動させない
							let target = if key.code == kb::VK_LEFT {
								self.position.saturating_sub(5000)
							} else {
								self.position.saturating_add(5000).min(self.duration)
							};
							// 有効な再生機にだけ移動を要求する
							if let Some(engine) = &self.engine {
								engine.borrow_mut().seek(target)?;
							}
						}
						_ => dispatch(w.owner, msg),
					}
				} else {
					dispatch(w.owner, msg);
				}
			}
			_ => dispatch(w.owner, msg),
		}
		Ok(true)
	}
}

//------------------------------------------------------------------------------
/** プレーヤーのコントロールへ通常の入力を同期配送します。 */
//------------------------------------------------------------------------------
fn dispatch(owner: HWND, msg: &wm::MSG) {
	// SAFETY: この UI スレッドのループが受け取った本人または子への通知だけを渡す。
	unsafe {
		// 標準のダイアログ移動を優先して残りを配送する
		if wm::IsDialogMessageW(owner, msg) == 0 {
			wm::TranslateMessage(msg);
			wm::DispatchMessageW(msg);
		}
	}
}

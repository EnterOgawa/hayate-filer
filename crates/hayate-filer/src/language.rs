//------------------------------------------------------------------------------
/*!
 * - ファイル: language.rs
 * - 概要: 組み込まれた翻訳と言語コードを対応付けます
 * - バージョン: 02.05.00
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
 *
 * 備考: Windows 版の基本表示用。
 */
//------------------------------------------------------------------------------

/// 表示に必要なすべての項目です。翻訳の欠落はビルド時に検出します
pub(crate) struct Labels {
	/// 「リモート接続(&F)」の表示に使用します
	pub(crate) menu_remote: &'static str,
	/// 「ツール(&T)」の表示に使用します
	pub(crate) menu_tools: &'static str,
	/// 「バスケットに追加」の表示に使用します
	pub(crate) tool_add: &'static str,
	/// 「戻る」の表示に使用します
	pub(crate) tool_back: &'static str,
	/// 「進む」の表示に使用します
	pub(crate) tool_forward: &'static str,
	/// 「対象の操作がありません。」の表示に使用します
	pub(crate) tool_empty: &'static str,
	/// 「転送画面で接続先を確認後、もう一度 FTP 送信を押してください。」の表示に使用します
	pub(crate) tool_connect: &'static str,
	/// 「ファイルバスケットから送信」の表示に使用します
	pub(crate) tool_send: &'static str,
	/// 「{count} 件を送信しますか？」の表示に使用します
	pub(crate) tool_confirm: &'static str,
	/// 「送信の進み具合と結果は転送画面で確認できます。」の表示に使用します
	pub(crate) tool_progress: &'static str,
	/// 「SSH ターミナルを開く」の表示に使用します
	pub(crate) tool_open_ssh: &'static str,
	/// 「SSH ターミナルを開きました。」の表示に使用します
	pub(crate) tool_opened: &'static str,
	/// 「SSH ターミナルを開けません。サーバーのシェル利用権限を確認してください。」の表示に使用します
	pub(crate) tool_no_shell: &'static str,
	/// 「同じ送信名が複数あります。」の表示に使用します
	pub(crate) tool_duplicate: &'static str,
	/// 「通常ファイルを指定してください。」の表示に使用します
	pub(crate) tool_regular: &'static str,
	/// 「操作元のフォルダーが変わっています。」の表示に使用します
	pub(crate) tool_source_changed: &'static str,
	/// 「移動先のフォルダーが変わっています。」の表示に使用します
	pub(crate) tool_target_changed: &'static str,
	/// 「対象の名前、種類または実体が変わっています。」の表示に使用します
	pub(crate) tool_item_changed: &'static str,
	/// 「ファイルバスケット」の表示に使用します
	pub(crate) basket_title: &'static str,
	/// 「ドロップ または 一覧で Shift＋→ で追加」の表示に使用します
	pub(crate) basket_hint: &'static str,
	/// 「ZIP 作成」の表示に使用します
	pub(crate) basket_zip: &'static str,
	/// 「FTP 送信」の表示に使用します
	pub(crate) basket_ftp: &'static str,
	/// 「全 {count} 件」の表示に使用します
	pub(crate) basket_count: &'static str,
	/// 「操作は全件が対象です。Del は選択した登録だけを外します。」の表示に使用します
	pub(crate) basket_scope: &'static str,
	/// 「主一覧で追加する項目を選択してください。」の表示に使用します
	pub(crate) basket_select: &'static str,
	/// 「選んだ項目はすでに登録されています。」の表示に使用します
	pub(crate) basket_duplicate: &'static str,
	/// 「登録を外す行を選んでください。」の表示に使用します
	pub(crate) basket_select_remove: &'static str,
	/// 「別のファイル操作が終わってから実行してください。」の表示に使用します
	pub(crate) basket_busy: &'static str,
	/// 「PDF ファイルを 2 件以上登録してください。」の表示に使用します
	pub(crate) basket_merge_select: &'static str,
	/// 「結合後の PDF は先頭の文書と同じ場所に保存します。」の表示に使用します
	pub(crate) basket_merge_output: &'static str,
	/// 「PDF の結合を開始できませんでした。」の表示に使用します
	pub(crate) basket_merge_failed: &'static str,
	/// 「ファイル操作を開始できませんでした。」の表示に使用します
	pub(crate) basket_start_failed: &'static str,
	/// 「ZIP は先頭の項目と同じ場所に保存します。」の表示に使用します
	pub(crate) basket_zip_output: &'static str,
	/// 「切り取り後、移動先で貼り付けてください。」の表示に使用します
	pub(crate) basket_cut_ready: &'static str,
	/// 「コピー後、コピー先で貼り付けてください。」の表示に使用します
	pub(crate) basket_copy_ready: &'static str,
	/// 「ドロップした項目を追加できませんでした。」の表示に使用します
	pub(crate) basket_drop_failed: &'static str,
	/// 「操作を完了できませんでした。登録内容を確認してください。」の表示に使用します
	pub(crate) basket_failed: &'static str,
	/// 「設定のインポート」の表示に使用します
	pub(crate) backup_import: &'static str,
	/// 「設定のエクスポート」の表示に使用します
	pub(crate) backup_export: &'static str,
	/// 「設定のエクスポート（FTP・SSHを含む）」の表示に使用します
	pub(crate) backup_secure_export: &'static str,
	/// 暗号化バックアップのパスワード入力欄に使用します
	pub(crate) backup_password: &'static str,
	/// バックアップのパスワードが空欄の場合の案内に使用します
	pub(crate) backup_password_required: &'static str,
	/// 「HayateFiler 設定」の表示に使用します
	pub(crate) backup_filter: &'static str,
	/// 「設定を処理中、または再起動待ちです。」の表示に使用します
	pub(crate) backup_busy: &'static str,
	/// 「設定を確認しています…」の表示に使用します
	pub(crate) backup_checking: &'static str,
	/// 「信頼できるバックアップですか？\n保存された設定を終了時に置き換え、次回起動から反映します。\nFTP 接続情報は変更しません。」の表示に使用します
	pub(crate) backup_confirm: &'static str,
	/// FTP・SSH の登録先と保存済みパスワードも置き換える場合の確認に使用します
	pub(crate) backup_secure_confirm: &'static str,
	/// 「設定を次回起動から反映します。」の表示に使用します
	pub(crate) backup_scheduled: &'static str,
	/// 「設定の取り込みを取り消しました。」の表示に使用します
	pub(crate) backup_cancelled: &'static str,
	/// 「設定を書き出しました。FTP 接続情報は含まれません。」の表示に使用します
	pub(crate) backup_exported: &'static str,
	/// FTP・SSH の登録先と保存済みパスワードを含むバックアップの保存完了を通知します
	pub(crate) backup_secure_exported: &'static str,
	/// 「設定を処理できませんでした。保存場所とファイルの内容を確認してください。」の表示に使用します
	pub(crate) backup_failed: &'static str,
	/// 暗号化バックアップを復元できなかった場合の案内に使用します
	pub(crate) backup_secure_failed: &'static str,
	/// 「ファイル操作履歴」の表示に使用します
	pub(crate) history_title: &'static str,
	/// 「移動」の表示に使用します
	pub(crate) history_move: &'static str,
	/// 「新規作成」の表示に使用します
	pub(crate) history_create: &'static str,
	/// 「圧縮」の表示に使用します
	pub(crate) history_compress: &'static str,
	/// 「PDF 出力」の表示に使用します
	pub(crate) history_pdf_output: &'static str,
	/// 「{name}（{count} 件）」の表示に使用します
	pub(crate) history_count: &'static str,
	/// 「移動を元に戻す(&U)」の表示に使用します
	pub(crate) history_undo_move: &'static str,
	/// 「名前の変更を元に戻す(&U)」の表示に使用します
	pub(crate) history_undo_rename: &'static str,
	/// 「元に戻す(&U)」の表示に使用します
	pub(crate) history_undo_menu: &'static str,
	/// 「このフォルダーで実行できる操作はありません。」の表示に使用します
	pub(crate) history_unavailable: &'static str,
	/// 「操作を元に戻しています…」の表示に使用します
	pub(crate) history_undo_busy: &'static str,
	/// 「操作をやり直しています…」の表示に使用します
	pub(crate) history_redo_busy: &'static str,
	/// 「操作結果を確認できません。フォルダーを確認してください。」の表示に使用します
	pub(crate) history_result_missing: &'static str,
	/// 「操作できませんでした。変更はありません。」の表示に使用します
	pub(crate) history_failed: &'static str,
	/// 「操作を元に戻しました。」の表示に使用します
	pub(crate) history_undo_done: &'static str,
	/// 「操作をやり直しました。」の表示に使用します
	pub(crate) history_redo_done: &'static str,
	/// 「この起動中の操作はありません。」の表示に使用します
	pub(crate) history_empty: &'static str,
	/// 「起動後の最新 {max} 操作を表示します。複数の項目を操作した場合は代表の 1 件を表示します。」の表示に使用します
	pub(crate) history_hint: &'static str,
	/// 「次のフォルダーで実行できます    {name}」の表示に使用します
	pub(crate) history_folder: &'static str,
	/// 「対象なし」の表示に使用します
	pub(crate) history_none: &'static str,
	/// 「履歴を表示できません。」の表示に使用します
	pub(crate) history_display_failed: &'static str,
	/// 「SSH ターミナル」の表示に使用します
	pub(crate) ssh_terminal: &'static str,
	/// 「保存済みを使用」の表示に使用します
	pub(crate) ssh_use_saved: &'static str,
	/// 「秘密鍵の選択」の表示に使用します
	pub(crate) ssh_choose_key: &'static str,
	/// 「登録ホストを読み込んでいます…」の表示に使用します
	pub(crate) ssh_profiles_loading: &'static str,
	/// 「登録ホストを読み込めません。手動で入力してください。」の表示に使用します
	pub(crate) ssh_profiles_error: &'static str,
	/// 「登録が変更されました。接続画面を開き直してください。」の表示に使用します
	pub(crate) ssh_profile_changed: &'static str,
	/// 「保存した認証情報を読み込めません。再入力してください。」の表示に使用します
	pub(crate) ssh_credentials_error: &'static str,
	/// 「保存済みの認証情報を使用します。今回だけ入力するにはチェックを外してください。」の表示に使用します
	pub(crate) ssh_saved_hint: &'static str,
	/// 「今回の接続に使う値を入力してください。保存済みの認証情報は変更しません。」の表示に使用します
	pub(crate) ssh_temporary: &'static str,
	/// 「ホストとユーザーを指定してください。秘密鍵を使う場合はパスフレーズを入力します。」の表示に使用します
	pub(crate) ssh_login_hint: &'static str,
	/// 「パスワードを入力してください。」の表示に使用します
	pub(crate) ssh_password_required: &'static str,
	/// 「接続先が変わりました。ホスト鍵を再確認してください。」の表示に使用します
	pub(crate) ssh_recheck_host: &'static str,
	/// 「SSH で接続しています…」の表示に使用します
	pub(crate) ssh_connecting: &'static str,
	/// 「認証またはシェルの起動が拒否されました。ユーザー・鍵・利用権限を確認してください。」の表示に使用します
	pub(crate) ssh_denied: &'static str,
	/// 「接続がタイムアウトしました。」の表示に使用します
	pub(crate) ssh_timeout: &'static str,
	/// 「SSH 接続に失敗しました。ホスト、ポート、秘密鍵、シェルの利用可否を確認してください。」の表示に使用します
	pub(crate) ssh_connect_failed: &'static str,
	/// 「SSH 接続画面を開けませんでした。」の表示に使用します
	pub(crate) ssh_dialog_failed: &'static str,
	/// 「入力内容を確認してください。接続を開始できませんでした。」の表示に使用します
	pub(crate) ssh_start_failed: &'static str,
	/// 「送信」の表示に使用します
	pub(crate) ssh_send: &'static str,
	/// 「上書き」の表示に使用します
	pub(crate) ssh_overwrite: &'static str,
	/// 「ログインホーム」の表示に使用します
	pub(crate) ssh_home: &'static str,
	/// 「作業フォルダ」の表示に使用します
	pub(crate) ssh_working_dir: &'static str,
	/// 「ドロップ送信先　{name}　　右クリック　選択時はコピー／未選択時は貼り付け　　青いフォルダをダブルクリックで移動」の表示に使用します
	pub(crate) ssh_drop_hint: &'static str,
	/// 「{count} 件を送信しますか？」の表示に使用します
	pub(crate) ssh_confirm_send: &'static str,
	/// 「送信中…」の表示に使用します
	pub(crate) ssh_sending: &'static str,
	/// 「送信済み {count} 件」の表示に使用します
	pub(crate) ssh_sent_count: &'static str,
	/// 「送信先を確認しています…」の表示に使用します
	pub(crate) ssh_checking: &'static str,
	/// 「送信処理を開始できませんでした。」の表示に使用します
	pub(crate) ssh_upload_failed: &'static str,
	/// 「転送処理が予期せず終了しました。」の表示に使用します
	pub(crate) ssh_upload_ended: &'static str,
	/// 「ファイル送信エラー」の表示に使用します
	pub(crate) ssh_send_error: &'static str,
	/// 「コピーできませんでした。もう一度右クリックしてください。」の表示に使用します
	pub(crate) ssh_copy_retry: &'static str,
	/// 「送信先のパスを確認できません。」の表示に使用します
	pub(crate) ssh_invalid_path: &'static str,
	/// 「SSH 接続が切断されました。」の表示に使用します
	pub(crate) ssh_disconnected: &'static str,
	/// 「サーバーで SFTP を利用できません。」の表示に使用します
	pub(crate) ssh_no_sftp: &'static str,
	/// 「送信先フォルダへのアクセス権限がありません。」の表示に使用します
	pub(crate) ssh_access_denied: &'static str,
	/// 「送信先フォルダへの書き込み権限がありません。」の表示に使用します
	pub(crate) ssh_write_denied: &'static str,
	/// 「送信先でファイル名を変更する権限がありません。」の表示に使用します
	pub(crate) ssh_rename_denied: &'static str,
	/// 「重複ファイル検索」の表示に使用します
	pub(crate) dup_title: &'static str,
	/// 「検索・容量分析」の表示に使用します
	pub(crate) dup_analysis_tab: &'static str,
	/// 「対象フォルダー」の表示に使用します
	pub(crate) dup_roots: &'static str,
	/// 「フォルダーを追加…」の表示に使用します
	pub(crate) dup_add_folder: &'static str,
	/// 「現在地を追加」の表示に使用します
	pub(crate) dup_add_current: &'static str,
	/// 「検索条件」の表示に使用します
	pub(crate) dup_query: &'static str,
	/// 「検索」の表示に使用します
	pub(crate) dup_search: &'static str,
	/// 「条件例　見積書 *.xlsx　　size:>1GB　　date:today　　ext:cpp;h　　folder:backup」の表示に使用します
	pub(crate) dup_examples: &'static str,
	/// 「開く」の表示に使用します
	pub(crate) dup_open: &'static str,
	/// 「場所を表示」の表示に使用します
	pub(crate) dup_location: &'static str,
	/// 「組」の表示に使用します
	pub(crate) dup_group: &'static str,
	/// 「サイズ（バイト）」の表示に使用します
	pub(crate) dup_bytes: &'static str,
	/// 「検索するフォルダーを追加」の表示に使用します
	pub(crate) dup_browse: &'static str,
	/// 「対象は 1 行に 1 フォルダーです。「検索」で現在の内容を調べます。」の表示に使用します
	pub(crate) dup_guide: &'static str,
	/// 「検索条件の文字を確認してください。」の表示に使用します
	pub(crate) dup_invalid_text: &'static str,
	/// 「検索の準備中です。」の表示に使用します
	pub(crate) dup_preparing: &'static str,
	/// 「重複を確認中　候補の読み取り {count} 回」の表示に使用します
	pub(crate) dup_checking: &'static str,
	/// 「条件を確認中　{count} 件」の表示に使用します
	pub(crate) dup_filtering: &'static str,
	/// 「フォルダーを検索中　{count} 件」の表示に使用します
	pub(crate) dup_scanning: &'static str,
	/// 「検索処理が終了しました。再度検索してください。」の表示に使用します
	pub(crate) dup_disconnected: &'static str,
	/// 「検索を中止しました。前の結果を保持しています。」の表示に使用します
	pub(crate) dup_cancelled: &'static str,
	/// 「検索結果を 1 件選択してください。」の表示に使用します
	pub(crate) dup_select_result: &'static str,
	/// 「重複 {groups} 組・{count} 件　　確認 {checked} 件（{date}）　　除外 {skipped} 件　　Shift+→ バスケットに追加」の表示に使用します
	pub(crate) dup_summary: &'static str,
	/// 「検索画面の操作に失敗しました。{error}」の表示に使用します
	pub(crate) dup_action_error: &'static str,
	/// 「検索一覧の列を作成できませんでした。」の表示に使用します
	pub(crate) dup_search_columns_error: &'static str,
	/// 「ファイル数が 1 億件を超えました。対象フォルダーを絞ってください。」の表示に使用します
	pub(crate) dup_file_limit: &'static str,
	/// 「通常のフォルダーを指定してください。」の表示に使用します
	pub(crate) dup_regular_folder: &'static str,
	/// 「{path} を読み込めませんでした。」の表示に使用します
	pub(crate) dup_folder_error: &'static str,
	/// 「対象フォルダーを絶対パスで 1 行に 1 件ずつ指定してください。」の表示に使用します
	pub(crate) dup_absolute_roots: &'static str,
	/// 「検索条件の引用符を閉じてください。」の表示に使用します
	pub(crate) dup_query_quote: &'static str,
	/// 「拡張子は ext:cpp;h のように指定してください。」の表示に使用します
	pub(crate) dup_query_ext: &'static str,
	/// 「サイズは size:>1GB や size:<=20MiB のように指定してください。」の表示に使用します
	pub(crate) dup_query_size: &'static str,
	/// 「更新日は date:today または date:2026-12-23 の形式で指定してください。」の表示に使用します
	pub(crate) dup_query_date: &'static str,
	/// 「条件名と値を確認してください。使用できる条件は ext、folder、size、date です。」の表示に使用します
	pub(crate) dup_query_kind: &'static str,
	/// 「検索条件が長すぎます。語を短くしてください。」の表示に使用します
	pub(crate) dup_query_long: &'static str,
	/// メディア再生画面の「メディアプレーヤー」に使用します
	pub(crate) media_title: &'static str,
	/// 既定の音声出力デバイスがないときの案内です
	pub(crate) media_no_device: &'static str,
	/// 音声を再生できず映像だけを表示しているときの案内です
	pub(crate) media_silent: &'static str,
	/// メディア再生画面の「再生」に使用します
	pub(crate) media_play: &'static str,
	/// メディア再生画面の「一時停止」に使用します
	pub(crate) media_pause: &'static str,
	/// メディア再生画面の「停止」に使用します
	pub(crate) media_stop: &'static str,
	/// メディア再生画面の「消音」に使用します
	pub(crate) media_mute: &'static str,
	/// メディア再生画面の「消音解除」に使用します
	pub(crate) media_sound: &'static str,
	/// メディア再生画面の「全画面」に使用します
	pub(crate) media_full: &'static str,
	/// メディア再生画面の「元に戻す」に使用します
	pub(crate) media_exit_full: &'static str,
	/// メディア再生画面の「読み込み中…」に使用します
	pub(crate) media_loading: &'static str,
	/// メディア再生画面の「再生できません。ファイルの状態と Windows のコーデックを確認してください。」に使用します
	pub(crate) media_error: &'static str,
	/// メディア再生画面の「Space 再生・一時停止」に使用します
	pub(crate) media_hint: &'static str,
	/// メディア再生画面の「Space 再生・一時停止」に使用します
	pub(crate) media_video_hint: &'static str,
	/// 一括リネームの「一括リネーム」に使用します
	pub(crate) batch_title: &'static str,
	/// 一括リネームの「一括リネームを元に戻す(&U)」に使用します
	pub(crate) batch_undo: &'static str,
	/// 一括リネームの「一括リネームが完了しました。Ctrl+Z で元に戻せます。」に使用します
	pub(crate) batch_done: &'static str,
	/// 一括リネームの「一括リネームを元に戻しました。」に使用します
	pub(crate) batch_restored: &'static str,
	/// 一括リネームの「変更できませんでした。元の名前を保持しています。」に使用します
	pub(crate) batch_failed: &'static str,
	/// 一括リネームの「一部の項目を復元できませんでした。変更が残った件数」に使用します
	pub(crate) batch_partial: &'static str,
	/// 一括リネームの「名前を確認しています…」に使用します
	pub(crate) batch_pending: &'static str,
	/// 一括リネームの「変更方法」に使用します
	pub(crate) batch_method: &'static str,
	/// 一括リネームの「連番で置き換え」に使用します
	pub(crate) batch_modes: &'static str,
	/// 一括リネームの「前に追加」に使用します
	pub(crate) batch_prefix: &'static str,
	/// 一括リネームの「後に追加」に使用します
	pub(crate) batch_suffix: &'static str,
	/// 一括リネームの「検索文字列」に使用します
	pub(crate) batch_find: &'static str,
	/// 一括リネームの「置換後」に使用します
	pub(crate) batch_replace: &'static str,
	/// 一括リネームの「先頭の文字数」に使用します
	pub(crate) batch_left: &'static str,
	/// 一括リネームの「末尾の文字数」に使用します
	pub(crate) batch_right: &'static str,
	/// 一括リネームの「新しい拡張子」に使用します
	pub(crate) batch_ext: &'static str,
	/// 一括リネームの「開始番号」に使用します
	pub(crate) batch_start: &'static str,
	/// 一括リネームの「桁数」に使用します
	pub(crate) batch_digits: &'static str,
	/// 一括リネームの「増分」に使用します
	pub(crate) batch_step: &'static str,
	/// 一括リネームの「大文字・小文字を区別」に使用します
	pub(crate) batch_case: &'static str,
	/// 一括リネームの「拡張子も対象にする」に使用します
	pub(crate) batch_include: &'static str,
	/// 一括リネームの「変更前」に使用します
	pub(crate) batch_before: &'static str,
	/// 一括リネームの「変更後」に使用します
	pub(crate) batch_after: &'static str,
	/// 一括リネームの「状態」に使用します
	pub(crate) batch_state: &'static str,
	/// 一括リネームの「変更なし」に使用します
	pub(crate) batch_same: &'static str,
	/// 一括リネームの「対象外」に使用します
	pub(crate) batch_excluded: &'static str,
	/// 一括リネームの「名前の重複」に使用します
	pub(crate) batch_conflict: &'static str,
	/// 一括リネームの「無効な名前・条件」に使用します
	pub(crate) batch_invalid: &'static str,
	/// 一括リネームの「変更可能」に使用します
	pub(crate) batch_change: &'static str,
	/// 一括リネームの「エラー」に使用します
	pub(crate) batch_errors: &'static str,
	/// 一括リネームの「チェックした項目を表示順に変更します。実行後は Ctrl+Z で一括復元できます。」に使用します
	pub(crate) batch_hint: &'static str,
	/// 一括リネームの「正規表現のグループは $1、$2 で参照できます。」に使用します
	pub(crate) batch_regex: &'static str,
	/// 一括リネームの「日付は YYYYMMDD 形式です。前後の文字は日付の前後に入ります。」に使用します
	pub(crate) batch_date: &'static str,
	/// 一括リネームの「空欄で拡張子を削除します。フォルダは変更しません。」に使用します
	pub(crate) batch_ext_hint: &'static str,
	/// 一括リネームの「条件を確認してください。」に使用します
	pub(crate) batch_rule_error: &'static str,
	/// 一括リネームの「すべて選択」に使用します
	pub(crate) batch_all: &'static str,
	/// 一括リネームの「すべて解除」に使用します
	pub(crate) batch_none: &'static str,
	/// 前の一致を検索する操作です
	pub(crate) ed_previous: &'static str,
	/// テキスト編集の「編集(&E)」に使用します
	pub(crate) ed_menu_edit: &'static str,
	/// テキスト編集の「検索(&S)」に使用します
	pub(crate) ed_menu_search: &'static str,
	/// テキスト編集の「検索・置換」に使用します
	pub(crate) ed_search: &'static str,
	/// テキスト編集の「本文フォント…」に使用します
	pub(crate) ed_typeface: &'static str,
	/// 印刷時の文字サイズを選ぶメニューの表示名
	pub(crate) ed_print_size: &'static str,
	/// 用紙の幅を超える行を折り返して印刷するか尋ねる確認文
	pub(crate) ed_print_wrap: &'static str,
	/// テキスト編集の「タブ幅」に使用します
	pub(crate) ed_tab_width: &'static str,
	/// テキスト編集の「行へ移動」に使用します
	pub(crate) ed_line: &'static str,
	/// テキスト編集の「BOX選択」に使用します
	pub(crate) ed_box: &'static str,
	/// テキスト編集の「文字コードを指定して再読込」に使用します
	pub(crate) ed_reopen: &'static str,
	/// テキスト編集の「置換後」に使用します
	pub(crate) ed_replacement: &'static str,
	/// 「検索と容量分析」の表示文言
	pub(crate) search_title: &'static str,
	/// 「検索ワード」の表示文言
	pub(crate) search_word: &'static str,
	/// 「検索結果」の表示文言
	pub(crate) search_results: &'static str,
	/// 「容量の大きい順」の表示文言
	pub(crate) search_largest: &'static str,
	/// 「相対パス」の表示文言
	pub(crate) search_path: &'static str,
	/// 「ファイル数」の表示文言
	pub(crate) search_files: &'static str,
	/// 「集計中…」の表示文言
	pub(crate) search_scanning: &'static str,
	/// 「集計完了」の表示文言
	pub(crate) search_done: &'static str,
	/// 「除外 {count} 件」の表示文言
	pub(crate) search_skipped: &'static str,
	/// 「検索できませんでした。」の表示文言
	pub(crate) search_failed: &'static str,
	/// 「閉じる」の表示文言
	pub(crate) search_close: &'static str,
	/// テキストエディターの画面とメニューの名前です
	pub(crate) editor_title: &'static str,
	/// コマンドプロンプトのメニューとキー設定の操作名です
	pub(crate) command_prompt: &'static str,
	/// PowerShell のメニューとキー設定の操作名です
	pub(crate) powershell: &'static str,
	/// コマンドプロンプトを現在のフォルダで開けない場合の案内です
	pub(crate) command_prompt_failed: &'static str,
	/// コマンドプロンプトが作業場所として使えるパスの案内です
	pub(crate) command_prompt_drive: &'static str,
	/// 管理者として起動した主画面のタイトルに付ける表示です
	pub(crate) administrator_suffix: &'static str,
	/// 画面取得用の「スクリーンショット編集」の表示です
	pub(crate) capture_title: &'static str,
	/// スクリーンショットのタブの連番に付ける名称です
	pub(crate) capture_tab: &'static str,
	/// 選択画像の編集モードを開始します
	pub(crate) capture_edit: &'static str,
	/// 編集結果を維持して閲覧に戻ります
	pub(crate) capture_done: &'static str,
	/// 今回の変更だけを取り消す操作です
	pub(crate) capture_discard: &'static str,
	/// 画像編集の「選択」の表示です
	pub(crate) capture_select: &'static str,
	/// 画像編集の「直線」の表示です
	pub(crate) capture_line: &'static str,
	/// 画像編集の「楕円」の表示です
	pub(crate) capture_ellipse: &'static str,
	/// 画像編集の「塗りつぶし」の表示です
	pub(crate) capture_fill: &'static str,
	/// 画像編集の「連番」の表示です
	pub(crate) capture_number: &'static str,
	/// 画像編集の「モザイク」の表示です
	pub(crate) capture_mosaic: &'static str,
	/// 画像編集の「削除」の表示です
	pub(crate) capture_delete: &'static str,
	/// 画像編集の「やり直す」の表示です
	pub(crate) capture_redo: &'static str,
	/// 画像編集のサイズ変更、移動、削除、文字編集の案内です
	pub(crate) capture_select_hint: &'static str,
	/// 画像編集の「クリックで連番を配置」の表示です
	pub(crate) capture_number_hint: &'static str,
	/// 次に配置する番号の入力欄です
	pub(crate) capture_next_number: &'static str,
	/// 番号を使用できない場合の案内です
	pub(crate) capture_invalid_number: &'static str,
	/// 画像編集の「ドラッグでモザイク処理　完全に隠すには塗りつぶしを使用」の表示です
	pub(crate) capture_mosaic_hint: &'static str,
	/// 画像内の文字の配置と再編集を案内します
	pub(crate) capture_text_hint: &'static str,
	/// 文字の直接入力中に改行、確定、取消の方法を案内します
	pub(crate) capture_text_input: &'static str,
	/// 連番と吹き出しの輪郭色です
	pub(crate) capture_border_color: &'static str,
	/// 連番と吹き出しの文字色です
	pub(crate) capture_digit_color: &'static str,
	/// 連番と吹き出しの背景色です
	pub(crate) capture_fill_color: &'static str,
	/// 吹き出しの表示です
	pub(crate) capture_bubble: &'static str,
	/// ドラッグによる寸法指定とクリックによる自動調整の案内です
	pub(crate) capture_bubble_hint: &'static str,
	/// 吹き出しの本文を直接入力する間の操作案内です
	pub(crate) capture_inline_hint: &'static str,
	/// 吹き出しの先端を追加（切替）の表示です
	pub(crate) capture_add_tip: &'static str,
	/// 最後の先端を削除の表示です
	pub(crate) capture_remove_tip: &'static str,
	/// ドラッグまたはクリックで先端を追加する操作案内です
	pub(crate) capture_tip_hint: &'static str,
	/// 吹き出しの四隅、枠、本文の操作案内です
	pub(crate) capture_bubble_select: &'static str,
	/// 画像編集の「赤」の表示です
	pub(crate) capture_red: &'static str,
	/// 画像編集の「青」の表示です
	pub(crate) capture_blue: &'static str,
	/// 画像編集の「緑」の表示です
	pub(crate) capture_green: &'static str,
	/// 画像編集の「オレンジ」の表示です
	pub(crate) capture_orange: &'static str,
	/// 画像編集の「黄」の表示です
	pub(crate) capture_yellow: &'static str,
	/// 吹き出しの背景の既定色です
	pub(crate) capture_pale_yellow: &'static str,
	/// 吹き出しの枠の既定色です
	pub(crate) capture_gray: &'static str,
	/// 画像編集の「黒」の表示です
	pub(crate) capture_black: &'static str,
	/// 画像編集の「白」の表示です
	pub(crate) capture_white: &'static str,
	/// 文字を描画する操作の表示です
	pub(crate) capture_text: &'static str,
	/// 画面取得用の「ペン」の表示です
	pub(crate) capture_pen: &'static str,
	/// 画面取得用の「四角形」の表示です
	pub(crate) capture_rect: &'static str,
	/// 画像編集の「角丸四角形」の表示です
	pub(crate) capture_rounded_rect: &'static str,
	/// 画像編集の「実線」の表示です
	pub(crate) capture_stroke_solid: &'static str,
	/// 画像編集の「破線」の表示です
	pub(crate) capture_stroke_dash: &'static str,
	/// 画像編集の「点線」の表示です
	pub(crate) capture_stroke_dot: &'static str,
	/// 画像編集の「一点鎖線」の表示です
	pub(crate) capture_stroke_dash_dot: &'static str,
	/// 画面取得用の「矢印」の表示です
	pub(crate) capture_arrow: &'static str,
	/// 両端に矢尻を表示するボタンです
	pub(crate) capture_arrow_both: &'static str,
	/// 開いた矢尻です
	pub(crate) capture_arrow_open: &'static str,
	/// 塗った三角形の矢尻です
	pub(crate) capture_arrow_filled: &'static str,
	/// 輪郭だけの三角形の矢尻です
	pub(crate) capture_arrow_outline: &'static str,
	/// 蛍光ペンの矩形操作を案内します
	pub(crate) capture_highlight_hint: &'static str,
	/// 画面取得用の「蛍光ペン」の表示です
	pub(crate) capture_highlight: &'static str,
	/// 画面取得用の「切り抜き」の表示です
	pub(crate) capture_crop: &'static str,
	/// 画面取得用の「元に戻す」の表示です
	pub(crate) capture_undo: &'static str,
	/// 画面取得用の「コピー」の表示です
	pub(crate) capture_copy: &'static str,
	/// 画面取得用の「保存」の表示です
	pub(crate) capture_save: &'static str,
	/// 選択したタブの PDF 保存画面名
	pub(crate) capture_pdf_tabs: &'static str,
	/// PDF のページ順と選択方法
	pub(crate) capture_pdf_hint: &'static str,
	/// 画面取得用の「クリップボードにコピーしました」の表示です
	pub(crate) capture_copied: &'static str,
	/// 画面取得用の「画像の操作に失敗しました」の表示です
	pub(crate) capture_error: &'static str,
	/// 画面取得用の「画面の領域を取得」の表示です
	pub(crate) capture_region: &'static str,
	/// 画面取得用の「ウィンドウ・部品を取得」の表示です
	pub(crate) capture_object: &'static str,
	/// 画面取得用の「ドラッグまたは2点を指定　矢印で1px調整　Enterで決定　Escで中止」の表示です
	pub(crate) capture_region_hint: &'static str,
	/// 画面取得用の「ウィンドウまたは部品をクリック　Escで中止」の表示です
	pub(crate) capture_object_hint: &'static str,
	/// 画面取得用の「一部の画面取得キーを登録できません。「ファイル」メニューから取得できます。」の表示です
	pub(crate) capture_unavailable: &'static str,
	/// 画面取得用の「スクリーンショットを保存しました」の表示です
	pub(crate) capture_saved: &'static str,
	/// PowerShell を現在のフォルダで開けない場合の案内です
	pub(crate) powershell_failed: &'static str,
	/// 編集画面の「次を検索」に使用します
	pub(crate) ed_find: &'static str,
	/// 編集画面の「置換」に使用します
	pub(crate) ed_replace: &'static str,
	/// 編集画面の「全置換」に使用します
	pub(crate) ed_all: &'static str,
	/// 編集画面の「色を解除」に使用します
	pub(crate) ed_clear: &'static str,
	/// 編集画面の「空白表示」に使用します
	pub(crate) ed_space: &'static str,
	/// 対応する括弧へ移動します
	pub(crate) ed_pair: &'static str,
	/// カーソル上の識別子の定義候補です
	pub(crate) ed_definition: &'static str,
	/// カーソル上の識別子の使用行です
	pub(crate) ed_references: &'static str,
	/// 編集画面の「関数一覧」に使用します
	pub(crate) ed_outline: &'static str,
	/// 編集画面の「再読込」に使用します
	pub(crate) ed_reload: &'static str,
	/// 編集画面の「見つかりません」に使用します
	pub(crate) ed_missing: &'static str,
	/// 編集画面の「先に変更を保存してください」に使用します
	pub(crate) ed_dirty: &'static str,
	/// 本文操作の案内です
	pub(crate) ed_hint: &'static str,
	/// 編集画面の「処理中…」に使用します
	pub(crate) ed_run: &'static str,
	/// 編集画面の読み込みや検索の中止を通知します
	pub(crate) ed_stopped: &'static str,
	/// 編集画面の「自動配色」に使用します
	pub(crate) ed_color: &'static str,
	/// 編集画面の「黄」に使用します
	pub(crate) ed_yellow: &'static str,
	/// 編集画面の「緑」に使用します
	pub(crate) ed_green: &'static str,
	/// 編集画面の「青」に使用します
	pub(crate) ed_blue: &'static str,
	/// 編集画面の「桃」に使用します
	pub(crate) ed_pink: &'static str,
	/// 編集画面の「橙」に使用します
	pub(crate) ed_orange: &'static str,
	/// 編集画面の「行へ」に使用します
	pub(crate) ed_jump: &'static str,
	/// 編集画面の「件」に使用します
	pub(crate) ed_result: &'static str,
	/// 編集画面の「Grep（配下）」に使用します
	pub(crate) ed_grep: &'static str,
	/// 表示位置までの構文解析の進捗を示します
	pub(crate) ed_analyzing: &'static str,
	/// 編集画面の「中止」に使用します
	pub(crate) ed_cancel: &'static str,
	/// 編集画面の「操作に失敗しました」に使用します
	pub(crate) ed_bad: &'static str,
	/// 編集画面の「左へコピー」に使用します
	pub(crate) ed_left: &'static str,
	/// 編集画面の「右へコピー」に使用します
	pub(crate) ed_right: &'static str,
	/// 編集画面の「読み込み不可。文字コードを選び再読込してください。」に使用します
	pub(crate) ed_unknown: &'static str,
	/// 一覧で編集対象のファイルを選ぶように案内します
	pub(crate) editor_select: &'static str,
	/// バイナリエディターの表題とメニュー名です
	pub(crate) hex_title: &'static str,
	/// FTP 画面の「FTP 転送」の表示です
	pub(crate) ftp_title: &'static str,
	/// サイト管理の「秘密鍵ファイル」の表示です
	pub(crate) ftp_trust: &'static str,
	/// SSH のパスワード認証の説明です
	pub(crate) ftp_ssh_password: &'static str,
	/// 任意で指定する SSH の秘密鍵です
	pub(crate) ftp_key: &'static str,
	/// サイト管理の「ホスト鍵 SHA256」の表示です
	pub(crate) ftp_pin: &'static str,
	/// サイト管理の「受信したホスト鍵」の表示です
	pub(crate) ftp_actual: &'static str,
	/// サイト管理の「開始フォルダ」の表示です
	pub(crate) ftp_start: &'static str,
	/// サイト管理の「参照…」の表示です
	pub(crate) ftp_browse: &'static str,
	/// サイト管理の「インポート…」の表示です
	pub(crate) ftp_import: &'static str,
	/// サイト管理の「エクスポート…」の表示です
	pub(crate) ftp_export: &'static str,
	/// サイト管理の「追加件数」の表示です
	pub(crate) ftp_added: &'static str,
	/// サイト管理の「同名のためスキップ」の表示です
	pub(crate) ftp_skipped: &'static str,
	/// サイト管理の「サイト設定を書き出しました。パスワードと秘密鍵本体は含まれません。」の表示です
	pub(crate) ftp_exported: &'static str,
	/// サイト管理の「SSH で通信を暗号化します。鍵を指定した場合はパスワード欄に鍵のパスフレーズを入力してください。」の表示です
	pub(crate) ftp_ssh: &'static str,
	/// サイト管理の「パスフレーズ」の表示です
	pub(crate) ftp_passphrase: &'static str,
	/// サイト管理の「鍵ファイルの場所、形式、パスフレーズを確認してください。」の表示です
	pub(crate) ftp_key_error: &'static str,
	/// サイト管理の「未確認のホスト鍵です。管理者の情報と照合し、一致した場合だけ SHA256 欄に貼り付けて保存してください。」の表示です
	pub(crate) ftp_verify: &'static str,
	/// サイト管理の「ホスト鍵が一致しないため接続を中止しました。サーバー管理者に確認してください。」の表示です
	pub(crate) ftp_mismatch: &'static str,
	/// サイト管理の「設定ファイルまたは鍵ファイルを選択」の表示です
	pub(crate) ftp_choose: &'static str,
	/// サイト管理の「サイト設定を保存」の表示です
	pub(crate) ftp_export_title: &'static str,
	/// FTP 画面の「登録ホスト」の表示です
	pub(crate) ftp_sites: &'static str,
	/// FTP 画面の「新規登録」の表示です
	pub(crate) ftp_new: &'static str,
	/// FTP 画面の「登録名」の表示です
	pub(crate) ftp_name: &'static str,
	/// FTP 画面の「削除」の表示です
	pub(crate) ftp_delete: &'static str,
	/// FTP 画面の「暗号化」の表示です
	pub(crate) ftp_security: &'static str,
	/// FTP 画面の「明示的 FTPS」の表示です
	pub(crate) ftp_tls: &'static str,
	/// FTP 画面の「TLS 優先（FTP）」の表示です
	pub(crate) ftp_prefer: &'static str,
	/// FTP 画面の「まず暗号化を試みます。サーバーが非対応の場合は、平文で接続する前に確認します。」の表示です
	pub(crate) ftp_prefer_hint: &'static str,
	/// FTP 画面の「サーバーが TLS に対応していません。平文で送信してよい場合だけパスワードを再入力し、「平文で接続」を押してください。」の表示です
	pub(crate) ftp_tls_unavailable: &'static str,
	/// FTP 画面の「平文で接続」の表示です
	pub(crate) ftp_plain_once: &'static str,
	/// FTP 画面の「サーバーが TLS に対応していません。暗号化必須のため接続を中止しました。」の表示です
	pub(crate) ftp_tls_required: &'static str,
	/// FTP 画面の「FTP（平文）」の表示です
	pub(crate) ftp_none: &'static str,
	/// FTP 画面の「FTPS でサーバー証明書を検証し、認証情報と転送データを暗号化します。」の表示です
	pub(crate) ftp_protected: &'static str,
	/// 登録ごとのパスワード保存設定です
	pub(crate) ftp_remember: &'static str,
	/// 登録した秘密鍵のパスフレーズを保存する設定です
	pub(crate) ftp_remember_phrase: &'static str,
	/// 登録情報とは別の保護ファイルを更新できませんでした
	pub(crate) ftp_password_error: &'static str,
	/// FTP 画面の「登録ホストを保存しました」の表示です
	pub(crate) ftp_saved: &'static str,
	/// FTP 画面の「登録ホストを読み書きできません。設定ファイルを確認してください。」の表示です
	pub(crate) ftp_store_error: &'static str,
	/// FTP 画面の「重複しない登録名を入力してください。」の表示です
	pub(crate) ftp_name_error: &'static str,
	/// FTP 画面の「この登録を削除するには、もう一度「削除」を押してください。」の表示です
	pub(crate) ftp_confirm_delete: &'static str,
	/// FTP 画面の「サイトマネージャー」の表示です
	pub(crate) ftp_manager: &'static str,
	/// FTP 画面の「複製」の表示です
	pub(crate) ftp_duplicate: &'static str,
	/// FTP 画面の「転送画面に戻る」の表示です
	pub(crate) ftp_back: &'static str,
	/// FTP 画面の「手動入力」の表示です
	pub(crate) ftp_manual: &'static str,
	/// 接続履歴を読み書きできなかった場合の案内です
	pub(crate) ftp_history_error: &'static str,
	/// FTP 画面の「接続に成功すると登録内容を自動保存します。」の表示です
	pub(crate) ftp_hint: &'static str,
	/// FTP 画面の「ホスト」の表示です
	pub(crate) ftp_host: &'static str,
	/// FTP 画面の「ポート」の表示です
	pub(crate) ftp_port: &'static str,
	/// FTP 画面の「ユーザー」の表示です
	pub(crate) ftp_user: &'static str,
	/// FTP 画面の「パスワード」の表示です
	pub(crate) ftp_password: &'static str,
	/// FTP 画面の「接続」の表示です
	pub(crate) ftp_connect: &'static str,
	/// FTP 画面の「切断」の表示です
	pub(crate) ftp_disconnect: &'static str,
	/// FTP 画面の「通常の FTP です。パスワードとファイルは暗号化されません。信頼できるネットワークで使用してください。」の表示です
	pub(crate) ftp_plain: &'static str,
	/// FTP 画面の「ローカル」の表示です
	pub(crate) ftp_local: &'static str,
	/// FTP 画面の「サーバー」の表示です
	pub(crate) ftp_remote: &'static str,
	/// 新規フォルダの操作名
	pub(crate) ftp_new_folder: &'static str,
	/// フォルダ作成の成功通知
	pub(crate) ftp_created: &'static str,
	/// ユーザーの利用量と上限
	pub(crate) ftp_quota: &'static str,
	/// 共有ディスクの使用量と総容量
	pub(crate) ftp_disk: &'static str,
	/// 作成できないフォルダ名の案内
	pub(crate) ftp_invalid_folder: &'static str,
	/// 選んだ側から反対側にファイルを転送します
	pub(crate) ftp_send_other: &'static str,
	/// FTP 操作用の表示「元ファイルの退避先を確認してください」
	pub(crate) ftp_backup: &'static str,
	/// FTP 操作用の表示「このファイルを完全に削除しますか？ ごみ箱には入りません。」
	pub(crate) ftp_remove_file: &'static str,
	/// FTP 操作用の表示「削除完了」
	pub(crate) ftp_removed: &'static str,
	/// FTP 操作用の表示「同名のファイルがあります。上書きしますか？」
	pub(crate) ftp_overwrite: &'static str,
	/// 未着手の項目を表示する一覧名です
	pub(crate) ftp_waiting: &'static str,
	/// 選択した一件を待機列から外します
	pub(crate) ftp_remove_waiting: &'static str,
	/// 管理画面で「確認…」を表示します
	pub(crate) ftp_reveal: &'static str,
	/// 管理画面で「隠す」を表示します
	pub(crate) ftp_hide: &'static str,
	/// 管理画面で「選択した登録先の保存パスワードを表示します。」を表示します
	pub(crate) ftp_consent: &'static str,
	/// 管理画面で「表示できませんでした。Windows Hello の設定と本人確認を確認してください。」を表示します
	pub(crate) ftp_unverified: &'static str,
	/// 管理画面で「10 秒後、または画面を離れるとパスワードを隠します。」を表示します
	pub(crate) ftp_preview: &'static str,
	/// FTP 画面の「中止」の表示です
	pub(crate) ftp_cancel: &'static str,
	/// FTP 画面の「ホストとユーザー名を入力して接続してください。」の表示です
	pub(crate) ftp_ready: &'static str,
	/// FTP 画面の「接続しました」の表示です
	pub(crate) ftp_connected: &'static str,
	/// FTP 画面の「処理中…」の表示です
	pub(crate) ftp_busy: &'static str,
	/// FTP 画面の「転送完了」の表示です
	pub(crate) ftp_done: &'static str,
	/// FTP 画面の「FTP 操作に失敗しました」の表示です
	pub(crate) ftp_failed: &'static str,
	/// FTP 画面の「中止しました」の表示です
	pub(crate) ftp_stopped: &'static str,
	/// FTP 画面の「中止処理中…」の表示です
	pub(crate) ftp_stopping: &'static str,
	/// サーバーが通知する権限の見出しです
	pub(crate) ftp_permissions: &'static str,
	/// 権限編集の操作名
	pub(crate) ftp_change_permissions: &'static str,
	/// 権限変更成功時の通知
	pub(crate) ftp_permissions_changed: &'static str,
	/// 権限の所有者欄
	pub(crate) ftp_owner: &'static str,
	/// 権限のグループ欄
	pub(crate) ftp_group: &'static str,
	/// 読み取りの許可
	pub(crate) ftp_read: &'static str,
	/// 書き込みの許可
	pub(crate) ftp_write: &'static str,
	/// 実行またはディレクトリ移動の許可
	pub(crate) ftp_execute: &'static str,
	/// 数値入力欄の表示
	pub(crate) ftp_octal: &'static str,
	/// 現在の権限が分からない場合の案内
	pub(crate) ftp_unknown_mode: &'static str,
	/// 特殊ビットがある場合の案内
	pub(crate) ftp_special_mode: &'static str,
	/// リンク先がフォルダの場合の表示です
	pub(crate) ftp_dir_link: &'static str,
	/// リンク先が通常ファイルの場合の表示です
	pub(crate) ftp_file_link: &'static str,
	/// リンク先が確認できない場合の表示です
	pub(crate) ftp_unresolved: &'static str,
	/// 通常ファイルでもフォルダでもない項目です
	pub(crate) ftp_other: &'static str,
	/// FTP 画面の「ホスト、ポート番号、ユーザー名を確認してください。」の表示です
	pub(crate) ftp_invalid: &'static str,
	/// FTP 画面の「同名の項目または対象の変更を検出したため停止しました」の表示です
	pub(crate) ftp_conflict: &'static str,
	/// FTP 画面の「転送できない名前またはファイルの種類です」の表示です
	pub(crate) ftp_unsafe: &'static str,
	/// FTP 画面の「作業ファイルが残っている可能性があります」の表示です
	pub(crate) ftp_partial: &'static str,
	/// FTP 画面の「表示上限に達しました」の表示です
	pub(crate) ftp_limit: &'static str,
	/// FTP 画面の「ファイルサイズが一致しません」の表示です
	pub(crate) ftp_changed: &'static str,
	/// FTP 画面の「再接続してください」の表示です
	pub(crate) ftp_reconnect: &'static str,
	/// FTP 画面の「転送中はローカルフォルダを変更できません」の表示です
	pub(crate) ftp_current: &'static str,
	/// ファイル選択時のハッシュ計算メニューです
	pub(crate) hash_menu: &'static str,
	/// ハッシュ計算画面の題名です
	pub(crate) hash_title: &'static str,
	/// ハッシュ計算中の表示です
	pub(crate) hash_busy: &'static str,
	/// 計算できなかったファイルに付ける説明です
	pub(crate) hash_failed: &'static str,
	/// 計算結果全体をコピーする操作です
	pub(crate) hash_copy: &'static str,
	/// Base64 画面で「Base64 変換画面を開けません。」を表示します
	pub(crate) base64_open_failed: &'static str,
	/// Base64 画面で「入力」を表示します
	pub(crate) base64_input: &'static str,
	/// Base64 画面で「変換結果」を表示します
	pub(crate) base64_output: &'static str,
	/// Base64 画面で「エンコード」を表示します
	pub(crate) base64_encode: &'static str,
	/// Base64 画面で「デコード」を表示します
	pub(crate) base64_decode: &'static str,
	/// Base64 画面で「クリア」を表示します
	pub(crate) base64_clear: &'static str,
	/// Base64 画面で「UTF-8 テキストと Base64 を変換します。Base64 は暗号化ではありません。」を表示します
	pub(crate) base64_hint: &'static str,
	/// Base64 画面で「Base64 の形式が正しくありません。」を表示します
	pub(crate) base64_invalid: &'static str,
	/// Base64 画面で「変換結果を UTF-8 テキストとして表示できません。」を表示します
	pub(crate) base64_binary: &'static str,
	/// Base64 画面で「変換する文字列を入力してください。」を表示します
	pub(crate) base64_empty: &'static str,
	/// Base64 画面で「変換しました。」を表示します
	pub(crate) base64_done: &'static str,
	/// Base64 画面で「入力が長すぎます。」を表示します
	pub(crate) base64_limit: &'static str,
	/// 比較画面の「比較」の表示です
	pub(crate) compare_title: &'static str,
	/// 比較の左側を登録する操作です
	pub(crate) compare_queue_add: &'static str,
	/// 登録済みの項目と右クリックした項目を比較する操作です
	pub(crate) compare_queue_run: &'static str,
	/// 登録を解除する操作です
	pub(crate) compare_queue_clear: &'static str,
	/// 一件目の登録後に次の操作を案内します
	pub(crate) compare_queued: &'static str,
	/// 比較画面の「ファイルを2件、またはフォルダを2件選択してください。」の表示です
	pub(crate) compare_select: &'static str,
	/// 比較画面の「自動判定」の表示です
	pub(crate) compare_auto: &'static str,
	/// 比較画面の「テキスト」の表示です
	pub(crate) compare_text: &'static str,
	/// 比較画面の「バイナリ」の表示です
	pub(crate) compare_binary: &'static str,
	/// 比較画面の「再比較」の表示です
	pub(crate) compare_run: &'static str,
	/// 比較画面の「次の差分 (F8)」の表示です
	pub(crate) compare_next: &'static str,
	/// 比較画面の「前の差分 (F7)」の表示です
	pub(crate) compare_prev: &'static str,
	/// 比較画面の「差分のみ」の表示です
	pub(crate) compare_only: &'static str,
	/// 比較画面の「フォルダに戻る」の表示です
	pub(crate) compare_back: &'static str,
	/// 比較画面の「左側」の表示です
	pub(crate) compare_left: &'static str,
	/// 比較画面の「右側」の表示です
	pub(crate) compare_right: &'static str,
	/// 比較画面の「比較結果」の表示です
	pub(crate) compare_state: &'static str,
	/// 比較画面の「一致」の表示です
	pub(crate) compare_same: &'static str,
	/// 比較画面の「相違」の表示です
	pub(crate) compare_changed: &'static str,
	/// 比較画面の「左のみ」の表示です
	pub(crate) compare_missing_right: &'static str,
	/// 比較画面の「右のみ」の表示です
	pub(crate) compare_missing_left: &'static str,
	/// 比較画面の「種類が異なる」の表示です
	pub(crate) compare_type: &'static str,
	/// 比較画面の「対象外」の表示です
	pub(crate) compare_skip: &'static str,
	/// 比較画面の「比較できませんでした」の表示です
	pub(crate) compare_failed: &'static str,
	/// 比較画面の「比較中…」の表示です
	pub(crate) compare_busy: &'static str,
	/// 比較画面の「文字コードを確認するか、バイナリを選択してください。」の表示です
	pub(crate) compare_bad_text: &'static str,
	/// 比較画面の「比較上限を超えました。テキストは各8 MiB・20万行までです。」の表示です
	pub(crate) compare_limit: &'static str,
	/// 比較画面の「差分」の表示です
	pub(crate) compare_count: &'static str,
	/// 比較画面の「行」の表示です
	pub(crate) compare_lines: &'static str,
	/// 比較画面の「残りの差分合計」の表示です
	pub(crate) compare_more: &'static str,
	/// 比較画面の「両側にあるファイルはダブルクリックで比較できます。」の表示です
	pub(crate) compare_hint: &'static str,
	/// 比較画面の「改行形式の違いを無視」の表示です
	pub(crate) compare_eol: &'static str,
	/// 比較画面の「8 MiB超のファイルはバイナリ比較」の表示です
	pub(crate) compare_large: &'static str,
	/// 比較画面の「未比較」の表示です
	pub(crate) compare_not_checked: &'static str,
	/// 比較画面の「差分バイト数」の表示です
	pub(crate) compare_bytes: &'static str,
	/// 比較画面の「比較方法」の表示です
	pub(crate) compare_mode: &'static str,
	/// ファイル先頭からのアドレスの見出しです
	pub(crate) hex_address: &'static str,
	/// 入力したアドレスへ移動するボタン名です
	pub(crate) hex_jump: &'static str,
	/// 編集内容を保存するボタン名です
	pub(crate) hex_save: &'static str,
	/// 直前の編集を取り消すボタン名です
	pub(crate) hex_undo: &'static str,
	/// バイナリ編集のやり直しボタンです
	pub(crate) hex_redo: &'static str,
	/// 読み取り専用の場合の案内です
	pub(crate) hex_readonly: &'static str,
	/// 表示範囲を読み込んでいる間の案内です
	pub(crate) hex_loading: &'static str,
	/// 編集内容を保存している間の案内です
	pub(crate) hex_saving: &'static str,
	/// 編集内容の保存が完了した場合の案内です
	pub(crate) hex_saved: &'static str,
	/// 入力アドレスが不正な場合の案内です
	pub(crate) hex_invalid: &'static str,
	/// 未保存の編集を破棄する前の確認文です
	pub(crate) hex_discard: &'static str,
	/// 編集対象としてファイルを一件選ぶよう促す案内です
	pub(crate) hex_select: &'static str,
	/// 保持できる変更量の上限に達した場合の案内です
	pub(crate) hex_limit: &'static str,
	/// 保存エラー後に元の内容へ戻せなかった場合の警告です
	pub(crate) hex_recovery_failed: &'static str,
	/// 上書き方法とエディター内のショートカットの案内です
	pub(crate) hex_hint: &'static str,
	/// 変更の表示に使う見出しです
	pub(crate) hex_changes: &'static str,
	/// ファイルサイズの見出しです
	pub(crate) hex_size: &'static str,
	/// アドレス欄で使える数値表記の案内です
	pub(crate) hex_address_hint: &'static str,
	/// 「画像ビューアー」の表示文言
	pub(crate) viewer_title: &'static str,
	/// Markdown 閲覧画面の「Markdown ビューアー」に対応する表示
	pub(crate) markdown_title: &'static str,
	/// Markdown 閲覧画面の「Markdown を表示できません。ファイルの内容と読み取り権限を確認してください。」に対応する表示
	pub(crate) markdown_failed: &'static str,
	/// Markdown 閲覧画面の「表示上限を超えました。E キーでエディターを開けます。」に対応する表示
	pub(crate) markdown_limit: &'static str,
	/// Markdown 閲覧画面の「編集 (E)」に対応する表示
	pub(crate) markdown_edit: &'static str,
	/// Markdown 閲覧画面の「再読込 (F5)」に対応する表示
	pub(crate) markdown_reload: &'static str,
	/// Markdown 閲覧画面の「空のファイルです。」に対応する表示
	pub(crate) markdown_empty: &'static str,
	/// PDF 保存先の選択ボタンです
	pub(crate) markdown_pdf: &'static str,
	/// PDF の出力処理中です
	pub(crate) markdown_exporting: &'static str,
	/// PDF の保存完了を通知します
	pub(crate) markdown_saved: &'static str,
	/// PDF 出力の失敗を通知します
	pub(crate) markdown_pdf_error: &'static str,
	/// HTML編集画面の表題
	pub(crate) html_title: &'static str,
	/// WebView2 またはサイトの初期化失敗
	pub(crate) html_failed: &'static str,
	/// 読み書きの失敗
	pub(crate) html_io: &'static str,
	/// 未保存の変更を破棄する確認
	pub(crate) html_discard: &'static str,
	/// 専用 PDF 閲覧画面の表題です
	pub(crate) pdf_title: &'static str,
	/// PDF または表示エンジンを開けなかった場合の案内です
	pub(crate) pdf_failed: &'static str,
	/// PDF 編集用の「本文編集」の表示です
	pub(crate) pdf_edit: &'static str,
	/// PDF の閲覧に戻ります
	pub(crate) pdf_done: &'static str,
	/// PDF 編集用の「反映」の表示です
	pub(crate) pdf_apply: &'static str,
	/// PDF 編集用の「元に戻す」の表示です
	pub(crate) pdf_undo: &'static str,
	/// PDF 編集用の「別名で保存…」の表示です
	pub(crate) pdf_save: &'static str,
	/// PDF 編集用の「ページ順の本文　＊は変更箇所」の表示です
	pub(crate) pdf_hint: &'static str,
	/// ページ上の直接編集と確定・取消を案内します
	pub(crate) pdf_original: &'static str,
	/// 本文を抽出できないページで追記を案内します
	pub(crate) pdf_empty: &'static str,
	/// PDF 編集用の「本文を解析できません。署名付き・暗号化されたPDFは編集できません。」の表示です
	pub(crate) pdf_read_error: &'static str,
	/// PDF 編集用の「保存できません。入力文字と保存先を確認してください。」の表示です
	pub(crate) pdf_write_error: &'static str,
	/// PDF 編集用の「既存のファイルは上書きできません。新しい名前を指定してください。」の表示です
	pub(crate) pdf_exists: &'static str,
	/// PDF 編集用の「PDFを保存しています…」の表示です
	pub(crate) pdf_saving: &'static str,
	/// PDF に文字を追加します
	pub(crate) pdf_add: &'static str,
	/// 前の用紙です
	pub(crate) pdf_prev: &'static str,
	/// 次の用紙です
	pub(crate) pdf_next: &'static str,
	/// 追記位置の指定を案内します
	pub(crate) pdf_position: &'static str,
	/// PDF の文字サイズをポイント単位で設定します
	pub(crate) pdf_size: &'static str,
	/// PDF の太字設定です
	pub(crate) pdf_bold: &'static str,
	/// 原本の文字色を使います
	pub(crate) pdf_auto: &'static str,
	/// 同期セットの「同期セット」の表示です
	pub(crate) sync_title: &'static str,
	/// 同期セットの差分確認を開始するボタンです
	pub(crate) sync_execute: &'static str,
	/// 同期セットの「ペアを追加」の表示です
	pub(crate) sync_new: &'static str,
	/// 選択ペアを編集欄へ読み込む操作です
	pub(crate) sync_edit: &'static str,
	/// 同期セットの「同期元」の表示です
	pub(crate) sync_source: &'static str,
	/// 同期セットの「同期先」の表示です
	pub(crate) sync_target: &'static str,
	/// ドライブ名で追跡するチェック欄です
	pub(crate) sync_volume: &'static str,
	/// 登録時に名前付きドライブを特定できない場合の案内です
	pub(crate) sync_volume_invalid: &'static str,
	/// 登録した名前・識別番号のドライブが一意に見つからない場合の案内です
	pub(crate) sync_volume_missing: &'static str,
	/// 同期セットの「差分を確認」の表示です
	pub(crate) sync_scan: &'static str,
	/// 同期セットの「同期を実行…」の表示です
	pub(crate) sync_run: &'static str,
	/// 同期セットの「選択を削除」の表示です
	pub(crate) sync_remove: &'static str,
	/// 同期セットの「「登録名」の登録を解除しますか？ フォルダーとファイルは残ります。」の表示です
	pub(crate) sync_remove_confirm: &'static str,
	/// 同期セットの「同期先を同期元に合わせます。更新対象は上書きし、同期先だけにある項目はごみ箱を使わず削除します。実行しますか？」の表示です
	pub(crate) sync_confirm: &'static str,
	/// 同期先が新しいファイル（選択行をスキップ・クリックで切替）の表示です
	pub(crate) sync_newer_hint: &'static str,
	/// すべてスキップの表示です
	pub(crate) sync_skip_all: &'static str,
	/// すべて上書きの表示です
	pub(crate) sync_overwrite_all: &'static str,
	/// 新しい同期先の上書きの表示です
	pub(crate) sync_newer_overwrite: &'static str,
	/// スキップの表示です
	pub(crate) sync_skipped: &'static str,
	/// 同期セットの「同期元 → 同期先」の表示です
	pub(crate) sync_hint: &'static str,
	/// 同期セットの「差分を確認しています…」の表示です
	pub(crate) sync_scanning: &'static str,
	/// 承認された差分を実行直前に再照合していることを示します
	pub(crate) sync_rechecking: &'static str,
	/// 処理中の組番号と登録された全組数の見出しです
	pub(crate) sync_pair: &'static str,
	/// 表示中のパスが調査中の同期元であることを示します
	pub(crate) sync_scan_source: &'static str,
	/// 表示中のパスが調査中の同期先であることを示します
	pub(crate) sync_scan_target: &'static str,
	/// 調査した両側のファイルのサイズと更新日時を比較中であることを示します
	pub(crate) sync_compare: &'static str,
	/// ペア間でフォルダーの重複を確認中であることを示します
	pub(crate) sync_overlap: &'static str,
	/// 今回の確認を開始してからの経過時間です
	pub(crate) sync_elapsed: &'static str,
	/// 全ペアの両側を合計した件数と確認済みサイズの見出しです
	pub(crate) sync_totals: &'static str,
	/// サイズと更新日時の取得を終えたファイルの合計サイズの見出しです
	pub(crate) sync_checked_size: &'static str,
	/// 中止要求を受け付けてから作業が終了するまでの案内です
	pub(crate) sync_stopping: &'static str,
	/// ファイルを変更する前の差分確認を中止したときの案内です
	pub(crate) sync_scan_stopped: &'static str,
	/// 同期セットの「同期中」の表示です
	pub(crate) sync_working: &'static str,
	/// 同期セットの「差分はありません。」の表示です
	pub(crate) sync_same: &'static str,
	/// 同期セットの「登録を保存しました。」の表示です
	pub(crate) sync_saved: &'static str,
	/// 同期セットの「同期が完了しました。」の表示です
	pub(crate) sync_complete: &'static str,
	/// 同期セットの「中止しました。反映済みの変更は残ります。」の表示です
	pub(crate) sync_stopped: &'static str,
	/// 同期セットの「名前と異なる2つの絶対パスを指定し、重複を避けてください。」の表示です
	pub(crate) sync_invalid: &'static str,
	/// 同期セットの「差分を確認できません。パス、アクセス権、リンク、フォルダーの重複を確認してください。」の表示です
	pub(crate) sync_failed: &'static str,
	/// 同期セットの「同期を停止しました。反映済みの変更は残ります。差分を再確認してください。」の表示です
	pub(crate) sync_write_error: &'static str,
	/// 同期セットの「登録の読み書きに失敗しました。同期セットを開き直してください。」の表示です
	pub(crate) sync_catalog_error: &'static str,
	/// 同期セットの「同期先だけにある項目は、実行確認後に完全に削除されます。」の表示です
	pub(crate) sync_warning: &'static str,
	/// 同期セットの「比較後に変更がありました。差分を再確認してください。」の表示です
	pub(crate) sync_changed: &'static str,
	/// サムネイル一覧のタイトルとメニュー項目です
	pub(crate) gallery_title: &'static str,
	/// サムネイル一覧のアクセスキー付き操作名
	pub(crate) gallery_menu: &'static str,
	/// 読み込めなかった画像の表示です
	pub(crate) gallery_failed: &'static str,
	/// 縮小画像を用意している間の表示です
	pub(crate) gallery_loading: &'static str,
	/// 「画像を読み込んでいます…」の表示文言
	pub(crate) viewer_loading: &'static str,
	/// 「画像を読み込めませんでした。」の表示文言
	pub(crate) viewer_failed: &'static str,
	/// 「左回転」の表示文言
	pub(crate) viewer_left: &'static str,
	/// 「右回転」の表示文言
	pub(crate) viewer_right: &'static str,
	/// 「縮小」の表示文言
	pub(crate) viewer_out: &'static str,
	/// 「拡大」の表示文言
	pub(crate) viewer_in: &'static str,
	/// 「全体表示」の表示文言
	pub(crate) viewer_fit: &'static str,
	/// 「印刷…」の表示文言
	pub(crate) viewer_print: &'static str,
	/// 「印刷中…」の表示文言
	pub(crate) viewer_printing: &'static str,
	/// 「印刷できませんでした。」の表示文言
	pub(crate) viewer_print_failed: &'static str,
	/// 「印刷を送信しました。」の表示文言
	pub(crate) viewer_printed: &'static str,
	/// 「閉じる」の表示文言
	pub(crate) viewer_close: &'static str,
	/// 「ファイルを開けませんでした。既定のアプリとファイルの場所を確認してください。」の表示文言
	pub(crate) open_failed: &'static str,
	/// 削除操作のメニュー表示
	pub(crate) context_recycle: &'static str,
	/// ごみ箱に移動 の表示文言
	pub(crate) recycle_title: &'static str,
	/// 「{name}」をごみ箱に移動しますか？ の表示文言
	pub(crate) recycle_one: &'static str,
	/// 選択した {count} 件をごみ箱に移動しますか？ の表示文言
	pub(crate) recycle_many: &'static str,
	/// ごみ箱への移動を完了できませんでした。完全削除は行いません。 の表示文言
	pub(crate) recycle_error: &'static str,
	/// 読み取り専用の削除確認です
	pub(crate) delete_readonly: &'static str,
	/// 今回の一件だけの承認です
	pub(crate) delete_once: &'static str,
	/// 今回の読み取り専用全件の承認です
	pub(crate) delete_all: &'static str,
	/// 使用中の案内です
	pub(crate) delete_locked: &'static str,
	/// 削除の再試行です
	pub(crate) delete_retry: &'static str,
	/// 同名競合による委譲です
	pub(crate) shell_conflict: &'static str,
	/// 経路情報の上限による委譲です
	pub(crate) shell_limit: &'static str,
	/// 特殊な属性または形式による委譲です
	pub(crate) shell_special: &'static str,
	/// ローカルの完全削除確認の題名
	pub(crate) local_delete_title: &'static str,
	/// 一件の完全削除確認です
	pub(crate) local_delete_one: &'static str,
	/// 複数件の完全削除確認です
	pub(crate) local_delete_many: &'static str,
	/// 完全削除の失敗を通知します
	pub(crate) local_delete_error: &'static str,
	/// ネットワーク上の削除確認の題名
	pub(crate) network_delete_title: &'static str,
	/// 単一項目の完全削除の警告
	pub(crate) network_delete_one: &'static str,
	/// 複数項目の完全削除の警告
	pub(crate) network_delete_many: &'static str,
	/// 共有先の削除が一部または全部失敗した場合の表示
	pub(crate) network_delete_error: &'static str,
	/// 圧縮 の表示文言
	pub(crate) options_zip: &'static str,
	/// 圧縮レベル の表示文言
	pub(crate) zip_level: &'static str,
	/// 無圧縮 の表示文言
	pub(crate) zip_level_none: &'static str,
	/// 速度優先 の表示文言
	pub(crate) zip_level_fast: &'static str,
	/// 標準 の表示文言
	pub(crate) zip_level_standard: &'static str,
	/// 高圧縮 の表示文言
	pub(crate) zip_level_high: &'static str,
	/// フォルダを1件圧縮するとき、ZIP にそのフォルダを含める の表示文言
	pub(crate) zip_include_root: &'static str,
	/// 圧縮レベルと、フォルダを1件圧縮するときの構成を指定できます。 の表示文言
	pub(crate) zip_help: &'static str,
	/// zip.ini を読み込めないため、圧縮設定の変更は今回のみ有効です。 の表示文言
	pub(crate) zip_error: &'static str,
	/// アーカイブの内容 の表示文言
	pub(crate) archive_title: &'static str,
	/// アーカイブを読み込んでいます… の表示文言
	pub(crate) archive_loading: &'static str,
	/// アーカイブを読み込めませんでした。 の表示文言
	pub(crate) archive_failed: &'static str,
	/// ファイルの分割・結合画面のタイトル
	pub(crate) parts_title: &'static str,
	/// ファイルの分割操作名
	pub(crate) parts_split: &'static str,
	/// ファイルの結合操作名
	pub(crate) parts_merge: &'static str,
	/// 分割後の1ファイルあたりのサイズの見出し
	pub(crate) parts_size: &'static str,
	/// 分割ファイルの保存場所と名前の形式を示す案内
	pub(crate) parts_hint: &'static str,
	/// 分割時に復元用のバッチファイルを作成するチェックボックスの表示名
	pub(crate) parts_restore_bat: &'static str,
	/// 一覧の順序でファイルを連結する場合の案内
	pub(crate) parts_merge_hint: &'static str,
	/// 番号順に分割ファイルを復元する場合の案内
	pub(crate) parts_order: &'static str,
	/// 分割・結合処理中の状態表示
	pub(crate) parts_busy: &'static str,
	/// 分割数の入力欄名
	pub(crate) parts_count: &'static str,
	/// 入力した分割数で分割できない状態
	pub(crate) parts_unavailable: &'static str,
	/// 元のファイルが分割できないサイズの場合の案内
	pub(crate) parts_tiny: &'static str,
	/// 分割数の入力範囲と元ファイルのバイト数による制約の案内
	pub(crate) parts_invalid: &'static str,
	/// 分割ファイルに欠番や混在がある場合の案内
	pub(crate) parts_incomplete: &'static str,
	/// 出力先に同名の分割ファイルがある場合の案内
	pub(crate) parts_exists: &'static str,
	/// ファイルの分割・結合に失敗した場合の案内
	pub(crate) parts_failed: &'static str,
	/// ファイルの分割・結合の完了通知
	pub(crate) parts_done: &'static str,
	/// PDFを分割
	pub(crate) pdf_split: &'static str,
	/// PDFを結合
	pub(crate) pdf_merge: &'static str,
	/// ページ範囲（空欄で1ページずつ分割）
	pub(crate) pdf_split_hint: &'static str,
	/// 例　1-3,4-6,8 と入力すると、3つのPDFを作成します
	pub(crate) pdf_split_example: &'static str,
	/// 上から順に結合します。ファイルを選んで順序を変更できます
	pub(crate) pdf_merge_hint: &'static str,
	/// 元のフォルダーに新しい名前で保存します
	pub(crate) pdf_output_hint: &'static str,
	/// PDFを作成中…
	pub(crate) pdf_pages_busy: &'static str,
	/// PDFを作成できません。ページ範囲、署名、暗号化、出力先を確認してください
	pub(crate) pdf_pages_failed: &'static str,
	/// 一時ファイルを開きます。変更は書庫に反映されません
	pub(crate) archive_viewing: &'static str,
	/// 直接開けない形式です。コピーしてから開いてください
	pub(crate) archive_unsupported: &'static str,
	/// 選択したファイルを準備中…
	pub(crate) archive_opening: &'static str,
	/// 書庫操作の「アーカイブのパスワード」に使用します
	pub(crate) archive_password: &'static str,
	/// 書庫操作の「パスワードの確認」に使用します
	pub(crate) archive_confirm_password: &'static str,
	/// 書庫操作の「パスワードが違うか、書庫が破損しています。再入力してください。」に使用します
	pub(crate) archive_wrong_password: &'static str,
	/// 書庫操作の「ZIP は半角英数字・記号・空白で1～99文字。ファイル名は暗号化されません。」に使用します
	pub(crate) archive_zip_hint: &'static str,
	/// 書庫操作の「パスワードが空欄または一致しません。」に使用します
	pub(crate) archive_mismatch: &'static str,
	/// 書庫操作の「パスワード付き」に使用します
	pub(crate) archive_protected: &'static str,
	/// 暗号化の対象がファイルの内容に限られることを案内します
	pub(crate) archive_names_visible: &'static str,
	/// コピー の表示文言
	pub(crate) archive_copy: &'static str,
	/// アーカイブ内のツリーの名前列に使う見出しです
	pub(crate) archive_path: &'static str,
	/// 閉じる の表示文言
	pub(crate) archive_close: &'static str,
	/// {count} 件 の表示文言
	pub(crate) archive_items: &'static str,
	/// 項目を選択してください。 の表示文言
	pub(crate) archive_empty: &'static str,
	/// クリップボードまたはファイルにアクセスできない場合の案内
	pub(crate) context_denied: &'static str,
	/// 一覧の全選択
	pub(crate) context_all: &'static str,
	/// コピー(&C) の表示文言
	pub(crate) context_copy: &'static str,
	/// フルパスを通常テキストとして複製する操作です
	pub(crate) context_copy_path: &'static str,
	/// 選択ファイルの先頭に日付を付けます
	pub(crate) context_add_date: &'static str,
	/// 送る
	pub(crate) context_send_to: &'static str,
	/// デスクトップ（ショートカットを作成）
	pub(crate) context_desktop: &'static str,
	/// スタートにピン留め
	pub(crate) context_pin_start: &'static str,
	/// デスクトップにショートカットを作成しました
	pub(crate) context_desktop_done: &'static str,
	/// Windows にスタートへのピン留めを依頼しました
	pub(crate) context_pin_requested: &'static str,
	/// ピン留めできませんでした。既にピン留めされているか、Windows がこの操作に対応していません
	pub(crate) context_pin_failed: &'static str,
	/// ピン留めに失敗し、作成したリンクの後始末も完了しなかった場合の案内です
	pub(crate) context_pin_cleanup: &'static str,
	/// 選択パスの転送が完了したことを示します
	pub(crate) context_path_copied: &'static str,
	/// 切り取り(&T) の表示文言
	pub(crate) context_cut: &'static str,
	/// 貼り付け(&P) の表示文言
	pub(crate) context_paste: &'static str,
	/// 圧縮(&Z) の表示文言
	pub(crate) context_compress: &'static str,
	/// 解凍(&X) の表示文言
	pub(crate) context_extract: &'static str,
	/// 書庫を作成している間の案内です
	pub(crate) archive_compressing: &'static str,
	/// 書庫を展開している間の案内です
	pub(crate) archive_extracting: &'static str,
	/// 完全削除の進捗画面の表題です
	pub(crate) deleting: &'static str,
	/// 完全削除で処理済みの件数です
	pub(crate) delete_completed: &'static str,
	/// プロパティ(&R) の表示文言
	pub(crate) context_properties: &'static str,
	/// ツリーの対象を現在のペインで開きます
	pub(crate) context_open: &'static str,
	/// ツリーの対象を別のタブで開きます
	pub(crate) context_open_tab: &'static str,
	/// PC またはドライブをエクスプローラーで開きます
	pub(crate) context_explorer: &'static str,
	/// BitLocker のロック解除を依頼します
	pub(crate) context_unlock: &'static str,
	/// 機器の取り出しを依頼します
	pub(crate) context_eject: &'static str,
	/// ドライブを取り外せないときの案内です
	pub(crate) context_eject_failed: &'static str,
	/// 新規作成のサブメニュー
	pub(crate) context_new: &'static str,
	/// 一覧の余白から現在のフォルダをお気に入りへ登録する操作名
	pub(crate) context_favorite_add: &'static str,
	/// フォルダーの作成操作
	pub(crate) create_folder: &'static str,
	/// テキスト文書の作成操作
	pub(crate) create_text: &'static str,
	/// フォルダー名の基部
	pub(crate) folder_stem: &'static str,
	/// 拡張子を除くテキスト文書名の基部
	pub(crate) text_stem: &'static str,
	/// Windows 標準メニュー(&W) の表示文言
	pub(crate) context_native: &'static str,
	/// ファイル操作を処理中です。 の表示文言
	pub(crate) context_busy: &'static str,
	/// 貼り付け完了後に改めて終了するよう促す案内です
	pub(crate) paste_exit_blocked: &'static str,
	/// コピー中と中止方法の案内です
	pub(crate) copy_progress: &'static str,
	/// 通常コピーの進捗画面のタイトルです
	pub(crate) copy_title: &'static str,
	/// サイズと日時が一致するファイルを省く選択肢です
	pub(crate) copy_resume: &'static str,
	/// 通信復旧待ちの案内です
	pub(crate) copy_retry: &'static str,
	/// 失敗一覧の表題です
	pub(crate) copy_failed: &'static str,
	/// コピー対象の列挙中の案内です
	pub(crate) copy_preparing: &'static str,
	/// コピー先のフォルダ作成中の案内です
	pub(crate) copy_folders: &'static str,
	/// 開始時に選んだコピー先の見出しです
	pub(crate) copy_destination: &'static str,
	/// 中止処理中の案内です
	pub(crate) copy_stopping: &'static str,
	/// コピー中止後の案内です
	pub(crate) copy_cancelled: &'static str,
	/// コピー完了の案内です
	pub(crate) copy_finished: &'static str,
	/// ファイル操作を完了できませんでした。 の表示文言
	pub(crate) context_error: &'static str,
	/// コピーする項目をクリップボードに保存しました。 の表示文言
	pub(crate) context_copied: &'static str,
	/// 移動する項目をクリップボードに保存しました。 の表示文言
	pub(crate) context_cut_ready: &'static str,
	/// 出力先に同じ名前の項目があります。上書きしませんでした。 の表示文言
	pub(crate) context_exists: &'static str,
	/// ファイル名から取得した保存用識別子
	pub(crate) code: &'static str,
	/// HTML 編集画面へ渡す操作名と訳文です
	pub(crate) web: &'static [(&'static str, &'static str)],
	/// ショートカットキー(&K) の表示用文字列
	pub(crate) menu_keys: &'static str,
	/// ショートカット設定のタイトル
	pub(crate) key_title: &'static str,
	/// 割り当てを確定するボタンの表示名
	pub(crate) key_ok: &'static str,
	/// 変更する欄をクリックしてキーを押してください。Delete で解除できます。 の表示用文字列
	pub(crate) key_help: &'static str,
	/// 他の操作と重複するか、使用できないキーです。 の表示用文字列
	pub(crate) key_conflict: &'static str,
	/// 初期設定に戻す の表示用文字列
	pub(crate) key_reset: &'static str,
	/// キャンセル の表示用文字列
	pub(crate) key_cancel: &'static str,
	/// shortcuts.ini を読み込めないため、変更は今回のみ有効です。 の表示用文字列
	pub(crate) key_error: &'static str,
	/// 移動できません。フォルダのパスを確認してください。 の表示用文字列
	pub(crate) address_error: &'static str,
	/// 日本語 の表示用文字列
	pub(crate) language: &'static str,
	/// 空き容量 の表示用文字列
	pub(crate) free_space: &'static str,
	/// 作成日時 の表示用文字列
	pub(crate) created: &'static str,
	/// ファイルの説明 の表示用文字列
	pub(crate) description: &'static str,
	/// 会社名 の表示用文字列
	pub(crate) company: &'static str,
	/// ファイル バージョン の表示用文字列
	pub(crate) version: &'static str,
	/// ヘルプ(&H) の表示用文字列
	pub(crate) menu_help: &'static str,
	/// バージョン情報(&A)... の表示用文字列
	pub(crate) menu_about: &'static str,
	/// バージョン情報 の表示用文字列
	pub(crate) about_title: &'static str,
	/// 公開版 の表示用文字列
	pub(crate) about_public: &'static str,
	/// 開発版 の表示用文字列
	pub(crate) about_dev: &'static str,
	/// 発行元 の表示用文字列
	pub(crate) about_publisher: &'static str,
	/// ライセンス の表示用文字列
	pub(crate) about_license: &'static str,
	/// 設定(&S) の表示用文字列
	pub(crate) menu_settings: &'static str,
	/// フォントサイズ の表示用文字列
	pub(crate) font_size: &'static str,
	/// font.ini を読み込めません。文字サイズの変更は今回のみ有効です。 の表示用文字列
	pub(crate) font_error: &'static str,
	/// 名前の変更 の表示用文字列
	pub(crate) rename: &'static str,
	/// 名前を変更するファイルを選択してください。 の表示用文字列
	pub(crate) rename_no_selection: &'static str,
	/// Enter で名前を確定、Esc で取り消します。 の表示用文字列
	pub(crate) rename_edit: &'static str,
	/// この名前は使用できません。 の表示用文字列
	pub(crate) rename_invalid: &'static str,
	/// 同じ名前の項目があります。上書きしませんでした。 の表示用文字列
	pub(crate) rename_exists: &'static str,
	/// 名前を変更できませんでした。 の表示用文字列
	pub(crate) rename_failed: &'static str,
	/// 名前を変更しています… の表示用文字列
	pub(crate) rename_pending: &'static str,
	/// 名前を変更しました。 の表示用文字列
	pub(crate) rename_done: &'static str,
	/// 名前の変更を取り消しました。 の表示用文字列
	pub(crate) rename_cancelled: &'static str,
	/// ファイル(&F) の表示用文字列
	pub(crate) menu_file: &'static str,
	/// 表示(&V) の表示用文字列
	pub(crate) menu_view: &'static str,
	/// お気に入り画面の「お気に入り(&B)」に対応する表示
	pub(crate) menu_favorites: &'static str,
	/// お気に入り画面の「現在のフォルダを追加(&D)...」に対応する表示
	pub(crate) favorite_add_menu: &'static str,
	/// お気に入り画面の「お気に入りの管理(&M)...」に対応する表示
	pub(crate) favorite_manage_menu: &'static str,
	/// お気に入り画面の「お気に入りの追加」に対応する表示
	pub(crate) favorite_add_title: &'static str,
	/// お気に入り画面の「お気に入りの管理」に対応する表示
	pub(crate) favorite_manage: &'static str,
	/// お気に入り画面の「お気に入り」に対応する表示
	pub(crate) favorite_list: &'static str,
	/// お気に入り画面の「フォルダのパス」に対応する表示
	pub(crate) favorite_path: &'static str,
	/// お気に入り画面の「所属グループ」に対応する表示
	pub(crate) favorite_parent: &'static str,
	/// お気に入り画面の「最上位」に対応する表示
	pub(crate) favorite_root: &'static str,
	/// お気に入り画面の「新しいお気に入り」に対応する表示
	pub(crate) favorite_new: &'static str,
	/// お気に入り画面の「新規グループ」に対応する表示
	pub(crate) favorite_group: &'static str,
	/// お気に入り画面の「変更を反映」に対応する表示
	pub(crate) favorite_apply: &'static str,
	/// お気に入り画面の「上へ」に対応する表示
	pub(crate) favorite_up: &'static str,
	/// お気に入り画面の「下へ」に対応する表示
	pub(crate) favorite_down: &'static str,
	/// お気に入り画面の「削除」に対応する表示
	pub(crate) favorite_delete: &'static str,
	/// お気に入り画面の「保存」に対応する表示
	pub(crate) favorite_save: &'static str,
	/// お気に入り画面の「「保存」で一覧と入力中の変更を確定します。」に対応する表示
	pub(crate) favorite_hint: &'static str,
	/// お気に入り画面の「選んだ項目と配下の登録を削除しますか？ 実際のファイルやフォルダは残ります。」に対応する表示
	pub(crate) favorite_confirm: &'static str,
	/// お気に入り画面の「名前とフォルダの絶対パスを確認してください。上限は16階層、1,000件です。」に対応する表示
	pub(crate) favorite_invalid: &'static str,
	/// お気に入り画面の「同じグループに同名の項目があります。」に対応する表示
	pub(crate) favorite_duplicate: &'static str,
	/// お気に入り画面の「お気に入りを読み込めません。元の設定を保護するため変更を停止しました。」に対応する表示
	pub(crate) favorite_error: &'static str,
	/// お気に入り画面の「お気に入りを保存できませんでした。保存先や他のウィンドウでの変更を確認してください。」に対応する表示
	pub(crate) favorite_save_error: &'static str,
	/// お気に入り画面の「お気に入りを保存中です。」に対応する表示
	pub(crate) favorite_busy: &'static str,
	/// お気に入りの編集内容を破棄する前の確認文
	pub(crate) favorite_discard: &'static str,
	/// 言語(&L) / Language の表示用文字列
	pub(crate) menu_language: &'static str,
	/// ファイルメニューの更新確認コマンド名
	pub(crate) update_check: &'static str,
	/// 更新確認とインストールのダイアログ名
	pub(crate) update_title: &'static str,
	/// 最新版の番号を `{version}` に差し込むダウンロード確認文
	pub(crate) update_offer: &'static str,
	/// 利用可能な更新がない場合の通知
	pub(crate) update_current: &'static str,
	/// 更新処理に失敗した場合の通知
	pub(crate) update_failed: &'static str,
	/// 開発版で利用する GitHub CLI の導入と認証の案内
	pub(crate) update_gh: &'static str,
	/// 更新の有無を確認している間の表示
	pub(crate) update_checking: &'static str,
	/// インストーラーのダウンロードと検証中の表示
	pub(crate) update_downloading: &'static str,
	/// 検証完了後にアプリの終了とインストール開始を確認する文言
	pub(crate) update_ready: &'static str,
	/// 実行中の処理が完了してから更新するよう案内する通知
	pub(crate) update_busy: &'static str,
	/// 終了(&X) の表示用文字列
	pub(crate) exit: &'static str,
	/// 上へ の表示用文字列
	pub(crate) up: &'static str,
	/// 更新 の表示用文字列
	pub(crate) refresh: &'static str,
	/// 新しいタブ の表示用文字列
	pub(crate) new_tab: &'static str,
	/// タブを閉じる の表示用文字列
	pub(crate) close_tab: &'static str,
	/// 現在のタブのロック状態を切り替える操作
	pub(crate) lock_tab: &'static str,
	/// ロック状態を復元できず、元の保存先を保護しているときの案内
	pub(crate) lock_error: &'static str,
	/// 左右に分割 の表示用文字列
	pub(crate) columns: &'static str,
	/// 上下に分割 の表示用文字列
	pub(crate) rows: &'static str,
	/// 増やす の表示用文字列
	pub(crate) more: &'static str,
	/// ダークモード切替の表示名です
	pub(crate) dark_mode: &'static str,
	/// 減らす の表示用文字列
	pub(crate) less: &'static str,
	/// アドレス の表示用文字列
	pub(crate) address: &'static str,
	/// ドライブ の表示用文字列
	pub(crate) drives: &'static str,
	/// フォルダ の表示用文字列
	pub(crate) folders: &'static str,
	/// 名前 の表示用文字列
	pub(crate) name: &'static str,
	/// サイズ の表示用文字列
	pub(crate) size: &'static str,
	/// 項目の種類 の表示用文字列
	pub(crate) kind: &'static str,
	/// 更新日時 の表示用文字列
	pub(crate) modified: &'static str,
	/// フォルダー の表示用文字列
	pub(crate) folder: &'static str,
	/// ファイル の表示用文字列
	pub(crate) file: &'static str,
	/// 件 の表示用文字列
	pub(crate) items: &'static str,
	/// 表示上限 の表示用文字列
	pub(crate) limit: &'static str,
	/// 設定画面の「設定」の表示
	pub(crate) options_title: &'static str,
	/// 設定画面の「設定の対象(&L)」の表示
	pub(crate) options_target: &'static str,
	/// 設定画面の「表示」の表示
	pub(crate) options_display: &'static str,
	/// 設定画面の「フォント」の表示
	pub(crate) options_font: &'static str,
	/// 設定画面の「ファイル一覧」の表示
	pub(crate) options_list: &'static str,
	/// 設定画面の「リセット(&R)」の表示
	pub(crate) options_reset: &'static str,
	/// 設定画面の「ヘルプ(&H)」の表示
	pub(crate) options_help: &'static str,
	/// 設定画面の「リセットで文字サイズと表示上限を初期値に戻します。変更は OK を押すと反映されます。」の表示
	pub(crate) options_guide: &'static str,
	/// 設定画面の「表示上限」の表示
	pub(crate) options_limit: &'static str,
	/// 一覧の表示上限の入力範囲を示す案内。`{max}` を上限値に置き換えます
	pub(crate) limit_help: &'static str,
	/// 一覧の表示上限の入力エラー。`{max}` を上限値に置き換えます
	pub(crate) limit_invalid: &'static str,
	/// 表示上限の設定を読み込めず、元の保存先を保護しているときの案内
	pub(crate) listing_error: &'static str,
	/// 読み込み中… の表示用文字列
	pub(crate) loading: &'static str,
	/// 読み込み失敗。フォルダを確認して「更新」を押してください。 の表示用文字列
	pub(crate) error: &'static str,
	/// 配置を保存できません。設定ファイル layout.ini を確認してください。 の表示用文字列
	pub(crate) settings_error: &'static str,
	/// 作業セット欄の表示名です
	pub(crate) workset_label: &'static str,
	/// 現在の状態を作業セットとして登録するボタンの表示名です
	pub(crate) workset_add: &'static str,
	/// 選択中の作業セットに現在の配置を保存するボタン名
	pub(crate) workset_update: &'static str,
	/// 作業セットの更新確認画面のタイトル
	pub(crate) workset_update_title: &'static str,
	/// 更新する登録名を {name} に差し込む確認文
	pub(crate) workset_update_confirm: &'static str,
	/// 作業セットの名前を入力する画面のタイトルです
	pub(crate) workset_add_title: &'static str,
	/// 作業セット名の入力欄を示します
	pub(crate) workset_name: &'static str,
	/// 作業セット名が空、長すぎる場合や制御文字を含む場合の案内です
	pub(crate) workset_invalid: &'static str,
	/// 既存の作業セットと名前が重複した場合の案内です
	pub(crate) workset_duplicate: &'static str,
	/// 作業セットの削除を確認する画面のタイトルです
	pub(crate) workset_delete_title: &'static str,
	/// 削除確認の文言です。`{name}` を対象の作業セット名に置き換えます
	pub(crate) workset_delete_confirm: &'static str,
	/// 作業セットの保存前に問題が発生した場合の案内です
	pub(crate) workset_error: &'static str,
	/// 作業セットの登録件数が上限に達した場合の案内です
	pub(crate) workset_full: &'static str,
}

static CATALOG: &[Labels] = include!(concat!(env!("OUT_DIR"), "/languages.rs"));

/// 一覧の位置はこのビルド内でだけ有効で、保存にはコードを使います
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Language(usize);

impl Language {
	/// 生成時に日本語を先頭に固定します
	pub(crate) const JAPANESE: Self = Self(0);
	//------------------------------------------------------------------------------
	/** 保存済みの code を照合し、未収録なら None を返します */
	//------------------------------------------------------------------------------
	pub(crate) fn parse(code: &str) -> Option<Self> {
		CATALOG.iter().position(|l| l.code == code).map(Self)
	}
	//------------------------------------------------------------------------------
	/** 設定に保存できる識別子を返します */
	//------------------------------------------------------------------------------
	pub(crate) fn code(self) -> &'static str {
		self.labels().code
	}
	//------------------------------------------------------------------------------
	/** この言語の静的な翻訳一覧を返します */
	//------------------------------------------------------------------------------
	pub(crate) fn labels(self) -> &'static Labels {
		&CATALOG[self.0]
	}
	//------------------------------------------------------------------------------
	/** メニュー表示と操作番号の照合に同じ順序を使います */
	//------------------------------------------------------------------------------
	pub(crate) fn all() -> impl Iterator<Item = Self> {
		(0..CATALOG.len()).map(Self)
	}
}

# HayateFiler プライバシーポリシー / Privacy Policy

[日本語](#ja) · [English](#en)

<a id="ja"></a>

## 日本語

最終更新日 2026年12月26日

このポリシーは、EnterSystem Co., Ltd.（以下「当社」）が提供する Windows 版 HayateFiler に適用されます。

HayateFiler はアカウント登録なしで使えます。ファイルの閲覧、編集、検索、容量分析、スクリーンショットの処理はお使いの PC で行います。当社は、アプリの利用状況を広告やアクセス解析のために収集せず、利用者の個人情報を販売しません。ファイルの内容や接続パスワードが当社に自動送信されることはありません。

### PC に保存される情報

- **設定と履歴**　次回も同じ環境で使えるよう、表示設定、ロックしたタブ、お気に入り、作業セット、同期先、接続履歴などを Windows ユーザーごとに `%LOCALAPPDATA%\HayateFiler` に保存します。フォルダのパス、ホスト名、ユーザー名などが含まれる場合があります。
- **接続情報**　保存を選んだパスワードや SSH 秘密鍵のパスフレーズは、Windows のデータ保護機能（DPAPI）で暗号化し、上記フォルダ内の `ftp-passwords` に保存します。秘密鍵はファイルの場所を登録します。Windows アカウントを共有する場合は、他の利用者も保存済みの認証情報を使える可能性があります。
- **作業用データ**　書庫内のファイルを開くと、一時ファイルが作成されます。PDF 表示や HTML プレビューに使用する Microsoft Edge WebView2 は、キャッシュなどを PC に保存する場合があります。コピーした内容は Windows のクリップボード設定に応じて履歴に残ったり、他の端末と同期されたりする場合があります。

### Hayate Notes（試用版）

ノートの本文、画像、添付ファイル、OneNote から取り込んだ内容は、選択した同期フォルダに保存されます。OneDrive、Google Drive、Dropbox の同期アプリを使うと、各サービスの設定に従って内容が同期されます。共有相手は、アクセス権に応じて添付ファイルやノート内のごみ箱も閲覧できる場合があります。共有前にフォルダの内容とアクセス権を確認してください。

### 外部との通信

- **更新確認**　起動時と手動での更新確認時に、GitHub に公開リリース情報を問い合わせます。利用者が承認するとインストーラーをダウンロードします。GitHub や配信事業者には IP アドレスやリクエスト情報が伝わります。[GitHub のプライバシー声明](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement)をご覧ください。
- **共有フォルダ、同期、ファイル転送、SSH**　指定した接続先に、操作に必要な認証情報、パス、ファイルの内容、端末で入力したコマンドなどが送信されます。保存したネットワークフォルダのタブを復元する際にも接続が発生する場合があります。接続先での記録や保管は、その管理者の方針に従います。平文 FTP ではパスワードやファイルが暗号化されないため、可能な限り FTPS または SFTP をお使いください。
- **外部アプリとサービス**　関連付けられたアプリでファイルを開く場合や外部リンクを開く場合、そのアプリやサービスのプライバシーポリシーが適用されます。[Microsoft のプライバシー声明](https://privacy.microsoft.com/privacystatement)もご参照ください。

### バックアップ、管理、削除

通常の設定エクスポートには、お気に入りや同期先のパスが含まれます。FTP・SSH の登録先やパスワードは含まれません。「設定のエクスポート（FTP・SSHを含む）」を選ぶと、登録先、保存済みのパスワードやパスフレーズも含めてバックアップ全体を暗号化します。秘密鍵ファイル本体は含まれません。バックアップとそのパスワードは別々に安全に保管してください。

登録先の変更や削除はサイトマネージャーで行えます。設定はアンインストール後も残ります。**保存した設定と認証情報をすべて消す場合**は、必要な情報を退避し、HayateFiler を完全に終了してから `%LOCALAPPDATA%\HayateFiler` を削除してください。この操作で設定は元に戻せなくなります。別の場所に保存したバックアップ、出力ファイル、転送先のデータは個別に管理してください。

### お問い合わせと改定

お問い合わせや情報の訂正・削除に関するご相談は [GitHub Issues](https://github.com/EnterOgawa/hayate-filer/issues) で受け付けます。**投稿は公開されます。** パスワード、秘密鍵、個人情報、機密ファイルは投稿しないでください。投稿内容とアカウント名は GitHub 上に残る場合があります。ポリシーを変更した場合は、このページの内容と最終更新日を更新します。

---

<a id="en"></a>

## English

Last updated December 26, 2026

This policy applies to HayateFiler for Windows, provided by EnterSystem Co., Ltd. (“we”).

HayateFiler requires no app account. Your PC handles file viewing, editing, search, storage analysis and screenshot processing. We do not collect app usage data for advertising or analytics, sell personal information, or automatically send your file contents or connection passwords to our servers.

### Information stored on your PC

- **Settings and history.** To restore your workspace, HayateFiler saves display preferences, locked tabs, favorites, worksets, sync destinations and connection history in `%LOCALAPPDATA%\HayateFiler` for each Windows user. These records may include folder paths, hostnames and usernames.
- **Credentials.** If you choose to save passwords or SSH key passphrases, HayateFiler encrypts them using Windows Data Protection API (DPAPI) and stores them in the `ftp-passwords` subfolder. It records the path to your private key file. Anyone sharing your Windows account may be able to use your saved credentials.
- **Working data.** Opening a file inside an archive creates a temporary copy. Microsoft Edge WebView2, used for PDF viewing and HTML previews, may store cached data on your PC. Depending on your Windows clipboard settings, copied content may remain in clipboard history or sync to other devices.

### Hayate Notes (preview)

Notes, images, attachments and content imported from OneNote are stored in the sync folder you select. The OneDrive, Google Drive or Dropbox desktop app syncs that folder according to your settings. People with access to the folder may also have access to attachments and the notebook’s trash. Review the folder contents and permissions before sharing.

### Network connections

- **Updates.** At startup and when you check manually, HayateFiler requests public release information from GitHub. It downloads the installer with your approval. GitHub and its delivery providers receive your IP address and request information. See the [GitHub General Privacy Statement](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement).
- **Network shares, sync, transfers and SSH.** The server you choose receives the information needed for the operation, such as authentication data, paths, file contents and terminal commands. Restoring saved tabs for network folders may also connect to those servers. Server administrators determine what they log and retain. Plain FTP sends passwords and files without encryption. Use FTPS or SFTP whenever possible.
- **External apps and services.** When you open files in associated apps or follow external links, the respective apps’ and services’ privacy policies apply. See also the [Microsoft Privacy Statement](https://privacy.microsoft.com/privacystatement).

### Backups, controls and deletion

A standard settings export includes paths such as favorites and sync destinations. It excludes registered FTP and SSH sites and passwords. If you choose to include FTP and SSH information, HayateFiler encrypts the entire backup, including registered sites, saved passwords and passphrases. Private key files are excluded. Keep backups and their passwords secure and separate.

You can edit or remove registered sites in Site Manager. Settings remain after uninstallation. **To erase all saved settings and credentials**, back up anything you need, exit HayateFiler completely and delete `%LOCALAPPDATA%\HayateFiler`. This permanently removes the stored settings. Manage backups, output files stored elsewhere and data on remote servers separately.

### Contact and changes

For questions or requests to correct or delete information, contact us through [GitHub Issues](https://github.com/EnterOgawa/hayate-filer/issues). **Posts are public.** Do not post passwords, private keys, personal information or confidential files. Your posts and account name may remain visible on GitHub. When this policy changes, we will update this page and the date above.

<p align="center">
  <img src="assets/logo.svg" alt="Memocampus" width="320">
</p>

<p align="center">
  <img src="assets/copy.svg" alt="No More Bookmarks." width="480">
</p>

<p align="center"><strong>日本語</strong> | <a href="README.en.md">English</a></p>

[![CI](https://github.com/motoki-kentaro/Memocampus/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/motoki-kentaro/Memocampus/actions/workflows/ci.yml?query=branch%3Amain)
[![Rust Native](https://img.shields.io/badge/Rust%20Native-B7410E?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![MCP Server](https://img.shields.io/badge/MCP%20Server-000000?style=flat-square&logo=modelcontextprotocol&logoColor=white)](https://modelcontextprotocol.io/)
[![Chrome MV3](https://img.shields.io/badge/Chrome%20MV3-4285F4?style=flat-square&logo=googlechrome&logoColor=white)](https://developer.chrome.com/docs/extensions/develop/migrate/what-is-mv3)
[![SQLCipher](https://img.shields.io/badge/SQLCipher-003B57?style=flat-square&logo=sqlite&logoColor=white)](https://www.zetetic.net/sqlcipher/)

Windows版Google Chromeで見たWebページ・画像・ページの原本を、あなたのPC上の「Vault」に記録し、あとから検索・再発見するためのツールです。閲覧情報をユーザー自身が管理し、特定のAIサービスに依存しないことを大切にしています。

> [!IMPORTANT]
> v0.2.0では、Chrome ProfileごとのVault、複数のMCP Instance、Instance単位の公開承認とHTTP Bearer Token認証を導入しました。Windows版は[GitHub Releases](https://github.com/motoki-kentaro/Memocampus/releases)、拡張機能は[Chrome Web Store](https://chromewebstore.google.com/detail/memocampus/cdklofjfcjagkaclekmicliailmlnfla)から入手し、拡張機能v0.2.1にはWindowsアプリv0.2.0を使用してください。v0.1.0からの上書きアップグレードはサポートされません（[9章](#9-v010からの移行とアンインストール)）。

## 1. Memocampusとは

- **自動の記録**：Chromeで開いたページのURL・タイトル・日時をVaultに記録します。記録は、初回セットアップで「記憶を開始する」を押すまで始まりません。
- **手動の保存**：右クリックメニューから、画像やページ全体（MHTML形式）をVaultに保存できます。
- **検索と振り返り**：サイドパネルとHistoryページで、記録をURL・タイトル・日付から探せます。
- **ローカルに保存**：記録はあなたのPC上のVault（SQLiteファイル）に保存されます。Vaultは既定で暗号化します。
- **Chrome ProfileごとのVault**：各Chrome Profileで別々のActive Vaultを選びます。Vaultはユーザーが選択し、見つからないVaultを自動作成しません。同じVaultを複数Profileで同時に使うことはできません。
- **AIとの連携（任意）**：あなたが承認した場合に限り、MCPクライアント（Claude DesktopなどのAIアプリ）がVaultの一部を読み取れます。承認しなければ、MCPクライアントに記録を渡すことはありません。
- **複数MCP Instance**：Windows TrayでInstanceごとにVault Targetと公開承認を管理します。Chrome ProfileのActive Vaultとは独立しており、MCP Serverは選択した固定Targetを読み取り専用で参照します。

> [!NOTE]
> 通常の記録はローカルのVaultに保存されます。ただし、MCP連携を承認すると、MCPクライアントに渡ったデータはそのクライアントの管理下に移ります。クライアントによっては、データがAIの提供元へ送信される場合があります。

プライバシーポリシー：<https://memocampus.github.io/privacy/>

## 2. 動作環境

- Windows 10 / 11（x64）。動作を確認したのはWindows 11 x64だけで、Windows 10は未検証です。Windows Serverはサポート対象外です（3章）。
- Google Chrome 116以降（Windows版）
- 次の2つの部品が両方必要です。
  - **Chrome拡張機能「Memocampus」**：画面と記録の受け付けを担います。
  - **Windowsアプリ「Memocampus」**：Vaultへの保存（Native Host）、MCPサーバー、タスクトレイの常駐プログラムです。インストーラー `Memocampus-Setup-x64.exe` で入れます。

拡張機能だけでは記録できません。Windowsアプリが入っていないと、拡張機能に「Native Hostに接続できません。インストールと登録を確認してください。」と表示されます。

拡張機能とトレイの表示言語は日本語と英語です。拡張機能はChromeの表示言語に、トレイはWindowsの表示言語に従い、どちらもそれ以外の言語では英語になります。

## 3. 入手とインストール

Memocampusは、次の2つの部品を別々に導入します。どちらか一方だけでは記録できません（2章）。

| 部品 | 入手先 | 現在の状況 |
|---|---|---|
| Chrome拡張機能「Memocampus」 | [Chrome Web StoreのMemocampusのページ](https://chromewebstore.google.com/detail/memocampus/cdklofjfcjagkaclekmicliailmlnfla) | 公開中。Chromeへの追加は、あなたがストアで行います |
| Windowsアプリ（Native Host・MCPサーバー・トレイ） | [GitHub Releases](https://github.com/motoki-kentaro/Memocampus/releases)の `Memocampus-Setup-x64.exe` | v0.2.0。同じリリースの`SHA256SUMS.txt`でSHA-256を確認してください |

### 導入の手順

1. [Installer READMEのクリーンインストール手順](installer/README.md#v020-clean-installation)を確認してください。v0.1.0からの上書きアップグレードはサポートされません。
2. GitHub Releasesからv0.2.0のWindows Installerを入手し、同じリリースの`SHA256SUMS.txt`と照合してから実行します。Installerは拡張機能をインストールしません。
3. Chrome Web StoreでMemocampusの拡張機能を追加し、MHTML保存失敗の通知一覧を使うには拡張機能がv0.2.1であることを確認します。
4. 対象Chrome Profileで[初回セットアップ](#4-初回セットアップ)を行い、その後必要ならTrayでMCP Instanceを設定します。

### リリース状況

- Windowsアプリはv0.2.0です。拡張機能v0.2.1はChrome Web Store経由で配布する拡張機能単独の更新です。Windowsアプリv0.2.0の再インストールは不要です。
- Windowsアプリは自動更新しません。配布先のリリース情報を確認してください。
- v0.1.0からv0.2.0への上書き更新はサポートされません。旧版をアンインストールしてからクリーンインストールしてください（[Installer README](installer/README.md#v020-clean-installation)）。
- ソースコードから自分でビルドして試す方法は、[開発者向けガイド](docs/development.md)にあります（開発者向けです）。

### インストーラーが行うこと

インストーラーは、ログオン中のWindowsユーザーにだけインストールします。管理者権限は不要です。

| 行うこと | 内容 |
|---|---|
| プログラムの配置 | `%LOCALAPPDATA%\Programs\Memocampus` に3つのプログラム（Native Host・MCPサーバー・トレイ）を置きます |
| Chromeとの接続の登録 | ChromeがNative Hostを起動できるように、このユーザーのレジストリ（HKCU）に登録します。登録する接続先は、Chrome Web Store版のMemocampus拡張機能だけです |
| スタートメニュー | 「Memocampus」（トレイ）を追加します |

インストーラーが**行わないこと**：拡張機能のインストール、Vaultの作成、記録の開始、MCP連携の承認、`%LOCALAPPDATA%\Memocampus`（Vaultや設定の保存場所）の変更。これらはすべて、インストール後にあなたが操作します。

最後の画面には「Memocampusを今すぐ起動」と「Chrome Web Storeを開く」の選択肢があります（初期状態ではオフ）。ストアの選択肢はページを開くだけで、拡張機能をインストールしません。Trayはログオン時に起動する設定を持ちますが、MCP Instanceは自動では作成されません。Serverを起動するには、Instanceを設定し、Targetを公開承認してから起動します。Trayでは設定ファイルの再読み込み、ログフォルダ表示、終了もできます。

> [!WARNING]
> インストーラーにはコード署名がありません。SmartScreenの警告が表示される場合があります。GitHub Releasesから入手し、ファイルのSHA-256が同じリリースの`SHA256SUMS.txt`と一致することを確認してください。SHA-256はPowerShellの`Get-FileHash .\Memocampus-Setup-x64.exe`で確認できます。

### v0.2.0で確認された範囲

- v0.2.0の受入試験（UAT-12）を、リリース候補のインストーラーで、既存のVaultや設定があるWindows 11 x64の実機で行いました。判定はPASS WITH NOTESで、リリースを止める問題はありませんでした。確認したのは次のとおりです。
  - TrayとMCP Serverが動いたままでも、アンインストーラーがそれらを正常に終了させてから削除すること
  - アンインストール・再インストール・再ログオンの前後で、Vault・暗号鍵・設定・公開承認・Bearer Tokenが保たれ、説明できない変化がないこと
  - 再インストール後、再ログオンしてもTrayとMCP Serverが勝手に起動しないこと
  - Trayを起動すると、既存のMCP Instanceが既存の設定とTokenで起動し、Tokenなし・誤ったToken・別InstanceのTokenを拒否すること。MCPからの読み取りでVaultが変更されないこと
  - 既存のActive Vaultを選び直さずに使え、暗号化Vaultをふっかつのじゅもんの再入力なしで開けること。既存の記録が検索でき、新しい記録が保存されること
- 次の項目は確認していません：複数のChrome Profileの分離、外部AIクライアントからの再接続（MCPプロトコルの直接呼び出しで代替）、バックアップからの復元、リリース候補のアンインストーラーの正式な試験。拡張機能の接続は、ストア版と同じソースの未パッケージ版で確認しました。
- 確認したのはリリース候補のファイルです。GitHub Releasesで配布するファイルは、そのリリースの`SHA256SUMS.txt`で確認してください。詳細は[受入試験の記録](installer/E2E-ACCEPTANCE.md)にあります。

### v0.1.0で確認された範囲

- v0.1.0について、プロジェクトオーナーが公開物と同じSHA-256のインストーラーを隔離したWindows 11 x64 VMで実行し、次を確認しました。これはv0.2.0の受入結果ではありません。
  - インストールが完了すること（通常のインストールと、サイレントインストール）
  - Chrome Web Storeから追加した拡張機能が、インストールしたNative Hostに接続できること
  - 閲覧履歴がVaultに保存され、検索で見つかること
  - Chromeとの接続の登録が、正式な拡張機能IDだけを許可していること
  - 最後の画面の選択肢が期待どおりに動き、オフラインでもインストールが完了すること
  - アンインストールが完了すること
  - MCPサーバーが起動すること（v0.1.0より前の製品版ビルドで確認）
- v0.2.0で確認した範囲は、上の「v0.2.0で確認された範囲」を参照してください。ここに記載したv0.1.0の確認をv0.2.0の動作保証として扱わないでください。

## 4. 初回セットアップ

1. Chromeのツールバーにある Memocampus のボタンを押して、サイドパネルを開きます。
2. このChrome Profileの「設定」でVaultを用意します。
   - 「暗号化する（推奨）」か「暗号化しない」を選びます（違いは[7章](#7-vault暗号化バックアップと復元)）。
   - 「既定の場所に新規作成」（`%LOCALAPPDATA%\Memocampus\memocampus.sqlite3`）、「場所を選んで新規作成…」、または「既存のVaultを開く…」を選びます。
3. 暗号化Vaultの場合は、**ふっかつのじゅもん（Recovery Spell）**が一度だけ表示されます。43文字（`A–Z a–z 0–9 - _`、大文字と小文字を区別）です。記録してから「記録しました。確認に進む」を押し、43文字すべてを入力し直すと、Vaultの作成が完了します。
4. Privacy設定を確認します。自動記録のルールは同じWindowsユーザーのChrome Profile間で共有されます。
5. Privacy設定で「このプロファイルで記憶を開始する」を押します。記録開始とActive VaultはProfileごとです。開始前に見たページは、さかのぼって記録しません。
6. 別のChrome Profileでも記録する場合は、そのProfileでVaultを選択し、個別に記録を開始します。1つのVaultを複数Profileで同時に使用することはできません。
7. MCP連携を使う場合は、Windows Trayの設定でMCP Instanceを作成し、Vault Targetを指定して明示的に公開承認します（[8章](#8-mcp連携)）。

> [!WARNING]
> ふっかつのじゅもんは、作成時に一度しか表示されません。再表示はできません。
> - Vaultファイルとふっかつのじゅもんがあれば、別のPCや、Windowsの再インストール後でもVaultを開けます。じゅもんを失うと、別のPCでの復旧や、暗号化Vaultのバックアップからの復元ができなくなります。
> - 暗号化Vaultのバックアップは、作成するときにもじゅもんの入力が必要です。じゅもんを失うと、再発行するまでバックアップを作成できません（7章）。
> - じゅもんを知っている人は、Vaultファイルを手に入れれば中身を読めます。PCとは別の安全な場所に、他人に見られないように保管してください。
> - 入力し直す確認は、じゅもんを安全に保管したことの証明にはなりません。

## 5. 基本操作

サイドパネルには「URL」「Image」「Page」「設定」（⚙）の4つのタブがあります。

### URL：記録の検索

- URLやタイトルの一部で、記録した閲覧履歴を検索します。カレンダーのボタン（「閲覧日で絞り込み」）で、日付を指定して絞り込めます。
- 「全タブを記録」を押すと、開いている通常のタブのURLとタイトルをまとめて記録します。
- 「History」ボタン（「Historyを新しいタブで開く」）で、全画面のHistoryページを開きます。

### History：日付から振り返る

- 「カレンダー」に、記録のある日が表示されます。日を選ぶと、その日の記録を一覧にします。
- 「ドメイン絞り込み」で、ドメインを指定して絞り込めます（照合方法は「完全一致」または「正規表現」）。

### Image：画像の保存

- Webページの画像を右クリックして「Memocampusへ保存」を選ぶと、元の画像ファイルをVaultに保存します。
  - 形式はPNG・JPEG・GIF・WebP・AVIF・BMPで、1枚32 MiBまで保存できます。SVGは保存しません。
  - 同じ画像（内容が同一のファイル）は一度だけ保存し、保存した日時やURLの記録（保存履歴）を追加します。
- 「Image」タブで、保存した画像を一覧できます。
  - タイルをクリックすると、「保存履歴」と「タグ」を表示します。
  - タイルを右クリックすると、「画像をコピー」「ファイルとして書き出す」を選べます。
  - 「タグで絞り込み」で、タグを1つ指定して絞り込めます。

### Page：ページの保存（MHTML）

- ページを右クリックして「Memocampusにページを保存」を選ぶと、右クリックしたタブのページを、ChromeのMHTML形式の原本としてVaultに保存します。リンク先のページは保存しません。
  - 保存できるのは `http` / `https` のページで、1件128 MiBまでです。
  - シークレットウィンドウのページは保存しません。
- 保存対象外のページ（`chrome://` など）やシークレットウィンドウで手動保存を要求すると、「保存対象外でした。」とだけ表示します。通知は保存されず、Page の失敗一覧にも追加されません。既存の未読通知や「!」の状態は変わりません。Privacy による自動記録の除外では、このメッセージは表示されません。
- 保存失敗の通知は「Page」タブで確認できます。次の保存が成功しても、未読がある間はアイコンの「!」が残ります。「既読にする」で通知を残したまま既読にでき、「通知を削除」で通知だけを消せます。他の警告でも「!」は点灯します。
  - 通知は Chrome プロファイル内の全 Vault 共通です。日時、理由コード、確認できた保存先の短縮識別子、通知 ID と既読状態を拡張機能内に平文で保存します。ページの URL とタイトルは通知に保存しません。
- 「Page」タブで、保存したページを一覧できます。
  - 同じURLの保存をまとめて表示します。URLやタイトルの一部で検索できます。
  - 保存履歴ごとの「MHTMLを書き出す」で、原本をそのままファイルに書き出せます。
  - 本文の全文検索と、MHTMLの表示には対応していません。
- 保存したページは、MCPクライアントには提供しません。

> [!CAUTION]
> MHTMLには、保存した時点で表示されていたページの内容がそのまま入ります。ログイン後のページを保存すると、氏名やメッセージなどの個人情報も含まれます。保存するページは慎重に選んでください。

### 削除と、1件ごとの操作

- URL・画像・ページの各行には、削除のボタンがあります。「この閲覧履歴を削除」「URL全件削除」「この画像を削除」「この保存履歴を削除」などです。
- 削除のボタンを押すと、まず「削除の確認」画面で、削除されるものと件数を表示します。「削除する」を押すまでは何も削除しません。
- 「操作を選択…」からは、次のルールをそのURLに追加できます（6章）。
  - 「保存しないグループへ追加」
  - 「MCPサーバに見せないグループへ追加」
  - 「公開」

> [!WARNING]
> 削除は元に戻せません。ゴミ箱はありません。
> - 削除はアプリケーション上の削除です。ディスク（Vaultファイル・SQLiteの一時ファイル・記録媒体）から物理的に復元できなくなることは保証しません。Vaultファイルのサイズも小さくなりません。
> - 削除する前に作ったバックアップには、削除したデータが残ります。

## 6. Privacy Gateとシークレットウィンドウ

### Privacy設定（Privacy Gate）

自動の記録（ページの閲覧と「全タブを記録」）は、記録する前に毎回「Privacy設定」のルールで判定します。設定の画面は、初回案内、または設定タブの「Privacy設定」から開けます。

| グループ | 効果 | 効果がないこと |
|---|---|---|
| 「保存しないグループ」 | 一致するページを、今後は自動で記録しません | **すでにVaultにある記録は削除しません。** 消したい場合は5章の方法で削除してください |
| 「MCPサーバに見せないグループ」 | Vaultには記録しますが、MCPクライアントには結果にも件数にも出しません | **記録そのものは止めません** |
| 基本保護 | ログイン・認証のページや、URLに認証情報を含むページなどを、初期状態から保護します | — |

- ルールは、Vaultを切り替えても共通です（`%LOCALAPPDATA%\Memocampus\policy.json`）。
- 設定を読み取れないとき（未初期化・破損・使用中など）は、安全側に倒して自動の記録を止めます。その間に見たページは、あとから記録しません。サイドパネルの「再確認」で、状態を読み直せます。
- 画像とページの手動保存は、あなたが明示的に操作したときだけ行います。Privacy設定による自動記録の判定は受けません。

### シークレットウィンドウ

- シークレットウィンドウの閲覧は、自動では記録しません。`chrome://extensions` でシークレットモードでの実行を許可しても同じです。
- シークレットウィンドウのページは、「Memocampusにページを保存」でも保存しません。
- シークレットウィンドウの画像は、「Memocampusへ保存」で保存できます。保存した画像は通常のVaultに残り、バックアップにも含まれます。保存履歴には、シークレットウィンドウからの保存であることを記録します。シークレットウィンドウからの保存は、MCPクライアントに公開しません。

## 7. Vault、暗号化、バックアップと復元

### 暗号化Vaultと平文Vault

| | 暗号化Vault（推奨） | 平文Vault（「暗号化しない」） |
|---|---|---|
| ディスク上のデータ | 暗号化されます（SQLCipher） | 暗号化されません。ファイルを読める人は内容を読めます |
| ふだんの開き方 | 鍵をWindowsのDPAPIで保護して、このWindowsユーザーに保存します。じゅもんを入力しなくても開けます | そのまま開けます |
| 別のPC・再インストール後 | Vaultファイルとふっかつのじゅもんで、「ふっかつのじゅもんで復旧…」から開けます | ファイルをコピーすれば開けます |
| ふっかつのじゅもん | あります（43文字） | ありません |

- 平文Vaultは「このVaultを暗号化する」で、暗号化Vaultは「このVaultの暗号化を解除する」で変換できます。どちらも**新しいVault**を作ります。元のVaultは変更も削除もしません。
- じゅもんを失っても、まだVaultを開けるうちなら、「ふっかつのじゅもんを再発行する」で新しいじゅもんの新しいVaultを作れます。古いじゅもんは、古いVaultとそのバックアップにだけ使えます（下の「バックアップと復元」）。
- 対応するVaultは、このバージョンで作成したもの（スキーマ10）だけです。古いバージョンで作成したVaultは、変更せずに拒否します。変換はできません。

### バックアップと復元

- 「バックアップを作成…」で、Vault全体（閲覧履歴・画像・ページを含む）を1つのファイルに書き出します。形式は、Vaultの種類とパスワード保護の有無で次の4つに分かれます。

| 形式 | 元のVault | パスワード保護 | 作成するときに必要なもの | 復元するときに必要なもの |
|---|---|---|---|---|
| A | 平文Vault | なし | — | —（バックアップは暗号化されません） |
| B | 暗号化Vault | なし | ふっかつのじゅもん | ふっかつのじゅもん |
| C | 平文Vault | あり | パスワード | パスワード |
| D | 暗号化Vault | あり | パスワード、ふっかつのじゅもん | パスワード、ふっかつのじゅもん |

- 暗号化Vault（形式B・D）では、作成するときに、入力したじゅもんでそのVaultを復旧できるかを確かめます。復旧できないじゅもんでは、バックアップを作成しません。
- パスワードはどこにも保存しないため、忘れると復元できません。
- 平文Vaultのパスワード付きバックアップ（形式C）は、VaultファイルがSQLiteのWALモードになっている場合は作成できません。Memocampus自身はVaultをWALモードにしません（ほかのツールでVaultファイルを変更した場合などに起こります）。
- じゅもんを失っても、Vaultをまだ開ける状態なら、「ふっかつのじゅもんを再発行する」を使えます。再発行すると、新しいじゅもんの**新しいVault**ができ、そのVaultのバックアップを作成できるようになります。古いじゅもんが置き換わるわけではありません。それまでに作った形式B・Dのバックアップを復元するには、引き続き古いじゅもんが必要です。
- 「バックアップから復元…」は、常に**新しいVault**として復元します。既存のファイルや使用中のVaultは上書きしません。「このVaultを使い始める」を押すまで、使用中のVaultは切り替わりません。
- VaultをActiveにしてもMCP Instanceの公開設定は変わりません。MCPを使う場合は、TrayでInstanceのVault Targetと公開承認を設定してください。

> [!WARNING]
> バックアップには、作成した時点のデータがすべて残ります。あとからVaultで削除したデータも、それ以前のバックアップには残ります。バックアップファイルの保管場所と、不要になったバックアップの扱いに注意してください。平文Vaultの通常のバックアップ（形式A）は暗号化されません。

詳細：[暗号化Vault](docs/secure-vault/slice-e.md)、[バックアップと復元](docs/secure-vault/slice-c.md)、[変換](docs/secure-vault/slice-d.md)

## 8. MCP連携

MCP（Model Context Protocol）に対応したAIクライアントから、Vaultの記録を検索できます。読み取り専用です。

### Instanceごとの固定Vaultと承認

- MCPはChrome ProfileのActive Vaultを自動追従しません。Trayの各MCP Instanceは、設定した固定Vault Targetだけを参照します。
- Trayの「MCPサーバー設定…」でInstanceを作成し、Vault Targetと接続設定を保存します。各Instanceの「アクセス」タブで対象を確認し、公開を明示的に承認してください。保存・承認の後に、Instance単位または「すべて起動」でServerを起動できます。
- 公開承認はInstanceとVault Targetの組み合わせに対して行われます。承認のないVaultは公開されません。同じVaultを複数Instanceから読む場合も、各Instanceで個別の承認が必要です。
- 公開承認の撤回はTrayの「アクセス」タブから行えます。撤回するとそのInstanceの読み取りができなくなります。

### 構成の見取り図

```text
Chrome Profile A ── Native Host ── Vault A     (Profile別Active Vault)
Chrome Profile B ── Native Host ── Vault B

AI Client ── 承認済みMCP Instance A ── 固定Vault Target A
         └─ 承認済みMCP Instance B ── 固定Vault Target B
                    ▲
             Windows Tray Manager
```

Chrome ProfileのVault選択と、MCP InstanceのTargetは独立しています。Profile識別子はVault設定の分離に使われるもので、認証情報や公開承認の代わりではありません。

### MCPクライアントに提供するもの

| 提供するもの | 提供しないもの |
|---|---|
| 閲覧履歴の検索（URL・タイトル・ページの情報）、1日分の閲覧、ドメインごとの閲覧数 | 「MCPサーバに見せないグループ」と「保存しないグループ」に当たるもの、判定できないもの |
| 公開を許可した画像の情報と**サムネイル画像**（元の画像ファイルは渡しません） | 画像の元ファイル、画像のタグ |
| — | 保存したページ（MHTML） |

画像を提供するのは、画像の詳細の保存履歴で「MCPへの公開を許可」がオンになっていて（保存した直後はオフです）、その保存の画像URL・ページURL・フレームURLがすべて公開の対象になっている場合だけです。シークレットウィンドウからの保存は提供しません。

### トレイとMCPサーバー

- v0.2.0のTrayは、設定画面を高DPI表示とスクロールに対応させ、確認画面の配置と、状態アイコンの色の見分けやすさを改善しました。
- Windows TrayはInstanceの作成・編集、Vault Target指定、公開承認・撤回、Start／Stop／Restart、Start All／Stop All、自動起動、削除を管理します。ConnectタブではLoopback EndpointとInstance別HTTP Bearer Tokenを表示・コピーでき、Tokenを再発行できます。再発行後はAIクライアント側のTokenも更新してください。
- Tray管理のHTTP Serverは`127.0.0.1`（このPC内）で待ち受け、PortはInstanceごとに設定します（8765はCLIの既定値です）。MCP endpointは`/mcp`です。接続には、そのInstanceの公開承認とHTTP Bearer Tokenの両方が必要です。公開承認はアクセス対象を決め、TokenはHTTP接続を認証する別の仕組みです。
- HTTP ServerはHostを検証し、ブラウザーOrigin付きの要求を受け付けません。標準の待受はLoopbackであり、外部ネットワークに公開するサービスではありません。
- stdioではHTTPポートやBearer Tokenを使わず、AIクライアントが起動したMCPプロセスと標準入出力で通信します。どちらの方式でもInstance IDと固定Vault Targetが必要です。詳しい設定例は[接続ガイド](docs/mcp-streamable-http.md)を参照してください。

> [!CAUTION]
> MCPクライアントに渡したデータは、Memocampusの管理を離れます。クライアントによっては、AIの提供元へ送信されます。公開するVaultとルールを確認してから承認してください。また、このPCで同じWindowsユーザーとして動くプログラムは、トークンファイルを読み取れます。

## 9. v0.1.0からの移行とアンインストール

> [!WARNING]
> v0.2.0は設定・接続方式に非互換変更を含み、v0.1.0からの上書きアップグレードをサポートしません。旧版を終了してアンインストールし、v0.2.0をクリーンインストールしてください。旧設定の自動移行、旧公開承認・Tokenの移行は行いません。詳しい安全手順は[Installer README](installer/README.md#v020-clean-installation)を確認してください。

旧Tray設定がある場合は、v0.2.0のTrayを初めて起動する前に`%LOCALAPPDATA%\Memocampus\tray-settings.json`だけを明示的にバックアップし、必要なら別名へ変更してください。旧形式は移行されず、Trayは上書きせずに読み込みを拒否します。データディレクトリ全体を削除しないでください。アンインストール後もVault、暗号鍵、バックアップ、設定、ログ等は残ります。必要なVaultは各Chrome ProfileとMCP Instanceで改めて選択・設定します。

旧MCP ServerをAIクライアントが直接起動している場合は、そのクライアントも停止してください。別の場所にコピーした旧実行ファイルはInstallerでは検出・撤去できません。旧公開承認の状態を新しい承認と見なさず、確認できない状態ではMCPを起動しないでください。

Windowsアプリは自動更新しません。今後の更新方法は各リリースの案内に従ってください。v0.1.0からv0.2.0への上書き更新は対象外です。

### アンインストール

- Windowsアプリ：Windowsの設定の「アプリ」から「Memocampus」をアンインストールします。プログラム、スタートメニュー、Chromeとの接続の登録、トレイの自動起動の登録を削除します。
- 拡張機能：`chrome://extensions` で削除します。Windowsアプリのアンインストールでは削除されません。拡張機能を削除すると、まだVaultに届いていない記録（拡張機能の中の送信待ちの記録）は失われます。
- **Vault・バックアップ・ルール・設定・ログ（`%LOCALAPPDATA%\Memocampus`）は、どちらをアンインストールしても残ります。** 不要になったら、ご自身で削除してください。場所を選んで作成したVaultや、バックアップを保存した場所も同じです。

## 10. 既知の制限

- 対応しているのはWindows 10 / 11（x64）版のGoogle Chrome 116以降です。Windows 10は未検証、Windows Serverはサポート対象外です。
- MCPクライアントとの互換性は、クライアントごとに接続方式（Streamable HTTP／stdio）と設定を確認してから利用してください。
- インストーラーにコード署名がありません。
- 古いバージョンで作成したVault（スキーマ9以前）は使えません。変換もできません。
- Chrome Profile別Vault設定とMCP Instance設定は独立しています。Vaultの不存在や承認状態が不明なときは自動作成・自動公開しません。
- 画像：ほかのサイトからの直リンクを禁止している画像、ログインが必要な画像、閉じたページの `blob:` URLは、保存できない場合があります。5000万画素を超える画像は、パネルでのコピーとサムネイル表示ができません（書き出しはできます）。
- ページ：本文の全文検索とMHTMLの表示には対応していません。ページによっては、Chromeが取得できずに保存に失敗します。
- タグは一度に1つしか絞り込めず、MCPクライアントには提供しません。
- 削除してもVaultファイルは小さくならず、物理的な消去は保証しません（5章）。
- 画面の表示言語は日本語と英語だけです。

## 11. トラブルシューティング

| 表示・症状 | 確認すること |
|---|---|
| 「Native Hostに接続できません。インストールと登録を確認してください。」 | Windowsアプリがインストールされているか確認してください。インストーラーを実行し直すと、Chromeとの接続の登録も作り直します |
| 「Vaultが未設定です」 | 設定タブで、Vaultを新規作成するか、既存のVaultを開いてください |
| 記録されない／URLタブに設定を読み取れないという表示が出る | 「記憶を開始する」を押したか確認してください。Privacy設定を読み取れない間は記録を止めています。「再確認」で読み直せます |
| 「Native Hostが古いため…」 | Windowsアプリを新しいバージョンに更新してください |
| 別のPCで暗号化Vaultが開けない | 「ふっかつのじゅもんで復旧…」から、作成時に記録したじゅもんを入力してください |
| MCPクライアントに何も返らない | 「MCPへの公開」を承認しているか、トレイの状態表示（「Vault公開」など）を確認してください。トレイの「ログフォルダを開く」でログ（`mcp-startup.log`）を確認できます |
| SmartScreenの警告が出る | 3章の警告を読んでください |

## 12. 開発者向け情報・ライセンス

- ソースからのビルド、テスト、CI、リポジトリの構成：[開発者向けガイド](docs/development.md)
- Windowsインストーラーと配布パイプライン：[installer/README.md](installer/README.md)
- 設計と受入の記録：[docs/](docs/)

### ライセンス

MemocampusのソースコードはMITライセンス（MIT License）で公開しています（[LICENSE](LICENSE)）。第三者の素材は、このライセンスの対象外です。

- `assets/settings.svg`、`assets/cached.svg`、`assets/delete.svg`（と `extension/assets/` のコピー）は、Google Material Symbolsのアイコンで、Apache License 2.0で提供されています。全文は [LICENSES/Apache-2.0.txt](LICENSES/Apache-2.0.txt)、出典は [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) にあります。
- `extension/` フォルダは、単独で配布できるように、同じ `LICENSE`、`LICENSES/Apache-2.0.txt`、`THIRD_PARTY_NOTICES.md` を含んでいます。
- Native HostとMCPサーバーのプログラムに含まれる第三者ソフトウェアの表示は [NATIVE_THIRD_PARTY_NOTICES.md](NATIVE_THIRD_PARTY_NOTICES.md) にあります。
- Memocampusのアイコンは、OpenAIの画像生成サービスで生成しました。アイコンはプロジェクトのMITライセンスで配布しています。

## 名前の由来

Memocampusは、「Memo（記録）」と、記憶に深く関わる脳の部位「Hippocampus（海馬）」を組み合わせた造語です。

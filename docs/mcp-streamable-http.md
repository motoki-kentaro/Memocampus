# MCP接続ガイド / MCP Connection Guide

Memocampus MCP Serverは読み取り専用です。各プロセスは必須のInstance IDと絶対Vaultパスで起動し、そのVaultをプロセスの存続中固定して参照します。Chrome ProfileのActive Vaultを自動追従しません。どのTransportでも、そのInstanceに対するVaultの公開承認が必要です。

The Memocampus MCP server is read-only. Each process starts with a required instance ID and absolute Vault path, and keeps that Vault fixed for its lifetime. It does not follow a Chrome profile's Active Vault. Publication approval for that instance is required with either transport.

> **リリース状況 / Release status:** v0.2.0 is being prepared. These instructions describe the current source contract; check the published release and matching Extension version before using a release build.

## TrayでInstanceを準備する / Prepare an instance in Tray

1. Windows Trayの「MCPサーバー設定…」を開き、Instanceを追加します。
2. 名前、Vault Target、HTTP Port、必要なAllowed Host、Instanceの自動起動設定を保存します。Vault Targetはローカルドライブ上の絶対パスです。
3. Instanceの「アクセス」タブでTargetを確認し、公開を明示的に承認します。承認はInstanceとTargetの組ごとに管理されます。同じVaultを複数Instanceから参照する場合も、それぞれ承認が必要です。
4. 「接続」タブでSaved／Applied状態、HTTP Endpoint、Bearer Tokenの状態を確認します。Tokenは必要なときに明示的に表示またはコピーします。
5. Instanceを起動します。TrayのInstance単位の操作、または「すべて起動」を使用できます。

公開承認とHTTP Tokenは別の条件です。承認はInstanceがどのVaultを読めるかを決め、HTTP TokenはHTTP要求を認証します。Tokenの再発行後はAIクライアントの設定も更新してください。再発行は公開承認を変更しません。

The Tray's “MCP server settings…” dialog lets you add an instance. Save its name, Vault target, HTTP port, any required allowed Host, and its autostart choice. Then review the saved target and explicitly approve publication in the Access tab. Approval is per instance and target; every instance needs its own approval, even when several instances refer to the same Vault.

In the Connect tab, check Saved / Applied status, the HTTP endpoint and token availability. Show or copy the token only when needed. Start the instance with its individual action or “Start all”. Approval and the HTTP token are separate: approval determines which Vault the instance may read, while the token authenticates HTTP requests. After regenerating a token, update the AI client's configuration. Regeneration does not change publication approval.

## stdio接続 / Connect over stdio

stdioは、MCPクライアントがServerプロセスを起動し、標準入出力でMCPメッセージをやり取りする方式です。HTTP PortやBearer Tokenは使いません。CLIでは`--instance`と`--vault`が必須です。

```powershell
& "<INSTALL_DIR>\memocampus-mcp.exe" `
  --instance "<INSTANCE_UUID>" `
  --vault "<ABSOLUTE_LOCAL_VAULT_PATH>" `
  --transport stdio
```

`<INSTALL_DIR>`、`<INSTANCE_UUID>`、`<ABSOLUTE_LOCAL_VAULT_PATH>`は実際の値へ置き換える例示用プレースホルダーです。Instance IDとVault TargetはTrayで保存・承認した組み合わせと一致させてください。MCPクライアントの起動設定は製品ごとに異なります。上記は引数の形を示すもので、特定クライアントの設定形式や接続成功を保証しません。

stdio starts the server as a child process of the MCP client and exchanges MCP messages over standard input and output. It does not use an HTTP port or Bearer token. The CLI requires both `--instance` and `--vault`.

The values in angle brackets are example placeholders; replace them with the installed executable path and the exact instance ID / local absolute Vault path saved and approved in Tray. Client launch configuration differs by product. The command shows the server arguments only and does not guarantee a particular client's configuration format or a successful connection.

## Streamable HTTP接続 / Connect over Streamable HTTP

Tray管理のHTTP Serverは`127.0.0.1`で待ち受けます。各InstanceのPortはTrayの設定にあります。一般的な接続先は次の形式です。

```text
http://127.0.0.1:<INSTANCE_PORT>/mcp
```

MCP CLIのPort既定値は`8765`ですが、Trayでは各InstanceのPortを設定します。接続先はConnectタブに表示されるEndpointを使用してください。保存済みDraftのEndpointを稼働中Serverの適用済みEndpointと取り違えないでください。

HTTP要求にはInstance専用Tokenを使います。

```http
Authorization: Bearer <TOKEN_COPIED_FROM_THE_TRAY>
```

コピーするToken本体に`Bearer `を追加せず、クライアント設定のAuthorization header値を作る場合だけ上記形式にします。Tokenの実値をログ、共有文書、ソースコードへ貼り付けないでください。Token再発行後は旧Tokenを使わず、Trayで新しいTokenを明示取得してクライアント設定を更新します。

The Tray-managed HTTP server listens on `127.0.0.1`. Each instance's port is configured in Tray. The endpoint has this form:

```text
http://127.0.0.1:<INSTANCE_PORT>/mcp
```

The MCP CLI defaults to port `8765`, but Tray configures a port per instance. Use the endpoint shown in the Connect tab, and do not confuse an unsaved draft with the endpoint applied to a running server.

Every HTTP request needs that instance's token. Use an Authorization header in this form:

```http
Authorization: Bearer <TOKEN_COPIED_FROM_THE_TRAY>
```

The copied token is the token value alone; add the `Bearer ` prefix only when forming the HTTP header. Do not paste a real token into logs, shared documents or source code. After regeneration, replace the old token in the client configuration with the newly retrieved token.

### HTTPの境界 / HTTP boundaries

- 待受はLoopbackです。標準設定でLANやインターネットへ公開しません。
- `Host`は許可リストで検証されます。TrayのAllowed HostはHTTP Hostヘッダーのホスト名とPortであり、接続元IPアドレスの許可リストではありません。
- ブラウザー由来の`Origin`を含む要求は拒否され、CORSを有効にしません。ブラウザーWebページからの接続用APIではありません。
- TokenはHTTP認証です。公開承認の代替にはならず、承認のないInstanceはVaultを読めません。
- 公開承認の撤回はそのInstanceのアクセスを止めます。接続状態が不明なときは、承認・Token・EndpointをTrayで確認してください。

- The listener is loopback-only by default; it is not exposed to the LAN or internet.
- `Host` is checked against an allowlist. Tray's Allowed Host is a hostname and port accepted in the HTTP Host header; it is not a client-IP allowlist.
- Requests carrying a browser `Origin` are refused and CORS is not enabled. This is not an API for browser pages.
- The token authenticates HTTP requests; it does not replace publication approval. An unapproved instance cannot read a Vault.
- Revoking approval stops that instance's access. If connection state is unclear, check approval, token and endpoint in Tray.

## クライアント互換性 / Client compatibility

このガイドは特定のAIクライアントとの接続成功を保証しません。クライアント固有の接続設定は、その製品が要求する形式に従ってください。ChatGPT、Claude、Muse等を使った実接続確認は別途PO受入の対象です。

This guide does not claim verified compatibility with any specific AI client. Use the configuration format required by that client. Real-client connection checks for ChatGPT, Claude, Muse and other products remain a separate product-owner acceptance item.

## 関連資料 / Related documents

- [Windows Installerとクリーンセットアップ / Windows installer and clean setup](../installer/README.md#v020-clean-installation)
- [MCP Serverの履歴・設計記録 / MCP server history and design record](issue-008-mcp-server.md)
- [暗号化Vaultの説明 / Encrypted Vaults](secure-vault/slice-e.md)

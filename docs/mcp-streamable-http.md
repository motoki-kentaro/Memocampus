# MCP over Streamable HTTP (local, loopback only)

The same read-only MCP server as stdio ([issue-008-mcp-server.md](issue-008-mcp-server.md)), served over Streamable HTTP
on loopback. This is the base for a later HTTPS connection from ChatGPT; TLS, exposure to the internet, OAuth and client
registration are not part of it.

Markers: **[verified]** by an automated test or a measured run, **[code]** read in the code, **[inferred]** not tested.

> **Issue #105, Slice 2A (supersedes what follows where they differ).** Every server is one MCP instance reading one target
> vault: `memocampus-mcp --instance <UUID v4> --vault <absolute path> [--name <text>] [--description <text>] …`, both
> `--instance` and `--vault` required on stdio and HTTP. The vault is read only while that instance's approval in
> `%LOCALAPPDATA%\Memocampus\mcp-publications.json` names this very file (written by the Native Host only; no product
> path grants one yet). The bearer token is per instance, in `%LOCALAPPDATA%\Memocampus\mcp\instances\<id>\http-token`,
> made at the first HTTP start of an approved instance and checked against that file on every request; the common
> `mcp-http-token` of earlier versions is never read. Chrome's active vault and every `config.json` play no part.
> `--name` / `--description` appear as `serverInfo.title` / `description`; the name, tools and instructions are
> unchanged. The examples below that omit `--instance` and `--vault` are from before this slice.
>
> **Slice 2A, Round 1.** A server is bound for its whole life to the approval generation it started under: after a
> revocation, a re-approval (even of the same vault), a retarget or a policy initialization, every read is refused
> (`mcp_approval_superseded` or `vault_publication_pending`) and no later approval revives it; a newly started server
> reads. The token is read or made only under the approvals lock, after the start's approval is confirmed under it, and is
> put in place by a rename that never replaces (concurrent starts agree on one complete token). The Native Host removes an
> instance's token with every revocation, policy-initialization withdrawal, deletion and retarget, and before any grant
> that is not a direct re-approval of the instance's current vault; a direct re-approval keeps it. `--vault` must be a
> drive path (`C:\…` or `\\?\C:\…`): a network, device or volume path is refused (`vault_not_local`) before any file
> system call.
>
> **Slice 2B (the tray).** `tray-settings.json` version 2 lists the instances the tray manages, each with its permanent
> `id` (UUID v4), `name`, optional `description`, `vault_path` (a local drive path), `listen_port` (one per instance),
> `allow_hosts` and `server_autostart`; the top level holds `version` (2), the tray's own logon start `autostart`, and
> `instances` (at most 32). It holds no approval and no token. A version 1 file is refused (`settings_v1_needs_update`)
> and never rewritten; nothing starts until it is replaced by a version 2 file. The tray starts each instance with
> `--instance --vault --name [--description] --transport streamable-http --listen 127.0.0.1:<port> [--allow-host …]` and
> one supervisor per instance; it approves nothing: an instance without an approval for its target is refused by the
> server. Editing an instance's target in the file stops the tray's server of that instance and holds it (no start) for
> the rest of the tray session; removing an instance stops its server and lists it as removed. Neither revokes the
> approval or the token: that is the Native Host's (Slice 2C). Approving a new target still needs the Native Host.

## 1. Architecture

```text
                       ┌── stdio            observed::stdio()  (rmcp AsyncRwTransport)
server::Memocampus ────┤
 (4 tools, one         └── Streamable HTTP  http::serve(): gate → rmcp StreamableHttpService (stateless, JSON)
  VisibleStore)
```

- `server::Memocampus` (tools, argument checks, limits, answer shaping) is unchanged and is the only MCP core. stdio serves it
  directly. HTTP serves clones of it, which share one `Arc<VisibleStore>`, so IDs and cursors from one request work in the next
  [verified]. No tool code is duplicated, and there is no HTTP-specific read path: every call goes through VisibleStore
  and its policy gate, exactly as over stdio [verified: the same requests give equal answers over both, private rows absent].
- The protocol itself is rmcp 3.7.0's `StreamableHttpService` (feature `transport-streamable-http-server`), served by hyper 1
  (HTTP/1.1). Memocampus adds only the gate in front of it (`src/http.rs`) and the token (`src/token.rs`).
- New dependencies: hyper, hyper-util, http, http-body-util, bytes, getrandom 0.4 (already in the tree through uuid),
  tokio-util; rmcp's HTTP feature pulls in http-body, sse-stream, tower-service, rand, base64, async-trait.

## 2. Protocol versions

Both eras are served by one configuration:

| Client | Mechanism | Over HTTP |
|---|---|---|
| 2026-07-28 | no `initialize`; per-request `_meta` and `MCP-Protocol-Version` / `Mcp-Method` / `Mcp-Name` headers, checked against the body | served; mismatch or missing header → 400 `-32020` HeaderMismatch; unknown method → 404 `-32601` [verified] |
| 2025-11-25, 2025-06-18, 2025-03-26 (2024-11-05) | `initialize`, then `MCP-Protocol-Version` on later requests | served statelessly [verified] |

Why both: the latest specification (2026-07-28) removed sessions and `initialize`, but clients in use today (ChatGPT's
connectors, Codex, Claude, the MCP Inspector) still start with `initialize` [inferred from their documentation and the
Inspector run below]. rmcp negotiates per request, so supporting both costs nothing extra.

Stateless serving (`legacy_session_mode = false`) is valid for both eras: 2025-11-25 makes `MCP-Session-Id` a MAY and allows
405 for GET and DELETE; 2026-07-28 has no sessions and says to answer GET and DELETE with 405 and ignore `Mcp-Session-Id`.
So: no session ID is minted, a client's session ID is ignored, GET and DELETE answer 405 with `Allow: POST`, and every
request is answered with one `application/json` object (`json_response = true`; the tools send no progress notifications).
Notifications are answered 202 with no body [verified].

## 3. Starting it

```powershell
memocampus-mcp.exe --transport streamable-http --listen 127.0.0.1:8765
```

- Which vault (Issue #51, Slice B0): without `--vault` the server follows the active vault of the side panel, for every
  request, and only while it is approved for MCP there. `--vault "<path>"` is optional and accepted only while that file is
  the approved active vault (`vault_not_active` otherwise). HTTP and stdio apply the same gate ([secure-vault/slice-b0.md](secure-vault/slice-b0.md)).

- Without `--transport`, or with `--transport stdio`, the server is the stdio server exactly as before [verified: the stdio
  suite is unchanged and passes].
- `--listen` defaults to `127.0.0.1:8765`. Only `127.0.0.1:<port>` and `[::1]:<port>` are accepted; `0.0.0.0`, `[::]`, other
  addresses and host names refuse the start (exit 2). `--listen` without `--transport streamable-http` is an error, not a
  silent stdio start. Unknown or repeated options are errors. There is no option to disable authentication [verified].
- Port in use: exit 2, `memocampus-mcp: cannot listen: address_in_use`. On Windows the socket is bound with
  `SO_EXCLUSIVEADDRUSE`, so no other socket can share the port while the server runs [verified for a plain second bind].
- stderr names the token file and the address: `memocampus-mcp: bearer token created in …\mcp-http-token` /
  `… read from …`, then `memocampus-mcp: listening on http://127.0.0.1:8765/mcp`. stdout is unused in HTTP mode.
- Stop: Ctrl+C, Ctrl+Break or closing its console. It stops accepting, cancels rmcp's work, gives open connections 5 s, exits 0
  and prints `memocampus-mcp: stopped (<reason>)`. The port can be reused at once [verified with Ctrl+Break].
- Management channel (Issue #67, Windows, HTTP only): `--management-pipe-handle <n>` names the inherited read end of an
  anonymous pipe held by a supervisor (the tray). Without it nothing changes. With it, the byte `S` stops the server through
  the same shutdown (`stopped (management_stop)`); the pipe closing means the supervisor is gone (`management_closed`); any
  other byte stops it too (`management_invalid`). A value that is not a readable pipe, or is a standard handle, refuses the
  start (exit 2, `cannot start: management_not_a_pipe`); with stdio the flag is an error. It is not a tool and not an HTTP
  endpoint. See [issue-067-tray-slice1.md](issue-067-tray-slice1.md).

## 4. Authentication

- `Authorization: Bearer <token>` on every request; the scheme is case-insensitive. Missing, wrong, a different scheme, or more
  than one `Authorization` header → 401 with `WWW-Authenticate: Bearer realm="memocampus"`, before the request reaches rmcp or a
  tool [verified]. The header is removed from the request before it is handed to rmcp.
- The token: 32 bytes from the OS CSPRNG (`getrandom`), 64 lowercase hex characters, in `%LOCALAPPDATA%\Memocampus\mcp-http-token`
  (the policy's app directory; `MEMOCAMPUS_APP_DIR` when set). Created on the first HTTP start with `create_new`, never
  rewritten. A file that is not exactly one token (one trailing line break tolerated) refuses the start with
  `token_file_invalid` and is left as it is [verified]. To rotate: stop the server, delete the file, start it again.
- File permissions: the file inherits the ACL of `%LOCALAPPDATA%\Memocampus`, which on a standard profile is the user,
  SYSTEM and Administrators [inferred; no explicit ACL is set].
- Compared in constant time for the token length (no early exit) [code]. Never logged, never printed, never accepted in a URL:
  the endpoint is exactly `/mcp` with no query string, so `/mcp?access_token=…` is 404 [verified].
- Client setup: give the client the URL `http://127.0.0.1:8765/mcp` and the header `Authorization: Bearer <contents of the
  file>`. For Codex CLI, for example, `bearer_token_env_var` names an environment variable set from the file [inferred from its
  documentation; not run here].

## 5. Network and browser protection

- Listening on loopback only (§3); a connection from a non-loopback peer is dropped (cannot happen when bound to loopback).
- `Host` must be `127.0.0.1:<port>`, `localhost:<port>` or `[::1]:<port>` (case-insensitive, exactly one header, the port
  required and written without leading zeros) → otherwise 403 (DNS rebinding) [verified]. rmcp checks the same allowlist again.
- A TLS proxy in front (Tailscale Serve, for example) forwards its public `Host`, which is refused by default. It is accepted
  only when given explicitly, as one exact name and port per option (repeatable for different values, at most 8, HTTP only):

  ```powershell
  memocampus-mcp.exe --transport streamable-http --listen 127.0.0.1:8765 `
    --allow-host i137.taild78809.ts.net:8443
  ```

  The value must be a DNS name of at least two labels of `[a-z0-9-]` (case-insensitive, stored lowercase), not an IP address,
  without a trailing dot, `*`, scheme, path or user, and a port from 1 to 65535 without sign or leading zero. Anything else,
  or the same value twice, refuses the start (exit 2) [verified]. There is no wildcard and no way to accept any Host: `*.ts.net`
  is refused, and `other.<tailnet>.ts.net:8443`, `<name>:443` or `<name>` without the port stay 403 [verified]. An accepted
  extra Host changes nothing else: `Origin` is still refused, and without the token the answer is 401 [verified]. stderr lists
  each accepted name (`also accepting Host …`); the log records only how many (`http_listening.extra_hosts`).
- `Origin`: any request carrying one is refused with 403 and a JSON-RPC error without `id`, whatever its value, before the
  token is checked [verified]. No browser origin is allowed and no CORS header is ever sent; a CORS preflight (`OPTIONS`) gets
  403 too. Requests without `Origin` (native clients, a reverse proxy) are allowed — the bearer token is what authorizes them.
  rmcp is also configured to refuse every `Origin` (a second layer).
- Responses carry `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`.

## 6. Concurrency and limits

- One `VisibleStore` for the process, fixed vault path, as for stdio. Each call opens its own read-only SQLite connection
  and rebuilds the visible set; no connection is shared between requests or threads, so SQLite's thread rules are not in play
  [code]. A vault that is replaced or removed is read as it is at that call (the stdio tests cover this path).
- At most 4 requests are processed at once (others wait), at most 32 open connections (more are closed at once), 30 s per
  request including that wait (then 503), 10 s to read request headers, 64 KiB per request body (413) [verified: body limit,
  12 concurrent calls while the host writes 50 visits, integrity ok].
- A client that disconnects: rmcp cancels the handler; a VisibleStore read already running finishes in its blocking thread and
  holds no write lock [code].

## 7. Diagnostic log

The startup log (`issue-008-mcp-server.md` §2.1) records, in HTTP mode, `vault_init_start` with `transport`,
`http_token_ready` (`created`), `http_listening` (`port`), one `http_request` per request (`method`, `status`, `outcome`:
`served`, `unauthorized`, `origin_refused`, `host_refused`, `not_found`, `timeout`; `duration_ms`), `http_shutdown` and
`process_exit` with the stop reason. Never a header value, body, tool argument, token or path of the vault [verified].
Tool names are not logged over HTTP (the body is not inspected).

## 8. Tests

`tests/http_mcp.rs` (11 tests, the real process, synthetic vaults only): equal answers over HTTP and stdio for every tool
including errors, a cursor across requests, the legacy lifecycle without sessions, 2026-07-28 requests and header checks,
malformed requests (415, 406, 400, 413, -32601, bad arguments), the token (missing, wrong, short, other scheme, duplicated
header, in the query), Origin and Host refusals, loopback-only listening and a used port, an unusable token file, concurrent
requests during host writes, Ctrl+Break and restart on the same port. Unit tests for the token and the listen address.
Mutation run: 15 of 16 security mutants killed; the survivor removes rmcp's own Origin check, which the gate makes redundant.

### 8.1 Cross-crate verification for a published Instance

The HTTP token rotation regression in `tests/http_mcp.rs` is opt-in for the real Native Host. Its
ordinary HTTP checks still run without a Host; the cross-crate token rotation portion prints an
explicit `SKIP` line when `MEMOCAMPUS_TEST_NATIVE_HOST` is unset. When set, an unusable executable
path fails the test at process start and is never treated as a skip.

For a Windows PowerShell verification, build the Host and MCP Server in both profiles, then run the
HTTP integration test with the matching Host executable:

```powershell
cargo build --locked --manifest-path native-host/Cargo.toml
cargo build --locked --manifest-path mcp-server/Cargo.toml
$env:MEMOCAMPUS_TEST_NATIVE_HOST = (Resolve-Path native-host/target/debug/memocampus-native-host.exe).Path
cargo test --locked --manifest-path mcp-server/Cargo.toml --test http_mcp every_instance_has_its_own_token_and_port_and_none_is_taken_over -- --exact --nocapture
cargo build --locked --release --manifest-path native-host/Cargo.toml
cargo build --locked --release --manifest-path mcp-server/Cargo.toml
$env:MEMOCAMPUS_TEST_NATIVE_HOST = (Resolve-Path native-host/target/release/memocampus-native-host.exe).Path
cargo test --locked --release --manifest-path mcp-server/Cargo.toml --test http_mcp every_instance_has_its_own_token_and_port_and_none_is_taken_over -- --exact --nocapture
Remove-Item Env:MEMOCAMPUS_TEST_NATIVE_HOST
```

The successful test output includes the full test name; the variable must be set for each run and
the test must not print its `SKIP` line. To verify the negative case, set it to a nonexistent path:
the same named test must fail (not skip). The Rust test uses only its isolated temporary app
directory, synthetic vaults and loopback server.

For the existing Extension-to-Host and MCP process tests, set `MEMOCAMPUS_TEST_HOST` and
`MEMOCAMPUS_TEST_MCP` to the matching built executables and run the explicitly listed tracked test
files (the opt-in Node tests print their names and Node reports skip reasons when either variable
is absent). These tests create a temporary `MEMOCAMPUS_APP_DIR`, matching isolated
`LOCALAPPDATA`, Profile scope and synthetic Vault; the fixed MCP launch includes the Instance ID
and Vault target, and approval is granted through `--mcp-admin`.

Run the regular tracked Node tests without including an untracked installer test, then run the
existing opt-in integration files with the Debug executables:

```powershell
$tracked = @(git ls-files 'tests/**/*.test.js')
$tracked = @($tracked | Where-Object { $_ -ne 'tests/installer/e2e-harness.test.js' })
node --import ./tests/extension/i18n-setup.js --test $tracked
$env:MEMOCAMPUS_TEST_HOST = (Resolve-Path native-host/target/debug/memocampus-native-host.exe).Path
$env:MEMOCAMPUS_TEST_MCP = (Resolve-Path mcp-server/target/debug/memocampus-mcp.exe).Path
node --import ./tests/extension/i18n-setup.js --test --test-concurrency=1 `
  tests/extension/mcp-process.test.js tests/extension/vault-items.test.js `
  tests/extension/page-process.test.js tests/extension/onboarding-process.test.js `
  tests/extension/navigation.test.js
Remove-Item Env:MEMOCAMPUS_TEST_HOST,Env:MEMOCAMPUS_TEST_MCP
```

The Node runner's summary reports each opted-in test as executed, or gives the environment-variable
reason for a skip. A supplied but unusable executable fails when spawned. The regular tracked run
above intentionally omits only the pre-existing untracked `tests/installer/e2e-harness.test.js`.

Tray `ui_process` checks, including Recovery and deletion GUI selftests, should run serially with
`--test-threads=1`. The five real-Run-key tests remain excluded under their existing names. No OS
logoff or shutdown is part of this verification.

## 9. Remaining risks

- Plain HTTP on loopback: any process of any user on this computer can connect, and only the token keeps it out. A process
  running as the same user can read the token file, as it can read the vault itself.
- The token is long-lived until the file is deleted; there is no expiry, no per-client token and no revocation list.
- No explicit ACL on the token file (inherited).
- No rate limit on failed authentication (a 256-bit token is not guessable; a local flood is bounded by the connection limit).
- rmcp answers unparsable JSON with 415 rather than 400 `-32700`; that is the SDK's behaviour and is kept.
- The Ctrl+Break test needs the test process to share a console with the server; whether GitHub's Windows runner provides
  one has not been checked.

## 10. Before HTTPS and ChatGPT

- TLS terminated by a reverse proxy or tunnel in front of this server, which keeps listening on loopback. The proxy's public
  `Host` is given with `--allow-host` (§5); the proxy must not add an `Origin` and must forward `Authorization`.
- ChatGPT's connectors authenticate with OAuth 2.1 (or no auth); a static bearer token is not what they send [inferred]. An
  authorization server, protected-resource metadata (RFC 9728) and audience-bound access tokens are needed; the bearer check in
  the gate is the place where a validated access token would be accepted.
- Exposure decisions: which tools are reachable remotely, rate limits, audit of remote calls, token rotation, and what happens
  to answers once they reach the AI provider.

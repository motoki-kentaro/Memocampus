# Memocampus Windows installer (Issue #67, Slices 3B-1 to 3B-4)

Installs the three Memocampus executables for the **current Windows user**, adds one Start menu entry
(3B-1), registers the product Native Messaging host for Chrome (3B-2), and manages the update and uninstall
lifecycle: a running product tray is asked to quit first, and only this installation's own registrations are
removed (3B-3). The last page offers, unticked, to start the tray and to open the Chrome Web Store page, and a
release pipeline builds and checks it (3B-4).

## Status

Compiled with Inno Setup 7.1.1. The registration and lifecycle code is exercised by self-tests (below) against
private registry keys and, for the tray routine, against real scratch tray processes.

The first public release of the Windows app is **v0.1.0** (Issue #102), the same version as the Chrome extension
already published in the Chrome Web Store
(`https://chromewebstore.google.com/detail/memocampus/cdklofjfcjagkaclekmicliailmlnfla`). Its extension id,
`cdklofjfcjagkaclekmicliailmlnfla`, is recorded in `installer\release-gate.json`, so product builds can be made; the
manual workflow has built them on GitHub. The v0.1.0 release candidate is `Memocampus-Setup-x64.exe`, SHA-256
`0a0bd02bd1daf4df0ed67e6f4fd20f28155088d2d145f6b1a15b6ba593146f5d` (run 46094619251, commit
a0018f2663982e85fd9a24d412a22d5b7e0e07ba); the review pre-release `v0.1.0-review.1` predates the store link of Issue
#100 and is not the release. `installer\E2E-ACCEPTANCE.md` holds the acceptance cases and the release rule: for
v0.1.0 a risk-based rule (R1 to R7) chosen by the product owner. The product owner ran the release candidate in an
isolated Windows 11 x64 VM and reported what was confirmed; those reports are recorded as PO-CONFIRMED, which is not
PASS and not a direct verification, and every row is still NOT RUN (A10: PASS for the C runtime start only, with the
test build). Windows 11 x64 is the verified platform; Windows 10 is not verified; Windows Server is not supported.

The **v0.2.0** release candidate accepted by UAT-12 is `Memocampus-Setup-x64.exe`, SHA-256
`b5e80b3a41dda51fa2478b61b15bd7083704b238ba9b5e7c46827bc050bad06d` (run 49132949772, commit
75604fe225119cdfc296505771a4348e8040ce36, product channel). The Chrome Web Store package of the same run (artifact
`chrome-extension-store-package`) is `memocampus-extension-0.2.0.zip`, SHA-256
`bb7d7e74984471255869361bf7e0db06c5f3c8240f6be7662192f290fdbc51eb`. These hashes identify the files that were accepted.
The files of a tagged release are built separately and are identified by that release's own `SHA256SUMS.txt`, never by
these values. UAT-12 was judged PASS WITH NOTES with no release blocker; the result, what was not run and the notes are
in `installer\E2E-ACCEPTANCE.md` ("UAT-12").

## What the installer does

| | |
|---|---|
| Output | `installer\out\Memocampus-Setup-x64.exe` |
| Install folder | `%LOCALAPPDATA%\Programs\Memocampus` (fixed: there is no folder page) |
| Rights | current user only, no administrator prompt, nothing under HKLM or Program Files |
| Windows | x64 (`ArchitecturesAllowed=x64compatible`) |
| Files | `memocampus-native-host.exe`, `memocampus-mcp.exe`, `memocampus-tray.exe` |
| Generated file | `{app}\io.github.memocampus.vault.json` (the Native Messaging manifest) |
| Start menu | `Memocampus\Memocampus` → `memocampus-tray.exe`, **no arguments**, no environment variable |
| Registry | one value: the default value of `HKCU\Software\Google\Chrome\NativeMessagingHosts\io.github.memocampus.vault` (the manifest path), plus Inno's own per-user uninstall record |
| Update / uninstall | a running product tray is asked to quit first (see "Lifecycle"); the uninstaller then removes only this installation's own registration, Run value and manifest, and Inno removes the files and the Start menu entry |
| AppId | `{63D78D26-D4BF-49ED-B29D-FBFFF1EAF56A}` (never change it) |

The installer never installs or forces the Chrome extension, never touches Chrome Enterprise policy or HKLM,
never creates a vault or a policy, never approves MCP access, never creates a bearer token, and starts neither
the tray nor the server. It does not touch `%LOCALAPPDATA%\Memocampus`.

## Host names (three separate registrations)

| Use | Host name | Registered by | Registry key under `HKCU\Software\Google\Chrome\NativeMessagingHosts` |
|---|---|---|---|
| Product (Web Store extension) | `io.github.memocampus.vault` | this installer | `io.github.memocampus.vault` |
| Development, new | `io.github.memocampus.vault.dev` | `native-host\install-native-host.ps1 -HostName io.github.memocampus.vault.dev` | `io.github.memocampus.vault.dev` |
| Development, legacy | `com.memocampus.vault` | `native-host\install-native-host.ps1` (default) | `com.memocampus.vault` |

The names are Chrome identifiers, not DNS names. Each registration is its own key, so none can overwrite
another. The installer never reads, changes or removes the development or legacy keys. The development scripts
refuse the product name.

### Which host the extension talks to

`extension\host-config.js` is the only place that names a host. Its one constant `HOST_PROFILE` is `product`,
`dev` or `legacyDev`; a missing or unknown value is an error at load time and **there is no fallback** from one
host to another. Every `connectNative` / `sendNativeMessage` call uses `HOST_NAME` from that file (a test in
`tests/extension/host-config.test.js` enforces both).

The committed value is `legacyDev`, so an unpacked development extension keeps connecting to the registration it
already has. To switch (the extension must be reloaded in `chrome://extensions`; its id does not change):

```powershell
node scripts\set-host-profile.mjs dev        # io.github.memocampus.vault.dev (register it with -HostName ...dev)
node scripts\set-host-profile.mjs legacyDev  # back to com.memocampus.vault
node scripts\set-host-profile.mjs --check legacyDev   # exit code 1 unless the file says so
```

**Web Store package:** build it from a copy of `extension\` and run
`node scripts\set-host-profile.mjs product --file <copy>\host-config.js`, then
`node scripts\set-host-profile.mjs --check product --file <copy>\host-config.js` before zipping. A package built
without that step would use `com.memocampus.vault` and fail to connect (it fails closed; it never reaches another host).

### Development scripts

```powershell
# register / remove the NEW development host (an extension id from chrome://extensions)
powershell -NoProfile -ExecutionPolicy Bypass -File .\native-host\install-native-host.ps1 -ExtensionId <id> -HostName io.github.memocampus.vault.dev
powershell -NoProfile -ExecutionPolicy Bypass -File .\native-host\uninstall-native-host.ps1 -HostName io.github.memocampus.vault.dev
# without -HostName both scripts act on com.memocampus.vault exactly as before
```

The manifest is `native-host\<host name>.json` (git-ignored). The uninstall script now removes a registration only
when its value names this repository's manifest for that host name (or the `-ManifestPath` you pass); anything
else, such as the installer's product registration, is reported and left alone. `-RegistryBase` exists only so tests
can use a private key.

## Chrome extension id (build time)

The Web Store extension id is **not yet known**. It is a required build input and is never defaulted:

```powershell
ISCC.exe /DAppVersion=0.2.0 /DChromeExtensionId=<32 letters a-p> installer\memocampus.iss
```

The compile stops when the id is missing, empty, not 32 characters, or has any character outside lower case `a`-`p`.
The same check runs again when Setup starts. The id is the manifest's only `allowed_origins` entry
(`chrome-extension://<id>/`); no development id, no wildcard. If the id changes in a later release, rebuild the
installer with the new id: every install or update regenerates the manifest.

## Registration rules and failure behaviour

Before anything is installed (`PrepareToInstall`) and again right before writing:

| State of the product key | Result |
|---|---|
| absent | create it |
| default value = this installation's manifest path (case and slash direction ignored) | update it (re-install, update, new extension id) |
| default value = any other path | **Setup stops before installing anything**, naming that path |
| key present with no default value, or not a string | **Setup stops**: it cannot tell whose it is |

The choice made here: a conflict **cancels the installation** rather than installing without a working Chrome
connection and showing a success page. There is no "continue anyway". The user removes the other registration (or
uninstalls the other Memocampus) and runs Setup again.

During the write: the previous manifest is copied aside, the new one is written to `.tmp` as UTF-8 **without BOM**,
read back and compared, put in place and read back again; then the registry value is written and read back. Any
failure restores the previous manifest and the exact previous registry value (or removes what Setup created). The
restore re-checks that the registry value is still this installation's before touching it: a value another program
wrote in the meantime is left alone. If the restore itself fails, the message contains `ROLLBACK_FAILED:` and the
reason; nothing is reported as success.

Since 3B-3 the registration is made in `CurStepChanged(ssInstall)`, **before** the files are copied. Inno's
documentation (Pascal Scripting: Abort) says `Abort` ends Setup only from `InitializeSetup`, `InitializeWizard`,
`CurStepChanged(ssInstall)`, `InitializeUninstall` and the uninstall steps `usAppMutexCheck` / `usUninstall`, not from
`ssPostInstall` (where 3B-2 registered, so a failure could not stop Setup and the copied files stayed: FINDING-67-07).
Now a failed registration shows the reason and aborts with nothing installed; and if the file copy then fails or is
cancelled, `DeinitializeSetup` (called whenever Setup ends) puts the registration and the manifest back as they were.
Both paths are written from the documented contract and tested in their parts (registration, rollback); the Inno
engine behaviour around them has **not been observed** (needs the isolated-VM test below). If a failure leaves a
state you doubt, run Setup again: every step is idempotent.

## Lifecycle: update and uninstall (3B-3)

### Inno events, in order, and what each one does

| When | Event | Action | On failure |
|---|---|---|---|
| install / update | `PrepareToInstall` | the 3B-2 registration check; then `Quiesce`: ask verified product trays to quit and wait (45 s at most); then check that the installed executables are not held by anything else | returns a message: Setup stops on the "Preparing to Install" page, **nothing changed** (exit code 7) |
| install / update | `CurStepChanged(ssInstall)` | create `{app}` if needed, snapshot, write the manifest and register it | message + `Abort`: nothing installed |
| install / update | Inno copies the files, creates the Start menu entry | Inno's own | Inno's Abort/Retry/Ignore; then `DeinitializeSetup` undoes our registration |
| install / update | `CurStepChanged(ssPostInstall)` | marks the install as complete | – |
| install / update | `DeinitializeSetup` | only if registered and not complete: restore the previous registration and manifest | `ROLLBACK_FAILED` message; run Setup again |
| uninstall | `InitializeUninstall` | `Quiesce` as above | returns False: **nothing changed** |
| uninstall | `CurUninstallStepChanged(usUninstall)` | `LcUninstallCleanup`: 1 our native messaging registration, 2 our Run value, 3 our manifest | message + `Abort` before any file is removed; run the uninstall again |
| uninstall | Inno | removes the files, the Start menu entry and `{app}` if empty | Inno's |

`CurUninstallStepChanged` alone cannot stop an uninstall before it starts; that is why the process check is in
`InitializeUninstall` (whose False aborts) and the registry cleanup is in `usUninstall` (where `Abort` ends the
uninstall, documented as above). Whether `usUninstall` comes before any file is removed is **assumed from Inno's
design, not observed**; the cleanup is ordered so that a failure there leaves everything retryable either way.

### How the tray is asked to quit, and how it is identified

`lifecycle.pas` (`LcCloseTrays`):

1. `EnumWindows` lists top-level windows of the class `MemocampusTrayHost` (hidden, created by the tray: `tray/src/ui.rs`).
2. **The class name alone is never enough.** For each window the owning process is opened by pid with
   `PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE`; its image path (`QueryFullProcessImageNameW` on that handle)
   must equal `{app}\memocampus-tray.exe` (case and slash direction ignored); it must be in the installer's session;
   and the window must still belong to that pid after the open (window ended or handle value reused in between).
   The open handle pins the process, so the pid cannot be reused while it is held, and it is the handle the wait uses.
3. Only then `PostMessageW(WM_CLOSE)`, which the tray handles as the menu's Quit: its operations thread finishes the
   write it accepted, the server it owns is stopped (Job Object), exit code 0 (7 = quit incomplete). It is **never**
   `WM_ENDSESSION`, `TerminateProcess`, `taskkill` or a kill by name. A post is non-blocking, so a frozen tray cannot hang Setup.
4. The wait is 45 s at most, polled in 100 ms slices (`LcTrayWaitMs`): the tray's own quit waits up to 30 s for its
   operations thread (`CONTROLLER_WAIT`, `tray/src/quit.rs`) and then stops the server; 15 s remain for that and for the
   process to end. The installer window does not repaint during the wait (Pascal Script has no message pump).
5. A tray still running afterwards is reported and Setup stops: it is **not** killed.
6. Other trays (a development tray from `target\release`, a copy in another folder, another user's) are only listed as
   "left alone". An exit code of 7 is logged ("ended, but its quit was incomplete") and does not block: the process is
   gone, and refusing would not repair the data.

Limits: the user is identified by the profile-specific image path and the session, not by a token SID comparison.

### Native Host and MCP Server

- The tray's server child is stopped by the tray's own quit (and, if the tray died, by the Job Object's
  `KILL_ON_JOB_CLOSE`, `tray/src/winproc.rs`).
- **Nothing else is ever terminated.** An AI client's own `memocampus-mcp.exe` and the Native Host that Chrome starts
  (it owns its lifetime) are not the installer's. If they hold an installed file, `LcLockedFiles` finds it (opening the
  existing file for write with no sharing; nothing is created or truncated, ~5 s of retries after a tray quit) and Setup
  stops with: close the AI client / Chrome windows using Memocampus, then run Setup again. Inno's own in-use handling is
  off (`CloseApplications=no`).

### What uninstall removes, and what it keeps

| Item | Removed when | Otherwise |
|---|---|---|
| `HKCU\...\NativeMessagingHosts\io.github.memocampus.vault` default value | it is a string equal to this installation's manifest path, checked again right before the delete | kept, reported "KEPT" |
| that key | only when it is then empty (`RegDeleteKeyIfEmpty`) | kept with its other values/subkeys; **no recursive delete exists** |
| `{app}\io.github.memocampus.vault.json` | its bytes equal what this installer writes (rebuilt from the same constants) **and** the registration no longer points at it | kept: a file in `{app}` is not ours just by location. Inno's file log knows only `[Files]`; this file is ours by content, not by Inno's record |
| `HKCU\...\Run` value `MemocampusTray` (REG_SZ, `"<path>"`, written by the tray) | a string that, with one pair of quotes removed, names exactly `{app}\memocampus-tray.exe`, checked twice | kept: another path (a development exe), arguments, odd quoting, another type, another value name |
| `StartupApproved\Run` | **never read or written** | stays |
| `com.memocampus.vault`, `...vault.dev`, other hosts, HKLM, Chrome policy | never touched | – |
| data folder, vault, token, keys, settings, logs, backups, Chrome profile, the extension | never touched | – |

If another program replaced the registration, the report says so ("KEPT (it belongs to another program: ...)"), also
logged to the Setup log (`/LOG`). The registry has no compare-and-delete, so a change by another program in the
instant between the last check and the delete is not excluded; the window is a few instructions wide.

`StartupApproved`: the tray never writes there; Windows keeps the user's on/off record for `MemocampusTray` after the
Run value is gone. After a reinstall, if the user later turns logon start on in the tray, Windows still applies its
earlier choice (shown by the tray as "disabled in Windows"). That preserves the user's decision; nothing here resets it.

### Update keeps the user's state, and does not restart anything

Update changes only the three executables, the manifest and the registration. It never writes `tray-settings.json`,
the Run value or `StartupApproved`, and never starts the tray or the server: the tray that was closed stays closed until
the user starts it (Start menu) or the next logon starts it through the user's own Run value. The last page offers to
start it (3B-4, below): unticked, so an update never restarts it unasked.

### New install versus update

There is no "is it an update" switch. The close routine acts on a running process whose image path is exactly
`{app}\memocampus-tray.exe`: on a first install there is none (not an error); on an update there is; a development tray
or a copy elsewhere is never a candidate; an executable placed by hand into `{app}` and running is, correctly, ours.

### Failure states and recovery

| Case | State afterwards | Retry |
|---|---|---|
| install: a tray won't quit / a file is held / foreign registration | nothing changed, reason shown | fix and run Setup again |
| install: registration fails | nothing installed (Abort in `ssInstall`); a failed undo says `ROLLBACK_FAILED` | run Setup again |
| install: file copy fails after registration | `DeinitializeSetup` restores the previous registration and manifest | run Setup again |
| update: new files partly copied | **Inno does not roll back files.** Executables may be a mix of old and new; the registration is restored to the previous one | run Setup again (idempotent); the data is outside `{app}` and unaffected |
| update: old product unusable | as above; reinstalling the same or the previous Setup.exe repairs it | |
| uninstall: tray / held files | nothing changed | quit it and run again |
| uninstall: registration or Run value cannot be removed | `Abort` before files are removed; what was already removed stays removed | run the uninstall again: each step skips what is gone |
| uninstall: manifest cannot be deleted | uninstall continues (nothing points at it); a stray file stays in `{app}` | delete it by hand |
| uninstall: EXE removal fails / Windows restarts midway | Inno's own behaviour (not changed here); registry entries are already removed | run the uninstaller again, or delete the folder |
| uninstall run twice | the second run finds nothing of ours and removes only what is left | |

Not provided: a transaction across registry and files, and any rollback the Inno engine does not offer. Not observed
without a VM: the Inno behaviours named above.

### Reinstall after uninstall, and logon start

`tray-settings.json` stays (data). The tray registers logon start itself **only when that file does not exist**
(`Controller::first_run`, `tray/src/controller.rs`). So after uninstall + reinstall the file exists, the tray does not
register again, and logon start stays off until the user turns it on in the tray; it is not silently revived (and the
tray's menu shows the registry's truth, not the old setting). Whether a reinstall should offer to re-enable it is a
product question for 3B-4 or the tray, not decided here.

## Build

From the repository root (the three crates have their own workspaces):

```powershell
cargo build --release --locked --manifest-path native-host\Cargo.toml
cargo build --release --locked --manifest-path mcp-server\Cargo.toml
cargo build --release --locked --manifest-path tray\Cargo.toml
$stage = Join-Path $PWD 'dist\stage'
powershell -NoProfile -ExecutionPolicy Bypass -File installer\stage.ps1 -StageDir $stage
powershell -NoProfile -ExecutionPolicy Bypass -File installer\verify-static.ps1 -Compile -Negative
powershell -NoProfile -ExecutionPolicy Bypass -File installer\build.ps1 -Version 0.2.0 -Channel product -StageDir $stage -OutDir dist
```

`build.ps1` requires an explicit StageDir and passes its absolute path to Inno Setup; the same files are used for
the PE and Tray icon checks, recorded in `build-info.json`, and packaged. It rechecks their size and SHA-256 after
compilation. No fallback to `installer\stage\` is used. `target\release` is never packaged as a folder (it may hold
an old database, keys, settings or logs). Needs Inno Setup 7.1.1 (`ISCC.exe`).

## Checks that exist

| Command | What it checks |
|---|---|
| `installer\verify-static.ps1` | the sources `memocampus.iss`, `nmh.pas`, `lifecycle.pas` and the language files `i18n\en.isl`, `i18n\ja.isl` (110 rules; includes mandatory explicit StageDir and exact `[Files]` mapping): AppId, per-user, fixed folder, x64, exactly three files, one icon, the Run key path appears once and is only read or deleted by name after an ownership check, no `StartupApproved`, only HKCU and the two keys, no HKLM, no other host, no policy, no forced extension, no key deletion with subkeys, the id contract, one origin, escaping, ownership checks, WM_CLOSE only (never ENDSESSION/kill/taskkill), owner verification before any message, every wait finite, cleanup order, the registration in `ssInstall`, rollback in `DeinitializeSetup`, nothing started after setup, no data-folder reference, agreement with `extension\host-config.js` and the development scripts; the Store link is the published listing's address form `detail/memocampus/<id>` and the finished page and the Store choice name the Chrome Web Store (Issue #100). **Limits: it is regular expressions over the text. It cannot prove behaviour, and a determined rewrite that keeps the matched text can pass; the logic and process tests below exist for that** |
| `... -Negative` | 109 deliberate wrong changes to a scratch copy, each of which must be reported; the 9 of Issue #100 must be reported by the rule they break (the Store link in the old form without the listing name, with another listing name, with the name in capitals, with a query; opened with the installer's rights, waiting for the browser, or during the install; the finished page and the Store choice no longer naming the Chrome Web Store); the 28 of Issue #75 must be reported by the very rule they break (texts missing, doubled, empty, with an argument dropped, left in English, `ROLLBACK_FAILED` translated, a `#` line, a stale text, English no longer first, Japanese without its texts, the dialog off, locale detection, previous language off, languages only in one channel, a branch on the language, literal texts in a message box, a refusal, a conflict and a `[Run]` description, an undefined text, a custom text read without `MsgText`, the failure without its error, the uninstall decision reading a translated text, the Japanese finished page and Store choice making claims). The earlier 68: the 31 of 3B-2 (one of them, "unregistering at uninstall", now reads "uninstall cleanup call removed" because unregistering is the intended behaviour) plus 23 for 3B-3 and 14 for 3B-4 (tray start ticked by default or in a silent install, with an argument, offered in the test build; a third item on the last page; the Store link over http, to another site, with a fixed id, ticked, without the `StoreListing` guard; the finished page claiming the extension is installed; ...); the 3B-3 ones: Run value deleted by name only, foreign Run value accepted, native messaging deleted without ownership, recursive delete, StartupApproved touched, `TerminateProcess` imported, kill by name, unbounded and INFINITE waits, owner path / session check removed, WM_ENDSESSION as the request, another folder's tray asked, continuing after a tray did not quit, locked files ignored, uninstall without the tray wait, cleanup order swapped, manifest deleted without content check, registration back in `ssPostInstall`, no rollback of an incomplete setup, tray started after setup, ... |
| `... -Compile` | the real compiler: missing, empty, 31, 33 characters, upper case, `q`, digit, wildcard must fail; a well-formed id must compile (product and test mode, with both languages); output goes to a scratch folder, never to `installer\out` |
| `installer\run-selftest.ps1` | compiles `nmh-selftest.iss` (the real `nmh.pas`, with the installer's two languages) and runs it **once with `/LANG=english` and once with `/LANG=japanese`**: the same checks must pass in both, every custom text of `i18n\en.isl` (and the finished page) must resolve at run time with its arguments filled in, and differ between the languages with the Japanese one in Japanese script. Each run, against a private key `HKCU\Software\MemocampusInstallerTest\<random>` and a scratch folder: id and path validation, JSON text and escaping, UTF-8 without BOM, a path with Japanese characters parsed back by `ConvertFrom-Json`, fresh registration, update, conflicts, a key without a default value, a failure injected at each of four steps on a fresh and on an existing registration, a failing rollback reported, an unrelated registration unchanged, and rollback refusing to remove a foreign value. It is not the installer: it installs nothing, makes no uninstall record, never touches Chrome's keys, and removes its key and folder. |
| `installer\run-lifecycle-test.ps1` | compiles `lifecycle-selftest.iss` (the real `nmh.pas` and `lifecycle.pas`). **Registry part (76 checks, private keys only, run in English and in Japanese; the same checks must pass in both):** removal of a registration (own, own with other values or subkeys, foreign, no default value, non-string default, spelling), manifest removal (own bytes, foreign bytes, another id), Run value ownership (own quoted/unquoted/capitals/trailing blanks; development exe, same name in another folder, arguments, odd quoting, another program, empty, REG_DWORD, another value name; neighbours untouched), the whole cleanup, a failure in each of its two steps and the retry, running it twice. **Tray part, against real `memocampus-tray.exe` copies** started from scratch folders in the tray's isolated mode: T0/T1 no tray of ours (others "left alone"), T2 quit through the tray's own path with exit code 0 and `quit_done ... controller=completed`, T3 same-named tray at another path left running, T4 two candidates at the same path, T5 a suspended (unresponsive) tray: reported after a bounded wait, **not terminated**, then quits normally once resumed, T6 a file held open by another process is reported and unchanged. The trays already running on the machine are recorded first and must still run at the end |
| mutations of the above | the registry part was run against 10 deliberate breaks (unregister ownership, recursive key delete, Run path check, string check, manifest content check, cleanup order and error handling, wrong value name): 8 are caught; 2 survive and are equivalent (the quote check is redundant with the path comparison, and the "still registered" guard in the cleanup is unreachable without a race). The process mutations were **not** run: a broken owner check would act on a real tray |
| `installer\verify-dist.ps1` | the pipeline (54 rules): workflow permissions, triggers, no secret, no release/tag/upload, exact action versions and the lock file, no cache, inputs only through env, job order, shared explicit StageDir, exact `.iss` sources, staged Tray icon check, post-compile component hash verification and build-info identity records, channel-specific upload names, version and release-gate rules, static CRT and PE checks, and no key material. `-Negative`: 47 deliberate breaks and nine version combinations in scratch copies. Limit: text only, it cannot show that GitHub runs the workflow as written |
| `npm test` | includes `tests/extension/host-config.test.js` and `tests/installer/package-extension.test.js` (15 tests: the product profile, the untouched working copy, reproducibility, and 12 refusals that must leave no ZIP) |
| `installer\e2e-snapshot.ps1` | read-only evidence tool for the acceptance file: `-Take` / `-Compare` of the registrations, Run and StartupApproved, install and data folders (hashes) and processes |

## Release build and distribution (3B-4)

Distribution: the user takes `Memocampus-Setup-x64.exe` from GitHub Releases; Setup installs the three programs and
the Chrome connection; the user then adds the extension from the Chrome Web Store themselves and approves the vault
and remembering in the extension's first-run onboarding. No extension is installed, forced or registered by Setup, and
no Chrome policy or registry entry for extensions is written. Per-user, no administrator.

### The last page

Two choices, both **unticked** by default, both absent in a silent install (`skipifsilent`) and in a failed one
(`postinstall` entries run only after a successful install):

| Choice | What it does | Notes |
|---|---|---|
| Start Memocampus now | starts `{app}\memocampus-tray.exe`, no arguments, no environment, as the user (`nowait`, `postinstall`) | A tray already running refuses a second start by itself (single instance, exits quietly). **Starting the tray is not starting to remember**: the tray's first start only creates its own settings, and the default there is "start at logon" (`controller.rs first_run`), which the page says in so many words; the vault, the policy and the MCP publication are not touched. That side effect is why the box is unticked, also after an update: an update that closed the tray never restarts it unasked |
| Open Memocampus in the Chrome Web Store | opens the published listing `https://chromewebstore.google.com/detail/memocampus/<extension id>` in the default browser (`shellexec`) | The address is built from the same `/DChromeExtensionId` the manifest trusts; with the release gate's id it is exactly the listing the READMEs link (`tests/docs/readme.test.js` compares the two). Only in a build with `/DStoreListing`; no such entry in any test build; `StoreListing` together with `InstallerTestMode` stops the compile. It runs only after the installation has completed, when the user clicks Finish, as the user; if the page cannot be opened (no browser, no network), Inno Setup shows its own error and the installation stays complete (a scratch probe with Inno Setup 7.1.1: `ShellExecuteEx failed` was logged after "Installation process succeeded", the next entry still ran and Setup exited with 0) |

The page text says what "finished" means: the programs and the Chrome connection are installed, **nothing more**. The
Chrome extension, choosing a vault and starting to remember are separate steps, done in Chrome, only on the user's approval.

### Languages: English and Japanese (Issue #75)

Setup, its last page, its warnings and its uninstaller speak English or Japanese. Only Inno Setup's own mechanism is
used; nothing else about the installation depends on the language.

| What | How |
|---|---|
| Default | the Windows **UI language** (`LanguageDetectionMethod=uilanguage`): Japanese Windows gets Japanese, every other UI language gets English, because English is the **first** `[Languages]` entry (Inno's fallback) |
| Choice | the *Select Setup Language* dialog is always shown (`ShowLanguageDialog=yes`), preset to that default; `/LANG=english` or `/LANG=japanese` chooses without the dialog |
| Update | the language of the installation being updated is preset (`UsePreviousLanguage=yes`; the dialog is still shown) |
| Uninstall | the uninstaller uses the language of the last install or update (Inno stores that language's messages with it); it shows no language dialog |
| Texts | `installer\i18n\en.isl` and `installer\i18n\ja.isl`, read after Inno's official `Default.isl` / `Languages\Japanese.isl`: the finished page (`[Messages]`) and every custom text (`[CustomMessages]`, used through `{cm:...}` in `[Run]` and `MsgText(...)` in the code). UTF-8 without a BOM, no `#` lines |
| Not translated | identifiers and what the code or a person matches: `ROLLBACK_FAILED`, host names, paths, registry keys, extension ids. The **details** inside a message (the `Err` of a failed registration, the uninstall `Report` with its `KEPT` / `FAILED` lines) stay English in both languages: they are also the setup log lines, and the uninstall decision reads `KEPT` / `FAILED` from them |
| Out of scope | the Chrome extension, the side panel and the tray itself (the tray's menu is Japanese only; the texts of both languages name its items as they are shown, the English one with a gloss: `"終了" (Quit)`, the only Japanese `verify-static.ps1` allows in `en.isl`) |

The test and the product build carry the same languages (nothing of it is inside `#if`). A text that one language lacks,
an argument (`%1`..`%9`) that differs, an untranslated `ROLLBACK_FAILED`, a literal text in a message box, or code that
branches on the language is a failure of `verify-static.ps1` (and each has a `-Negative` mutation). The two Pascal
self-tests run once per language and must pass the same checks, and every text must resolve at run time in both.

### Versions

`build.ps1 -Version x.y.z` is the one build input for the Windows app (`AppVersion`, the Setup file's version resource).
No default; each part a plain number up to 65535, no suffix; `-Tag` (when given) must be exactly `v<Version>`; the
Setup file's `FileVersion` is read back and must start with the version. The Inno AppId is untouched. The Windows product
tag is `vX.Y.Z`. For product builds, Native Host, MCP Server, Tray and visible-store must all declare the same
version as the installer input in their respective Cargo.toml files. The Windows version is currently 0.2.0.
The installer contains three executables and registers the approved Store ID. It does not bundle the extension.

The extension is versioned in `extension/manifest.json` and tagged `extension-vX.Y.Z`. For the independent
0.2.1 release, use `extension-v0.2.1` and run
`node scripts/package-extension.mjs --out <empty-directory> --expect-version 0.2.1`.
The workflow packages the extension separately. Its optional `extension_version` input checks the expected
extension version for either channel. When omitted, including on a PR, the manifest supplies the expectation.
A mismatched input fails packaging. No tag push triggers the Windows workflow. Only manual dispatch can build
Windows setup, and its optional tag input accepts only the Windows tag matching the requested version.

The existing `v0.2.0` tag remains the historical combined release. Version numbers do not establish
protocol compatibility. Check the Native Messaging contract, including the existing `host_capabilities`
response and `profile_scope_v1`, before releasing either component. Lockfile, policy and settings schemas
retain their own versioning.

### The two channels

| | `test` | `product` |
|---|---|---|
| Purpose | exercise the installer in CI / a VM | the release candidate |
| Extension id | synthetic, always the same, refused for `product` | only from `installer\release-gate.json` |
| Compile | `/DInstallerTestMode` (own AppId, own folder, private registry keys, no Run section, no Store link) | `/DStoreListing`, real AppId and keys |
| Output | `dist\test\Memocampus-Setup-x64-INSTALLER-TEST.exe` + `NOT-FOR-DISTRIBUTION.txt` | `dist\product\Memocampus-Setup-x64.exe` |
| CI artifact | `INSTALLER-TEST-NOT-FOR-DISTRIBUTION` (7 days) | `memocampus-windows-release-candidate` (30 days) |

**The release gate** (`installer\release-gate.json`): `extensionId` holds the published Web Store id,
`cdklofjfcjagkaclekmicliailmlnfla`, recorded by the product owner (Issue #89). It was `null` until the Web Store item
existed; with `null` (or a malformed, synthetic or made-up id) `build.ps1 -Channel product` refuses to build ("the release
gate is closed"), so no product installer and no Web Store link can be made with a made-up id. Both channels also write
`SHA256SUMS.txt` and `build-info.json` (version, channel, git commit, whether the working tree was modified, Inno
version, `"signed": false`, plus each packaged EXE's file name, byte size and SHA-256 from the explicit StageDir).
A failed check or compile removes the output folder: nothing half-made is left to be picked up.

### Chrome extension package

`node scripts/package-extension.mjs --out <dir> [--expect-version x.y.z]` copies `extension\` to a temporary folder,
switches **that copy** to the `product` profile, and zips only the copy. The working tree is never rewritten (a test
compares the file's hash before and after). It refuses, and leaves no ZIP: Manifest V2, a non-numeric version, a
version other than the expected one, a manifest `key`, any `.env`, key/certificate, `.map`, `.log`, `.test.` file or
nested ZIP, another file naming the dev or legacy host, a changed product host name. The ZIP is reproducible (sorted,
fixed time stamps) and `memocampus-extension-<version>.zip.sha256` is written next to it. The Windows installer does not
contain the extension.

## v0.2.0 clean installation

An in-place upgrade from v0.1.0 is not supported. Close Memocampus and uninstall v0.1.0 from Windows Settings or its
uninstaller before installing v0.2.0. The installer refuses to continue when a Memocampus executable or uninstaller
remains in its fixed program directory. Do not work around that refusal by deleting the whole data directory.

Before uninstalling, close AI clients that may have started the old MCP Server. If an AI client launches a separate
copy of `memocampus-mcp.exe`, stop that client and handle that separately placed executable using the client's own
configuration; the Memocampus uninstaller cannot discover or remove copies outside its install directory. Do not leave
an old MCP Server running against the legacy approval.

The old Native Host's legacy publication is stored in `%LOCALAPPDATA%\Memocampus\config.json`. The v0.2.0 Native Host
never selects that config as a Profile config and never imports its approval or token. On each Native Messaging startup,
it runs the existing legacy-publication withdrawal. After installing v0.2.0 and making one normal request from the
matching v0.2.0 Extension, inspect this file with a read-only JSON viewer. Do not edit it or copy/display the `activeVault`
or `publication.vaultToken` values. Classify only a readable, valid, understood config: a missing file, a valid version 1
config (which has no publication decision), a version 2 config with no `publication` decision, or a version 2
`publication.state` of `pending` means there is no confirmed publication recorded. A version 2 state of `confirmed`
means the approval remains; do not run an old MCP executable. Make one further normal Native Messaging request and inspect
again. If it is still confirmed, the file cannot be read or parsed, its version or shape is not understood, or the state
is anything other than `pending`/no decision, treat withdrawal as unconfirmed and ask the product owner. Do not infer
revocation from a missing diagnostic. Uninstalling v0.1.0 alone does not revoke this approval. Withdrawal changes only
the old publication state; it does not delete the Vault, its key, or other data.

The old Tray settings file is `%LOCALAPPDATA%\Memocampus\tray-settings.json`. Back it up or rename that file explicitly
before the first v0.2.0 Tray start. The v0.2.0 Tray does not migrate the old format and refuses to overwrite an
unrecognized settings file. Do not delete the whole `%LOCALAPPDATA%\Memocampus` directory: it may contain Vaults, keys,
backups, logs, and other user data.

Install the v0.2.0 Chrome Extension and v0.2.0 Windows package as a matching pair. In the new Extension profile, select
the intended Vault again. Create a new MCP Instance in the Tray, review its saved Vault target, and explicitly grant
publication approval. Update the AI client's MCP connection to the new Instance endpoint and credentials. Old Profiles,
approvals, tokens, and client connection settings are not migrated.

### CI: `.github/workflows/windows-dist.yml`

Triggers: pull requests that touch the installer or the extension (the cheap job only) and a manual "Run workflow".
Permissions: `contents: read`, nothing else; no secret is read; no tag, release or upload to the Web Store anywhere.

| Job | What it does |
|---|---|
| `checks` | Inno Setup 7 bootstrap; `npm test`; `verify-static.ps1` (+ `-Negative`, `-Compile`); `verify-dist.ps1` (+ `-Negative`); the Native Messaging and lifecycle Pascal self-tests (the lifecycle one with `-SkipTrays`: the real-tray checks are not run on a hosted runner); the extension package, uploaded as `chrome-extension-store-package` |
| `build` (manual only, needs `checks`) | fmt, tests, clippy, release build of `native-host`, `mcp-server`, `tray` into one fresh target dir (**no cache**); `stage.ps1 -BuildDir ... -NotOlderThan <job start>` (a stale executable is refused); `build.ps1` with the dispatch inputs (passed through the environment, never spliced into script text); upload by channel |

Tray window tests need a desktop; the workflow runs the tray's tests with `--features no-desktop`, which reports them as
*ignored* (counted, never passed), the same as `ci.yml`. The job summary says so, and says that the real installer
install/update/uninstall is NOT_RUN. Actions are pinned to exact versions and listed in `actions.lock` (the
`upload-artifact` entry was added by hand from the tag's commit: run `gh actions-lock` to regenerate it).
No hard-coded owner: nothing refers to the repository's owner, so it keeps working after a move to an organisation.

**The stage check in the `build` job**: the step "Installer static checks incl. the stage (after staging)" runs
`verify-static.ps1`, which looks for the stage only in `installer\stage`, while the workflow stages into
`target-dist\stage`. In run 49132949772 that check therefore printed `SKIP  stage folder absent`. The same rule, that the
stage holds exactly the three executables, is enforced by `build.ps1` on the explicit `-StageDir` (it stops the build
otherwise), together with each entry being a file, the recorded size and SHA-256, the import-table check, the staged Tray
icon check and the recheck after compiling; that run's build passed them. The step's name says more than it checks on
the runner; the workflow has not been changed for this.

**Inno Setup on the runner**: an existing `C:\Program Files\Inno Setup 7` is used (and `build.ps1` still insists on exactly
7.1.1, read from the compiler's own output). If it is absent the job downloads the installer named by the repository
variables `INNO_SETUP_URL` (https; `jrsoftware.org`, or the one exact official GitHub release file `https://github.com/jrsoftware/issrc/releases/download/is-7_1_1/innosetup-7.1.1-x64.exe`, nothing else on GitHub) and `INNO_SETUP_SHA256`, compares the hash and only then runs
it. Without those variables the job stops. The `build` job has run on GitHub by hand (the review pre-release
`v0.1.0-review.1` was built that way, product channel), so the bootstrap, the Rust build and the artifacts are proven on
the runner; a run proves the build, not the installer's behaviour on Windows (`E2E-ACCEPTANCE.md`).

**Inno Setup licence (open question, a release blocker until the product owner decides)**: the licence file shipped with
7.1.1 (`license.txt`) grants use "for any purpose, including commercial applications" on its conditions (keep the
copyright notices, do not misrepresent the origin, mark modified versions). Separately, the compiler of an unlicensed
copy prints `Non-commercial use only` in its output (seen in a 7.1.1 compile), and the publisher's order page
(`https://jrsoftware.org/isorder.php`) asks commercial users, defined there by annual revenue above USD 5000 with
donations to open-source or freeware counted, to buy a commercial licence, while saying it is "not strictly required" and
that non-commercial users are not asked to. Whether Memocampus's distribution counts as commercial use under that
request is not something this repository can establish: the product owner decides it (buy a licence, or record why
none is needed) before the public release.

### C runtime: no Visual C++ Redistributable (release blocker found on a clean VM)

A clean Windows has no `VCRUNTIME140.dll`; the first clean-VM run showed the tray refusing to start. The dynamic C
runtime was the cause: all three executables imported `VCRUNTIME140.dll` (plus the `api-ms-win-crt-*` Universal CRT,
which is part of Windows 10/11 and not a problem). Each crate now has `.cargo\config.toml` with
`rustflags = ["-C", "target-feature=+crt-static"]` for `x86_64-pc-windows-msvc`, so dev, test, clippy and release builds
all link the same way (there is no separate "distribution" flag to forget; do not set `RUSTFLAGS`, it would replace the
file's setting, and `verify-dist.ps1` rejects it in the workflow). Nothing is bundled or downloaded; no administrator
rights are needed. `scripts\pe-imports.mjs --check <exe>...` reads the real import table; `build.ps1` runs it on the staged
files and refuses the build if any Visual C++ runtime DLL (`vcruntime*`, `msvcp*`, `concrt*`, `vcomp*`, ...) is imported.

Imports before / after (the three files): `vcruntime140.dll` plus 8 to 12 `api-ms-win-crt-*` DLLs in each before; after, only
Windows system DLLs (`kernel32`, `user32`, `advapi32`, `ws2_32`, `crypt32`, `ntdll`, `bcryptprimitives`,
`api-ms-win-core-synch`, and for tray/native-host `ole32`, `shell32`, `comctl32`, `gdi32`, `combase`). Static linking
makes each file about 2 to 10 percent larger. Fallback if it ever has to be undone: the Microsoft Visual C++
Redistributable would have to be shipped as Microsoft's own installer, which needs administrator rights, so it is not
used.

On the clean VM (`E2E-ACCEPTANCE.md` A10): install the new setup, start the tray from the Start menu (it must start, no
VCRUNTIME error); `memocampus-native-host.exe` and `memocampus-mcp.exe` are started by Chrome and an MCP client, not by
hand. With the test build, Chrome reaches the executable only through the temporary development registration described
under "Isolated installer test".

### Code signing and SmartScreen

The Setup program is **not signed** (no certificate), and `build-info.json` and the job summary say so. Windows
SmartScreen will show "Windows protected your PC / unknown publisher" until the file builds reputation or is signed:
tell testers to use "More info", then "Run anyway", only for a file whose SHA-256 matches `SHA256SUMS.txt`. Where signing
goes later: in `build.ps1`, after the compile and before the hash and `build-info.json` (sign, verify the signature,
then hash the signed file), with the certificate coming from a protected store or secret in a separate, approved job.
No key, certificate or signing service is referenced anywhere now, and no secret may be added to this repository.
v0.1.0 is planned to ship unsigned; that is approved, or not, by the product owner just before the release. Users are
never told to switch any Windows protection off (SmartScreen, Microsoft Defender or another).

### Before v0.1.0 is made public (blockers)

Resolved: the Chrome Web Store extension id is recorded in `installer\release-gate.json` (Issue #89); the manual workflow
has run on GitHub and built a product installer; the extension version is 0.1.0 in the Web Store and in
`extension\manifest.json`, the app version for the release is 0.1.0 (no version is raised). The release candidate was
built by `windows-dist.yml` (product channel, `0.1.0`) from `main` after Issue #100 (Slice 3, above). The review
pre-release `v0.1.0-review.1` is kept as it is and is not the release: its assets are never reused.

Open:

1. The v0.1.0 release rule of `installer\E2E-ACCEPTANCE.md` (R1 to R7), on **that** Setup file (same SHA-256). It
   records the product owner's VM observations as PO-CONFIRMED, never as PASS, and states the residual risk the
   product owner accepted: that the uninstall keeps the user's data (C5) has not been checked directly on a real
   machine. Windows 11 x64 is the verified platform; Windows 10 is not verified; Windows Server is not supported.
2. The release notes disclose what was not verified (the rule lists it) and tell users of the review build
   `v0.1.0-review.1` to uninstall it before installing v0.1.0.
3. A decision to ship unsigned (or code signing), and on the Inno Setup licence (above).
4. Independent review and the product owner's approval. Then, by hand: the annotated tag `v0.1.0` on the commit the
   accepted release candidate was built from (its `build-info.json` `gitCommit`), never moved; the GitHub Release with
   exactly the accepted files, not a rebuild. Nothing is resubmitted to the Chrome Web Store.

## Isolated installer test (not done yet)

Use a separate Windows user or a VM, never a development profile. Build the **test build**, which is a different
program from the product installer: another AppId, folder `%LOCALAPPDATA%\Programs\MemocampusInstallerTest`,
output `installer\out-test\Memocampus-Setup-x64-INSTALLER-TEST.exe`, and the private registry key
`HKCU\Software\MemocampusInstallerTest\NativeMessagingHosts\io.github.memocampus.vault` instead of Chrome's. Chrome
cannot see that registration; the test verifies the installer's behaviour, not a Chrome connection.

This is intended, and it is not relaxed. Three things differ from what an unpacked extension asks for, each on
purpose: the registry location (the private key above), the extension id (`allowed_origins` holds the synthetic
`abcdefghijklmnopabcdefghijklmnop`, while an unpacked extension's id comes from its folder path) and the host name
(the repository's extension uses `com.memocampus.vault`, profile `legacyDev`). So Chrome logs
`Can't find manifest for native messaging host com.memocampus.vault` after only the test build is installed.

To check that Chrome can start the installed executable in a disposable clean VM (E2E A10), register it temporarily
with the existing development script under `com.memocampus.vault`, using the unpacked extension's real id,
`-BinaryPath` set to the test build's installed `memocampus-native-host.exe` and `-ManifestPath` in a VM work folder,
and remove it afterwards with `uninstall-native-host.ps1 -ManifestPath <same path>`. The exact steps are in
`E2E-ACCEPTANCE.md` ("Temporary development registration"). That registration is a development one: it does not
verify the installer's product registration, which needs the product build and the Web Store extension (A3: no longer
blocked, since `release-gate.json` has the id, but NOT RUN).

```powershell
ISCC.exe /DAppVersion=0.0.0 /DChromeExtensionId=<a test id> /DInstallerTestMode installer\memocampus.iss
```

The id you pass is a test value and must never be used for a release. The product compile has no test code and
never touches the private key (`verify-static.ps1` checks the key of each mode).

The test build also uses the private Run key `HKCU\Software\MemocampusInstallerTest\Run`, and its tray path is its
own install folder, so it can only ever ask a tray that runs from that folder. Isolation by AppId and folder is not
enough on its own: the check that it cannot touch a running tray of another folder is the owner verification above,
proven with a tray at another path in `run-lifecycle-test.ps1` (T3) and with the machine's own running tray (T0, and
"still running" at the end).

To do there: install; check the three files, the manifest, the private key, the Start menu entry; start the tray from the
Start menu; install again (update): the tray quits, the files are replaced, the tray is not restarted, `tray-settings.json`
unchanged; pre-create the key with another path and confirm Setup stops before installing; hold `memocampus-mcp.exe` open
from another process and confirm Setup stops with the guidance; make the install folder read-only and watch the failure;
uninstall and confirm: the manifest, the registration and the files go, a foreign value in the Run key and a foreign
registration stay, `StartupApproved` and `%LOCALAPPDATA%\Memocampus` are unchanged; and observe the three Inno behaviours
named above (Abort in `ssInstall`, `DeinitializeSetup` after a failed copy, `usUninstall` before file removal).

## Not in these slices (later)

- Code signing (see "Code signing and SmartScreen" below).
- Publishing anything: a tag, a GitHub Release, the Chrome Web Store upload. The pipeline below builds artifacts only.
- Changing the committed `HOST_PROFILE` from `legacyDev` (a decision after the development setups have moved).

## User data is kept

The installer never names `%LOCALAPPDATA%\Memocampus`, a vault, a backup, a key, the policy, the settings, the
bearer token or the Chrome profile. Uninstalling leaves all of them.

A user who has set `MEMOCAMPUS_APP_DIR` themselves keeps it: the tray started from the Start menu then runs in its
read-only verification mode (no logon registration) and uses that folder. The installer neither sets nor reads it.

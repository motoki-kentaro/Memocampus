<p align="center">
  <img src="assets/logo.svg" alt="Memocampus" width="320">
</p>

<p align="center">
  <img src="assets/copy.svg" alt="No More Bookmarks." width="480">
</p>

<p align="center"><a href="README.md">日本語</a> | <strong>English</strong></p>

[![CI](https://github.com/motoki-kentaro/Memocampus/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/motoki-kentaro/Memocampus/actions/workflows/ci.yml?query=branch%3Amain)
[![Rust Native](https://img.shields.io/badge/Rust%20Native-B7410E?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![MCP Server](https://img.shields.io/badge/MCP%20Server-000000?style=flat-square&logo=modelcontextprotocol&logoColor=white)](https://modelcontextprotocol.io/)
[![Chrome MV3](https://img.shields.io/badge/Chrome%20MV3-4285F4?style=flat-square&logo=googlechrome&logoColor=white)](https://developer.chrome.com/docs/extensions/develop/migrate/what-is-mv3)
[![SQLCipher](https://img.shields.io/badge/SQLCipher-003B57?style=flat-square&logo=sqlite&logoColor=white)](https://www.zetetic.net/sqlcipher/)

Memocampus records web pages, images and page originals from Google Chrome on Windows in a Vault on your own PC, where you can search and rediscover them. You own and manage your browsing data, without depending on one AI provider.

> [!IMPORTANT]
> v0.2.0 introduces Vaults per Chrome profile, multiple MCP instances, and per-instance publication approval with HTTP Bearer token authentication. Get the Windows app from [GitHub Releases](https://github.com/motoki-kentaro/Memocampus/releases) and the extension from the [Chrome Web Store](https://chromewebstore.google.com/detail/memocampus/cdklofjfcjagkaclekmicliailmlnfla), and use extension v0.2.1 with Windows app v0.2.0. In-place upgrades from v0.1.0 are unsupported ([section 9](#9-moving-from-v010-and-uninstalling)).

## 1. What Memocampus is

- **Automatic recording**: the URL, title and time of the pages you open in Chrome are recorded in the Vault. Recording does not begin until you press "Start remembering" during the initial setup.
- **Manual saving**: from the context menu you can save images, or a whole page (in MHTML format), to the Vault.
- **Search and review**: the side panel and the History page let you find records by URL, title and date.
- **Stored locally**: records are stored in the Vault (an SQLite file) on your PC. A new Vault is encrypted by default.
- **Vaults per Chrome profile**: each Chrome profile has its own Active Vault selection. You choose the Vault; a missing Vault is not recreated automatically. A Vault cannot be occupied by multiple profiles at once.
- **AI integration (optional)**: only if you approve it, an MCP client (an AI app such as Claude Desktop) can read part of the Vault. Without your approval, no records are given to MCP clients.
- **Multiple MCP instances**: manage instances in the Windows tray, each with a fixed Vault target and separate publication approval. They are independent of Chrome profiles' Active Vaults, and MCP servers read only their configured targets.

> [!NOTE]
> Normal records are stored in the local Vault. However, once you approve MCP integration, data given to an MCP client is under that client's control, and depending on the client it may be sent to its AI provider.

Privacy policy: <https://memocampus.github.io/en/privacy/>

## 2. Requirements

- Windows 10 / 11 (x64). Operation has been checked only on Windows 11 x64; Windows 10 is not verified. Windows Server is not supported (section 3).
- Google Chrome 116 or later (Windows)
- Both of these two parts are needed:
  - **The "Memocampus" Chrome extension**: the screens, and accepting what is recorded.
  - **The "Memocampus" Windows app**: saving into the Vault (Native Host), the MCP server and the tray program. It is installed with the installer `Memocampus-Setup-x64.exe`.

The extension cannot record on its own. Without the Windows app, the extension shows "Cannot connect to the Native Host. Check that it is installed and registered."

The extension and the tray are available in Japanese and English. The extension follows Chrome's display language and the tray follows Windows' display language; any other language gets English.

## 3. Getting and installing

Memocampus has two parts, installed separately. Neither can record on its own (section 2).

| Part | Where to get it | Current status |
|---|---|---|
| Chrome extension "Memocampus" | [Memocampus page in the Chrome Web Store](https://chromewebstore.google.com/detail/memocampus/cdklofjfcjagkaclekmicliailmlnfla) | Published. You add it to Chrome yourself, in the store |
| Windows app (Native Host, MCP server, tray) | `Memocampus-Setup-x64.exe` on [GitHub Releases](https://github.com/motoki-kentaro/Memocampus/releases) | v0.2.0. Check the SHA-256 against `SHA256SUMS.txt` in the same release |

### Installation steps

1. Read the [clean installation instructions in the Installer README](installer/README.md#v020-clean-installation). In-place upgrades from v0.1.0 are unsupported.
2. Download the v0.2.0 Windows installer from GitHub Releases and verify it against `SHA256SUMS.txt` in that release. The installer does not install the extension.
3. Add the Memocampus extension from the Chrome Web Store and check that the extension is v0.2.1 to use the MHTML save failure list.
4. Complete the [initial setup](#4-initial-setup) in the Chrome profile you want to use, then optionally configure an MCP instance in the tray.

### Release status

- The Windows app remains at v0.2.0. Extension v0.2.1 is an extension-only update distributed through the Chrome Web Store. You do not need to reinstall Windows app v0.2.0.
- The Windows app does not update itself. Check the release information for update instructions.
- In-place upgrades from v0.1.0 to v0.2.0 are unsupported. Uninstall the old version before a clean installation (see the [Installer README](installer/README.md#v020-clean-installation)).
- How to build and try it from source is in the [developer guide](docs/development.md) (for developers).

### What the installer does

The installer installs for the signed-in Windows user only. No administrator rights are needed.

| What | Details |
|---|---|
| Programs | Places three programs (Native Host, MCP server, tray) in `%LOCALAPPDATA%\Programs\Memocampus` |
| Connection with Chrome | Registers the Native Host for this user in the registry (HKCU) so that Chrome can start it. The only extension allowed to connect is the Chrome Web Store version of Memocampus |
| Start menu | Adds "Memocampus" (the tray) |

What the installer does **not** do: install the extension, create a Vault, start recording, approve MCP integration, or change `%LOCALAPPDATA%\Memocampus` (where the Vault and settings are kept). You do all of these yourself after installing.

The last page offers "Start Memocampus now" and "Open the Chrome Web Store" (both are off by default). The store choice opens a page; it does not install the extension. Tray has a Windows logon start setting, but it does not create an MCP instance automatically. To start a server, configure an instance, approve its target, and start it. Tray also lets you reload settings, open its log folder and quit.

> [!WARNING]
> The installer is not code-signed, so Windows SmartScreen may show a warning. Download it from GitHub Releases and verify that its SHA-256 matches `SHA256SUMS.txt` in the same release. PowerShell's `Get-FileHash .\Memocampus-Setup-x64.exe` shows the SHA-256.

### What was confirmed for v0.2.0

- The v0.2.0 acceptance test (UAT-12) was run with the release candidate installer on a real Windows 11 x64 PC that already had Vaults and settings. The result is PASS WITH NOTES, with no release blocker. It confirmed:
  - the uninstaller closing a running Tray and MCP servers properly before removing the programs
  - Vaults, encryption keys, settings, publication approvals and Bearer tokens being kept across uninstall, reinstall and sign-in again, with no unexplained change
  - neither the Tray nor an MCP server starting by itself after reinstalling and signing in again
  - once the Tray is started, the existing MCP instances starting with their existing settings and tokens; requests without a token, with a wrong token or with another instance's token being refused; reading through MCP not changing the Vault
  - the existing Active Vault being used without selecting it again, and the encrypted Vault opening without entering the Recovery Spell again; existing records being found and new records being saved
- Not confirmed: the separation between multiple Chrome profiles, reconnection from an external AI client (replaced by direct MCP protocol calls), restoring from a backup, and a formal test of the release candidate's uninstaller. The extension connection was checked with an unpacked copy built from the same source as the store version.
- What was tested is the release candidate file. Verify the file distributed on GitHub Releases with that release's `SHA256SUMS.txt`. Details are in the [acceptance record](installer/E2E-ACCEPTANCE.md).

### What was confirmed for v0.1.0

- For v0.1.0, the project owner ran the same installer as the published one (identical SHA-256) in an isolated Windows 11 x64 VM and checked the following. These are not v0.2.0 acceptance results.
  - the installation completing (a normal install and a silent install)
  - the extension added from the Chrome Web Store connecting to the installed Native Host
  - visits being saved to the Vault and found by search
  - the registration of the connection with Chrome allowing only the official extension ID
  - the choices on the last page working as expected, and the installation completing offline
  - the uninstall completing
  - the MCP server starting (checked with a product build earlier than v0.1.0)
- For what was confirmed for v0.2.0, see "What was confirmed for v0.2.0" above. Do not treat the v0.1.0 checks above as a guarantee of v0.2.0 behavior.

## 4. Initial setup

1. Press the Memocampus button in Chrome's toolbar to open the side panel.
2. Prepare a Vault in this Chrome profile's settings (⚙).
   - Choose "Encrypt (recommended)" or "Do not encrypt" (see [section 7](#7-vault-encryption-backup-and-restore) for the difference).
   - Choose "Create in the default location" (`%LOCALAPPDATA%\Memocampus\memocampus.sqlite3`), "Choose a location and create…", or "Open existing Vault…".
3. For an encrypted Vault, the **Recovery Spell** is shown once. It has 43 characters (`A–Z a–z 0–9 - _`, case-sensitive). Write it down, press "I have written it down. Continue to the check", and enter all 43 characters again to finish creating the Vault.
4. Review Privacy settings. Automatic recording rules are shared among this Windows user's Chrome profiles.
5. In Privacy settings, press "Start remembering in this profile". Recording and the Active Vault are per profile. Pages visited before recording starts are not added later.
6. To record in another Chrome profile, choose a Vault and start recording there separately. One Vault cannot be used by multiple profiles at the same time.
7. If you want MCP integration, create an MCP instance in Windows Tray, set its Vault target, and explicitly approve publication ([section 8](#8-mcp-integration)).

> [!WARNING]
> The Recovery Spell is shown only once, when the Vault is created. It cannot be shown again.
> - With the Vault file and the Recovery Spell, the Vault can be opened on another PC or after reinstalling Windows. If you lose the spell, you cannot recover it on another PC or restore a backup of the encrypted Vault.
> - Creating a backup of an encrypted Vault also needs the spell. If you lose it, you cannot create backups until you reissue it (section 7).
> - Anyone who knows the spell and obtains the Vault file can read its contents. Keep it in a safe place, separate from this PC, where others cannot see it.
> - Entering it again only checks what you typed; it does not prove that the spell is stored safely.

## 5. Basic use

The side panel has four tabs: "URL", "Image", "Page" and "Settings" (⚙).

### URL: searching your records

- Search the recorded visits by part of a URL or title. The calendar button ("Filter by visit date") narrows the results to a date.
- "Record all tabs" records the URL and title of every open normal tab at once.
- The "History" button ("Open History in a new tab") opens the full-page History.

### History: looking back by date

- The "Calendar" shows the days that have records. Choose a day to list its records.
- "Filter by domain" narrows the list to a domain (match type "Exact" or "Regular expression").

### Image: saving images

- Right-click an image on a web page and choose "Save to Memocampus" to save the original image file to the Vault.
  - Formats: PNG, JPEG, GIF, WebP, AVIF and BMP, up to 32 MiB per image. SVG is not saved.
  - The same image (a file with identical contents) is stored once; saving it again adds a record of the time and URLs (its save history).
- The "Image" tab lists the saved images.
  - Click a tile to show its "Save history" and "Tags".
  - Right-click a tile for "Copy image" and "Export as a file".
  - "Filter by tag" narrows the list to one tag.

### Page: saving pages (MHTML)

- Right-click a page and choose "Save page to Memocampus" to save the page of the tab you clicked in to the Vault as Chrome's MHTML original. A link's target page is not saved.
  - Only `http` / `https` pages can be saved, up to 128 MiB each.
  - Pages in incognito windows are not saved.
- If you request a manual save on an unsupported page (such as `chrome://`) or in an Incognito window, a toast says “This page is not eligible for saving.” The extension does not store this notice or add it to the Page failure list. Unread notifications and the “!” badge stay unchanged. Privacy exclusions during automatic recording do not trigger this toast.
- Review failed saves in the Page tab. The toolbar “!” stays on while any failure is unread, even after a successful save. “Mark as read” keeps the notification available. “Delete notification” removes only the notification. Other warnings can also keep “!” on.
  - Notifications cover all Vaults in this Chrome profile. The extension stores the time, reason code, abbreviated target Vault identifier when known, notification ID and read status in plain text. Notifications omit page URLs and titles.
- The "Page" tab lists the saved pages.
  - Saves of the same URL are shown together. You can search by part of the URL or title.
  - "Export MHTML" on each save record writes the original, unchanged, to a file.
  - Full-text search of the page contents and viewing MHTML are not supported.
- Saved pages are not offered to MCP clients.

> [!CAUTION]
> An MHTML file contains the page exactly as it was displayed when saved. If you save a page you were signed in to, personal information such as names and messages is included. Choose carefully which pages you save.

### Deleting, and actions on one item

- Each URL, image and page row has delete buttons, such as "Delete this visit", "Delete everything for this URL", "Delete this image" and "Delete this save record".
- A delete button first shows "Confirm deletion" with what will be deleted and how many. Nothing is deleted until you press "Delete".
- "Choose an action…" adds one of these rules for that URL (section 6):
  - "Add to the Never Save group"
  - "Add to the Hide from MCP group"
  - "Allow MCP access"

> [!WARNING]
> Deletion cannot be undone. There is no trash.
> - Deletion is done in the application. It does not guarantee that the data can no longer be recovered physically from the disk (the Vault file, SQLite's temporary files, the storage media). The Vault file does not get smaller either.
> - Backups made before the deletion still contain the deleted data.

## 6. Privacy Gate and incognito windows

### Privacy settings (Privacy Gate)

Automatic recording (visiting pages and "Record all tabs") is checked against the rules in the "Privacy settings" every time, before anything is recorded. Open the settings from the first-run guide, or with "Privacy settings" in the Settings tab.

| Group | Effect | What it does not do |
|---|---|---|
| "Never Save group" | Matching pages are no longer recorded automatically from now on | **It does not delete records already in the Vault.** To remove them, delete them as described in section 5 |
| "Hide from MCP group" | Recorded in the Vault, but never shown to MCP clients, in results or in counts | **It does not stop the recording itself** |
| Basic protections | Protect sign-in and authentication pages, URLs that carry credentials and the like from the start | — |

- The rules are shared by all Vaults (`%LOCALAPPDATA%\Memocampus\policy.json`).
- When the settings cannot be read (not initialized, damaged, in use and so on), automatic recording stops, to stay on the safe side. Pages viewed meanwhile are not recorded later. "Check again" in the side panel reads the state again.
- Saving an image or a page by hand happens only when you explicitly do it, and is not subject to the Privacy settings' checks for automatic recording.

### Incognito windows

- Browsing in incognito windows is never recorded automatically, even if you allow the extension in incognito in `chrome://extensions`.
- Pages in incognito windows are not saved by "Save page to Memocampus" either.
- Images in incognito windows can be saved with "Save to Memocampus". Such an image stays in the normal Vault and is included in backups. Its save history records that it was saved from an incognito window. Saves from incognito windows are never published to MCP clients.

## 7. Vault, encryption, backup and restore

### Encrypted and unencrypted Vaults

| | Encrypted Vault (recommended) | Unencrypted Vault ("Do not encrypt") |
|---|---|---|
| Data on disk | Encrypted (SQLCipher) | Not encrypted; anyone who can read the file can read its contents |
| Opening it day to day | The key is protected with Windows DPAPI and stored for this Windows user, so it opens without the spell | Opens as it is |
| On another PC or after a reinstall | Open it with the Vault file and the Recovery Spell, through "Recover with the Recovery Spell…" | Copy the file and open it |
| Recovery Spell | Yes (43 characters) | None |

- An unencrypted Vault can be converted with "Encrypt this Vault", and an encrypted one with "Remove encryption from this Vault". Both create a **new** Vault; the original is neither changed nor deleted.
- If you lose the spell while the Vault still opens, "Reissue the Recovery Spell" creates a new Vault with a new spell. The old spell works only for the old Vault and its backups (see "Backup and restore" below).
- Only Vaults created by this version (schema 10) are supported. A Vault created by an older version is refused and left unchanged; it cannot be converted.

### Backup and restore

- "Create backup…" writes the whole Vault (visits, images and pages included) to one file. There are four formats, depending on the kind of Vault and on password protection:

| Format | Source Vault | Password protection | Needed to create it | Needed to restore it |
|---|---|---|---|---|
| A | Unencrypted Vault | No | — | — (the backup is not encrypted) |
| B | Encrypted Vault | No | Recovery Spell | Recovery Spell |
| C | Unencrypted Vault | Yes | Password | Password |
| D | Encrypted Vault | Yes | Password, Recovery Spell | Password, Recovery Spell |

- For an encrypted Vault (formats B and D), creating a backup checks that the spell you enter can recover that Vault. With a spell that cannot recover it, no backup is created.
- The password is stored nowhere, so if you forget it, the backup cannot be restored.
- A password-protected backup of an unencrypted Vault (format C) cannot be created while the Vault file is in SQLite's WAL mode. Memocampus itself never puts a Vault in WAL mode (it can happen, for example, if another tool changed the Vault file).
- If you lose the spell while the Vault still opens, you can use "Reissue the Recovery Spell". Reissuing creates a **new** Vault with a new spell, whose backups you can then create. It does not replace the old spell: restoring the format B and D backups made before still needs the old spell.
- "Restore from backup…" always restores into a **new** Vault. Existing files and the Vault in use are never overwritten. The Vault in use does not change until you press "Start using this Vault".
- Making a Vault active does not change MCP instance publication settings. To use MCP, configure the instance's Vault target and approve publication in Tray.

> [!WARNING]
> A backup keeps all the data as it was when the backup was made. Data you delete from the Vault later remains in earlier backups. Be careful where you keep backup files and what you do with backups you no longer need. A normal backup of an unencrypted Vault (format A) is not encrypted.

Details: [encrypted Vaults](docs/secure-vault/slice-e.md), [backup and restore](docs/secure-vault/slice-c.md), [conversion](docs/secure-vault/slice-d.md)

## 8. MCP integration

AI clients that support MCP (Model Context Protocol) can search the records in the Vault, read-only.

### Fixed Vault targets and approval per instance

- MCP does not follow a Chrome profile's Active Vault. Each tray-managed MCP instance reads only its configured fixed Vault target.
- Open "MCP server settings…" in the tray to create an instance and save its Vault target and connection settings. Review the target in that instance's Access tab and explicitly approve publication. Then start the instance, or use "Start all".
- Approval applies to the pair of instance and Vault target. A Vault is not exposed without approval. If multiple instances read the same Vault, each instance needs its own approval.
- Revoke publication from the instance's Access tab. Revocation prevents that instance from reading the Vault.

### How the parts fit together

```text
Chrome Profile A ── Native Host ── Vault A     (Active Vault per profile)
Chrome Profile B ── Native Host ── Vault B

AI Client ── approved MCP Instance A ── fixed Vault target A
         └─ approved MCP Instance B ── fixed Vault target B
                    ▲
             Windows Tray Manager
```

Chrome profiles' Vault selections and MCP instance targets are independent. A profile identifier separates Vault settings; it is not an authentication credential or publication approval.

### What MCP clients get

| Offered | Not offered |
|---|---|
| Searching visits (URL, title, page information), one day's visits, visit counts per domain | Anything in the "Hide from MCP group" or the "Never Save group", and anything that cannot be judged |
| Information about images allowed for publishing, and their **thumbnail images** (never the original image file) | Original image files, image tags |
| — | Saved pages (MHTML) |

An image is offered only when "Allow publishing to MCP" is on for one of its save records in the image's details (it is off right after saving), and that save's image URL, page URL and frame URL are all visible to MCP. Saves from incognito windows are never offered.

### The tray and the MCP server

- In v0.2.0, the Tray's settings window supports high-DPI display and scrolling, and the layout of its confirmation screens and how easily the status icon colours can be told apart have been improved.
- Windows Tray manages creating and editing instances, Vault targets, approval and revocation, Start / Stop / Restart, Start all / Stop all, autostart and deletion. The Connect tab shows and copies the loopback endpoint and instance-specific HTTP Bearer token, and can regenerate the token. After regeneration, update the token in the AI client.
- Tray-managed HTTP servers listen on `127.0.0.1` on this PC. Each instance has a configured port; 8765 is the CLI's default. The MCP endpoint is `/mcp`. HTTP access requires both that instance's publication approval and its Bearer token. Approval determines which data may be read; the token separately authenticates the HTTP connection.
- The HTTP server validates `Host` and refuses requests with a browser `Origin`. Its standard listener is loopback; it is not an internet-facing service.
- stdio uses no HTTP port or Bearer token. The MCP client starts the process and communicates over standard input and output. Both transports require an instance ID and fixed Vault target. See the [connection guide](docs/mcp-streamable-http.md) for details.

> [!CAUTION]
> Data given to an MCP client leaves Memocampus's control. Depending on the client, it is sent to its AI provider. Check the Vault and the rules before you approve. Also, any program running on this PC as the same Windows user can read the token file.

## 9. Moving from v0.1.0 and uninstalling

> [!WARNING]
> v0.2.0 includes incompatible settings and connection changes. In-place upgrades from v0.1.0 are unsupported. Close and uninstall the old version, then make a clean v0.2.0 installation. Old settings, publication approvals and tokens are not migrated automatically. Follow the [clean installation steps in the Installer README](installer/README.md#v020-clean-installation).

If an old Tray settings file exists, explicitly back up only `%LOCALAPPDATA%\Memocampus\tray-settings.json` before the first v0.2.0 Tray start, and rename it if needed. The old format is not migrated; Tray refuses to load it and does not overwrite it. Do not delete the whole data directory. Vaults, encryption keys, backups, settings, logs and other user data remain after uninstall. Select the required Vaults again for each Chrome profile and MCP instance.

If an AI client directly launches an old MCP server, stop that client too. The installer cannot find or remove old executable copies stored elsewhere. Do not treat an old publication approval as a new approval; if its state is unclear, do not start MCP.

The Windows app does not update itself. Follow each release's instructions for future updates. In-place updating from v0.1.0 to v0.2.0 is unsupported.

### Uninstalling

- Windows app: uninstall "Memocampus" from "Apps" in Windows Settings. This removes the programs, the Start menu entry, the registration of the connection with Chrome and the tray's logon start entry.
- Extension: remove it in `chrome://extensions`. Uninstalling the Windows app does not remove it. Removing the extension loses the records that have not reached the Vault yet (those still waiting to be sent inside the extension).
- **The Vault, backups, rules, settings and logs (`%LOCALAPPDATA%\Memocampus`) are kept whichever you uninstall.** Delete them yourself if you no longer need them. The same applies to a Vault you created in a location you chose, and to the places where you saved backups.

## 10. Known limitations

- Google Chrome 116 or later on Windows 10 / 11 (x64) is supported. Windows 10 is unverified; Windows Server is not supported.
- Check compatibility with each MCP client, its transport (Streamable HTTP or stdio) and its settings before use.
- The installer is not code-signed.
- Vaults created by older versions (schema 9 or earlier) cannot be used or converted.
- Chrome profile Vault settings and MCP instance settings are independent. Missing Vaults or unknown approval states are not automatically created or published.
- Images: images whose site forbids linking from other sites, images that need a login, and `blob:` URLs of a closed page may fail to save. Images above 50 megapixels cannot be copied or shown as thumbnails in the panel (exporting works).
- Pages: full-text search and viewing MHTML are not supported. Some pages cannot be captured by Chrome, and saving them fails.
- Tags can filter by one tag at a time and are not offered to MCP clients.
- Deleting does not make the Vault file smaller, and physical erasure is not guaranteed (section 5).
- The screens are available in Japanese and English only.

## 11. Troubleshooting

| Message or symptom | What to check |
|---|---|
| "Cannot connect to the Native Host. Check that it is installed and registered." | Check that the Windows app is installed. Running the installer again also recreates the registration of the connection with Chrome |
| "No Vault is set up" | In the Settings tab, create a new Vault or open an existing one |
| Nothing is recorded / the URL tab says the settings cannot be read | Check that you pressed "Start remembering". Recording stops while the Privacy settings cannot be read; "Check again" reads them again |
| "…because the Native Host is outdated…" | Update the Windows app to a newer version |
| An encrypted Vault does not open on another PC | Use "Recover with the Recovery Spell…" and enter the spell you wrote down when you created it |
| MCP clients get nothing | Check that MCP access is approved, and the tray's status lines (such as "Vault access"). "Open log folder" in the tray shows the log (`mcp-startup.log`) |
| SmartScreen shows a warning | Read the warning in section 3 |

## 12. For developers, and licence

- Building from source, tests, CI and the repository layout: [developer guide](docs/development.md)
- The Windows installer and the release pipeline: [installer/README.md](installer/README.md)
- Design and acceptance records: [docs/](docs/)

### Licence

The Memocampus source code is released under the MIT License ([LICENSE](LICENSE)). Third-party material is not covered by it:

- `assets/settings.svg`, `assets/cached.svg` and `assets/delete.svg` (and their copies in `extension/assets/`) are Google Material Symbols icons, licensed under the Apache License 2.0. The full text is in [LICENSES/Apache-2.0.txt](LICENSES/Apache-2.0.txt) and the source is recorded in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
- The `extension/` folder carries identical copies of `LICENSE`, `LICENSES/Apache-2.0.txt` and `THIRD_PARTY_NOTICES.md`, so it can be distributed on its own.
- The notices for third-party software contained in the Native Host and MCP server programs are in [NATIVE_THIRD_PARTY_NOTICES.md](NATIVE_THIRD_PARTY_NOTICES.md).
- The Memocampus icon was generated using OpenAI's image generation service. The icon assets are distributed under the project's MIT License.

## Origin of the Name

Memocampus is a coined word combining "Memo" and "Hippocampus," the part of the brain involved in memory.

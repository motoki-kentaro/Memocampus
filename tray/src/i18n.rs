//! The tray's human-facing text in Japanese and English (Issue #78).
//!
//! Japanese is the source text; English is its translation. The language follows the Windows user UI
//! language (`GetUserDefaultUILanguage`, the same API the installer uses for its default): Japanese
//! shows Japanese, every other language and a language that cannot be determined show English. There
//! is no setting, no command-line option and no environment variable for it.
//!
//! Every text is a `Key`, and the catalog below gives each key both languages: an entry without one
//! of them does not compile, and an English lookup can never fall back to Japanese (there is no
//! fallback path at all). Values are inserted only through `{name}` placeholders and `fill`; the tests
//! check that both languages of a key use the same placeholders and that English holds no Japanese.
//!
//! Only what a person reads is here. Menu ids, log lines, error codes (`vault_publication_pending`,
//! `settings_invalid_json`, ...), registry names, host names and the window class stay as they are
//! in every language, and nothing decides anything by comparing these texts.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Ja,
    En,
}

/// `LANG_JAPANESE`, the primary language of a LANGID (its low 10 bits).
const LANG_JAPANESE: u16 = 0x11;

impl Lang {
    /// The language for a Windows LANGID. `None` (or 0) is a language Windows could not tell: English.
    pub fn from_langid(langid: Option<u16>) -> Lang {
        match langid {
            Some(id) if id & 0x3ff == LANG_JAPANESE => Lang::Ja,
            _ => Lang::En,
        }
    }

    /// The language of the current user's Windows UI, decided once at start.
    #[cfg(windows)]
    pub fn detect() -> Lang {
        // SAFETY: no arguments; it returns a LANGID, 0 when it has none to give.
        let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
        Lang::from_langid((id != 0).then_some(id))
    }

    /// For the diagnostic log only.
    pub fn code(self) -> &'static str {
        match self {
            Lang::Ja => "ja",
            Lang::En => "en",
        }
    }
}

macro_rules! catalog {
    ($($key:ident { ja: $ja:literal, en: $en:literal $(,)? })*) => {
        /// One text the tray shows.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Key { $($key),* }

        impl Key {
            pub const ALL: &'static [Key] = &[$(Key::$key),*];
        }

        /// The text of `key` in `lang`, placeholders not yet filled.
        pub fn text(lang: Lang, key: Key) -> &'static str {
            match lang {
                Lang::Ja => match key { $(Key::$key => $ja),* },
                Lang::En => match key { $(Key::$key => $en),* },
            }
        }
    };
}

catalog! {
    // The menu: its title, the tray's own operations and the items that only inform.
    Title { ja: "Memocampus MCP Server", en: "Memocampus MCP Server" }
    StartAll { ja: "すべて起動", en: "Start all" }
    StopAll { ja: "すべて停止", en: "Stop all" }
    StartWithWindows { ja: "Windowsログオン時に起動", en: "Start with Windows" }
    RepairAutostart { ja: "自動起動の登録を現在の場所へ更新", en: "Update startup entry to this location" }
    OpenSettings { ja: "設定ファイルを開く", en: "Open configuration file" }
    ReloadSettings { ja: "設定を再読み込み", en: "Reload configuration" }
    OpenLogs { ja: "ログフォルダを開く", en: "Open log folder" }
    Quit { ja: "終了", en: "Quit" }

    // Before the first state is known (replaced at once by the first view).
    StatusChecking { ja: "状態: 確認中…", en: "Status: Checking…" }
    AutostartChecking { ja: "自動起動: 確認中…", en: "Startup: Checking…" }
    SettingsChecking { ja: "設定: 確認中…", en: "Configuration: Checking…" }

    // All instances together (Issue #105, Slice 2B).
    NoInstances {
        ja: "MCPインスタンス: 未設定（設定画面で追加します）",
        en: "MCP instances: none (add them in the settings dialog)",
    }
    Summary { ja: "稼働中 {running} / 設定済み {configured}", en: "{running} running / {configured} configured" }
    SummaryWithErrors {
        ja: "稼働中 {running} / 設定済み {configured}（要確認 {errors}）",
        en: "{running} running / {configured} configured ({errors} need attention)",
    }

    // One instance's submenu. `{name}` is the instance's name from the settings, shown as it is.
    InstanceLabel { ja: "{name} — {state}", en: "{name} — {state}" }
    InstanceIdLine { ja: "インスタンスID: {id}", en: "Instance ID: {id}" }
    InstanceStart { ja: "サーバ起動", en: "Start server" }
    InstanceStartRetry { ja: "サーバ起動（再試行）", en: "Start server (retry)" }
    InstanceStop { ja: "サーバ停止", en: "Stop server" }
    InstanceRestart { ja: "サーバ再起動", en: "Restart server" }
    // The instance's `server_autostart`, shown as a check mark (changed in the settings file).
    StartServerAutomatically { ja: "MCPサーバを自動起動", en: "Start MCP server automatically" }
    CopyEndpointRunning {
        ja: "エンドポイントをコピー（実行中: {endpoint}）",
        en: "Copy endpoint (running: {endpoint})",
    }
    CopyEndpointSaved {
        ja: "エンドポイントをコピー（設定: {endpoint}）",
        en: "Copy endpoint (configured: {endpoint})",
    }
    CopyInstanceId { ja: "インスタンスIDをコピー", en: "Copy instance ID" }
    CopyTokenFile { ja: "トークンファイルの場所をコピー", en: "Copy token file location" }
    NoteInForce { ja: "設定: 反映済み", en: "Configuration: applied" }
    DeletionPending {
        ja: "削除処理保留中（新規起動不可）",
        en: "Deletion pending (new starts blocked)"
    }
    DeletionUnavailable {
        ja: "削除意図ファイル利用不能（新規起動不可）",
        en: "Deletion intent file unavailable (new starts blocked)"
    }
    NoteRestartNeeded {
        ja: "設定: 変更あり（再起動で反映）",
        en: "Configuration: changed (restart to apply)",
    }
    NoteAppliedUnconfirmed {
        ja: "設定: 実行中の設定は確認中です（起動・停止の処理中）",
        en: "Configuration: what runs is not confirmed yet (starting or stopping)",
    }
    NoteTargetChanged {
        ja: "Target変更: 承認管理での確定が必要です（旧Targetの公開承認は失効していません）",
        en: "Target changed: confirm it in approval management (the previous target's approval is not revoked)",
    }
    NoteRemoved {
        ja: "設定から削除: 公開承認とトークンは撤回されていません",
        en: "Removed from the configuration: its approval and token are not revoked",
    }
    NoteHostsChanged {
        ja: "許可Hostに変更があります。再起動するまで以前の許可設定が有効です。",
        en: "Allowed hosts have changed. Previous permissions remain effective until restart.",
    }
    NotePreviousStopping {
        ja: "削除前のサーバを停止中です（停止を確認するまで起動しません）",
        en: "The server of its earlier entry is still stopping (nothing starts until it has)",
    }
    NotePreviousUnconfirmed {
        ja: "削除前のサーバの終了を確認できません（トレイを再起動するまで起動しません）",
        en: "The end of its earlier entry's server could not be confirmed (nothing starts until the tray restarts)",
    }

    // A server's state: `StatusLine` carries one of the words below.
    StatusLine { ja: "状態: {state}", en: "Status: {state}" }
    StateStopped { ja: "停止中", en: "Stopped" }
    StateStarting { ja: "起動中…", en: "Starting…" }
    StateRunning { ja: "稼働中", en: "Running" }
    StateStopping { ja: "停止処理中…", en: "Stopping…" }
    StateError { ja: "エラー（{error}）", en: "Error ({error})" }
    StateHeld { ja: "要確認（Target変更）", en: "Needs attention (target changed)" }
    StateRemoved { ja: "削除済み", en: "Removed" }

    // Why the server is in error.
    ErrorSettingsInvalid { ja: "設定ファイルが不正です", en: "configuration file is invalid" }
    ErrorMcpMissing { ja: "MCP実行ファイルが見つかりません", en: "MCP server program not found" }
    ErrorLaunchFailed { ja: "MCPを起動できません", en: "cannot start the MCP server" }
    ErrorPortInUse { ja: "ポートが使用中です", en: "port is already in use" }
    ErrorListenFailed { ja: "待受を開始できません", en: "cannot listen on the port" }
    ErrorVaultRefused { ja: "Vaultの公開が承認されていません", en: "vault access is not approved" }
    ErrorStartRefused { ja: "MCPが起動を拒否しました", en: "the MCP server refused to start" }
    ErrorStartTimeout { ja: "起動が時間内に完了しません", en: "start did not finish in time" }
    ErrorCrashedRestarting { ja: "異常終了しました（再起動を試みます）", en: "stopped unexpectedly (restarting)" }
    ErrorCrashed { ja: "異常終了しました", en: "stopped unexpectedly" }
    ErrorCrashLoop { ja: "異常終了を繰り返したため停止しました", en: "stopped after repeated crashes" }
    ErrorHeld { ja: "承認管理での確定が必要です", en: "needs confirmation in approval management" }
    ErrorPreviousNotEnded {
        ja: "削除前のサーバの終了を確認できていません",
        en: "the server of its earlier entry has not been seen to end",
    }

    // The address line: the reported address while running, the configured port otherwise.
    AddressRunning { ja: "127.0.0.1:{port}", en: "127.0.0.1:{port}" }
    AddressPlanned { ja: "待受予定: 127.0.0.1:{port}", en: "Will listen on 127.0.0.1:{port}" }

    // The vault line. `{code}` is the server's refusal code, shown as it is.
    VaultNotChecked { ja: "Vault公開: 未確認", en: "Vault access: Not confirmed" }
    VaultUnknown {
        ja: "Vault公開: 未確認（稼働中でも公開可否は示しません）",
        en: "Vault access: Not confirmed (Running does not mean the vault is available)",
    }
    VaultRefused { ja: "Vault公開: 拒否（{code}）", en: "Vault access: Refused ({code})" }

    // The logon auto-start registration, beside its check mark.
    AutostartOff { ja: "自動起動: オフ", en: "Startup: Off" }
    AutostartNotRegistered { ja: "自動起動: 未登録（設定はオンです）", en: "Startup: Not registered (the setting is on)" }
    AutostartRegistered { ja: "自動起動: 登録済み", en: "Startup: Registered" }
    AutostartLeftRegistered {
        ja: "自動起動: 登録が残っています（設定はオフです）",
        en: "Startup: Still registered (the setting is off)",
    }
    AutostartDisabledByWindows { ja: "自動起動: Windows側で無効にされています", en: "Startup: Turned off in Windows" }
    AutostartApprovalUnknown {
        ja: "自動起動: 登録済み（Windows側の状態は不明）",
        en: "Startup: Registered (its state in Windows is unknown)",
    }
    AutostartPathMismatch {
        ja: "自動起動: 登録パスが現在の実行ファイルと異なります",
        en: "Startup: Registered for a different program location",
    }
    AutostartUnreadable { ja: "自動起動: レジストリを読めません", en: "Startup: Cannot read the registry" }

    // The settings line, or the last operation that failed.
    SettingsInForce { ja: "設定ファイル: 読み込み済み", en: "Configuration file: Loaded" }
    SettingsInvalid {
        ja: "設定ファイル: 不正（以前の設定を表示中。起動・再起動はできません）",
        en: "Configuration file: Invalid (showing the previous settings; nothing can be started)",
    }
    SettingsSaveUnknown {
        ja: "設定ファイル: 保存結果を確認できません（実行中のサーバーは以前の設定・以前の対象Vaultのまま稼働します。確認できるまで起動・再起動はできません。「設定を再読み込み」で確認してください）",
        en: "Configuration file: the result of the last save is not known (running servers go on with the previous settings and target vault; nothing can be started or restarted until it is checked: reload the configuration)",
    }
    SettingsInvalidNothing {
        ja: "設定ファイル: 不正（MCPは起動しません）",
        en: "Configuration file: Invalid (no MCP server is started)",
    }
    SettingsLegacy {
        ja: "設定ファイル: 旧形式（version 1）です。version 2への更新が必要です（MCPは起動しません）",
        en: "Configuration file: old format (version 1); update it to version 2 (no MCP server is started)",
    }
    LastOperationFailed { ja: "直前の操作に失敗: {error}", en: "Last action failed: {error}" }

    // What the last operation failed with (`controller::OpError`).
    OpAutostartUnreadable {
        ja: "ログオン時の自動起動の登録を読み取れないため変更しません",
        en: "the startup entry cannot be read, so it was not changed",
    }
    OpRegistryInconsistent {
        ja: "自動起動の登録を元に戻せず、設定と登録が一致していません（レジストリのMemocampusTrayを確認してください）",
        en: "the startup entry could not be restored and does not match the setting (check MemocampusTray in the registry)",
    }
    OpSaveFailedUndone {
        ja: "設定ファイルを保存できませんでした（変更を取り消しました）",
        en: "could not save the configuration file (the change was undone)",
    }
    OpAutostartRegisterFailed { ja: "ログオン時の自動起動を登録できませんでした", en: "could not register startup" }
    OpSettingsCreateFailed { ja: "設定ファイルを作成できませんでした", en: "could not create the configuration file" }
    OpSettingsInvalidNoChange {
        ja: "設定ファイルが不正なため変更できません（ファイルは変更していません）",
        en: "the configuration file is invalid, so nothing was changed (the file was left as it is)",
    }
    OpAutostartChangeFailed {
        ja: "ログオン時の自動起動を変更できませんでした（レジストリ）",
        en: "could not change startup (registry)",
    }
    OpAutostartRepairFailed { ja: "自動起動の登録を更新できませんでした", en: "could not update the startup entry" }
    OpSettingsOpenFailed { ja: "設定ファイルを開けませんでした", en: "could not open the configuration file" }
    OpLogsMissing { ja: "ログフォルダがまだありません", en: "the log folder does not exist yet" }
    OpLogsOpenFailed { ja: "ログフォルダを開けませんでした", en: "could not open the log folder" }
    OpCopyFailed { ja: "クリップボードにコピーできませんでした", en: "could not copy to the clipboard" }

    // The settings dialog (Issue #105, Slice 2C-2): its menu item, and the dialog itself.
    SettingsDialogMenu { ja: "MCPサーバー設定…", en: "MCP server settings…" }
    SettingsDialogShown {
        ja: "設定ダイアログを表示中（クリックで前面に表示。閉じるまでトレイ操作はできません）",
        en: "Settings dialog is open (click to bring it to the front; tray actions are unavailable until it is closed)",
    }
    DialogTitle { ja: "Memocampus MCPサーバー設定", en: "Memocampus MCP Server Settings" }

    // The settings dialog's contents (Slice 2C-3; read only). Its frame: the list, the tabs, Close.
    DialogInstances { ja: "MCPインスタンス", en: "MCP instances" }
    DialogColumnName { ja: "名前", en: "Name" }
    DialogColumnState { ja: "状態", en: "Status" }
    DialogTabGeneral { ja: "全般", en: "General" }
    DialogTabAccess { ja: "アクセス", en: "Access" }
    DialogTabConnect { ja: "接続", en: "Connect" }
    DialogClose { ja: "閉じる", en: "Close" }
    DialogStatus { ja: "{settings} ／ {summary}", en: "{settings} / {summary}" }
    DialogReading { ja: "設定ファイルを読み込み中…", en: "Reading the configuration file…" }
    DialogNotRead {
        ja: "設定ファイルを読み込めていないため、インスタンスを表示できません。",
        en: "The configuration file could not be read, so no instance can be shown.",
    }
    DialogControllerEnded {
        ja: "設定の処理が停止しました。表示している設定は最後に読み込んだ内容で、現在のファイルの内容は確認できません（稼働状態は引き続き更新されます）",
        en: "Configuration processing has stopped. The settings shown are the last ones read; the file's current content cannot be checked (the runtime status is still updated)",
    }
    DialogNoSelection {
        ja: "インスタンスを選択すると、ここに詳細が表示されます。",
        en: "Select an instance to see its details here.",
    }
    // The two value columns: what the file says, and what the running server was started with.
    DialogColumnSaved { ja: "保存済みの設定", en: "Saved configuration" }
    DialogColumnApplied { ja: "実行中のサーバーに適用中", en: "Applied to the running server" }
    // The name a screen reader gives a two-value row's second value.
    DialogAppliedOf { ja: "{field}（実行中のサーバーに適用中）", en: "{field} (applied to the running server)" }
    FieldName { ja: "インスタンス名", en: "Instance name" }
    FieldDescription { ja: "説明", en: "Description" }
    FieldInstanceId { ja: "インスタンスID", en: "Instance ID" }
    FieldTargetVault { ja: "対象Vault", en: "Target vault" }
    FieldListenPort { ja: "待受ポート", en: "Listen port" }
    FieldServerAutostart { ja: "トレイ起動時にサーバーを起動", en: "Start the server with the tray" }
    FieldRuntimeStatus { ja: "稼働状態", en: "Runtime status" }
    FieldApplied { ja: "適用状態", en: "Applied configuration" }
    FieldAttention { ja: "注意事項", en: "Notes" }
    FieldAllowHosts { ja: "許可Hostヘッダー", en: "Allowed Host headers" }
    FieldHostsDifference { ja: "許可Hostの差異", en: "Allowed hosts difference" }
    FieldPublication { ja: "Vault公開承認", en: "Vault publication" }
    FieldSavedTarget { ja: "保存済みTarget", en: "Saved target" }
    FieldTargetState { ja: "Target確認", en: "Target check" }
    FieldApprovalGeneration { ja: "現在の承認世代", en: "Current approval generation" }
    FieldLastAdmin { ja: "直近の管理結果", en: "Last administration result" }
    FieldRunningGeneration { ja: "実行中の承認世代", en: "Running approval generation" }
    FieldGenerationCheck { ja: "承認世代の照合", en: "Generation check" }
    GenerationNotRunning { ja: "停止中", en: "Not running" }
    GenerationUnverified { ja: "未確認", en: "Unverified" }
    GenerationNoApproval { ja: "承認なし（未承認または失効）", en: "No approval (not granted or revoked)" }
    GenerationMatch { ja: "承認世代一致（最後に取得した状態との照合。読み取りの成功は保証しません）", en: "Approval generations match (as of the last status check; reads are not guaranteed)" }
    GenerationMismatch { ja: "承認世代不一致：実行中Serverは起動時の世代を保持します。現在の承認世代で動かすには再起動が必要です（再起動で読み取れるとは限りません）", en: "Approval generation mismatch: the running server keeps the generation it started with. Running under the current one needs a restart (which may still not allow reads)" }
    GenerationAppliedTarget { ja: "実行中Serverの起動時Targetは保存済みTargetと異なります: {target}", en: "the running server was started for another target than the saved one: {target}" }
    AdminHelp { ja: "公開承認は設定保存とは別の即時操作です。世代の照合は取得済みの状態との比較で、読み取り可否は未確認です。", en: "Publication is immediate and separate from saving. The generation check uses the last status read; the ability to read is unverified." }
    AdminRefresh { ja: "再確認(&H)", en: "Refres&h" }
    AdminGrant { ja: "公開を承認(&G)", en: "&Approve" }
    AdminRegrant { ja: "再承認(&G)", en: "Re&approve" }
    AdminRevoke { ja: "承認を失効(&R)", en: "&Revoke" }
    DeleteInstance { ja: "削除(&D)", en: "&Delete" }
    DeleteRetry { ja: "削除を再試行(&D)", en: "Retry &deletion" }
    OrphanRecover { ja: "復旧(&O)", en: "&Recover" }
    OrphanSummary { ja: "保存済みInstanceのない削除Intentがあります。今回の対象ID: {id}（保存済みInstanceではありません。他に{count}件）。承認と資格情報のforgetを確認し、Intentだけを解除します。Vault本体は変更せず、Serverは起動しません。", en: "Deletion intents exist without saved instances. Current target ID: {id} (not a saved instance; {count} other intents). This confirms forget of approval and credentials, then clears only the intent. The vault is unchanged and no server is started." }
    OrphanRecovering { ja: "孤立Intent {id} を復旧しています。", en: "Recovering orphan intent {id}." }
    OrphanRecovered { ja: "孤立Intent {id} を復旧しました。", en: "Orphan intent {id} was recovered." }
    OrphanRecoveryFailed { ja: "孤立Intent {id} は保持されています。終了確認、forget、設定またはIntent状態を確認してください。", en: "Orphan intent {id} remains. Check exit confirmation, forget, settings or intent state." }
    OrphanStateUnconfirmed { ja: "削除保留情報 {id} の状態を確認できません。安全のため起動を制限しています。", en: "The deletion hold state for {id} cannot be confirmed. Starting remains restricted for safety." }
    OrphanExitUnconfirmed { ja: "対象 {id} のServer終了を確認できません。Intentを保持し、復旧しませんでした。終了が確認できた後に再試行してください。", en: "Server exit for {id} could not be confirmed. The intent remains and recovery did not proceed. Retry after exit is confirmed." }
    DeleteConfirm {
        ja: "削除確認：{name}（ID {id}）\n保存済みVault：{target}\nServerが稼働中なら停止し、公開承認とMCP接続資格情報を削除してから、Tray設定からこのインスタンスを削除します。Vaultと保存データは保持します。途中で失敗すると削除は保留となります。開始後は取消できません。",
        en: "Confirm deletion of {name} (ID {id})\nSaved vault: {target}\nThe tray stops the server if running, deletes its approval and MCP credentials, and removes the instance from Tray settings. The vault and saved data are kept. A failure leaves deletion pending. Once started, deletion cannot be cancelled.",
    }
    DeleteRunning { ja: "インスタンスを削除処理中…", en: "Deleting instance…" }
    DeleteDone { ja: "インスタンス {id} の削除が完了しました。", en: "Instance {id} was deleted." }
    DeleteClearUnconfirmed {
        ja: "設定から {id} を削除しました。削除意図の解除は未確定です。",
        en: "Removed {id} from settings. Clearing its deletion intent is unconfirmed.",
    }
    DeleteUnknown { ja: "{id} の削除結果は不明です。", en: "The deletion result for {id} is unknown." }
    DeleteSettingsChanged {
        ja: "{id} の削除を中断しました。保存設定を再確認してください。",
        en: "Deletion of {id} stopped. Recheck the saved settings.",
    }
    DeleteInterrupted { ja: "{id} の削除処理を中断しました。", en: "Deletion of {id} was interrupted." }
    DeleteIntentFailed {
        ja: "{id} の削除意図を保存確認できず、削除を開始できませんでした。",
        en: "Deletion of {id} could not start because its intent could not be confirmed.",
    }
    DeleteStopFailed {
        ja: "{id} は削除保留中です。Server終了を確認できませんでした。",
        en: "Deletion of {id} is pending. Server exit could not be confirmed.",
    }
    DeleteForgetFailed {
        ja: "{id} は削除保留中です。公開承認と資格情報の削除は未確定です。",
        en: "Deletion of {id} is pending. Approval and credential removal is unconfirmed.",
    }
    DeleteSaveFailed {
        ja: "{id} は削除保留中です。Tray設定の削除を保存できませんでした。",
        en: "Deletion of {id} is pending. The Tray settings change could not be saved.",
    }
    AdminConfirm { ja: "実行する(&E)", en: "&Execute" }
    AdminBack { ja: "戻る(&B)", en: "&Back" }
    AdminConfirmResize { ja: "確認文と操作が見えるよう、ダイアログを広げてください。", en: "Enlarge the dialog so the full confirmation and action are visible." }
    AdminConfirmScroll { ja: "確認文全体と操作ボタンを表示してから、もう一度実行してください。", en: "Scroll so the full confirmation and its buttons are shown, then confirm again." }
    AdminUnchecked { ja: "未確認", en: "Not checked" }
    AdminChecking { ja: "確認中…", en: "Checking…" }
    AdminNone { ja: "公開承認なし", en: "No publication approval" }
    AdminThisTarget { ja: "保存済みTargetの識別情報に承認あり（読み取り可否は未確認）", en: "Approved for the saved target identity (reading unverified)" }
    AdminOtherTarget { ja: "別Targetへの承認あり", en: "Approved for another target" }
    AdminTargetUnverified { ja: "承認記録あり・対象は確認不能", en: "Approval recorded; target unverified" }
    AdminStatusFailed { ja: "承認状態の取得に失敗", en: "Approval status request failed" }
    AdminStatusUnknown { ja: "承認状態を確認できません", en: "Approval status could not be confirmed" }
    AdminTargetPresent { ja: "存在", en: "Present" }
    AdminTargetMissing { ja: "不存在", en: "Missing" }
    AdminTargetUnavailable { ja: "確認不能", en: "Unavailable" }
    AdminTargetUnsupported { ja: "非対応の場所", en: "Unsupported location" }
    AdminResultApproved { ja: "公開を承認しました。現在状態を再確認してください。", en: "Publication approved. Check the current status." }
    AdminResultRevoked { ja: "承認と資格情報を失効しました。現在状態を再確認してください。", en: "Approval and credentials revoked. Check the current status." }
    AdminResultRejected { ja: "操作は変更前に拒否されました", en: "Operation rejected before changes" }
    AdminResultFailed { ja: "操作に失敗しました。副作用の可能性を確認してください", en: "Operation failed; check possible side effects" }
    AdminResultPartial { ja: "一部のみ完了しました。資格情報の状態に注意してください", en: "Partially completed; credential state needs attention" }
    AdminCredentialsUnknown { ja: "HTTP資格情報の状態は不明です", en: "HTTP credential state is unknown" }
    AdminResultUnknown { ja: "操作結果は不明です。再確認しても過去操作の成否は確定しません", en: "Operation result unknown. A status check cannot prove the earlier outcome" }
    AdminResultNotStarted { ja: "操作は開始されませんでした", en: "Operation was not started" }
    AdminResultPriorTarget { ja: "この結果はTarget変更前の操作です: {target}", en: "This result is from an operation before the target changed: {target}" }
    AdminResultLatestAttempt { ja: "直近の操作: {result}", en: "Latest attempt: {result}" }
    AdminControllerEnded { ja: "設定処理が終了しました。Trayを再起動してください", en: "Configuration processing ended. Restart the tray" }
    AdminConfirmGrant { ja: "{name} の保存済みVault {target} をMCP Serverへ読み取り公開します。別Targetの承認があれば置き換え、旧HTTP資格情報が無効になる可能性があります。新しい承認世代を発行し、稼働中Serverの従来世代は失効します。即時に永続化され、Cancelでは戻せません。", en: "Allow MCP Server to read {name}'s saved vault {target}. Any approval for another target will be replaced, and old HTTP credentials may be invalidated. This issues a new approval generation and supersedes a running server's old generation. It is immediate and durable; Cancel will not undo it." }
    AdminConfirmReplace { ja: "別Targetの承認を置き換え、旧資格情報が無効になる可能性があります。", en: "This replaces another target's approval and may invalidate old credentials." }
    AdminConfirmRegrant { ja: "再承認で新しい世代を発行します。稼働中Serverの従来世代は失効します。", en: "Reapproval issues a new generation and supersedes the running server's old generation." }
    AdminConfirmRevoke { ja: "Instance「{name}」に紐づく公開承認とHTTP資格情報を失効します。現在の保存済みVaultは {target} です。承認済みVaultは保存済みVaultと異なる場合があります。クライアントの接続・読み取りができなくなる可能性があります。即時操作で、Cancelでは戻せません。", en: "Revoke the publication approval and HTTP credentials associated with instance {name}. Its currently saved vault is {target}. The approved vault may differ from the saved vault. Clients may lose connection or reading access. This is immediate; Cancel will not undo it." }
    AdminSaveTargetFirst { ja: "DraftのTargetが保存済みTargetと異なります。先に設定を保存してください。", en: "The draft target differs from the saved target. Save settings first." }
    FieldLastRefusal { ja: "直近の起動時の拒否", en: "Refusal at the last start" }
    FieldEndpoint { ja: "HTTPエンドポイント", en: "HTTP endpoint" }
    CopyConnectEndpoint { ja: "接続先をコピー", en: "Copy endpoint" }
    BearerToken { ja: "Bearer Token（非表示）", en: "Bearer token (hidden)" }
    ShowToken { ja: "Tokenを表示", en: "Show token" }
    HideToken { ja: "Tokenを隠す", en: "Hide token" }
    CopyConnectToken { ja: "Tokenをコピー", en: "Copy token" }
    ConnectCopied { ja: "コピーしました。", en: "Copied to the clipboard." }
    TokenClipboardNote { ja: "コピーしたTokenはクリップボードの履歴や同期に残る場合があります。", en: "A copied token may remain in clipboard history or sync." }
    TokenNotIssued { ja: "Tokenはまだ発行されていません。", en: "A token has not been issued yet." }
    TokenNotApproved { ja: "公開承認がありません。", en: "Publication has not been approved." }
    TokenOtherTarget { ja: "別のVaultが承認されています。", en: "A different vault is approved." }
    TokenUnverified { ja: "公開承認を確認できません。", en: "Publication approval is unverified." }
    TokenPendingDeletion { ja: "削除保留中はTokenを取得できません。", en: "Token retrieval is unavailable while deletion is pending." }
    TokenUnavailable { ja: "現在Tokenを取得できません。", en: "Token retrieval is unavailable." }
    TokenInvalid { ja: "Tokenファイルまたは応答の形式が不正です。", en: "The token file or reply is invalid." }
    TokenIo { ja: "Tokenファイルを読み取れませんでした。", en: "The token file could not be read." }
    TokenExpired { ja: "Token取得要求は失効しました。", en: "The token request expired." }
    TokenAvailability { ja: "認証情報", en: "Credentials" }
    TokenCanRequest { ja: "既存Tokenを表示・コピーできます。", en: "You can request the existing token." }
    RegenerateToken { ja: "Token再発行", en: "Regenerate" }
    RegenerateConfirm { ja: "{name}（{id}）の保存済みVault {target} のTokenを置き換えます。既存クライアントのToken更新が必要です。稼働中なら停止し、再発行成功後に再起動します。再起動に失敗する場合があります。公開承認、Vault、保存データは変更しません。", en: "Replace the token for {name} ({id}), whose saved vault is {target}. Update existing clients with the new token. A running server will stop and restart after successful regeneration. Restart may fail. Publication approval, the vault and saved data stay unchanged." }
    RegenerateWorking { ja: "Tokenを再発行しています。", en: "Regenerating the token." }
    RegenerateUpdated { ja: "Tokenを再発行しました。既存クライアントのTokenを更新してください。", en: "Token regenerated. Update the token in existing clients." }
    RegenerateRejected { ja: "Token再発行は拒否されました。", en: "Token regeneration was refused." }
    RegenerateStoppedNotRun { ja: "MCPサーバーを停止しましたが、設定または承認状態が変更されたためToken再発行は実行されませんでした。サーバーは自動再起動されていません。", en: "The MCP server was stopped, but token regeneration did not run because the settings or approval state changed. The server was not restarted automatically." }
    RegenerateFailed { ja: "Token再発行に失敗しました。Tokenは変更されていません。", en: "Token regeneration failed. The token is unchanged." }
    RegenerateUnknown { ja: "Token再発行の結果は不明です。Serverは自動起動しません。", en: "Token regeneration could not be confirmed. The server will not start automatically." }
    RegenerateStopUnconfirmed { ja: "Serverの終了を確認できません。Token再発行と起動を停止しました。", en: "Server exit could not be confirmed. Regeneration and starting are blocked." }
    RegenerateAwaitingExit { ja: "Serverの終了確認待ちです。起動は禁止されています。終了確認ができない場合はTrayを再起動して状態を再確認してください。", en: "Waiting to confirm server exit. Starting is blocked. Restart the tray to recheck if exit cannot be confirmed." }
    RegenerateRecovered { ja: "Serverの終了を確認し、再発行用の起動禁止を解除しました。他の禁止状態がなければ、明示的に起動できます。", en: "Server exit was confirmed and the regeneration start block was cleared. You may explicitly start it if no other block remains." }
    RegenerateRestarting { ja: "Tokenを再発行しました。Serverの起動を待っています。既存クライアントのTokenを更新してください。", en: "Token regenerated. Waiting for the server to start. Update existing clients." }
    RegenerateRestartFailed { ja: "Tokenを再発行しましたが、Serverを起動できませんでした。既存クライアントのTokenを更新してください。", en: "Token regenerated, but the server could not start. Update existing clients." }
    RegenerateRestarted { ja: "Tokenを再発行し、Serverを再起動しました。既存クライアントのTokenを更新してください。", en: "Token regenerated and the server restarted. Update existing clients." }
    RegenerateRestartSkipped { ja: "Tokenを再発行しました。Serverは自動起動していません。既存クライアントのTokenを更新してください。", en: "Token regenerated. The server was not restarted automatically. Update existing clients." }
    FieldConnectState { ja: "接続情報の適用状態", en: "Connection details applied" }
    NoteAllowHostsMeaning {
        ja: "許可Hostは、HTTPリクエストのHostヘッダーとして受け付けるホスト名とポートです。接続元IPアドレスの許可リストではありません。1行に1つ「名前:ポート」で入力します。",
        en: "Allowed hosts are the host names and ports accepted in the Host header of an HTTP request. They are not a list of allowed client IP addresses. Enter one \"name:port\" per line.",
    }
    NoteConnectLoopback {
        ja: "サーバーは 127.0.0.1（ループバック）でのみ待ち受けます。アクセストークンはこの画面では表示しません。",
        en: "The server listens on 127.0.0.1 (loopback) only. The access token is not shown in this dialog.",
    }
    ValuePublicationUnknown {
        ja: "Vaultの公開承認状態は、この画面ではまだ確認できません。",
        en: "Vault publication status is not yet available in this dialog.",
    }
    ValueNone { ja: "（なし）", en: "(none)" }
    ValueYes { ja: "はい", en: "Yes" }
    ValueNo { ja: "いいえ", en: "No" }
    ValueNotRunning { ja: "実行中のサーバーはありません", en: "No server is running" }
    ValueStarting { ja: "起動処理中のため確認できません", en: "Not known while the server is starting" }
    ValueStopping { ja: "停止処理中のため表示しません", en: "Not shown while the server is stopping" }
    ValueUnknown { ja: "確認できません", en: "Not known" }
    AppliedSame { ja: "保存済みの設定で稼働中です", en: "Running with the saved configuration" }
    AppliedDiffers {
        ja: "保存済みの設定と異なります（再起動で反映）: {fields}",
        en: "Differs from the saved configuration (restart to apply): {fields}",
    }
    AppliedNone {
        ja: "稼働していないため、適用中の設定はありません",
        en: "Not running, so no configuration is applied",
    }
    AppliedStarting {
        ja: "起動処理中です（適用中の設定はまだ確認できません）",
        en: "Starting (the applied configuration is not known yet)",
    }
    AppliedStopping { ja: "停止処理中です", en: "Stopping" }
    HostsSame { ja: "保存済みの設定と同じです", en: "Same as the saved configuration" }
    HostsDiffer {
        ja: "保存済みの設定と異なります。再起動するまで以前の許可設定が有効です。",
        en: "Differs from the saved configuration. The previous permissions remain effective until restart.",
    }
    RefusalCode { ja: "{code}（サーバーが起動を拒否しました）", en: "{code} (the server refused to start)" }
    ConnectSame { ja: "保存済みのエンドポイントで待受中です", en: "Listening on the saved endpoint" }
    ConnectDiffers {
        ja: "保存済みと異なるエンドポイントで待受中です（再起動で反映）",
        en: "Listening on another endpoint than the saved one (restart to apply)",
    }
    ListSeparator { ja: "、", en: ", " }

    // Editing in the settings dialog (Slice 2C-4). The first column of General and Access is the
    // draft: what is typed, not saved until Apply or OK.
    DialogColumnDraft { ja: "編集中の設定（保存前）", en: "Editing (not saved yet)" }
    DialogOk { ja: "OK", en: "OK" }
    DialogCancel { ja: "キャンセル", en: "Cancel" }
    DialogApply { ja: "適用(&A)", en: "&Apply" }
    DialogAdd { ja: "追加(&D)", en: "A&dd" }
    DialogDiscardNew { ja: "追加を取り消す(&U)", en: "&Undo add" }
    DialogBrowse { ja: "参照(&B)…", en: "&Browse…" }
    DialogNoName { ja: "（名前なし）", en: "(no name)" }
    DialogStateNew { ja: "新規（未保存）", en: "New (not saved)" }
    ListUnsaved { ja: "{name}（未保存）", en: "{name} (unsaved)" }
    NewInstanceStem { ja: "新しいサーバー", en: "New server" }
    ValueNotSaved { ja: "未保存（保存するまで反映されません）", en: "Not saved (nothing applies until it is saved)" }
    ValueNewInstance { ja: "新規", en: "new" }
    NoticeChangeOf { ja: "{name}（{fields}）", en: "{name} ({fields})" }
    NoticeClean {
        ja: "変更はありません（保存済みの設定を表示しています）。",
        en: "No changes (the saved configuration is shown).",
    }
    NoticeDirty { ja: "未保存の変更: {changes}", en: "Unsaved changes: {changes}" }
    NoticeNoChanges { ja: "保存する変更はありません。", en: "There are no changes to save." }
    NoticeSaving {
        ja: "保存中です。完了するまでお待ちください…",
        en: "Saving. Please wait until it completes…",
    }
    NoticeCloseWhileSaving {
        ja: "保存中は閉じられません。保存の完了を待っています。",
        en: "The dialog cannot be closed while saving. Waiting for the save to complete.",
    }
    NoticeSaved { ja: "保存しました。", en: "Saved." }
    NoticeSavedTargetHeld {
        ja: "保存しました。対象Vaultを変更したインスタンスは停止を要求して保留しました（停止の完了は稼働状態で確認できます。新しい対象では自動起動しません）。",
        en: "Saved. Instances whose target vault changed were asked to stop and are held (their state shows when they have stopped; nothing starts on the new target by itself).",
    }
    NoticeSavedNotApplied {
        ja: "保存しましたが、終了処理中のため実行中のインスタンスへは反映していません。",
        en: "Saved, but not applied to the instances because the tray is quitting.",
    }
    NoticeSaveRefused {
        ja: "設定の規則に合わないため保存しませんでした。編集内容は残っています。",
        en: "Not saved: the configuration breaks a rule. Your changes are kept.",
    }
    NoticeConflictChanged {
        ja: "設定ファイルが外部で変更されていたため保存しませんでした（上書き・統合はしません）。編集内容は残っています。キャンセルで閉じ、メニューの「設定を再読み込み」の後に開き直してください。",
        en: "Not saved: the configuration file was changed elsewhere (it is not overwritten or merged). Your changes are kept. Cancel, reload the configuration from the menu, and open this dialog again.",
    }
    NoticeConflictRemoved {
        ja: "設定ファイルが削除されていたため保存しませんでした（新しく作成はしません）。編集内容は残っています。",
        en: "Not saved: the configuration file was deleted (a new one is not created). Your changes are kept.",
    }
    NoticeConflictCreated {
        ja: "設定ファイルが外部で作成されていたため保存しませんでした（上書きはしません）。編集内容は残っています。",
        en: "Not saved: a configuration file was created elsewhere (it is not overwritten). Your changes are kept.",
    }
    NoticeConflictUnusable {
        ja: "設定ファイルが利用できない内容に変わっていたため保存しませんでした（{code}）。ファイルは上書きしません。",
        en: "Not saved: the configuration file now holds content that cannot be used ({code}). It is not overwritten.",
    }
    NoticeConflictUnreadable {
        ja: "設定ファイルを読み取れないため保存しませんでした。編集内容は残っています。",
        en: "Not saved: the configuration file cannot be read. Your changes are kept.",
    }
    NoticeSaveFailed {
        ja: "保存できませんでした。設定ファイルは変更されていません。編集内容は残っています。",
        en: "Could not save. The configuration file was not changed. Your changes are kept.",
    }
    NoticeSaveUnknown {
        ja: "保存できたかどうか確認できません。確認できるまで保存とサーバーの起動・再起動はできません（実行中のサーバーは以前の設定のまま）。閉じてからメニューの「設定を再読み込み」で確認してください（設定の処理が停止している場合はトレイの再起動が必要です）。編集内容はこの画面を閉じるまで残っています。",
        en: "Whether the save completed cannot be confirmed. Until it is checked, nothing can be saved and no server can be started or restarted (running servers keep the previous settings). Close this dialog and reload the configuration from the menu (restart the tray if configuration processing has stopped). Your changes are kept until this dialog is closed.",
    }
    NoticeReadOnlySaveUnknown {
        ja: "前回の保存結果を確認できないため、保存できません。メニューの「設定を再読み込み」で確認してください。",
        en: "The result of the last save is not known, so nothing can be saved. Reload the configuration from the menu to check it.",
    }
    NoticeSaveResolved {
        ja: "結果を確認できなかった保存の結果が届きました: ",
        en: "The result of the save that could not be confirmed has arrived: ",
    }
    NoticeNotSent {
        ja: "保存を開始できませんでした（設定の処理を利用できません）。ファイルは変更されていません。編集内容は残っています。",
        en: "The save could not be started (configuration processing is unavailable). The file was not changed. Your changes are kept.",
    }
    NoticeDiscardArmed {
        ja: "未保存の変更があります。もう一度キャンセル（またはEsc）で変更を破棄して閉じます。",
        en: "There are unsaved changes. Cancel (or Esc) again to discard them and close.",
    }
    NoticeReadOnlyReading {
        ja: "設定ファイルを読み込み中のため、まだ編集できません。",
        en: "The configuration file is being read; editing is not available yet.",
    }
    NoticeReadOnlyUnusable {
        ja: "設定ファイルが不正または旧形式のため、この画面では編集・保存できません（読み取り専用）。",
        en: "The configuration file is invalid or of an old version, so it cannot be edited or saved here (read only).",
    }
    NoticeReadOnlyEnded {
        ja: "設定の処理が停止したため保存できません。現在のファイルの内容も確認できません。",
        en: "Configuration processing has stopped, so nothing can be saved, and the file's current content cannot be checked.",
    }
    NoticeReadOnlyWithChanges {
        ja: "{why} 保存されていない変更: {changes}",
        en: "{why} Unsaved changes: {changes}",
    }
    NoticeIdFailed {
        ja: "新しいインスタンスIDを作成できなかったため、追加しませんでした（システムの乱数を取得できません）。",
        en: "No instance was added: a new instance ID could not be made (the system's random source failed).",
    }
    NoticeTooMany {
        ja: "インスタンスは最大32個までです。これ以上追加できません。",
        en: "At most 32 instances can be configured; no more can be added.",
    }
    NoticeInvalidField {
        ja: "入力を確認してください（{name}・{field}）: {reason}",
        en: "Check the input ({name}, {field}): {reason}",
    }
    NoticeInvalidInstance {
        ja: "入力を確認してください（{name}）: {reason}",
        en: "Check the input ({name}): {reason}",
    }
    NoticeInvalid { ja: "入力を確認してください: {reason}", en: "Check the input: {reason}" }
    ErrName {
        ja: "1〜64文字で入力してください（前後の空白や制御文字は使えません）。",
        en: "Enter 1 to 64 characters (no leading or trailing blanks or control characters).",
    }
    ErrDuplicateName {
        ja: "他のインスタンスと同じ名前は使えません（大文字小文字は区別しません）。",
        en: "Another instance has this name (case is not distinguished).",
    }
    ErrDescription {
        ja: "256文字以内で入力してください（前後の空白や制御文字は使えません）。空欄なら説明なしです。",
        en: "Enter at most 256 characters (no leading or trailing blanks or control characters). Leave it empty for none.",
    }
    ErrVaultMissing { ja: "対象Vaultを選択してください。", en: "Choose the target vault." }
    ErrVaultPath {
        ja: "ローカルドライブ上の絶対パスを指定してください（ネットワーク・デバイスのパスや予約名は使えません）。",
        en: "Use an absolute path on a local drive (network and device paths and reserved names cannot be used).",
    }
    ErrPort { ja: "1〜65535の数値を入力してください。", en: "Enter a number from 1 to 65535." }
    ErrDuplicatePort {
        ja: "他のインスタンスと同じポートは使えません。",
        en: "Another instance uses this port.",
    }
    ErrHosts {
        ja: "1行に1つ「名前:ポート」の形式で、最大8個、重複なしで入力してください（IPアドレスやワイルドカードは使えません）。",
        en: "Enter one \"name:port\" per line, at most 8, without duplicates (IP addresses and wildcards cannot be used).",
    }
    ErrTooMany {
        ja: "インスタンスは最大32個までです。",
        en: "At most 32 instances can be configured.",
    }
    ErrTooLarge {
        ja: "設定ファイルの上限サイズを超えます。",
        en: "The configuration file would exceed its size limit.",
    }
    ErrId {
        ja: "インスタンスIDが不正です（設定ファイルを確認してください）。",
        en: "The instance ID is not valid (check the configuration file).",
    }
    ErrOther { ja: "設定の規則に合いません。", en: "It breaks a configuration rule." }
    PickerTitle { ja: "対象Vaultを選択", en: "Choose the target vault" }
    PickerFilterVault { ja: "Memocampus Vault（*.sqlite3）", en: "Memocampus vault (*.sqlite3)" }
    PickerFilterAll { ja: "すべてのファイル（*.*）", en: "All files (*.*)" }

    // The tooltip. `{state}` is the summary of all instances, or why nothing can run.
    Tooltip { ja: "Memocampus MCP: {state}", en: "Memocampus MCP: {state}" }
    TooltipQuitting { ja: "Memocampus MCP: 終了処理中", en: "Memocampus MCP: Quitting" }
}

/// The `{name}` placeholders of a text, in order.
pub fn placeholders(template: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}') else {
            break;
        };
        names.push(&rest[open + 1..open + close]);
        rest = &rest[open + close + 1..];
    }
    names
}

/// The text of `key` with its placeholders filled. Each placeholder of the text must be given, and
/// nothing else (checked by the tests for every call site's key; in a debug build also here).
pub fn fill(lang: Lang, key: Key, args: &[(&str, &str)]) -> String {
    let template = text(lang, key);
    debug_assert!(
        {
            let mut wanted = placeholders(template);
            let mut given: Vec<&str> = args.iter().map(|(name, _)| *name).collect();
            wanted.sort_unstable();
            given.sort_unstable();
            wanted == given
        },
        "{key:?}: placeholders and arguments differ"
    );
    // One pass over the template: a value is never searched for placeholders itself.
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}') else {
            break;
        };
        let name = &rest[open + 1..open + close];
        out.push_str(&rest[..open]);
        match args.iter().find(|(given, _)| *given == name) {
            Some((_, value)) => out.push_str(value),
            None => out.push_str(&rest[open..open + close + 1]),
        }
        rest = &rest[open + close + 1..];
    }
    out.push_str(rest);
    out
}

/// Shorthand for a text without placeholders.
pub fn t(lang: Lang, key: Key) -> String {
    fill(lang, key, &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hiragana, katakana, CJK ideographs and the full-width forms (（）：、。 and so on).
    fn is_japanese(c: char) -> bool {
        matches!(c,
            '\u{3000}'..='\u{303F}' | '\u{3040}'..='\u{30FF}' | '\u{4E00}'..='\u{9FFF}'
            | '\u{FF00}'..='\u{FFEF}')
    }

    /// The texts that are the same in both languages on purpose: a product name, an address, and
    /// the frames whose words are filled in from translated keys or from the user's own settings.
    const SAME_IN_BOTH: [Key; 5] = [
        Key::Title,
        Key::AddressRunning,
        Key::Tooltip,
        Key::InstanceLabel,
        Key::DialogOk,
    ];

    #[test]
    fn every_key_has_both_languages_with_the_same_placeholders() {
        assert!(!Key::ALL.is_empty());
        for &key in Key::ALL {
            let (ja, en) = (text(Lang::Ja, key), text(Lang::En, key));
            assert!(!ja.trim().is_empty() && !en.trim().is_empty(), "{key:?}");
            let (mut a, mut b) = (placeholders(ja), placeholders(en));
            a.sort_unstable();
            b.sort_unstable();
            assert_eq!(a, b, "{key:?}");
            for name in a {
                assert!(
                    !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase()),
                    "{key:?}: {{{name}}}"
                );
            }
            // A brace is only ever a placeholder.
            assert_eq!(ja.matches('{').count(), ja.matches('}').count(), "{key:?}");
            assert_eq!(en.matches('{').count(), en.matches('}').count(), "{key:?}");
        }
    }

    #[test]
    fn english_holds_no_japanese_and_japanese_is_translated() {
        for &key in Key::ALL {
            let (ja, en) = (text(Lang::Ja, key), text(Lang::En, key));
            assert!(!en.chars().any(is_japanese), "{key:?}: {en}");
            if SAME_IN_BOTH.contains(&key) {
                assert_eq!(ja, en, "{key:?} is the same in both on purpose");
            } else {
                assert_ne!(ja, en, "{key:?} is not translated");
                assert!(ja.chars().any(is_japanese), "{key:?}: {ja}");
            }
        }
    }

    /// UAT-06-B2: the confirmation's Back reads "戻る" / "Back", Alt+B in both.
    #[test]
    fn the_confirmations_back_is_short_with_alt_b() {
        assert_eq!(text(Lang::Ja, Key::AdminBack), "戻る(&B)");
        assert_eq!(text(Lang::En, Key::AdminBack), "&Back");
    }

    #[test]
    fn every_key_is_listed_once() {
        for (i, a) in Key::ALL.iter().enumerate() {
            assert!(!Key::ALL[i + 1..].contains(a), "{a:?}");
        }
    }

    #[test]
    fn japanese_is_chosen_only_for_japanese_and_everything_else_is_english() {
        assert_eq!(Lang::from_langid(Some(0x0411)), Lang::Ja); // ja-JP
        assert_eq!(Lang::from_langid(Some(0x0011)), Lang::Ja); // neutral Japanese
        for other in [
            0x0409u16, 0x0809, 0x0407, 0x040C, 0x0804, 0x0404, 0x0412, 0x0410,
        ] {
            assert_eq!(Lang::from_langid(Some(other)), Lang::En, "{other:#06x}");
        }
        assert_eq!(Lang::from_langid(None), Lang::En, "not determined");
        // 0x0011 masked off by a sublanguage still Japanese; another primary with the same low bits
        // is not (0x0111 is primary 0x111).
        assert_eq!(Lang::from_langid(Some(0x0111)), Lang::En);
    }

    #[test]
    #[cfg(windows)]
    fn the_detected_language_follows_this_machines_ui_language() {
        // SAFETY: as in `detect`.
        let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
        let expected = if id & 0x3ff == 0x11 {
            Lang::Ja
        } else {
            Lang::En
        };
        assert_eq!(Lang::detect(), expected);
    }

    #[test]
    fn fill_puts_each_value_in_its_place_and_leaves_no_placeholder() {
        assert_eq!(
            fill(Lang::En, Key::AddressPlanned, &[("port", "8765")]),
            "Will listen on 127.0.0.1:8765"
        );
        assert_eq!(
            fill(
                Lang::Ja,
                Key::VaultRefused,
                &[("code", "vault_publication_pending")]
            ),
            "Vault公開: 拒否（vault_publication_pending）"
        );
        // A value that looks like a placeholder is not filled again (an instance's name is the
        // user's text).
        assert_eq!(
            fill(
                Lang::En,
                Key::InstanceLabel,
                &[("name", "{state}"), ("state", "Running")]
            ),
            "{state} — Running"
        );
    }

    #[test]
    #[should_panic(expected = "placeholders and arguments differ")]
    #[cfg(debug_assertions)]
    fn a_missing_argument_is_caught() {
        fill(Lang::En, Key::AddressPlanned, &[]);
    }

    #[test]
    fn the_revoke_confirmation_distinguishes_the_instance_and_the_two_vault_roles() {
        let vault = r"C:\Users\someone\AppData\Local\Memocampus\vaults\a-very-long-vault-name-without-any-space-0123456789.sqlite3";
        for lang in [Lang::Ja, Lang::En] {
            let text = fill(
                lang,
                Key::AdminConfirmRevoke,
                &[("name", "Alpha"), ("target", vault)],
            );
            let scope = match lang {
                Lang::Ja => format!(
                    "Instance「Alpha」に紐づく公開承認とHTTP資格情報を失効します。現在の保存済みVaultは {vault} です。承認済みVaultは保存済みVaultと異なる場合があります。"
                ),
                Lang::En => format!(
                    "Revoke the publication approval and HTTP credentials associated with instance Alpha. Its currently saved vault is {vault}. The approved vault may differ from the saved vault."
                ),
            };
            assert!(text.starts_with(&scope), "{text}");
            assert!(!text.contains('{'), "{text}");
        }
    }

    #[test]
    fn placeholders_are_found_in_order() {
        assert_eq!(placeholders("a {state} b {address}"), ["state", "address"]);
        assert!(placeholders("no braces").is_empty());
    }
}

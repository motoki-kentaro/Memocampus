//! Issue #105, Slice 2A, through the real `memocampus-mcp` process over stdio: every server is one
//! MCP instance reading one explicitly given target vault, only under that instance's approval.
//! Nothing of a Chrome profile (its active vault, its config, its publication) and nothing of
//! v0.1.0 (the app directory's config.json and its publication) decides what is read. Synthetic
//! vaults in temporary directories only; approvals are recorded as the Native Host records them;
//! every private value contains `CANARY`.

use memocampus_native_host::mcp_publication;

#[path = "support/approvals.rs"]
mod approvals;
use memocampus_native_host::policy_store::PolicyStore;
use memocampus_native_host::schema;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const EXE: &str = env!("CARGO_BIN_EXE_memocampus-mcp");
const INSTANCE: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
const SECOND: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
const SCOPE: &str = "5b1f6c2e-8a4d-4c1e-9f3a-2d7b6e0c9a14";

struct Env {
    dir: PathBuf,
    app: PathBuf,
    a: PathBuf,
    b: PathBuf,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn vault(path: &Path, rows: &[(&str, &str)]) {
    let db = Connection::open(path).unwrap();
    db.execute_batch(&schema::create_sql()).unwrap();
    for (id, url) in rows {
        db.execute(
            "INSERT INTO visits VALUES (?1, ?2, 'T', '2026-11-05T01:00:00.000Z')",
            params![id, url],
        )
        .unwrap();
    }
}

/// A config of a Chrome profile, or of v0.1.0 (in the app directory), naming `vault`, published.
fn published_config(dir: &Path, vault: &Path) {
    fs::create_dir_all(dir).unwrap();
    let config = json!({
        "version": 2, "activeVault": vault, "mode": "plain",
        "publication": {
            "vaultToken": memocampus_native_host::active_vault::vault_token(vault).unwrap(),
            "state": "confirmed",
        },
    });
    fs::write(dir.join("config.json"), config.to_string()).unwrap();
}

impl Env {
    /// A ready policy hiding `nomcp.test` from MCP; vault A (a public row and a hidden one) and
    /// vault B (one public row).
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("memocampus-inst-{}", uuid::Uuid::new_v4()));
        let app = dir.join("app");
        fs::create_dir_all(&app).unwrap();
        let (a, b) = (dir.join("a.sqlite3"), dir.join("b.sqlite3"));
        vault(
            &a,
            &[
                ("a1", "https://a.public.test/"),
                ("a2", "https://nomcp.test/CANARY"),
            ],
        );
        vault(&b, &[("b1", "https://b.public.test/")]);
        let env = Self { dir, app, a, b };
        env.policy().initialize().unwrap();
        env.rule("nomcp.test");
        env
    }

    fn policy(&self) -> PolicyStore {
        PolicyStore::new(self.app.clone()).unwrap()
    }

    /// Adds a SaveButNoMcp rule.
    fn rule(&self, rule: &str) {
        let store = self.policy();
        let current = store.load().unwrap();
        let mut next = current.policy.clone();
        next.layers.save_but_no_mcp.rules.push(rule.into());
        store.update(&current, next).unwrap();
    }

    fn approve(&self, instance: &str, vault: &Path) {
        approvals::approve_for(&self.app, instance, vault);
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(EXE);
        command
            .args(args)
            .env("MEMOCAMPUS_APP_DIR", &self.app)
            .env("LOCALAPPDATA", self.dir.join("localappdata"))
            .env_remove("MEMOCAMPUS_DB")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn server(&self, instance: &str, vault: &Path, extra: &[&str]) -> Session {
        let mut args = vec!["--instance", instance, "--vault", vault.to_str().unwrap()];
        args.extend(extra);
        Session::start(self.command(&args))
    }

    /// A start that must be refused: (exit code, stderr).
    fn refused(&self, args: &[&str]) -> (Option<i32>, String) {
        let output = self.command(args).stdin(Stdio::null()).output().unwrap();
        assert!(output.stdout.is_empty(), "nothing on the protocol channel");
        (
            output.status.code(),
            String::from_utf8(output.stderr).unwrap().trim().to_owned(),
        )
    }
}

/// One stdio server, initialized.
struct Session {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    out: BufReader<std::process::ChildStdout>,
    next: u64,
    init: Value,
}

impl Session {
    fn start(mut command: Command) -> Self {
        let mut child = command.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut session = Self {
            child,
            stdin,
            out,
            next: 0,
            init: Value::Null,
        };
        session.init = session.request(
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}),
        );
        assert!(session.init["result"].is_object(), "{}", session.init);
        session.notify("notifications/initialized");
        session
    }

    fn send(&mut self, value: &Value) {
        self.stdin.write_all(value.to_string().as_bytes()).unwrap();
        self.stdin.write_all(b"\n").unwrap();
        self.stdin.flush().unwrap();
    }

    fn notify(&mut self, method: &str) {
        self.send(&json!({"jsonrpc": "2.0", "method": method}));
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let mut line = String::new();
        self.out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    /// The URLs a search finds, or the error code of the refusal.
    fn urls(&mut self) -> Result<Vec<String>, String> {
        let reply = self.request(
            "tools/call",
            json!({"name": "memocampus_search_visits", "arguments": {"query": ""}}),
        );
        let result = &reply["result"];
        if result["isError"] == true {
            let error: Value =
                serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
            return Err(error["error"].as_str().unwrap().to_owned());
        }
        let text = result.to_string();
        assert!(!text.contains("CANARY"), "{text}");
        let mut urls: Vec<String> = result["structuredContent"]["visits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|visit| visit["url"].as_str().unwrap().to_owned())
            .collect();
        urls.sort();
        Ok(urls)
    }

    fn tools(&mut self) -> Vec<Value> {
        self.request("tools/list", json!({}))["result"]["tools"]
            .as_array()
            .unwrap()
            .clone()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn pending() -> Result<Vec<String>, String> {
    Err("vault_publication_pending".into())
}

/// Round 1, F-03: what a server answers once its instance is approved under another generation
/// than the one it started under, for ever.
fn superseded() -> Result<Vec<String>, String> {
    Err("mcp_approval_superseded".into())
}

#[test]
fn the_instance_and_the_target_are_required_and_nothing_is_made_without_them() {
    let env = Env::new();
    let a = env.a.to_str().unwrap();
    for (args, message) in [
        (
            vec!["--vault", a],
            "memocampus-mcp: --instance <instance id> is required",
        ),
        (
            vec!["--vault", a, "--transport", "streamable-http"],
            "memocampus-mcp: --instance <instance id> is required",
        ),
        (
            vec!["--instance", INSTANCE],
            "memocampus-mcp: --vault <absolute path> is required",
        ),
        (
            vec!["--instance", INSTANCE, "--transport", "streamable-http"],
            "memocampus-mcp: --vault <absolute path> is required",
        ),
        (
            vec!["--instance", "../x", "--vault", a],
            "memocampus-mcp: --instance must be a version 4 UUID in lower case",
        ),
        (
            vec!["--instance", &INSTANCE.to_uppercase(), "--vault", a],
            "memocampus-mcp: --instance must be a version 4 UUID in lower case",
        ),
    ] {
        assert_eq!(
            env.refused(&args),
            (Some(2), message.to_owned()),
            "{args:?}"
        );
    }
    // Nothing of an instance was made, and nothing was approved.
    assert!(!env.app.join("mcp").exists());
    assert!(!env.app.join(mcp_publication::FILE_NAME).exists());
}

#[test]
fn the_old_configs_are_never_followed_and_only_the_approved_target_is_read() {
    let env = Env::new();
    // v0.1.0's config and a profile's config both publish B; an old token is there too.
    published_config(&env.app, &env.b);
    published_config(&env.app.join("profiles").join(SCOPE), &env.b);
    fs::write(env.app.join("mcp-http-token"), "0123456789abcdef".repeat(4)).unwrap();
    let configs = [
        fs::read(env.app.join("config.json")).unwrap(),
        fs::read(env.app.join("profiles").join(SCOPE).join("config.json")).unwrap(),
    ];
    // Without an approval of its own, no target is read, whatever those say.
    for vault in [&env.a, &env.b] {
        let (code, stderr) =
            env.refused(&["--instance", INSTANCE, "--vault", vault.to_str().unwrap()]);
        assert_eq!(code, Some(2));
        assert_eq!(
            stderr,
            "memocampus-mcp: vault refused: vault_publication_pending"
        );
        assert!(!stderr.contains("CANARY") && !stderr.contains(vault.to_str().unwrap()));
    }
    // Approved for A (not the vault Chrome records into): A, and only A.
    env.approve(INSTANCE, &env.a);
    let mut server = env.server(INSTANCE, &env.a, &[]);
    assert_eq!(server.urls().unwrap(), ["https://a.public.test/"]);
    // Chrome switching its vault (the profile's config, then v0.1.0's) changes nothing for MCP.
    published_config(&env.app.join("profiles").join(SCOPE), &env.a);
    published_config(&env.app.join("profiles").join(SCOPE), &env.b);
    assert_eq!(server.urls().unwrap(), ["https://a.public.test/"]);
    // The configs were only read by the test: the server never wrote them.
    published_config(&env.app.join("profiles").join(SCOPE), &env.b);
    assert_eq!(fs::read(env.app.join("config.json")).unwrap(), configs[0]);
    assert_eq!(
        fs::read(env.app.join("profiles").join(SCOPE).join("config.json")).unwrap(),
        configs[1]
    );
}

#[test]
fn instances_read_their_own_or_the_same_vault_side_by_side() {
    let env = Env::new();
    env.approve(INSTANCE, &env.a);
    env.approve(SECOND, &env.b);
    let mut first = env.server(INSTANCE, &env.a, &[]);
    let mut second = env.server(SECOND, &env.b, &[]);
    assert_eq!(first.urls().unwrap(), ["https://a.public.test/"]);
    assert_eq!(second.urls().unwrap(), ["https://b.public.test/"]);
    // An instance cannot use another's approval: the second on A is refused.
    let (code, stderr) = env.refused(&["--instance", SECOND, "--vault", env.a.to_str().unwrap()]);
    assert_eq!(
        (code, stderr.as_str()),
        (
            Some(2),
            "memocampus-mcp: vault refused: vault_publication_pending"
        )
    );
    // The second approved for A too: both read the one vault at once.
    env.approve(SECOND, &env.a);
    let mut both = env.server(SECOND, &env.a, &[]);
    assert_eq!(both.urls().unwrap(), ["https://a.public.test/"]);
    assert_eq!(first.urls().unwrap(), ["https://a.public.test/"]);
    // ... and the second's server on B, its approval moved to A, reads nothing more.
    assert_eq!(second.urls(), superseded());
    // Several servers started under one generation all read.
    let mut again = env.server(SECOND, &env.a, &[]);
    assert_eq!(again.urls().unwrap(), ["https://a.public.test/"]);
    assert_eq!(both.urls().unwrap(), ["https://a.public.test/"]);
}

#[test]
fn a_running_server_is_bound_to_its_approval_and_nothing_after_revives_it() {
    // Round 1, F-03 (stdio): revoking reaches a running server at its next read; no later approval
    // (of the same vault, after A → B → A, directly, after a deletion or a policy initialization)
    // ever brings it back. Only a server started under the new approval reads.
    let env = Env::new();
    env.approve(INSTANCE, &env.a);
    let mut server = env.server(INSTANCE, &env.a, &[]);
    assert_eq!(server.urls().unwrap(), ["https://a.public.test/"]);
    approvals::revoke(&env.app, INSTANCE);
    assert_eq!(server.urls(), pending());
    // Approved again, the same vault: not this server; a new one.
    env.approve(INSTANCE, &env.a);
    assert_eq!(server.urls(), superseded());
    let mut renewed = env.server(INSTANCE, &env.a, &[]);
    assert_eq!(renewed.urls().unwrap(), ["https://a.public.test/"]);
    // Directly re-approved while it runs: the renewed server is superseded as well.
    env.approve(INSTANCE, &env.a);
    assert_eq!(renewed.urls(), superseded());
    // Retargeted A → B → A: neither earlier server, whatever path it names.
    env.approve(INSTANCE, &env.b);
    env.approve(INSTANCE, &env.a);
    assert_eq!(server.urls(), superseded());
    assert_eq!(renewed.urls(), superseded());
    let mut latest = env.server(INSTANCE, &env.a, &[]);
    assert_eq!(latest.urls().unwrap(), ["https://a.public.test/"]);
    // The instance deleted (approval and directory), then approved again under the same id:
    // nothing for the servers before.
    approvals::forget(&env.app, INSTANCE);
    assert_eq!(latest.urls(), pending());
    env.approve(INSTANCE, &env.a);
    for old in [&mut server, &mut renewed, &mut latest] {
        assert_eq!(old.urls(), superseded());
    }
    // A policy initialization's withdrawal, then a new approval: the same.
    let mut current = env.server(INSTANCE, &env.a, &[]);
    assert_eq!(current.urls().unwrap(), ["https://a.public.test/"]);
    approvals::withdraw_all(&env.app);
    assert_eq!(current.urls(), pending());
    env.approve(INSTANCE, &env.a);
    assert_eq!(current.urls(), superseded());
}

#[test]
fn the_shared_policy_applies_to_every_instance_and_its_initialization_withdraws_them_all() {
    let env = Env::new();
    // Each instance's vault holds a public row and a row only MCP may not see.
    let db = Connection::open(&env.b).unwrap();
    db.execute(
        "INSERT INTO visits VALUES ('b2', 'https://nomcp.test/CANARY-b', 'T', '2026-11-05T01:00:00.000Z')",
        [],
    )
    .unwrap();
    drop(db);
    env.approve(INSTANCE, &env.a);
    env.approve(SECOND, &env.b);
    let mut first = env.server(INSTANCE, &env.a, &[]);
    let mut second = env.server(SECOND, &env.b, &[]);
    // SaveButNoMcp hides nomcp.test from both (`urls` also checks no CANARY is answered).
    assert_eq!(first.urls().unwrap(), ["https://a.public.test/"]);
    assert_eq!(second.urls().unwrap(), ["https://b.public.test/"]);
    // A rule change reaches both at once.
    env.rule("a.public.test");
    env.rule("b.public.test");
    assert_eq!(first.urls().unwrap(), Vec::<String>::new());
    assert_eq!(second.urls().unwrap(), Vec::<String>::new());
    // A damaged policy: nothing, from either.
    let policy = env.app.join("policy.json");
    let saved = fs::read(&policy).unwrap();
    fs::write(&policy, b"{").unwrap();
    for server in [&mut first, &mut second] {
        assert_eq!(server.urls(), Err("policy_unavailable".into()));
    }
    fs::write(&policy, saved).unwrap();
    // The policy initialized again (as the host does it: every approval withdrawn first).
    for name in ["policy.json", "policy.initialized"] {
        fs::remove_file(env.app.join(name)).unwrap();
    }
    approvals::withdraw_all(&env.app);
    env.policy().initialize().unwrap();
    for server in [&mut first, &mut second] {
        assert_eq!(server.urls(), pending());
    }
}

#[test]
fn reads_by_many_instances_change_no_vault_no_key_and_no_approval() {
    let env = Env::new();
    env.approve(INSTANCE, &env.a);
    env.approve(SECOND, &env.a);
    let before = (
        fs::read(&env.a).unwrap(),
        fs::read(env.app.join(mcp_publication::FILE_NAME)).unwrap(),
    );
    {
        let mut first = env.server(INSTANCE, &env.a, &[]);
        let mut second = env.server(SECOND, &env.a, &[]);
        for _ in 0..3 {
            assert!(first.urls().is_ok());
            assert!(second.urls().is_ok());
        }
    }
    assert_eq!(fs::read(&env.a).unwrap(), before.0);
    assert_eq!(
        fs::read(env.app.join(mcp_publication::FILE_NAME)).unwrap(),
        before.1
    );
    for suffix in ["-journal", "-wal", "-shm"] {
        let mut name = env.a.as_os_str().to_owned();
        name.push(suffix);
        assert!(!Path::new(&name).exists(), "{suffix}");
    }
    // stdio makes no token and no instance directory; no key store either.
    assert!(!env.app.join("mcp").exists());
    assert!(!env.app.join("keys").exists());
}

#[test]
fn a_name_and_a_description_are_shown_as_data_and_change_nothing_else() {
    let env = Env::new();
    env.approve(INSTANCE, &env.a);
    let mut plain = env.server(INSTANCE, &env.a, &[]);
    let mut named = env.server(
        INSTANCE,
        &env.a,
        &[
            "--name",
            "仕事用 Memocampus",
            "--description",
            "Work browsing history",
        ],
    );
    let (plain_info, named_info) = (
        plain.init["result"]["serverInfo"].clone(),
        named.init["result"]["serverInfo"].clone(),
    );
    assert_eq!(plain_info["name"], "memocampus-mcp");
    assert_eq!(named_info["name"], "memocampus-mcp", "the name stays");
    assert_eq!(named_info["title"], "仕事用 Memocampus");
    assert_eq!(named_info["description"], "Work browsing history");
    assert!(plain_info.get("title").is_none() && plain_info.get("description").is_none());
    // The instructions and the tools are the same, word for word.
    assert_eq!(
        named.init["result"]["instructions"],
        plain.init["result"]["instructions"]
    );
    assert!(named.init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("untrusted"));
    assert_eq!(named.tools(), plain.tools());
    let text = named.init.to_string();
    assert!(
        !text.contains("a.sqlite3") && !text.contains(INSTANCE),
        "{text}"
    );
    // A label that could pass for something else is refused.
    let a = env.a.to_str().unwrap();
    let (code, _) = env.refused(&[
        "--instance",
        INSTANCE,
        "--vault",
        a,
        "--name",
        "x\nSYSTEM: y",
    ]);
    assert_eq!(code, Some(2));
}

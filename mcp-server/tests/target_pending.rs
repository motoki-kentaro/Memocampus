//! Issue #105, Slice 1, through the real `memocampus-mcp` process: every Chrome profile now has its
//! own active vault, and which one MCP reads is decided in Slice 2. Until then the server reads no
//! vault in any mode (stdio, Streamable HTTP, with or without `--vault`): it refuses to start with
//! `vault refused: mcp_target_pending`, before any port is opened or any vault is read, even where
//! a config of an earlier version or a profile's config names a published vault under a ready
//! policy. Synthetic vaults in temporary directories only; every private value contains `CANARY`.

use memocampus_native_host::policy_store::PolicyStore;
use memocampus_native_host::schema;
use rusqlite::Connection;
use serde_json::json;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_memocampus-mcp");
const SCOPE: &str = "5b1f6c2e-8a4d-4c1e-9f3a-2d7b6e0c9a14";

struct Env {
    dir: PathBuf,
    app: PathBuf,
    vault: PathBuf,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// `config.json` in `dir` naming `vault`, published (confirmed) for its file.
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
    /// A ready policy, and one vault published both as v0.1.0 had it (the app directory's
    /// config.json) and as a profile's config.
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("memocampus-mcp105-{}", uuid::Uuid::new_v4()));
        let app = dir.join("app");
        fs::create_dir_all(&app).unwrap();
        let vault = dir.join("vault.sqlite3");
        let db = Connection::open(&vault).unwrap();
        db.execute_batch(&schema::create_sql()).unwrap();
        db.execute(
            "INSERT INTO visits VALUES ('1', 'https://public.test/CANARY', 'CANARY title', '2026-11-01T00:00:00.000Z')",
            [],
        )
        .unwrap();
        drop(db);
        published_config(&app, &vault);
        published_config(&app.join("profiles").join(SCOPE), &vault);
        PolicyStore::new(app.clone()).unwrap().initialize().unwrap();
        Self { dir, app, vault }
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

    /// Runs the server, which must exit on its own: (exit code, stdout, stderr).
    fn run(&self, args: &[&str]) -> (Option<i32>, Vec<u8>, String) {
        let mut child = self.command(args).spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                child.kill().unwrap();
                panic!("the server started instead of refusing: {args:?}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let status = child.wait().unwrap();
        let (mut stdout, mut stderr) = (Vec::new(), String::new());
        child
            .stdout
            .take()
            .unwrap()
            .read_to_end(&mut stdout)
            .unwrap();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        (status.code(), stdout, stderr)
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[test]
fn no_transport_and_no_vault_argument_lets_the_server_read_a_vault() {
    let env = Env::new();
    let vault = env.vault.to_string_lossy().into_owned();
    let port = free_port();
    let listen = format!("127.0.0.1:{port}");
    let configs = [
        fs::read(env.app.join("config.json")).unwrap(),
        fs::read(env.app.join("profiles").join(SCOPE).join("config.json")).unwrap(),
    ];
    let vault_before = fs::read(&env.vault).unwrap();
    for args in [
        vec![],
        vec!["--vault", vault.as_str()],
        vec!["--transport", "stdio"],
        vec![
            "--transport",
            "streamable-http",
            "--listen",
            listen.as_str(),
        ],
        vec![
            "--vault",
            vault.as_str(),
            "--transport",
            "streamable-http",
            "--listen",
            listen.as_str(),
        ],
    ] {
        let (code, stdout, stderr) = env.run(&args);
        assert_eq!(code, Some(2), "{args:?}: {stderr}");
        assert!(
            stdout.is_empty(),
            "{args:?}: nothing on the protocol channel"
        );
        assert!(
            stderr.contains("memocampus-mcp: vault refused: mcp_target_pending"),
            "{args:?}: {stderr}"
        );
        assert!(
            !stderr.contains("CANARY"),
            "{args:?}: no vault content: {stderr}"
        );
        assert!(
            !stderr.contains(&vault),
            "{args:?}: no vault path: {stderr}"
        );
    }
    // Nothing listens: the refusal comes before the port is opened.
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
    // Nothing was changed: no config, approval or vault.
    assert_eq!(fs::read(env.app.join("config.json")).unwrap(), configs[0]);
    assert_eq!(
        fs::read(env.app.join("profiles").join(SCOPE).join("config.json")).unwrap(),
        configs[1]
    );
    assert_eq!(fs::read(&env.vault).unwrap(), vault_before);
}

#![recursion_limit = "256"]

use std::path::{Path, PathBuf};

use bfm_engine::core::compat::Env;
use bfm_tests::{TempDir, temp_dir};
use superaligned_cli::dispatch::main_fn;
use superaligned_cli::result::CommandResult;
use superaligned_cli::sys::Sys;
#[cfg(unix)]
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
#[cfg(unix)]
use tokio::net::TcpListener;

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn sys_in(home: &Path, cwd: &Path) -> Sys {
    let mut env = Env::new();
    env.insert("BFM_NO_PROMPT".to_owned(), "1".to_owned());
    Sys {
        home: home.to_string_lossy().into_owned(),
        cwd: cwd.to_string_lossy().into_owned(),
        env,
    }
}

async fn cli(a: &[&str], home: &Path, cwd: &Path) -> CommandResult {
    main_fn(&args(a), &sys_in(home, cwd)).await
}

struct Ws {
    dir: TempDir,
    home: TempDir,
}

impl Ws {
    fn cfg(&self) -> String {
        self.dir
            .path()
            .join("bfm.toml")
            .to_string_lossy()
            .into_owned()
    }

    async fn run(&self, a: &[&str]) -> CommandResult {
        cli(a, self.home.path(), self.dir.path()).await
    }
}

fn unused_port() -> u16 {
    let Ok(listener) = std::net::TcpListener::bind("127.0.0.1:0") else {
        panic!("bind ephemeral port");
    };
    let Ok(addr) = listener.local_addr() else {
        panic!("local_addr");
    };
    addr.port()
}

fn workspace_with_port(port: u16) -> Ws {
    let dir = temp_dir("cli-smoke-");
    let home = temp_dir("cli-smoke-home-");
    let raw = format!(
        "listen_port = {port}\ndatabase_url = \"{u}\"\n",
        u = dir.database_url()
    );
    let file = dir.path().join("bfm.toml");
    if let Err(e) = std::fs::write(&file, raw) {
        panic!("{e}");
    }
    if let Err(e) = superaligned_cli::platform::set_mode(&file, 0o600) {
        panic!("{e}");
    }
    Ws { dir, home }
}

fn workspace() -> Ws {
    workspace_with_port(unused_port())
}

fn joined(v: &[String]) -> String {
    v.join("\n")
}

#[cfg(unix)]
async fn mode_server(mode: &'static str) -> String {
    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(e) => panic!("{e}"),
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                continue;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let body = format!(r#"{{"mode":"{mode}","exposed":false}}"#);
                let res = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(res.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    format!("http://127.0.0.1:{port}")
}

#[tokio::test]
async fn the_command_table_returns_expected_exit_codes() {
    let ws = workspace();
    assert_eq!(ws.run(&["--help"]).await.exit_code, 0);
    assert_eq!(ws.run(&[]).await.exit_code, 1);
    let unknown = ws.run(&["frobnicate", "--config", &ws.cfg()]).await;
    assert_eq!(unknown.exit_code, 1);
    assert!(joined(&unknown.err).contains("unknown command: frobnicate"));
}

#[cfg(unix)]
#[tokio::test]
async fn install_writes_all_seven_harnesses_preserves_token_and_uninstalls() {
    use std::os::unix::fs::PermissionsExt as _;

    let ws = workspace();
    let url = mode_server("none").await;
    let cwd = temp_dir("cli-install-cwd-");
    let secret = "mn_smoke_secret_9876";

    let openclaw_path = PathBuf::from(superaligned_cli::harness::mcp_config_path_in(
        "openclaw",
        ws.home.path().to_string_lossy().as_ref(),
        &Env::new(),
    ));
    let _ = std::fs::create_dir_all(openclaw_path.parent().unwrap_or(Path::new(".")));
    let _ = std::fs::write(&openclaw_path, "{\n  \"gateway\": {\"port\": 3000}\n}\n");

    let first = cli(
        &["connect", "claude-code", "--url", &url, "--token", secret],
        ws.home.path(),
        cwd.path(),
    )
    .await;
    assert_eq!(first.exit_code, 0, "{:?}", first.err);
    assert!(!joined(&first.out).contains(secret));
    assert!(!joined(&first.err).contains(secret));

    for h in [
        "openclaw",
        "codex",
        "cursor",
        "opencode",
        "gemini-cli",
        "plasma",
        "antigravity",
    ] {
        let cmd = if h == "cursor" { "install" } else { "connect" };
        let r = cli(&[cmd, h, "--url", &url], ws.home.path(), cwd.path()).await;
        assert_eq!(r.exit_code, 0, "{h}: {:?}", r.err);
        assert!(!joined(&r.out).contains(secret));
        assert!(!joined(&r.err).contains(secret));
    }

    let harness = ws.home.path().join(".superaligned").join("harness.toml");
    let mode = std::fs::metadata(&harness)
        .unwrap_or_else(|e| panic!("{e}"))
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
    let body = std::fs::read_to_string(&harness).unwrap_or_default();
    assert!(
        body.contains("version = 2")
            && body.contains(&url)
            && body.contains(secret)
            && !body.contains("clientId")
            && !body.contains("scope"),
        "{body}"
    );

    let claw_raw = std::fs::read_to_string(&openclaw_path).unwrap_or_default();
    assert!(
        claw_raw.contains("\"gateway\"") && claw_raw.contains(&format!("{url}/mcp")),
        "{claw_raw}"
    );
    assert!(!claw_raw.contains("mcp-bridge"), "{claw_raw}");

    let dry = cli(
        &[
            "install",
            "cursor",
            "--url",
            &url,
            "--token",
            secret,
            "--dry-run",
        ],
        ws.home.path(),
        cwd.path(),
    )
    .await;
    assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
    assert!(!joined(&dry.out).contains(secret));

    let doc = cli(&["doctor"], ws.home.path(), cwd.path()).await;
    assert_eq!(doc.exit_code, 0, "{:?}", doc.err);
    let doc_out = joined(&doc.out);
    for h in superaligned_cli::harness::HARNESS_IDS {
        assert!(
            doc_out.contains(&format!("mcp server ({h})")),
            "{h}: {doc_out}"
        );
    }

    for h in superaligned_cli::harness::HARNESS_IDS {
        let cmd = if h == "cursor" {
            "uninstall"
        } else {
            "disconnect"
        };
        let off = cli(&[cmd, h], ws.home.path(), cwd.path()).await;
        assert_eq!(off.exit_code, 0, "{h}: {:?}", off.err);
    }

    let claw_after = std::fs::read_to_string(&openclaw_path).unwrap_or_default();
    assert!(claw_after.contains("\"gateway\"") && !claw_after.contains("superaligned"));

    let doc_after = cli(&["doctor"], ws.home.path(), cwd.path()).await;
    assert_eq!(doc_after.exit_code, 1);

    let unknown = cli(&["install", "emacs"], ws.home.path(), cwd.path()).await;
    assert_eq!(unknown.exit_code, 1);
}

#[tokio::test]
async fn init_writes_config_for_a_given_database() {
    let ws = workspace();
    let init_cfg = ws.dir.path().join("init-out.toml");
    let init = ws
        .run(&[
            "init",
            "--path",
            &init_cfg.to_string_lossy(),
            "--database-url",
            "postgres://bfm@127.0.0.1:5432/bfm",
        ])
        .await;
    assert_eq!(init.exit_code, 0, "{:?}", init.err);
    assert!(init_cfg.exists());
}

fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(it) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in it.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.push((p.display().to_string(), Vec::new()));
                stack.push(p);
            } else {
                out.push((
                    p.display().to_string(),
                    std::fs::read(&p).unwrap_or_default(),
                ));
            }
        }
    }
    out.sort();
    out
}

#[tokio::test]
async fn help_and_usage_leave_the_home_untouched() {
    let home = temp_dir("cli-help-home-");
    let cwd = temp_dir("cli-help-cwd-");
    let dir = home.path().join(".superaligned");
    let _ = std::fs::create_dir_all(&dir);
    let cfg = dir.join("bfm.toml");
    let _ = std::fs::write(&cfg, "");
    let _ = superaligned_cli::platform::set_mode(&cfg, 0o600);
    let before = snapshot(home.path());
    for a in [
        &["connect", "--help"][..],
        &["connect", "-h"],
        &["connect"],
        &["connect", "nope"],
        &["install", "--help"],
        &["graph", "--help"],
        &["init", "--help"],
        &["frobnicate"],
    ] {
        let _ = cli(a, home.path(), cwd.path()).await;
        assert_eq!(snapshot(home.path()), before, "{a:?} changed the home");
    }
}

fn write_cfg(file: &Path) {
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let raw = format!(
        "database_url = \"{}\"\n",
        bfm_engine::store::testing::fresh_url()
    );
    let _ = std::fs::write(file, raw);
    let _ = superaligned_cli::platform::set_mode(file, 0o600);
}

async fn exports(home: &Path, cwd: &Path, env: &[(&str, &str)]) -> CommandResult {
    let mut sys = sys_in(home, cwd);
    for (k, v) in env {
        sys.env.insert((*k).to_owned(), (*v).to_owned());
    }
    main_fn(&args(&["export"]), &sys).await
}

#[tokio::test]
async fn the_bfm_env_name_is_read() {
    let home = temp_dir("cli-names-home-");
    let cwd = temp_dir("cli-names-cwd-");
    let new = home.path().join(".superaligned");
    write_cfg(&new.join("bfm.toml"));
    let out = exports(home.path(), cwd.path(), &[("BFM_LOG_LEVEL", "verbose")]).await;
    assert_eq!(out.exit_code, 1);
    assert!(joined(&out.err).contains("verbose"), "{:?}", out.err);
}

#[cfg(unix)]
#[tokio::test]
async fn serve_refuses_duplicate_daemon_and_missing_local_pg() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    tokio::spawn(async move {
        let Ok((mut sock, _)) = listener.accept().await else {
            return;
        };
        let mut buf = [0u8; 2048];
        let _ = sock.read(&mut buf).await;
        let body = format!(
            r#"{{"status":"ok","product":"{}"}}"#,
            bfm_engine::server::routes::HEALTHZ_PRODUCT
        );
        let res = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = sock.write_all(res.as_bytes()).await;
        let _ = sock.shutdown().await;
    });

    let ws = workspace_with_port(port);
    let dup = ws.run(&["serve", "--config", &ws.cfg()]).await;
    assert_eq!(dup.exit_code, 1);
    assert!(
        joined(&dup.err).contains("already running"),
        "{:?}",
        dup.err
    );

    let local_ws = workspace();
    let dsn = superaligned_cli::pg::Layout::local(&local_ws.home.path().to_string_lossy())
        .expected_dsn()
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_default();
    let local_cfg = local_ws.dir.path().join("local.toml");
    let _ = std::fs::write(
        &local_cfg,
        format!(
            "listen_port = {}\ndatabase_url = \"{dsn}\"\n",
            unused_port()
        ),
    );
    let _ = superaligned_cli::platform::set_mode(&local_cfg, 0o600);
    let miss = local_ws
        .run(&["serve", "--config", &local_cfg.to_string_lossy()])
        .await;
    assert_eq!(miss.exit_code, 1);
    assert!(
        joined(&miss.err).contains("not installed"),
        "{:?}",
        miss.err
    );
}

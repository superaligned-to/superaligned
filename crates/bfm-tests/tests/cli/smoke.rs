#![recursion_limit = "256"]

use std::path::Path;

use bfm_cli::dispatch::main_fn;
use bfm_cli::result::CommandResult;
use bfm_cli::sys::Sys;
use bfm_core::compat::Env;
use bfm_tests::{TempDir, temp_dir};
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

#[cfg(unix)]
fn aclp_tools() -> TempDir {
    let bin = temp_dir("cli-smoke-bin-");
    std::fs::write(bin.path().join("node"), "").unwrap_or_else(|e| panic!("{e}"));
    let aclp = bin.path().join("aclp");
    std::fs::write(
        &aclp,
        "#!/bin/sh\ncase \"$*\" in *\"server list\"*) echo '[]';; *) echo ok;; esac\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    bfm_cli::platform::set_mode(&aclp, 0o755).unwrap_or_else(|e| panic!("{e}"));
    bin
}

#[cfg(unix)]
async fn cli_with_tools(a: &[&str], home: &Path, cwd: &Path, bin: &Path) -> CommandResult {
    let mut sys = sys_in(home, cwd);
    sys.env
        .insert("PATH".to_owned(), bin.to_string_lossy().into_owned());
    main_fn(&args(a), &sys).await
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
        "data_dir = \"{d}/data\"\nlisten_port = {port}\nstorage_driver = \"postgres\"\ndatabase_url = \"{u}\"\nembedding_api_key = \"sk-test\"\n",
        d = dir.path().display(),
        u = dir.database_url()
    );
    let file = dir.path().join("bfm.toml");
    if let Err(e) = std::fs::write(&file, raw) {
        panic!("{e}");
    }
    if let Err(e) = bfm_cli::platform::set_mode(&file, 0o600) {
        panic!("{e}");
    }
    Ws { dir, home }
}

fn workspace() -> Ws {
    workspace_with_port(unused_port())
}

#[cfg(unix)]
fn use_home_config(ws: &Ws) {
    let directory = ws.home.path().join(".bfm");
    if let Err(e) = std::fs::create_dir_all(&directory) {
        panic!("{e}");
    }
    let raw = std::fs::read_to_string(ws.cfg()).unwrap_or_else(|e| panic!("{e}"));
    let config = directory.join("bfm.toml");
    if let Err(e) = std::fs::write(&config, raw) {
        panic!("{e}");
    }
    if let Err(e) = bfm_cli::platform::set_mode(&config, 0o600) {
        panic!("{e}");
    }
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
async fn install_writes_four_harnesses_and_refuses_the_retired_token() {
    let ws = workspace();
    let url = mode_server("none").await;
    use_home_config(&ws);
    let cwd = temp_dir("cli-install-cwd-");
    let bin = aclp_tools();
    for h in ["claude-code", "codex", "opencode", "openclaw"] {
        let r = cli_with_tools(
            &["install", h, "--url", &url],
            ws.home.path(),
            cwd.path(),
            bin.path(),
        )
        .await;
        assert_eq!(r.exit_code, 0, "{h}: {:?}", r.err);
    }
    let harness = ws.home.path().join(".bfm").join("harness.toml");
    let body = std::fs::read_to_string(&harness).unwrap_or_default();
    assert!(
        body.contains("version = 2")
            && body.contains(&url)
            && !body.contains("token")
            && !body.contains("clientId")
            && !body.contains("scope"),
        "{body}"
    );
    let dry = cli_with_tools(
        &["install", "codex", "--url", &url, "--dry-run"],
        ws.home.path(),
        cwd.path(),
        bin.path(),
    )
    .await;
    assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
    let bearer = cli(
        &["install", "claude-code", "--token", "mn_x", "--url", &url],
        ws.home.path(),
        cwd.path(),
    )
    .await;
    assert_eq!(bearer.exit_code, 1);
    let unknown = cli(&["install", "emacs"], ws.home.path(), cwd.path()).await;
    assert_eq!(unknown.exit_code, 1);
}

#[tokio::test]
async fn the_store_commands_refuse_bad_arguments_with_their_usage() {
    let ws = workspace();
    let cfg = ws.cfg();
    for (cmd, bad, usage) in [
        ("ingest-log", "--limit", "usage: bfm ingest-log"),
        ("export", "--bogus", "usage: bfm export"),
        ("purge", "--bogus", "usage: bfm purge"),
    ] {
        let r = ws.run(&[cmd, bad, "--config", &cfg]).await;
        assert_eq!(r.exit_code, 1, "{cmd}");
        assert!(joined(&r.err).contains(usage), "{cmd}: {:?}", r.err);
    }
    let short = ws
        .run(&["purge", "--older-than", "3", "--config", &cfg])
        .await;
    assert!(joined(&short.err).contains("at least 30"));
    let inverted = ws
        .run(&[
            "ingest-log",
            "--since",
            "2026-02-01",
            "--until",
            "2026-01-01",
            "--config",
            &cfg,
        ])
        .await;
    assert!(joined(&inverted.err).contains("--until is before --since"));
}

#[tokio::test]
async fn export_writes_a_header_and_a_private_file() {
    let ws = workspace();
    let cfg = ws.cfg();
    let out = ws.run(&["export", "--config", &cfg]).await;
    assert_eq!(out.exit_code, 0, "{:?}", out.err);
    assert_eq!(out.out.len(), 1);
    assert!(
        out.out[0].starts_with(r#"{"type":"export-header","tool":"memory","version":1,"at":""#)
    );
    let file = ws.dir.path().join("out.jsonl");
    let to_file = ws
        .run(&["export", "--out", &file.to_string_lossy(), "--config", &cfg])
        .await;
    assert_eq!(to_file.exit_code, 0);
    assert!(to_file.out.is_empty());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&file)
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0);
        assert_eq!(mode, 0o600);
    }
    let empty = ws.run(&["ingest-log", "--config", &cfg]).await;
    assert_eq!((empty.exit_code, empty.out.len()), (0, 0));
}

#[tokio::test]
async fn removed_commands_are_unknown() {
    let ws = workspace();
    let cfg = ws.cfg();
    for command in ["queue", "upgrade"] {
        let res = ws.run(&[command, "--config", &cfg]).await;
        assert_eq!(res.exit_code, 1, "{command}");
        assert!(
            joined(&res.err).contains(&format!("unknown command: {command}")),
            "{command}: {:?}",
            res.err
        );
    }
}

#[tokio::test]
async fn a_stopped_daemon_reports_itself_and_init_needs_a_terminal() {
    let ws = workspace();
    let cfg = ws.cfg();
    let status = ws.run(&["status", "--config", &cfg]).await;
    assert_eq!(status.exit_code, 1);
    assert!(joined(&status.out).contains("BFM is not running"));
    let stop = ws.run(&["stop", "--config", &cfg]).await;
    assert_eq!(stop.exit_code, 0);
    let init = ws.run(&["init"]).await;
    assert_eq!(init.exit_code, 1);
    assert!(joined(&init.err).contains("needs a terminal to ask questions"));
}

#[tokio::test]
async fn an_unpinned_fresh_install_needs_postgres() {
    let ws = workspace();
    let cfg = ws.cfg();
    let d = ws.dir.path().display().to_string();
    let unpinned = format!("data_dir = \"{d}/data\"\nembedding_api_key = \"sk-test\"\n");
    let _ = std::fs::write(&cfg, &unpinned);
    let fresh = ws.run(&["export", "--config", &cfg]).await;
    assert_eq!(fresh.exit_code, 1);
    assert!(
        joined(&fresh.err).contains("bfm postgres install"),
        "{:?}",
        fresh.err
    );
    assert!(!ws.home.path().join(".bfm/postgres/dist").exists());
}

#[tokio::test]
async fn postgres_status_reports_a_missing_install() {
    let ws = workspace();
    let cfg = ws.cfg();
    let st = ws.run(&["postgres", "status", "--config", &cfg]).await;
    assert_eq!(st.exit_code, 0, "{st:?}");
    assert!(
        joined(&st.out).contains(&format!(
            "cluster directory: {}",
            ws.dir.path().join("data/postgres").display()
        )),
        "{st:?}"
    );
    assert!(joined(&st.out).contains("bfm postgres install"), "{st:?}");
    let bad = ws.run(&["postgres", "--config", &cfg]).await;
    assert_eq!(bad.exit_code, 1);
    assert!(joined(&bad.err).contains("install|status|upgrade"));
    let up = ws.run(&["postgres", "upgrade", "--config", &cfg]).await;
    assert_eq!(up.exit_code, 1);
    assert!(joined(&up.err).contains("not installed"), "{up:?}");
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
    let dir = home.path().join(".bfm");
    let _ = std::fs::create_dir_all(dir.join("data/team"));
    let cfg = dir.join("bfm.toml");
    let raw = format!(
        "data_dir = \"{}/data\"\nembedding_api_key = \"sk-test\"\n",
        dir.display()
    );
    let _ = std::fs::write(&cfg, raw);
    let _ = bfm_cli::platform::set_mode(&cfg, 0o600);
    let before = snapshot(home.path());
    for a in [
        &["install", "--help"][..],
        &["install", "-h"],
        &["install"],
        &["install", "nope"],
        &["init", "--help"],
        &["frobnicate"],
    ] {
        let _ = cli(a, home.path(), cwd.path()).await;
        assert_eq!(snapshot(home.path()), before, "{a:?} changed the home");
    }
}

fn write_cfg(file: &Path, data: &Path) {
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let raw = format!(
        "data_dir = \"{}\"\nstorage_driver = \"postgres\"\ndatabase_url = \"{}\"\nembedding_api_key = \"sk-test\"\n",
        data.display(),
        bfm_store::testing::fresh_url()
    );
    let _ = std::fs::write(file, raw);
    let _ = bfm_cli::platform::set_mode(file, 0o600);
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
    let new = home.path().join(".bfm");
    write_cfg(&new.join("bfm.toml"), &new.join("data"));
    let out = exports(
        home.path(),
        cwd.path(),
        &[("BFM_STORAGE_DRIVER", "filesystem")],
    )
    .await;
    assert_eq!(out.exit_code, 1);
    assert!(joined(&out.err).contains("filesystem"), "{:?}", out.err);
}

#[cfg(unix)]
async fn healthz_server(body: &'static str) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(e) => panic!("{e}"),
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                continue;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let res = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(res.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    (port, handle)
}

#[cfg(unix)]
#[tokio::test]
async fn status_reports_running_and_stop_refuses_when_foreground_serve_holds_lock() {
    let (port, handle) = healthz_server(r#"{"ok":true,"product":"bfm"}"#).await;
    let ws = workspace_with_port(port);
    let cfg = ws.cfg();
    let lock_path = bfm_cli::server_guard::serve_lock_path(&ws.home.path().to_string_lossy());
    let _lock = match bfm_cli::server_guard::hold_serve_lock(&lock_path) {
        Ok(Some(f)) => f,
        Ok(None) => panic!("expected shared serve.lock"),
        Err(e) => panic!("{e}"),
    };

    let status = ws.run(&["status", "--config", &cfg]).await;
    assert_eq!(status.exit_code, 0, "{:?}", status.err);
    let out = joined(&status.out);
    assert!(out.contains("BFM is running and answering"), "{out}");
    assert!(out.contains("mode: foreground (serve)"), "{out}");

    let stop = ws.run(&["stop", "--config", &cfg]).await;
    assert_eq!(stop.exit_code, 1);
    assert!(joined(&stop.err).contains("Ctrl-C"), "{:?}", stop.err);

    let start = ws.run(&["start", "--config", &cfg]).await;
    assert_eq!(start.exit_code, 1);
    assert!(joined(&start.err).contains("Ctrl-C"), "{:?}", start.err);

    handle.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn status_reports_running_when_untracked_bfm_answers_without_serve_lock() {
    let (port, handle) = healthz_server(r#"{"ok":true,"product":"bfm"}"#).await;
    let ws = workspace_with_port(port);
    let cfg = ws.cfg();

    let status = ws.run(&["status", "--config", &cfg]).await;
    assert_eq!(status.exit_code, 0, "{:?}", status.err);
    let out = joined(&status.out);
    assert!(out.contains("BFM is running and answering"), "{out}");
    assert!(out.contains("mode: external"), "{out}");

    let stop = ws.run(&["stop", "--config", &cfg]).await;
    assert_eq!(stop.exit_code, 1);
    assert!(
        joined(&stop.err).contains("not managed by `bfm start` or a service"),
        "{:?}",
        stop.err
    );

    handle.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn status_reports_foreign_listener_when_non_bfm_answers_port() {
    let (port, handle) = healthz_server(r#"{"ok":true}"#).await;
    let ws = workspace_with_port(port);
    let cfg = ws.cfg();

    let status = ws.run(&["status", "--config", &cfg]).await;
    assert_eq!(status.exit_code, 1);
    let out = joined(&status.out);
    assert!(out.contains("BFM is not running"), "{out}");
    assert!(out.contains("did not identify as BFM"), "{out}");

    let start = ws.run(&["start", "--config", &cfg]).await;
    assert_eq!(start.exit_code, 1);
    assert!(
        joined(&start.err).contains("did not identify as BFM"),
        "{:?}",
        start.err
    );

    handle.abort();
}

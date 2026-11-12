#![recursion_limit = "256"]

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use bfm_cli::dispatch::main_fn;
use bfm_cli::result::CommandResult;
use bfm_cli::sys::Sys;
use bfm_core::compat::Env;
use bfm_tests::{TempDir, temp_dir};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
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

fn aclp_tools() -> TempDir {
    let bin = temp_dir("cli-smoke-bin-");
    std::fs::write(bin.path().join("node"), "").unwrap_or_else(|e| panic!("{e}"));
    let aclp = bin.path().join("aclp");
    std::fs::write(
        &aclp,
        "#!/bin/sh\ncase \"$*\" in *\"server list\"*) echo '[]';; *) echo ok;; esac\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::set_permissions(&aclp, std::fs::Permissions::from_mode(0o755))
        .unwrap_or_else(|e| panic!("{e}"));
    bin
}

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
            .join("memory.toml")
            .to_string_lossy()
            .into_owned()
    }

    async fn run(&self, a: &[&str]) -> CommandResult {
        cli(a, self.home.path(), self.dir.path()).await
    }
}

fn workspace() -> Ws {
    let dir = temp_dir("cli-smoke-");
    let home = temp_dir("cli-smoke-home-");
    let raw = format!(
        "data_dir = \"{d}/data\"\nstorage_driver = \"sqlite\"\nembedding_api_key = \"sk-test\"\n\n[[namespaces]]\nname = \"team\"\n",
        d = dir.path().display()
    );
    let file = dir.path().join("memory.toml");
    if let Err(e) = std::fs::write(&file, raw) {
        panic!("{e}");
    }
    if let Err(e) = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)) {
        panic!("{e}");
    }
    Ws { dir, home }
}

fn use_home_config(ws: &Ws) {
    let directory = ws.home.path().join(".memory");
    if let Err(e) = std::fs::create_dir_all(&directory) {
        panic!("{e}");
    }
    let raw = std::fs::read_to_string(ws.cfg()).unwrap_or_else(|e| panic!("{e}"));
    let config = directory.join("memory.toml");
    if let Err(e) = std::fs::write(&config, raw) {
        panic!("{e}");
    }
    if let Err(e) = std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)) {
        panic!("{e}");
    }
}

fn joined(v: &[String]) -> String {
    v.join("\n")
}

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

#[tokio::test]
async fn install_writes_four_harnesses_and_refuses_the_retired_token() {
    let ws = workspace();
    let url = mode_server("none").await;
    use_home_config(&ws);
    let cwd = temp_dir("cli-install-cwd-");
    let bin = aclp_tools();
    for h in ["claude-code", "codex", "opencode", "openclaw"] {
        let r = cli_with_tools(
            &["install", h, "--url", &url, "--namespace", "team"],
            ws.home.path(),
            cwd.path(),
            bin.path(),
        )
        .await;
        assert_eq!(r.exit_code, 0, "{h}: {:?}", r.err);
    }
    let harness = ws.home.path().join(".memory").join("harness.toml");
    let body = std::fs::read_to_string(&harness).unwrap_or_default();
    assert!(
        body.contains("version = 2")
            && body.contains(&url)
            && body.contains("team")
            && !body.contains("token")
            && !body.contains("clientId")
            && !body.contains("scope"),
        "{body}"
    );
    let dry = cli_with_tools(
        &[
            "install",
            "codex",
            "--url",
            &url,
            "--namespace",
            "team",
            "--dry-run",
        ],
        ws.home.path(),
        cwd.path(),
        bin.path(),
    )
    .await;
    assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
    let bearer = cli(
        &[
            "install",
            "claude-code",
            "--token",
            "mn_x",
            "--url",
            &url,
            "--namespace",
            "team",
        ],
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
    let mode = std::fs::metadata(&file)
        .map(|m| m.permissions().mode() & 0o777)
        .unwrap_or(0);
    assert_eq!(mode, 0o600);
    let empty = ws.run(&["ingest-log", "--config", &cfg]).await;
    assert_eq!((empty.exit_code, empty.out.len()), (0, 0));
}

#[tokio::test]
async fn removed_commands_are_unknown() {
    let ws = workspace();
    let cfg = ws.cfg();
    for command in ["queue"] {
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
    let unpinned = format!(
        "data_dir = \"{d}/data\"\nembedding_api_key = \"sk-test\"\n\n[[namespaces]]\nname = \"team\"\n"
    );
    let _ = std::fs::write(&cfg, &unpinned);
    let fresh = ws.run(&["export", "--config", &cfg]).await;
    assert_eq!(fresh.exit_code, 1);
    assert!(
        joined(&fresh.err).contains("bfm postgres install"),
        "{:?}",
        fresh.err
    );
    assert!(!ws.home.path().join(".memory/postgres/dist").exists());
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
    let dir = home.path().join(".memory");
    let _ = std::fs::create_dir_all(dir.join("data/team"));
    let cfg = dir.join("memory.toml");
    let raw = format!(
        "data_dir = \"{}/data\"\nembedding_api_key = \"sk-test\"\n\n[[namespaces]]\nname = \"team\"\n",
        dir.display()
    );
    let _ = std::fs::write(&cfg, raw);
    let _ = std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o600));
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
        "data_dir = \"{}\"\nstorage_driver = \"sqlite\"\nembedding_api_key = \"sk-test\"\n\n[[namespaces]]\nname = \"team\"\n",
        data.display()
    );
    let _ = std::fs::write(file, raw);
    let _ = std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600));
}

async fn exports(home: &Path, cwd: &Path, env: &[(&str, &str)]) -> CommandResult {
    let mut sys = sys_in(home, cwd);
    for (k, v) in env {
        sys.env.insert((*k).to_owned(), (*v).to_owned());
    }
    main_fn(&args(&["export"]), &sys).await
}

#[tokio::test]
async fn a_home_with_only_the_old_dir_keeps_working_without_a_move() {
    let home = temp_dir("cli-names-home-");
    let cwd = temp_dir("cli-names-cwd-");
    let old = home.path().join(".memory");
    write_cfg(&old.join("memory.toml"), &old.join("data"));
    let before = std::fs::read(old.join("memory.toml")).unwrap_or_default();
    let out = exports(home.path(), cwd.path(), &[]).await;
    assert_eq!(out.exit_code, 0, "{:?}", out.err);
    assert!(!home.path().join(".bfm").exists());
    assert_eq!(
        std::fs::read(old.join("memory.toml")).unwrap_or_default(),
        before
    );
}

#[tokio::test]
async fn a_home_with_the_new_dir_uses_bfm_toml_and_ignores_the_old_dir() {
    let home = temp_dir("cli-names-home-");
    let cwd = temp_dir("cli-names-cwd-");
    let new = home.path().join(".bfm");
    write_cfg(&new.join("bfm.toml"), &new.join("data"));
    let old = home.path().join(".memory");
    std::fs::create_dir_all(&old).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(old.join("memory.toml"), "not toml [").unwrap_or_else(|e| panic!("{e}"));
    let out = exports(home.path(), cwd.path(), &[]).await;
    assert_eq!(out.exit_code, 0, "{:?}", out.err);
}

#[tokio::test]
async fn a_new_dir_holding_only_the_old_config_name_is_read() {
    let home = temp_dir("cli-names-home-");
    let cwd = temp_dir("cli-names-cwd-");
    let new = home.path().join(".bfm");
    write_cfg(&new.join("memory.toml"), &new.join("data"));
    let out = exports(home.path(), cwd.path(), &[]).await;
    assert_eq!(out.exit_code, 0, "{:?}", out.err);
}

#[tokio::test]
async fn the_bfm_env_name_wins_and_the_memory_name_still_works() {
    let home = temp_dir("cli-names-home-");
    let cwd = temp_dir("cli-names-cwd-");
    let new = home.path().join(".bfm");
    write_cfg(&new.join("bfm.toml"), &new.join("data"));
    let old_only = exports(
        home.path(),
        cwd.path(),
        &[("MEMORY_STORAGE_DRIVER", "filesystem")],
    )
    .await;
    assert_eq!(old_only.exit_code, 1);
    assert!(
        joined(&old_only.err).contains("filesystem"),
        "{:?}",
        old_only.err
    );
    let new_only = exports(
        home.path(),
        cwd.path(),
        &[("BFM_STORAGE_DRIVER", "filesystem")],
    )
    .await;
    assert_eq!(new_only.exit_code, 1);
    let both = exports(
        home.path(),
        cwd.path(),
        &[
            ("BFM_STORAGE_DRIVER", "sqlite"),
            ("MEMORY_STORAGE_DRIVER", "filesystem"),
        ],
    )
    .await;
    assert_eq!(both.exit_code, 0, "{:?}", both.err);
}

#[tokio::test]
async fn an_upgrade_without_the_disk_space_it_needs_stops_before_anything_changes() {
    let home = temp_dir("cli-upgrade-home-");
    let cwd = temp_dir("cli-upgrade-cwd-");
    let old = home.path().join(".memory");
    write_cfg(&old.join("memory.toml"), &old.join("data"));
    let before = std::fs::read(old.join("memory.toml")).unwrap_or_default();
    let mut sys = sys_in(home.path(), cwd.path());
    sys.env
        .insert("BFM_UPGRADE_FREE_BYTES".to_owned(), "1048576".to_owned());
    let out = main_fn(&args(&["upgrade"]), &sys).await;
    assert_eq!(out.exit_code, 1, "{:?}", out.out);
    assert!(
        out.err.iter().any(|l| l.contains("1 MB free")),
        "{:?}",
        out.err
    );
    assert!(!home.path().join(".bfm").exists());
    assert_eq!(
        std::fs::read(old.join("memory.toml")).unwrap_or_default(),
        before
    );
}

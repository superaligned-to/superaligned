#![recursion_limit = "256"]

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use memory_cli::dispatch::main_fn;
use memory_cli::result::CommandResult;
use memory_cli::sys::Sys;
use memory_service::env_compat::Env;
use memory_tests::{TempDir, temp_dir};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn sys_in(home: &Path, cwd: &Path) -> Sys {
    let mut env = Env::new();
    env.insert("MEMORY_NO_PROMPT".to_owned(), "1".to_owned());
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
            .join("memory.json")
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
        r#"{{"dataDir":"{d}/data","storageDriver":"filesystem","tokenStorePath":"{d}/tokens.json","embeddingApiKey":"sk-test","namespaces":[{{"name":"team"}}]}}"#,
        d = dir.path().display()
    );
    let file = dir.path().join("memory.json");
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
    let config = directory.join("memory.json");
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
    for h in ["claude-code", "codex", "opencode", "openclaw"] {
        let r = cli(
            &["install", h, "--url", &url, "--namespace", "team"],
            ws.home.path(),
            cwd.path(),
        )
        .await;
        assert_eq!(r.exit_code, 0, "{h}: {:?}", r.err);
    }
    let harness = ws.home.path().join(".memory").join("harness.json");
    let body = std::fs::read_to_string(&harness).unwrap_or_default();
    assert!(
        body.contains("\"version\": 2")
            && body.contains(&url)
            && body.contains("team")
            && !body.contains("token")
            && !body.contains("clientId")
            && !body.contains("scope"),
        "{body}"
    );
    let dry = cli(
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
        ("journal", "--limit", "usage: memory journal"),
        ("export", "--bogus", "usage: memory export"),
        ("purge", "--bogus", "usage: memory purge"),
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
            "journal",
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
    let empty = ws.run(&["journal", "--config", &cfg]).await;
    assert_eq!((empty.exit_code, empty.out.len()), (0, 0));
}

#[tokio::test]
async fn janitor_never_prompts_without_a_terminal_and_posture_round_trips() {
    let ws = workspace();
    let cfg = ws.cfg();
    let bare = ws.run(&["janitor", "--config", &cfg]).await;
    assert_eq!(bare.exit_code, 1);
    assert!(joined(&bare.err).contains("needs a terminal to ask questions"));
    let bad = ws
        .run(&["janitor", "--posture", "maybe", "--config", &cfg])
        .await;
    assert!(joined(&bad.err).contains("--posture takes propose, apply or off, not maybe"));
    let off = ws
        .run(&["janitor", "--posture", "off", "--config", &cfg])
        .await;
    assert_eq!(off.exit_code, 0, "{:?}", off.err);
    let status = ws.run(&["janitor", "--status", "--config", &cfg]).await;
    let text = joined(&status.out);
    assert!(text.contains("off; pending jobs stay queued"), "{text}");
    assert!(
        text.contains("archives anything unread for 365 days"),
        "{text}"
    );
    let on = ws
        .run(&["janitor", "--posture", "apply", "--config", &cfg])
        .await;
    assert_eq!(on.exit_code, 0, "{:?}", on.err);
    assert!(joined(&on.out).contains("Mode         auto"));
    assert!(joined(&on.out).contains("365 days"));
    assert!(text.contains("No run has been recorded yet."), "{text}");
}

#[tokio::test]
async fn a_stopped_daemon_reports_itself_and_init_needs_a_terminal() {
    let ws = workspace();
    let cfg = ws.cfg();
    let status = ws.run(&["status", "--config", &cfg]).await;
    assert_eq!(status.exit_code, 1);
    assert!(joined(&status.out).contains("memory is not running"));
    let stop = ws.run(&["stop", "--config", &cfg]).await;
    assert_eq!(stop.exit_code, 0);
    let init = ws.run(&["init"]).await;
    assert_eq!(init.exit_code, 1);
    assert!(joined(&init.err).contains("needs a terminal to ask questions"));
}

fn fake_hermes(dir: &Path) -> std::path::PathBuf {
    let calls = dir.join("calls");
    let script = dir.join("hermes");
    let body = format!(
        "#!/bin/sh\necho \"$HERMES_HOME $*\" >> '{}'\n",
        calls.display()
    );
    if let Err(e) = std::fs::write(&script, body) {
        panic!("{e}");
    }
    if let Err(e) = std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)) {
        panic!("{e}");
    }
    calls
}

async fn install_hermes(sys: &Sys, url: &str, extra: &[&str]) -> CommandResult {
    let mut a = vec!["install", "hermes", "--url", url, "--namespace", "team"];
    a.extend_from_slice(extra);
    main_fn(&args(&a), sys).await
}

#[tokio::test]
async fn install_hermes_writes_under_hermes_home_and_activates_through_its_cli() {
    let ws = workspace();
    use_home_config(&ws);
    let cwd = temp_dir("cli-hermes-cwd-");
    let url = mode_server("none").await;
    let hh = temp_dir("cli-hermes-home-");
    let bin = temp_dir("cli-hermes-bin-");
    let calls = fake_hermes(bin.path());
    let hdir = hh.path().to_string_lossy().into_owned();
    let mut sys = sys_in(ws.home.path(), cwd.path());
    sys.env.insert("HERMES_HOME".to_owned(), hdir.clone());
    sys.env.insert(
        "PATH".to_owned(),
        format!("{}:/usr/bin:/bin", bin.path().display()),
    );
    let dry = install_hermes(&sys, &url, &["--dry-run"]).await;
    assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
    assert!(!calls.exists());
    assert!(!hh.path().join("memory.json").exists());
    assert_ne!(hh.path(), ws.home.path());
    let done = install_hermes(&sys, &url, &[]).await;
    assert_eq!(done.exit_code, 0, "{:?}", done.err);
    let called = std::fs::read_to_string(&calls).unwrap_or_default();
    assert_eq!(
        called,
        format!("{hdir} config set memory.provider memory\n")
    );
    let written = std::fs::read_to_string(hh.path().join("memory.json")).unwrap_or_default();
    let parsed: serde_json::Value = serde_json::from_str(&written).unwrap_or_default();
    let endpoint = parsed["endpoint"].as_str().unwrap_or_default();
    assert!(
        endpoint.starts_with("http://127.0.0.1:") && endpoint.ends_with("/aclp"),
        "{written}"
    );
    assert!(parsed.get("command").is_none(), "{written}");
    assert!(
        !written.contains("token") && !written.contains("clientId") && !written.contains("scope")
    );
    assert!(
        hh.path()
            .join("plugins")
            .join("memory")
            .join("host.py")
            .is_file()
    );

    if let Err(e) = std::fs::write(hh.path().join("gateway.pid"), "{}") {
        panic!("{e}");
    }
    let running = install_hermes(&sys, &url, &[]).await;
    assert_eq!(running.exit_code, 0, "{:?}", running.err);
    let called = std::fs::read_to_string(&calls).unwrap_or_default();
    assert_eq!(called.lines().count(), 1);
}

#[tokio::test]
async fn an_unpinned_install_with_data_keeps_its_files_and_a_fresh_one_needs_postgres() {
    let ws = workspace();
    let cfg = ws.cfg();
    let d = ws.dir.path().display().to_string();
    let unpinned = format!(
        r#"{{"dataDir":"{d}/data","tokenStorePath":"{d}/tokens.json","embeddingApiKey":"sk-test","namespaces":[{{"name":"team"}}]}}"#
    );
    let _ = std::fs::write(&cfg, &unpinned);
    let fresh = ws.run(&["export", "--config", &cfg]).await;
    assert_eq!(fresh.exit_code, 1);
    assert!(
        joined(&fresh.err).contains("memory postgres install"),
        "{:?}",
        fresh.err
    );
    assert!(!ws.home.path().join(".memory/postgres/dist").exists());
    let _ = std::fs::create_dir_all(ws.dir.path().join("data/team"));
    let out = ws.run(&["export", "--config", &cfg]).await;
    assert_eq!(out.exit_code, 0, "{:?}", out.err);
    let body = std::fs::read_to_string(&cfg).unwrap_or_default();
    assert!(body.contains("\"storageDriver\": \"filesystem\""), "{body}");
}

#[tokio::test]
async fn postgres_status_reports_a_missing_install() {
    let ws = workspace();
    let st = ws.run(&["postgres", "status"]).await;
    assert_eq!(st.exit_code, 0);
    assert!(
        joined(&st.out).contains("memory postgres install"),
        "{st:?}"
    );
    let bad = ws.run(&["postgres"]).await;
    assert_eq!(bad.exit_code, 1);
    assert!(joined(&bad.err).contains("install|status|upgrade"));
    let up = ws.run(&["postgres", "upgrade"]).await;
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
    let cfg = dir.join("memory.json");
    let raw = format!(
        r#"{{"dataDir":"{}/data","embeddingApiKey":"sk-test","namespaces":[{{"name":"team"}}]}}"#,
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

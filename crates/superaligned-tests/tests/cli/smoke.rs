#![recursion_limit = "256"]

use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;

use superaligned_cli::dispatch::main_fn;
use superaligned_cli::result::CommandResult;
use superaligned_cli::sys::Sys;
use superaligned_engine::core::compat::Env;
use superaligned_tests::{TempDir, temp_dir};
#[cfg(unix)]
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
#[cfg(unix)]
use tokio::net::TcpListener;

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn sys_in(home: &Path, cwd: &Path) -> Sys {
    let mut env = Env::new();
    env.insert("SUPERALIGNED_NO_PROMPT".to_owned(), "1".to_owned());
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
            .join("superaligned.toml")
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
    let file = dir.path().join("superaligned.toml");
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
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or_default();
                let body = if first_line.starts_with("POST /mcp") {
                    let body_in = req.split_once("\r\n\r\n").map_or("", |(_, b)| b);
                    let id = serde_json::from_str::<serde_json::Value>(body_in)
                        .ok()
                        .and_then(|v| v.get("id").cloned())
                        .unwrap_or(serde_json::json!(1));
                    serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "tools": [] }
                    })
                    .to_string()
                } else {
                    format!(r#"{{"mode":"{mode}","exposed":false}}"#)
                };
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
async fn install_writes_all_harnesses_uses_env_token_and_disconnects() {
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
    let _ = std::fs::write(
        &openclaw_path,
        r#"{"gateway":{"port":3000},"plugins":{"entries":{"superaligned":{"enabled":true}}}}"#,
    );

    let mut env_sys = sys_in(ws.home.path(), cwd.path());
    env_sys
        .env
        .insert("SUPERALIGNED_TOKEN".to_owned(), secret.to_owned());
    let first = main_fn(&args(&["connect", "claude-code", "--url", &url]), &env_sys).await;
    assert_eq!(first.exit_code, 0, "{:?}", first.err);
    assert!(!joined(&first.out).contains(secret));
    assert!(!joined(&first.err).contains(secret));

    for h in superaligned_cli::harness::HARNESS_IDS
        .iter()
        .copied()
        .filter(|&id| id != "claude-code")
    {
        let cmd = if h == "cursor" { "install" } else { "connect" };
        let r = cli(&[cmd, h, "--url", &url], ws.home.path(), cwd.path()).await;
        assert_eq!(r.exit_code, 0, "{h}: {:?}", r.err);
        assert!(!joined(&r.out).contains(secret));
        assert!(!joined(&r.err).contains(secret));
    }

    assert!(
        !ws.home
            .path()
            .join(".superaligned")
            .join("harness.toml")
            .exists(),
        "harness.toml must not be written"
    );

    let claude_raw =
        std::fs::read_to_string(ws.home.path().join(".claude.json")).unwrap_or_default();
    assert!(
        claude_raw.contains(&format!("Bearer {secret}")),
        "{claude_raw}"
    );

    let claw_raw = std::fs::read_to_string(&openclaw_path).unwrap_or_default();
    assert!(
        claw_raw.contains("\"gateway\"")
            && claw_raw.contains("\"aclpUrl\"")
            && claw_raw.contains(&format!("\"{url}\"")),
        "{claw_raw}"
    );
    assert!(!claw_raw.contains(&format!("{url}/mcp")), "{claw_raw}");
    assert!(!claw_raw.contains("mcp-bridge"), "{claw_raw}");

    let dry = main_fn(
        &args(&["install", "cursor", "--url", &url, "--dry-run"]),
        &env_sys,
    )
    .await;
    assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
    assert!(!joined(&dry.out).contains(secret));

    let doc = cli(&["doctor"], ws.home.path(), cwd.path()).await;
    assert_eq!(doc.exit_code, 0, "{:?}", doc.err);
    let doc_out = joined(&doc.out);
    for h in superaligned_cli::harness::HARNESS_IDS {
        let expected = if h == "openclaw" {
            "aclp hook (openclaw)".to_owned()
        } else {
            format!("mcp server ({h})")
        };
        assert!(doc_out.contains(&expected), "{h}: {doc_out}");
    }

    let off_one = cli(&["disconnect", "cursor"], ws.home.path(), cwd.path()).await;
    assert_eq!(off_one.exit_code, 0, "{:?}", off_one.err);

    let off_all = cli(&["disconnect", "--all"], ws.home.path(), cwd.path()).await;
    assert_eq!(off_all.exit_code, 0, "{:?}", off_all.err);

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
            "--config",
            &init_cfg.to_string_lossy(),
            "--database-url",
            "postgres://memory@127.0.0.1:5432/superaligned",
        ])
        .await;
    assert_eq!(init.exit_code, 0, "{:?}", init.err);
    assert!(init_cfg.exists());

    let bad_path = ws
        .run(&[
            "init",
            "--path",
            &init_cfg.to_string_lossy(),
            "--database-url",
            "postgres://memory@127.0.0.1:5432/superaligned",
        ])
        .await;
    assert_eq!(bad_path.exit_code, 1);
    assert!(joined(&bad_path.err).contains("unknown flag: --path"));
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
    let cfg = dir.join("superaligned.toml");
    let _ = std::fs::write(&cfg, "");
    let _ = superaligned_cli::platform::set_mode(&cfg, 0o600);
    let before = snapshot(home.path());
    for a in [
        &["connect", "--help"][..],
        &["connect", "-h"],
        &["connect"],
        &["connect", "nope"],
        &["disconnect", "--help"],
        &["install", "--help"],
        &["serve", "--help"],
        &["service", "--help"],
        &["doctor", "--help"],
        &["update", "--help"],
        &["graph", "--help"],
        &["graph", "create", "--help"],
        &["graph", "schema", "--help"],
        &["graph", "schema", "list", "--help"],
        &["graph", "schema", "create", "--help"],
        &["graph", "schema", "bind", "--help"],
        &["graph", "schema", "get", "--help"],
        &["graph", "schema", "import", "--help"],
        &["graph", "use", "--help"],
        &["graph", "current", "--help"],
        &["graph", "stats", "--help"],
        &["graph", "gc", "--help"],
        &["init", "--help"],
        &["hook", "--help"],
        &["hook", "-h"],
        &["hook"],
        &["frobnicate"],
    ] {
        let _ = cli(a, home.path(), cwd.path()).await;
        assert_eq!(snapshot(home.path()), before, "{a:?} changed the home");
    }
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
            superaligned_engine::server::routes::HEALTHZ_PRODUCT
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

#[cfg(unix)]
#[tokio::test]
async fn multi_graph_use_current_create_and_delete_work_end_to_end() {
    use std::sync::{Arc, Mutex};

    let seen: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let seen_srv = Arc::clone(&seen);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                continue;
            };
            let seen_req = Arc::clone(&seen_srv);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let raw = String::from_utf8_lossy(&buf[..n]);
                let body_in = raw.split("\r\n\r\n").nth(1).unwrap_or_default();
                let rpc: serde_json::Value =
                    serde_json::from_str(body_in).unwrap_or(serde_json::Value::Null);
                if let Ok(mut guard) = seen_req.lock() {
                    guard.push(rpc.clone());
                }
                let tool = rpc
                    .pointer("/params/name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                let arguments = rpc
                    .pointer("/params/arguments")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                let body = if tool == "graph_get" && arguments["graph"] == "ghost" {
                    serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "error": {
                            "code": -32000,
                            "message": "graph ghost does not exist",
                            "data": {"code": "not_found"}
                        }
                    })
                    .to_string()
                } else {
                    let payload = serde_json::json!({
                        "context": "## Relevant memories\n\n- ok",
                        "memories": [{"id": "m1", "content": "ok"}],
                        "ok": true
                    })
                    .to_string();
                    serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "result": {
                            "content": [{"type": "text", "text": payload}],
                            "isError": false
                        }
                    })
                    .to_string()
                };
                let res = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(res.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });

    let ws = workspace_with_port(port);
    let url = format!("http://127.0.0.1:{port}");

    let cur = ws.run(&["graph", "current"]).await;
    assert_eq!(cur.exit_code, 0, "{:?}", cur.err);
    assert_eq!(cur.out, ["default"]);

    let ghost = ws.run(&["graph", "use", "ghost", "--url", &url]).await;
    assert_eq!(ghost.exit_code, 1);
    assert_eq!(
        ghost.err,
        ["graph 'ghost' does not exist; run: superaligned graph create ghost"]
    );

    let created = ws
        .run(&["graph", "create", "ops", "--use", "--url", &url])
        .await;
    assert_eq!(created.exit_code, 0, "{:?}", created.err);
    assert_eq!(ws.run(&["graph", "current"]).await.out, ["ops"]);
    assert_eq!(ws.run(&["graph", "use"]).await.out, ["ops"]);

    let rec = ws.run(&["recall", "deploy", "--url", &url]).await;
    assert_eq!(rec.exit_code, 0, "{:?}", rec.err);

    let rec_override = ws
        .run(&["recall", "deploy", "--graph", "default", "--url", &url])
        .await;
    assert_eq!(rec_override.exit_code, 0, "{:?}", rec_override.err);

    let deleted = ws.run(&["graph", "delete", "ops", "--url", &url]).await;
    assert_eq!(deleted.exit_code, 0, "{:?}", deleted.err);
    assert_eq!(ws.run(&["graph", "current"]).await.out, ["default"]);
    assert!(!ws.home.path().join(".superaligned").join("graph").exists());

    let calls = seen.lock().map(|g| g.clone()).unwrap_or_default();
    let recall_graphs: Vec<Option<String>> = calls
        .iter()
        .filter(|c| {
            c.pointer("/params/name")
                .and_then(serde_json::Value::as_str)
                == Some("recall")
        })
        .map(|c| {
            c.pointer("/params/arguments/graph")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(
        recall_graphs,
        vec![Some("ops".to_owned()), Some("default".to_owned())]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cli_schema_profiles_and_graph_create_schema_work_against_live_server() {
    use serde_json::{Value, json};
    use superaligned_engine::server::boot::{BootOpts, boot};
    use superaligned_engine::service::config::parse_config;

    let ws = workspace();
    let cfg = parse_config(
        &json!({
            "database_url": ws.dir.database_url(),
            "listen_address": "127.0.0.1",
        }),
        &Env::new(),
    )
    .unwrap_or_else(|e| panic!("{e:?}"));
    let live = boot(
        cfg,
        BootOpts {
            port: Some(0),
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let url = format!("http://127.0.0.1:{}", live.port());

    let listed = ws
        .run(&["graph", "schema", "list", "--json", "--url", &url])
        .await;
    assert_eq!(listed.exit_code, 0, "{:?}", listed.err);
    let list_doc: Value = serde_json::from_str(&listed.out[0]).unwrap_or(Value::Null);
    assert!(
        list_doc["schemas"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|o| o["name"] == "ontology_default"
                && o["revision"].as_i64().is_some_and(|r| r >= 1)),
        "{list_doc}"
    );

    let coding_path = format!(
        "{}/../../docs/schemas/coding.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let created_prof = ws
        .run(&[
            "graph",
            "schema",
            "create",
            "coding_prof",
            "--file",
            &coding_path,
            "--url",
            &url,
        ])
        .await;
    assert_eq!(created_prof.exit_code, 0, "{:?}", created_prof.err);
    assert!(
        created_prof.out[0].contains("created schema profile coding_prof at rev 1"),
        "{:?}",
        created_prof.out
    );

    let cloned = ws
        .run(&[
            "graph",
            "schema",
            "create",
            "cloned_def",
            "--from",
            "default",
            "--url",
            &url,
        ])
        .await;
    assert_eq!(cloned.exit_code, 0, "{:?}", cloned.err);
    assert!(
        cloned.out[0].contains("created schema profile cloned_def at rev 1"),
        "{:?}",
        cloned.out
    );

    let created_shorthand = ws
        .run(&[
            "graph",
            "create",
            "eng_app",
            "--schema",
            "coding_prof@1",
            "--use",
            "--url",
            &url,
        ])
        .await;
    assert_eq!(
        created_shorthand.exit_code, 0,
        "{:?}",
        created_shorthand.err
    );
    let eng_doc: Value = serde_json::from_str(&created_shorthand.out[0]).unwrap_or(Value::Null);
    assert_eq!(eng_doc["schema"]["mode"], "pinned");
    assert_eq!(eng_doc["schema"]["graph"], "coding_prof");
    assert_eq!(eng_doc["schema"]["revision"], 1);
    assert_eq!(ws.run(&["graph", "current"]).await.out, ["eng_app"]);

    let to_file = ws
        .run(&[
            "graph",
            "schema",
            "bind",
            "eng_app",
            &coding_path,
            "--url",
            &url,
        ])
        .await;
    assert_eq!(
        to_file.out,
        ["bound graph eng_app to eng_app_schema@1"],
        "{:?}",
        to_file.err
    );
    let old_names = ws
        .run(&[
            "graph",
            "ontology",
            "bind",
            "--ontology",
            "default",
            "--url",
            &url,
        ])
        .await;
    assert_eq!(old_names.exit_code, 0, "{:?}", old_names.err);
    assert!(
        old_names.out[0].starts_with("bound graph eng_app to default@"),
        "{:?}",
        old_names.out
    );
    let label = old_names.out[0].rsplit(' ').next().unwrap_or_default();
    let by_label = ws
        .run(&["graph", "schema", "bind", "eng_app", label, "--url", &url])
        .await;
    assert_eq!(by_label.out, old_names.out, "{:?}", by_label.err);

    let rebound = ws
        .run(&[
            "graph",
            "schema",
            "bind",
            "--schema",
            "cloned_def",
            "--url",
            &url,
        ])
        .await;
    assert_eq!(rebound.exit_code, 0, "{:?}", rebound.err);
    assert_eq!(rebound.out, ["bound graph eng_app to cloned_def@1"]);

    let exported = ws
        .run(&[
            "graph", "schema", "get", "--graph", "default", "--url", &url,
        ])
        .await;
    assert_eq!(exported.exit_code, 0, "{:?}", exported.err);
    assert!(
        exported.out[0].contains("node_types:") && !exported.out[0].trim_start().starts_with('{'),
        "{}",
        exported.out[0]
    );
    let exported_yaml_path = ws.dir.path().join("exported.yaml");
    std::fs::write(&exported_yaml_path, &exported.out[0]).unwrap_or_else(|e| panic!("{e}"));
    let reimported = ws
        .run(&[
            "graph",
            "schema",
            "import",
            "--graph",
            "cloned_def",
            "--file",
            &exported_yaml_path.to_string_lossy(),
            "--url",
            &url,
        ])
        .await;
    assert_eq!(reimported.exit_code, 0, "{:?}", reimported.err);
    assert!(
        reimported.out[0].contains("imported schema into cloned_def at rev 2"),
        "{:?}",
        reimported.out
    );
    let exported_json = ws
        .run(&[
            "graph", "schema", "get", "--graph", "default", "--json", "--url", &url,
        ])
        .await;
    assert_eq!(exported_json.exit_code, 0, "{:?}", exported_json.err);
    let exported_val: Value = serde_json::from_str(&exported_json.out[0]).unwrap_or(Value::Null);
    assert!(exported_val["node_types"].is_array(), "{exported_val}");

    let team_path = format!(
        "{}/../../docs/schemas/team.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let created_schema = ws
        .run(&[
            "graph", "create", "crm_app", "--schema", &team_path, "--use", "--url", &url,
        ])
        .await;
    assert_eq!(created_schema.exit_code, 0, "{:?}", created_schema.err);
    let crm_doc: Value = serde_json::from_str(&created_schema.out[0]).unwrap_or(Value::Null);
    assert_eq!(crm_doc["name"], "crm_app");
    assert_eq!(crm_doc["schema"]["mode"], "pinned");
    assert_eq!(crm_doc["schema"]["graph"], "crm_app_schema");
    assert_eq!(crm_doc["schema"]["revision"], 1);
    assert_eq!(ws.run(&["graph", "current"]).await.out, ["crm_app"]);

    let stats_human = ws.run(&["graph", "stats", "--url", &url]).await;
    assert_eq!(stats_human.exit_code, 0, "{:?}", stats_human.err);
    assert!(
        stats_human.out[0].contains("graph: crm_app (rev 0, schema: crm_app_schema@1)"),
        "{:?}",
        stats_human.out
    );
    assert_eq!(stats_human.out[1], "nodes: 0 (0 untyped)  edges: 0");

    let stats_json = ws
        .run(&["graph", "stats", "default", "--json", "--url", &url])
        .await;
    assert_eq!(stats_json.exit_code, 0, "{:?}", stats_json.err);
    let stats_val: Value = serde_json::from_str(&stats_json.out[0]).unwrap_or(Value::Null);
    assert_eq!(stats_val["graph"], "default");
    assert_eq!(stats_val["nodes"], 0);
    assert_eq!(stats_val["edges"], 0);
    assert_eq!(stats_val["untyped_nodes"], 0);

    let stats_all_json = ws
        .run(&["graph", "stats", "--all", "--json", "--url", &url])
        .await;
    assert_eq!(stats_all_json.exit_code, 0, "{:?}", stats_all_json.err);
    let all_val: Value = serde_json::from_str(&stats_all_json.out[0]).unwrap_or(Value::Null);
    let all_graphs = all_val["graphs"].as_array().cloned().unwrap_or_default();
    let all_names: Vec<&str> = all_graphs
        .iter()
        .filter_map(|g| g.get("graph").and_then(Value::as_str))
        .collect();
    assert_eq!(
        all_names,
        vec![
            "cloned_def",
            "coding_prof",
            "crm_app",
            "crm_app_schema",
            "default",
            "eng_app",
            "eng_app_schema",
            "ontology_default",
        ],
        "{all_val}"
    );
    let by_name = |name: &str| -> &Value {
        all_graphs
            .iter()
            .find(|g| g.get("graph").and_then(Value::as_str) == Some(name))
            .unwrap_or_else(|| panic!("missing graph {name} in {all_val}"))
    };
    let crm_stats = by_name("crm_app");
    assert_eq!(crm_stats["revision"], 0);
    assert_eq!(crm_stats["schema"]["mode"], "pinned");
    assert_eq!(crm_stats["ontology"], crm_stats["schema"]);
    assert_eq!(crm_stats["schema"]["graph"], "crm_app_schema");
    assert_eq!(crm_stats["schema"]["revision"], 1);
    assert_eq!(crm_stats["nodes"], 0);
    assert_eq!(crm_stats["untyped_nodes"], 0);
    assert_eq!(crm_stats["edges"], 0);

    let eng_stats = by_name("eng_app");
    assert_eq!(eng_stats["revision"], 0);
    assert_eq!(eng_stats["schema"]["mode"], "pinned");
    assert_eq!(eng_stats["schema"]["graph"], "cloned_def");
    assert_eq!(eng_stats["schema"]["revision"], 1);
    assert_eq!(eng_stats["nodes"], 0);
    assert_eq!(eng_stats["untyped_nodes"], 0);
    assert_eq!(eng_stats["edges"], 0);

    let default_stats = by_name("default");
    assert_eq!(default_stats["revision"], 0);
    assert_eq!(default_stats["schema"]["mode"], "pinned");
    assert_eq!(default_stats["schema"]["graph"], "ontology_default");
    assert_eq!(default_stats["nodes"], 0);
    assert_eq!(default_stats["untyped_nodes"], 0);
    assert_eq!(default_stats["edges"], 0);

    let cloned_stats = by_name("cloned_def");
    assert_eq!(cloned_stats["revision"], 2);
    assert_eq!(cloned_stats["schema"]["mode"], "metamodel");
    assert!(
        cloned_stats["nodes"].as_u64().is_some_and(|n| n > 0),
        "{cloned_stats}"
    );

    let coding_stats = by_name("coding_prof");
    assert_eq!(coding_stats["revision"], 1);
    assert_eq!(coding_stats["schema"]["mode"], "metamodel");
    assert!(
        coding_stats["nodes"].as_u64().is_some_and(|n| n > 0),
        "{coding_stats}"
    );

    let crm_onto_stats = by_name("crm_app_schema");
    assert_eq!(crm_onto_stats["revision"], 1);
    assert_eq!(crm_onto_stats["schema"]["mode"], "metamodel");
    assert!(
        crm_onto_stats["nodes"].as_u64().is_some_and(|n| n > 0),
        "{crm_onto_stats}"
    );

    let onto_def_stats = by_name("ontology_default");
    assert!(
        onto_def_stats["revision"].as_i64().is_some_and(|r| r >= 1),
        "{onto_def_stats}"
    );
    assert_eq!(onto_def_stats["schema"]["mode"], "metamodel");
    assert!(
        onto_def_stats["nodes"].as_u64().is_some_and(|n| n > 0),
        "{onto_def_stats}"
    );

    let stats_all_human = ws.run(&["graph", "stats", "--all", "--url", &url]).await;
    assert_eq!(stats_all_human.exit_code, 0, "{:?}", stats_all_human.err);
    assert_eq!(
        stats_all_human.out.len(),
        all_graphs.len() + 1,
        "{:?}",
        stats_all_human.out
    );
    let header_cols: Vec<&str> = stats_all_human.out[0].split_whitespace().collect();
    assert_eq!(
        header_cols,
        vec!["GRAPH", "REV", "SCHEMA", "NODES", "UNTYPED", "EDGES"]
    );
    for (idx, entry) in all_graphs.iter().enumerate() {
        let expected_schema = match entry["schema"]["mode"].as_str() {
            Some("pinned") => {
                let g = match entry["schema"]["graph"].as_str() {
                    Some("ontology_default") => "default",
                    g => g.unwrap_or("unknown"),
                };
                match entry["schema"]["revision"].as_i64() {
                    Some(rev) => format!("{g}@{rev}"),
                    None => g.to_owned(),
                }
            }
            Some(mode) => mode.to_owned(),
            None => "unset".to_owned(),
        };
        let expected_graph = match entry["graph"].as_str() {
            Some("ontology_default") => "default schema",
            g => g.unwrap_or_default(),
        };
        let expected_cols = [
            expected_graph.to_owned(),
            entry["revision"].as_i64().unwrap_or(0).to_string(),
            expected_schema,
            entry["nodes"].as_u64().unwrap_or(0).to_string(),
            entry["untyped_nodes"].as_u64().unwrap_or(0).to_string(),
            entry["edges"].as_u64().unwrap_or(0).to_string(),
        ];
        let actual_cols: Vec<&str> = stats_all_human.out[idx + 1].split_whitespace().collect();
        assert_eq!(
            actual_cols.join(" "),
            expected_cols.join(" "),
            "row {idx} mismatch"
        );
    }

    let gc_dry_json = ws
        .run(&[
            "graph",
            "gc",
            "default",
            "--dry-run",
            "--json",
            "--url",
            &url,
        ])
        .await;
    assert_eq!(gc_dry_json.exit_code, 0, "{:?}", gc_dry_json.err);
    let gc_val: Value = serde_json::from_str(&gc_dry_json.out[0]).unwrap_or(Value::Null);
    assert_eq!(gc_val["graph"], "default");
    assert_eq!(gc_val["dry_run"], true);
    assert_eq!(gc_val["orphan_turns_pruned"], 0);
    assert_eq!(gc_val["co_occurs_edges_removed"], 0);

    let gc_dry_human = ws
        .run(&["graph", "gc", "default", "--dry-run", "--url", &url])
        .await;
    assert_eq!(gc_dry_human.exit_code, 0, "{:?}", gc_dry_human.err);
    assert!(
        gc_dry_human.out.iter().any(|line| line.contains("dry-run")),
        "{:?}",
        gc_dry_human.out
    );

    live.stop().await;
}

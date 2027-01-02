use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use serde_json::Value;
use superaligned_cli::harness::HARNESS_IDS;
use superaligned_cli::harness::plan::mcp_config_path_in;
use superaligned_engine::core::compat::env_of;

struct TempHome {
    root: PathBuf,
}

impl TempHome {
    fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "sa-cli-bin-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&root).unwrap_or_else(|e| panic!("mkdir {}: {e}", root.display()));
        Self { root }
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn codex_home(&self) -> PathBuf {
        self.root.join("codex-home")
    }

    fn xdg_config_home(&self) -> PathBuf {
        self.root.join("xdg-config")
    }

    fn appdata(&self) -> PathBuf {
        self.root.join("appdata")
    }

    fn cwd(&self) -> PathBuf {
        self.root.join("cwd")
    }

    fn prepare(&self) {
        for d in [
            self.home(),
            self.codex_home(),
            self.xdg_config_home(),
            self.appdata(),
            self.cwd(),
        ] {
            fs::create_dir_all(&d).unwrap_or_else(|e| panic!("mkdir {}: {e}", d.display()));
        }
    }

    fn run_with_env(&self, bin: &str, args: &[&str], extra: &[(&str, &str)]) -> Output {
        self.prepare();
        let mut cmd = superaligned_cli::platform::command(bin);
        cmd.args(args)
            .current_dir(self.cwd())
            .env("HOME", self.home())
            .env("USERPROFILE", self.home())
            .env("CODEX_HOME", self.codex_home())
            .env("XDG_CONFIG_HOME", self.xdg_config_home())
            .env("APPDATA", self.appdata())
            .env("SUPERALIGNED_NO_PROMPT", "1")
            .env_remove("SUPERALIGNED_URL")
            .env_remove("SUPERALIGNED_TOKEN")
            .env_remove("SUPERALIGNED_GRAPH");
        for (k, v) in extra {
            cmd.env(k, v);
        }
        cmd.output()
            .unwrap_or_else(|e| panic!("spawn {bin} {args:?}: {e}"))
    }

    fn run(&self, bin: &str, args: &[&str]) -> Output {
        self.run_with_env(bin, args, &[])
    }

    fn env_map(&self) -> superaligned_engine::core::compat::Env {
        let codex = self.codex_home().to_string_lossy().into_owned();
        let xdg = self.xdg_config_home().to_string_lossy().into_owned();
        let app = self.appdata().to_string_lossy().into_owned();
        env_of([
            ("CODEX_HOME", codex.as_str()),
            ("XDG_CONFIG_HOME", xdg.as_str()),
            ("APPDATA", app.as_str()),
        ])
    }

    fn config_path(&self, harness: &str) -> PathBuf {
        PathBuf::from(mcp_config_path_in(
            harness,
            &self.home().to_string_lossy(),
            &self.env_map(),
        ))
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn stdout_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn superaligned_binary_exposes_version_and_help() {
    let t = TempHome::new("help");
    let expected_ver = format!("superaligned {}\n", env!("CARGO_PKG_VERSION"));
    let bin = env!("CARGO_BIN_EXE_superaligned");
    {
        let ver = t.run(bin, &["--version"]);
        assert!(ver.status.success(), "{bin}: {}", stderr_str(&ver));
        assert_eq!(stdout_str(&ver), expected_ver);

        let help = t.run(bin, &["--help"]);
        assert!(help.status.success(), "{bin}: {}", stderr_str(&help));
        let help_text = stdout_str(&help);
        assert!(
            help_text.contains("Usage:\n  superaligned <command> [options]"),
            "{help_text}"
        );
        assert!(help_text.contains("Set up memory on this computer or in the cloud"));
        assert!(!help_text.contains("PG18"));
        let hook_help = t.run(bin, &["hook", "--help"]);
        assert!(
            hook_help.status.success(),
            "{bin}: {}",
            stderr_str(&hook_help)
        );
        assert!(
            stdout_str(&hook_help).contains("superaligned hook <agent> <event>"),
            "{}",
            stdout_str(&hook_help)
        );
    }
}

struct StubMcpServer {
    base_url: String,
    addr: std::net::SocketAddr,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl StubMcpServer {
    fn start() -> Self {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            for incoming in listener.incoming() {
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(mut stream) = incoming else {
                    break;
                };
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                while let Ok(n) = stream.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                    if header_end.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let headers = String::from_utf8_lossy(&raw[..pos]);
                        for line in headers.lines().skip(1) {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && raw.len() >= end + content_len
                    {
                        break;
                    }
                }
                let body_bytes = header_end.map_or(&[][..], |end| &raw[end..]);
                let rpc: Value = serde_json::from_slice(body_bytes).unwrap_or(Value::Null);
                let id = rpc.get("id").cloned().unwrap_or_else(|| Value::from(1));
                let body = serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "tools": [] }
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        Self {
            base_url: format!("http://{addr}"),
            addr,
            stop,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn mcp_url(&self) -> String {
        format!("{}/mcp?tools=core", self.base_url)
    }
}

impl Drop for StubMcpServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn assert_single_superaligned_entry(harness: &str, raw: &str, expected_mcp_url: &str) {
    if harness == "goose" {
        assert!(raw.contains("extensions:\n"), "{raw}");
        assert!(raw.contains("  superaligned:\n"), "{raw}");
        assert!(raw.contains("type: streamable_http"), "{raw}");
        assert!(
            raw.contains(&format!("uri: \"{expected_mcp_url}\"")),
            "{raw}"
        );
        assert_eq!(raw.matches("  superaligned:").count(), 1, "{raw}");
        return;
    }

    if harness == "hermes" {
        assert!(raw.contains("mcp_servers:\n"), "{raw}");
        assert!(raw.contains("  superaligned:\n"), "{raw}");
        assert!(
            raw.contains(&format!("url: \"{expected_mcp_url}\"")),
            "{raw}"
        );
        assert_eq!(raw.matches("  superaligned:").count(), 1, "{raw}");
        return;
    }

    if matches!(harness, "codex" | "plasma" | "zeroclaw") {
        let doc = superaligned_engine::core::toml_json::parse(raw)
            .unwrap_or_else(|e| panic!("{harness} TOML parse: {e}\n{raw}"));
        let servers = match harness {
            "plasma" => doc["mcp"].as_object(),
            "codex" => doc["mcp_servers"].as_object(),
            _ => doc["mcp"]["servers"].as_object(),
        }
        .unwrap_or_else(|| panic!("{harness} missing MCP table in {raw}"));
        assert_eq!(servers.len(), 1, "{harness} servers: {servers:?}");
        let entry = &servers["superaligned"];
        assert_eq!(entry["url"], expected_mcp_url);
        assert!(entry.get("command").is_none(), "{entry}");
        return;
    }

    let doc: Value =
        serde_json::from_str(raw).unwrap_or_else(|e| panic!("{harness} JSON parse: {e}\n{raw}"));
    let servers = match harness {
        "opencode" | "openclaw" => doc["mcp"]["servers"]
            .as_object()
            .unwrap_or_else(|| panic!("{harness} missing mcp.servers: {raw}")),
        "zed" => doc["context_servers"]
            .as_object()
            .unwrap_or_else(|| panic!("{harness} missing context_servers: {raw}")),
        "picoclaw" => doc["tools"]["mcp"]["servers"]
            .as_object()
            .unwrap_or_else(|| panic!("{harness} missing tools.mcp.servers: {raw}")),
        "amp" => doc["amp.mcpServers"]
            .as_object()
            .unwrap_or_else(|| panic!("{harness} missing amp.mcpServers: {raw}")),
        _ => doc["mcpServers"]
            .as_object()
            .unwrap_or_else(|| panic!("{harness} missing mcpServers: {raw}")),
    };
    let expected_count = if harness == "zed" { 2 } else { 1 };
    assert_eq!(
        servers.len(),
        expected_count,
        "{harness} servers: {servers:?}"
    );
    let entry = servers
        .get("superaligned")
        .unwrap_or_else(|| panic!("{harness} missing superaligned key: {raw}"));
    assert!(entry.get("command").is_none(), "{harness}: {entry}");
    match harness {
        "claude-code" | "droid" | "omp" => {
            assert_eq!(entry["type"], "http");
            assert_eq!(entry["url"], expected_mcp_url);
        }
        "copilot-cli" => {
            assert_eq!(entry["type"], "http");
            assert_eq!(entry["url"], expected_mcp_url);
            assert_eq!(entry["tools"], serde_json::json!(["*"]));
        }
        "opencode" => {
            assert_eq!(entry["type"], "remote");
            assert_eq!(entry["url"], expected_mcp_url);
            assert_eq!(entry["oauth"], false);
        }
        "openclaw" | "openhands" => {
            assert_eq!(entry["transport"], "streamable-http");
            assert_eq!(entry["url"], expected_mcp_url);
        }
        "cline-cli" => {
            assert_eq!(entry["type"], "streamableHttp");
            assert_eq!(entry["url"], expected_mcp_url);
        }
        "roo-code" | "continue" => {
            assert_eq!(entry["type"], "streamable-http");
            assert_eq!(entry["url"], expected_mcp_url);
        }
        "qwen-code" => {
            assert_eq!(entry["httpUrl"], expected_mcp_url);
        }
        "antigravity" => {
            assert_eq!(entry["disabled"], false);
            assert_eq!(entry["serverUrl"], expected_mcp_url);
        }
        "windsurf" => {
            assert_eq!(entry["serverUrl"], expected_mcp_url);
        }
        _ => {
            assert_eq!(entry["url"], expected_mcp_url);
        }
    }
}

#[test]
fn fresh_install_idempotent_reinstall_doctor_and_uninstall_across_all_harnesses() {
    let t = TempHome::new("all20");
    let sa = env!("CARGO_BIN_EXE_superaligned");
    let token = "tok_m6_isolated_secret";
    let server = StubMcpServer::start();
    let base_url = server.base_url();
    let mcp_url = server.mcp_url();

    let openclaw = t.config_path("openclaw");
    fs::create_dir_all(openclaw.parent().unwrap_or(&openclaw)).unwrap_or_else(|e| panic!("{e}"));
    fs::write(
        &openclaw,
        r#"{"plugins":{"entries":{"superaligned":{"enabled":true}}}}"#,
    )
    .unwrap_or_else(|e| panic!("{e}"));

    assert_eq!(HARNESS_IDS.len(), 24);
    for (idx, &h) in HARNESS_IDS.iter().enumerate() {
        let extra = if idx == 0 {
            vec![("SUPERALIGNED_TOKEN", token)]
        } else {
            Vec::new()
        };
        let out = t.run_with_env(sa, &["install", h, "--url", base_url], &extra);
        assert!(out.status.success(), "{h}: {}", stderr_str(&out));
        assert!(!stdout_str(&out).contains(token));
        assert!(!stderr_str(&out).contains(token));

        let path = t.config_path(h);
        let raw = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        if h == "openclaw" {
            let doc: Value =
                serde_json::from_str(&raw).unwrap_or_else(|e| panic!("{h} JSON parse: {e}\n{raw}"));
            assert!(doc.get("mcp").is_none(), "{raw}");
            assert_eq!(
                doc["plugins"]["entries"]["superaligned"]["config"]["url"],
                base_url
            );
        } else {
            assert_single_superaligned_entry(h, &raw, &mcp_url);
            if idx == 0 {
                assert!(raw.contains(&format!("Bearer {token}")), "{raw}");
            }
        }
    }

    assert!(
        !t.home().join(".superaligned").join("harness.toml").exists(),
        "harness.toml must not be created"
    );
    let aclp_registry = t.xdg_config_home().join("aclp").join("servers.json");
    assert!(
        aclp_registry.exists(),
        "aclp servers.json should be created"
    );
    let reg_raw = fs::read_to_string(&aclp_registry).unwrap_or_default();
    assert!(reg_raw.contains("http://127.0.0.1:8788/aclp"), "{reg_raw}");

    for &h in &HARNESS_IDS {
        let r1 = t.run(sa, &["install", h, "--url", base_url]);
        assert!(r1.status.success(), "{h}: {}", stderr_str(&r1));
        let r2 = t.run(sa, &["install", h, "--url", base_url]);
        assert!(r2.status.success(), "{h}: {}", stderr_str(&r2));

        let path = t.config_path(h);
        let raw = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        if h == "openclaw" {
            let doc: Value =
                serde_json::from_str(&raw).unwrap_or_else(|e| panic!("{h} JSON parse: {e}\n{raw}"));
            assert!(doc.get("mcp").is_none(), "{raw}");
            assert_eq!(doc["plugins"]["entries"]["superaligned"]["enabled"], true);
        } else {
            assert_single_superaligned_entry(h, &raw, &mcp_url);
        }
    }

    let doc = t.run(sa, &["doctor"]);
    assert!(doc.status.success(), "{sa}: {}", stderr_str(&doc));
    let text = stdout_str(&doc);
    assert!(
        text.contains(&format!("mcp endpoint ({base_url}/mcp) [")) && text.contains("]: ok"),
        "{sa} missing ok mcp endpoint check: {text}"
    );
    for &h in &HARNESS_IDS {
        if h == "openclaw" {
            assert!(
                text.contains("aclp hook (openclaw): "),
                "{sa} missing openclaw aclp hook: {text}"
            );
        } else {
            assert!(
                text.contains(&format!("mcp server ({h}): superaligned in ")),
                "{sa} missing {h}: {text}"
            );
        }
    }

    let dry_all = t.run(sa, &["disconnect", "--all", "--dry-run"]);
    assert!(dry_all.status.success(), "{}", stderr_str(&dry_all));
    for &h in &HARNESS_IDS {
        if h == "openclaw" {
            assert!(
                stdout_str(&dry_all).contains("would remove ACLP hook for openclaw"),
                "{h}: {}",
                stdout_str(&dry_all)
            );
        } else {
            assert!(
                stdout_str(&dry_all).contains(&format!("would disconnect {h}")),
                "{h}: {}",
                stdout_str(&dry_all)
            );
        }
    }

    let off_one = t.run(sa, &["disconnect", "claude-code"]);
    assert!(off_one.status.success(), "{}", stderr_str(&off_one));
    let off_all = t.run(sa, &["disconnect", "--all"]);
    assert!(off_all.status.success(), "{}", stderr_str(&off_all));
    let reg_after = fs::read_to_string(&aclp_registry).unwrap_or_default();
    assert!(!reg_after.contains("\"superaligned\""), "{reg_after}");
    assert!(!reg_after.contains("\"bfm\""), "{reg_after}");

    let oc_mcp = t.run(
        sa,
        &["install", "openclaw", "--url", base_url, "--mcp-only"],
    );
    assert!(oc_mcp.status.success(), "{}", stderr_str(&oc_mcp));
    let oc_mcp_raw = fs::read_to_string(t.config_path("openclaw")).unwrap_or_default();
    assert_single_superaligned_entry("openclaw", &oc_mcp_raw, &mcp_url);
    let oc_off = t.run(sa, &["disconnect", "openclaw"]);
    assert!(oc_off.status.success(), "{}", stderr_str(&oc_off));

    let doc_after = t.run(sa, &["doctor"]);
    assert!(!doc_after.status.success());
    assert!(
        stderr_str(&doc_after).contains("Run: superaligned connect claude-code"),
        "{}",
        stderr_str(&doc_after)
    );
}

#[test]
fn removed_flags_are_rejected_and_unified_config_and_graph_current_work() {
    let t = TempHome::new("flags");
    let sa = env!("CARGO_BIN_EXE_superaligned");

    for bad in [
        &[
            "connect",
            "cursor",
            "--url",
            "http://127.0.0.1:8787",
            "--token",
            "x",
        ][..],
        &[
            "connect",
            "cursor",
            "--url",
            "http://127.0.0.1:8787",
            "--settings-file",
            "/tmp/h.toml",
        ],
        &["init", "--path", "/tmp/x.toml"],
        &["serve", "--bogus"],
        &["doctor", "--bogus"],
        &["graph", "list", "--json"],
        &["recall", "hello", "--token", "x"],
    ] {
        let out = t.run(sa, bad);
        assert!(!out.status.success(), "{bad:?} should fail");
        assert!(
            stderr_str(&out).contains("unknown flag:"),
            "{bad:?}: {}",
            stderr_str(&out)
        );
    }

    let cfg = t.root.join("custom.toml");
    let cfg_s = cfg.to_string_lossy().into_owned();
    let init = t.run(
        sa,
        &[
            "--config",
            &cfg_s,
            "init",
            "--database-url",
            "postgres://u@127.0.0.1:5432/superaligned",
        ],
    );
    assert!(init.status.success(), "{}", stderr_str(&init));
    assert!(cfg.exists());

    let cur_default = t.run(sa, &["graph", "current"]);
    assert!(cur_default.status.success(), "{}", stderr_str(&cur_default));
    assert_eq!(stdout_str(&cur_default), "default\n");

    let cur_env = t.run_with_env(sa, &["graph", "current"], &[("SUPERALIGNED_GRAPH", "ops")]);
    assert!(cur_env.status.success(), "{}", stderr_str(&cur_env));
    assert_eq!(stdout_str(&cur_env), "ops\n");
}

#[test]
fn legacy_bfm_and_memory_entries_are_recognized_migrated_and_foreign_collisions_preserved() {
    let t = TempHome::new("legacy");
    let sa = env!("CARGO_BIN_EXE_superaligned");
    t.prepare();

    let claude_path = t.config_path("claude-code");
    fs::write(
        &claude_path,
        serde_json::to_string_pretty(&serde_json::json!({
            "mcpServers": {
                "bfm": {"type": "stdio", "command": "/opt/bin/bfm", "args": ["mcp-bridge"]},
                "memory": {"type": "stdio", "command": "/opt/bin/memory", "args": ["mcp-bridge"]},
                "other": {"command": "/usr/bin/other", "args": ["mcp"]}
            }
        }))
        .unwrap_or_default(),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let codex_path = t.config_path("codex");
    fs::write(
        &codex_path,
        "# user comment\nmodel = \"o3\"\n\n[mcp_servers.bfm]\ncommand = \"/opt/bin/bfm\"\nargs = [\"mcp-bridge\"]\n\n[mcp_servers.memory]\ncommand = \"/opt/bin/memory\"\nargs = [\"mcp-bridge\"]\n\n[mcp_servers.other]\ncommand = \"/usr/bin/other\"\nargs = [\"serve\"]\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let cursor_path = t.config_path("cursor");
    if let Some(parent) = Path::new(&cursor_path).parent() {
        fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
    }
    fs::write(
        &cursor_path,
        serde_json::to_string_pretty(&serde_json::json!({
            "mcpServers": {
                "superaligned": {"command": "/usr/bin/foreign-sa", "args": ["serve"]},
                "bfm": {"type": "stdio", "command": "/opt/bin/bfm", "args": ["mcp-bridge"]}
            }
        }))
        .unwrap_or_default(),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let doc_before = t.run(sa, &["doctor"]);
    assert!(doc_before.status.success(), "{}", stderr_str(&doc_before));
    let out_before = stdout_str(&doc_before);
    assert!(
        out_before.contains("mcp server (claude-code):"),
        "{out_before}"
    );
    assert!(out_before.contains("bfm"), "{out_before}");
    assert!(out_before.contains("memory"), "{out_before}");
    assert!(out_before.contains("mcp server (codex):"), "{out_before}");
    assert!(
        out_before.contains("mcp server (cursor): bfm"),
        "{out_before}"
    );

    for h in ["claude-code", "codex", "cursor"] {
        let res = t.run(sa, &["install", h, "--url", "http://127.0.0.1:8787"]);
        assert!(res.status.success(), "{h}: {}", stderr_str(&res));
    }

    let claude_after: Value =
        serde_json::from_str(&fs::read_to_string(&claude_path).unwrap_or_default())
            .unwrap_or_default();
    let claude_servers = claude_after["mcpServers"]
        .as_object()
        .unwrap_or_else(|| panic!("no claude servers: {claude_after}"));
    assert_eq!(claude_servers.len(), 2, "{claude_servers:?}");
    assert!(claude_servers.contains_key("superaligned"));
    assert!(claude_servers.contains_key("other"));
    assert!(!claude_servers.contains_key("bfm"));
    assert!(!claude_servers.contains_key("memory"));

    let codex_raw_after = fs::read_to_string(&codex_path).unwrap_or_default();
    assert!(codex_raw_after.starts_with("# user comment\n"));
    let codex_after = superaligned_engine::core::toml_json::parse(&codex_raw_after)
        .unwrap_or_else(|e| panic!("{e}"));
    let codex_servers = codex_after["mcp_servers"]
        .as_object()
        .unwrap_or_else(|| panic!("no codex servers: {codex_raw_after}"));
    assert_eq!(codex_servers.len(), 2, "{codex_servers:?}");
    assert!(codex_servers.contains_key("superaligned"));
    assert!(codex_servers.contains_key("other"));
    assert!(!codex_servers.contains_key("bfm"));
    assert!(!codex_servers.contains_key("memory"));

    let cursor_after: Value =
        serde_json::from_str(&fs::read_to_string(&cursor_path).unwrap_or_default())
            .unwrap_or_default();
    let cursor_servers = cursor_after["mcpServers"]
        .as_object()
        .unwrap_or_else(|| panic!("no cursor servers: {cursor_after}"));
    assert_eq!(cursor_servers.len(), 2, "{cursor_servers:?}");
    assert_eq!(
        cursor_servers["superaligned"]["command"],
        "/usr/bin/foreign-sa"
    );
    assert!(cursor_servers.contains_key("superaligned-local"));
    assert!(!cursor_servers.contains_key("bfm"));

    for h in ["claude-code", "codex", "cursor"] {
        let off = t.run(sa, &["disconnect", h]);
        assert!(off.status.success(), "{h}: {}", stderr_str(&off));
    }

    let claude_uninst: Value =
        serde_json::from_str(&fs::read_to_string(&claude_path).unwrap_or_default())
            .unwrap_or_default();
    assert_eq!(
        claude_uninst["mcpServers"]
            .as_object()
            .map(|m| m.keys().cloned().collect::<Vec<_>>()),
        Some(vec!["other".to_owned()])
    );

    let codex_uninst = superaligned_engine::core::toml_json::parse(
        &fs::read_to_string(&codex_path).unwrap_or_default(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        codex_uninst["mcp_servers"]
            .as_object()
            .map(|m| m.keys().cloned().collect::<Vec<_>>()),
        Some(vec!["other".to_owned()])
    );

    let cursor_uninst: Value =
        serde_json::from_str(&fs::read_to_string(&cursor_path).unwrap_or_default())
            .unwrap_or_default();
    assert_eq!(
        cursor_uninst["mcpServers"]
            .as_object()
            .map(|m| m.keys().cloned().collect::<Vec<_>>()),
        Some(vec!["superaligned".to_owned()])
    );
    assert_eq!(
        cursor_uninst["mcpServers"]["superaligned"]["command"],
        "/usr/bin/foreign-sa"
    );
}

#[test]
fn native_hook_binary_reads_stdin_and_dispatches_to_aclp_server_with_zero_node() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::process::Stdio;
    use std::thread;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("{e}"));
    let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let srv = thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut buf = [0u8; 8192];
        let n = stream.read(&mut buf).unwrap_or(0);
        let raw = String::from_utf8_lossy(&buf[..n]);
        let body_in = raw.split("\r\n\r\n").nth(1).unwrap_or_default();
        let rpc: Value = serde_json::from_str(body_in).unwrap_or(Value::Null);
        let id = rpc.get("id").cloned().unwrap_or(Value::from(1));
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "context": [{"content": "Native Rust hook context."}]
            }
        })
        .to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.flush();
    });

    let t = TempHome::new("hook-bin");
    t.prepare();
    let sa = env!("CARGO_BIN_EXE_superaligned");
    let aclp_url = format!("http://{addr}/aclp");

    let connected = t.run(
        sa,
        &[
            "connect",
            "claude-code",
            "--url",
            "http://127.0.0.1:8787",
            "--aclp-url",
            &aclp_url,
        ],
    );
    assert!(connected.status.success(), "{}", stderr_str(&connected));

    let mut child = superaligned_cli::platform::command(sa)
        .args(["hook", "claude-code", "UserPromptSubmit"])
        .current_dir(t.cwd())
        .env("HOME", t.home())
        .env("USERPROFILE", t.home())
        .env("XDG_CONFIG_HOME", t.xdg_config_home())
        .env("PATH", "")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn hook: {e}"));
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(br#"{"session_id":"bin-1","prompt":"hello"}"#)
            .unwrap_or_else(|e| panic!("{e}"));
    }
    let out = child
        .wait_with_output()
        .unwrap_or_else(|e| panic!("wait hook: {e}"));
    let _ = srv.join();

    assert!(out.status.success(), "{}", stderr_str(&out));
    let parsed: Value = serde_json::from_str(&stdout_str(&out))
        .unwrap_or_else(|e| panic!("bad JSON {}: {e}", stdout_str(&out)));
    let ctx = parsed["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default();
    assert!(ctx.starts_with("<superaligned-memory>\n"), "{ctx}");
    assert!(ctx.contains("- Native Rust hook context."), "{ctx}");
    assert!(ctx.contains("recall"), "{ctx}");
    assert!(ctx.contains("remember"), "{ctx}");
    assert!(ctx.ends_with("</superaligned-memory>"), "{ctx}");
}

fn version_output(bin: &Path) -> Option<std::process::Output> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match superaligned_cli::platform::command(bin)
            .arg("--version")
            .output()
        {
            Err(e)
                if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            out => return out.ok(),
        }
    }
}

#[test]
fn running_aclp_hook_binary_can_be_replaced_in_place_and_stale_backups_cleaned() {
    use std::io::Write as _;
    use std::process::Stdio;

    let t = TempHome::new("hook-replace");
    t.prepare();
    let hook_env = aclp_hooks::HookEnv::with_paths(t.home(), t.cwd())
        .with_var(
            "XDG_CONFIG_HOME",
            t.xdg_config_home().to_string_lossy().into_owned(),
        )
        .with_var("APPDATA", t.appdata().to_string_lossy().into_owned());

    let hook_bin = Path::new(env!("CARGO_BIN_EXE_aclp-hook"));
    let cli_bin = Path::new(env!("CARGO_BIN_EXE_superaligned"));
    let stable = aclp_hooks::install_hook_binary(hook_bin, &hook_env)
        .unwrap_or_else(|e| panic!("initial hook install failed: {e}"));
    assert_eq!(stable, hook_env.hook_binary_path());

    let mut running = superaligned_cli::platform::command(&stable)
        .args(["claude-code", "UserPromptSubmit"])
        .current_dir(t.cwd())
        .env("HOME", t.home())
        .env("USERPROFILE", t.home())
        .env("XDG_CONFIG_HOME", t.xdg_config_home())
        .env("APPDATA", t.appdata())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn running aclp-hook: {e}"));

    assert!(
        running
            .try_wait()
            .unwrap_or_else(|e| panic!("try_wait: {e}"))
            .is_none(),
        "aclp-hook should stay running while stdin is open"
    );

    let swap_to_cli = aclp_hooks::install_hook_binary(cli_bin, &hook_env);
    let cli_ver = swap_to_cli.as_ref().ok().and_then(|p| version_output(p));
    let swap_back = aclp_hooks::install_hook_binary(hook_bin, &hook_env);
    let hook_ver = swap_back.as_ref().ok().and_then(|p| version_output(p));
    let still_running = running
        .try_wait()
        .unwrap_or_else(|e| panic!("try_wait after replace: {e}"))
        .is_none();

    if let Some(mut stdin) = running.stdin.take() {
        let _ = stdin.write_all(br#"{"session_id":"replace-1","prompt":"hello"}"#);
    }
    let finished = running
        .wait_with_output()
        .unwrap_or_else(|e| panic!("wait running aclp-hook: {e}"));

    assert!(
        swap_to_cli.is_ok(),
        "replace running binary with cli failed: {swap_to_cli:?}"
    );
    let cli_ver = cli_ver.unwrap_or_else(|| panic!("failed to run replaced cli binary"));
    assert!(cli_ver.status.success(), "{}", stderr_str(&cli_ver));
    assert!(
        stdout_str(&cli_ver).starts_with("superaligned "),
        "{}",
        stdout_str(&cli_ver)
    );

    assert!(
        swap_back.is_ok(),
        "replace running binary back with aclp-hook failed: {swap_back:?}"
    );
    let hook_ver = hook_ver.unwrap_or_else(|| panic!("failed to run restored aclp-hook binary"));
    assert!(hook_ver.status.success(), "{}", stderr_str(&hook_ver));
    assert!(
        stdout_str(&hook_ver).starts_with("aclp-hook "),
        "{}",
        stdout_str(&hook_ver)
    );
    assert!(
        still_running,
        "original aclp-hook process exited before stdin closed"
    );
    assert!(finished.status.success(), "{}", stderr_str(&finished));

    aclp_hooks::install_hook_binary(cli_bin, &hook_env)
        .unwrap_or_else(|e| panic!("post-exit swap failed: {e}"));
    aclp_hooks::install_hook_binary(hook_bin, &hook_env)
        .unwrap_or_else(|e| panic!("post-exit restore failed: {e}"));
    let bin_dir = stable
        .parent()
        .unwrap_or_else(|| panic!("missing hook binary parent"));
    let leftovers: Vec<_> = fs::read_dir(bin_dir)
        .unwrap_or_else(|e| panic!("{e}"))
        .filter_map(Result::ok)
        .collect();
    assert_eq!(leftovers.len(), 1, "{leftovers:?}");
    assert_eq!(leftovers[0].path(), stable);
}

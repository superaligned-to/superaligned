#![cfg(unix)]

#[path = "../src/commands/test_cloud.rs"]
mod test_cloud;
#[path = "../src/commands/test_http.rs"]
mod test_http;

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::time::Duration;

use aclp_hooks::cloud::{CloudProfile, load, now_secs, save};
use aclp_hooks::process::tokio_command;
use aclp_hooks::{
    DispatchOptions, HarnessScope, HookEnv, RunOptions, ServerAuth, ServerEntry, add_server,
    run_hook,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader, Lines};
use tokio::process::{Child, ChildStderr, ChildStdout};
use url::Url;

use test_cloud::{FakeCloud, bearer, field, form};
use test_http::Stub;

struct Home(PathBuf);

impl Home {
    fn new(tag: &str) -> Self {
        let id = uuid::Uuid::new_v4();
        let dir = std::env::temp_dir().join(format!("sa-session-{tag}-{id}"));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        Self(dir)
    }

    fn sign_in(&self, url: &str, expires_at: u64) {
        let profile = CloudProfile {
            url: url.to_owned(),
            token: "access-0".to_owned(),
            refresh_token: Some("refresh-0".to_owned()),
            expires_at: Some(expires_at),
            client_id: Some("superaligned-cli".to_owned()),
            active: true,
            ..CloudProfile::default()
        };
        save(&self.0, &profile).unwrap_or_else(|e| panic!("{e}"));
    }

    fn profile(&self) -> CloudProfile {
        load(&self.0).unwrap_or_else(|| panic!("no cloud.json"))
    }

    fn spawn(&self, args: &[&str]) -> Child {
        tokio_command(env!("CARGO_BIN_EXE_superaligned"))
            .args(args)
            .current_dir(&self.0)
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", &self.0)
            .env("DISPLAY", ":0")
            .env("SUPERALIGNED_NO_PROMPT", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap_or_else(|e| panic!("{e}"))
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn token_requests(stub: &Stub) -> Vec<Vec<(String, String)>> {
    stub.requests()
        .iter()
        .filter(|r| r.starts_with("POST /oauth/token "))
        .map(|r| form(r))
        .collect()
}

async fn next_line<R: tokio::io::AsyncRead + Unpin>(lines: &mut Lines<BufReader<R>>) -> String {
    tokio::time::timeout(Duration::from_secs(20), lines.next_line())
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
        .unwrap_or_else(|| panic!("the process printed nothing more"))
}

fn stderr_of(child: &mut Child) -> Lines<BufReader<ChildStderr>> {
    let pipe = child.stderr.take().unwrap_or_else(|| panic!("no stderr"));
    BufReader::new(pipe).lines()
}

fn stdout_of(child: &mut Child) -> Lines<BufReader<ChildStdout>> {
    let pipe = child.stdout.take().unwrap_or_else(|| panic!("no stdout"));
    BufReader::new(pipe).lines()
}

async fn sign_in_page(lines: &mut Lines<BufReader<ChildStderr>>) -> Url {
    let intro = next_line(lines).await;
    assert!(intro.starts_with("Open this URL"), "{intro}");
    Url::parse(next_line(lines).await.trim()).unwrap_or_else(|e| panic!("{e}"))
}

fn query(url: &Url, key: &str) -> String {
    field(&url.query_pairs().into_owned().collect::<Vec<_>>(), key)
}

async fn answer(callback: &str, pairs: &[(&str, &str)]) -> u16 {
    let http = aclp_hooks::http::client().unwrap_or_else(|e| panic!("{e}"));
    let url = Url::parse_with_params(callback, pairs).unwrap_or_else(|e| panic!("{e}"));
    let res = http.get(url).send().await.unwrap_or_else(|e| panic!("{e}"));
    res.status().as_u16()
}

#[tokio::test]
async fn browser_login_sends_a_pkce_request_and_stores_a_private_session() {
    let (_, stub) = FakeCloud::start().await;
    let home = Home::new("browser");
    let mut child = home.spawn(&["login", "--url", &stub.url, "--name", "Test CLI"]);
    let page = sign_in_page(&mut stderr_of(&mut child)).await;
    assert!(
        page.as_str()
            .starts_with(&format!("{}/oauth/authorize?", stub.url))
    );
    assert_eq!(query(&page, "response_type"), "code");
    assert_eq!(query(&page, "client_id"), "superaligned-cli");
    assert_eq!(query(&page, "scope"), "memory");
    assert_eq!(query(&page, "resource"), format!("{}/mcp", stub.url));
    assert_eq!(query(&page, "device_name"), "Test CLI");
    assert_eq!(query(&page, "code_challenge_method"), "S256");
    assert_eq!(query(&page, "code_challenge").len(), 43);
    let redirect = query(&page, "redirect_uri");
    let port = Url::parse(&redirect).ok().and_then(|u| u.port());
    assert_eq!(
        Some(redirect.clone()),
        port.map(|p| format!("http://127.0.0.1:{p}/callback"))
    );

    let state = query(&page, "state");
    let wrong = [
        ("code", "c"),
        ("state", "wrong"),
        ("iss", stub.url.as_str()),
    ];
    assert_eq!(answer(&redirect, &wrong).await, 400);
    assert!(load(&home.0).is_none());
    let right = [("code", "code-1"), ("state", &state), ("iss", &stub.url)];
    assert_eq!(answer(&redirect, &right).await, 200);

    let out = child
        .wait_with_output()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let shown = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{shown}");
    assert!(shown.contains("ada@example.com"), "{shown}");
    assert!(!shown.contains("access-1") && !shown.contains("refresh-1"));

    let sent = token_requests(&stub);
    assert_eq!(sent.len(), 1);
    assert_eq!(field(&sent[0], "grant_type"), "authorization_code");
    assert_eq!(field(&sent[0], "client_id"), "superaligned-cli");
    assert_eq!(field(&sent[0], "code"), "code-1");
    assert_eq!(field(&sent[0], "redirect_uri"), redirect);
    assert!(field(&sent[0], "code_verifier").len() >= 43);

    let path = home.0.join(".superaligned/cloud.json");
    let mode = std::fs::metadata(&path).map(|m| m.permissions().mode() & 0o777);
    assert_eq!(mode.ok(), Some(0o600));
    let doc: Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    assert_eq!(doc["token"], "access-1");
    assert_eq!(doc["refresh_token"], "refresh-1");
    assert_eq!(doc["client_id"], "superaligned-cli");
    assert!(doc["expires_at"].as_u64().is_some_and(|at| at > now_secs()));
}

#[tokio::test]
async fn browser_login_writes_nothing_when_the_answer_names_no_or_another_issuer() {
    let (_, stub) = FakeCloud::start().await;
    for iss in [None, Some("https://evil.example")] {
        let home = Home::new("issuer");
        let mut child = home.spawn(&["login", "--url", &stub.url]);
        let mut err = stderr_of(&mut child);
        let page = sign_in_page(&mut err).await;
        let state = query(&page, "state");
        let mut pairs = vec![("code", "code-1"), ("state", state.as_str())];
        pairs.extend(iss.map(|v| ("iss", v)));
        assert_eq!(answer(&query(&page, "redirect_uri"), &pairs).await, 400);
        assert!(!child.wait().await.is_ok_and(|s| s.success()));
        assert!(next_line(&mut err).await.contains("issuer"));
        assert!(load(&home.0).is_none());
    }
    assert!(token_requests(&stub).is_empty());
}

#[tokio::test]
async fn device_login_shows_the_page_and_the_code() {
    let (_, stub) = FakeCloud::start().await;
    let home = Home::new("device");
    let mut child = home.spawn(&["login", "--url", &stub.url, "--no-browser"]);
    let mut err = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut err).await;
    }
    assert!(child.wait().await.is_ok_and(|s| s.success()), "{err}");
    let page = format!("{}/device?user_code=WDJB-MJHT", stub.url);
    assert!(err.contains(&page), "{err}");
    assert!(err.lines().any(|l| l.trim() == "WDJB-MJHT"), "{err}");
    let profile = home.profile();
    assert_eq!(profile.token, "access-1");
    assert_eq!(profile.refresh_token.as_deref(), Some("refresh-1"));
}

#[tokio::test]
async fn login_falls_back_to_the_key_flow_without_a_device_endpoint_or_a_known_client() {
    let old = test_http::serve(|req| {
        if req.starts_with("POST /api/cli/token ") {
            return (200, json!({"token": "sa_pat_legacy"}).to_string());
        }
        (404, "{}".to_owned())
    })
    .await;
    let (no_device, no_device_stub) = FakeCloud::start().await;
    no_device.has_device.store(false, Ordering::SeqCst);
    let (unknown, unknown_stub) = FakeCloud::start().await;
    unknown.known_client.store(false, Ordering::SeqCst);

    for (stub, args) in [
        (&old, vec!["login"]),
        (&no_device_stub, vec!["login"]),
        (&unknown_stub, vec!["login", "--no-browser"]),
    ] {
        let home = Home::new("fallback");
        let mut child = home.spawn(&[args, vec!["--url", &stub.url]].concat());
        let mut err = stderr_of(&mut child);
        let page = sign_in_page(&mut err).await;
        assert_eq!(page.path(), "/cli/authorize");
        assert_eq!(query(&page, "challenge").len(), 43);
        let callback = format!("http://127.0.0.1:{}/callback", query(&page, "port"));
        let state = query(&page, "state");
        let pairs = [("code", "code-1"), ("state", state.as_str())];
        assert_eq!(answer(&callback, &pairs).await, 200);
        assert!(child.wait().await.is_ok_and(|s| s.success()));
        let profile = home.profile();
        assert_eq!(profile.token, "sa_pat_legacy");
        assert_eq!(profile.refresh_token, None);
        assert_eq!(profile.client_id, None);
    }
}

#[tokio::test]
async fn two_processes_that_refresh_at_once_send_one_request_and_share_the_token() {
    let (_, stub) = FakeCloud::start().await;
    let home = Home::new("race");
    home.sign_in(&stub.url, 1);
    let run = || home.spawn(&["status", "--json"]).wait_with_output();
    let (a, b) = tokio::join!(run(), run());
    for out in [a, b] {
        let out = out.unwrap_or_else(|e| panic!("{e}"));
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        assert_eq!(doc["server"]["healthy"], true, "{doc}");
    }
    assert_eq!(token_requests(&stub).len(), 1);
    let used: Vec<String> = stub
        .requests()
        .iter()
        .filter(|r| r.starts_with("GET /v1/health "))
        .map(|r| bearer(r))
        .collect();
    assert_eq!(used, ["access-1", "access-1"]);
    assert_eq!(home.profile().refresh_token.as_deref(), Some("refresh-1"));
}

#[tokio::test]
async fn a_running_bridge_refreshes_after_a_401_and_follows_a_new_login() {
    let (cloud, stub) = FakeCloud::start().await;
    let home = Home::new("bridge");
    home.sign_in(&stub.url, now_secs() + 3000);
    let mut child = home.spawn(&["mcp", "roo-code"]);
    let mut input = child.stdin.take().unwrap_or_else(|| panic!("no stdin"));
    let mut output = stdout_of(&mut child);
    let mut call = async |id: u64| {
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": "tools/list"});
        let _ = input.write_all(format!("{msg}\n").as_bytes()).await;
        let _ = input.flush().await;
        serde_json::from_str::<Value>(&next_line(&mut output).await).unwrap_or_default()
    };

    let first = call(1).await;
    assert!(first.get("result").is_some(), "{first}");
    assert!(token_requests(&stub).is_empty());

    cloud.accept_only("revoked-elsewhere");
    let second = call(2).await;
    assert!(second.get("result").is_some(), "{second}");
    assert_eq!(token_requests(&stub).len(), 1);

    cloud.accept_only("new-login");
    let mut profile = home.profile();
    profile.token = "new-login".to_owned();
    save(&home.0, &profile).unwrap_or_else(|e| panic!("{e}"));
    let third = call(3).await;
    assert!(third.get("result").is_some(), "{third}");
    assert_eq!(token_requests(&stub).len(), 1);

    profile.refresh_token = Some("used".to_owned());
    profile.expires_at = Some(1);
    save(&home.0, &profile).unwrap_or_else(|e| panic!("{e}"));
    let ended = call(4).await;
    let msg = ended["error"]["message"].as_str().unwrap_or_default();
    assert!(msg.contains("superaligned login"), "{ended}");
}

#[tokio::test]
async fn a_hook_on_the_cloud_origin_uses_and_refreshes_the_session() {
    let (cloud, stub) = FakeCloud::start().await;
    let home = Home::new("hook");
    home.sign_in(&stub.url, now_secs() + 3000);
    let env = HookEnv::with_paths(&home.0, &home.0);
    let entry = ServerEntry {
        name: "cloud".to_owned(),
        endpoint: format!("{}/aclp", stub.url),
        harnesses: HarnessScope::All,
        events: vec!["input.submitted".to_owned()],
        requests: vec!["input.submitted".to_owned()],
        auth: ServerAuth::None,
        on_error: None,
    };
    add_server(&env, entry).unwrap_or_else(|e| panic!("{e}"));
    for refreshes in 0..2 {
        let opts = RunOptions {
            env: Some(env.clone()),
            dispatch: DispatchOptions::default(),
        };
        let prompt = r#"{"session_id":"s","prompt":"what did we decide"}"#;
        let out = run_hook("claude-code", "UserPromptSubmit", prompt, opts).await;
        let shown = out.stdout.unwrap_or_default();
        assert!(shown.contains("memory from the cloud"), "{shown}");
        assert_eq!(token_requests(&stub).len(), refreshes);
        cloud.accept_only("revoked-elsewhere");
    }
}

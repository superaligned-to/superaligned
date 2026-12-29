#[path = "../src/commands/test_cloud.rs"]
mod test_cloud;
#[path = "../src/commands/test_http.rs"]
mod test_http;

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::time::Duration;

use aclp_hooks::cloud::{CloudProfile, load, now_secs, save};
use aclp_hooks::process::tokio_command;
use aclp_hooks::{HarnessScope, HookEnv, ServerAuth, ServerEntry, add_server};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader, Lines};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use url::Url;

use test_cloud::{FakeCloud, bearer, field, sign_in, token_requests};

struct Home(PathBuf);

impl Home {
    fn new(tag: &str) -> Self {
        let id = uuid::Uuid::new_v4();
        let dir = std::env::temp_dir().join(format!("sa-session-{tag}-{id}"));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        Self(dir)
    }

    fn sign_in(&self, url: &str, expires_at: u64) {
        sign_in(&self.0, url, "refresh-0", expires_at);
    }

    fn profile(&self) -> CloudProfile {
        load(&self.0).unwrap_or_else(|| panic!("no cloud.json"))
    }

    fn add_hook_server(&self, url: &str, event: &str) {
        let entry = ServerEntry {
            name: "cloud".to_owned(),
            endpoint: format!("{url}/aclp"),
            harnesses: HarnessScope::All,
            events: vec![event.to_owned()],
            requests: vec![event.to_owned()],
            auth: ServerAuth::None,
            on_error: None,
        };
        add_server(&HookEnv::with_paths(&self.0, &self.0), entry).unwrap_or_else(|e| panic!("{e}"));
    }

    fn spawn(&self, args: &[&str]) -> Child {
        self.spawn_bin(env!("CARGO_BIN_EXE_superaligned"), args)
    }

    async fn hook(&self, bin: &str, args: &[&str], payload: &str) -> (String, String) {
        let mut child = self.spawn_bin(bin, args);
        if let Some(mut pipe) = child.stdin.take() {
            let _ = pipe.write_all(payload.as_bytes()).await;
        }
        let out = child
            .wait_with_output()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let text = |raw: &[u8]| String::from_utf8_lossy(raw).into_owned();
        (text(&out.stdout), text(&out.stderr))
    }

    fn spawn_bin(&self, bin: &str, args: &[&str]) -> Child {
        self.command(bin, args)
            .spawn()
            .unwrap_or_else(|e| panic!("{e}"))
    }

    fn command(&self, bin: &str, args: &[&str]) -> Command {
        let system = std::env::var_os("SystemRoot").map(|dir| ("SystemRoot", dir));
        let mut cmd = tokio_command(bin);
        cmd.args(args)
            .current_dir(&self.0)
            .env_clear()
            .envs(system)
            .env("HOME", &self.0)
            .env("PATH", &self.0)
            .env("DISPLAY", ":0")
            .env("SUPERALIGNED_NO_PROMPT", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        cmd
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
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
#[cfg_attr(windows, ignore = "opens a real browser")]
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
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&path).map(|m| m.permissions().mode() & 0o777);
        assert_eq!(mode.ok(), Some(0o600));
    }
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
#[cfg_attr(windows, ignore = "opens a real browser")]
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
#[cfg_attr(windows, ignore = "opens a real browser")]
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
async fn a_bridge_started_before_the_login_uses_it_afterwards() {
    let (_, stub) = FakeCloud::start().await;
    let home = Home::new("bridge-early");
    let mut child = home.spawn(&["mcp", "roo-code", "--url", &stub.url]);
    let mut input = child.stdin.take().unwrap_or_else(|| panic!("no stdin"));
    let mut output = stdout_of(&mut child);
    let mut call = async |id: u64| {
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": "tools/list"});
        let _ = input.write_all(format!("{msg}\n").as_bytes()).await;
        let _ = input.flush().await;
        serde_json::from_str::<Value>(&next_line(&mut output).await).unwrap_or_default()
    };

    let signed_out = call(1).await;
    assert!(signed_out.get("error").is_some(), "{signed_out}");

    home.sign_in(&stub.url, now_secs() + 3000);
    let signed_in = call(2).await;
    assert!(signed_in.get("result").is_some(), "{signed_in}");
    assert!(token_requests(&stub).is_empty());
}

#[tokio::test]
async fn a_hook_uses_a_valid_token_as_it_is_and_refreshes_a_refused_one() {
    let (cloud, stub) = FakeCloud::start().await;
    let home = Home::new("hook");
    home.sign_in(&stub.url, now_secs() + 60);
    home.add_hook_server(&stub.url, "input.submitted");
    let prompt = r#"{"session_id":"s","prompt":"what did we decide"}"#;
    let args = ["claude-code", "UserPromptSubmit"];
    for refreshes in 0..2 {
        let bin = env!("CARGO_BIN_EXE_aclp-hook");
        let (shown, err) = home.hook(bin, &args, prompt).await;
        assert!(shown.contains("memory from the cloud"), "{shown}{err}");
        assert_eq!(token_requests(&stub).len(), refreshes);
        cloud.accept_only("revoked-elsewhere");
    }
    assert_eq!(home.profile().refresh_token.as_deref(), Some("refresh-1"));
}

#[tokio::test]
async fn a_hook_event_that_no_server_wants_does_not_touch_the_session() {
    let (_, stub) = FakeCloud::start().await;
    let home = Home::new("unwanted");
    home.sign_in(&stub.url, 1);
    home.add_hook_server(&stub.url, "session.ended");
    let bin = env!("CARGO_BIN_EXE_aclp-hook");
    let args = ["claude-code", "UserPromptSubmit"];
    let prompt = r#"{"session_id":"s","prompt":"what did we decide"}"#;
    let (_, err) = home.hook(bin, &args, prompt).await;
    assert!(stub.requests().is_empty(), "{err}");
    assert_eq!(home.profile().refresh_token.as_deref(), Some("refresh-0"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refresh_slower_than_the_hook_deadline_still_stores_the_new_pair() {
    let (cloud, stub) = FakeCloud::start().await;
    cloud.refresh_ms.store(3_000, Ordering::SeqCst);
    let home = Home::new("slow");
    home.sign_in(&stub.url, 1);
    home.add_hook_server(&stub.url, "session.ended");
    let bin = env!("CARGO_BIN_EXE_superaligned");
    let args = ["hook", "crush", "SessionEnd"];
    let (_, err) = home.hook(bin, &args, r#"{"session_id":"s"}"#).await;
    assert!(err.contains("timed out while refreshing"), "{err}");
    #[cfg(unix)]
    assert_eq!(home.profile().refresh_token.as_deref(), Some("refresh-0"));

    let status = home.spawn(&["status", "--json"]).wait_with_output().await;
    let out = status.unwrap_or_else(|e| panic!("{e}"));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    assert_eq!(doc["server"]["healthy"], true, "{doc}");
    assert_eq!(token_requests(&stub).len(), 1);
    assert_eq!(home.profile().refresh_token.as_deref(), Some("refresh-1"));
}

#[tokio::test]
async fn a_token_sign_in_asks_the_address_that_belongs_to_the_token() {
    for (token, host) in [
        ("sa_desktop_one", "app.superaligned.to"),
        ("sa_pat_one", "platform.superaligned.to"),
    ] {
        let proxy = test_http::serve(|_| (502, "{}".to_owned())).await;
        let home = Home::new("token-address");
        let args = [
            "use",
            "cloud",
            "--url",
            "https://app.superaligned.to",
            "--token-stdin",
        ];
        let mut child = home
            .command(env!("CARGO_BIN_EXE_superaligned"), &args)
            .env("HTTPS_PROXY", &proxy.url)
            .spawn()
            .unwrap_or_else(|e| panic!("{e}"));
        if let Some(mut pipe) = child.stdin.take() {
            let _ = pipe.write_all(token.as_bytes()).await;
        }
        let out = child
            .wait_with_output()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(!out.status.success());
        assert!(load(&home.0).is_none());
        let asked: Vec<String> = proxy
            .requests()
            .iter()
            .filter_map(|r| r.lines().next().map(str::to_owned))
            .collect();
        assert_eq!(asked, [format!("CONNECT {host}:443 HTTP/1.1")], "{token}");
    }
}

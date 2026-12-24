use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use aclp_hooks::cloud::{Bearer, CloudProfile, load, now_secs, remove, save, set_active};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::{Json, Router};
use serde_json::{Value, json};
use superaligned_worker::config::{ParseOutcome, WorkerConfig, parse_args};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

#[derive(Default)]
struct Cloud {
    accepted: Mutex<String>,
    refreshes: AtomicUsize,
    served: Mutex<Vec<String>>,
    sent: Mutex<Vec<String>>,
}

impl Cloud {
    fn accept(&self, token: &str) {
        token.clone_into(&mut self.accepted.lock().unwrap_or_else(PoisonError::into_inner));
    }

    fn served(&self) -> Vec<String> {
        std::mem::take(&mut self.served.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn sent(&self) -> Vec<String> {
        std::mem::take(&mut self.sent.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

async fn answer(State(cloud): State<Arc<Cloud>>, req: Request) -> (StatusCode, Json<Value>) {
    let header = |key: &str| {
        let val = req.headers().get(key).and_then(|v| v.to_str().ok());
        val.unwrap_or_default().to_owned()
    };
    let base = format!("http://{}", header("host"));
    let sent = header("authorization");
    let path = req.uri().path().to_owned();
    if path == "/.well-known/oauth-authorization-server" {
        let doc = json!({
            "issuer": base,
            "authorization_endpoint": format!("{base}/oauth/authorize"),
            "token_endpoint": format!("{base}/oauth/token"),
        });
        return (StatusCode::OK, Json(doc));
    }
    if path == "/oauth/token" {
        let n = cloud.refreshes.fetch_add(1, Ordering::SeqCst) + 1;
        let access = format!("refreshed-{n}");
        cloud.accept(&access);
        let doc = json!({"access_token": access, "refresh_token": "r", "expires_in": 3600});
        return (StatusCode::OK, Json(doc));
    }
    cloud
        .sent
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(sent.clone());
    let want = format!(
        "Bearer {}",
        cloud
            .accepted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    );
    if sent != want {
        let err = json!({"error": {"code": "unauthenticated", "message": "sign in"}});
        return (StatusCode::UNAUTHORIZED, Json(err));
    }
    let kind = path.rsplit('/').next().unwrap_or_default().to_owned();
    cloud
        .served
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(kind.clone());
    let doc = match kind.as_str() {
        "mcp" => json!({"jsonrpc": "2.0", "id": 1, "result": {"tools": [{"name": "search"}]}}),
        "recalls" => json!({
            "context": "", "rendered": "", "included_memories": [], "memories": [],
            "settings": {},
        }),
        _ => json!({"ok": true, "playbooks": []}),
    };
    (StatusCode::OK, Json(doc))
}

async fn cloud() -> (String, Arc<Cloud>) {
    let state = Arc::new(Cloud::default());
    let app = Router::new()
        .fallback(answer)
        .with_state(Arc::clone(&state));
    let l = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let addr = l.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(l, app).await;
    });
    (format!("http://{addr}"), state)
}

fn home() -> PathBuf {
    let id = uuid::Uuid::new_v4().simple();
    std::env::temp_dir().join(format!("superaligned-worker-cloud-{id}"))
}

fn sign_in(home: &Path, url: &str, token: &str, expires_at: u64) {
    let profile = CloudProfile {
        url: url.to_owned(),
        token: token.to_owned(),
        refresh_token: Some("r".to_owned()),
        expires_at: Some(expires_at),
        client_id: Some("superaligned-cli".to_owned()),
        active: true,
        ..CloudProfile::default()
    };
    save(home, &profile).unwrap_or_else(|e| panic!("{e}"));
}

fn config(home: &Path) -> WorkerConfig {
    let env = [("HOME".to_owned(), home.to_string_lossy().into_owned())].into();
    match parse_args(&[], &env) {
        Ok(ParseOutcome::Run(cfg)) => *cfg,
        _ => panic!("expected a worker config"),
    }
}

fn config_with_server_url(home: &Path, url: &str) -> WorkerConfig {
    let path = home.join(".superaligned/worker.toml");
    std::fs::write(path, format!("server_url = \"{url}\"\n")).unwrap_or_else(|e| panic!("{e}"));
    let cfg = config(home);
    assert_eq!(cfg.server_url, url);
    cfg
}

struct Running {
    hook: String,
    stop: oneshot::Sender<()>,
    worker: JoinHandle<Result<(), String>>,
}

impl Running {
    async fn start(cfg: WorkerConfig) -> Self {
        let l = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let hook = l
            .local_addr()
            .map(|a| format!("http://{a}/aclp/hooks/claude-code?event=UserPromptSubmit"))
            .unwrap_or_else(|e| panic!("{e}"));
        let (stop, rx) = oneshot::channel::<()>();
        let worker = tokio::spawn(superaligned_worker::serve(cfg, l, async {
            let _ = rx.await;
        }));
        Self { hook, stop, worker }
    }

    async fn prompt(&self, session: &str) {
        let http = aclp_hooks::http::client().unwrap_or_else(|e| panic!("{e}"));
        let body = json!({"session_id": session, "prompt": "what did we decide about storage?"});
        let res = http.post(&self.hook).json(&body).send().await;
        assert!(res.is_ok_and(|r| r.status().is_success()));
    }

    async fn stop(self) {
        let _ = self.stop.send(());
        let _ = tokio::time::timeout(Duration::from_secs(10), self.worker).await;
    }
}

#[tokio::test]
async fn a_worker_with_an_expired_token_refreshes_and_follows_every_new_login() {
    let (url, cloud) = cloud().await;
    let home = home();
    sign_in(&home, &url, "expired", 1);
    let cfg = config(&home);
    assert_eq!(cfg.server_url, url);
    let sdk = superaligned_worker::client(&cfg).unwrap_or_else(|e| panic!("{e}"));

    sdk.health().await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cloud.refreshes.load(Ordering::SeqCst), 1);
    assert_eq!(load(&home).map(|p| p.token).as_deref(), Some("refreshed-1"));
    assert_eq!(cloud.served(), ["health"]);

    let worker = Running::start(cfg.clone()).await;
    let prompt = async |session: &str| {
        worker.prompt(session).await;
        cloud.served()
    };

    let first = prompt("s1").await;
    assert!(first.contains(&"recalls".to_owned()), "{first:?}");

    cloud.accept("second-login");
    sign_in(&home, &url, "second-login", now_secs() + 3600);
    let second = prompt("s2").await;
    assert!(second.contains(&"recalls".to_owned()), "{second:?}");
    assert_eq!(cloud.refreshes.load(Ordering::SeqCst), 1);

    cloud.accept("revoked-elsewhere");
    let third = prompt("s3").await;
    assert!(third.contains(&"recalls".to_owned()), "{third:?}");
    assert_eq!(cloud.refreshes.load(Ordering::SeqCst), 2);

    remove(&home).unwrap_or_else(|e| panic!("{e}"));
    assert!(prompt("s4").await.is_empty());
    assert!(sdk.health().await.is_err());

    worker.stop().await;
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn a_running_worker_stops_using_the_session_while_the_profile_is_inactive() {
    let (url, cloud) = cloud().await;
    let home = home();
    cloud.accept("access");
    sign_in(&home, &url, "access", now_secs() + 3600);
    let worker = Running::start(config_with_server_url(&home, &url)).await;
    let activate = |active: bool| {
        let changed = set_active(&home, active).unwrap_or_else(|e| panic!("{e}"));
        assert!(changed.is_some_and(|p| p.active == active));
    };

    worker.prompt("s1").await;
    let first = cloud.served();
    assert!(first.contains(&"recalls".to_owned()), "{first:?}");

    activate(false);
    cloud.sent();
    worker.prompt("s2").await;
    assert!(cloud.served().is_empty());
    let sent = cloud.sent();
    assert!(!sent.is_empty() && sent.iter().all(String::is_empty));
    assert_eq!(cloud.refreshes.load(Ordering::SeqCst), 0);

    activate(true);
    worker.prompt("s3").await;
    let again = cloud.served();
    assert!(again.contains(&"recalls".to_owned()), "{again:?}");
    assert_eq!(cloud.refreshes.load(Ordering::SeqCst), 0);

    worker.stop().await;
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn a_worker_started_with_an_inactive_profile_sends_no_token_and_does_not_refresh() {
    let (url, cloud) = cloud().await;
    let home = home();
    sign_in(&home, &url, "expired", 1);
    set_active(&home, false).unwrap_or_else(|e| panic!("{e}"));
    let cfg = config_with_server_url(&home, &url);
    assert_eq!(cfg.token.token(None).await, Ok(None));
    assert_eq!(cfg.token.token(Some("expired")).await, Ok(None));
    let worker = Running::start(cfg).await;

    worker.prompt("s1").await;
    let sent = cloud.sent();
    assert!(!sent.is_empty() && sent.iter().all(String::is_empty));
    assert!(cloud.served().is_empty());
    assert_eq!(cloud.refreshes.load(Ordering::SeqCst), 0);

    worker.stop().await;
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn the_graph_tools_client_shares_the_session() {
    let (url, cloud) = cloud().await;
    let home = home();
    sign_in(&home, &url, "expired", 1);
    let bearer = config(&home).token;
    assert!(matches!(bearer, Bearer::Cloud { .. }));
    let mcp = superaligned_worker::mcp::Mcp::new(&url, bearer).unwrap_or_else(|e| panic!("{e}"));
    let tools = mcp.tools_for("default").await;
    assert!(tools.is_ok_and(|t| t.len() == 1));
    let current = mcp.token.token(None).await;
    assert_eq!(current, Ok(Some("refreshed-1".to_owned())));
    assert_eq!(cloud.refreshes.load(Ordering::SeqCst), 1);
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[tokio::test]
async fn an_agent_gets_a_lasting_token_and_runs_again_when_that_token_is_replaced() {
    use std::os::unix::fs::PermissionsExt as _;

    use superaligned_worker::buffer::Buffer;
    use superaligned_worker::config::{HarnessKind, InferenceProvider};
    use superaligned_worker::{Worker, flush};

    const AGENT: &str = r#"#!/bin/sh
cat >/dev/null
dir=$(dirname "$0")
for arg; do
  case $arg in *mcp.json) { cat "$arg"; echo; } >>"$dir/started" ;; esac
done
while [ ! -e "$dir/finish" ]; do sleep 0.02; done
echo '{"type":"user","message":{"content":[{"type":"tool_result","is_error":true,"content":"HTTP 401"}]}}'
echo '{"type":"result","subtype":"success","is_error":false,"result":"Done."}'
"#;
    let (url, cloud) = cloud().await;
    let home = home();
    cloud.accept("short");
    sign_in(&home, &url, "short", now_secs() + 600);
    let bin = home.join("claude");
    std::fs::write(&bin, AGENT).unwrap_or_else(|e| panic!("{e}"));
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))
        .unwrap_or_else(|e| panic!("{e}"));
    let mut cfg = config(&home);
    cfg.provider = InferenceProvider::Harness {
        kind: HarnessKind::ClaudeCode,
        model: None,
        bin: Some(bin.to_string_lossy().into_owned()),
    };
    let worker = Worker::new(&cfg).unwrap_or_else(|e| panic!("{e}"));
    let buf = Buffer::open(&cfg.state_dir).unwrap_or_else(|e| panic!("{e}"));
    let turn = json!({
        "id": "t1", "role": "user", "content": "We deploy on Fridays.",
        "at": "2026-11-30T10:00:00Z",
    });
    let turn = serde_json::from_value(turn).unwrap_or_else(|e| panic!("{e}"));
    buf.push("s1", turn).unwrap_or_else(|e| panic!("{e}"));
    let started = home.join("started");

    let rotate = async {
        while !std::fs::read_to_string(&started).is_ok_and(|s| s.ends_with('\n')) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let next = cfg.token.token(Some("refreshed-1")).await;
        std::fs::write(home.join("finish"), "").unwrap_or_else(|e| panic!("{e}"));
        next
    };
    let run = async { tokio::join!(flush(&worker, &buf, Duration::ZERO), rotate) };
    let rotated = tokio::time::timeout(Duration::from_secs(30), run).await;
    assert!(rotated.is_ok_and(|(_, next)| next == Ok(Some("refreshed-2".to_owned()))));
    assert_eq!(buf.pending(), 1);

    flush(&worker, &buf, Duration::ZERO).await;
    assert_eq!(buf.pending(), 0);
    let runs = std::fs::read_to_string(&started).unwrap_or_default();
    let given: Vec<&str> = runs
        .lines()
        .filter_map(|l| l.split_once("Bearer ")?.1.split('"').next())
        .collect();
    assert_eq!(given, ["refreshed-1", "refreshed-2"]);
    let _ = std::fs::remove_dir_all(&home);
}

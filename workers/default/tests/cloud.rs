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

    async fn health(&self) -> Value {
        let http = aclp_hooks::http::client().unwrap_or_else(|e| panic!("{e}"));
        let url = self.hook.split("/aclp/").next().unwrap_or_default();
        let res = http.get(format!("{url}/healthz")).send().await;
        res.unwrap_or_else(|e| panic!("{e}"))
            .json()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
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
async fn an_agent_never_sees_the_session_and_goes_on_after_a_new_login() {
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
echo '{"type":"result","subtype":"success","is_error":false,"result":"Done."}'
"#;
    let (url, cloud) = cloud().await;
    let home = home();
    cloud.accept("first");
    sign_in(&home, &url, "first", now_secs() + 3600);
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

    let agent = async {
        while !std::fs::read_to_string(&started).is_ok_and(|s| s.ends_with('\n')) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let raw = std::fs::read_to_string(&started).unwrap_or_default();
        let given: Value = serde_json::from_str(&raw).unwrap_or_default();
        let server = &given["mcpServers"]["superaligned"];
        let http = aclp_hooks::http::client().unwrap_or_else(|e| panic!("{e}"));
        let save = async || {
            let call = json!({"name": "batch", "arguments": {}});
            let res = http
                .post(server["url"].as_str().unwrap_or_default())
                .header(
                    "authorization",
                    server["headers"]["Authorization"]
                        .as_str()
                        .unwrap_or_default(),
                )
                .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": call}))
                .send()
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            let doc: Value = res.json().await.unwrap_or_default();
            assert_eq!(doc["result"]["isError"], false, "{doc}");
        };
        cloud.sent();
        save().await;
        cloud.accept("second");
        sign_in(&home, &url, "second", now_secs() + 3600);
        save().await;
        cloud.accept("ended-elsewhere");
        save().await;
        std::fs::write(home.join("finish"), "").unwrap_or_else(|e| panic!("{e}"));
        cloud.sent()
    };
    let run = async { tokio::join!(flush(&worker, &buf, Duration::ZERO), agent) };
    let (_, sent) = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        sent,
        ["first", "second", "second", "refreshed-1"].map(|t| format!("Bearer {t}"))
    );
    assert_eq!(buf.pending(), 0);
    let runs = std::fs::read_to_string(&started).unwrap_or_default();
    assert_eq!(runs.lines().count(), 1);
    for token in ["first", "second", "refreshed"] {
        assert!(!runs.contains(token), "{runs}");
    }
    let _ = std::fs::remove_dir_all(&home);
}

mod learning {
    use std::collections::VecDeque;

    use superaligned_worker::buffer::{Buffer, FAILED, MAX_TRIES, PROGRESS, Progress, SPOOL, Turn};
    use superaligned_worker::cloud::SessionError;
    use superaligned_worker::config::InferenceProvider;
    use superaligned_worker::{Worker, flush};

    use super::*;

    #[derive(Default)]
    struct Learn {
        answers: Mutex<VecDeque<(u16, Value)>>,
        seen: Mutex<Vec<(String, Value)>>,
    }

    impl Learn {
        fn answer(&self, status: u16, code: &str) {
            let doc = json!({"error": "not now", "code": code});
            self.answers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push_back((status, doc));
        }

        fn seen(&self) -> Vec<(String, Value)> {
            std::mem::take(&mut self.seen.lock().unwrap_or_else(PoisonError::into_inner))
        }
    }

    async fn take(State(state): State<Arc<Learn>>, req: Request) -> (StatusCode, Json<Value>) {
        let path = req.uri().path().to_owned();
        let raw = axum::body::to_bytes(req.into_body(), usize::MAX)
            .await
            .unwrap_or_default();
        let body: Value = serde_json::from_slice(&raw).unwrap_or_default();
        let mut seen = state.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let known = seen.iter().any(|(_, b)| b["id"] == body["id"]);
        let next = state
            .answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front();
        let (status, doc) = next.unwrap_or_else(|| {
            let status = if known { 200 } else { 202 };
            (status, json!({"id": body["id"], "status": "queued"}))
        });
        seen.push((path, body));
        (StatusCode::from_u16(status).unwrap_or_default(), Json(doc))
    }

    async fn serve_learn() -> (String, Arc<Learn>) {
        let learn = Arc::new(Learn::default());
        let app = Router::new()
            .route(
                "/mcp",
                axum::routing::post(async || Json(json!({"result": {}}))),
            )
            .fallback(take)
            .with_state(Arc::clone(&learn));
        let l = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let url = l
            .local_addr()
            .map(|a| format!("http://{a}"))
            .unwrap_or_else(|e| panic!("{e}"));
        tokio::spawn(async move {
            let _ = axum::serve(l, app).await;
        });
        (url, learn)
    }

    struct Setup {
        cfg: WorkerConfig,
        worker: Worker,
        buf: Buffer,
        learn: Arc<Learn>,
        home: PathBuf,
    }

    impl Setup {
        async fn new() -> Self {
            let (url, learn) = serve_learn().await;
            let home = home();
            sign_in(&home, &url, "access", now_secs() + 3600);
            let path = home.join(".superaligned/worker.toml");
            std::fs::write(path, "provider = \"cloud\"\n").unwrap_or_else(|e| panic!("{e}"));
            let cfg = config(&home);
            assert!(matches!(cfg.provider, InferenceProvider::Cloud { .. }));
            Self {
                worker: Worker::new(&cfg).unwrap_or_else(|e| panic!("{e}")),
                buf: open(&cfg),
                cfg,
                learn,
                home,
            }
        }

        fn push(&self, session: &str, id: &str, content: &str) {
            let turn = json!({
                "id": id, "role": "user", "content": content, "at": "2026-12-26T10:00:00Z",
                "harness": "codex", "workspace": "billing",
            });
            let turn: Turn = serde_json::from_value(turn).unwrap_or_else(|e| panic!("{e}"));
            self.buf
                .push(session, turn)
                .unwrap_or_else(|e| panic!("{e}"));
        }

        async fn flush(&self) {
            flush(&self.worker, &self.buf, Duration::ZERO).await;
        }

        async fn after(&self, secs: u64) {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(secs)).await;
            tokio::time::resume();
            self.flush().await;
        }

        fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.cfg.state_dir.join(name)).unwrap_or_default()
        }

        fn progress(&self) -> Progress {
            serde_json::from_str(&self.read(PROGRESS)).unwrap_or_else(|e| panic!("{e}"))
        }
    }

    impl Drop for Setup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    fn open(cfg: &WorkerConfig) -> Buffer {
        let cloud = superaligned_worker::cloud::Cloud::from_config(cfg);
        Buffer::open(&cfg.state_dir)
            .and_then(|buf| cloud.map(|c| buf.for_cloud(c)))
            .unwrap_or_else(|e| panic!("{e}"))
    }

    #[tokio::test]
    async fn an_accepted_session_leaves_the_computer_without_its_secrets() {
        let s = Setup::new().await;
        let secret = format!("ghp_{}", "a1B2".repeat(9));
        s.push(
            "s1",
            "t1",
            &format!("Deploys run on Fridays with {secret}."),
        );
        s.flush().await;

        let seen = s.learn.seen();
        assert_eq!(seen.len(), 1);
        let (path, body) = &seen[0];
        assert_eq!(path, "/v1/graphs/default/learn");
        assert_eq!(body["session"], "s1");
        assert_eq!(body["agent"], "codex");
        assert_eq!(body["workspace"], "billing");
        assert!(body["source"].as_str().is_some_and(|v| v.contains("s1")));
        let text = body["text"].as_str().unwrap_or_default();
        assert!(text.contains("Deploys run on Fridays"), "{text}");
        assert!(!body.to_string().contains(&secret));
        assert_eq!(s.buf.pending(), 0);
        assert!(s.progress().last_learned_at.is_some());
        assert_eq!(s.progress().last_problem, None);
    }

    #[tokio::test]
    async fn a_session_names_its_space_to_the_cloud() {
        const SPACE: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
        let s = Setup::new().await;
        for (session, space) in [("s1", Some(SPACE)), ("s2", None)] {
            let turn = json!({
                "id": "t1", "role": "user", "content": "We deploy on Fridays.",
                "at": "2026-12-26T10:00:00Z", "space": space,
                "delivered_playbook_ids": ["pb"],
                "delivered_playbook_summaries": ["Release the desktop app. ".repeat(400)],
            });
            let turn = serde_json::from_value(turn).unwrap_or_else(|e| panic!("{e}"));
            s.buf.push(session, turn).unwrap_or_else(|e| panic!("{e}"));
        }
        s.flush().await;

        let mut seen = s.learn.seen();
        seen.sort_by_key(|(_, body)| body["session"].to_string());
        assert_eq!(seen.len(), 2);
        let source = |i: usize| seen[i].1["source"].as_str().unwrap_or_default();
        assert_eq!(seen[0].1["space"], SPACE);
        assert!(
            source(0).contains(&format!("[\"space:{SPACE}\"]")),
            "{}",
            source(0)
        );
        assert_eq!(seen[1].1.get("space"), None);
        assert!(!source(1).contains("space"), "{}", source(1));
    }

    #[tokio::test]
    async fn a_restart_sends_the_same_ids_and_a_known_id_is_done() {
        let s = Setup::new().await;
        let long = "Copper pipes are used in building nine. ".repeat(900);
        s.push("s1", "t1", &long);
        s.learn.answer(202, "");
        s.learn.answer(503, "");
        s.flush().await;
        let first = s.learn.seen();
        assert_eq!(first.len(), 2);
        assert_ne!(first[0].1["id"], first[1].1["id"]);
        assert_eq!(s.buf.pending(), 1);

        let buf = open(&s.cfg);
        s.learn.answer(200, "");
        flush(&s.worker, &buf, Duration::ZERO).await;
        assert_eq!(s.learn.seen(), first);
        assert_eq!(buf.pending(), 0);
    }

    #[tokio::test]
    async fn a_retry_sends_the_same_parts_when_the_session_grew() {
        let s = Setup::new().await;
        s.push("s1", "t1", &"Copper pipes are used here. ".repeat(900));
        s.learn.answer(202, "");
        s.learn.answer(503, "");
        s.flush().await;
        let first = s.learn.seen();
        assert_eq!(first.len(), 2);
        s.push("s1", "t2", "Dropped while it waits.");
        assert_eq!(s.buf.drop_oldest(0), Ok(1));
        s.push("s1", "t3", "Said after the lost answer.");

        let buf = open(&s.cfg);
        flush(&s.worker, &buf, Duration::ZERO).await;
        assert_eq!(s.learn.seen(), first);
        assert_eq!(buf.pending(), 1);
        flush(&s.worker, &buf, Duration::ZERO).await;
        let later = s.learn.seen();
        assert_eq!((later.len(), buf.pending()), (1, 0));
        let text = later[0].1["text"].as_str().unwrap_or_default();
        assert!(text.contains("lost answer") && !text.contains("Copper"));
    }

    #[tokio::test]
    async fn a_failed_session_that_is_sent_again_keeps_its_parts() {
        let s = Setup::new().await;
        s.push("s1", "t1", &"Copper pipes are used here. ".repeat(900));
        for _ in 0..MAX_TRIES {
            s.learn.answer(202, "");
            s.learn.answer(400, "");
            s.flush().await;
        }
        let first = s.learn.seen()[..2].to_vec();
        assert_eq!(s.buf.pending(), 0);
        s.push("s1", "t2", "Said after the refusal.");
        assert_eq!(s.buf.requeue_failed().map(|r| r.turns), Ok(1));
        s.flush().await;
        assert_eq!(s.learn.seen(), first);
        s.flush().await;
        assert_eq!((s.learn.seen().len(), s.buf.pending()), (1, 0));
    }

    #[tokio::test]
    async fn an_import_says_what_was_sent_and_what_failed() {
        let s = Setup::new().await;
        let doc = s.home.join("notes.md");
        std::fs::write(&doc, "Copper pipes are used here. ".repeat(900))
            .unwrap_or_else(|e| panic!("{e}"));
        let paths = [doc.to_string_lossy().into_owned()];
        s.learn.answer(202, "");
        s.learn.answer(429, "learning_backlog");
        let stopped = superaligned_worker::import(&s.cfg, "default", &paths).await;
        assert!(stopped.is_err_and(|e| e.contains("1 of 2 part(s) sent")));

        let failed = json!({"id": "x", "status": "failed"});
        s.learn
            .answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back((200, failed));
        let failed = superaligned_worker::import(&s.cfg, "default", &paths).await;
        let settings = format!("{}/settings/inference", s.cfg.server_url);
        assert!(
            failed.is_err_and(|e| e.contains("1 of 2 part(s) failed") && e.contains(&settings))
        );
        let done = superaligned_worker::import(&s.cfg, "default", &paths).await;
        assert!(done.is_ok_and(|l| l[0].contains("2 part(s) sent to be learned")));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_stored_problem_names_the_provider_and_holds_no_agent_output() {
        use std::os::unix::fs::PermissionsExt as _;

        use superaligned_worker::config::HarnessKind;

        for (script, exit) in [
            ("cat >&2; exit 3", Some("exit status: 3")),
            (
                r#"cat >/dev/null; echo '{"type":"result","subtype":"error","is_error":true,"result":"PRIVATETEXT"}'"#,
                None,
            ),
        ] {
            let mut s = Setup::new().await;
            let bin = s.home.join("claude");
            std::fs::write(&bin, format!("#!/bin/sh\n{script}\n"))
                .unwrap_or_else(|e| panic!("{e}"));
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))
                .unwrap_or_else(|e| panic!("{e}"));
            let mut cfg = s.cfg.clone();
            cfg.token = Bearer::None;
            cfg.provider = InferenceProvider::Harness {
                kind: HarnessKind::ClaudeCode,
                model: None,
                bin: Some(bin.to_string_lossy().into_owned()),
            };
            s.worker = Worker::new(&cfg).unwrap_or_else(|e| panic!("{e}"));
            s.buf = open(&cfg);
            s.push("s1", "t1", "PRIVATETEXT");
            s.flush().await;
            let problem = s.progress().last_problem;
            let problem = problem.unwrap_or_else(|| panic!("no problem stored"));
            assert_eq!(problem.provider, "claude-code");
            assert!(
                !problem.message.contains("PRIVATETEXT"),
                "{}",
                problem.message
            );
            assert!(exit.is_none_or(|e| problem.message.contains(e)));
        }
    }

    #[tokio::test]
    async fn what_the_cloud_cannot_take_now_waits_without_using_up_tries() {
        let s = Setup::new().await;
        s.push("s1", "t1", "Deploys run on Fridays.");
        let refusals = [
            (409, "no_ai_provider"),
            (409, "no_ai_provider"),
            (409, "learning_paused"),
            (409, "learning_limit"),
            (409, "learning_problem"),
            (429, "learning_backlog"),
            (500, ""),
            (503, ""),
            (404, ""),
        ];
        for (status, code) in refusals {
            s.learn.answer(status, code);
            s.after(301).await;
            assert_eq!(s.learn.seen().len(), 1, "{status} {code}");
            s.flush().await;
            assert!(s.learn.seen().is_empty(), "{status} {code}");
            assert!(s.read(SPOOL).contains("Fridays"), "{status} {code}");
            let problem = s.progress().last_problem.map(|p| p.message);
            let own = matches!(code, "learning_limit" | "learning_problem");
            assert_eq!(problem.as_deref() == Some("not now"), own, "{code}");
        }
        assert_eq!(s.read(FAILED), "");
        assert_eq!(s.progress().last_learned_at, None);

        s.after(301).await;
        assert_eq!(s.learn.seen().len(), 1);
        assert_eq!(s.buf.pending(), 0);
        let progress = s.progress();
        assert!(progress.last_learned_at >= progress.last_problem.map(|p| p.at));
    }

    #[tokio::test]
    async fn no_text_leaves_the_computer_without_a_sign_in() {
        let s = Setup::new().await;
        s.push("s1", "t1", "Deploys run on Fridays.");
        let queued = s.read(SPOOL);
        remove(&s.home).unwrap_or_else(|e| panic!("{e}"));

        let turns = s.buf.due(Duration::ZERO);
        let res = s.worker.session("default", "s1", &turns[0].1).await;
        let Err(SessionError::Held(hold)) = res else {
            panic!("expected a hold, got {res:?}");
        };
        assert_eq!(hold.code, "signed_out");
        assert!(hold.message.contains("superaligned login"));
        s.flush().await;
        assert!(s.learn.seen().is_empty());
        assert_eq!((s.read(SPOOL), s.read(FAILED)), (queued, String::new()));

        sign_in(&s.home, &s.cfg.server_url, "again", now_secs() + 3600);
        s.flush().await;
        assert_eq!((s.learn.seen().len(), s.buf.pending()), (1, 0));
    }

    #[tokio::test]
    async fn an_ended_session_or_an_unreachable_cloud_keeps_the_turns_and_a_retry_ends_the_wait() {
        let mut s = Setup::new().await;
        s.push("s1", "t1", "Deploys run on Fridays.");
        let profile = |url: &str| CloudProfile {
            url: url.to_owned(),
            token: "refused".to_owned(),
            client_id: Some("superaligned-cli".to_owned()),
            active: true,
            ..CloudProfile::default()
        };
        save(&s.home, &profile(&s.cfg.server_url)).unwrap_or_else(|e| panic!("{e}"));
        s.learn.answer(401, "");
        s.flush().await;
        assert_eq!(s.learn.seen().len(), 1);
        let problem = s.progress().last_problem.map(|p| p.message);
        assert!(problem.is_some_and(|m| m.contains("superaligned login")));

        let live = s.worker.clone();
        save(&s.home, &profile("http://127.0.0.1:1")).unwrap_or_else(|e| panic!("{e}"));
        s.worker = Worker::new(&config(&s.home)).unwrap_or_else(|e| panic!("{e}"));
        s.after(6).await;
        let problem = s.progress().last_problem.map(|p| p.message);
        assert!(problem.is_some_and(|m| m.contains("could not be reached")));
        assert_eq!((s.buf.pending(), s.read(FAILED).as_str()), (1, ""));

        s.worker = live;
        sign_in(&s.home, &s.cfg.server_url, "again", now_secs() + 3600);
        s.buf.requeue_failed().unwrap_or_else(|e| panic!("{e}"));
        s.flush().await;
        assert_eq!(s.buf.pending(), 0);
    }

    #[tokio::test]
    async fn a_worker_that_still_runs_after_use_local_stores_and_sends_nothing() {
        let s = Setup::new().await;
        s.push("s1", "t1", "Deploys run on Fridays.");
        let queued = s.read(SPOOL);
        set_active(&s.home, false).unwrap_or_else(|e| panic!("{e}"));

        s.push("s1", "t2", "A private local note.");
        s.push("s2", "t3", "Another private local note.");
        s.buf
            .record_playbooks_with_summaries("s1", &["p1".to_owned()], &["Local steps".to_owned()])
            .unwrap_or_else(|e| panic!("{e}"));
        s.flush().await;
        assert_eq!(s.read(SPOOL), queued);
        assert!(s.learn.seen().is_empty());

        set_active(&s.home, true).unwrap_or_else(|e| panic!("{e}"));
        s.flush().await;
        let sent = s.learn.seen();
        assert_eq!((sent.len(), s.buf.pending()), (1, 0));
        let body = sent[0].1.to_string();
        assert!(body.contains("Fridays"), "{body}");
        assert!(
            !body.contains("rivate") && !body.contains("Local steps"),
            "{body}"
        );
    }

    async fn local_model(State(seen): State<Arc<Mutex<String>>>, req: Request) -> Json<Value> {
        let raw = axum::body::to_bytes(req.into_body(), usize::MAX)
            .await
            .unwrap_or_default();
        let body: Value = serde_json::from_slice(&raw).unwrap_or_default();
        if body.get("messages").is_some() {
            seen.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push_str(&body.to_string());
        }
        let tools: Vec<Value> = superaligned_worker::mcp::TOOLS
            .into_iter()
            .map(|n| json!({"name": n, "description": n, "inputSchema": {"type": "object"}}))
            .collect();
        Json(json!({
            "jsonrpc": "2.0", "id": body["id"], "result": {"tools": tools},
            "choices": [{"message": {"role": "assistant", "content": "done"}}],
        }))
    }

    #[tokio::test]
    async fn text_from_before_the_cloud_was_chosen_stays_until_a_local_model_learns_it() {
        let s = Setup::new().await;
        let old = json!({
            "session": "s1", "id": "t0", "role": "user", "content": "OLDTEXT from 0.6.31",
            "at": "2026-12-20T10:00:00Z",
        });
        std::fs::write(s.cfg.state_dir.join(SPOOL), format!("{old}\n"))
            .unwrap_or_else(|e| panic!("{e}"));
        let turn = |id: &str, content: &str| -> Turn {
            let doc =
                json!({"id": id, "role": "user", "content": content, "at": "2026-12-26T10:00:00Z"});
            serde_json::from_value(doc).unwrap_or_else(|e| panic!("{e}"))
        };
        let local = Buffer::open(&s.cfg.state_dir).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(local.pending(), 1);
        for (session, id) in [("s1", "t1"), ("s2", "t2")] {
            local
                .push(session, turn(id, "LOCALTEXT under claude-code"))
                .unwrap_or_else(|e| panic!("{e}"));
        }
        drop(local);
        let before = s.read(SPOOL);

        let buf = open(&s.cfg);
        for (session, id) in [("s1", "t3"), ("s3", "t4")] {
            buf.push(session, turn(id, "CLOUDTEXT"))
                .unwrap_or_else(|e| panic!("{e}"));
        }
        buf.record_playbooks_with_summaries("s2", &["p1".to_owned()], &["Cloud steps".to_owned()])
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(buf.drop_oldest(0), Ok(2));
        assert_eq!(s.read(SPOOL), before);

        for (session, id) in [("s1", "t5"), ("s3", "t6")] {
            buf.push(session, turn(id, "CLOUDTEXT"))
                .unwrap_or_else(|e| panic!("{e}"));
        }
        assert_eq!(buf.requeue_failed().map(|r| r.turns), Ok(0));
        flush(&s.worker, &buf, Duration::ZERO).await;
        let sent = s.learn.seen();
        assert_eq!(sent.len(), 2);
        for (_, body) in &sent {
            let text = body["text"].as_str().unwrap_or_default();
            assert!(text.contains("CLOUDTEXT"), "{text}");
            assert!(!body.to_string().contains("LOCALTEXT"));
            assert!(!body.to_string().contains("OLDTEXT"));
        }
        assert_eq!((s.read(SPOOL), s.read(FAILED)), (before, String::new()));
        for _ in 0..4 {
            flush(&s.worker, &buf, Duration::ZERO).await;
        }
        assert!(s.learn.seen().is_empty() && !buf.held());
        buf.push("s3", turn("t7", "CLOUDTEXT that still waits"))
            .unwrap_or_else(|e| panic!("{e}"));
        drop(buf);

        let seen = Arc::new(Mutex::new(String::new()));
        let app = Router::new()
            .fallback(local_model)
            .with_state(Arc::clone(&seen));
        let l = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let url = l
            .local_addr()
            .map(|a| format!("http://{a}"))
            .unwrap_or_else(|e| panic!("{e}"));
        tokio::spawn(async move {
            let _ = axum::serve(l, app).await;
        });
        let mut cfg = s.cfg.clone();
        cfg.server_url = url.clone();
        cfg.token = Bearer::None;
        cfg.provider = InferenceProvider::OpenAi {
            base_url: format!("{url}/v1"),
            model: "m1".to_owned(),
            api_key: None,
        };
        let worker = Worker::new(&cfg).unwrap_or_else(|e| panic!("{e}"));
        let buf = open(&cfg);
        assert_eq!(buf.pending(), 4);
        flush(&worker, &buf, Duration::ZERO).await;
        assert_eq!((buf.pending(), s.read(FAILED)), (0, String::new()));
        let seen = seen.lock().unwrap_or_else(PoisonError::into_inner).clone();
        for text in ["OLDTEXT", "LOCALTEXT", "still waits"] {
            assert!(seen.contains(text), "{text}");
        }
        assert!(s.learn.seen().is_empty());
    }

    #[tokio::test]
    async fn a_refused_cloud_turn_leaves_the_kept_text_of_its_session_alone() {
        let mut s = Setup::new().await;
        let local = Buffer::open(&s.cfg.state_dir).unwrap_or_else(|e| panic!("{e}"));
        let kept = json!({"id": "t0", "role": "user", "content": "LOCALTEXT", "at": "2026-12-26T09:00:00Z"});
        let kept: Turn = serde_json::from_value(kept).unwrap_or_else(|e| panic!("{e}"));
        local.push("s1", kept).unwrap_or_else(|e| panic!("{e}"));
        drop(local);
        let before = s.read(SPOOL);

        s.buf = open(&s.cfg);
        s.push("s1", "t1", "Refused text.");
        for _ in 0..MAX_TRIES {
            s.learn.answer(400, "");
            s.flush().await;
        }
        assert_eq!(s.read(SPOOL), before);
        let failed = s.read(FAILED);
        assert!(failed.contains("Refused text.") && !failed.contains("LOCALTEXT"));

        s.push("s1", "t2", "Tried once.");
        s.learn.answer(400, "");
        s.flush().await;
        assert_eq!(s.read(FAILED), failed);
        assert!(s.read(SPOOL).contains("Tried once."));
    }

    #[tokio::test]
    async fn a_queue_from_the_cloud_survives_a_run_in_local_memory() {
        let s = Setup::new().await;
        s.push("s1", "t1", "Deploys run on Fridays.");
        s.push("s2", "t2", "Billing runs on Mondays.");
        let queued = s.read(SPOOL);
        let (local_url, local) = serve_learn().await;
        let toml = |url: &str| {
            let body =
                format!("provider = \"cloud\"\nserver_url = \"{url}\"\nidle_flush_ms = 50\n");
            std::fs::write(s.home.join(".superaligned/worker.toml"), body)
                .unwrap_or_else(|e| panic!("{e}"));
            config(&s.home)
        };

        set_active(&s.home, false).unwrap_or_else(|e| panic!("{e}"));
        let cfg = toml(&local_url);
        assert!(matches!(cfg.provider, InferenceProvider::Cloud { .. }));
        let worker = Running::start(cfg.clone()).await;
        worker.prompt("s1").await;
        worker.prompt("s3").await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        let health = worker.health().await;
        assert_eq!(
            (&health["ok"], &health["provider"]),
            (&json!(true), &json!("cloud"))
        );
        assert_eq!(health["spool_turns"], 2);
        let reason = health["learning"]["off_reason"]
            .as_str()
            .unwrap_or_default();
        assert!(reason.contains("superaligned config learning"), "{health}");
        worker.stop().await;

        assert_eq!(s.read(SPOOL), queued);
        assert_eq!(s.read(FAILED), "");
        assert!(s.learn.seen().is_empty());
        let wrote = |path: &str| path.ends_with("/learn") || path.ends_with("/apply");
        assert!(!local.seen().iter().any(|(path, _)| wrote(path)));

        set_active(&s.home, true).unwrap_or_else(|e| panic!("{e}"));
        let worker = Running::start(toml(&s.cfg.server_url)).await;
        for _ in 0..100 {
            if s.read(SPOOL).is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(worker.health().await["learning"]["off_reason"], Value::Null);
        worker.stop().await;
        let sent: Vec<Value> = s
            .learn
            .seen()
            .into_iter()
            .filter(|(path, _)| path.ends_with("/learn"))
            .map(|(_, body)| body["text"].clone())
            .collect();
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert!(sent[0].to_string().contains("Fridays"));
        assert!(sent[1].to_string().contains("Mondays"));
    }

    #[tokio::test]
    async fn no_provider_names_the_settings_page_and_the_wait_grows() {
        let s = Setup::new().await;
        s.push("s1", "t1", "Deploys run on Fridays.");
        for (wait, sent) in [(0, 1), (3, 0), (3, 1), (8, 0), (3, 1), (18, 0), (3, 1)] {
            s.learn.answer(409, "no_ai_provider");
            s.after(wait).await;
            assert_eq!(s.learn.seen().len(), sent, "{wait}");
        }
        let problem = s.progress().last_problem.map(|p| p.message);
        assert!(problem.is_some_and(|m| m.contains("/settings/inference")));
    }

    #[tokio::test]
    async fn a_refused_text_goes_to_the_failed_file_after_three_tries() {
        for (status, code) in [
            (400, ""),
            (413, ""),
            (402, "graph_read_only"),
            (404, "graph_not_found"),
        ] {
            let s = Setup::new().await;
            s.push("s1", "t1", "Deploys run on Fridays.");
            for _ in 0..MAX_TRIES {
                assert_eq!(s.read(FAILED), "");
                s.learn.answer(status, code);
                s.flush().await;
            }
            assert_eq!(s.learn.seen().len(), 3, "{status}");
            assert!(s.read(FAILED).contains("Fridays"), "{status}");
            assert_eq!(s.buf.pending(), 0);
            let problem = s.progress().last_problem.map(|p| p.message);
            assert!(problem.is_some_and(|m| m.contains(&status.to_string())));

            s.buf.requeue_failed().unwrap_or_else(|e| panic!("{e}"));
            s.flush().await;
            assert_eq!(s.buf.pending(), 0);
            assert_eq!(s.read(FAILED), "");
        }
    }

    #[tokio::test]
    async fn the_oldest_turns_go_first_when_too_much_waits() {
        let s = Setup::new().await;
        for n in 0..20 {
            s.push(
                &format!("s{n:02}"),
                "t1",
                &format!("fact {n:02} {}", "x".repeat(92)),
            );
        }
        assert_eq!(s.buf.drop_oldest(2_000), Ok(0));
        assert_eq!(s.buf.drop_oldest(1_000), Ok(11));
        assert_eq!(s.buf.pending(), 9);
        let spool = s.read(SPOOL);
        assert!(!spool.contains("fact 10") && spool.contains("fact 11"));
        assert_eq!(open(&s.cfg).pending(), 9);
    }

    #[tokio::test]
    async fn a_cloud_choice_in_local_memory_starts_and_refuses_documents() {
        let home = home();
        std::fs::create_dir_all(home.join(".superaligned")).unwrap_or_else(|e| panic!("{e}"));
        let doc = home.join("notes.md");
        std::fs::write(&doc, "Deploys run on Fridays.").unwrap_or_else(|e| panic!("{e}"));
        let (url, local) = serve_learn().await;
        let env = [("HOME".to_owned(), home.to_string_lossy().into_owned())].into();
        let args = ["--provider", "cloud", "--server-url", &url].map(str::to_owned);
        let Ok(ParseOutcome::Run(cfg)) = parse_args(&args, &env) else {
            panic!("expected the worker to start");
        };
        assert!(matches!(cfg.provider, InferenceProvider::Cloud { .. }));

        let paths = [doc.to_string_lossy().into_owned()];
        let refused = superaligned_worker::import(&cfg, "default", &paths).await;
        assert!(refused.is_err_and(|e| e.contains("superaligned config learning")));
        let checked = superaligned_worker::check::probe(&cfg).await;
        assert!(checked.is_err_and(|e| e.contains("superaligned config learning")));
        assert!(local.seen().is_empty());
        let _ = std::fs::remove_dir_all(&home);
    }
}

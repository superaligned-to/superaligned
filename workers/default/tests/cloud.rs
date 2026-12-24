use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use aclp_hooks::cloud::{Bearer, CloudProfile, load, now_secs, remove, save};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::{Json, Router};
use serde_json::{Value, json};
use superaligned_worker::config::{ParseOutcome, WorkerConfig, parse_args};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[derive(Default)]
struct Cloud {
    accepted: Mutex<String>,
    refreshes: AtomicUsize,
    served: Mutex<Vec<String>>,
}

impl Cloud {
    fn accept(&self, token: &str) {
        token.clone_into(&mut self.accepted.lock().unwrap_or_else(PoisonError::into_inner));
    }

    fn served(&self) -> Vec<String> {
        std::mem::take(&mut self.served.lock().unwrap_or_else(PoisonError::into_inner))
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

    let l = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let hook = l
        .local_addr()
        .map(|a| format!("http://{a}/aclp/hooks/claude-code?event=UserPromptSubmit"))
        .unwrap_or_else(|e| panic!("{e}"));
    let (stop, rx) = oneshot::channel::<()>();
    let worker = tokio::spawn(superaligned_worker::serve(cfg.clone(), l, async {
        let _ = rx.await;
    }));
    let http = aclp_hooks::http::client().unwrap_or_else(|e| panic!("{e}"));
    let prompt = async |session: &str| {
        let body = json!({"session_id": session, "prompt": "what did we decide about storage?"});
        let res = http.post(&hook).json(&body).send().await;
        assert!(res.is_ok_and(|r| r.status().is_success()));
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

    let _ = stop.send(());
    let _ = tokio::time::timeout(Duration::from_secs(10), worker).await;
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
    let current = mcp.current_token().await;
    assert_eq!(current, Ok(Some("refreshed-1".to_owned())));
    assert_eq!(cloud.refreshes.load(Ordering::SeqCst), 1);
    let _ = std::fs::remove_dir_all(&home);
}

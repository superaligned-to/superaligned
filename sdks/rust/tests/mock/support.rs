use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Response, StatusCode};
use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::Value;
use tokio::net::TcpListener;

#[derive(Debug, Clone)]
pub(crate) struct Recorded {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) query: String,
    pub(crate) headers: HeaderMap,
    pub(crate) body: Vec<u8>,
}

impl Recorded {
    pub(crate) fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    pub(crate) fn query_pairs(&self) -> Vec<(String, String)> {
        url::form_urlencoded::parse(self.query.as_bytes())
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    delay: Duration,
}

impl Reply {
    pub(crate) fn json(status: u16, body: &Value) -> Self {
        Self {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            body: body.to_string().into_bytes(),
            delay: Duration::ZERO,
        }
    }

    pub(crate) fn raw(status: u16, body: &str) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
            delay: Duration::ZERO,
        }
    }

    pub(crate) fn error(status: u16, code: &str, message: &str) -> Self {
        Self::json(
            status,
            &serde_json::json!({"error": {"code": code, "message": message}}),
        )
    }

    pub(crate) fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub(crate) fn gzip(mut self) -> Self {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&self.body)
            .unwrap_or_else(|e| panic!("gzip: {e}"));
        self.body = enc.finish().unwrap_or_else(|e| panic!("gzip: {e}"));
        self.header("content-encoding", "gzip")
    }

    pub(crate) fn delayed(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

struct State_ {
    replies: Mutex<VecDeque<Reply>>,
    last: Mutex<Option<Reply>>,
    seen: Mutex<Vec<Recorded>>,
    dropped: AtomicBool,
}

pub(crate) struct Mock {
    pub(crate) url: String,
    state: Arc<State_>,
}

struct Guard {
    state: Arc<State_>,
    done: bool,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if !self.done {
            self.state.dropped.store(true, Ordering::SeqCst);
        }
    }
}

async fn handle(State(state): State<Arc<State_>>, req: Request) -> Response<Body> {
    let (parts, body) = req.into_parts();
    let bytes = to_bytes(body, usize::MAX).await.unwrap_or_default();
    state
        .seen
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Recorded {
            method: parts.method.to_string(),
            path: parts.uri.path().to_owned(),
            query: parts.uri.query().unwrap_or_default().to_owned(),
            headers: parts.headers,
            body: bytes.to_vec(),
        });
    let reply = {
        let mut queue = state.replies.lock().unwrap_or_else(|e| e.into_inner());
        let mut last = state.last.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(next) = queue.pop_front() {
            *last = Some(next.clone());
            Some(next)
        } else {
            last.clone()
        }
    };
    let reply = reply.unwrap_or_else(|| Reply::error(500, "internal", "no reply scripted"));
    let mut guard = Guard {
        state: Arc::clone(&state),
        done: false,
    };
    if !reply.delay.is_zero() {
        tokio::time::sleep(reply.delay).await;
    }
    guard.done = true;
    let mut res =
        Response::builder().status(StatusCode::from_u16(reply.status).unwrap_or(StatusCode::OK));
    for (k, v) in &reply.headers {
        res = res.header(k.as_str(), v.as_str());
    }
    res.body(Body::from(reply.body)).unwrap_or_default()
}

impl Mock {
    pub(crate) async fn start(replies: Vec<Reply>) -> Self {
        let state = Arc::new(State_ {
            replies: Mutex::new(replies.into()),
            last: Mutex::new(None),
            seen: Mutex::new(Vec::new()),
            dropped: AtomicBool::new(false),
        });
        let app = Router::new()
            .fallback(handle)
            .with_state(Arc::clone(&state));
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("bind: {e}"));
        let addr = listener
            .local_addr()
            .unwrap_or_else(|e| panic!("addr: {e}"));
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            url: format!("http://{addr}"),
            state,
        }
    }

    pub(crate) fn seen(&self) -> Vec<Recorded> {
        self.state
            .seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn only(&self) -> Recorded {
        let seen = self.seen();
        assert_eq!(seen.len(), 1, "expected exactly one request, saw {seen:?}");
        seen[0].clone()
    }

    pub(crate) async fn handler_was_dropped(&self) -> bool {
        for _ in 0..100 {
            if self.state.dropped.load(Ordering::SeqCst) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }
}

pub(crate) fn client(mock: &Mock) -> superaligned::Client {
    superaligned::Client::builder(&mock.url)
        .build()
        .unwrap_or_else(|e| panic!("client: {e}"))
}

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};

use super::test_http::{Stub, serve};

pub struct FakeCloud {
    pub issued: AtomicUsize,
    pub known_client: AtomicBool,
    pub has_device: AtomicBool,
    pub down: AtomicBool,
    pub answers: Mutex<VecDeque<&'static str>>,
    current: Mutex<(String, String)>,
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

fn refused(code: &str) -> (u16, String) {
    (400, json!({"error": code}).to_string())
}

pub fn form(req: &str) -> Vec<(String, String)> {
    let body = req.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect()
}

pub fn field(pairs: &[(String, String)], key: &str) -> String {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
        .unwrap_or_default()
}

pub fn bearer(req: &str) -> String {
    req.lines()
        .find_map(|l| {
            l.to_ascii_lowercase()
                .strip_prefix("authorization: bearer ")
                .map(str::to_owned)
        })
        .unwrap_or_default()
}

impl FakeCloud {
    pub async fn start() -> (Arc<Self>, Stub) {
        let cloud = Arc::new(Self {
            issued: AtomicUsize::new(0),
            known_client: AtomicBool::new(true),
            has_device: AtomicBool::new(true),
            down: AtomicBool::new(false),
            answers: Mutex::new(VecDeque::new()),
            current: Mutex::new(("access-0".to_owned(), "refresh-0".to_owned())),
        });
        let handler = Arc::clone(&cloud);
        let stub = serve(move |req| handler.answer(req)).await;
        (cloud, stub)
    }

    pub fn accept_only(&self, access: &str) {
        held(&self.current).0 = access.to_owned();
    }

    fn issue(&self) -> (u16, String) {
        let n = self.issued.fetch_add(1, Ordering::SeqCst) + 1;
        let pair = (format!("access-{n}"), format!("refresh-{n}"));
        held(&self.current).clone_from(&pair);
        let body = json!({
            "access_token": pair.0, "refresh_token": pair.1,
            "token_type": "Bearer", "expires_in": 3600, "scope": "memory",
        });
        (200, body.to_string())
    }

    fn token(&self, req: &str) -> (u16, String) {
        if self.down.load(Ordering::SeqCst) {
            return (503, "{}".to_owned());
        }
        let pairs = form(req);
        if !self.known_client.load(Ordering::SeqCst) {
            return refused("invalid_client");
        }
        if field(&pairs, "grant_type") != "refresh_token" {
            let next = held(&self.answers).pop_front();
            return next.map_or_else(|| self.issue(), refused);
        }
        if field(&pairs, "refresh_token") != held(&self.current).1 {
            return refused("invalid_grant");
        }
        std::thread::sleep(Duration::from_millis(200));
        self.issue()
    }

    fn answer(&self, req: &str) -> (u16, String) {
        let host = req
            .lines()
            .find_map(|l| l.strip_prefix("host: "))
            .unwrap_or_default();
        let base = format!("http://{host}");
        let target = req.lines().next().unwrap_or_default();
        if target.starts_with("GET /.well-known/oauth-authorization-server ") {
            let mut doc = json!({
                "issuer": base,
                "authorization_endpoint": format!("{base}/oauth/authorize"),
                "token_endpoint": format!("{base}/oauth/token"),
                "revocation_endpoint": format!("{base}/oauth/revoke"),
            });
            if self.has_device.load(Ordering::SeqCst) {
                doc["device_authorization_endpoint"] = json!(format!("{base}/oauth/device"));
            }
            return (200, doc.to_string());
        }
        if target.starts_with("POST /oauth/token ") {
            return self.token(req);
        }
        if target.starts_with("POST /oauth/device ") {
            if !self.known_client.load(Ordering::SeqCst) {
                return refused("invalid_client");
            }
            let doc = json!({
                "device_code": "device-1", "user_code": "WDJB-MJHT", "interval": 1,
                "verification_uri": format!("{base}/device"),
                "verification_uri_complete": format!("{base}/device?user_code=WDJB-MJHT"),
                "expires_in": 60,
            });
            return (200, doc.to_string());
        }
        if target.starts_with("POST /oauth/revoke ") {
            return (200, String::new());
        }
        if target.starts_with("POST /api/cli/token ") {
            return (200, json!({"token": "sa_pat_legacy"}).to_string());
        }
        if bearer(req) != held(&self.current).0 {
            let err = json!({"error": {"code": "unauthenticated", "message": "sign in"}});
            return (401, err.to_string());
        }
        if target.starts_with("GET /api/cloud/v1/me ") {
            let me = json!({"user": {"id": "u1", "email": "ada@example.com", "name": "Ada"}});
            return (200, me.to_string());
        }
        if target.starts_with("POST /mcp ") || target.starts_with("POST /aclp ") {
            let body = req.split_once("\r\n\r\n").map_or("", |(_, b)| b);
            let id = serde_json::from_str::<Value>(body).unwrap_or_default()["id"].clone();
            let result = json!({"context": [{"content": "memory from the cloud"}]});
            let doc = json!({"jsonrpc": "2.0", "id": id, "result": result});
            return (200, doc.to_string());
        }
        (200, json!({"ok": true}).to_string())
    }
}

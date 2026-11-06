use std::collections::BTreeMap;
use std::sync::Arc;

use memory_core::js_json::JsonValue;
use memory_core::pagination::{PageRequest, paginate};
use memory_server::seam::ServiceCode;
use memory_server::transport::{ParsedUrl, guard_policy_for};
use memory_server::{Backend, Call, Fail, Fut, Gate, LocalGate, McpCall, Out, Server, ServerCfg};
use memory_service::config::parse_config;
use memory_service::env_compat::Env;
use serde_json::Value;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

use crate::repo_root;

pub struct Stub;
fn s(text: &str) -> JsonValue {
    JsonValue::String(text.to_owned())
}

fn obj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

fn filters_of(url: &ParsedUrl) -> String {
    let mut pairs: Vec<(&String, &String)> = url
        .params()
        .iter()
        .filter(|(k, _)| k != "cursor" && k != "limit")
        .map(|(k, v)| (k, v))
        .collect();
    pairs.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

fn paged<T: Clone>(
    call: &Call<'_>,
    items: &[T],
    key: impl Fn(&T) -> String,
    descending: bool,
    wrap: impl Fn(&[T]) -> JsonValue,
    field: Option<&str>,
) -> Result<Out, Fail> {
    let scope = format!(
        "{}:{}:{}",
        call.access.token_id,
        call.url.pathname,
        filters_of(call.url)
    );
    let req = PageRequest {
        limit: call.url.get("limit").map(s),
        cursor: call.url.get("cursor").map(s),
    };
    let page = paginate(items, &req, &scope, key, descending, 100)
        .map_err(|err| Fail::range(err.message))?;
    let next = page.next_cursor.clone();
    let list = wrap(&page.items);
    let body = match field {
        None => list,
        Some(name) => obj(vec![
            (name, list),
            ("nextCursor", next.as_deref().map_or(JsonValue::Null, s)),
            ("total", JsonValue::Number(page.total as f64)),
            ("limit", JsonValue::Number(page.limit as f64)),
        ]),
    };
    Ok(Out::Paged {
        body,
        next_cursor: next,
        total: page.total as u64,
        limit: page.limit as u64,
    })
}

fn failure_for(id: &str) -> Option<Fail> {
    Some(match id {
        "forbidden" => Fail::service(ServiceCode::Forbidden, "not yours"),
        "missing" => Fail::service(ServiceCode::NotFound, "no such thing"),
        "bad" => Fail::service(ServiceCode::BadRequest, "that is malformed"),
        "conflict" => Fail::service(ServiceCode::Conflict, "busy"),
        "limited" => Fail::service(ServiceCode::RateLimited, "slow down"),
        "large" => Fail::service(ServiceCode::TooLarge, "too much"),
        "range" => Fail::range("limit must be an integer"),
        "boom" => Fail::other("boom"),
        _ => return None,
    })
}

impl Backend for Stub {
    fn refresh(&self) -> Fut<'_, Result<(), Fail>> {
        Box::pin(async { Ok(()) })
    }

    fn routes(&self) -> &[&str] {
        &memory_server::routes::ROUTES
    }

    fn call<'a>(&'a self, call: &'a Call<'a>) -> Fut<'a, Result<Out, Fail>> {
        Box::pin(async move {
            match call.key {
                "GET /v1/health" => Ok(Out::Json(obj(vec![("status", s("ok"))]))),
                "POST /v1/write" => Ok(Out::Json(obj(vec![("echo", call.body.clone())]))),
                "POST /v1/forget" => Ok(Out::Json(obj(vec![("forgotten", JsonValue::Bool(true))]))),
                "GET /v1/get" => {
                    let id = call.url.get("id");
                    if let Some(fail) = id.and_then(failure_for) {
                        return Err(fail);
                    }
                    Ok(Out::Json(obj(vec![("id", id.map_or(JsonValue::Null, s))])))
                }
                "GET /v1/graph" => {
                    let opts = ["namespace", "asOf"]
                        .iter()
                        .filter_map(|name| call.url.get(name).map(|v| ((*name).to_owned(), s(v))))
                        .collect();
                    Ok(Out::Json(obj(vec![("opts", JsonValue::Object(opts))])))
                }
                "GET /v1/namespaces" => {
                    let items: Vec<String> = ["alpha", "beta", "gamma"]
                        .iter()
                        .map(|n| (*n).to_owned())
                        .collect();
                    paged(
                        call,
                        &items,
                        Clone::clone,
                        false,
                        |page| JsonValue::Array(page.iter().map(|n| s(n)).collect()),
                        None,
                    )
                }
                other => Err(Fail::new(404, format!("no stub for {other}"))),
            }
        })
    }

    fn mcp<'a>(&'a self, _call: &'a McpCall<'a>) -> Fut<'a, Result<JsonValue, Fail>> {
        Box::pin(async { Err(Fail::other("no stub for mcp")) })
    }
}

pub fn fixture() -> Value {
    let path = repo_root().join("fixtures/wire/http-transport-cases.json");
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|err| panic!("{}: {err}", path.display()))
}

pub fn server_cfg(doc: &Value) -> ServerCfg {
    let origins: Vec<JsonValue> = doc["uiOrigins"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| o.as_str().map(s))
        .collect();
    let raw = obj(vec![
        ("dataDir", s("/tmp/memory-http-bridge")),
        ("uiOrigins", JsonValue::Array(origins)),
    ]);
    let cfg = parse_config(&raw, &Env::new(), "/home/test").unwrap_or_else(|err| panic!("{err:?}"));
    ServerCfg {
        policy: guard_policy_for(&cfg),
        ui_origins: cfg.ui_origins.clone(),
        ui_dir: None,
    }
}

#[must_use]
pub fn local_gate() -> LocalGate {
    LocalGate::new(vec!["team".to_owned()], "team".to_owned())
}

pub struct Live {
    pub port: u16,
    task: JoinHandle<()>,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub async fn boot<G: Gate>(
    gate: G,
    backend: Arc<dyn Backend<G::Principal>>,
    cfg: ServerCfg,
) -> Live {
    let server = Server::new(gate, backend, cfg).unwrap_or_else(|err| panic!("{err}"));
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    let port = listener
        .local_addr()
        .unwrap_or_else(|err| panic!("{err}"))
        .port();
    let task = tokio::spawn(memory_server::serve(
        listener,
        Arc::new(server),
        std::future::pending(),
    ));
    Live { port, task }
}

fn body_text(spec: &Value) -> String {
    match spec {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => format!(
            "{}{}{}",
            other["prefix"].as_str().unwrap_or_default(),
            other["fill"]
                .as_str()
                .unwrap_or_default()
                .repeat(other["count"].as_u64().unwrap_or(0) as usize),
            other["suffix"].as_str().unwrap_or_default(),
        ),
    }
}

pub fn wire(spec: &Value, host: &str) -> Vec<u8> {
    let port = host.rsplit(':').next().unwrap_or_default();
    let sub = |text: &str| text.replace("{host}", host).replace("{port}", port);
    let version = spec["version"].as_str().unwrap_or("1.1");
    let body = body_text(&spec["body"]);
    let mut out = format!(
        "{} {} HTTP/{version}\r\n",
        spec["method"].as_str().unwrap_or_default(),
        sub(spec["target"].as_str().unwrap_or_default())
    );
    for pair in spec["headers"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "{}: {}\r\n",
            pair[0].as_str().unwrap_or_default(),
            sub(pair[1].as_str().unwrap_or_default())
        ));
    }
    out.push_str("Connection: close\r\n");
    if !spec["body"].is_null() {
        out.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    out.push_str("\r\n");
    out.push_str(&body);
    out.into_bytes()
}

pub async fn exchange(port: u16, payload: Vec<u8>) -> Vec<u8> {
    let stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    let (mut rd, mut wr) = stream.into_split();
    let writer = tokio::spawn(async move {
        let _ = wr.write_all(&payload).await;
        wr
    });
    let mut buf = Vec::new();
    let _ = rd.read_to_end(&mut buf).await;
    drop(writer);
    buf
}

fn dechunk(mut rest: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(eol) = rest.windows(2).position(|w| w == b"\r\n") else {
            return out;
        };
        let size =
            usize::from_str_radix(std::str::from_utf8(&rest[..eol]).unwrap_or("0").trim(), 16)
                .unwrap_or(0);
        if size == 0 {
            return out;
        }
        out.extend_from_slice(&rest[eol + 2..eol + 2 + size]);
        rest = &rest[eol + 2 + size + 2..];
    }
}

pub struct Parsed {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

pub fn parse(raw: &[u8], host: &str) -> Parsed {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or_else(|| panic!("no response head in {:?}", String::from_utf8_lossy(raw)));
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let mut headers = BTreeMap::new();
    for line in lines {
        let Some((name, val)) = line.split_once(':') else {
            continue;
        };
        let name = name.to_lowercase();
        if matches!(name.as_str(), "date" | "connection" | "keep-alive") {
            continue;
        }
        headers.insert(name, val.trim().replace(host, "{host}"));
    }
    let mut body = raw[split + 4..].to_vec();
    if headers.get("transfer-encoding").map(String::as_str) == Some("chunked") {
        body = dechunk(&body);
        headers.remove("transfer-encoding");
    }
    Parsed {
        status,
        headers,
        body: String::from_utf8_lossy(&body).replace(host, "{host}"),
    }
}

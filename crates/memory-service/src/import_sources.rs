use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use memory_core::js_json::JsonValue;
use memory_core::js_text::js_trim;
use serde::{Deserialize, Serialize};
use url::{Host, Url};

pub const IMPORT_SOURCE_KINDS: [&str; 3] = ["text", "path", "url"];
pub const IMPORT_BODY_CAP: usize = 1_000_000;
const FETCH_TIMEOUT_MS: u64 = 30_000;
const FETCH_DEADLINE_MS: u64 = 4 * FETCH_TIMEOUT_MS;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImportSourceKind {
    Text,
    Path,
    Url,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportSource {
    pub kind: ImportSourceKind,
    pub val: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportSourceCode {
    BadRequest,
    TooLarge,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportSourceError {
    pub code: ImportSourceCode,
    pub msg: String,
}

impl std::fmt::Display for ImportSourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for ImportSourceError {}

fn bad(msg: &str) -> ImportSourceError {
    ImportSourceError {
        code: ImportSourceCode::BadRequest,
        msg: msg.to_owned(),
    }
}

fn too_large(msg: &str) -> ImportSourceError {
    ImportSourceError {
        code: ImportSourceCode::TooLarge,
        msg: msg.to_owned(),
    }
}

const OUTSIDE_ROOT: &str = "import path must be a file under the import root";
const NOT_READABLE: &str = "import path is not a readable file";
const NOT_PUBLIC: &str = "url host must resolve to a public address";
const NO_RESOLVE: &str = "url host did not resolve";

pub fn parse_import_source(body: &JsonValue) -> Result<ImportSource, ImportSourceError> {
    let Some(src) = body.get("source") else {
        return match body.get("text") {
            Some(JsonValue::String(t)) if !js_trim(t).is_empty() => Ok(ImportSource {
                kind: ImportSourceKind::Text,
                val: t.clone(),
            }),
            _ => Err(bad("text must be a non-empty string")),
        };
    };
    if !matches!(src, JsonValue::Object(_) | JsonValue::Array(_)) {
        return Err(bad("source must be an object with kind and value"));
    }
    let kind = match src.get("kind").and_then(JsonValue::as_str) {
        Some("text") => ImportSourceKind::Text,
        Some("path") => ImportSourceKind::Path,
        Some("url") => ImportSourceKind::Url,
        _ => {
            return Err(bad(&format!(
                "source.kind must be one of {}",
                IMPORT_SOURCE_KINDS.join(", ")
            )));
        }
    };
    match src.get("value") {
        Some(JsonValue::String(v)) if !js_trim(v).is_empty() => Ok(ImportSource {
            kind,
            val: v.clone(),
        }),
        _ => Err(bad("source.value must be a non-empty string")),
    }
}

pub fn import_root_for(data_dir: &Path) -> PathBuf {
    data_dir
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join("imports")
}

pub fn within(target: &Path, dir: &Path) -> bool {
    target.strip_prefix(dir).is_ok()
}

fn join_normalized(root: &Path, val: &str) -> PathBuf {
    let mut out: Vec<Component> = Vec::new();
    let joined = root.join(val);
    for c in joined.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => match out.last() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(c),
            },
            _ => out.push(c),
        }
    }
    out.iter().collect()
}

async fn real_of(p: &Path) -> Option<PathBuf> {
    tokio::fs::canonicalize(p).await.ok()
}

pub async fn read_path_source(val: &str, data_dir: &Path) -> Result<String, ImportSourceError> {
    let root = import_root_for(data_dir);
    let Some(real_root) = real_of(&root).await else {
        return Err(bad(OUTSIDE_ROOT));
    };
    let cand = if Path::new(val).is_absolute() {
        PathBuf::from(val)
    } else {
        join_normalized(&root, val)
    };
    let Some(real) = real_of(&cand).await else {
        return Err(bad(NOT_READABLE));
    };
    if !within(&real, &real_root) {
        return Err(bad(OUTSIDE_ROOT));
    }
    let meta = tokio::fs::metadata(&real)
        .await
        .map_err(|_| bad(NOT_READABLE))?;
    if !meta.is_file() {
        return Err(bad(NOT_READABLE));
    }
    if meta.len() > IMPORT_BODY_CAP as u64 {
        return Err(too_large("import file is too large"));
    }
    let buf = tokio::fs::read(&real)
        .await
        .map_err(|_| bad(NOT_READABLE))?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn private_v4(a: Ipv4Addr) -> bool {
    const NETS: [(u32, u32); 10] = [
        (0x0000_0000, 8),
        (0x0a00_0000, 8),
        (0x6440_0000, 10),
        (0x7f00_0000, 8),
        (0xa9fe_0000, 16),
        (0xac10_0000, 12),
        (0xc000_0000, 24),
        (0xc0a8_0000, 16),
        (0xc612_0000, 15),
        (0xe000_0000, 3),
    ];
    let n = u32::from(a);
    NETS.iter()
        .any(|(net, bits)| (n >> (32 - bits)) == (net >> (32 - bits)))
}

fn private_v6(a: Ipv6Addr) -> bool {
    if let Some(v4) = a.to_ipv4_mapped() {
        return private_v4(v4);
    }
    let n = u128::from(a);
    let top = |net: u128, bits: u32| (n >> (128 - bits)) == (net >> (128 - bits));
    n == 0
        || n == 1
        || top(0x0064_ff9b_0000_0000_0000_0000_0000_0000, 96)
        || top(0xfc00_0000_0000_0000_0000_0000_0000_0000, 7)
        || top(0xfe80_0000_0000_0000_0000_0000_0000_0000, 10)
        || top(0xff00_0000_0000_0000_0000_0000_0000_0000, 8)
}

pub fn is_public_address(addr: &str) -> bool {
    match addr.parse::<IpAddr>() {
        Ok(IpAddr::V4(a)) => !private_v4(a),
        Ok(IpAddr::V6(a)) => !private_v6(a),
        Err(_) => false,
    }
}

pub type AllowFn = Arc<dyn Fn(&str) -> bool + Send + Sync>;

pub type ResolveFuture = Pin<Box<dyn Future<Output = Result<Vec<String>, String>> + Send>>;

#[derive(Default)]
pub struct UrlFetchOptions {
    pub resolve: Option<Arc<dyn Fn(String) -> ResolveFuture + Send + Sync>>,
    pub allow: Option<AllowFn>,
    pub cap: Option<usize>,
    pub deadline_ms: Option<u64>,
}

async fn default_resolve(host: String) -> Result<Vec<String>, String> {
    let addrs = tokio::net::lookup_host((host.as_str(), 0))
        .await
        .map_err(|e| e.to_string())?;
    Ok(addrs.map(|a| a.ip().to_string()).collect())
}

async fn resolve_host(url: &Url, opts: &UrlFetchOptions) -> Result<IpAddr, ImportSourceError> {
    let addrs: Vec<String> = match url.host() {
        Some(Host::Ipv4(a)) => vec![a.to_string()],
        Some(Host::Ipv6(a)) => vec![a.to_string()],
        Some(Host::Domain(d)) => {
            let res = match &opts.resolve {
                Some(f) => f(d.to_owned()).await,
                None => default_resolve(d.to_owned()).await,
            };
            res.map_err(|_| bad(NO_RESOLVE))?
        }
        None => return Err(bad(NO_RESOLVE)),
    };
    let Some(first) = addrs.first() else {
        return Err(bad(NO_RESOLVE));
    };
    let allowed = opts.allow.as_ref().is_some_and(|f| f(first));
    if !allowed && !addrs.iter().all(|a| is_public_address(a)) {
        return Err(bad(NOT_PUBLIC));
    }
    first.parse::<IpAddr>().map_err(|_| bad(NOT_PUBLIC))
}

fn fetch_failure(err: &reqwest::Error) -> ImportSourceError {
    if err.is_timeout() {
        bad("url fetch timed out")
    } else {
        bad("url could not be fetched")
    }
}

pub async fn fetch_url_source(
    val: &str,
    opts: &UrlFetchOptions,
) -> Result<String, ImportSourceError> {
    let url = Url::parse(val).map_err(|_| bad("url is not valid"))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(bad("url scheme must be http or https"));
    }
    if !url.username().is_empty() || url.password().is_some_and(|p| !p.is_empty()) {
        return Err(bad("url must not carry credentials"));
    }
    let addr = resolve_host(&url, opts).await?;
    let cap = opts.cap.unwrap_or(IMPORT_BODY_CAP);
    let port = url.port_or_known_default().unwrap_or(80);
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(
            opts.deadline_ms.unwrap_or(FETCH_DEADLINE_MS),
        ))
        .read_timeout(Duration::from_millis(FETCH_TIMEOUT_MS));
    if let Some(Host::Domain(d)) = url.host() {
        builder = builder.resolve(d, SocketAddr::new(addr, port));
    }
    let client = builder
        .build()
        .map_err(|_| bad("url could not be fetched"))?;
    let mut res = client
        .get(url.as_str())
        .header("accept", "text/*, application/json, */*;q=0.1")
        .send()
        .await
        .map_err(|e| fetch_failure(&e))?;
    let status = res.status().as_u16();
    if (300..400).contains(&status) {
        return Err(bad("url redirects are not followed"));
    }
    if !(200..300).contains(&status) {
        return Err(bad(&format!("url fetch failed with HTTP {status}")));
    }
    if res.content_length().is_some_and(|n| n > cap as u64) {
        return Err(too_large("fetched document is too large"));
    }
    let mut buf: Vec<u8> = Vec::new();
    while let Some(part) = res.chunk().await.map_err(|e| fetch_failure(&e))? {
        if buf.len() + part.len() > cap {
            return Err(too_large("fetched document is too large"));
        }
        buf.extend_from_slice(&part);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

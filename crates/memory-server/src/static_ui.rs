use std::path::{Path, PathBuf};

use memory_core::js_json::JsonValue;

use crate::log;
use crate::reply::Reply;

const HTML: &str = "text/html; charset=utf-8";
const IMMUTABLE: &str = "public, max-age=31536000, immutable";
const NO_CACHE: &str = "no-cache";

const HARDENING: [(&str, &str); 3] = [
    ("content-security-policy", "frame-ancestors 'none'"),
    ("x-frame-options", "DENY"),
    ("x-content-type-options", "nosniff"),
];

fn type_of(ext: &str) -> Option<&'static str> {
    Some(match ext {
        ".html" => HTML,
        ".js" => "text/javascript; charset=utf-8",
        ".css" => "text/css; charset=utf-8",
        ".svg" => "image/svg+xml",
        ".png" => "image/png",
        ".ico" => "image/x-icon",
        ".webmanifest" => "application/manifest+json",
        ".woff2" => "font/woff2",
        ".json" => "application/json",
        ".txt" => "text/plain; charset=utf-8",
        _ => return None,
    })
}

#[derive(Clone, Debug)]
pub struct StaticUi {
    root: PathBuf,
}

struct Pick {
    file: PathBuf,
    kind: &'static str,
    cache: &'static str,
}

pub enum Served {
    Reply(Reply),
    Abort,
}

fn decode_uri_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'%' {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        let hex = bytes.get(i + 1..i + 3)?;
        if !hex.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        let hex = std::str::from_utf8(hex).ok()?;
        out.push(u8::from_str_radix(hex, 16).ok()?);
        i += 3;
    }
    String::from_utf8(out).ok()
}

fn segments_of(raw: &str) -> Option<Vec<String>> {
    let target = raw.split('?').next().unwrap_or("");
    let decoded = decode_uri_component(target)?;
    let parts: Vec<String> = decoded.split('/').skip(1).map(str::to_owned).collect();
    if parts.iter().any(|p| p.starts_with('.')) {
        return None;
    }
    Some(parts)
}

fn extname(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if i > 0 => &name[i..],
        _ => "",
    }
}

fn pick(root: &Path, parts: &[String]) -> Option<Pick> {
    let index = || Pick {
        file: root.join("index.html"),
        kind: HTML,
        cache: NO_CACHE,
    };
    let last = parts.last().map_or("", String::as_str);
    if parts.len() == 1 && last.is_empty() {
        return Some(index());
    }
    let kind = type_of(extname(last));
    if parts.first().map(String::as_str) == Some("assets") {
        if parts.len() != 2 {
            return None;
        }
        return Some(Pick {
            file: root.join("assets").join(last),
            kind: kind?,
            cache: IMMUTABLE,
        });
    }
    if extname(last).is_empty() {
        return Some(index());
    }
    if parts.len() != 1 {
        return None;
    }
    Some(Pick {
        file: root.join(last),
        kind: kind?,
        cache: NO_CACHE,
    })
}

async fn real_file(root: &Path, file: &Path) -> Option<(PathBuf, u64)> {
    let real = tokio::fs::canonicalize(file).await.ok()?;
    if real == root || real.strip_prefix(root).is_err() {
        return None;
    }
    let meta = tokio::fs::metadata(&real).await.ok()?;
    meta.is_file().then_some((real, meta.len()))
}

#[must_use]
pub fn not_found() -> Reply {
    let body = JsonValue::Object(vec![(
        "error".to_owned(),
        JsonValue::String("not found".to_owned()),
    )])
    .to_json_string()
    .into_bytes();
    let mut headers: Vec<(String, String)> = HARDENING
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    headers.push(("content-type".to_owned(), "application/json".to_owned()));
    headers.push(("content-length".to_owned(), body.len().to_string()));
    Reply {
        status: 404,
        headers,
        body,
    }
}

impl StaticUi {
    pub fn new(dir: &Path) -> std::io::Result<Self> {
        Ok(Self {
            root: std::fs::canonicalize(dir)?,
        })
    }

    pub async fn serve(&self, target: &str, head: bool) -> Served {
        let Some(chosen) = segments_of(target).and_then(|p| pick(&self.root, &p)) else {
            return Served::Reply(not_found());
        };
        let Some((real, size)) = real_file(&self.root, &chosen.file).await else {
            return Served::Reply(not_found());
        };
        let body = if head {
            Vec::new()
        } else {
            match tokio::fs::read(&real).await {
                Ok(b) => b,
                Err(err) => {
                    log::warn(
                        "static read failed",
                        &[
                            (
                                "file",
                                JsonValue::String(real.to_string_lossy().into_owned()),
                            ),
                            ("error", JsonValue::String(err.to_string())),
                        ],
                    );
                    return Served::Abort;
                }
            }
        };
        let mut headers: Vec<(String, String)> = HARDENING
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        headers.push(("content-type".to_owned(), chosen.kind.to_owned()));
        headers.push(("content-length".to_owned(), size.to_string()));
        headers.push(("cache-control".to_owned(), chosen.cache.to_owned()));
        Served::Reply(Reply {
            status: 200,
            headers,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_refuses_malformed_escapes() {
        assert_eq!(decode_uri_component("/a%20b").as_deref(), Some("/a b"));
        assert_eq!(decode_uri_component("/%zz"), None);
        assert_eq!(decode_uri_component("/%"), None);
        assert_eq!(decode_uri_component("/%ff"), None);
    }

    #[test]
    fn extname_follows_the_node_rule() {
        assert_eq!(extname("a.js"), ".js");
        assert_eq!(extname("a."), ".");
        assert_eq!(extname("agents"), "");
        assert_eq!(extname(".x"), "");
    }
}

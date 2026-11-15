use std::path::Path;

use crate::reply::{Reply, harden, not_found};

fn mime_of(ext: &str) -> &'static str {
    match ext {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ico" => "image/x-icon",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn safe_segment(seg: &str) -> bool {
    !seg.is_empty()
        && !seg.starts_with('.')
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

async fn read(dir: &Path, pathname: &str) -> Option<(Vec<u8>, bool, &'static str)> {
    let rel = pathname.strip_prefix('/')?;
    let segs: Vec<&str> = if rel.is_empty() {
        vec!["index.html"]
    } else {
        rel.split('/').collect()
    };
    if !segs.iter().all(|s| safe_segment(s)) {
        return None;
    }
    let mut path = dir.to_path_buf();
    path.extend(&segs);
    let meta = tokio::fs::metadata(&path).await.ok()?;
    if !meta.is_file() {
        return None;
    }
    let body = tokio::fs::read(&path).await.ok()?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    Some((body, segs.first() == Some(&"assets"), mime_of(ext)))
}

pub(crate) async fn serve(dir: &Path, pathname: &str) -> Reply {
    let mut found = read(dir, pathname).await;
    if found.is_none() && Path::new(pathname).extension().is_none() {
        found = read(dir, "/").await;
    }
    let Some((body, immutable, mime)) = found else {
        return not_found();
    };
    let cache = if immutable {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let mut reply = Reply::empty(200)
        .with_header("content-type", mime)
        .with_header("content-length", &body.len().to_string())
        .with_header("cache-control", cache);
    reply.body = body;
    harden(reply)
}

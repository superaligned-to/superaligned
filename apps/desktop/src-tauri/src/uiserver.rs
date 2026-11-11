use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::thread;

use tiny_http::{Header, Method, Request, Response, Server};

const MAX_BODY: u64 = 1_000_000;
const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; worker-src 'self' blob:; \
object-src 'none'; base-uri 'none'; frame-ancestors 'none'";

pub fn is_read_route(method: &str, path: &str) -> bool {
    match method {
        "GET" | "HEAD" => path.starts_with("/v1/"),
        "POST" => path == "/v1/recalls",
        _ => false,
    }
}

pub fn mime(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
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

pub fn resolve(root: &Path, url_path: &str) -> Option<PathBuf> {
    let decoded = percent_decode(url_path)?;

    if decoded.contains('\0') {
        return None;
    }

    let mut out = root.to_path_buf();

    for part in Path::new(decoded.trim_start_matches('/')).components() {
        match part {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            _ => return None,
        }
    }

    Some(out)
}

fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;

            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }

    String::from_utf8(out).ok()
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("static header is valid")
}

fn json_error(status: u16, code: &str, message: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    let body = serde_json::json!({"error": {"code": code, "message": message}}).to_string();

    Response::from_string(body)
        .with_status_code(status)
        .with_header(header("content-type", "application/json; charset=utf-8"))
}

fn file_for(root: &Path, url_path: &str) -> Option<PathBuf> {
    let direct = resolve(root, url_path).filter(|p| p.is_file());

    if direct.is_some() {
        return direct;
    }

    let extless = Path::new(url_path).extension().is_none();

    extless
        .then(|| root.join("index.html"))
        .filter(|p| p.is_file())
}

fn serve_static(req: Request, root: &Path, path: &str) {
    if !matches!(req.method(), Method::Get | Method::Head) {
        let _ = req.respond(json_error(
            405,
            "forbidden",
            "the dashboard serves files with GET and HEAD only",
        ));

        return;
    }

    let Some(file) = file_for(root, path) else {
        let _ = req.respond(json_error(404, "not_found", &format!("not found: {path}")));

        return;
    };

    let Ok(bytes) = std::fs::read(&file) else {
        let _ = req.respond(json_error(500, "internal", "could not read the file"));

        return;
    };

    let immutable = file.starts_with(root.join("assets"));
    let cache = if immutable {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let head = *req.method() == Method::Head;
    let res = Response::from_data(if head { Vec::new() } else { bytes })
        .with_header(header("content-type", mime(&file)))
        .with_header(header("cache-control", cache))
        .with_header(header("x-content-type-options", "nosniff"))
        .with_header(header("content-security-policy", CSP));

    let _ = req.respond(res);
}

fn forward(mut req: Request, agent: &ureq::Agent, api: &str, path_and_query: &str) {
    let method = req.method().to_string();

    if !is_read_route(&method, path_and_query.split('?').next().unwrap_or("")) {
        let _ = req.respond(json_error(
            405,
            "forbidden",
            &format!("the dashboard is read-only: {method} {path_and_query} is not forwarded"),
        ));

        return;
    }

    let mut body = Vec::new();

    if req
        .as_reader()
        .take(MAX_BODY + 1)
        .read_to_end(&mut body)
        .is_err()
        || body.len() as u64 > MAX_BODY
    {
        let _ = req.respond(json_error(413, "too_large", "request body too large"));

        return;
    }

    let mut builder = ureq::http::Request::builder()
        .method(method.as_str())
        .uri(format!("{api}{path_and_query}"));

    for name in ["accept", "content-type"] {
        if let Some(h) = req.headers().iter().find(|h| h.field.equiv(name)) {
            builder = builder.header(name, h.value.as_str());
        }
    }

    let Ok(upstream) = builder.body(body) else {
        let _ = req.respond(json_error(400, "invalid_request", "bad request"));

        return;
    };

    match agent.run(upstream) {
        Ok(mut answer) => {
            let status = answer.status().as_u16();
            let kind = answer
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/json")
                .to_owned();
            let bytes = answer.body_mut().read_to_vec().unwrap_or_default();
            let head = *req.method() == Method::Head;
            let res = Response::from_data(if head { Vec::new() } else { bytes })
                .with_status_code(status)
                .with_header(header("content-type", &kind))
                .with_header(header("cache-control", "no-store"));

            let _ = req.respond(res);
        }
        Err(e) => {
            let _ = req.respond(json_error(
                502,
                "unavailable",
                &format!("memory is unreachable: {e}"),
            ));
        }
    }
}

pub fn start(root: PathBuf, api: String) -> Result<u16, String> {
    let server = Server::http("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = server
        .server_addr()
        .to_ip()
        .map(|a| a.port())
        .ok_or_else(|| "the dashboard server has no port".to_owned())?;
    let host = format!("127.0.0.1:{port}");
    let agent = Arc::new(crate::health::agent(30));
    let root = Arc::new(root);
    let api = Arc::new(api);

    thread::spawn(move || {
        for req in server.incoming_requests() {
            let (agent, root, api, host) = (
                Arc::clone(&agent),
                Arc::clone(&root),
                Arc::clone(&api),
                host.clone(),
            );

            thread::spawn(move || {
                let same_host = req
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("host"))
                    .is_some_and(|h| h.value.as_str() == host);

                if !same_host {
                    let _ = req.respond(json_error(403, "forbidden", "unexpected host"));

                    return;
                }

                let target = req.url().to_owned();
                let path = target.split('?').next().unwrap_or("/").to_owned();

                if path == "/v1" || path.starts_with("/v1/") {
                    forward(req, &agent, &api, &target);
                } else {
                    serve_static(req, &root, &path);
                }
            });
        }
    });

    Ok(port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reads_and_the_recall_post_are_forwarded() {
        assert!(is_read_route("GET", "/v1/graph"));
        assert!(is_read_route("HEAD", "/v1/overview"));
        assert!(is_read_route("POST", "/v1/recalls"));
        assert!(!is_read_route("POST", "/v1/turns"));
        assert!(!is_read_route("DELETE", "/v1/memories/m1"));
        assert!(!is_read_route("PATCH", "/v1/settings"));
    }

    #[test]
    fn a_path_inside_the_root_resolves() {
        let root = Path::new("/srv/dash");

        assert_eq!(
            resolve(root, "/assets/a.js"),
            Some(PathBuf::from("/srv/dash/assets/a.js"))
        );
    }

    #[test]
    fn traversal_is_refused_in_every_spelling() {
        let root = Path::new("/srv/dash");

        for bad in [
            "/../secret",
            "/a/../../b",
            "/%2e%2e/secret",
            "/a%00b",
            "/%2E%2E%2fsecret",
        ] {
            assert_eq!(resolve(root, bad), None, "{bad}");
        }
    }

    #[test]
    fn a_bad_percent_sequence_is_refused() {
        assert_eq!(resolve(Path::new("/r"), "/%zz"), None);
    }

    #[test]
    fn mime_types_cover_the_bundle() {
        assert_eq!(mime(Path::new("a.js")), "text/javascript; charset=utf-8");
        assert_eq!(mime(Path::new("a.woff2")), "font/woff2");
        assert_eq!(mime(Path::new("a.bin")), "application/octet-stream");
    }

    #[test]
    fn extensionless_paths_fall_back_to_the_index_and_assets_do_not() {
        let dir = std::env::temp_dir().join(format!("memory-desktop-ui-{}", std::process::id()));

        std::fs::create_dir_all(dir.join("assets")).unwrap_or_default();
        std::fs::write(dir.join("index.html"), "<html></html>").unwrap_or_default();

        assert_eq!(file_for(&dir, "/memories"), Some(dir.join("index.html")));
        assert_eq!(file_for(&dir, "/assets/missing.js"), None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

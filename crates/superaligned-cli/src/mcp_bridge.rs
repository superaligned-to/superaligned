use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bfm_engine::core::compat::Env;
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

use crate::harness::http_client;
use crate::harness::settings::{HarnessSettings, read_settings};

const PARSE_ERROR: i64 = -32700;
const INTERNAL: i64 = -32603;
const TIMEOUT_MS: u64 = 120_000;

struct Bridge<W: Write + Send> {
    settings: HarnessSettings,
    client: reqwest::Client,
    out: Mutex<W>,
}

enum Posted {
    Body(Value),
    Failure(String),
}

enum ParsedArgs {
    Help,
    Run {
        url: Option<String>,
        token: Option<String>,
    },
}

fn parse_args(args: &[String]) -> Result<ParsedArgs, String> {
    let mut url: Option<String> = None;
    let mut token: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        match flag {
            "--help" | "-h" => return Ok(ParsedArgs::Help),
            "--url" | "--token" => {
                let Some(val) = args.get(i + 1).filter(|v| !v.starts_with("--")) else {
                    return Err(format!("{flag} requires a value"));
                };
                let trimmed = val.trim();
                if trimmed.is_empty() {
                    return Err(format!("{flag} requires a non-empty value"));
                }
                if flag == "--url" {
                    url = Some(trimmed.to_owned());
                } else {
                    token = Some(trimmed.to_owned());
                }
                i += 2;
            }
            _ => return Err(format!("unknown option: {flag}")),
        }
    }
    Ok(ParsedArgs::Run { url, token })
}

fn error_detail(status: u16, bytes: &[u8]) -> String {
    if let Ok(parsed) = serde_json::from_slice::<Value>(bytes)
        && let Some(msg) = parsed
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
    {
        return format!("Superaligned returned {status}: {msg}");
    }
    format!("Superaligned returned {status}")
}

pub fn mcp_endpoint_url(base_url: &str) -> Result<url::Url, String> {
    let mut url = url::Url::parse(base_url).map_err(|_| "Invalid URL".to_owned())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("Invalid URL".to_owned());
    }
    url.set_query(None);
    url.set_fragment(None);
    while url.path().ends_with('/') {
        let before = url.path().len();
        {
            let mut segs = url
                .path_segments_mut()
                .map_err(|()| "Invalid URL".to_owned())?;
            segs.pop_if_empty();
        }
        if url.path().len() == before {
            break;
        }
    }
    {
        let mut segs = url
            .path_segments_mut()
            .map_err(|()| "Invalid URL".to_owned())?;
        segs.pop_if_empty().push("mcp");
    }
    Ok(url)
}

impl<W: Write + Send> Bridge<W> {
    fn write(&self, msg: &Value) {
        if let Ok(mut o) = self.out.lock() {
            let _ = writeln!(o, "{msg}");
            let _ = o.flush();
        }
    }

    async fn post(&self, rpc: &Value) -> Posted {
        let target = match self.settings.url.as_deref().map(mcp_endpoint_url) {
            Some(Ok(url)) => url,
            Some(Err(e)) => return Posted::Failure(e),
            None => return Posted::Failure("Invalid URL".to_owned()),
        };
        let mut req = self
            .client
            .post(target)
            .timeout(Duration::from_millis(TIMEOUT_MS))
            .header("content-type", "application/json")
            .body(rpc.to_string());
        if let Some(token) = self.settings.token.as_deref() {
            req = req.bearer_auth(token);
        }
        let res = match req.send().await {
            Ok(r) => r,
            Err(e) if e.is_timeout() => {
                return Posted::Failure("This operation was aborted".to_owned());
            }
            Err(_) => return Posted::Failure("fetch failed".to_owned()),
        };
        let status = res.status();
        let Ok(bytes) = res.bytes().await else {
            return Posted::Failure("terminated".to_owned());
        };
        if !status.is_success() {
            return Posted::Failure(error_detail(status.as_u16(), &bytes));
        }
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(b) => Posted::Body(b),
            Err(e) => Posted::Failure(e.to_string()),
        }
    }

    async fn handle(&self, line: &str) {
        if line.trim().is_empty() {
            return;
        }
        let rpc = match serde_json::from_str::<Value>(line) {
            Ok(v) => v,
            Err(_) => {
                self.write(&rpc_error(Value::Null, PARSE_ERROR, "parse error"));
                return;
            }
        };
        if !matches!(rpc, Value::Object(_)) {
            return;
        }
        let is_notification = rpc.get("id").is_none();
        let posted = self.post(&rpc).await;
        if is_notification {
            return;
        }
        match posted {
            Posted::Failure(msg) => {
                let id = match rpc.get("id") {
                    Some(Value::Null) | None => Value::Null,
                    Some(v) => v.clone(),
                };
                self.write(&rpc_error(id, INTERNAL, &msg));
            }
            Posted::Body(b) => self.write(&b),
        }
    }
}

fn rpc_error(id: Value, code: i64, msg: &str) -> Value {
    Value::Object(
        vec![
            ("jsonrpc".to_owned(), Value::from("2.0")),
            ("id".to_owned(), id),
            (
                "error".to_owned(),
                Value::Object(
                    vec![
                        ("code".to_owned(), Value::from(code)),
                        ("message".to_owned(), Value::from(msg)),
                    ]
                    .into_iter()
                    .collect(),
                ),
            ),
        ]
        .into_iter()
        .collect(),
    )
}

pub async fn run<R, W>(stdin: R, stdout: W, stderr: &mut dyn Write, env: &Env, home: &str) -> i32
where
    R: AsyncBufRead + Unpin,
    W: Write + Send + 'static,
{
    run_args(&[], stdin, stdout, stderr, env, home).await
}

pub async fn run_args<R, W>(
    args: &[String],
    stdin: R,
    mut stdout: W,
    stderr: &mut dyn Write,
    env: &Env,
    home: &str,
) -> i32
where
    R: AsyncBufRead + Unpin,
    W: Write + Send + 'static,
{
    let parsed = match parse_args(args) {
        Ok(ParsedArgs::Help) => {
            let _ = writeln!(
                stdout,
                "usage: superaligned mcp-bridge [--url <url>] [--token <t>]"
            );
            let _ = stdout.flush();
            return 0;
        }
        Ok(ParsedArgs::Run { url, token }) => (url, token),
        Err(msg) => {
            let _ = writeln!(stderr, "superaligned mcp-bridge: {msg}");
            return 1;
        }
    };
    let mut settings = read_settings(env, home);
    if let Some(url) = parsed.0 {
        settings.url = Some(url);
    }
    if let Some(token) = parsed.1 {
        settings.token = Some(token);
    }
    if settings.url.as_deref().is_none_or(str::is_empty) {
        let _ = writeln!(
            stderr,
            "superaligned: no harness settings; run `superaligned install`"
        );
        return 1;
    }
    let Some(client) = http_client() else {
        let _ = writeln!(stderr, "superaligned: the bridge could not start");
        return 1;
    };
    let bridge = Arc::new(Bridge {
        settings,
        client,
        out: Mutex::new(stdout),
    });
    let mut lines = stdin.lines();
    let mut pending = Vec::new();
    while let Ok(Some(line)) = lines.next_line().await {
        let b = Arc::clone(&bridge);
        pending.push(tokio::spawn(async move { b.handle(&line).await }));
    }
    for p in pending {
        let _ = p.await;
    }
    0
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use bfm_engine::core::compat::{Env, env_of};
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::{mcp_endpoint_url, run, run_args};

    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .map_err(|_| std::io::Error::other("poisoned"))?
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    async fn mock_mcp_server(
        expected_auth: Option<&'static str>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
        let handle = tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut raw = vec![0u8; 4096];
            let n = sock.read(&mut raw).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&raw[..n]).to_lowercase();
            let authorized = match expected_auth {
                Some(want) => req.contains(&format!("authorization: bearer {want}")),
                None => !req.contains("authorization:"),
            };
            let (status, body) = if authorized {
                (
                    "200 OK",
                    r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#,
                )
            } else {
                (
                    "401 Unauthorized",
                    r#"{"error":{"code":"unauthenticated","message":"a valid bearer token is required"}}"#,
                )
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        });
        (format!("http://127.0.0.1:{port}"), handle)
    }

    #[tokio::test]
    async fn bridge_carries_bearer_token_from_env_and_cli_flag() {
        let (url, srv) = mock_mcp_server(Some("secret-alpha")).await;
        let env: Env = env_of([("BFM_URL", url.as_str()), ("BFM_TOKEN", "secret-alpha")]);
        let input = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\",\"params\":{}}\n";
        let out = SharedBuf::default();
        let mut err = Vec::new();
        let code = run(
            input.as_bytes(),
            out.clone(),
            &mut err,
            &env,
            "/nonexistent",
        )
        .await;
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
        let _ = srv.await;
        let written =
            String::from_utf8_lossy(&out.0.lock().unwrap_or_else(|e| panic!("{e}"))).into_owned();
        let parsed: serde_json::Value =
            serde_json::from_str(written.trim()).unwrap_or_else(|e| panic!("{e}: {written}"));
        assert_eq!(parsed["result"]["tools"], json!([]));

        let (url2, srv2) = mock_mcp_server(Some("cli-tok")).await;
        let args = vec![
            "--url".to_owned(),
            url2,
            "--token".to_owned(),
            "cli-tok".to_owned(),
        ];
        let out2 = SharedBuf::default();
        let mut err2 = Vec::new();
        let code2 = run_args(
            &args,
            input.as_bytes(),
            out2.clone(),
            &mut err2,
            &Env::new(),
            "/nonexistent",
        )
        .await;
        assert_eq!(code2, 0, "{}", String::from_utf8_lossy(&err2));
        let _ = srv2.await;
        let written2 =
            String::from_utf8_lossy(&out2.0.lock().unwrap_or_else(|e| panic!("{e}"))).into_owned();
        assert!(written2.contains("\"tools\":[]"), "{written2}");
    }

    #[tokio::test]
    async fn bridge_surfaces_401_error_detail_when_token_rejected() {
        let (url, srv) = mock_mcp_server(Some("right-token")).await;
        let env: Env = env_of([("BFM_URL", url.as_str()), ("BFM_TOKEN", "wrong-token")]);
        let input = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\",\"params\":{}}\n";
        let out = SharedBuf::default();
        let mut err = Vec::new();
        let code = run(
            input.as_bytes(),
            out.clone(),
            &mut err,
            &env,
            "/nonexistent",
        )
        .await;
        assert_eq!(code, 0);
        let _ = srv.await;
        let written =
            String::from_utf8_lossy(&out.0.lock().unwrap_or_else(|e| panic!("{e}"))).into_owned();
        let parsed: serde_json::Value =
            serde_json::from_str(written.trim()).unwrap_or_else(|e| panic!("{e}: {written}"));
        let msg = parsed["error"]["message"].as_str().unwrap_or_default();
        assert!(
            msg.contains("401") && msg.contains("bearer token"),
            "{parsed}"
        );
    }

    #[test]
    fn mcp_endpoint_url_preserves_base_path_prefixes() {
        assert_eq!(
            mcp_endpoint_url("http://127.0.0.1:8787")
                .map(|u| u.to_string())
                .as_deref(),
            Ok("http://127.0.0.1:8787/mcp")
        );
        assert_eq!(
            mcp_endpoint_url("http://127.0.0.1:8787/")
                .map(|u| u.to_string())
                .as_deref(),
            Ok("http://127.0.0.1:8787/mcp")
        );
        assert_eq!(
            mcp_endpoint_url("https://host/api")
                .map(|u| u.to_string())
                .as_deref(),
            Ok("https://host/api/mcp")
        );
        assert_eq!(
            mcp_endpoint_url("https://host/api/")
                .map(|u| u.to_string())
                .as_deref(),
            Ok("https://host/api/mcp")
        );
        assert_eq!(
            mcp_endpoint_url("https://host/api///")
                .map(|u| u.to_string())
                .as_deref(),
            Ok("https://host/api/mcp")
        );
        assert_eq!(
            mcp_endpoint_url("http://127.0.0.1:8787///")
                .map(|u| u.to_string())
                .as_deref(),
            Ok("http://127.0.0.1:8787/mcp")
        );
        assert_eq!(
            mcp_endpoint_url("https://host/v1/sub")
                .map(|u| u.to_string())
                .as_deref(),
            Ok("https://host/v1/sub/mcp")
        );
        assert!(mcp_endpoint_url("ftp://host/api").is_err());
        assert!(mcp_endpoint_url("not-a-url").is_err());
    }

    #[tokio::test]
    async fn bridge_posts_to_prefixed_mcp_path_with_bearer_token() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
        let seen = Arc::new(Mutex::new(String::new()));
        let seen_srv = Arc::clone(&seen);
        let srv = tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut raw = vec![0u8; 4096];
            let n = sock.read(&mut raw).await.unwrap_or(0);
            if let Ok(mut guard) = seen_srv.lock() {
                *guard = String::from_utf8_lossy(&raw[..n]).into_owned();
            }
            let body = r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        });

        let args = vec![
            "--url".to_owned(),
            format!("http://127.0.0.1:{port}/api"),
            "--token".to_owned(),
            "prefix-tok".to_owned(),
        ];
        let input = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\",\"params\":{}}\n";
        let out = SharedBuf::default();
        let mut err = Vec::new();
        let code = run_args(
            &args,
            input.as_bytes(),
            out.clone(),
            &mut err,
            &Env::new(),
            "/nonexistent",
        )
        .await;
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
        let _ = srv.await;
        let req = seen.lock().map(|g| g.clone()).unwrap_or_default();
        assert!(req.starts_with("POST /api/mcp "), "{req}");
        assert!(
            req.to_lowercase()
                .contains("authorization: bearer prefix-tok"),
            "{req}"
        );
    }
}

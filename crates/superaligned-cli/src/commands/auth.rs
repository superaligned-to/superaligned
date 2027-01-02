use std::io::Read as _;
use std::time::Duration;

use aclp_hooks::cloud::{
    AuthServer, CLIENT_ID, OauthError, TokenSet, discover, post_form, request_tokens,
    revoke_refresh_token, validate_endpoint_url,
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use superaligned_engine::core::access::GraphName;
use superaligned_engine::core::compat::Env;
use superaligned_engine::service::config::{load_config_file, read_config_path};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use url::Url;
use uuid::Uuid;

use crate::args::{has, last_of, parse_long};
use crate::cloud::{self, CloudProfile, DEFAULT_CLOUD_URL};
use crate::commands::auth_page::{Outcome, response};
use crate::commands::tool::{base_of, token_of};
use crate::commands::worker::{
    self, learning_report, load_worker_config_summary_for, probe_worker_healthz_timeout,
};
use crate::commands::{embeddings, service};
use crate::daemon::{server_log_path, worker_log_path};
use crate::graph_state::{active_graph, write_saved_graph};
use crate::harness::aclp::{
    aclp_endpoint, read_worker_aclp_listen_address, read_worker_aclp_port, read_worker_aclp_token,
};
use crate::harness::detect::status_all;
use crate::harness::disconnect;
use crate::harness::install::reaches_cloud_in_raw;
use crate::harness::plan::{HARNESS_IDS, mcp_config_path_in};
use crate::harness::settings::read_settings;
use crate::http::{client, failure_text};
use crate::install_paths::normalize_server_url;
use crate::result::CommandResult;
use crate::sys::Sys;

const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const LOOPBACK_TIMEOUT: Duration = Duration::from_secs(300);
const CONN_READ_TIMEOUT: Duration = Duration::from_secs(5);
const OAUTH_SCOPE: &str = "memory";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const DEVICE_INTERVAL_SECS: u64 = 5;
const DEVICE_EXPIRY_SECS: u64 = 600;

const BASE64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= input.len() {
        let n =
            (u32::from(input[i]) << 16) | (u32::from(input[i + 1]) << 8) | u32::from(input[i + 2]);
        out.push(BASE64URL_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(BASE64URL_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        out.push(BASE64URL_ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        out.push(BASE64URL_ALPHABET[(n & 0x3f) as usize] as char);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = u32::from(input[i]) << 16;
        out.push(BASE64URL_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(BASE64URL_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
    } else if rem == 2 {
        let n = (u32::from(input[i]) << 16) | (u32::from(input[i + 1]) << 8);
        out.push(BASE64URL_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(BASE64URL_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        out.push(BASE64URL_ALPHABET[((n >> 6) & 0x3f) as usize] as char);
    }
    out
}

fn random_bytes_32() -> [u8; 32] {
    let mut out = [0u8; 32];
    out[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    out[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    out
}

fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64url_encode(&digest)
}

fn default_device_label() -> String {
    let host = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    match host {
        Some(h) => format!("Superaligned CLI ({h})")
            .chars()
            .take(80)
            .collect::<String>(),
        None => "Superaligned CLI".to_owned(),
    }
}

fn ct_eq(left: &str, right: &str) -> bool {
    let a = left.as_bytes();
    let b = right.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn open_browser(url: &str) -> bool {
    if url.chars().any(char::is_control) || validate_endpoint_url("browser URL", url).is_err() {
        return false;
    }
    let cmd = if cfg!(target_os = "macos") {
        ("open", vec![url])
    } else if cfg!(target_os = "windows") {
        ("rundll32.exe", vec!["url.dll,FileProtocolHandler", url])
    } else {
        ("xdg-open", vec![url])
    };
    crate::platform::command(cmd.0)
        .args(cmd.1)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

async fn await_loopback_code(
    listener: TcpListener,
    expected_state: &str,
    issuer: Option<&str>,
    base_url: &str,
    timeout: Duration,
) -> Result<String, OauthError> {
    tokio::time::timeout(timeout, async {
        loop {
            let (mut stream, _) = listener
                .accept()
                .await
                .map_err(|e| OauthError::Failed(format!("loopback accept failed: {e}")))?;
            let mut buf = [0u8; 8192];
            let Ok(Ok(n)) = tokio::time::timeout(CONN_READ_TIMEOUT, stream.read(&mut buf)).await
            else {
                let _ = stream.shutdown().await;
                continue;
            };
            if n == 0 {
                continue;
            }
            let raw = String::from_utf8_lossy(&buf[..n]);
            let Some(first_line) = raw.lines().next() else {
                continue;
            };
            let mut parts = first_line.split_whitespace();
            let method = parts.next().unwrap_or("");
            let target = parts.next().unwrap_or("");
            let parsed = if method == "GET" && target.starts_with('/') {
                Url::parse(&format!("http://127.0.0.1{target}")).ok()
            } else {
                None
            };
            let Some(parsed) = parsed.filter(|u| u.path() == "/callback") else {
                let not_found =
                    "HTTP/1.1 404 Not Found\r\ncache-control: no-store\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
                let _ = stream.write_all(not_found.as_bytes()).await;
                let _ = stream.shutdown().await;
                continue;
            };
            let mut code: Option<String> = None;
            let mut state: Option<String> = None;
            let mut iss: Option<String> = None;
            let mut err_param: Option<String> = None;
            for (k, v) in parsed.query_pairs() {
                match k.as_ref() {
                    "code" => code = Some(v.into_owned()),
                    "state" => state = Some(v.into_owned()),
                    "iss" => iss = Some(v.into_owned()),
                    "error" => err_param = Some(v.into_owned()),
                    _ => {}
                }
            }
            if !ct_eq(state.as_deref().unwrap_or(""), expected_state) {
                let _ = stream
                    .write_all(
                        response(Outcome::Failed("This answer belongs to another sign-in. Return to the tab that Superaligned opened."), base_url)
                            .as_bytes(),
                    )
                    .await;
                let _ = stream.shutdown().await;
                continue;
            }
            if issuer.is_some() && iss.as_deref() != issuer {
                let _ = stream
                    .write_all(
                        response(Outcome::Failed("The answer came from another sign-in service."), base_url).as_bytes(),
                    )
                    .await;
                let _ = stream.shutdown().await;
                return Err(OauthError::Failed(
                    "the sign-in answer did not name the expected issuer".to_owned(),
                ));
            }
            if let Some(err_val) = err_param {
                let _ = stream
                    .write_all(
                        response(Outcome::Cancelled, base_url)
                        .as_bytes(),
                    )
                    .await;
                let _ = stream.shutdown().await;
                return Err(OauthError::Rejected {
                    code: err_val,
                    detail: String::new(),
                });
            }
            if let Some(c) = code.filter(|s| !s.is_empty()) {
                let _ = stream
                    .write_all(
                        response(Outcome::SignedIn, base_url)
                        .as_bytes(),
                    )
                    .await;
                let _ = stream.shutdown().await;
                return Ok(c);
            }
            let _ = stream
                .write_all(response(Outcome::Failed("The answer has no sign-in code. Run superaligned login again."), base_url).as_bytes())
                .await;
            let _ = stream.shutdown().await;
            return Err(OauthError::Failed(
                "callback did not include an authorization code".to_owned(),
            ));
        }
    })
    .await
    .map_err(|_| {
        OauthError::Failed("timed out waiting for browser sign-in callback".to_owned())
    })?
}

async fn validate_token(
    base_url: &str,
    token: &str,
) -> Result<(Option<String>, Option<String>), OauthError> {
    let refused = || OauthError::Rejected {
        code: "authentication failed".to_owned(),
        detail: "token is invalid or revoked".to_owned(),
    };
    let http = client().map_err(OauthError::Failed)?;
    let me_url = format!("{base_url}/api/cloud/v1/me");
    let me_res = http
        .get(&me_url)
        .bearer_auth(token)
        .timeout(HTTP_TIMEOUT)
        .send()
        .await
        .map_err(|e| {
            OauthError::Failed(format!("request to {me_url} failed: {}", failure_text(&e)))
        })?;
    let me_status = me_res.status();
    if me_status.is_success() {
        let body: Value = me_res
            .json()
            .await
            .map_err(|e| OauthError::Failed(format!("invalid response from {me_url}: {e}")))?;
        let email = body
            .pointer("/user/email")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let name = body
            .pointer("/user/name")
            .and_then(Value::as_str)
            .map(str::to_owned);
        return Ok((email, name));
    }
    if me_status.as_u16() == 401 || me_status.as_u16() == 403 {
        return Err(refused());
    }
    if me_status.as_u16() == 404 {
        let health_url = format!("{base_url}/v1/health");
        let health_res = http
            .get(&health_url)
            .bearer_auth(token)
            .timeout(HTTP_TIMEOUT)
            .send()
            .await
            .map_err(|e| {
                OauthError::Failed(format!(
                    "request to {health_url} failed: {}",
                    failure_text(&e)
                ))
            })?;
        let health_status = health_res.status();
        if health_status.is_success() {
            return Ok((None, None));
        }
        if health_status.as_u16() == 401 || health_status.as_u16() == 403 {
            return Err(refused());
        }
        return Err(OauthError::Failed(format!(
            "server health check failed at {health_url} (HTTP {health_status})"
        )));
    }
    Err(OauthError::Failed(format!(
        "authentication check failed at {me_url} (HTTP {me_status})"
    )))
}

async fn exchange_code(base_url: &str, code: &str, verifier: &str) -> Result<CloudProfile, String> {
    let http = client()?;
    let token_url = format!("{base_url}/api/cli/token");
    let res = http
        .post(&token_url)
        .timeout(HTTP_TIMEOUT)
        .json(&json!({ "code": code, "verifier": verifier }))
        .send()
        .await
        .map_err(|e| format!("request to {token_url} failed: {}", failure_text(&e)))?;
    let status = res.status();
    let body: Value = res
        .json()
        .await
        .map_err(|e| format!("invalid JSON from {token_url}: {e}"))?;
    if !status.is_success() {
        let msg = body
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("CLI token exchange failed");
        return Err(format!("{msg} (HTTP {status})"));
    }
    let Some(token) = body
        .get("token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err("token exchange response did not include a token".to_owned());
    };
    let user_email = body
        .pointer("/user/email")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let user_name = body
        .pointer("/user/name")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(CloudProfile {
        url: base_url.to_owned(),
        token: token.to_owned(),
        user_email,
        user_name,
        active: true,
        ..CloudProfile::default()
    })
}

pub fn login_usage() -> Vec<String> {
    crate::help::for_topic("login")
}

pub fn logout_usage() -> Vec<String> {
    crate::help::for_topic("logout")
}

pub fn status_usage() -> Vec<String> {
    crate::help::for_topic("status")
}

pub async fn run_login(argv: &[String], sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(login_usage());
    }
    let parsed = match parse_long(
        argv,
        &["--url", "--token", "--name", "--graph"],
        &["--token-stdin", "--no-browser"],
    ) {
        Ok(v) => v,
        Err(e) => {
            let mut err = vec![e];
            err.extend(login_usage());
            return CommandResult::fail(err);
        }
    };
    let raw_url = last_of(&parsed, "--url")
        .map(str::to_owned)
        .or_else(|| read_settings(&sys.env).url)
        .or_else(|| cloud::load(&sys.home).map(|c| c.url))
        .unwrap_or_else(|| DEFAULT_CLOUD_URL.to_owned());
    let base_url = match normalize_server_url(&raw_url) {
        Ok(u) => u,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let graph = match last_of(&parsed, "--graph") {
        Some(g) => {
            if GraphName::parse(g).is_none() {
                return CommandResult::fail(vec![format!("invalid graph name: {g:?}")]);
            }
            Some(g.to_owned())
        }
        None => None,
    };
    let token_flag = last_of(&parsed, "--token").map(str::to_owned);
    let token_stdin = parsed.iter().any(|(k, _)| k == "--token-stdin");
    let no_browser = parsed.iter().any(|(k, _)| k == "--no-browser");
    if token_flag.is_some() && token_stdin {
        return CommandResult::fail(vec![
            "pass either --token or --token-stdin, not both".to_owned(),
        ]);
    }
    let direct_token = if let Some(t) = token_flag {
        Some(t)
    } else if token_stdin {
        let mut buf = String::new();
        if let Err(e) = std::io::stdin().read_to_string(&mut buf) {
            return CommandResult::fail(vec![format!("failed to read token from stdin: {e}")]);
        }
        let trimmed = buf.trim().to_owned();
        if trimmed.is_empty() {
            return CommandResult::fail(vec!["stdin did not contain a token".to_owned()]);
        }
        Some(trimmed)
    } else {
        None
    };
    let base_url = if direct_token.as_deref().is_some_and(cloud::is_desktop_token) {
        base_url
    } else {
        cloud::canonical_cloud_url(&base_url)
    };

    let mut profile = if let Some(tok) = direct_token {
        let trimmed = tok.trim().to_owned();
        if trimmed.is_empty() {
            return CommandResult::fail(vec!["--token must not be empty".to_owned()]);
        }
        let (user_email, user_name) = match validate_token(&base_url, &trimmed).await {
            Ok(info) => info,
            Err(e) => return CommandResult::fail(vec![e.to_string()]),
        };
        CloudProfile {
            url: base_url.clone(),
            token: trimmed,
            user_email,
            user_name,
            graph: graph.clone(),
            active: true,
            ..CloudProfile::default()
        }
    } else {
        let label = last_of(&parsed, "--name")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(default_device_label, str::to_owned);
        let browser = !no_browser && has_browser(&sys.env);
        match cloud_login(&base_url, &label, browser).await {
            Ok(p) => p,
            Err(e) => return CommandResult::fail(vec![e]),
        }
    };

    if graph.is_some() {
        profile.graph = graph.clone();
    }
    let saved_path = match cloud::save(&sys.home, &profile) {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    if let Some(g) = &graph
        && let Err(e) = write_saved_graph(&sys.home, g)
    {
        return CommandResult::fail(vec![e]);
    }

    let mut out = vec![format!("Signed in to {}", profile.url)];
    if let Some(email) = &profile.user_email {
        out.push(format!("account: {email}"));
    }
    out.push(format!("credentials: {}", saved_path.display()));
    out.push("Next: run `superaligned init --cloud`.".to_owned());
    CommandResult::ok(out)
}

fn has_browser(env: &Env) -> bool {
    let set = |key: &str| env.get(key).is_some_and(|v| !v.trim().is_empty());
    if set("SSH_CONNECTION") || set("SSH_TTY") || set("WSL_DISTRO_NAME") || set("WSL_INTEROP") {
        return false;
    }
    !cfg!(target_os = "linux") || set("DISPLAY") || set("WAYLAND_DISPLAY")
}

fn show_browser(url: &str, launch_browser: bool) {
    if launch_browser {
        let _ = open_browser(url);
    }
    eprintln!("Open this URL in your browser to sign in:\n  {url}");
}

async fn bind_loopback() -> Result<(TcpListener, u16), String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("failed to bind loopback callback port: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("failed to read loopback address: {e}"))?
        .port();
    Ok((listener, port))
}

fn login_failure(err: OauthError) -> String {
    match err {
        OauthError::Rejected { code, detail } if code == "access_denied" => {
            if detail.is_empty() {
                return "sign-in cancelled: access was denied in the browser".to_owned();
            }
            format!("sign-in failed: {detail}")
        }
        OauthError::Rejected { code, .. } if code == "expired_token" => {
            "the sign-in code expired; run `superaligned login` again".to_owned()
        }
        OauthError::Rejected { .. } => format!("sign-in failed: {err}"),
        OauthError::Failed(msg) => msg,
    }
}

async fn cloud_login(base_url: &str, label: &str, browser: bool) -> Result<CloudProfile, String> {
    if let Some(server) = discover(base_url).await?
        && let Some(device_url) = &server.device_authorization
    {
        let res = if browser {
            oauth_browser_login(&server, label, true, LOOPBACK_TIMEOUT).await
        } else {
            oauth_device_login(&server, device_url, label, Duration::from_secs(1)).await
        };
        match res {
            Ok(set) => {
                let (user_email, user_name) = match validate_token(base_url, &set.access).await {
                    Ok(info) => info,
                    Err(OauthError::Failed(_)) => (None, None),
                    Err(e) => return Err(e.to_string()),
                };
                return Ok(CloudProfile {
                    url: base_url.to_owned(),
                    token: set.access,
                    refresh_token: set.refresh,
                    expires_at: set.expires_at,
                    client_id: Some(CLIENT_ID.to_owned()),
                    user_email,
                    user_name,
                    active: true,
                    ..CloudProfile::default()
                });
            }
            Err(OauthError::Rejected { code, .. })
                if matches!(code.as_str(), "invalid_client" | "unauthorized_client") => {}
            Err(e) => return Err(login_failure(e)),
        }
    }
    browser_pkce_login(base_url, label, browser, LOOPBACK_TIMEOUT).await
}

async fn oauth_browser_login(
    server: &AuthServer,
    label: &str,
    launch_browser: bool,
    timeout: Duration,
) -> Result<TokenSet, OauthError> {
    let (listener, port) = bind_loopback().await.map_err(OauthError::Failed)?;
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let verifier = base64url_encode(&random_bytes_32());
    let state = base64url_encode(Uuid::new_v4().as_bytes());
    let mut authorize = Url::parse(&server.authorization)
        .map_err(|e| OauthError::Failed(format!("invalid authorize URL: {e}")))?;
    authorize
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", CLIENT_ID)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("scope", OAUTH_SCOPE)
        .append_pair("resource", &format!("{}/mcp", server.issuer))
        .append_pair("state", &state)
        .append_pair("code_challenge", &pkce_challenge(&verifier))
        .append_pair("code_challenge_method", "S256")
        .append_pair("device_name", label);
    show_browser(authorize.as_str(), launch_browser);
    let code = await_loopback_code(
        listener,
        &state,
        Some(&server.issuer),
        &server.issuer,
        timeout,
    )
    .await?;
    request_tokens(
        server,
        CLIENT_ID,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &redirect_uri),
            ("code_verifier", &verifier),
        ],
    )
    .await
}

async fn oauth_device_login(
    server: &AuthServer,
    device_url: &str,
    label: &str,
    second: Duration,
) -> Result<TokenSet, OauthError> {
    let resource = format!("{}/mcp", server.issuer);
    let doc = post_form(
        device_url,
        &[
            ("client_id", CLIENT_ID),
            ("scope", OAUTH_SCOPE),
            ("resource", &resource),
            ("device_name", label),
        ],
    )
    .await?;
    let text = |key: &str| {
        doc.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
    };
    let secs = |key: &str| doc.get(key).and_then(Value::as_u64);
    let (Some(device_code), Some(user_code), Some(page)) = (
        text("device_code"),
        text("user_code"),
        text("verification_uri_complete").or_else(|| text("verification_uri")),
    ) else {
        return Err(OauthError::Failed(
            "the server did not return a sign-in code".to_owned(),
        ));
    };
    eprintln!(
        "Open this URL on any device to sign in:\n  {page}\nCheck that it shows this code:\n  {user_code}"
    );
    let mut wait = secs("interval").unwrap_or(DEVICE_INTERVAL_SECS).max(1);
    let mut left = secs("expires_in").unwrap_or(DEVICE_EXPIRY_SECS);
    while left >= wait {
        tokio::time::sleep(second * u32::try_from(wait).unwrap_or(u32::MAX)).await;
        left -= wait;
        let res = request_tokens(
            server,
            CLIENT_ID,
            &[("grant_type", DEVICE_GRANT), ("device_code", device_code)],
        )
        .await;
        match res {
            Err(OauthError::Rejected { code, .. }) if code == "authorization_pending" => {}
            Err(OauthError::Rejected { code, .. }) if code == "slow_down" => {
                wait += DEVICE_INTERVAL_SECS;
            }
            Err(OauthError::Failed(_)) => wait += DEVICE_INTERVAL_SECS,
            other => return other,
        }
    }
    Err(OauthError::Rejected {
        code: "expired_token".to_owned(),
        detail: String::new(),
    })
}

async fn browser_pkce_login(
    base_url: &str,
    label: &str,
    launch_browser: bool,
    timeout: Duration,
) -> Result<CloudProfile, String> {
    let (listener, port) = bind_loopback().await?;
    let verifier = base64url_encode(&random_bytes_32());
    let challenge = pkce_challenge(&verifier);
    let state = base64url_encode(Uuid::new_v4().as_bytes());
    let mut authorize = Url::parse(&format!("{base_url}/cli/authorize"))
        .map_err(|e| format!("invalid authorize URL: {e}"))?;
    authorize
        .query_pairs_mut()
        .append_pair("port", &port.to_string())
        .append_pair("state", &state)
        .append_pair("challenge", &challenge)
        .append_pair("name", label);
    show_browser(authorize.as_str(), launch_browser);
    let code = await_loopback_code(listener, &state, None, base_url, timeout)
        .await
        .map_err(login_failure)?;
    exchange_code(base_url, &code, &verifier).await
}

async fn revoke_token(base_url: &str, token: &str) -> Result<(), String> {
    let http = client()?;
    let url = format!("{}/api/cloud/v1/token", base_url.trim_end_matches('/'));

    let res = http
        .delete(&url)
        .bearer_auth(token)
        .timeout(HTTP_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("request to {url} failed: {}", failure_text(&e)))?;
    let status = res.status();

    if status.is_success() || status.as_u16() == 401 {
        return Ok(());
    }
    Err(format!("{url} returned HTTP {status}"))
}

fn disconnect_cloud_harnesses(profile: &CloudProfile, sys: &Sys) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for id in HARNESS_IDS {
        let path = mcp_config_path_in(id, &sys.home, &sys.env);
        if !std::fs::read_to_string(&path).is_ok_and(|raw| {
            raw.contains(&profile.token) || reaches_cloud_in_raw(id, &raw, &profile.url)
        }) {
            continue;
        }
        if let Some((path, note)) = disconnect(id, &sys.home, &sys.env, false).map_err(|e| e.0)? {
            out.push(format!("disconnected {id} from {path}"));
            out.extend(note);
        }
    }
    Ok(out)
}

pub async fn run_logout(argv: &[String], sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(logout_usage());
    }
    if let Err(e) = parse_long(argv, &[], &[]) {
        let mut err = vec![e];
        err.extend(logout_usage());
        return CommandResult::fail(err);
    }

    let Some(profile) = cloud::load(&sys.home) else {
        return CommandResult::ok(vec!["Not signed in to Superaligned Cloud.".to_owned()]);
    };

    let mut out = Vec::new();
    let mut err = Vec::new();
    let desktop_managed = cloud::is_desktop_token(&profile.token);
    let has_local_target = crate::commands::use_mode::local_target_for(None, sys).is_some();
    let mut switch_failed = false;
    if profile.active && has_local_target {
        match crate::commands::use_mode::switch_to_local(false, None, sys).await {
            Ok(switched) => {
                out.push(format!("mode: local  {}", switched.url));
                if !switched.reconnected.is_empty() {
                    out.push(format!("reconnected: {}", switched.reconnected.join(", ")));
                }
                out.extend(switched.out);
            }
            Err(failed) => {
                switch_failed = true;
                err.extend(failed.err);
            }
        }
    }

    if desktop_managed {
        let mut deactivated = !profile.active || (has_local_target && !switch_failed);
        if profile.active && !deactivated {
            match cloud::set_active(&sys.home, false) {
                Ok(_) => deactivated = true,
                Err(e) => err.push(e),
            }
        }
        match disconnect_cloud_harnesses(&profile, sys) {
            Ok(lines) => out.extend(lines),
            Err(e) => {
                err.push(e);
                return CommandResult {
                    exit_code: 1,
                    out,
                    err,
                };
            }
        }
        if !deactivated || switch_failed {
            if deactivated {
                out.push(
                    "Cloud session is managed by Superaligned Desktop; deactivated CLI cloud mode without revoking your Desktop session."
                        .to_owned(),
                );
            }
            return CommandResult {
                exit_code: 1,
                out,
                err,
            };
        }
        out.push(
            "Cloud session is managed by Superaligned Desktop; deactivated CLI cloud mode without revoking your Desktop session."
                .to_owned(),
        );
        out.push("To revoke it completely, sign out from Superaligned Desktop.".to_owned());
        return CommandResult {
            exit_code: 0,
            out,
            err,
        };
    }

    let revoke_url = cloud::canonical_cloud_url(&profile.url);
    let revoked = if profile.client_id.is_some() {
        revoke_refresh_token(&sys.home).await
    } else {
        revoke_token(&revoke_url, &profile.token)
            .await
            .map(|()| true)
    };
    match revoked {
        Ok(false) => {}
        Ok(true) => out.push(format!("Revoked token on {revoke_url}")),
        Err(e) => err.push(format!("warning: could not revoke token on server: {e}")),
    }

    match disconnect_cloud_harnesses(&profile, sys) {
        Ok(lines) => out.extend(lines),
        Err(e) => {
            err.push(e);
            return CommandResult {
                exit_code: 1,
                out,
                err,
            };
        }
    }

    match cloud::remove(&sys.home) {
        Ok(_) => out.push(format!(
            "Signed out of Superaligned Cloud (removed {}).",
            cloud::cloud_config_path(&sys.home).display()
        )),
        Err(e) => {
            err.push(e);
            return CommandResult {
                exit_code: 1,
                out,
                err,
            };
        }
    }

    CommandResult {
        exit_code: 0,
        out,
        err,
    }
}

pub async fn run_status(
    argv: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(status_usage());
    }
    let parsed = match parse_long(argv, &["--url"], &["--json", "--verbose"]) {
        Ok(v) => v,
        Err(e) => {
            let mut err = vec![e];
            err.extend(status_usage());
            return CommandResult::fail(err);
        }
    };
    let as_json = parsed.iter().any(|(k, _)| k == "--json");
    let verbose = parsed.iter().any(|(k, _)| k == "--verbose");
    let url_flag = last_of(&parsed, "--url");
    let env_url = read_settings(&sys.env).url;
    let override_source: Option<&str> = if url_flag.is_some() {
        Some("--url")
    } else if env_url.is_some() {
        Some("SUPERALIGNED_URL")
    } else if explicit_config.is_some() {
        Some("--config")
    } else {
        None
    };
    let base_url = match base_of(explicit_config, url_flag, sys) {
        Ok(u) => u,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let stored_cloud = cloud::load(&sys.home);
    let active_cloud = stored_cloud.as_ref().filter(|p| p.active);
    let cloud_signed_in = stored_cloud.is_some();
    let token = token_of(&base_url, sys);
    let has_local_config = explicit_config.is_some()
        || read_config_path(&[], &sys.cwd, &sys.home)
            .ok()
            .and_then(|p| load_config_file(&p, &sys.env, false).ok())
            .is_some();
    let mode = if active_cloud.is_some() {
        "cloud"
    } else {
        "local"
    };
    let graph = active_graph(sys).unwrap_or_else(|_| "default".to_owned());

    let http = match client() {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let health_url = format!("{base_url}/v1/health");
    let req = http.get(&health_url).timeout(Duration::from_secs(5));
    let (healthy, health_detail) = match token.send(req).await {
        Ok(r) if r.status().is_success() => (true, "ok".to_owned()),
        Ok(r) => (false, format!("HTTP {}", r.status())),
        Err(e) => (false, e),
    };

    let worker_cfg = load_worker_config_summary_for(sys).ok();
    let worker_port = worker_cfg
        .as_ref()
        .map_or_else(|| read_worker_aclp_port(&sys.home), |w| w.aclp_port);
    let worker_addr = worker_cfg.as_ref().map_or_else(
        || read_worker_aclp_listen_address(&sys.home),
        |w| w.aclp_listen_address.clone(),
    );
    let worker_token = worker_cfg
        .as_ref()
        .and_then(|w| w.aclp_token.clone())
        .or_else(|| read_worker_aclp_token(&sys.home, &sys.env));
    let worker_endpoint = aclp_endpoint(&worker_addr, worker_port);
    let worker_health = probe_worker_healthz_timeout(
        &worker_endpoint,
        worker_token.as_deref(),
        Duration::from_secs(2),
    )
    .await
    .ok();
    let worker_healthy = worker_health.is_some();
    let effective_provider = worker_health
        .as_ref()
        .and_then(|h| h.provider.clone())
        .or_else(|| {
            worker_cfg
                .as_ref()
                .filter(|c| c.exists)
                .map(|c| c.provider.clone())
        });
    let effective_model = worker_health
        .as_ref()
        .and_then(|h| h.model.clone())
        .or_else(|| {
            worker_cfg
                .as_ref()
                .filter(|c| c.exists)
                .and_then(|c| c.llm_model.clone())
        });
    let connected_agents: Vec<String> = status_all(&sys.home, &sys.env, &[], "")
        .into_iter()
        .filter(|s| s.registered)
        .map(|s| s.id.to_owned())
        .collect();

    let account = stored_cloud
        .as_ref()
        .filter(|p| cloud::same_cloud_origin(&p.url, &base_url))
        .and_then(|p| p.user_email.clone());
    let learning = match worker_cfg.as_ref().filter(|c| c.exists) {
        Some(cfg) => Some(learning_report(cfg, worker_health.as_ref(), sys).await),
        None => None,
    };
    let ignored_memories = worker_cfg
        .as_ref()
        .map(|cfg| worker::resolve_ignored_memories(worker_health.as_ref(), &cfg.state_dir))
        .unwrap_or_else(|| {
            worker_health
                .as_ref()
                .and_then(|h| h.ignored_memories.clone())
                .unwrap_or_default()
        });

    if as_json {
        let payload = json!({
            "mode": mode,
            "url": base_url,
            "cloud_signed_in": cloud_signed_in,
            "override": override_source,
            "authenticated": token.is_some(),
            "account": account,
            "graph": graph,
            "provider": effective_provider,
            "model": effective_model,
            "agents": connected_agents,
            "server": {
                "healthy": healthy,
                "detail": health_detail,
            },
            "worker": {
                "healthy": worker_healthy,
                "port": worker_port,
                "provider": effective_provider,
                "model": effective_model,
                "recall_failures": worker_health.as_ref().and_then(|h| h.recall_failures),
            },
            "ignored_memories": ignored_memories,
            "learning": learning,
            "local_config": has_local_config,
        });
        let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
        return CommandResult {
            exit_code: u32::from(!healthy),
            out: vec![text],
            err: Vec::new(),
        };
    }

    let mode_line = if mode == "local"
        && let Some(profile) = stored_cloud.as_ref()
    {
        let who = profile
            .user_email
            .as_deref()
            .or(profile.user_name.as_deref())
            .unwrap_or(profile.url.as_str());
        format!("mode: {mode}  {base_url}   (cloud: signed in as {who})")
    } else {
        format!("mode: {mode}  {base_url}")
    };

    let provider_display = match (&effective_provider, &effective_model) {
        (Some(p), Some(m)) if !m.is_empty() => format!("{p} ({m})"),
        (Some(p), _) => p.clone(),
        (None, _) => "not configured".to_owned(),
    };
    let agents_display = if connected_agents.is_empty() {
        "none".to_owned()
    } else {
        format!(
            "{} ({})",
            connected_agents.len(),
            connected_agents.join(", ")
        )
    };

    let mut out = vec![
        mode_line,
        format!(
            "auth: {}",
            if let Some(email) = account {
                format!("signed in as {email}")
            } else if token.is_some() {
                "token configured".to_owned()
            } else {
                "none".to_owned()
            }
        ),
        format!("graph: {graph}"),
        format!(
            "server: {}",
            if healthy {
                "reachable".to_owned()
            } else {
                format!("unreachable ({health_detail})")
            }
        ),
        format!(
            "worker: {}",
            if worker_healthy {
                format!("running on {worker_addr}:{worker_port}")
            } else {
                format!("not running (port {worker_port})")
            }
        ),
        format!("provider: {provider_display}"),
        format!("agents: {agents_display}"),
    ];
    if mode == "cloud" {
        let origin = base_url.trim_end_matches('/');
        out.push(format!("dashboard: {origin}/graphs/{graph}"));
    } else if stored_cloud.is_none() && healthy {
        out.push(
            "cloud: run `superaligned init --cloud` for free cross-device sync & web Graph"
                .to_owned(),
        );
    }
    if let Some(report) = &learning {
        out.extend(report.lines());
    }
    if healthy {
        out.extend(embeddings::server_lines(&base_url, sys).await);
    }
    if let Some(src) = override_source {
        out.push(format!("override: {src}"));
    }
    let service = service::status_lines(explicit_config, sys).await;
    let details = match &learning {
        Some(_) => {
            let mut wargs = vec!["status".to_owned()];
            if verbose {
                wargs.push("--verbose".to_owned());
            }
            worker::run_worker(&wargs, None, sys).await.out
        }
        None => Vec::new(),
    };
    for (title, lines) in [
        ("background service:", service),
        ("worker details:", details),
    ] {
        if !lines.is_empty() {
            out.push(title.to_owned());
            out.extend(lines.iter().map(|l| format!("  {l}")));
        }
    }
    if verbose && learning.is_none() && !ignored_memories.is_empty() {
        out.push("ignored memories:".to_owned());
        out.extend(worker::format_ignored_memories(&ignored_memories, "  "));
    }
    if mode == "local" && !has_local_config && !healthy {
        out.push(
            "Run `superaligned use cloud` for Superaligned Cloud or `superaligned init` for this computer."
                .to_owned(),
        );
    }
    if healthy && !worker_healthy {
        out.push(
            if mode == "cloud" {
                "Start: superaligned start  (or: open the Superaligned desktop app)"
            } else {
                "Start: superaligned start  (or: superaligned-worker)"
            }
            .to_owned(),
        );
        out.push(format!("Logs:  {}", worker_log_path(&sys.home)));
    } else if !healthy && mode == "local" && has_local_config {
        out.push("Start: superaligned start  (or: superaligned start --here)".to_owned());
        if worker_healthy {
            out.push(format!("Logs:  {}", server_log_path(&sys.home)));
        } else {
            out.push(format!(
                "Logs:  {}  {}",
                server_log_path(&sys.home),
                worker_log_path(&sys.home)
            ));
        }
    }
    CommandResult {
        exit_code: u32::from(!healthy),
        out,
        err: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use super::*;
    use crate::commands::test_cloud::{FakeCloud, field, form};
    use crate::commands::test_http::{Stub, serve};

    async fn device_login(
        answers: &[&'static str],
        second: Duration,
    ) -> (Arc<FakeCloud>, Stub, Result<TokenSet, OauthError>) {
        let (cloud, stub) = FakeCloud::start().await;
        if let Ok(mut queue) = cloud.answers.lock() {
            queue.extend(answers);
        }
        let server = discover(&stub.url)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("no metadata"));
        let url = server.device_authorization.clone().unwrap_or_default();
        let res = oauth_device_login(&server, &url, "Test CLI", second).await;
        (cloud, stub, res)
    }

    fn temp_sys(tag: &str) -> Sys {
        let dir = std::env::temp_dir().join(format!(
            "sa-auth-{tag}-{}-{}",
            std::process::id(),
            Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let h = dir.to_string_lossy().into_owned();
        Sys {
            cwd: h.clone(),
            home: h,
            env: superaligned_engine::core::compat::Env::new(),
        }
    }

    fn strs(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn pkce_challenge_matches_rfc7636_vector() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            pkce_challenge(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[tokio::test]
    async fn token_login_status_and_logout_round_trip() {
        let sys = temp_sys("token-rt");
        let stub = serve(|req| {
            if req.starts_with("GET /api/cloud/v1/me ") {
                if req.contains("authorization: Bearer sa_pat_good")
                    || req.contains("Authorization: Bearer sa_pat_good")
                {
                    return (
                        200,
                        json!({"user": {"id": "u1", "email": "alice@example.com", "name": "Alice"}})
                            .to_string(),
                    );
                }
                return (401, json!({"error": "unauthorized"}).to_string());
            }
            if req.starts_with("GET /v1/health ") {
                return (200, json!({"ok": true}).to_string());
            }
            if req.starts_with("DELETE /api/cloud/v1/token ") {
                return (200, json!({"revoked": true}).to_string());
            }
            (404, json!({"error": "not found"}).to_string())
        })
        .await;

        let bad = run_login(&strs(&["--url", &stub.url, "--token", "sa_pat_bad"]), &sys).await;
        assert_eq!(bad.exit_code, 1);
        assert!(cloud::load(&sys.home).is_none());

        let good = run_login(&strs(&["--url", &stub.url, "--token", "sa_pat_good"]), &sys).await;
        assert_eq!(good.exit_code, 0, "{:?}", good.err);
        assert!(!good.out.join("\n").contains("sa_pat_good"));
        assert!(good.out.join("\n").contains("alice@example.com"));
        assert!(good.out.join("\n").contains("superaligned init --cloud"));
        assert!(!good.out.join("\n").contains("connect --all"));

        let st = run_status(&strs(&["--json"]), None, &sys).await;
        assert_eq!(st.exit_code, 0, "{:?}", st.err);
        let parsed: Value = serde_json::from_str(&st.out.join("\n")).unwrap_or_default();
        assert_eq!(parsed["mode"], "cloud");
        assert_eq!(parsed["authenticated"], true);
        assert_eq!(parsed["account"], "alice@example.com");
        assert_eq!(parsed["server"]["healthy"], true);

        let claude_path = mcp_config_path_in("claude-code", &sys.home, &sys.env);
        let cursor_path = mcp_config_path_in("cursor", &sys.home, &sys.env);
        for (path, token) in [
            (&claude_path, "sa_pat_good"),
            (&cursor_path, "sa_pat_other"),
        ] {
            if let Some(dir) = std::path::Path::new(path).parent() {
                std::fs::create_dir_all(dir).unwrap_or_else(|e| panic!("{e}"));
            }
            let cfg = json!({"mcpServers": {"superaligned": {
                "url": "https://x/mcp",
                "headers": {"Authorization": format!("Bearer {token}")}
            }}});
            std::fs::write(path, cfg.to_string()).unwrap_or_else(|e| panic!("{e}"));
        }

        let out = run_logout(&[], &sys).await;
        assert_eq!(out.exit_code, 0, "{:?}", out.err);
        assert!(cloud::load(&sys.home).is_none());

        let all = [out.out.clone(), out.err.clone()].concat().join("\n");
        assert!(!all.contains("sa_pat_good"));
        assert!(all.contains("disconnected claude-code"));

        let del = stub
            .requests()
            .into_iter()
            .find(|r| r.starts_with("DELETE /api/cloud/v1/token "))
            .unwrap_or_else(|| panic!("no DELETE sent"));
        assert!(
            del.to_ascii_lowercase()
                .contains("authorization: bearer sa_pat_good")
        );

        let claude: Value = serde_json::from_str(
            &std::fs::read_to_string(&claude_path).unwrap_or_else(|e| panic!("{e}")),
        )
        .unwrap_or_default();
        assert!(claude.pointer("/mcpServers/superaligned").is_none());
        let cursor = std::fs::read_to_string(&cursor_path).unwrap_or_default();
        assert!(cursor.contains("sa_pat_other"));

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn logout_warns_and_signs_out_when_cloud_unreachable() {
        let sys = temp_sys("logout-down");
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("{e}"));
            l.local_addr().map(|a| a.port()).unwrap_or(0)
        };
        let profile = CloudProfile {
            url: format!("http://127.0.0.1:{port}"),
            token: "sa_pat_down".to_owned(),
            active: true,
            ..CloudProfile::default()
        };
        cloud::save(&sys.home, &profile).unwrap_or_else(|e| panic!("{e}"));

        let out = run_logout(&[], &sys).await;
        assert_eq!(out.exit_code, 0);
        assert!(out.err.join("\n").contains("could not revoke"));
        assert!(!out.err.join("\n").contains("sa_pat_down"));
        assert!(cloud::load(&sys.home).is_none());

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn logout_does_not_revoke_desktop_managed_token() {
        let sys = temp_sys("logout-desktop-token");
        let stub = serve(|req| {
            if req.starts_with("DELETE /api/cloud/v1/token ") {
                return (200, json!({"revoked": true}).to_string());
            }
            (404, "{}".to_owned())
        })
        .await;

        let profile = CloudProfile {
            url: stub.url.clone(),
            token: "sa_desktop_session_secret".to_owned(),
            user_email: Some("ada@example.com".to_owned()),
            user_name: Some("Ada".to_owned()),
            graph: Some("work".to_owned()),
            active: true,
            ..CloudProfile::default()
        };
        cloud::save(&sys.home, &profile).unwrap_or_else(|e| panic!("{e}"));

        let claude_path = mcp_config_path_in("claude-code", &sys.home, &sys.env);
        if let Some(dir) = std::path::Path::new(&claude_path).parent() {
            std::fs::create_dir_all(dir).unwrap_or_else(|e| panic!("{e}"));
        }
        let cfg = json!({"mcpServers": {"superaligned": {
            "url": format!("{}/mcp", stub.url),
            "headers": {"Authorization": "Bearer sa_desktop_session_secret"}
        }}});
        std::fs::write(&claude_path, cfg.to_string()).unwrap_or_else(|e| panic!("{e}"));

        let out = run_logout(&[], &sys).await;
        assert_eq!(out.exit_code, 0, "{:?}", out.err);
        let text = out.out.join("\n");
        assert!(text.contains("Superaligned Desktop"), "{text}");
        assert!(!text.contains("sa_desktop_session_secret"), "{text}");

        let deletes: Vec<String> = stub
            .requests()
            .into_iter()
            .filter(|r| r.starts_with("DELETE /api/cloud/v1/token "))
            .collect();
        assert!(deletes.is_empty(), "{deletes:?}");

        let kept = cloud::load(&sys.home).unwrap_or_else(|| panic!("cloud.json should remain"));
        assert!(!kept.active);
        assert_eq!(kept.token, "sa_desktop_session_secret");
        assert_eq!(kept.graph.as_deref(), Some("work"));

        let claude_after = std::fs::read_to_string(&claude_path).unwrap_or_default();
        assert!(!claude_after.contains("sa_desktop_session_secret"));

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn logout_returns_nonzero_when_desktop_switch_to_local_fails_but_still_deactivates() {
        let sys = temp_sys("logout-desktop-switch-fail");
        let sa_dir = std::path::Path::new(&sys.home).join(".superaligned");
        std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            sa_dir.join("config.toml"),
            "listen_port = 18791\ndatabase_url = \"postgres://u@127.0.0.1:5432/x\"\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(sa_dir.join("worker.toml"), "not valid [ toml\n")
            .unwrap_or_else(|e| panic!("{e}"));

        cloud::save(
            &sys.home,
            &CloudProfile {
                url: "https://platform.superaligned.to".to_owned(),
                token: "sa_desktop_fail_case".to_owned(),
                user_email: Some("ada@example.com".to_owned()),
                active: true,
                ..CloudProfile::default()
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let out = run_logout(&[], &sys).await;
        assert_eq!(out.exit_code, 1);
        assert!(!out.err.is_empty());
        let kept = cloud::load(&sys.home).unwrap_or_else(|| panic!("cloud.json kept"));
        assert!(!kept.active);
        assert_eq!(kept.token, "sa_desktop_fail_case");

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn loopback_pkce_callback_exchanges_code_for_token() {
        let stub = serve(|req| {
            if req.starts_with("POST /api/cli/token ") {
                return (
                    200,
                    json!({
                        "token": "sa_pat_pkce_ok",
                        "tokenId": "tok_1",
                        "name": "Test CLI",
                        "user": { "id": "u1", "email": "pkce@example.com", "name": "PKCE" }
                    })
                    .to_string(),
                );
            }
            (404, "{}".to_owned())
        })
        .await;

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let port = listener
            .local_addr()
            .unwrap_or_else(|e| panic!("{e}"))
            .port();
        let state = "state_test_1234567890";
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";

        let sender = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let http = client().unwrap_or_else(|e| panic!("{e}"));
            let _ = http
                .get(format!(
                    "http://127.0.0.1:{port}/callback?code=code_abc&state={state}"
                ))
                .send()
                .await;
        });

        let code = await_loopback_code(listener, state, None, &stub.url, Duration::from_secs(5))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(code, "code_abc");
        let _ = sender.await;

        let profile = exchange_code(&stub.url, &code, verifier)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(profile.token, "sa_pat_pkce_ok");
        assert_eq!(profile.user_email.as_deref(), Some("pkce@example.com"));
        let reqs = stub.requests();
        assert!(reqs.iter().any(|r| r.contains(verifier)));
    }

    #[tokio::test]
    async fn device_login_waits_for_approval_and_slows_down_when_told() {
        let second = Duration::from_millis(20);
        let started = Instant::now();
        let (_, stub, res) = device_login(&["authorization_pending", "slow_down"], second).await;
        assert!(res.is_ok_and(|set| set.access == "access-1"));
        assert!(started.elapsed() >= second * 8, "{:?}", started.elapsed());

        let reqs = stub.requests();
        let start = reqs
            .iter()
            .find(|r| r.starts_with("POST /oauth/device "))
            .map(|r| form(r))
            .unwrap_or_default();
        assert_eq!(field(&start, "client_id"), "superaligned-cli");
        assert_eq!(field(&start, "scope"), "memory");
        assert_eq!(field(&start, "resource"), format!("{}/mcp", stub.url));
        assert_eq!(field(&start, "device_name"), "Test CLI");
        let polls: Vec<_> = reqs
            .iter()
            .filter(|r| r.starts_with("POST /oauth/token "))
            .map(|r| form(r))
            .collect();
        assert_eq!(polls.len(), 3);
        assert_eq!(field(&polls[0], "grant_type"), DEVICE_GRANT);
        assert_eq!(field(&polls[0], "device_code"), "device-1");
    }

    #[tokio::test]
    async fn device_login_ends_with_a_clear_message_when_denied_or_expired() {
        for (code, want) in [
            ("access_denied", "sign-in cancelled"),
            ("expired_token", "run `superaligned login` again"),
        ] {
            let (_, _, res) = device_login(&[code], Duration::from_millis(1)).await;
            let msg = res.err().map(login_failure).unwrap_or_default();
            assert!(msg.contains(want), "{msg}");
        }
        let pending = ["authorization_pending"; 60];
        let (_, stub, res) = device_login(&pending, Duration::from_millis(1)).await;
        assert!(
            res.err()
                .map(login_failure)
                .is_some_and(|m| m.contains("expired"))
        );
        let polls = |r: &&String| r.starts_with("POST /oauth/token ");
        assert_eq!(stub.requests().iter().filter(polls).count(), 60);
    }

    #[test]
    fn login_failure_shows_why_the_server_refused_an_approved_sign_in() {
        let msg = login_failure(OauthError::Rejected {
            code: "access_denied".to_owned(),
            detail: "Remove an unused one first.".to_owned(),
        });
        assert_eq!(msg, "sign-in failed: Remove an unused one first.");
    }

    #[tokio::test]
    async fn login_keeps_the_session_when_only_the_account_lookup_is_down() {
        for (status, kept) in [(503, true), (401, false)] {
            let (cloud, stub) = FakeCloud::start().await;
            cloud
                .me_status
                .store(status, std::sync::atomic::Ordering::SeqCst);
            let sys = temp_sys("me-down");
            let args = strs(&["--url", &stub.url, "--no-browser"]);
            let res = run_login(&args, &sys).await;
            assert_eq!(res.exit_code == 0, kept, "{status}: {:?}", res.err);
            let saved = cloud::load(&sys.home).and_then(|p| p.refresh_token);
            assert_eq!(saved.is_some(), kept, "{status}");
            let _ = std::fs::remove_dir_all(&sys.home);
        }
    }

    #[test]
    fn login_uses_the_browser_only_where_one_can_open() {
        let opens = |vars: &[(&str, &str)]| {
            let env = vars
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            has_browser(&env)
        };
        let screen = ("DISPLAY", ":0");
        assert!(opens(&[screen]));
        assert!(opens(&[("WAYLAND_DISPLAY", "wayland-0")]));
        assert!(!opens(&[
            screen,
            ("SSH_CONNECTION", "10.0.0.1 1 10.0.0.2 22")
        ]));
        assert!(!opens(&[screen, ("SSH_TTY", "/dev/pts/0")]));
        assert_eq!(opens(&[]), !cfg!(target_os = "linux"));
    }

    #[tokio::test]
    async fn logout_revokes_the_refresh_token_and_prints_no_token() {
        let (_, stub) = FakeCloud::start().await;
        let sys = temp_sys("oauth-logout");
        let profile = CloudProfile {
            url: stub.url.clone(),
            token: "access-0".to_owned(),
            refresh_token: Some("refresh-0".to_owned()),
            expires_at: Some(aclp_hooks::cloud::now_secs() + 3000),
            client_id: Some(CLIENT_ID.to_owned()),
            active: true,
            ..CloudProfile::default()
        };
        cloud::save(&sys.home, &profile).unwrap_or_else(|e| panic!("{e}"));
        for id in ["claude-code", "roo-code"] {
            let res = crate::commands::install::run_install(None, &strs(&[id]), &sys);
            assert_eq!(res.exit_code, 0, "{:?}", res.err);
        }

        let res = run_logout(&[], &sys).await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        assert!(res.err.is_empty(), "{:?}", res.err);
        assert!(cloud::load(&sys.home).is_none());
        let shown = res.out.join("\n");
        assert!(!shown.contains("access-0") && !shown.contains("refresh-0"));
        assert!(shown.contains("disconnected claude-code"), "{shown}");
        assert!(shown.contains("disconnected roo-code"), "{shown}");

        let reqs = stub.requests();
        assert!(!reqs.iter().any(|r| r.starts_with("DELETE ")));
        let sent = reqs
            .iter()
            .find(|r| r.starts_with("POST /oauth/revoke "))
            .map(|r| form(r))
            .unwrap_or_default();
        assert_eq!(field(&sent, "token"), "refresh-0");
        assert_eq!(field(&sent, "token_type_hint"), "refresh_token");
        assert_eq!(field(&sent, "client_id"), "superaligned-cli");

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn status_says_whether_learning_works_and_how_to_fix_it() {
        let sys = temp_sys("status-learning");
        let state = std::path::Path::new(&sys.home).join(".superaligned/worker");
        std::fs::create_dir_all(&state).unwrap_or_else(|e| panic!("{e}"));
        let write = |name: &str, body: &str| {
            std::fs::write(state.join(name), body).unwrap_or_else(|e| panic!("{e}"));
        };
        let turn = |session: &str| {
            json!({"session": session, "id": "t1", "role": "user", "content": "x", "at": "z"})
                .to_string()
        };
        let stub = serve(|req| {
            if req.starts_with("GET /v1/learning ") && req.contains("earer down") {
                return (503, "{}".to_owned());
            }
            if req.starts_with("GET /healthz ") && req.contains("earer flagged") {
                return (200, json!({"ok": true, "provider": "openai"}).to_string());
            }
            if req.starts_with("GET /v1/learning ") {
                let paused = req.contains("Bearer paused") || req.contains("bearer paused");
                let doc = json!({
                    "state": if paused { "paused" } else { "ready" },
                    "provider": "anthropic", "model": "claude-haiku-4-5",
                    "message": if paused { json!("Learning is paused.") } else { Value::Null },
                    "waiting": 4, "failed": if req.contains("earer lost") { 2 } else { 0 }, "last_learned_at": "2026-12-26T09:30:00.000Z",
                });
                return (200, doc.to_string());
            }
            (200, json!({"ok": true}).to_string())
        })
        .await;
        let port = Url::parse(&stub.url).ok().and_then(|u| u.port());
        let status_at = async |provider: &str, port: u16, token: &str| {
            write(
                "../worker.toml",
                &format!(
                    "server_url = \"{}\"\naclp_port = {port}\naclp_token = \"{token}\"\nprovider = \"{provider}\"\n",
                    stub.url
                ),
            );
            let res = run_status(&strs(&["--json"]), None, &sys).await;
            let doc: Value = serde_json::from_str(&res.out.join("\n")).unwrap_or_default();
            (
                doc["learning"].clone(),
                run_status(&[], None, &sys).await.out.join("\n"),
            )
        };

        let status =
            async |provider: &str| status_at(provider, port.unwrap_or_default(), "local").await;

        let (doc, _) = status("anthropic").await;
        assert_eq!(doc["state"], "ok");
        assert_eq!(doc["last_learned_at"], Value::Null);
        for provider in ["anthropic", "passthrough"] {
            let (doc, text) = status_at(provider, 1, "local").await;
            assert_eq!(doc["state"], "stopped");
            assert!(!text.contains("learning: on") && !text.contains("stored as written"));
            assert!(text.contains("superaligned start"), "{text}");
        }
        let (doc, text) = status_at("passthrough", port.unwrap_or_default(), "flagged").await;
        assert_eq!(
            (&doc["state"], &doc["provider"]),
            (&json!("ok"), &json!("openai"))
        );
        assert!(!text.contains("stored as written"), "{text}");

        write("spool.jsonl", &turn("s1"));
        write("failed.jsonl", &format!("{}\n{}\n", turn("s2"), turn("s3")));
        write(
            "learning.json",
            r#"{"last_learned_at":"2026-12-25T08:00:00.000Z","last_problem":{"at":"2026-12-26T08:00:00.000Z","message":"anthropic returned HTTP 401","provider":"anthropic"}}"#,
        );
        let (doc, text) = status("anthropic").await;
        assert_eq!(doc["state"], "problem");
        assert_eq!(doc["last_learned_at"], "2026-12-25T08:00:00.000Z");
        assert_eq!(doc["problem"], "anthropic returned HTTP 401");
        assert_eq!(doc["spool"]["spool_sessions"], 1);
        assert_eq!(doc["spool"]["failed_sessions"], 2);
        assert!(text.contains("superaligned doctor --retry"), "{text}");
        let (doc, _) = status("openai").await;
        assert_eq!(
            (&doc["state"], &doc["problem"]),
            (&json!("ok"), &Value::Null)
        );

        write(
            "learning.json",
            r#"{"last_learned_at":"2026-12-26T08:30:00.000Z","last_problem":{"at":"2026-12-26T08:00:00.000Z","message":"anthropic returned HTTP 401","provider":"anthropic"}}"#,
        );
        let (doc, _) = status("anthropic").await;
        assert_eq!(
            (&doc["state"], &doc["problem"]),
            (&json!("ok"), &Value::Null)
        );

        write(
            "learning.json",
            r#"{"last_learned_at":"2026-12-26T08:30:00.000Z","last_problem":{"at":"2026-12-26T08:45:00.000Z","message":"refused","provider":"cloud"}}"#,
        );
        let mut marked: Value = serde_json::from_str(&turn("s1")).unwrap_or_default();
        marked["cloud"] = json!(true);
        write("spool.jsonl", &format!("{}\n{marked}\n", turn("s1")));
        for (token, state, problem) in [
            ("ready", "ok", Value::Null),
            ("lost", "ok", Value::Null),
            ("paused", "problem", json!("Learning is paused.")),
        ] {
            let profile = CloudProfile {
                url: stub.url.clone(),
                token: token.to_owned(),
                active: true,
                ..CloudProfile::default()
            };
            cloud::save(&sys.home, &profile).unwrap_or_else(|e| panic!("{e}"));
            let (doc, text) = status("cloud").await;
            assert_eq!(doc["state"], state);
            assert_eq!(doc["problem"], problem);
            assert_eq!(doc["cloud"]["waiting"], 4);
            assert_eq!(doc["spool"]["spool_sessions"], 1);
            assert_eq!(doc["spool"]["failed_sessions"], 0);
            assert_eq!(doc["kept_sessions"], 3);
            assert_eq!(text.matches("superaligned config learning").count(), 1);
            assert!(!text.contains("worker retry"), "{text}");
            assert_eq!(doc["last_learned_at"], "2026-12-26T09:30:00.000Z");
            let settings = format!("{}/settings/inference", stub.url);
            assert_eq!(text.contains(&settings), token != "ready", "{text}");
            assert_eq!(
                text.contains(worker::UNTIL_FIXED),
                token == "paused",
                "{text}"
            );
        }

        let profile = CloudProfile {
            url: stub.url.clone(),
            token: "down".to_owned(),
            active: true,
            ..CloudProfile::default()
        };
        cloud::save(&sys.home, &profile).unwrap_or_else(|e| panic!("{e}"));
        let (doc, _) = status("cloud").await;
        assert_eq!(doc["state"], "problem");
        assert_eq!(doc["last_learned_at"], "2026-12-26T08:30:00.000Z");
        let (doc, text) = status_at("cloud", 1, "local").await;
        assert_eq!(doc["state"], "stopped");
        assert!(text.contains("superaligned start"), "{text}");
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn status_reports_provider_agents_and_recovery_hints_for_all_health_states() {
        let sys = temp_sys("status-matrix");
        let sa_dir = std::path::Path::new(&sys.home).join(".superaligned");
        std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));

        let srv_up = serve(|req| {
            if req.starts_with("GET /v1/health ") {
                return (200, json!({"ok": true}).to_string());
            }
            (404, "{}".to_owned())
        })
        .await;
        let wk_up = serve(|req| {
            if req.starts_with("GET /healthz ")
                && req
                    .to_ascii_lowercase()
                    .contains("authorization: bearer wk-secret-1")
            {
                return (
                    200,
                    json!({"ok": true, "provider": "anthropic", "model": "claude-haiku-4-5", "recall_failures": 3})
                        .to_string(),
                );
            }
            (401, json!({"error": "unauthorized"}).to_string())
        })
        .await;

        let srv_port = Url::parse(&srv_up.url)
            .ok()
            .and_then(|u| u.port())
            .unwrap_or(8787);
        let wk_port = Url::parse(&wk_up.url)
            .ok()
            .and_then(|u| u.port())
            .unwrap_or(8788);
        let dead_port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("{e}"));
            l.local_addr().map(|a| a.port()).unwrap_or(1)
        };

        let cfg_path = sa_dir.join("config.toml");
        let wk_path = sa_dir.join("worker.toml");
        std::fs::write(
            &cfg_path,
            format!("database_url = \"postgres://u@127.0.0.1:1/x\"\nlisten_port = {srv_port}\n"),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            &wk_path,
            format!(
                "server_url = \"{}\"\naclp_port = {wk_port}\naclp_token = \"wk-secret-1\"\nprovider = \"anthropic\"\nllm_model = \"claude-haiku-4-5\"\n",
                srv_up.url
            ),
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let c_claude = crate::commands::install::run_install(
            None,
            &strs(&["claude-code", "--url", &srv_up.url]),
            &sys,
        );
        assert_eq!(c_claude.exit_code, 0, "{:?}", c_claude.err);
        let c_pi =
            crate::commands::install::run_install(None, &strs(&["pi", "--url", &srv_up.url]), &sys);
        assert_eq!(c_pi.exit_code, 0, "{:?}", c_pi.err);

        let up_text = run_status(&[], None, &sys).await;
        assert_eq!(up_text.exit_code, 0, "{:?}", up_text.err);
        let up_joined = up_text.out.join("\n");
        assert!(
            up_joined.contains("provider: anthropic (claude-haiku-4-5)"),
            "{up_joined}"
        );
        assert!(
            up_joined.contains("agents: 2 (claude-code, pi)"),
            "{up_joined}"
        );
        assert!(
            !up_joined.contains("Start: superaligned start"),
            "{up_joined}"
        );

        let up_json = run_status(&strs(&["--json"]), None, &sys).await;
        assert_eq!(up_json.exit_code, 0);
        let doc: Value = serde_json::from_str(&up_json.out.join("\n")).unwrap_or_default();
        assert_eq!(doc["provider"], "anthropic");
        assert_eq!(doc["model"], "claude-haiku-4-5");
        assert_eq!(doc["worker"]["healthy"], true);
        assert_eq!(doc["worker"]["provider"], "anthropic");
        assert_eq!(doc["worker"]["model"], "claude-haiku-4-5");
        assert_eq!(doc["worker"]["recall_failures"], 3);
        assert!(up_joined.contains("failed recalls: 3 "), "{up_joined}");
        assert_eq!(doc["agents"], json!(["claude-code", "pi"]));

        std::fs::write(
            &wk_path,
            format!(
                "server_url = \"{}\"\naclp_port = {dead_port}\nprovider = \"anthropic\"\nllm_model = \"claude-haiku-4-5\"\n",
                srv_up.url
            ),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let srv_up_wk_down = run_status(&[], None, &sys).await;
        assert_eq!(srv_up_wk_down.exit_code, 0);
        let text2 = srv_up_wk_down.out.join("\n");
        assert!(
            text2.contains("Start: superaligned start  (or: superaligned-worker)"),
            "{text2}"
        );
        assert!(text2.contains(&worker_log_path(&sys.home)), "{text2}");
        assert!(!text2.contains(&server_log_path(&sys.home)), "{text2}");

        std::fs::write(
            &cfg_path,
            format!("database_url = \"postgres://u@127.0.0.1:1/x\"\nlisten_port = {dead_port}\n"),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            &wk_path,
            format!(
                "server_url = \"http://127.0.0.1:{dead_port}\"\naclp_port = {wk_port}\naclp_token = \"wk-secret-1\"\nprovider = \"anthropic\"\n"
            ),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let srv_down_wk_up = run_status(&[], None, &sys).await;
        assert_eq!(srv_down_wk_up.exit_code, 1);
        let text3 = srv_down_wk_up.out.join("\n");
        assert!(
            text3.contains("Start: superaligned start  (or: superaligned start --here)"),
            "{text3}"
        );
        assert!(text3.contains(&server_log_path(&sys.home)), "{text3}");
        assert!(!text3.contains(&worker_log_path(&sys.home)), "{text3}");

        std::fs::write(
            &wk_path,
            format!(
                "server_url = \"http://127.0.0.1:{dead_port}\"\naclp_port = {dead_port}\nprovider = \"anthropic\"\n"
            ),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let both_down = run_status(&[], None, &sys).await;
        assert_eq!(both_down.exit_code, 1);
        let text4 = both_down.out.join("\n");
        assert!(
            text4.contains("Start: superaligned start  (or: superaligned start --here)"),
            "{text4}"
        );
        assert!(text4.contains(&server_log_path(&sys.home)), "{text4}");
        assert!(text4.contains(&worker_log_path(&sys.home)), "{text4}");

        cloud::save(
            &sys.home,
            &CloudProfile {
                url: srv_up.url.clone(),
                token: "sa_pat_cloud".to_owned(),
                user_email: Some("cloud@example.com".to_owned()),
                active: true,
                ..CloudProfile::default()
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let cloud_wk_down = run_status(&[], None, &sys).await;
        assert_eq!(cloud_wk_down.exit_code, 0);
        let text5 = cloud_wk_down.out.join("\n");
        assert!(
            text5.contains("Start: superaligned start  (or: open the Superaligned desktop app)"),
            "{text5}"
        );
        assert!(text5.contains(&worker_log_path(&sys.home)), "{text5}");
        assert!(!text5.contains(&server_log_path(&sys.home)), "{text5}");

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn status_verbose_and_json_surface_ignored_memories_from_healthz() {
        let srv = serve(|req| {
            if req.starts_with("GET /v1/health ") {
                (200, r#"{"ok":true}"#.to_owned())
            } else {
                (404, "{}".to_owned())
            }
        })
        .await;
        let wk = serve(move |req| {
            if req.starts_with("GET /healthz ") {
                (
                    200,
                    serde_json::json!({
                        "ok": true,
                        "version": "0.7.0",
                        "provider": "passthrough",
                        "ignored_memories": [{
                            "id": "m-stale",
                            "label": "unrelated rule",
                            "injected_count": 30,
                            "used_count": 0,
                            "workspace": "web",
                            "cooling_down": true,
                            "penalty_factor": 0.25,
                            "pinned": false
                        }]
                    })
                    .to_string(),
                )
            } else {
                (404, "{}".to_owned())
            }
        })
        .await;
        let home = std::env::temp_dir().join(format!(
            "sa-status-ignored-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let sa_dir = home.join(".superaligned");
        std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
        let wk_port = wk.url.rsplit(':').next().unwrap_or("8788");
        std::fs::write(
            sa_dir.join("worker.toml"),
            format!(
                "server_url = \"{}\"\naclp_port = {wk_port}\nprovider = \"passthrough\"\n",
                srv.url
            ),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let sys = Sys {
            home: home.display().to_string(),
            cwd: home.display().to_string(),
            env: Env::new(),
        };
        let verbose = run_status(
            &["--verbose".to_owned(), "--url".to_owned(), srv.url.clone()],
            None,
            &sys,
        )
        .await;
        assert_eq!(verbose.exit_code, 0, "{:?}", verbose.err);
        let text = verbose.out.join("\n");
        assert!(text.contains("ignored memories:"), "{text}");
        assert!(text.contains("m-stale"), "{text}");
        assert!(text.contains("30x injected"), "{text}");

        let as_json = run_status(
            &["--json".to_owned(), "--url".to_owned(), srv.url.clone()],
            None,
            &sys,
        )
        .await;
        assert_eq!(as_json.exit_code, 0, "{:?}", as_json.err);
        let doc: serde_json::Value =
            serde_json::from_str(&as_json.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc["ignored_memories"][0]["id"], "m-stale");
        assert_eq!(doc["ignored_memories"][0]["cooling_down"], true);

        let _ = std::fs::remove_dir_all(&home);
    }
}

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{LlmError, TransportFuture};

pub const AUTH_URL: &str = "https://auth.openai.com/api/accounts/authorize";
pub const TOKEN_URL: &str = "https://auth.openai.com/api/accounts/oauth/token";
pub const RESOURCE: &str = "https://api.openai.com/v1";
pub const SCOPE: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
pub const DYNAMIC_CLIENT: &str = "dynamic_agent_client";
pub const AGENT_NAME: &str = "memory";
pub const STORE_FILE: &str = "chatgpt-auth.json";
pub const SIGN_IN_AGAIN: &str = "ChatGPT sign-in expired; run `bfm login chatgpt`";

const REFRESH_MARGIN_SECS: i64 = 300;
const MAX_BODY: usize = 1024 * 1024;
const MAX_REQUEST: usize = 8 * 1024;
const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub trait AccessToken: Send + Sync {
    fn token<'a>(&'a self) -> TransportFuture<'a, Result<String, LlmError>>;
}

#[derive(Clone, Debug)]
pub struct Endpoints {
    pub auth: String,
    pub token: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            auth: AUTH_URL.to_owned(),
            token: TOKEN_URL.to_owned(),
        }
    }
}

#[derive(Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Creds {
    pub client_id: String,
    pub host_id: String,
    #[serde(default)]
    pub access_token: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_at: Option<i64>,
}

impl std::fmt::Debug for Creds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Creds")
            .field("client_id", &self.client_id)
            .field("host_id", &self.host_id)
            .field("signed_in", &self.refresh_token.is_some())
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[derive(Clone, Debug)]
pub struct Store {
    path: PathBuf,
}

impl Store {
    #[must_use]
    pub fn in_dir(dir: &Path) -> Self {
        Self {
            path: dir.join(STORE_FILE),
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<Option<Creds>, LlmError> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(LlmError::message(format!(
                    "could not read the ChatGPT sign-in file: {e}"
                )));
            }
        };
        serde_json::from_str(&text).map(Some).map_err(|_| {
            LlmError::message("the ChatGPT sign-in file is not valid; run `bfm login chatgpt`")
        })
    }

    pub fn save(&self, creds: &Creds) -> Result<(), LlmError> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;

        let io = |e: std::io::Error| {
            LlmError::message(format!("could not write the ChatGPT sign-in file: {e}"))
        };
        let dir = self.path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir).map_err(io)?;
        let tmp = dir.join(format!(
            ".{STORE_FILE}.{}.tmp",
            uuid::Uuid::new_v4().simple()
        ));
        let body =
            serde_json::to_vec_pretty(creds).map_err(|e| LlmError::message(e.to_string()))?;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(io)?;
        let written = f.write_all(&body).and_then(|()| f.sync_all());
        drop(f);
        if let Err(e) = written.and_then(|()| std::fs::rename(&tmp, &self.path)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(io(e));
        }
        Ok(())
    }

    pub fn clear(&self) -> Result<bool, LlmError> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(LlmError::message(format!(
                "could not remove the ChatGPT sign-in file: {e}"
            ))),
        }
    }
}

#[must_use]
pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

#[must_use]
pub fn b64url(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |a, (i, b)| a | (u32::from(*b) << (16 - 8 * i)));
        let chars = chunk.len() + 1;
        for i in 0..chars {
            out.push(char::from(B64[((n >> (18 - 6 * i)) & 63) as usize]));
        }
    }
    out
}

#[must_use]
pub fn b64url_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0u32;
    for c in text.trim_end_matches('=').bytes() {
        let v = B64.iter().position(|b| *b == c)? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

fn random_token(n: usize) -> Result<String, LlmError> {
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf)
        .map_err(|e| LlmError::message(format!("no randomness available: {e}")))?;
    Ok(b64url(&buf))
}

#[must_use]
pub fn pkce_challenge(verifier: &str) -> String {
    b64url(&Sha256::digest(verifier.as_bytes()))
}

#[must_use]
pub fn authorize_url(
    ep: &Endpoints,
    client_id: &str,
    host_id: &str,
    redirect: &str,
    state: &str,
    nonce: &str,
    challenge: &str,
) -> String {
    let mut q = url::form_urlencoded::Serializer::new(String::new());
    q.append_pair("response_type", "code")
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect)
        .append_pair("scope", SCOPE)
        .append_pair("resource", RESOURCE)
        .append_pair("state", state)
        .append_pair("nonce", nonce)
        .append_pair("code_challenge_method", "S256")
        .append_pair("code_challenge", challenge)
        .append_pair("ext_agent_host_id", host_id);
    if client_id == DYNAMIC_CLIENT {
        q.append_pair("agent_name_hint", AGENT_NAME);
    }
    format!("{}?{}", ep.auth, q.finish())
}

#[derive(Debug, PartialEq, Eq)]
pub struct Callback {
    pub code: String,
    pub client_id: Option<String>,
}

pub fn parse_callback(target: &str, state: &str) -> Result<Callback, String> {
    let url = url::Url::parse(&format!("http://127.0.0.1{target}"))
        .map_err(|_| "malformed callback".to_owned())?;
    let get = |k: &str| {
        url.query_pairs()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.into_owned())
    };
    if let Some(err) = get("error") {
        return Err(format!("sign-in refused: {err}"));
    }
    if get("state").as_deref() != Some(state) {
        return Err("sign-in callback state did not match".to_owned());
    }
    let code = get("code")
        .filter(|c| !c.is_empty())
        .ok_or("sign-in callback carried no code")?;
    Ok(Callback {
        code,
        client_id: get("client_id").filter(|c| !c.is_empty()),
    })
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Identity {
    pub email: Option<String>,
    pub nonce: Option<String>,
}

#[must_use]
pub fn id_claims(id_token: &str) -> Identity {
    let claims = id_token
        .split('.')
        .nth(1)
        .and_then(b64url_decode)
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
    let text = |k: &str| {
        claims
            .as_ref()
            .and_then(|c| c.get(k))
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    };
    Identity {
        email: text("email"),
        nonce: text("nonce"),
    }
}

#[derive(Deserialize)]
struct TokenRes {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
}

async fn read_capped(mut res: reqwest::Response) -> Result<Vec<u8>, LlmError> {
    let mut buf = Vec::new();
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|e| LlmError::message(e.without_url().to_string()))?
    {
        if buf.len() + chunk.len() > MAX_BODY {
            return Err(LlmError::message(
                "the sign-in server's response is too large",
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

async fn post_form(
    http: &reqwest::Client,
    url: &str,
    pairs: &[(&str, &str)],
) -> Result<TokenRes, LlmError> {
    let form = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish();
    let res = http
        .post(url)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("accept", "application/json")
        .body(form)
        .send()
        .await
        .map_err(|e| {
            LlmError::message(format!(
                "could not reach the ChatGPT sign-in server: {}",
                e.without_url()
            ))
        })?;
    let status = res.status();
    let body = read_capped(res).await?;
    if status.is_success() {
        return serde_json::from_slice(&body).map_err(|_| {
            LlmError::message("the ChatGPT sign-in server returned an unreadable token response")
        });
    }
    let code = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned))
        .unwrap_or_default();
    Err(LlmError::message(format!(
        "the ChatGPT sign-in server answered {}{}",
        status.as_u16(),
        if code.is_empty() {
            String::new()
        } else {
            format!(" ({code})")
        }
    )))
}

fn is_invalid_grant(e: &LlmError) -> bool {
    e.message.contains("(invalid_grant)")
}

fn apply(creds: &mut Creds, t: TokenRes) -> Option<String> {
    creds.expires_at = Some(now_secs() + t.expires_in.unwrap_or(3600));
    creds.access_token = Some(t.access_token);
    if t.refresh_token.is_some() {
        creds.refresh_token = t.refresh_token;
    }
    t.id_token
}

pub struct ChatGptTokens {
    store: Store,
    http: reqwest::Client,
    ep: Endpoints,
    refresh_lock: tokio::sync::Mutex<()>,
}

impl ChatGptTokens {
    #[must_use]
    pub fn new(store: Store, http: reqwest::Client, ep: Endpoints) -> Self {
        Self {
            store,
            http,
            ep,
            refresh_lock: tokio::sync::Mutex::new(()),
        }
    }

    fn fresh(c: &Creds) -> Option<String> {
        match (&c.access_token, c.expires_at) {
            (Some(t), Some(at)) if at - now_secs() > REFRESH_MARGIN_SECS => Some(t.clone()),
            _ => None,
        }
    }

    async fn current(&self) -> Result<String, LlmError> {
        let mut creds = self
            .store
            .load()?
            .ok_or_else(|| LlmError::message(SIGN_IN_AGAIN))?;
        if let Some(t) = Self::fresh(&creds) {
            return Ok(t);
        }
        let _held = self.refresh_lock.lock().await;
        creds = self
            .store
            .load()?
            .ok_or_else(|| LlmError::message(SIGN_IN_AGAIN))?;
        if let Some(t) = Self::fresh(&creds) {
            return Ok(t);
        }
        let refresh = creds
            .refresh_token
            .clone()
            .ok_or_else(|| LlmError::message(SIGN_IN_AGAIN))?;
        let res = post_form(
            &self.http,
            &self.ep.token,
            &[
                ("grant_type", "refresh_token"),
                ("client_id", &creds.client_id),
                ("refresh_token", &refresh),
                ("resource", RESOURCE),
            ],
        )
        .await;
        match res {
            Ok(t) => {
                apply(&mut creds, t);
                self.store.save(&creds)?;
                creds
                    .access_token
                    .ok_or_else(|| LlmError::message(SIGN_IN_AGAIN))
            }
            Err(e) if is_invalid_grant(&e) => {
                creds.access_token = None;
                creds.refresh_token = None;
                creds.expires_at = None;
                self.store.save(&creds)?;
                Err(LlmError::message(SIGN_IN_AGAIN))
            }
            Err(e) => Err(e),
        }
    }
}

impl AccessToken for ChatGptTokens {
    fn token<'a>(&'a self) -> TransportFuture<'a, Result<String, LlmError>> {
        Box::pin(self.current())
    }
}

#[must_use]
pub fn status(creds: Option<&Creds>) -> String {
    match creds {
        Some(c) if c.refresh_token.is_some() => match c.expires_at {
            Some(at) if at > now_secs() => format!(
                "signed in, access token valid for {} min",
                (at - now_secs()) / 60
            ),
            _ => "signed in, access token will refresh on the next call".to_owned(),
        },
        _ => "not signed in; run `bfm login chatgpt`".to_owned(),
    }
}

pub async fn list_models(
    tokens: &dyn AccessToken,
    http: &reqwest::Client,
    base_url: &str,
) -> Result<Vec<String>, LlmError> {
    let token = tokens.token().await?;
    let res = http
        .get(format!("{}/models", base_url.trim_end_matches('/')))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| LlmError::message(format!("models request failed: {}", e.without_url())))?;
    let code = res.status();
    if !code.is_success() {
        return Err(LlmError::message(format!("models request answered {code}")));
    }
    let body: serde_json::Value = res.json().await.map_err(|e| {
        LlmError::message(format!("models response was not JSON: {}", e.without_url()))
    })?;
    Ok(body
        .get("models")
        .and_then(|m| m.as_array())
        .into_iter()
        .flatten()
        .filter(|m| m.get("visibility").and_then(|v| v.as_str()) == Some("list"))
        .filter_map(|m| m.get("slug").and_then(|v| v.as_str()).map(str::to_owned))
        .collect())
}

async fn wait_callback(
    listener: tokio::net::TcpListener,
    state: &str,
) -> Result<Callback, LlmError> {
    loop {
        let (mut sock, _) = listener
            .accept()
            .await
            .map_err(|e| LlmError::message(format!("sign-in listener failed: {e}")))?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < MAX_REQUEST {
            match sock.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
        let head = String::from_utf8_lossy(&buf).into_owned();
        let line = head.lines().next().unwrap_or_default();
        let mut parts = line.split(' ');
        let target = match (parts.next(), parts.next()) {
            (Some("GET"), Some(t)) if t.split('?').next() == Some("/auth/callback") => t.to_owned(),
            _ => {
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    )
                    .await;
                continue;
            }
        };
        let result = parse_callback(&target, state);
        let (status, msg) = match &result {
            Ok(_) => ("200 OK", "Signed in. You can close this tab."),
            Err(_) => ("400 Bad Request", "Sign-in failed. Return to the terminal."),
        };
        let page = format!("<!doctype html><meta charset=utf-8><title>memory</title><p>{msg}</p>");
        let _ = sock
            .write_all(
                format!(
                    "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{page}",
                    page.len()
                )
                .as_bytes(),
            )
            .await;
        return result.map_err(LlmError::message);
    }
}

pub struct LoginOpts<'a> {
    pub store: &'a Store,
    pub http: &'a reqwest::Client,
    pub ep: &'a Endpoints,
    pub open: Arc<dyn Fn(&str) + Send + Sync>,
    pub timeout: Duration,
}

pub async fn login(opts: LoginOpts<'_>) -> Result<Identity, LlmError> {
    let mut creds = match opts.store.load()? {
        Some(c) => c,
        None => Creds {
            client_id: DYNAMIC_CLIENT.to_owned(),
            host_id: format!("urn:uuid:{}", uuid::Uuid::new_v4()),
            ..Creds::default()
        },
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| LlmError::message(format!("could not open the sign-in listener: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| LlmError::message(e.to_string()))?
        .port();
    let redirect = format!("http://127.0.0.1:{port}/auth/callback");
    let verifier = random_token(48)?;
    let state = random_token(24)?;
    let nonce = random_token(24)?;
    let url = authorize_url(
        opts.ep,
        &creds.client_id,
        &creds.host_id,
        &redirect,
        &state,
        &nonce,
        &pkce_challenge(&verifier),
    );
    (opts.open)(&url);
    let cb = tokio::time::timeout(opts.timeout, wait_callback(listener, &state))
        .await
        .map_err(|_| LlmError::message("sign-in timed out"))??;
    if let Some(id) = cb.client_id {
        creds.client_id = id;
    }
    let t = post_form(
        opts.http,
        &opts.ep.token,
        &[
            ("grant_type", "authorization_code"),
            ("client_id", &creds.client_id),
            ("code", &cb.code),
            ("code_verifier", &verifier),
            ("redirect_uri", &redirect),
            ("resource", RESOURCE),
        ],
    )
    .await?;
    let id = id_claims(&apply(&mut creds, t).unwrap_or_default());
    if id.nonce.as_deref().is_some_and(|n| n != nonce) {
        return Err(LlmError::message("sign-in nonce did not match"));
    }
    if creds.refresh_token.is_none() {
        return Err(LlmError::message(
            "the sign-in server issued no refresh token",
        ));
    }
    opts.store.save(&creds)?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn client() -> reqwest::Client {
        crate::tls::install_crypto_provider();
        reqwest::Client::new()
    }

    type Handler = Arc<dyn Fn(&str) -> (u16, String) + Send + Sync>;

    async fn serve(handler: Handler) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else {
                    return;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = s.read(&mut chunk).await.unwrap_or(0);
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    if let Some(i) = text.find("\r\n\r\n") {
                        let len = text[..i]
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if buf.len() >= i + 4 + len || n == 0 {
                            break;
                        }
                    } else if n == 0 {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&buf).into_owned();
                let body = text.split("\r\n\r\n").nth(1).unwrap_or_default().to_owned();
                log.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(body.clone());
                let (code, out) = handler(&body);
                let _ = s
                    .write_all(
                        format!(
                            "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{out}",
                            out.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        (format!("http://{addr}/token"), seen)
    }

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "memory-chatgpt-{tag}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&p).unwrap_or_else(|e| panic!("{e}"));
        p
    }

    fn creds(expires_at: i64) -> Creds {
        Creds {
            client_id: "oaiapp_x".to_owned(),
            host_id: "urn:uuid:h".to_owned(),
            access_token: Some("old-access".to_owned()),
            refresh_token: Some("old-refresh".to_owned()),
            expires_at: Some(expires_at),
        }
    }

    fn jwt(claims: &str) -> String {
        format!("{}.{}.sig", b64url(b"{}"), b64url(claims.as_bytes()))
    }

    #[test]
    fn the_pkce_challenge_matches_the_rfc_vector() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn base64url_round_trips() {
        for n in 0..9 {
            let bytes: Vec<u8> = (0..n).map(|i| (i * 37 + 11) as u8).collect();
            assert_eq!(b64url_decode(&b64url(&bytes)), Some(bytes));
        }
    }

    #[test]
    fn the_authorize_url_carries_every_parameter() {
        let ep = Endpoints::default();
        let url = authorize_url(
            &ep,
            DYNAMIC_CLIENT,
            "urn:uuid:h",
            "http://127.0.0.1:5000/auth/callback",
            "S",
            "N",
            "C",
        );
        let u = url::Url::parse(&url).unwrap_or_else(|e| panic!("{e}"));
        let q: std::collections::HashMap<_, _> = u.query_pairs().into_owned().collect();
        assert_eq!(u.as_str().split('?').next(), Some(AUTH_URL));
        assert_eq!(q["response_type"], "code");
        assert_eq!(q["client_id"], DYNAMIC_CLIENT);
        assert_eq!(q["redirect_uri"], "http://127.0.0.1:5000/auth/callback");
        assert_eq!(q["scope"], SCOPE);
        assert_eq!(q["resource"], RESOURCE);
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["code_challenge"], "C");
        assert_eq!(q["state"], "S");
        assert_eq!(q["nonce"], "N");
        assert_eq!(q["ext_agent_host_id"], "urn:uuid:h");
        assert_eq!(q["agent_name_hint"], AGENT_NAME);
        let issued = authorize_url(&ep, "oaiapp_x", "urn:uuid:h", "r", "S", "N", "C");
        assert!(!issued.contains("agent_name_hint"));
    }

    #[test]
    fn a_callback_is_checked_for_state_error_and_code() {
        let ok = parse_callback("/auth/callback?code=c1&state=S&client_id=oaiapp_9", "S");
        assert_eq!(
            ok,
            Ok(Callback {
                code: "c1".to_owned(),
                client_id: Some("oaiapp_9".to_owned())
            })
        );
        assert!(parse_callback("/auth/callback?code=c1&state=Z", "S").is_err());
        assert!(parse_callback("/auth/callback?code=c1", "S").is_err());
        assert!(parse_callback("/auth/callback?state=S", "S").is_err());
        let denied = parse_callback("/auth/callback?error=access_denied&state=S", "S");
        assert_eq!(denied, Err("sign-in refused: access_denied".to_owned()));
    }

    #[test]
    fn the_store_is_private_atomic_and_round_trips() {
        let dir = tmp("store");
        let store = Store::in_dir(&dir);
        assert_eq!(store.load().unwrap_or_else(|e| panic!("{e}")), None);
        store.save(&creds(5)).unwrap_or_else(|e| panic!("{e}"));
        store.save(&creds(6)).unwrap_or_else(|e| panic!("{e}"));

        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(store.path())
            .unwrap_or_else(|e| panic!("{e}"))
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("{e}"))
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names.len(), 1);
        assert_eq!(
            store.load().unwrap_or_else(|e| panic!("{e}")),
            Some(creds(6))
        );
        assert!(store.clear().unwrap_or_else(|e| panic!("{e}")));
        assert!(!store.clear().unwrap_or_else(|e| panic!("{e}")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn debug_output_never_shows_a_token() {
        let shown = format!("{:?}", creds(1));
        assert!(!shown.contains("old-access") && !shown.contains("old-refresh"));
    }

    #[tokio::test]
    async fn a_valid_token_is_returned_without_a_call() {
        let dir = tmp("valid");
        let store = Store::in_dir(&dir);
        store
            .save(&creds(now_secs() + 3000))
            .unwrap_or_else(|e| panic!("{e}"));
        let (url, seen) = serve(Arc::new(|_| (500, String::new()))).await;
        let t = ChatGptTokens::new(
            store,
            client(),
            Endpoints {
                auth: String::new(),
                token: url,
            },
        );
        assert_eq!(
            t.token().await.unwrap_or_else(|e| panic!("{}", e.message)),
            "old-access"
        );
        assert!(seen.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_near_expiry_token_refreshes_once_and_the_refresh_token_rotates() {
        let dir = tmp("rotate");
        let store = Store::in_dir(&dir);
        store
            .save(&creds(now_secs() + 60))
            .unwrap_or_else(|e| panic!("{e}"));
        let (url, seen) = serve(Arc::new(|_| {
            (
                200,
                r#"{"access_token":"new-access","refresh_token":"new-refresh","expires_in":3600}"#
                    .to_owned(),
            )
        }))
        .await;
        let t = Arc::new(ChatGptTokens::new(
            store.clone(),
            client(),
            Endpoints {
                auth: String::new(),
                token: url,
            },
        ));
        let (a, b) = tokio::join!(t.token(), t.token());
        assert_eq!(a.unwrap_or_else(|e| panic!("{}", e.message)), "new-access");
        assert_eq!(b.unwrap_or_else(|e| panic!("{}", e.message)), "new-access");

        let bodies = seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(bodies.len(), 1);
        assert!(bodies[0].contains("grant_type=refresh_token"));
        assert!(bodies[0].contains("refresh_token=old-refresh"));
        assert!(bodies[0].contains("client_id=oaiapp_x"));
        let saved = store
            .load()
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_default();
        assert_eq!(saved.refresh_token.as_deref(), Some("new-refresh"));
        assert_eq!(saved.access_token.as_deref(), Some("new-access"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn invalid_grant_clears_the_tokens_and_asks_to_sign_in_again() {
        let dir = tmp("grant");
        let store = Store::in_dir(&dir);
        store
            .save(&creds(now_secs() + 10))
            .unwrap_or_else(|e| panic!("{e}"));
        let (url, _) = serve(Arc::new(|_| {
            (400, r#"{"error":"invalid_grant"}"#.to_owned())
        }))
        .await;
        let t = ChatGptTokens::new(
            store.clone(),
            client(),
            Endpoints {
                auth: String::new(),
                token: url,
            },
        );
        let err = t.token().await.err().map(|e| e.message).unwrap_or_default();
        assert_eq!(err, SIGN_IN_AGAIN);
        let saved = store
            .load()
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_default();
        assert_eq!((saved.access_token, saved.refresh_token), (None, None));
        assert_eq!(saved.client_id, "oaiapp_x");
        let again = t.token().await.err().map(|e| e.message).unwrap_or_default();
        assert_eq!(again, SIGN_IN_AGAIN);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_server_error_keeps_the_tokens_and_never_echoes_the_body() {
        let dir = tmp("down");
        let store = Store::in_dir(&dir);
        store
            .save(&creds(now_secs() + 10))
            .unwrap_or_else(|e| panic!("{e}"));
        let (url, _) = serve(Arc::new(|_| (503, "secret-body-text".to_owned()))).await;
        let t = ChatGptTokens::new(
            store.clone(),
            client(),
            Endpoints {
                auth: String::new(),
                token: url,
            },
        );
        let err = t.token().await.err().map(|e| e.message).unwrap_or_default();
        assert!(
            err.contains("503") && !err.contains("secret-body-text"),
            "{err}"
        );
        let kept = store
            .load()
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_default();
        assert_eq!(kept.refresh_token.as_deref(), Some("old-refresh"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_full_sign_in_stores_the_issued_client_and_reports_the_email() {
        let dir = tmp("login");
        let store = Store::in_dir(&dir);
        let nonce = Arc::new(Mutex::new(String::new()));
        let n = Arc::clone(&nonce);
        let (url, seen) = serve(Arc::new(move |_| {
            let nonce = n.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let idt = jwt(&format!(r#"{{"email":"a@b.test","nonce":"{nonce}"}}"#));
            (200, format!(r#"{{"access_token":"acc","refresh_token":"ref","id_token":"{idt}","expires_in":3600}}"#))
        }))
        .await;
        let n2 = Arc::clone(&nonce);
        let open: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |u: &str| {
            let parsed = url::Url::parse(u).unwrap_or_else(|e| panic!("{e}"));
            let q: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
            *n2.lock().unwrap_or_else(|e| e.into_inner()) = q["nonce"].clone();
            let cb = format!(
                "{}?code=the-code&state={}&client_id=oaiapp_issued",
                q["redirect_uri"], q["state"]
            );
            tokio::spawn(async move {
                let _ = client().get(cb).send().await;
            });
        });
        let id = login(LoginOpts {
            store: &store,
            http: &client(),
            ep: &Endpoints {
                auth: "https://auth.test/authorize".to_owned(),
                token: url,
            },
            open,
            timeout: Duration::from_secs(10),
        })
        .await
        .unwrap_or_else(|e| panic!("{}", e.message));
        assert_eq!(id.email.as_deref(), Some("a@b.test"));

        let saved = store
            .load()
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_default();
        assert_eq!(saved.client_id, "oaiapp_issued");
        assert!(saved.host_id.starts_with("urn:uuid:"));
        assert_eq!(saved.refresh_token.as_deref(), Some("ref"));
        let body = seen.lock().unwrap_or_else(|e| e.into_inner())[0].clone();
        assert!(
            body.contains("grant_type=authorization_code")
                && body.contains("code=the-code")
                && body.contains("code_verifier=")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_nonce_mismatch_in_the_id_token_fails_the_sign_in() {
        let dir = tmp("nonce");
        let store = Store::in_dir(&dir);
        let (url, _) = serve(Arc::new(|_| {
            let idt = jwt(r#"{"email":"a@b.test","nonce":"other"}"#);
            (
                200,
                format!(r#"{{"access_token":"acc","refresh_token":"ref","id_token":"{idt}"}}"#),
            )
        }))
        .await;
        let open: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|u: &str| {
            let parsed = url::Url::parse(u).unwrap_or_else(|e| panic!("{e}"));
            let q: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
            let cb = format!("{}?code=c&state={}", q["redirect_uri"], q["state"]);
            tokio::spawn(async move {
                let _ = client().get(cb).send().await;
            });
        });
        let err = login(LoginOpts {
            store: &store,
            http: &client(),
            ep: &Endpoints {
                auth: "https://auth.test/authorize".to_owned(),
                token: url,
            },
            open,
            timeout: Duration::from_secs(10),
        })
        .await
        .err()
        .map(|e| e.message)
        .unwrap_or_default();
        assert_eq!(err, "sign-in nonce did not match");
        assert_eq!(store.load().unwrap_or_else(|e| panic!("{e}")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_status_line_reflects_the_store() {
        assert!(status(None).starts_with("not signed in"));
        assert!(
            status(Some(&creds(now_secs() + 3600))).starts_with("signed in, access token valid")
        );
        assert!(status(Some(&creds(now_secs() - 5))).contains("will refresh"));
    }
}

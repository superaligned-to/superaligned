use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bfm_engine::core::compat::{Env, state_dir};
use chrono::{DateTime, Utc};
use ring::signature::{self, ECDSA_P256_SHA256_FIXED, RSA_PKCS1_2048_8192_SHA256};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use url::Url;
use uuid::Uuid;

use crate::http::{client, failure_text};
use crate::private_file::write_private;

pub const OPENAI_ISSUER: &str = "https://auth.openai.com";
pub const OPENAI_AUTHORIZE_URL: &str = "https://auth.openai.com/api/accounts/authorize";
pub const OPENAI_TOKEN_URL: &str = "https://auth.openai.com/api/accounts/oauth/token";
pub const OPENAI_REVOKE_URL: &str = "https://auth.openai.com/api/accounts/oauth/revoke";
pub const OPENAI_JWKS_URL: &str = "https://auth.openai.com/.well-known/jwks.json";
pub const OPENAI_API_BASE: &str = "https://api.openai.com/v1";
pub const OPENAI_RESOURCE: &str = "https://api.openai.com/v1";
pub const DYNAMIC_AGENT_CLIENT_ID: &str = "dynamic_agent_client";
pub const AGENT_NAME_HINT: &str = "Superaligned";
pub const CHATGPT_PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
pub const CHATGPT_SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
pub const CALLBACK_PATH: &str = "/auth/callback";

const REFRESH_SKEW_SECS: i64 = 120;
const CLOCK_SKEW_SECS: i64 = 30;
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const LOCK_WAIT_STEP: Duration = Duration::from_millis(25);
const LOCK_MAX_WAIT: Duration = Duration::from_secs(5);
const MAX_ERROR_DETAIL_CHARS: usize = 240;

const BASE64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

pub fn validate_endpoint_url(label: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let parsed = Url::parse(trimmed).map_err(|e| format!("invalid {label} URL: {e}"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!("{label} must not embed credentials"));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| format!("{label} must include a host"))?;
    match parsed.scheme() {
        "https" => Ok(trimmed.to_owned()),
        "http" if is_loopback_host(host) => Ok(trimmed.to_owned()),
        other => Err(format!(
            "{label} must use https:// (http:// is allowed only for loopback hosts, got {other}://{host})"
        )),
    }
}

fn origin_of(raw: &str) -> Option<String> {
    let u = Url::parse(raw.trim()).ok()?;
    let host = u.host_str()?;
    let port = u.port().map_or_else(String::new, |p| format!(":{p}"));
    Some(format!("{}://{}{}", u.scheme(), host.to_ascii_lowercase(), port))
}

pub fn validate_issued_client_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        return Err("ChatGPT callback returned an invalid client_id length".to_owned());
    }
    if trimmed == DYNAMIC_AGENT_CLIENT_ID {
        return Err("ChatGPT callback did not issue a concrete client_id".to_owned());
    }
    if !trimmed.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("ChatGPT callback returned a malformed client_id".to_owned());
    }
    Ok(trimmed.to_owned())
}

pub fn sanitize_upstream_error(raw: &str, secrets: &[&str]) -> String {
    let mut out = raw.to_owned();
    for secret in secrets {
        if !secret.is_empty() {
            out = out.replace(secret, "[REDACTED]");
        }
    }
    let lower = out.to_ascii_lowercase();
    let mut cleaned = String::with_capacity(out.len());
    let mut cursor = 0;
    while let Some(rel) = lower[cursor..].find("bearer ") {
        let idx = cursor + rel;
        cleaned.push_str(&out[cursor..idx]);
        cleaned.push_str("Bearer [REDACTED]");
        let mut end = idx + "bearer ".len();
        while end < out.len() {
            let ch = out[end..].chars().next().unwrap_or(' ');
            if ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | '}' | ')') {
                break;
            }
            end += ch.len_utf8();
        }
        cursor = end;
    }
    cleaned.push_str(&out[cursor..]);
    let collapsed: String = cleaned
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = collapsed.trim();
    if trimmed.chars().count() > MAX_ERROR_DETAIL_CHARS {
        let mut s: String = trimmed.chars().take(MAX_ERROR_DETAIL_CHARS).collect();
        s.push_str("...");
        s
    } else {
        trimmed.to_owned()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatGptEndpoints {
    pub issuer: String,
    pub authorize: String,
    pub token: String,
    pub revoke: String,
    pub jwks: String,
    pub api_base: String,
    pub resource: String,
}

impl ChatGptEndpoints {
    #[must_use]
    pub fn production() -> Self {
        Self {
            issuer: OPENAI_ISSUER.to_owned(),
            authorize: OPENAI_AUTHORIZE_URL.to_owned(),
            token: OPENAI_TOKEN_URL.to_owned(),
            revoke: OPENAI_REVOKE_URL.to_owned(),
            jwks: OPENAI_JWKS_URL.to_owned(),
            api_base: OPENAI_API_BASE.to_owned(),
            resource: OPENAI_RESOURCE.to_owned(),
        }
    }

    pub fn from_env(env: &Env) -> Result<Self, String> {
        let mut out = Self::production();
        if let Some(raw) = env
            .get("SUPERALIGNED_CHATGPT_ISSUER")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let base = validate_endpoint_url("SUPERALIGNED_CHATGPT_ISSUER", raw)?;
            out.issuer.clone_from(&base);
            out.authorize = format!("{base}/api/accounts/authorize");
            out.token = format!("{base}/api/accounts/oauth/token");
            out.revoke = format!("{base}/api/accounts/oauth/revoke");
            out.jwks = format!("{base}/.well-known/jwks.json");
        }
        if let Some(raw) = env
            .get("SUPERALIGNED_CHATGPT_API_BASE")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let base = validate_endpoint_url("SUPERALIGNED_CHATGPT_API_BASE", raw)?;
            out.api_base.clone_from(&base);
            out.resource = base;
        }
        Ok(out)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InferenceStore {
    #[serde(default)]
    pub chatgpt: ChatGptStore,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatGptStore {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile_id: Option<String>,
    #[serde(default)]
    pub profiles: Vec<ChatGptProfile>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatGptProfile {
    pub id: String,
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default)]
    pub sharing_eligible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

impl ChatGptProfile {
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.access_token
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty())
    }

    #[must_use]
    pub fn eligibility_reason(&self) -> Option<String> {
        if !self.is_connected() {
            return Some("not connected".to_owned());
        }
        if self.sharing_eligible {
            return None;
        }
        if self
            .plan
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case("free"))
        {
            return Some(
                "ChatGPT Free accounts are not eligible for direct plan usage; upgrade to Plus/Pro or use an API key"
                    .to_owned(),
            );
        }
        Some(
            "ChatGPT plan usage scope (chatgpt.tokens.use.direct) was not granted; reconnect and approve plan usage, or use an API key"
                .to_owned(),
        )
    }

    #[must_use]
    pub fn needs_refresh(&self, now_secs: i64) -> bool {
        let Some(raw) = self.expires_at.as_deref() else {
            return false;
        };
        let Ok(dt) = DateTime::parse_from_rfc3339(raw) else {
            return true;
        };
        dt.timestamp() <= now_secs + REFRESH_SKEW_SECS
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredModel {
    pub slug: String,
    pub display_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedIdentity {
    pub sub: String,
    pub email: Option<String>,
    pub name: Option<String>,
    pub plan: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenExchangeResponse {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
    pub expires_in: Option<i64>,
    pub scope: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisconnectOutcome {
    pub had_connection: bool,
    pub remote_revoked: Option<bool>,
    pub profile_removed: bool,
}

#[must_use]
pub fn inference_store_path(home: &str) -> PathBuf {
    Path::new(&state_dir(home)).join("inference.json")
}

#[must_use]
pub fn inference_lock_path(home: &str) -> PathBuf {
    Path::new(&state_dir(home)).join("inference.lock")
}

pub struct StoreLock {
    _file: File,
}

pub fn acquire_store_lock(home: &str) -> Result<StoreLock, String> {
    let path = inference_lock_path(home);
    if let Some(parent) = path.parent() {
        crate::platform::create_private_dir(parent)
            .map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let mut opts = crate::platform::private_opts();
    opts.read(true).write(true).create(true).truncate(false);
    let file = opts
        .open(&path)
        .map_err(|e| format!("open lock {}: {e}", path.display()))?;
    let deadline = std::time::Instant::now() + LOCK_MAX_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(StoreLock { _file: file }),
            Err(TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    return Err(format!(
                        "timed out waiting for inference credential lock {}",
                        path.display()
                    ));
                }
                std::thread::sleep(LOCK_WAIT_STEP);
            }
            Err(TryLockError::Error(e)) => {
                return Err(format!("lock {}: {e}", path.display()));
            }
        }
    }
}

pub async fn acquire_store_lock_async(home: &str) -> Result<StoreLock, String> {
    let owned = home.to_owned();
    tokio::task::spawn_blocking(move || acquire_store_lock(&owned))
        .await
        .map_err(|e| format!("inference lock task failed: {e}"))?
}

#[must_use]
pub fn load_store(home: &str) -> InferenceStore {
    let path = inference_store_path(home);
    let Ok(raw) = std::fs::read_to_string(path) else {
        return InferenceStore::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn save_store(home: &str, store: &InferenceStore) -> Result<PathBuf, String> {
    let path = inference_store_path(home);
    if let Some(parent) = path.parent() {
        crate::platform::create_private_dir(parent)
            .map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let body = serde_json::to_string_pretty(store)
        .map_err(|e| format!("serialize inference store: {e}"))?;
    let target = path.to_string_lossy().into_owned();
    write_private(&target, &format!("{body}\n"))
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(path)
}

pub fn ensure_host_id(home: &str) -> Result<String, String> {
    let _lock = acquire_store_lock(home)?;
    let mut store = load_store(home);
    if let Some(existing) = store
        .chatgpt
        .host_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(existing.to_owned());
    }
    let host_id = format!("urn:uuid:{}", Uuid::new_v4());
    store.chatgpt.host_id = Some(host_id.clone());
    save_store(home, &store)?;
    Ok(host_id)
}

#[must_use]
pub fn active_chatgpt_profile(store: &InferenceStore) -> Option<&ChatGptProfile> {
    if let Some(active_id) = store.chatgpt.active_profile_id.as_deref()
        && let Some(found) = store.chatgpt.profiles.iter().find(|p| p.id == active_id)
    {
        return Some(found);
    }
    store.chatgpt.profiles.first()
}

pub fn base64url_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = (u32::from(input[i]) << 16)
            | (u32::from(input[i + 1]) << 8)
            | u32::from(input[i + 2]);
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

pub fn base64url_decode(input: &str) -> Result<Vec<u8>, String> {
    let trimmed = input.trim_end_matches('=');
    let mut vals = Vec::with_capacity(trimmed.len());
    for b in trimmed.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return Err("invalid base64url character".to_owned()),
        };
        vals.push(v);
    }
    if vals.len() % 4 == 1 {
        return Err("invalid base64url length".to_owned());
    }
    let mut out = Vec::with_capacity(vals.len() * 3 / 4);
    let mut i = 0;
    while i + 4 <= vals.len() {
        let n = (u32::from(vals[i]) << 18)
            | (u32::from(vals[i + 1]) << 12)
            | (u32::from(vals[i + 2]) << 6)
            | u32::from(vals[i + 3]);
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
        i += 4;
    }
    let rem = vals.len() - i;
    if rem == 2 {
        let n = (u32::from(vals[i]) << 18) | (u32::from(vals[i + 1]) << 12);
        out.push(((n >> 16) & 0xff) as u8);
    } else if rem == 3 {
        let n = (u32::from(vals[i]) << 18)
            | (u32::from(vals[i + 1]) << 12)
            | (u32::from(vals[i + 2]) << 6);
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
    }
    Ok(out)
}

#[must_use]
pub fn random_token_32() -> String {
    let mut out = [0u8; 32];
    out[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    out[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    base64url_encode(&out)
}

#[must_use]
pub fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64url_encode(&digest)
}

pub fn ct_eq(left: &str, right: &str) -> bool {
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

#[must_use]
pub fn has_plan_usage_scope(scope: Option<&str>) -> bool {
    scope.is_some_and(|s| s.split_whitespace().any(|part| part == CHATGPT_PLAN_SCOPE))
}

#[must_use]
pub fn scope_from_access_token_claims(access_token: &str) -> Option<String> {
    let part = access_token.split('.').nth(1)?;
    let bytes = base64url_decode(part).ok()?;
    let val: Value = serde_json::from_slice(&bytes).ok()?;
    val.get("scope")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

#[must_use]
pub fn evaluate_sharing_eligibility(
    granted_scope: Option<&str>,
    access_token: &str,
    plan: Option<&str>,
) -> (Option<String>, bool) {
    let effective_scope = granted_scope
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| scope_from_access_token_claims(access_token));
    let scope_ok = has_plan_usage_scope(effective_scope.as_deref());
    let is_free = plan.is_some_and(|p| p.eq_ignore_ascii_case("free"));
    (effective_scope, scope_ok && !is_free)
}

#[derive(Clone, Debug)]
pub struct AuthorizeUrlParams<'a> {
    pub endpoints: &'a ChatGptEndpoints,
    pub issued_client_id: Option<&'a str>,
    pub host_id: &'a str,
    pub redirect_uri: &'a str,
    pub state: &'a str,
    pub nonce: &'a str,
    pub code_challenge: &'a str,
    pub id_token_hint: Option<&'a str>,
    pub login_hint: Option<&'a str>,
}

pub fn build_authorize_url(params: &AuthorizeUrlParams<'_>) -> Result<String, String> {
    let mut url = url::Url::parse(&params.endpoints.authorize)
        .map_err(|e| format!("invalid authorize URL: {e}"))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code");
        if let Some(cid) = params
            .issued_client_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            q.append_pair("client_id", cid);
            if let Some(hint) = params
                .id_token_hint
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                q.append_pair("id_token_hint", hint);
            }
            if let Some(email) = params.login_hint.map(str::trim).filter(|s| !s.is_empty()) {
                q.append_pair("login_hint", email);
            }
        } else {
            q.append_pair("client_id", DYNAMIC_AGENT_CLIENT_ID);
            q.append_pair("agent_name_hint", AGENT_NAME_HINT);
        }
        q.append_pair("ext_agent_host_id", params.host_id);
        q.append_pair("redirect_uri", params.redirect_uri);
        q.append_pair("scope", CHATGPT_SCOPES);
        q.append_pair("resource", &params.endpoints.resource);
        q.append_pair("state", params.state);
        q.append_pair("nonce", params.nonce);
        q.append_pair("code_challenge", params.code_challenge);
        q.append_pair("code_challenge_method", "S256");
    }
    Ok(url.to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdTokenVerifyError {
    UnknownKid,
    Invalid(String),
}

fn pad_to_32(bytes: &[u8]) -> Result<[u8; 32], IdTokenVerifyError> {
    if bytes.len() > 32 {
        return Err(IdTokenVerifyError::Invalid(
            "invalid EC JWK coordinate length".to_owned(),
        ));
    }
    let mut out = [0u8; 32];
    let offset = 32 - bytes.len();
    out[offset..].copy_from_slice(bytes);
    Ok(out)
}

fn encode_form(pairs: &[(&str, &str)]) -> String {
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    for &(k, v) in pairs {
        ser.append_pair(k, v);
    }
    ser.finish()
}

fn pick_jwk<'a>(jwks: &'a [Value], kid: Option<&str>, alg: &str) -> Option<&'a Value> {
    let want_kty = match alg {
        "RS256" => "RSA",
        "ES256" => "EC",
        _ => return None,
    };
    let usable: Vec<&Value> = jwks
        .iter()
        .filter(|k| {
            k.get("kty").and_then(Value::as_str) == Some(want_kty)
                && matches!(k.get("use").and_then(Value::as_str), None | Some("sig"))
                && k.get("alg")
                    .and_then(Value::as_str)
                    .is_none_or(|a| a == alg)
        })
        .collect();
    if let Some(target_kid) = kid {
        usable
            .into_iter()
            .find(|k| k.get("kid").and_then(Value::as_str) == Some(target_kid))
    } else if usable.len() == 1 {
        usable.into_iter().next()
    } else {
        None
    }
}

pub fn verify_id_token_with_jwks(
    id_token: &str,
    jwks: &[Value],
    expected_issuer: &str,
    expected_audience: &str,
    expected_nonce: &str,
    now_secs: i64,
) -> Result<VerifiedIdentity, IdTokenVerifyError> {
    let mut parts = id_token.split('.');
    let (Some(h_part), Some(p_part), Some(s_part), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(IdTokenVerifyError::Invalid("malformed JWT".to_owned()));
    };
    let header_bytes = base64url_decode(h_part)
        .map_err(|e| IdTokenVerifyError::Invalid(format!("invalid JWT header: {e}")))?;
    let payload_bytes = base64url_decode(p_part)
        .map_err(|e| IdTokenVerifyError::Invalid(format!("invalid JWT payload: {e}")))?;
    let sig_bytes = base64url_decode(s_part)
        .map_err(|e| IdTokenVerifyError::Invalid(format!("invalid JWT signature: {e}")))?;
    let header: Value = serde_json::from_slice(&header_bytes)
        .map_err(|_| IdTokenVerifyError::Invalid("JWT header is not JSON".to_owned()))?;
    let claims: Value = serde_json::from_slice(&payload_bytes)
        .map_err(|_| IdTokenVerifyError::Invalid("JWT payload is not JSON".to_owned()))?;

    let alg = header
        .get("alg")
        .and_then(Value::as_str)
        .ok_or_else(|| IdTokenVerifyError::Invalid("JWT missing alg".to_owned()))?;
    if alg != "RS256" && alg != "ES256" {
        return Err(IdTokenVerifyError::Invalid(format!(
            "unsupported JWT alg: {alg}"
        )));
    }
    let kid = header.get("kid").and_then(Value::as_str);
    let Some(jwk) = pick_jwk(jwks, kid, alg) else {
        return Err(if kid.is_some() {
            IdTokenVerifyError::UnknownKid
        } else {
            IdTokenVerifyError::Invalid("no matching JWK found".to_owned())
        });
    };

    let signed_input = format!("{h_part}.{p_part}");
    match alg {
        "RS256" => {
            let n_str = jwk
                .get("n")
                .and_then(Value::as_str)
                .ok_or_else(|| IdTokenVerifyError::Invalid("RSA JWK missing n".to_owned()))?;
            let e_str = jwk
                .get("e")
                .and_then(Value::as_str)
                .ok_or_else(|| IdTokenVerifyError::Invalid("RSA JWK missing e".to_owned()))?;
            let n = base64url_decode(n_str)
                .map_err(|e| IdTokenVerifyError::Invalid(format!("invalid RSA n: {e}")))?;
            let e = base64url_decode(e_str)
                .map_err(|e| IdTokenVerifyError::Invalid(format!("invalid RSA e: {e}")))?;
            let key = signature::RsaPublicKeyComponents { n, e };
            key.verify(&RSA_PKCS1_2048_8192_SHA256, signed_input.as_bytes(), &sig_bytes)
                .map_err(|_| {
                    IdTokenVerifyError::Invalid("RSA signature verification failed".to_owned())
                })?;
        }
        "ES256" => {
            if jwk.get("crv").and_then(Value::as_str) != Some("P-256") {
                return Err(IdTokenVerifyError::Invalid(
                    "EC JWK must use P-256".to_owned(),
                ));
            }
            let x_str = jwk
                .get("x")
                .and_then(Value::as_str)
                .ok_or_else(|| IdTokenVerifyError::Invalid("EC JWK missing x".to_owned()))?;
            let y_str = jwk
                .get("y")
                .and_then(Value::as_str)
                .ok_or_else(|| IdTokenVerifyError::Invalid("EC JWK missing y".to_owned()))?;
            let x = pad_to_32(
                &base64url_decode(x_str)
                    .map_err(|e| IdTokenVerifyError::Invalid(format!("invalid EC x: {e}")))?,
            )?;
            let y = pad_to_32(
                &base64url_decode(y_str)
                    .map_err(|e| IdTokenVerifyError::Invalid(format!("invalid EC y: {e}")))?,
            )?;
            let mut uncompressed = [0u8; 65];
            uncompressed[0] = 0x04;
            uncompressed[1..33].copy_from_slice(&x);
            uncompressed[33..65].copy_from_slice(&y);
            let key = signature::UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, uncompressed);
            key.verify(signed_input.as_bytes(), &sig_bytes)
                .map_err(|_| {
                    IdTokenVerifyError::Invalid("ECDSA signature verification failed".to_owned())
                })?;
        }
        _ => unreachable!(),
    }

    if claims.get("iss").and_then(Value::as_str) != Some(expected_issuer) {
        return Err(IdTokenVerifyError::Invalid(
            "ID token issuer mismatch".to_owned(),
        ));
    }
    let aud_ok = match claims.get("aud") {
        Some(Value::String(s)) => s == expected_audience,
        Some(Value::Array(arr)) => {
            let present = arr
                .iter()
                .any(|v| v.as_str() == Some(expected_audience));
            if !present {
                false
            } else if arr.len() > 1 {
                claims.get("azp").and_then(Value::as_str) == Some(expected_audience)
            } else {
                true
            }
        }
        _ => false,
    };
    if !aud_ok {
        return Err(IdTokenVerifyError::Invalid(
            "ID token audience mismatch".to_owned(),
        ));
    }
    let exp = claims
        .get("exp")
        .and_then(Value::as_i64)
        .ok_or_else(|| IdTokenVerifyError::Invalid("ID token missing exp".to_owned()))?;
    if exp <= now_secs - CLOCK_SKEW_SECS {
        return Err(IdTokenVerifyError::Invalid("ID token expired".to_owned()));
    }
    if let Some(nbf) = claims.get("nbf").and_then(Value::as_i64)
        && nbf > now_secs + CLOCK_SKEW_SECS
    {
        return Err(IdTokenVerifyError::Invalid(
            "ID token not yet valid".to_owned(),
        ));
    }
    let nonce = claims
        .get("nonce")
        .and_then(Value::as_str)
        .ok_or_else(|| IdTokenVerifyError::Invalid("ID token missing nonce".to_owned()))?;
    if !ct_eq(nonce, expected_nonce) {
        return Err(IdTokenVerifyError::Invalid(
            "ID token nonce mismatch".to_owned(),
        ));
    }
    let sub = claims
        .get("sub")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| IdTokenVerifyError::Invalid("ID token missing sub".to_owned()))?
        .to_owned();
    let email = claims
        .get("email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let name = claims
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let plan = claims
        .get("https://api.openai.com/auth")
        .and_then(|v| v.get("chatgpt_plan_type"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    Ok(VerifiedIdentity {
        sub,
        email,
        name,
        plan,
    })
}

async fn fetch_jwks(jwks_url: &str) -> Result<Vec<Value>, String> {
    let http = client()?;
    let res = http
        .get(jwks_url)
        .timeout(HTTP_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("fetch JWKS from {jwks_url}: {}", failure_text(&e)))?;
    if !res.status().is_success() {
        return Err(format!("JWKS endpoint returned HTTP {}", res.status()));
    }
    let body: Value = res
        .json()
        .await
        .map_err(|e| format!("invalid JWKS JSON: {e}"))?;
    let Some(keys) = body.get("keys").and_then(Value::as_array) else {
        return Err("JWKS response missing keys array".to_owned());
    };
    Ok(keys.clone())
}

pub async fn verify_id_token(
    endpoints: &ChatGptEndpoints,
    id_token: &str,
    client_id: &str,
    nonce: &str,
) -> Result<VerifiedIdentity, String> {
    let now_secs = now_unix_secs();
    let keys = fetch_jwks(&endpoints.jwks).await?;
    match verify_id_token_with_jwks(
        id_token,
        &keys,
        &endpoints.issuer,
        client_id,
        nonce,
        now_secs,
    ) {
        Ok(id) => Ok(id),
        Err(IdTokenVerifyError::UnknownKid) => {
            let fresh = fetch_jwks(&endpoints.jwks).await?;
            verify_id_token_with_jwks(
                id_token,
                &fresh,
                &endpoints.issuer,
                client_id,
                nonce,
                now_secs,
            )
            .map_err(|e| match e {
                IdTokenVerifyError::UnknownKid => {
                    "ID token signed by unknown JWK key id".to_owned()
                }
                IdTokenVerifyError::Invalid(m) => m,
            })
        }
        Err(IdTokenVerifyError::Invalid(m)) => Err(m),
    }
}

pub async fn exchange_authorization_code(
    endpoints: &ChatGptEndpoints,
    client_id: &str,
    code: &str,
    code_verifier: &str,
    redirect_uri: &str,
) -> Result<TokenExchangeResponse, String> {
    let http = client()?;
    let form_body = encode_form(&[
        ("grant_type", "authorization_code"),
        ("client_id", client_id),
        ("code", code),
        ("code_verifier", code_verifier),
        ("redirect_uri", redirect_uri),
        ("resource", endpoints.resource.as_str()),
    ]);
    let res = http
        .post(&endpoints.token)
        .timeout(HTTP_TIMEOUT)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form_body)
        .send()
        .await
        .map_err(|e| format!("token exchange failed: {}", failure_text(&e)))?;
    let status = res.status();
    let body: Value = res
        .json()
        .await
        .unwrap_or(Value::Null);
    if !status.is_success() {
        let raw_detail = body
            .get("error_description")
            .or_else(|| body.get("error"))
            .and_then(Value::as_str)
            .unwrap_or("OAuth token exchange failed");
        let detail = sanitize_upstream_error(raw_detail, &[code, code_verifier]);
        return Err(format!("{detail} (HTTP {status})"));
    }
    parse_token_response(&body)
}

pub async fn refresh_tokens_request(
    endpoints: &ChatGptEndpoints,
    client_id: &str,
    refresh_token: &str,
) -> Result<TokenExchangeResponse, (bool, String)> {
    let http = client().map_err(|e| (false, e))?;
    let form_body = encode_form(&[
        ("grant_type", "refresh_token"),
        ("client_id", client_id),
        ("refresh_token", refresh_token),
        ("resource", endpoints.resource.as_str()),
    ]);
    let res = http
        .post(&endpoints.token)
        .timeout(HTTP_TIMEOUT)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form_body)
        .send()
        .await
        .map_err(|e| (false, format!("token refresh failed: {}", failure_text(&e))))?;
    let status = res.status();
    let body: Value = res.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let code = body.get("error").and_then(Value::as_str).unwrap_or("");
        let revoked = status.as_u16() == 401
            || (status.as_u16() == 400
                && matches!(
                    code,
                    "invalid_grant" | "unauthorized_client" | "invalid_token"
                ));
        let raw_detail = body
            .get("error_description")
            .or_else(|| body.get("error"))
            .and_then(Value::as_str)
            .unwrap_or("OAuth token refresh failed");
        let detail = sanitize_upstream_error(raw_detail, &[refresh_token]);
        return Err((revoked, format!("{detail} (HTTP {status})")));
    }
    parse_token_response(&body).map_err(|e| (false, e))
}

fn parse_token_response(body: &Value) -> Result<TokenExchangeResponse, String> {
    let Some(access_token) = body
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err("token response missing access_token".to_owned());
    };
    let refresh_token = body
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let id_token = body
        .get("id_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let expires_in = body.get("expires_in").and_then(Value::as_i64);
    let scope = body
        .get("scope")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Ok(TokenExchangeResponse {
        access_token: access_token.to_owned(),
        refresh_token,
        id_token,
        expires_in,
        scope,
    })
}

pub fn persist_issued_client_id(
    home: &str,
    existing_profile_id: Option<&str>,
    issued_client_id: &str,
) -> Result<String, String> {
    let _lock = acquire_store_lock(home)?;
    let mut store = load_store(home);
    if store.chatgpt.host_id.is_none() {
        store.chatgpt.host_id = Some(format!("urn:uuid:{}", Uuid::new_v4()));
    }
    let now_iso = Utc::now().to_rfc3339();
    if let Some(pid) = existing_profile_id
        && let Some(p) = store.chatgpt.profiles.iter_mut().find(|p| p.id == pid)
    {
        p.client_id = issued_client_id.to_owned();
        p.updated_at = Some(now_iso);
        let id = p.id.clone();
        save_store(home, &store)?;
        return Ok(id);
    }
    if let Some(p) = store
        .chatgpt
        .profiles
        .iter_mut()
        .find(|p| p.client_id == issued_client_id)
    {
        p.updated_at = Some(now_iso);
        let id = p.id.clone();
        save_store(home, &store)?;
        return Ok(id);
    }
    let id = format!("chatgpt_{}", Uuid::new_v4().simple());
    store.chatgpt.profiles.push(ChatGptProfile {
        id: id.clone(),
        client_id: issued_client_id.to_owned(),
        issuer: None,
        sub: None,
        email: None,
        name: None,
        plan: None,
        scope: None,
        sharing_eligible: false,
        access_token: None,
        refresh_token: None,
        id_token: None,
        expires_at: None,
        updated_at: Some(now_iso),
    });
    save_store(home, &store)?;
    Ok(id)
}

pub fn save_verified_chatgpt_profile(
    home: &str,
    profile_id: &str,
    client_id: &str,
    issuer: &str,
    identity: &VerifiedIdentity,
    tokens: &TokenExchangeResponse,
) -> Result<ChatGptProfile, String> {
    let _lock = acquire_store_lock(home)?;
    let mut store = load_store(home);
    let now = Utc::now();
    let expires_at = tokens
        .expires_in
        .filter(|&s| s > 0)
        .map(|s| (now + chrono::Duration::seconds(s)).to_rfc3339());
    let (effective_scope, sharing_eligible) = evaluate_sharing_eligibility(
        tokens.scope.as_deref(),
        &tokens.access_token,
        identity.plan.as_deref(),
    );

    let updated = ChatGptProfile {
        id: profile_id.to_owned(),
        client_id: client_id.to_owned(),
        issuer: Some(issuer.to_owned()),
        sub: Some(identity.sub.clone()),
        email: identity.email.clone(),
        name: identity.name.clone(),
        plan: identity.plan.clone(),
        scope: effective_scope,
        sharing_eligible,
        access_token: Some(tokens.access_token.clone()),
        refresh_token: tokens.refresh_token.clone(),
        id_token: tokens.id_token.clone(),
        expires_at,
        updated_at: Some(now.to_rfc3339()),
    };

    if let Some(slot) = store
        .chatgpt
        .profiles
        .iter_mut()
        .find(|p| p.id == profile_id)
    {
        *slot = updated.clone();
    } else {
        store.chatgpt.profiles.push(updated.clone());
    }
    store.chatgpt.active_profile_id = Some(updated.id.clone());
    save_store(home, &store)?;
    Ok(updated)
}

pub async fn ensure_fresh_chatgpt_token(
    home: &str,
    endpoints: &ChatGptEndpoints,
    stale_access_token: Option<&str>,
) -> Result<ChatGptProfile, String> {
    let _lock = acquire_store_lock_async(home).await?;
    let mut store = load_store(home);
    let Some(idx) = active_profile_index(&store) else {
        return Err(
            "ChatGPT is not connected. Run `superaligned inference connect chatgpt` first."
                .to_owned(),
        );
    };
    let current = store.chatgpt.profiles[idx].clone();
    if !current.is_connected() {
        return Err(
            "ChatGPT is disconnected. Run `superaligned inference connect chatgpt` to sign in."
                .to_owned(),
        );
    }
    if let Some(stored_issuer) = current.issuer.as_deref()
        && origin_of(stored_issuer) != origin_of(&endpoints.issuer)
    {
        return Err(format!(
            "Stored ChatGPT credentials belong to issuer {stored_issuer}, refusing to send to {}",
            endpoints.issuer
        ));
    }
    let now_secs = now_unix_secs();
    let token_matches_stale = stale_access_token
        .is_some_and(|stale| current.access_token.as_deref() == Some(stale));
    if !token_matches_stale && !current.needs_refresh(now_secs) {
        return Ok(current);
    }
    let Some(rt) = current
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(
            "ChatGPT access token expired and no refresh token is stored. Run `superaligned inference connect chatgpt`."
                .to_owned(),
        );
    };
    match refresh_tokens_request(endpoints, &current.client_id, rt).await {
        Ok(refreshed) => {
            let now = Utc::now();
            let expires_at = refreshed
                .expires_in
                .filter(|&s| s > 0)
                .map(|s| (now + chrono::Duration::seconds(s)).to_rfc3339());
            let (effective_scope, sharing_eligible) = evaluate_sharing_eligibility(
                refreshed.scope.as_deref().or(current.scope.as_deref()),
                &refreshed.access_token,
                current.plan.as_deref(),
            );
            let slot = &mut store.chatgpt.profiles[idx];
            slot.access_token = Some(refreshed.access_token);
            if let Some(new_rt) = refreshed.refresh_token {
                slot.refresh_token = Some(new_rt);
            }
            if let Some(new_id) = refreshed.id_token {
                slot.id_token = Some(new_id);
            }
            slot.expires_at = expires_at;
            slot.scope = effective_scope;
            slot.sharing_eligible = sharing_eligible;
            slot.updated_at = Some(now.to_rfc3339());
            let out = slot.clone();
            save_store(home, &store)?;
            Ok(out)
        }
        Err((true, detail)) => {
            let slot = &mut store.chatgpt.profiles[idx];
            slot.access_token = None;
            slot.refresh_token = None;
            slot.id_token = None;
            slot.expires_at = None;
            slot.updated_at = Some(Utc::now().to_rfc3339());
            let _ = save_store(home, &store);
            Err(format!(
                "ChatGPT session expired or was revoked ({detail}). Run `superaligned inference connect chatgpt` to reconnect."
            ))
        }
        Err((false, detail)) => Err(detail),
    }
}

pub fn parse_models_response(body: &Value) -> Vec<DiscoveredModel> {
    if let Some(models) = body.get("models").and_then(Value::as_array) {
        let mut out = Vec::new();
        for item in models {
            let visibility = item.get("visibility").and_then(Value::as_str);
            if matches!(visibility, Some(v) if v != "list") {
                continue;
            }
            let Some(slug) = item
                .get("slug")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let display = item
                .get("display_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(slug);
            out.push(DiscoveredModel {
                slug: slug.to_owned(),
                display_name: display.to_owned(),
            });
        }
        if !out.is_empty() {
            return out;
        }
    }
    if let Some(data) = body.get("data").and_then(Value::as_array) {
        let mut out = Vec::new();
        for item in data {
            let Some(id) = item
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let display = item
                .get("display_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id);
            out.push(DiscoveredModel {
                slug: id.to_owned(),
                display_name: display.to_owned(),
            });
        }
        return out;
    }
    Vec::new()
}

pub async fn discover_chatgpt_models(
    home: &str,
    endpoints: &ChatGptEndpoints,
) -> Result<(ChatGptProfile, Vec<DiscoveredModel>), String> {
    let mut profile = ensure_fresh_chatgpt_token(home, endpoints, None).await?;
    let http = client()?;
    let url = format!("{}/models", endpoints.api_base.trim_end_matches('/'));
    for attempt in 0..2 {
        let Some(token) = profile.access_token.as_deref() else {
            return Err("ChatGPT access token missing".to_owned());
        };
        let res = http
            .get(&url)
            .bearer_auth(token)
            .timeout(HTTP_TIMEOUT)
            .send()
            .await
            .map_err(|e| format!("fetch ChatGPT models from {url}: {}", failure_text(&e)))?;
        if res.status().as_u16() == 401 && attempt == 0 {
            let failed = token.to_owned();
            profile = ensure_fresh_chatgpt_token(home, endpoints, Some(&failed)).await?;
            continue;
        }
        if !res.status().is_success() {
            let status = res.status();
            let text = res.text().await.unwrap_or_default();
            let rt = profile.refresh_token.as_deref().unwrap_or("");
            let detail = sanitize_upstream_error(&text, &[token, rt]);
            return Err(if detail.is_empty() {
                format!("ChatGPT models endpoint returned HTTP {status}")
            } else {
                format!("ChatGPT models endpoint returned HTTP {status}: {detail}")
            });
        }
        let body: Value = res
            .json()
            .await
            .map_err(|e| format!("invalid models response JSON: {e}"))?;
        return Ok((profile, parse_models_response(&body)));
    }
    Err("ChatGPT models request failed after token refresh".to_owned())
}

async fn revoke_refresh_token(
    endpoints: &ChatGptEndpoints,
    client_id: &str,
    refresh_token: &str,
) -> bool {
    let Ok(http) = client() else {
        return false;
    };
    let form_body = encode_form(&[
        ("token", refresh_token),
        ("token_type_hint", "refresh_token"),
        ("client_id", client_id),
    ]);
    for attempt in 0..3 {
        let res = http
            .post(&endpoints.revoke)
            .timeout(HTTP_TIMEOUT)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(form_body.clone())
            .send()
            .await;
        match res {
            Ok(r) if r.status().is_success() => return true,
            Ok(r) if r.status().is_client_error() => return false,
            _ => {
                if attempt < 2 {
                    tokio::time::sleep(Duration::from_millis(150 * (attempt + 1))).await;
                }
            }
        }
    }
    false
}

pub async fn disconnect_chatgpt(
    home: &str,
    endpoints: &ChatGptEndpoints,
    forget: bool,
) -> Result<DisconnectOutcome, String> {
    let (had_connection, client_id, refresh_token, issuer_matches) = {
        let store = load_store(home);
        let Some(p) = active_chatgpt_profile(&store) else {
            return Ok(DisconnectOutcome {
                had_connection: false,
                remote_revoked: None,
                profile_removed: false,
            });
        };
        let matches = p
            .issuer
            .as_deref()
            .is_none_or(|stored| origin_of(stored) == origin_of(&endpoints.issuer));
        (
            p.is_connected() || p.refresh_token.is_some(),
            p.client_id.clone(),
            p.refresh_token.clone(),
            matches,
        )
    };

    let remote_revoked = match (
        issuer_matches,
        refresh_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        (true, Some(rt)) => Some(revoke_refresh_token(endpoints, &client_id, rt).await),
        (false, Some(_)) => Some(false),
        (_, None) => None,
    };

    let _lock = acquire_store_lock_async(home).await?;
    let mut store = load_store(home);
    let Some(idx) = active_profile_index(&store) else {
        return Ok(DisconnectOutcome {
            had_connection,
            remote_revoked,
            profile_removed: false,
        });
    };
    let profile_removed = if forget {
        store.chatgpt.profiles.remove(idx);
        store.chatgpt.active_profile_id = store.chatgpt.profiles.first().map(|p| p.id.clone());
        true
    } else {
        let slot = &mut store.chatgpt.profiles[idx];
        slot.access_token = None;
        slot.refresh_token = None;
        slot.id_token = None;
        slot.expires_at = None;
        slot.updated_at = Some(Utc::now().to_rfc3339());
        false
    };
    save_store(home, &store)?;
    Ok(DisconnectOutcome {
        had_connection,
        remote_revoked,
        profile_removed,
    })
}

fn active_profile_index(store: &InferenceStore) -> Option<usize> {
    if let Some(active_id) = store.chatgpt.active_profile_id.as_deref()
        && let Some(idx) = store
            .chatgpt
            .profiles
            .iter()
            .position(|p| p.id == active_id)
    {
        return Some(idx);
    }
    (!store.chatgpt.profiles.is_empty()).then_some(0)
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
    use serde_json::json;

    use super::*;

    fn temp_home(tag: &str) -> String {
        let dir = std::env::temp_dir().join(format!(
            "sa-inference-{tag}-{}-{}",
            std::process::id(),
            Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        dir.to_string_lossy().into_owned()
    }

    fn sign_es256_jwt(kid: &str, claims: &Value) -> (String, Value) {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .unwrap_or_else(|e| panic!("gen key: {e}"));
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap_or_else(|e| panic!("from pkcs8: {e}"));
        let pub_bytes = pair.public_key().as_ref();
        assert_eq!(pub_bytes.len(), 65);
        let jwk = json!({
            "kty": "EC",
            "crv": "P-256",
            "use": "sig",
            "alg": "ES256",
            "kid": kid,
            "x": base64url_encode(&pub_bytes[1..33]),
            "y": base64url_encode(&pub_bytes[33..65]),
        });
        let header = json!({"alg": "ES256", "typ": "JWT", "kid": kid});
        let h_b64 = base64url_encode(header.to_string().as_bytes());
        let p_b64 = base64url_encode(claims.to_string().as_bytes());
        let signing_input = format!("{h_b64}.{p_b64}");
        let sig = pair
            .sign(&rng, signing_input.as_bytes())
            .unwrap_or_else(|e| panic!("sign: {e}"));
        let token = format!("{signing_input}.{}", base64url_encode(sig.as_ref()));
        (token, jwk)
    }

    #[test]
    fn authorize_url_distinguishes_dynamic_registration_and_reauthorization() {
        let eps = ChatGptEndpoints::production();
        let initial = build_authorize_url(&AuthorizeUrlParams {
            endpoints: &eps,
            issued_client_id: None,
            host_id: "urn:uuid:11111111-1111-4111-8111-111111111111",
            redirect_uri: "http://127.0.0.1:4567/auth/callback",
            state: "st1",
            nonce: "nn1",
            code_challenge: "ch1",
            id_token_hint: None,
            login_hint: None,
        })
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(initial.contains("client_id=dynamic_agent_client"));
        assert!(initial.contains("agent_name_hint=Superaligned"));
        assert!(initial.contains("ext_agent_host_id=urn%3Auuid%3A11111111"));
        assert!(initial.contains("chatgpt.tokens.use.direct"));
        assert!(initial.contains("resource=https%3A%2F%2Fapi.openai.com%2Fv1"));

        let reauth = build_authorize_url(&AuthorizeUrlParams {
            endpoints: &eps,
            issued_client_id: Some("oaiapp_issued_123"),
            host_id: "urn:uuid:11111111-1111-4111-8111-111111111111",
            redirect_uri: "http://127.0.0.1:5678/auth/callback",
            state: "st2",
            nonce: "nn2",
            code_challenge: "ch2",
            id_token_hint: Some("tok.hint.val"),
            login_hint: Some("alice@example.com"),
        })
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(reauth.contains("client_id=oaiapp_issued_123"));
        assert!(!reauth.contains("agent_name_hint="));
        assert!(reauth.contains("id_token_hint=tok.hint.val"));
        assert!(reauth.contains("login_hint=alice%40example.com"));
    }

    #[test]
    fn id_token_verification_validates_es256_claims_and_rejects_tampering() {
        let now = now_unix_secs();
        let claims = json!({
            "iss": OPENAI_ISSUER,
            "aud": "oaiapp_test_1",
            "sub": "user-sub-42",
            "email": "alice@example.com",
            "name": "Alice",
            "nonce": "nonce-abc",
            "exp": now + 3600,
            "https://api.openai.com/auth": {
                "chatgpt_plan_type": "plus"
            }
        });
        let (jwt, jwk) = sign_es256_jwt("kid-1", &claims);
        let id = verify_id_token_with_jwks(
            &jwt,
            std::slice::from_ref(&jwk),
            OPENAI_ISSUER,
            "oaiapp_test_1",
            "nonce-abc",
            now,
        )
        .unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(id.sub, "user-sub-42");
        assert_eq!(id.email.as_deref(), Some("alice@example.com"));
        assert_eq!(id.plan.as_deref(), Some("plus"));

        assert!(
            verify_id_token_with_jwks(
                &jwt,
                std::slice::from_ref(&jwk),
                OPENAI_ISSUER,
                "oaiapp_test_1",
                "wrong-nonce",
                now
            )
            .is_err()
        );
        assert!(
            verify_id_token_with_jwks(
                &jwt,
                std::slice::from_ref(&jwk),
                "https://evil.example",
                "oaiapp_test_1",
                "nonce-abc",
                now
            )
            .is_err()
        );
        assert!(
            verify_id_token_with_jwks(
                &jwt,
                std::slice::from_ref(&jwk),
                OPENAI_ISSUER,
                "oaiapp_other",
                "nonce-abc",
                now
            )
            .is_err()
        );
        assert_eq!(
            verify_id_token_with_jwks(
                &jwt,
                &[],
                OPENAI_ISSUER,
                "oaiapp_test_1",
                "nonce-abc",
                now
            ),
            Err(IdTokenVerifyError::UnknownKid)
        );
    }

    #[test]
    fn eligibility_checks_scope_and_plan_and_models_parser_handles_both_shapes() {
        let (_, eligible) = evaluate_sharing_eligibility(Some(CHATGPT_SCOPES), "tok", Some("plus"));
        assert!(eligible);
        let (_, free_plan) =
            evaluate_sharing_eligibility(Some(CHATGPT_SCOPES), "tok", Some("free"));
        assert!(!free_plan);
        let (_, identity_only) =
            evaluate_sharing_eligibility(Some("openid profile email"), "tok", Some("plus"));
        assert!(!identity_only);

        let siwc_catalog = json!({
            "models": [
                {"slug": "gpt-6.2-sol", "display_name": "GPT-6.2 Sol", "visibility": "list"},
                {"slug": "internal-hidden", "display_name": "Hidden", "visibility": "hide"}
            ]
        });
        let parsed = parse_models_response(&siwc_catalog);
        assert_eq!(
            parsed,
            vec![DiscoveredModel {
                slug: "gpt-6.2-sol".to_owned(),
                display_name: "GPT-6.2 Sol".to_owned(),
            }]
        );

        let std_catalog = json!({
            "data": [
                {"id": "gpt-5.4-mini"}
            ]
        });
        let parsed_std = parse_models_response(&std_catalog);
        assert_eq!(
            parsed_std,
            vec![DiscoveredModel {
                slug: "gpt-5.4-mini".to_owned(),
                display_name: "gpt-5.4-mini".to_owned(),
            }]
        );
    }

    #[test]
    fn store_persists_host_id_and_private_mode_separately_from_cloud_json() {
        let home = temp_home("store");
        let h1 = ensure_host_id(&home).unwrap_or_else(|e| panic!("{e}"));
        let h2 = ensure_host_id(&home).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(h1, h2);
        assert!(h1.starts_with("urn:uuid:"));
        assert!(inference_store_path(&home).is_file());
        assert!(!crate::cloud::cloud_config_path(&home).exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(inference_store_path(&home))
                .unwrap_or_else(|e| panic!("{e}"))
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let pid = persist_issued_client_id(&home, None, "oaiapp_dyn_1")
            .unwrap_or_else(|e| panic!("{e}"));
        let reused = persist_issued_client_id(&home, Some(&pid), "oaiapp_dyn_1")
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(pid, reused);
        let store = load_store(&home);
        assert_eq!(store.chatgpt.profiles.len(), 1);
        assert_eq!(store.chatgpt.profiles[0].client_id, "oaiapp_dyn_1");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn validates_endpoints_client_ids_and_scrubs_secrets_from_errors() {
        let mut env = Env::new();
        env.insert(
            "SUPERALIGNED_CHATGPT_ISSUER".to_owned(),
            "http://attacker.example".to_owned(),
        );
        assert!(ChatGptEndpoints::from_env(&env).is_err());

        env.insert(
            "SUPERALIGNED_CHATGPT_ISSUER".to_owned(),
            "http://127.0.0.1:8123/".to_owned(),
        );
        env.insert(
            "SUPERALIGNED_CHATGPT_API_BASE".to_owned(),
            "https://api.openai.com/v1/".to_owned(),
        );
        let eps = ChatGptEndpoints::from_env(&env).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(eps.issuer, "http://127.0.0.1:8123");
        assert_eq!(eps.api_base, "https://api.openai.com/v1");

        assert!(validate_issued_client_id("").is_err());
        assert!(validate_issued_client_id(DYNAMIC_AGENT_CLIENT_ID).is_err());
        assert!(validate_issued_client_id("bad id\n").is_err());
        assert_eq!(
            validate_issued_client_id("oaiapp_valid_123").ok().as_deref(),
            Some("oaiapp_valid_123")
        );

        let raw = "upstream failed with Bearer secret_abc123 and raw tok_xyz987\nin body";
        let scrubbed = sanitize_upstream_error(raw, &["tok_xyz987"]);
        assert!(!scrubbed.contains("secret_abc123"), "{scrubbed}");
        assert!(!scrubbed.contains("tok_xyz987"), "{scrubbed}");
        assert!(scrubbed.contains("Bearer [REDACTED]"), "{scrubbed}");
    }
}

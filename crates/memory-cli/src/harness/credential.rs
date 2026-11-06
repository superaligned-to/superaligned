use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use memory_core::js_json::JsonValue;

use super::plan::{path_dirname, path_join};
use super::settings::{CREDENTIAL_ERROR_FILE_NAME, CREDENTIAL_FILE_NAME};

pub const CLI_CLIENT_ID: &str = "memory-cli";
pub const DEFAULT_OAUTH_SCOPE: &str = "memory";
pub const RENEWAL_TIMEOUT_MS: u64 = 4000;
pub const ACCESS_TOKEN_SKEW_MS: f64 = 30_000.0;
pub const LOCK_WAIT_MS: u64 = 1500;
pub const LOCK_STALE_MS: u64 = 10_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Credential(pub Vec<(String, JsonValue)>);

impl Credential {
    pub fn new(server: &str, client_id: &str) -> Self {
        Credential(vec![
            ("version".to_owned(), JsonValue::from(2_i64)),
            ("server".to_owned(), JsonValue::from(server)),
            ("clientId".to_owned(), JsonValue::from(client_id)),
        ])
    }

    fn raw(&self, k: &str) -> Option<&JsonValue> {
        self.0.iter().find(|(key, _)| key == k).map(|(_, v)| v)
    }

    pub fn str(&self, k: &str) -> Option<&str> {
        self.raw(k).and_then(JsonValue::as_str)
    }

    pub fn num(&self, k: &str) -> Option<f64> {
        self.raw(k).and_then(JsonValue::as_f64)
    }

    pub fn set(&mut self, k: &str, v: JsonValue) {
        match self.0.iter_mut().find(|(key, _)| key == k) {
            Some(slot) => slot.1 = v,
            None => self.0.push((k.to_owned(), v)),
        }
    }

    pub fn to_json(&self) -> String {
        format!(
            "{}\n",
            JsonValue::Object(self.0.clone()).to_json_pretty_string()
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialFailure {
    pub at: String,
    pub code: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LockError {
    Held(String),
    Io(String),
}

pub fn credential_path_for(settings_file: &str) -> String {
    path_join(&[&path_dirname(settings_file), CREDENTIAL_FILE_NAME])
}

pub fn error_path_for(settings_file: &str) -> String {
    path_join(&[&path_dirname(settings_file), CREDENTIAL_ERROR_FILE_NAME])
}

pub fn v1_credential_message(settings_file: &str) -> String {
    format!(
        "{settings_file} still carries a retired mn_ token; run `memory install <harness>` to sign in again and store the new credential"
    )
}

fn missing_message(file: &str) -> String {
    format!("{file} is missing; run `memory install <harness>` to sign in")
}

fn loose_message(file: &str, mode: u32) -> String {
    format!(
        "{file} is readable beyond its owner (mode {mode:03o}); refusing to read the credential until it is rewritten 0600 (re-run `memory install <harness>`)"
    )
}

fn malformed_message(file: &str) -> String {
    format!("{file} is not a usable v2 credential; run `memory install <harness>` to sign in again")
}

fn revoked_message(file: &str, reason: Option<&str>) -> String {
    let why = match reason {
        None | Some("") => "the server revoked it".to_owned(),
        Some(r) => format!("the server refused it ({r})"),
    };
    format!("{why} for {file}; run `memory install <harness>` to sign in again")
}

fn mismatch_message(file: &str) -> String {
    format!(
        "{file} belongs to another server or client; refusing to send it here — re-run `memory install <harness>` for this harness"
    )
}

fn renew_failed_message(url: &str, detail: &str) -> String {
    format!(
        "could not renew the credential at {url}: {detail}; the next successful renewal clears this"
    )
}

fn write_failed_message(file: &str) -> String {
    format!(
        "the renewed credential could not be written to {file}; refusing to continue until it can be stored (check permissions)"
    )
}

fn lock_message(file: &str) -> String {
    format!("another process is holding the credential lock for {file}; skipping this call")
}

pub fn parse_credential(raw: Option<&str>) -> Option<Credential> {
    let parsed = JsonValue::from_json_str(raw?).ok()?;
    let JsonValue::Object(_) = parsed else {
        return None;
    };
    if parsed.get("version").and_then(JsonValue::as_f64) != Some(2.0) {
        return None;
    }
    let nonempty = |k: &str| match parsed.get(k) {
        Some(JsonValue::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    };
    let num = |k: &str| match parsed.get(k) {
        Some(JsonValue::Number(n)) if n.is_finite() => Some(*n),
        _ => None,
    };
    let server = nonempty("server")?;
    let client_id = nonempty("clientId")?;
    let refresh = nonempty("refreshToken");
    let revoked_at = num("revokedAtMs");
    if refresh.is_none() && revoked_at.is_none() {
        return None;
    }
    let mut c = Credential::new(&server, &client_id);
    if let Some(v) = refresh {
        c.set("refreshToken", JsonValue::String(v));
    }
    if let Some(v) = nonempty("accessToken") {
        c.set("accessToken", JsonValue::String(v));
    }
    if let Some(v) = num("accessExpiresAtMs") {
        c.set("accessExpiresAtMs", JsonValue::Number(v));
    }
    if let Some(v) = nonempty("subject") {
        c.set("subject", JsonValue::String(v));
    }
    if let Some(v) = num("renewedAtMs") {
        c.set("renewedAtMs", JsonValue::Number(v));
    }
    if let Some(v) = revoked_at {
        c.set("revokedAtMs", JsonValue::Number(v));
    }
    if let Some(v) = nonempty("revokedReason") {
        c.set("revokedReason", JsonValue::String(v));
    }
    Some(c)
}

#[derive(Clone, Debug, PartialEq)]
pub enum CredentialRead {
    Ok(Credential),
    Missing,
    Loose(u32),
    Malformed,
}

pub fn read_credential_file(file: &str) -> CredentialRead {
    let mode = match fs::metadata(file) {
        Ok(m) => m.permissions().mode() & 0o777,
        Err(e) if e.kind() == ErrorKind::NotFound => return CredentialRead::Missing,
        Err(_) => return CredentialRead::Malformed,
    };
    if mode & 0o077 != 0 {
        return CredentialRead::Loose(mode);
    }
    let Ok(bytes) = fs::read(file) else {
        return CredentialRead::Malformed;
    };
    match parse_credential(Some(&String::from_utf8_lossy(&bytes))) {
        Some(c) => CredentialRead::Ok(c),
        None => CredentialRead::Malformed,
    }
}

static TMP_SEQ: AtomicU32 = AtomicU32::new(0);

pub fn tmp_name(target: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    format!(
        "{target}.{}.{:08x}.tmp",
        std::process::id(),
        nanos ^ seq.rotate_left(16)
    )
}

pub fn write_private(target: &str, contents: &str) -> std::io::Result<()> {
    let tmp = tmp_name(target);
    let res = (|| {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(contents.as_bytes())?;
        drop(f);
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        fs::rename(&tmp, target)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

pub fn write_credential_file(file: &str, c: &Credential) -> std::io::Result<()> {
    fs::create_dir_all(path_dirname(file))?;
    write_private(file, &c.to_json())
}

pub fn is_fresh(c: &Credential, now_ms: f64) -> bool {
    c.str("accessToken").is_some()
        && c.num("accessExpiresAtMs")
            .is_some_and(|e| e - ACCESS_TOKEN_SKEW_MS > now_ms)
}

pub fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64)
}

pub async fn with_credential_lock<T>(
    file: &str,
    work: impl FnOnce() -> T,
    wait_ms: Option<u64>,
    stale_ms: Option<u64>,
) -> Result<T, LockError> {
    let lock = format!("{file}.lock");
    let wait = wait_ms.unwrap_or(LOCK_WAIT_MS);
    let stale = stale_ms.unwrap_or(LOCK_STALE_MS);
    fs::create_dir_all(path_dirname(file)).map_err(|e| LockError::Io(e.to_string()))?;
    let deadline = std::time::Instant::now() + Duration::from_millis(wait);
    loop {
        match fs::create_dir(&lock) {
            Ok(()) => break,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                let age = match fs::metadata(&lock).and_then(|m| m.modified()) {
                    Ok(t) => SystemTime::now()
                        .duration_since(t)
                        .map_or(0, |d| d.as_millis() as u64),
                    Err(_) => continue,
                };
                if age > stale {
                    let _ = fs::remove_dir_all(&lock);
                    continue;
                }
                if std::time::Instant::now() >= deadline {
                    return Err(LockError::Held(format!(
                        "the credential lock at {lock} has been held for more than {wait}ms"
                    )));
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(e) => return Err(LockError::Io(e.to_string())),
        }
    }
    let out = work();
    let _ = fs::remove_dir_all(Path::new(&lock));
    Ok(out)
}

pub fn read_credential_failure(settings_file: &str) -> Option<CredentialFailure> {
    let raw = fs::read(error_path_for(settings_file)).ok()?;
    let v = JsonValue::from_json_str(&String::from_utf8_lossy(&raw)).ok()?;
    let at = v.get("at")?.as_str()?.to_owned();
    let code = v.get("code")?.as_str()?.to_owned();
    let message = v.get("message")?.as_str()?.to_owned();
    Some(CredentialFailure { at, code, message })
}

pub fn iso_time(ms: f64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_default()
}

pub fn record_credential_failure(settings_file: &str, code: &str, message: &str, now: f64) -> bool {
    if let Some(e) = read_credential_failure(settings_file)
        && e.code == code
    {
        return false;
    }
    let target = error_path_for(settings_file);
    let body = JsonValue::Object(vec![
        ("at".to_owned(), JsonValue::String(iso_time(now))),
        ("code".to_owned(), JsonValue::from(code)),
        ("message".to_owned(), JsonValue::from(message)),
    ]);
    let res = (|| {
        fs::create_dir_all(path_dirname(&target))?;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&target)?;
        f.write_all(format!("{}\n", body.to_json_string()).as_bytes())
    })();
    let _ = res;
    true
}

pub fn clear_credential_failure(settings_file: &str) {
    let _ = fs::remove_file(error_path_for(settings_file));
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccessResolution {
    None,
    Token(String),
    Refused {
        code: String,
        message: String,
        first_time: bool,
    },
}

#[derive(Clone, Debug, Default)]
pub struct AccessRequest {
    pub url: String,
    pub client_id: Option<String>,
    pub legacy_token: Option<String>,
    pub settings_file: String,
    pub timeout_ms: Option<u64>,
    pub now_ms: Option<f64>,
}

enum Renew {
    Ok {
        access: String,
        expires_in_ms: f64,
        refresh: Option<String>,
    },
    Failed(String),
    Terminal(String),
}

async fn renew_request(req: &AccessRequest, refresh_token: &str) -> Renew {
    let timeout = req
        .timeout_ms
        .unwrap_or(RENEWAL_TIMEOUT_MS)
        .min(RENEWAL_TIMEOUT_MS);
    let Ok(base) = url::Url::parse(&req.url) else {
        return Renew::Failed("the server is unreachable".to_owned());
    };
    let Ok(target) = base.join("/oauth/token") else {
        return Renew::Failed("the server is unreachable".to_owned());
    };
    let body = form_urlencoded::Serializer::new(String::new())
        .append_pair("grant_type", "refresh_token")
        .append_pair("refresh_token", refresh_token)
        .append_pair(
            "client_id",
            req.client_id.as_deref().unwrap_or(CLI_CLIENT_ID),
        )
        .finish();
    let Ok(client) = reqwest::Client::builder().build() else {
        return Renew::Failed("the server is unreachable".to_owned());
    };
    let sent = client
        .post(target)
        .timeout(Duration::from_millis(timeout))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await;
    let res = match sent {
        Ok(r) => r,
        Err(e) => {
            return Renew::Failed(if e.is_timeout() {
                format!("no answer within {timeout}ms")
            } else {
                "the server is unreachable".to_owned()
            });
        }
    };
    let status = res.status();
    let text = res
        .bytes()
        .await
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned());
    let body = text.and_then(|t| JsonValue::from_json_str(&t).ok());
    let field = |k: &str| body.as_ref().and_then(|b| b.get(k));
    if status.is_success() {
        let access = match field("access_token") {
            Some(JsonValue::String(s)) if !s.is_empty() => s.clone(),
            _ => return Renew::Failed("the token response carried no access token".to_owned()),
        };
        let expires_in_ms = match field("expires_in") {
            Some(JsonValue::Number(n)) if n.is_finite() && *n > 0.0 => n * 1000.0,
            _ => 300_000.0,
        };
        let refresh = match field("refresh_token") {
            Some(JsonValue::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => None,
        };
        return Renew::Ok {
            access,
            expires_in_ms,
            refresh,
        };
    }
    let error = field("error").and_then(JsonValue::as_str).unwrap_or("");
    if (status.as_u16() == 400 || status.as_u16() == 401)
        && matches!(
            error,
            "invalid_grant" | "invalid_client" | "unauthorized_client"
        )
    {
        return Renew::Terminal(error.to_owned());
    }
    Renew::Failed(format!("the server answered {}", status.as_u16()))
}

enum Loaded {
    Cred(Credential),
    Refusal(AccessResolution),
}

pub async fn resolve_access(req: &AccessRequest) -> AccessResolution {
    let now = req.now_ms.unwrap_or_else(now_ms);
    let sf = req.settings_file.as_str();
    let refuse = |code: &str, message: String| AccessResolution::Refused {
        code: code.to_owned(),
        first_time: record_credential_failure(sf, code, &message, now),
        message,
    };
    let accept = |tok: String| {
        clear_credential_failure(sf);
        AccessResolution::Token(tok)
    };

    if req.client_id.as_deref().is_none_or(str::is_empty) {
        if req.legacy_token.as_deref().is_some_and(|t| !t.is_empty()) {
            return refuse("v1_credential", v1_credential_message(sf));
        }
        clear_credential_failure(sf);
        return AccessResolution::None;
    }
    let client_id = req.client_id.clone().unwrap_or_default();

    let file = credential_path_for(sf);
    let load = || -> Loaded {
        match read_credential_file(&file) {
            CredentialRead::Missing => {
                Loaded::Refusal(refuse("credential_missing", missing_message(&file)))
            }
            CredentialRead::Loose(m) => {
                Loaded::Refusal(refuse("credential_loose", loose_message(&file, m)))
            }
            CredentialRead::Malformed => {
                Loaded::Refusal(refuse("credential_malformed", malformed_message(&file)))
            }
            CredentialRead::Ok(c) => {
                if c.num("revokedAtMs").is_some() {
                    return Loaded::Refusal(refuse(
                        "credential_revoked",
                        revoked_message(&file, c.str("revokedReason")),
                    ));
                }
                if c.str("server") != Some(req.url.as_str())
                    || c.str("clientId") != Some(client_id.as_str())
                {
                    return Loaded::Refusal(refuse("credential_mismatch", mismatch_message(&file)));
                }
                Loaded::Cred(c)
            }
        }
    };

    let first = match load() {
        Loaded::Refusal(r) => return r,
        Loaded::Cred(c) => c,
    };
    if is_fresh(&first, now) {
        return accept(first.str("accessToken").unwrap_or_default().to_owned());
    }

    let stale = match with_credential_lock(&file, load, None, None).await {
        Ok(Loaded::Refusal(r)) => return r,
        Ok(Loaded::Cred(c)) => c,
        Err(LockError::Held(_)) => return refuse("credential_lock", lock_message(&file)),
        Err(LockError::Io(_)) => return refuse("credential_write", write_failed_message(&file)),
    };
    if is_fresh(&stale, now) {
        return accept(stale.str("accessToken").unwrap_or_default().to_owned());
    }
    let Some(refresh) = stale.str("refreshToken").map(str::to_owned) else {
        return refuse(
            "credential_revoked",
            revoked_message(&file, stale.str("revokedReason")),
        );
    };

    match renew_request(req, &refresh).await {
        Renew::Failed(detail) => refuse("renew_failed", renew_failed_message(&req.url, &detail)),
        Renew::Terminal(reason) => {
            let tomb = || {
                let base = match read_credential_file(&file) {
                    CredentialRead::Ok(c) => c,
                    _ => stale.clone(),
                };
                if base.num("revokedAtMs").is_some() {
                    return Ok(());
                }
                let mut t = Credential::new(
                    base.str("server").unwrap_or_default(),
                    base.str("clientId").unwrap_or_default(),
                );
                if let Some(s) = base.str("subject") {
                    t.set("subject", JsonValue::from(s));
                }
                t.set("revokedAtMs", JsonValue::Number(now));
                t.set("revokedReason", JsonValue::from(reason.as_str()));
                write_credential_file(&file, &t)
            };
            match with_credential_lock(&file, tomb, None, None).await {
                Ok(Ok(())) => {}
                _ => return refuse("credential_write", write_failed_message(&file)),
            }
            refuse("credential_revoked", revoked_message(&file, Some(&reason)))
        }
        Renew::Ok {
            access,
            expires_in_ms,
            refresh,
        } => {
            let mut next = stale.clone();
            next.set("accessToken", JsonValue::from(access.as_str()));
            next.set("accessExpiresAtMs", JsonValue::Number(now + expires_in_ms));
            if let Some(r) = &refresh {
                next.set("refreshToken", JsonValue::from(r.as_str()));
            }
            next.set("renewedAtMs", JsonValue::Number(now));
            let keep = || -> std::io::Result<Credential> {
                if let CredentialRead::Ok(disk) = read_credential_file(&file)
                    && disk.num("renewedAtMs").unwrap_or(0.0)
                        > next.num("renewedAtMs").unwrap_or(0.0)
                {
                    return Ok(disk);
                }
                write_credential_file(&file, &next)?;
                Ok(next.clone())
            };
            match with_credential_lock(&file, keep, None, None).await {
                Ok(Ok(chosen)) => match chosen.str("accessToken") {
                    Some(t) => accept(t.to_owned()),
                    None => accept(access),
                },
                _ => refuse("credential_write", write_failed_message(&file)),
            }
        }
    }
}

use std::fmt;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::{Client, Request, RequestBuilder, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncWriteExt as _;
use toml_edit::{DocumentMut, Item};
use url::Url;

use crate::files::write_atomic;
use crate::hook_binary::is_hook_binary;
use crate::http::{client_without_redirects, failure_text};
use crate::process::{configure_background_process, tokio_command};

pub const DEFAULT_CLOUD_URL: &str = "https://platform.superaligned.to";
pub const LEGACY_CLOUD_URL: &str = "https://app.superaligned.to";
pub const CLIENT_ID: &str = "superaligned-cli";
pub const DESKTOP_TOKEN_PREFIX: &str = "sa_desktop_";
pub const SESSION_ENDED: &str =
    "your Superaligned Cloud session ended; run `superaligned login` again";
pub const REFRESH_SESSION: &str = "refresh-session";
pub const LEARNING_NEEDS_CLOUD: &str = "provider cloud works only with Superaligned Cloud; run `superaligned login` and `superaligned use cloud`, or choose another provider with `superaligned config learning`";
pub const LEARNING_OFF: &str = "Superaligned Cloud does not learn from sessions in local memory";
pub const LEARNING_OFF_FIX: &str = "choose a model on this computer with `superaligned config learning`, or run `superaligned use cloud`";
const REFRESH_LEEWAY_SECS: u64 = 300;
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const LEARNING_TIMEOUT: Duration = Duration::from_secs(5);
const LOCK_TIMEOUT: Duration = Duration::from_secs(50);
const LOCK_POLL: Duration = Duration::from_millis(25);

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudProfile {
    pub url: String,
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph: Option<String>,
    #[serde(default = "default_active")]
    pub active: bool,
}

impl fmt::Debug for CloudProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CloudProfile")
            .field("url", &self.url)
            .field("active", &self.active)
            .finish_non_exhaustive()
    }
}

const fn default_active() -> bool {
    true
}

fn clean(val: Option<&str>) -> Option<String> {
    val.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

impl CloudProfile {
    #[must_use]
    pub fn settled_url(&self) -> String {
        if is_desktop_token(&self.token) {
            return self.url.clone();
        }
        canonical_cloud_url(&self.url)
    }

    fn cleaned(&self) -> Result<Self, String> {
        let token =
            clean(Some(&self.token)).ok_or_else(|| "cloud token must not be empty".to_owned())?;
        Ok(Self {
            url: normalize_server_url(self.url.trim())?,
            token,
            refresh_token: clean(self.refresh_token.as_deref()),
            expires_at: self.expires_at,
            client_id: clean(self.client_id.as_deref()),
            user_email: clean(self.user_email.as_deref()),
            user_name: clean(self.user_name.as_deref()),
            graph: clean(self.graph.as_deref()),
            active: self.active,
        })
    }

    fn usable_token(&self, rejected: Option<&str>, leeway: u64) -> Option<Result<String, String>> {
        let expired = |leeway: u64| {
            self.expires_at
                .is_some_and(|at| at <= now_secs().saturating_add(leeway))
        };
        let refused = rejected == Some(self.token.as_str());
        if self.refresh_token.is_some() {
            return (!refused && !expired(leeway)).then(|| Ok(self.token.clone()));
        }
        if self.client_id.is_some() && (refused || expired(0)) {
            return Some(Err(SESSION_ENDED.to_owned()));
        }
        Some(Ok(self.token.clone()))
    }
}

#[must_use]
pub fn is_desktop_token(token: &str) -> bool {
    token.trim().starts_with(DESKTOP_TOKEN_PREFIX)
}

#[must_use]
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn normalize_server_url(raw: &str) -> Result<String, String> {
    let url = Url::parse(raw)
        .map_err(|_| format!("not a URL: {raw} (a scheme such as http:// is required)"))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(format!("must be http or https: {raw}"));
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(format!(
            "must be an origin and path only, with no credentials, query or fragment: {raw}"
        ));
    }
    let origin = url.origin().ascii_serialization();
    let path = url.path().trim_end_matches('/');
    Ok(format!("{origin}{path}"))
}

#[must_use]
pub fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

pub fn validate_endpoint_url(label: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let parsed = Url::parse(trimmed).map_err(|e| format!("invalid {label}: {e}"))?;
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

#[must_use]
pub fn same_origin(left: &str, right: &str) -> bool {
    let (Ok(a), Ok(b)) = (Url::parse(left.trim()), Url::parse(right.trim())) else {
        return false;
    };
    a.origin() == b.origin()
}

#[must_use]
pub fn is_personal_cloud_origin(url: &str) -> bool {
    same_origin(url, DEFAULT_CLOUD_URL) || same_origin(url, LEGACY_CLOUD_URL)
}

#[must_use]
pub fn same_cloud_origin(left: &str, right: &str) -> bool {
    same_origin(left, right) || (is_personal_cloud_origin(left) && is_personal_cloud_origin(right))
}

#[must_use]
pub fn canonical_cloud_url(url: &str) -> String {
    let trimmed = url.trim();
    let Ok(normalized) = normalize_server_url(trimmed) else {
        return trimmed.to_owned();
    };
    if same_origin(&normalized, LEGACY_CLOUD_URL)
        && let Ok(mut parsed) = Url::parse(&normalized)
        && parsed.set_host(Some("platform.superaligned.to")).is_ok()
    {
        let origin = parsed.origin().ascii_serialization();
        let path = parsed.path().trim_end_matches('/');
        return format!("{origin}{path}");
    }
    normalized
}

pub fn origin_of(url: &str) -> Result<String, String> {
    Url::parse(url)
        .map(|u| u.origin().ascii_serialization())
        .map_err(|e| format!("invalid cloud URL: {e}"))
}

#[must_use]
pub fn cloud_config_path(home: impl AsRef<Path>) -> PathBuf {
    home.as_ref().join(".superaligned").join("cloud.json")
}

#[must_use]
pub fn load(home: impl AsRef<Path>) -> Option<CloudProfile> {
    let raw = std::fs::read_to_string(cloud_config_path(home)).ok()?;
    serde_json::from_str::<CloudProfile>(&raw)
        .ok()?
        .cleaned()
        .ok()
}

#[must_use]
pub fn active(home: impl AsRef<Path>) -> Option<CloudProfile> {
    load(home).filter(|p| p.active)
}

fn lock(home: &Path) -> Result<File, String> {
    lock_within(home, LOCK_TIMEOUT)
}

fn lock_within(home: &Path, limit: Duration) -> Result<File, String> {
    let path = cloud_config_path(home).with_file_name("cloud.lock");
    let failed = |e: std::io::Error| format!("lock {}: {e}", path.display());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(failed)?;
    }
    let mut opts = OpenOptions::new();
    opts.create(true).truncate(false).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let file = opts.open(&path).map_err(failed)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    let deadline = Instant::now() + limit;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::Error(e)) => return Err(failed(e)),
            Err(TryLockError::WouldBlock) if Instant::now() >= deadline => {
                return Err(format!(
                    "another process holds {}; stop it and try again",
                    path.display()
                ));
            }
            Err(TryLockError::WouldBlock) => std::thread::sleep(LOCK_POLL),
        }
    }
}

fn write(home: &Path, profile: &CloudProfile) -> Result<PathBuf, String> {
    let path = cloud_config_path(home);
    let body = serde_json::to_string_pretty(&profile.cleaned()?)
        .map_err(|e| format!("serialize cloud profile: {e}"))?;
    write_atomic(&path, &format!("{body}\n"), 0o600)
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(path)
}

fn move_worker(home: &Path, url: &str) -> Result<(), String> {
    let path = cloud_config_path(home).with_file_name("worker.toml");
    let Some(mut doc) = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| raw.parse::<DocumentMut>().ok())
    else {
        return Ok(());
    };
    let Some(server) = doc
        .get_mut("server_url")
        .and_then(Item::as_value_mut)
        .filter(|v| {
            v.as_str()
                .is_some_and(|cur| !same_origin(cur, url) && same_cloud_origin(cur, url))
        })
    else {
        return Ok(());
    };
    let decor = server.decor().clone();
    *server = url.into();
    *server.decor_mut() = decor;
    write_atomic(&path, &doc.to_string(), 0o600)
        .map_err(|e| format!("write {}: {e}", path.display()))
}

pub fn set_active(home: impl AsRef<Path>, active: bool) -> Result<Option<CloudProfile>, String> {
    let home = home.as_ref();
    if load(home).is_none() {
        return Ok(None);
    }
    let _guard = lock(home)?;
    let Some(mut profile) = load(home) else {
        return Ok(None);
    };
    profile.active = active;
    profile.url = profile.settled_url();
    write(home, &profile)?;
    let _ = move_worker(home, &profile.url);
    Ok(Some(profile))
}

pub fn save(home: impl AsRef<Path>, profile: &CloudProfile) -> Result<PathBuf, String> {
    let home = home.as_ref();
    let _guard = lock(home)?;
    let mut profile = profile.cleaned()?;
    profile.url = profile.settled_url();
    let path = write(home, &profile)?;
    let _ = move_worker(home, &profile.url);
    Ok(path)
}

pub fn remove(home: impl AsRef<Path>) -> Result<bool, String> {
    let home = home.as_ref();
    let path = cloud_config_path(home);
    if !path.exists() {
        return Ok(false);
    }
    let _guard = lock(home)?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("remove {}: {e}", path.display())),
    }
}

#[must_use]
pub fn is_cloud_target(home: Option<&Path>, url: &str, token: &Bearer) -> bool {
    match home.and_then(load) {
        Some(p) => p.active && same_cloud_origin(&p.url, url),
        None => {
            matches!(token, Bearer::Key(_)) && Url::parse(url).is_ok_and(|u| u.scheme() == "https")
        }
    }
}

#[must_use]
pub fn learning_off() -> String {
    format!("{LEARNING_OFF}; {LEARNING_OFF_FIX}")
}

#[must_use]
pub fn learning_settings_url(server_url: &str) -> String {
    format!("{}/settings/inference", server_url.trim_end_matches('/'))
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Learning {
    pub state: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub message: Option<String>,
    pub waiting: u64,
    pub failed: u64,
    pub last_learned_at: Option<String>,
}

pub async fn learning(server_url: &str, token: &Bearer) -> Result<Option<Learning>, String> {
    let url = format!("{}/v1/learning", server_url.trim_end_matches('/'));
    let req = client_without_redirects()?
        .get(&url)
        .timeout(LEARNING_TIMEOUT);
    let res = token.send(req).await?;
    match res.status() {
        StatusCode::NOT_FOUND => Ok(None),
        StatusCode::UNAUTHORIZED => Err(SESSION_ENDED.to_owned()),
        status if status.is_success() => res.json().await.map(Some).map_err(|e| {
            format!(
                "{url} sent an answer that is not valid: {}",
                failure_text(&e)
            )
        }),
        status => Err(format!("{url} returned HTTP {}", status.as_u16())),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthServer {
    pub issuer: String,
    pub authorization: String,
    pub token: String,
    pub device_authorization: Option<String>,
    pub revocation: Option<String>,
}

pub async fn discover(base_url: &str) -> Result<Option<AuthServer>, String> {
    let issuer = origin_of(base_url)?;
    validate_endpoint_url("the sign-in URL", &issuer)?;
    let url = format!("{issuer}/.well-known/oauth-authorization-server");
    let res = client_without_redirects()?
        .get(&url)
        .timeout(HTTP_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("request to {url} failed: {}", failure_text(&e)))?;
    let status = res.status();
    if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
        return Err(format!("{url} returned HTTP {status}"));
    }
    if !status.is_success() {
        return Ok(None);
    }
    let Ok(doc) = res.json::<Value>().await else {
        return Ok(None);
    };
    if doc.get("issuer").and_then(Value::as_str) != Some(issuer.as_str()) {
        return Err(format!("{url} names another issuer"));
    }
    let endpoint = |key: &str| match doc.get(key).and_then(Value::as_str) {
        Some(raw) if same_origin(raw, &issuer) => Ok(Some(raw.to_owned())),
        Some(_) => Err(format!("{url} has a {key} on another origin")),
        None => Ok(None),
    };
    let (Some(authorization), Some(token)) = (
        endpoint("authorization_endpoint")?,
        endpoint("token_endpoint")?,
    ) else {
        return Ok(None);
    };
    Ok(Some(AuthServer {
        authorization,
        token,
        device_authorization: endpoint("device_authorization_endpoint")?,
        revocation: endpoint("revocation_endpoint")?,
        issuer,
    }))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OauthError {
    Rejected { code: String, detail: String },
    Failed(String),
}

impl fmt::Display for OauthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rejected { code, detail } if detail.is_empty() => f.write_str(code),
            Self::Rejected { code, detail } => write!(f, "{code}: {detail}"),
            Self::Failed(msg) => f.write_str(msg),
        }
    }
}

pub async fn post_form(url: &str, pairs: &[(&str, &str)]) -> Result<Value, OauthError> {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish();
    let res = client_without_redirects()
        .map_err(OauthError::Failed)?
        .post(url)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .timeout(HTTP_TIMEOUT)
        .body(body)
        .send()
        .await
        .map_err(|e| {
            OauthError::Failed(format!("request to {url} failed: {}", failure_text(&e)))
        })?;
    let status = res.status();
    let text = res.text().await.map_err(|e| {
        OauthError::Failed(format!("response from {url} failed: {}", failure_text(&e)))
    })?;
    let doc: Option<Value> = serde_json::from_str(&text).ok();
    if status.is_success() {
        return Ok(doc.unwrap_or(Value::Null));
    }
    let field = |key: &str| {
        doc.as_ref()
            .and_then(|d| d.get(key))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    match field("error") {
        Some(code) if status.is_client_error() && status != StatusCode::TOO_MANY_REQUESTS => {
            Err(OauthError::Rejected {
                code,
                detail: field("error_description").unwrap_or_default(),
            })
        }
        _ => Err(OauthError::Failed(format!("{url} returned HTTP {status}"))),
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct TokenSet {
    pub access: String,
    pub refresh: Option<String>,
    pub expires_at: Option<u64>,
}

pub async fn request_tokens(
    server: &AuthServer,
    client_id: &str,
    pairs: &[(&str, &str)],
) -> Result<TokenSet, OauthError> {
    let resource = format!("{}/mcp", server.issuer);
    let mut form = pairs.to_vec();
    form.extend([("client_id", client_id), ("resource", resource.as_str())]);
    let doc = post_form(&server.token, &form).await?;
    let text = |key: &str| clean(doc.get(key).and_then(Value::as_str));
    let access = text("access_token").ok_or_else(|| {
        OauthError::Failed("the token response did not include an access token".to_owned())
    })?;
    Ok(TokenSet {
        access,
        refresh: text("refresh_token"),
        expires_at: doc
            .get("expires_in")
            .and_then(Value::as_u64)
            .map(|secs| now_secs().saturating_add(secs)),
    })
}

async fn lock_async(home: &Path) -> Result<File, String> {
    let home = home.to_path_buf();
    tokio::task::spawn_blocking(move || lock(&home))
        .await
        .map_err(|e| format!("lock the cloud profile: {e}"))?
}

pub async fn revoke_refresh_token(home: impl AsRef<Path>) -> Result<bool, String> {
    let home = home.as_ref();
    let _guard = lock_async(home).await?;
    let Some(profile) = load(home) else {
        return Ok(false);
    };
    let Some(token) = &profile.refresh_token else {
        return Ok(false);
    };
    let url = canonical_cloud_url(&profile.url);
    let endpoint = discover(&url)
        .await?
        .and_then(|s| s.revocation)
        .ok_or_else(|| format!("{url} does not offer token revocation"))?;
    let client_id = profile.client_id.as_deref().unwrap_or(CLIENT_ID);
    post_form(
        &endpoint,
        &[
            ("token", token),
            ("token_type_hint", "refresh_token"),
            ("client_id", client_id),
        ],
    )
    .await
    .map(|_| true)
    .map_err(|e| e.to_string())
}

async fn refresh(
    home: PathBuf,
    url: String,
    rejected: Option<String>,
    leeway: u64,
) -> Result<Option<String>, String> {
    let _guard = lock_async(&home).await?;
    let Some(mut profile) = load(&home).filter(|p| same_cloud_origin(&p.url, &url)) else {
        return Ok(None);
    };
    if let Some(done) = profile.usable_token(rejected.as_deref(), leeway) {
        return done.map(Some);
    }
    let old = profile.refresh_token.clone().unwrap_or_default();
    let client_id = profile.client_id.clone().unwrap_or(CLIENT_ID.to_owned());
    let auth_url = canonical_cloud_url(&profile.url);
    let renewed = match discover(&auth_url).await {
        Ok(Some(server)) => {
            request_tokens(
                &server,
                &client_id,
                &[("grant_type", "refresh_token"), ("refresh_token", &old)],
            )
            .await
        }
        Ok(None) => Err(OauthError::Failed(format!(
            "{auth_url} does not describe its sign-in service",
        ))),
        Err(e) => Err(OauthError::Failed(e)),
    };
    match renewed {
        Ok(set) => {
            profile.token = set.access;
            profile.refresh_token = set.refresh.or(profile.refresh_token);
            profile.expires_at = set.expires_at;
            write(&home, &profile)?;
            Ok(Some(profile.token))
        }
        Err(OauthError::Rejected { code, .. }) if code == "invalid_grant" => {
            profile.refresh_token = None;
            profile.client_id = Some(client_id);
            profile.expires_at = Some(0);
            write(&home, &profile)?;
            Err(SESSION_ENDED.to_owned())
        }
        Err(e) => {
            let still_valid = rejected.as_deref() != Some(profile.token.as_str())
                && profile.expires_at.is_some_and(|at| at > now_secs());
            if still_valid {
                return Ok(Some(profile.token));
            }
            Err(format!("could not refresh your cloud session: {e}"))
        }
    }
}

async fn refresh_in_background(url: &str, rejected: Option<&str>) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("refresh your cloud session: {e}");
    let exe = std::env::current_exe().map_err(failed)?;
    let mut cmd = tokio_command(&exe);
    if !is_hook_binary(&exe) {
        cmd.arg("hook");
    }
    cmd.args([REFRESH_SESSION, url])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    configure_background_process(cmd.as_std_mut());
    let mut child = cmd.spawn().map_err(failed)?;
    if let Some(mut pipe) = child.stdin.take() {
        pipe.write_all(rejected.unwrap_or_default().as_bytes())
            .await
            .map_err(failed)?;
    }
    let out = child.wait_with_output().await.map_err(failed)?;
    if out.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
}

#[derive(Clone, Default, PartialEq, Eq)]
pub enum Bearer {
    #[default]
    None,
    Key(String),
    Cloud {
        home: PathBuf,
        url: String,
        active_only: bool,
    },
}

impl fmt::Debug for Bearer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::None => "None",
            Self::Key(_) => "Key",
            Self::Cloud { .. } => "Cloud",
        })
    }
}

impl From<Option<String>> for Bearer {
    fn from(key: Option<String>) -> Self {
        key.map_or(Self::None, Self::Key)
    }
}

impl Bearer {
    #[must_use]
    pub fn for_url(home: impl AsRef<Path>, url: &str) -> Self {
        let home = home.as_ref();
        match load(home) {
            Some(p) if same_cloud_origin(&p.url, url) => Self::following(home, url),
            _ => Self::None,
        }
    }

    #[must_use]
    pub fn following(home: impl AsRef<Path>, url: &str) -> Self {
        Self::Cloud {
            home: home.as_ref().to_path_buf(),
            url: url.to_owned(),
            active_only: false,
        }
    }

    #[must_use]
    pub fn is_some(&self) -> bool {
        *self != Self::None
    }

    #[must_use]
    pub fn stored(&self) -> Option<String> {
        match self {
            Self::None => None,
            Self::Key(key) => Some(key.clone()),
            Self::Cloud { home, url, .. } => load(home)
                .filter(|p| same_cloud_origin(&p.url, url))
                .map(|p| p.token),
        }
    }

    fn profile(&self) -> Option<CloudProfile> {
        let Self::Cloud {
            home,
            url,
            active_only,
        } = self
        else {
            return None;
        };
        load(home).filter(|p| same_cloud_origin(&p.url, url) && (p.active || !active_only))
    }

    #[must_use]
    pub fn is_current(&self, token: Option<&str>) -> bool {
        let Self::Cloud { home, url, .. } = self else {
            return true;
        };
        load(home)
            .filter(|p| same_cloud_origin(&p.url, url))
            .map_or(token.is_none(), |p| {
                token == Some(p.token.as_str()) && p.expires_at.is_none_or(|at| at > now_secs())
            })
    }

    pub async fn token(&self, rejected: Option<&str>) -> Result<Option<String>, String> {
        self.token_with(rejected, REFRESH_LEEWAY_SECS).await
    }

    pub async fn token_for(&self, run: Duration) -> Result<Option<String>, String> {
        self.token_with(None, run.as_secs() + REFRESH_LEEWAY_SECS)
            .await
    }

    async fn token_with(
        &self,
        rejected: Option<&str>,
        leeway: u64,
    ) -> Result<Option<String>, String> {
        let (home, url) = match self {
            Self::None => return Ok(None),
            Self::Key(key) => return Ok(Some(key.clone())),
            Self::Cloud { home, url, .. } => (home, url),
        };
        let Some(profile) = self.profile() else {
            return Ok(None);
        };
        if let Some(done) = profile.usable_token(rejected, leeway) {
            return done.map(Some);
        }
        tokio::spawn(refresh(
            home.clone(),
            url.clone(),
            rejected.map(str::to_owned),
            leeway,
        ))
        .await
        .map_err(|e| format!("refresh your cloud session: {e}"))?
    }

    pub async fn token_within(
        &self,
        rejected: Option<&str>,
        limit: Duration,
    ) -> Result<Option<String>, String> {
        if !matches!(self, Self::Cloud { .. }) {
            return Ok(self.stored());
        }
        let Some(profile) = self.profile() else {
            return Ok(None);
        };
        if let Some(done) = profile.usable_token(rejected, 0) {
            return done.map(Some);
        }
        let refreshed = tokio::time::timeout(limit, refresh_in_background(&profile.url, rejected))
            .await
            .map_err(|_| "timed out while refreshing your cloud session".to_owned())?;
        let Some(profile) = self.profile() else {
            return Ok(None);
        };
        match profile.usable_token(rejected, 0) {
            Some(done) => done.map(Some),
            None => refreshed.and(Err("could not refresh your cloud session".to_owned())),
        }
    }

    pub async fn send(&self, req: RequestBuilder) -> Result<Response, String> {
        let (http, req) = req.build_split();
        let req = req.map_err(|e| failure_text(&e))?;
        let token = self.token_at(req.url()).await?;
        self.send_as(&http, req, token).await
    }

    pub async fn send_signed_in(&self, req: RequestBuilder) -> Result<Option<Response>, String> {
        let (http, req) = req.build_split();
        let req = req.map_err(|e| failure_text(&e))?;
        let Some(token) = self.token_at(req.url()).await? else {
            return Ok(None);
        };
        self.send_as(&http, req, Some(token)).await.map(Some)
    }

    async fn token_at(&self, at: &Url) -> Result<Option<String>, String> {
        match self {
            Self::Cloud { url, .. } if !same_cloud_origin(url, at.as_str()) => Ok(None),
            _ => self.token(None).await,
        }
    }

    async fn send_as(
        &self,
        http: &Client,
        req: Request,
        token: Option<String>,
    ) -> Result<Response, String> {
        let again = req.try_clone();
        let res = execute(http, req, token.as_deref()).await?;
        if res.status() != StatusCode::UNAUTHORIZED {
            return Ok(res);
        }
        let (Self::Cloud { .. }, Some(token), Some(again)) = (self, token, again) else {
            return Ok(res);
        };
        match self.token(Some(&token)).await? {
            Some(next) if next != token => execute(http, again, Some(&next)).await,
            _ => Ok(res),
        }
    }
}

async fn execute(http: &Client, mut req: Request, token: Option<&str>) -> Result<Response, String> {
    if let Some(token) = token {
        let mut val = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| "the access token is not a valid header value".to_owned())?;
        val.set_sensitive(true);
        req.headers_mut()
            .insert(reqwest::header::AUTHORIZATION, val);
    }
    http.execute(req).await.map_err(|e| failure_text(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_lock_ends_in_an_error_and_the_lock_file_is_private() {
        let home = std::env::temp_dir().join(format!("aclp-lock-{}", std::process::id()));
        let path = cloud_config_path(&home).with_file_name("cloud.lock");
        std::fs::create_dir_all(home.join(".superaligned")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&path, "").unwrap_or_else(|e| panic!("{e}"));

        let holder = File::open(&path).unwrap_or_else(|e| panic!("{e}"));
        holder.lock().unwrap_or_else(|e| panic!("{e}"));
        let held = lock_within(&home, Duration::from_millis(60));
        assert!(held.is_err_and(|e| e.contains("another process holds")));
        drop(holder);
        assert!(lock_within(&home, Duration::ZERO).is_ok());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).map(|m| m.permissions().mode() & 0o777);
            assert_eq!(mode.ok(), Some(0o600));
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_token_is_current_until_the_session_replaces_expires_or_ends_it() {
        let home = std::env::temp_dir().join(format!("aclp-current-{}", std::process::id()));
        let url = "https://cloud.example";
        let bearer = Bearer::Cloud {
            home: home.clone(),
            url: url.to_owned(),
            active_only: true,
        };
        let sign_in = |token: &str, expires_at: u64| {
            let profile = CloudProfile {
                url: url.to_owned(),
                token: token.to_owned(),
                expires_at: Some(expires_at),
                active: true,
                ..CloudProfile::default()
            };
            save(&home, &profile).unwrap_or_else(|e| panic!("{e}"));
        };
        assert!(Bearer::Key("key".to_owned()).is_current(Some("key")));
        assert!(bearer.is_current(None));

        sign_in("first", now_secs() + 60);
        assert!(bearer.is_current(Some("first")));
        assert!(!bearer.is_current(None));
        set_active(&home, false).unwrap_or_else(|e| panic!("{e}"));
        assert!(bearer.is_current(Some("first")));

        sign_in("second", now_secs() + 60);
        assert!(!bearer.is_current(Some("first")));
        sign_in("second", now_secs());
        assert!(!bearer.is_current(Some("second")));

        remove(&home).unwrap_or_else(|e| panic!("{e}"));
        assert!(!bearer.is_current(Some("second")));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn oauth_discovery_refuses_plain_http_to_another_host() {
        let refused = discover("http://192.0.2.1:8787").await;
        assert!(refused.is_err_and(|e| e.contains("must use https://")));
    }

    #[test]
    fn canonical_cloud_origins_match_legacy_app_domain_and_rewrite_on_save() {
        assert_eq!(DEFAULT_CLOUD_URL, "https://platform.superaligned.to");
        assert_eq!(LEGACY_CLOUD_URL, "https://app.superaligned.to");
        assert!(is_personal_cloud_origin("https://platform.superaligned.to"));
        assert!(is_personal_cloud_origin("https://app.superaligned.to/mcp"));
        assert!(same_cloud_origin(
            "https://app.superaligned.to",
            "https://platform.superaligned.to/v1/health"
        ));
        assert!(same_cloud_origin(
            "https://platform.superaligned.to",
            "https://APP.superaligned.to:443/"
        ));
        assert!(!same_cloud_origin(
            "http://app.superaligned.to",
            "https://platform.superaligned.to"
        ));
        assert!(!same_cloud_origin(
            "https://app.superaligned.to:8443",
            "https://platform.superaligned.to"
        ));
        assert!(!same_cloud_origin(
            "https://app.superaligned.to.evil.example",
            "https://platform.superaligned.to"
        ));
        assert!(!same_cloud_origin(
            "https://staging.superaligned.to",
            "https://platform.superaligned.to"
        ));

        assert_eq!(
            canonical_cloud_url("https://app.superaligned.to/"),
            "https://platform.superaligned.to"
        );
        assert_eq!(
            canonical_cloud_url("https://APP.superaligned.to:443/mcp/"),
            "https://platform.superaligned.to/mcp"
        );
        assert_eq!(
            canonical_cloud_url("https://staging.superaligned.to/"),
            "https://staging.superaligned.to"
        );
        assert_eq!(
            canonical_cloud_url("http://app.superaligned.to"),
            "http://app.superaligned.to"
        );
        assert_eq!(
            canonical_cloud_url("https://user:pass@app.superaligned.to"),
            "https://user:pass@app.superaligned.to"
        );

        let home = std::env::temp_dir().join(format!(
            "aclp-legacy-cloud-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let path = cloud_config_path(&home);
        std::fs::create_dir_all(path.parent().unwrap_or_else(|| panic!("no parent")))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            &path,
            r#"{"url":"https://app.superaligned.to","token":"sa_pat_legacy","active":true}"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(
            Bearer::for_url(&home, "https://platform.superaligned.to")
                .stored()
                .as_deref(),
            Some("sa_pat_legacy")
        );
        assert!(is_cloud_target(
            Some(&home),
            "https://platform.superaligned.to",
            &Bearer::None
        ));
        let active_bearer = Bearer::Cloud {
            home: home.clone(),
            url: "https://platform.superaligned.to".to_owned(),
            active_only: true,
        };
        assert!(active_bearer.is_current(Some("sa_pat_legacy")));

        let activated = set_active(&home, true)
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("profile missing"));
        assert_eq!(activated.url, "https://platform.superaligned.to");
        let reloaded = load(&home).unwrap_or_else(|| panic!("reloaded profile missing"));
        assert_eq!(reloaded.url, "https://platform.superaligned.to");
        assert_eq!(
            Bearer::for_url(&home, "https://app.superaligned.to")
                .stored()
                .as_deref(),
            Some("sa_pat_legacy")
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    fn temp_home(tag: &str) -> PathBuf {
        let home = std::env::temp_dir().join(format!("aclp-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        home
    }

    fn signed_in(url: &str, token: &str) -> CloudProfile {
        CloudProfile {
            url: url.to_owned(),
            token: token.to_owned(),
            refresh_token: Some("refresh".to_owned()),
            expires_at: Some(now_secs() + 3000),
            client_id: Some(CLIENT_ID.to_owned()),
            user_email: Some("alice@example.com".to_owned()),
            user_name: Some("Alice".to_owned()),
            graph: Some("work".to_owned()),
            active: true,
        }
    }

    #[test]
    fn a_desktop_sign_in_keeps_its_address_and_other_sign_ins_move() {
        for (token, kept) in [
            ("sa_desktop_one", LEGACY_CLOUD_URL),
            ("sa_pat_one", DEFAULT_CLOUD_URL),
            ("oauth-access", DEFAULT_CLOUD_URL),
        ] {
            let home = temp_home("settled");
            let old = signed_in(LEGACY_CLOUD_URL, token);
            let mut want = signed_in(kept, token);
            want.expires_at = old.expires_at;

            save(&home, &old).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(load(&home).map(|p| p.url).as_deref(), Some(kept), "{token}");
            assert!(load(&home).as_ref() == Some(&want), "{token}");

            for active in [false, true] {
                write(&home, &old).unwrap_or_else(|e| panic!("{e}"));
                want.active = active;
                let set = set_active(&home, active).unwrap_or_else(|e| panic!("{e}"));
                assert!(set.as_ref() == Some(&want), "{token} {active}");
                assert!(load(&home).as_ref() == Some(&want), "{token} {active}");
            }
            let _ = std::fs::remove_dir_all(&home);
        }
    }

    #[test]
    fn a_renewed_sign_in_keeps_its_address_until_the_next_save() {
        let home = temp_home("renewed");
        let renewed = signed_in(LEGACY_CLOUD_URL, "access-1");
        write(&home, &renewed).unwrap_or_else(|e| panic!("{e}"));
        let saved = load(&home).unwrap_or_default();
        assert_eq!(saved.url, LEGACY_CLOUD_URL);
        assert!(saved == renewed);

        save(&home, &saved).unwrap_or_else(|e| panic!("{e}"));
        let moved = load(&home).unwrap_or_default();
        assert_eq!(moved.url, DEFAULT_CLOUD_URL);
        assert_eq!(moved.refresh_token, renewed.refresh_token);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn worker_toml_names_the_saved_cloud_address_and_keeps_every_other_one() {
        let home = temp_home("worker-address");
        let path = home.join(".superaligned").join("worker.toml");
        let toml = |url: &str| {
            format!(
                "# mine\nserver_url = \"{url}\" # cloud\naclp_port = 8788\n\n[learning]\nprovider = \"cloud\"\n"
            )
        };
        let read = || std::fs::read_to_string(&path).unwrap_or_default();

        save(&home, &signed_in(LEGACY_CLOUD_URL, "access")).unwrap_or_else(|e| panic!("{e}"));
        assert!(!path.exists());

        let (old, new) = (LEGACY_CLOUD_URL, DEFAULT_CLOUD_URL);
        let local = "http://127.0.0.1:8787";
        let staging = "https://staging.superaligned.to";
        let own = "https://memory.example";
        for (token, saved, before, after) in [
            ("access", old, old, new),
            ("access", new, old, new),
            ("access", new, new, new),
            ("sa_desktop_one", old, new, old),
            ("sa_desktop_one", old, old, old),
            ("access", own, old, old),
            ("access", old, own, own),
            ("access", old, local, local),
            ("access", old, staging, staging),
        ] {
            let profile = signed_in(saved, token);
            std::fs::write(&path, toml(before)).unwrap_or_else(|e| panic!("{e}"));
            save(&home, &profile).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(read(), toml(after), "save {token} {saved} {before}");

            write(&home, &profile).unwrap_or_else(|e| panic!("{e}"));
            std::fs::write(&path, toml(before)).unwrap_or_else(|e| panic!("{e}"));
            set_active(&home, true).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(read(), toml(after), "set_active {token} {saved} {before}");
        }

        std::fs::write(&path, "not valid [ toml\n").unwrap_or_else(|e| panic!("{e}"));
        save(&home, &signed_in(LEGACY_CLOUD_URL, "access")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(read(), "not valid [ toml\n");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn a_worker_toml_that_cannot_be_written_never_loses_the_sign_in() {
        use std::os::unix::fs::PermissionsExt as _;
        let home = temp_home("worker-locked");
        let (dir, locked) = (home.join(".superaligned"), home.join("locked"));
        let mode = |bits: u32| {
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(bits))
                .unwrap_or_else(|e| panic!("{e}"));
        };
        for path in [&dir, &locked] {
            std::fs::create_dir_all(path).unwrap_or_else(|e| panic!("{e}"));
        }
        let toml = format!("server_url = \"{LEGACY_CLOUD_URL}\"\n");
        std::fs::write(locked.join("worker.toml"), toml).unwrap_or_else(|e| panic!("{e}"));
        std::os::unix::fs::symlink(locked.join("worker.toml"), dir.join("worker.toml"))
            .unwrap_or_else(|e| panic!("{e}"));
        mode(0o500);

        let saved = save(&home, &signed_in(LEGACY_CLOUD_URL, "access"));
        let kept = load(&home).map(|p| (p.url, p.token));
        let set = set_active(&home, false);
        mode(0o700);

        assert!(saved.is_ok());
        assert_eq!(
            kept,
            Some((DEFAULT_CLOUD_URL.to_owned(), "access".to_owned()))
        );
        assert!(set.is_ok_and(|p| p.is_some_and(|p| !p.active)));
        let _ = std::fs::remove_dir_all(&home);
    }
}

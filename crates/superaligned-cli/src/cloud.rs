use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use superaligned_engine::core::compat::{Env, state_dir};
use url::Url;

use crate::harness::settings::read_settings;
use crate::install_paths::normalize_server_url;
use crate::private_file::write_private;

pub const DEFAULT_CLOUD_URL: &str = "https://app.superaligned.to";
pub const DESKTOP_TOKEN_PREFIX: &str = "sa_desktop_";

#[must_use]
pub fn is_desktop_token(token: &str) -> bool {
    token.trim().starts_with(DESKTOP_TOKEN_PREFIX)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudProfile {
    pub url: String,
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph: Option<String>,
    #[serde(default = "default_active")]
    pub active: bool,
}

const fn default_active() -> bool {
    true
}

#[must_use]
pub fn cloud_config_path(home: &str) -> PathBuf {
    Path::new(&state_dir(home)).join("cloud.json")
}

#[must_use]
pub fn load(home: &str) -> Option<CloudProfile> {
    let raw = std::fs::read_to_string(cloud_config_path(home)).ok()?;
    let mut profile: CloudProfile = serde_json::from_str(&raw).ok()?;
    let url = normalize_server_url(profile.url.trim()).ok()?;
    let token = profile.token.trim().to_owned();
    if token.is_empty() {
        return None;
    }
    profile.url = url;
    profile.token = token;
    profile.user_email = profile
        .user_email
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    profile.user_name = profile
        .user_name
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    profile.graph = profile
        .graph
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    Some(profile)
}

#[must_use]
pub fn active(home: &str) -> Option<CloudProfile> {
    load(home).filter(|p| p.active)
}

pub fn set_active(home: &str, active: bool) -> Result<Option<CloudProfile>, String> {
    let Some(mut profile) = load(home) else {
        return Ok(None);
    };
    profile.active = active;
    save(home, &profile)?;
    Ok(Some(profile))
}

pub fn save(home: &str, profile: &CloudProfile) -> Result<PathBuf, String> {
    let url = normalize_server_url(profile.url.trim())?;
    let token = profile.token.trim().to_owned();
    if token.is_empty() {
        return Err("cloud token must not be empty".to_owned());
    }
    let clean = CloudProfile {
        url,
        token,
        user_email: profile
            .user_email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        user_name: profile
            .user_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        graph: profile
            .graph
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        active: profile.active,
    };
    let path = cloud_config_path(home);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let body = serde_json::to_string_pretty(&clean)
        .map_err(|e| format!("serialize cloud profile: {e}"))?;
    let target = path.to_string_lossy().into_owned();
    write_private(&target, &format!("{body}\n"))
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(path)
}

pub fn remove(home: &str) -> Result<bool, String> {
    let path = cloud_config_path(home);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("remove {}: {e}", path.display())),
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
pub fn token_for_url(home: &str, env: &Env, resolved_url: &str) -> Option<String> {
    if let Some(tok) = read_settings(env).token {
        return Some(tok);
    }
    let profile = load(home)?;
    same_origin(&profile.url, resolved_url).then_some(profile.token)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(tag: &str) -> String {
        let dir = std::env::temp_dir().join(format!(
            "sa-cloud-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        dir.to_string_lossy().into_owned()
    }

    #[test]
    fn save_load_and_remove_cloud_profile_with_private_mode() {
        let home = temp_home("rw");
        assert!(load(&home).is_none());

        let profile = CloudProfile {
            url: "https://app.superaligned.to/".to_owned(),
            token: "sa_pat_secret_123".to_owned(),
            user_email: Some("alice@example.com".to_owned()),
            user_name: Some("Alice".to_owned()),
            graph: Some("default".to_owned()),
            active: true,
        };
        let path = save(&home, &profile).unwrap_or_else(|e| panic!("{e}"));
        assert!(path.is_file());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path)
                .unwrap_or_else(|e| panic!("{e}"))
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let loaded = load(&home).unwrap_or_else(|| panic!("expected cloud profile"));
        assert_eq!(loaded.url, "https://app.superaligned.to");
        assert_eq!(loaded.token, "sa_pat_secret_123");
        assert_eq!(loaded.user_email.as_deref(), Some("alice@example.com"));

        let env = Env::new();
        assert_eq!(
            token_for_url(&home, &env, "https://app.superaligned.to").as_deref(),
            Some("sa_pat_secret_123")
        );
        assert_eq!(token_for_url(&home, &env, "http://127.0.0.1:8787"), None);

        let mut env_override = Env::new();
        env_override.insert("SUPERALIGNED_TOKEN".to_owned(), "env_tok".to_owned());
        assert_eq!(
            token_for_url(&home, &env_override, "http://127.0.0.1:8787").as_deref(),
            Some("env_tok")
        );

        assert_eq!(remove(&home).ok(), Some(true));
        assert!(load(&home).is_none());
        assert_eq!(remove(&home).ok(), Some(false));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn active_defaults_true_and_false_hides_profile_from_active_only() {
        let home = temp_home("active");
        let path = cloud_config_path(&home);
        std::fs::create_dir_all(path.parent().unwrap_or_else(|| panic!("no parent")))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            &path,
            r#"{"url":"https://app.superaligned.to","token":"tok"}"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(load(&home).is_some_and(|p| p.active));
        assert!(active(&home).is_some());

        let mut profile = load(&home).unwrap_or_else(|| panic!("profile"));
        profile.active = false;
        save(&home, &profile).unwrap_or_else(|e| panic!("{e}"));
        assert!(load(&home).is_some_and(|p| !p.active));
        assert!(active(&home).is_none());
        assert_eq!(
            token_for_url(&home, &Env::new(), "https://app.superaligned.to").as_deref(),
            Some("tok")
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn is_desktop_token_detects_desktop_prefix_only() {
        assert!(is_desktop_token("sa_desktop_abc123"));
        assert!(is_desktop_token("  sa_desktop_xyz  "));
        assert!(!is_desktop_token("sa_pat_abc123"));
        assert!(!is_desktop_token("sa_admin_abc123"));
        assert!(!is_desktop_token(""));
    }
}

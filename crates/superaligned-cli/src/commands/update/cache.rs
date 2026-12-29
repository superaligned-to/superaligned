use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use superaligned_engine::core::compat::{Env, state_dir};

use super::provenance::Provenance;
use super::semver::SemVer;
use super::{
    GITHUB_API_LATEST, build_http_client, fetch_latest_release, release_base_url,
    release_target_for,
};
use crate::args::strip_config;
use crate::private_file::write_private;
use crate::sys::Sys;

const PASSIVE_TIMEOUT: Duration = Duration::from_millis(1500);
pub const CACHE_TTL_SECS: u64 = 24 * 60 * 60;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCache {
    pub checked_at: u64,
    pub latest: String,
}

#[must_use]
pub fn update_cache_path(home: &str) -> PathBuf {
    Path::new(&state_dir(home)).join("update-check.json")
}

#[must_use]
pub fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[must_use]
pub fn read_cache(home: &str) -> Option<UpdateCache> {
    let raw = fs::read_to_string(update_cache_path(home)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn write_cache(home: &str, cache: &UpdateCache) {
    let path = update_cache_path(home);
    if let Some(parent) = path.parent()
        && fs::create_dir_all(parent).is_err()
    {
        return;
    }
    if let Ok(body) = serde_json::to_string(cache) {
        let _ = write_private(&path.to_string_lossy(), &format!("{body}\n"));
    }
}

#[must_use]
pub fn cache_is_fresh(cache: &UpdateCache, now_secs: u64) -> bool {
    now_secs.saturating_sub(cache.checked_at) < CACHE_TTL_SECS
}

#[must_use]
pub fn notice_for_versions(
    current: &str,
    latest: &str,
    provenance: impl FnOnce() -> Provenance,
) -> Option<String> {
    let cur = SemVer::parse(current).ok()?;
    let next = SemVer::parse(latest).ok()?;
    (next > cur).then(|| {
        format!(
            "Update available: superaligned {cur} -> {next} ({})",
            provenance().update_hint()
        )
    })
}

#[must_use]
pub fn should_check_update(argv: &[String], env: &Env, stderr_is_tty: bool) -> bool {
    if !stderr_is_tty {
        return false;
    }
    if env
        .get("CI")
        .is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
    {
        return false;
    }
    if env
        .get("SUPERALIGNED_NO_UPDATE_CHECK")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    {
        return false;
    }
    let Ok((_, stripped)) = strip_config(argv) else {
        return false;
    };
    let Some(cmd) = stripped.first().map(String::as_str) else {
        return false;
    };
    if matches!(
        cmd,
        "serve"
            | "service"
            | "update"
            | "hook"
            | "mcp"
            | "help"
            | "--help"
            | "-h"
            | "--version"
            | "-V"
    ) {
        return false;
    }
    !stripped
        .iter()
        .any(|a| matches!(a.as_str(), "--help" | "-h" | "--version" | "-V" | "--json"))
}

pub enum PassiveCheck {
    Skipped,
    Cached(String),
    Pending {
        fallback: Option<String>,
        started: Instant,
        handle: tokio::task::JoinHandle<Option<String>>,
    },
}

async fn refresh_cache_once(home: String, base_override: Option<String>) -> Option<String> {
    let client = build_http_client(PASSIVE_TIMEOUT).ok()?;
    let target =
        release_target_for(std::env::consts::OS, std::env::consts::ARCH).unwrap_or("linux-x86_64");
    let release =
        fetch_latest_release(&client, base_override.as_deref(), GITHUB_API_LATEST, target)
            .await
            .ok()?;
    let latest = release.version.to_string();
    write_cache(
        &home,
        &UpdateCache {
            checked_at: unix_now_secs(),
            latest: latest.clone(),
        },
    );
    Some(latest)
}

#[must_use]
pub fn start_passive_check(argv: &[String], sys: &Sys, stderr_is_tty: bool) -> PassiveCheck {
    if !should_check_update(argv, &sys.env, stderr_is_tty) {
        return PassiveCheck::Skipped;
    }
    let now = unix_now_secs();
    let cached = read_cache(&sys.home);
    if let Some(c) = cached.as_ref()
        && cache_is_fresh(c, now)
    {
        return PassiveCheck::Cached(c.latest.clone());
    }
    let home = sys.home.clone();
    let base_override = release_base_url(&sys.env);
    let handle = tokio::spawn(refresh_cache_once(home, base_override));
    PassiveCheck::Pending {
        fallback: cached.map(|c| c.latest),
        started: Instant::now(),
        handle,
    }
}

pub async fn finish_passive_check(
    check: PassiveCheck,
    current: &str,
    provenance: impl FnOnce() -> Provenance,
) -> Option<String> {
    match check {
        PassiveCheck::Skipped => None,
        PassiveCheck::Cached(latest) => notice_for_versions(current, &latest, provenance),
        PassiveCheck::Pending {
            fallback,
            started,
            handle,
        } => {
            let remaining = PASSIVE_TIMEOUT.saturating_sub(started.elapsed());
            let fetched = if remaining.is_zero() {
                None
            } else {
                tokio::time::timeout(remaining, handle)
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .flatten()
            };
            let latest = fetched.or(fallback)?;
            notice_for_versions(current, &latest, provenance)
        }
    }
}

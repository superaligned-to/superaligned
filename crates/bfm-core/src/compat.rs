//! The one resolver for the product's names: environment variables, the state
//! directory, the config file and request headers. Each takes the `bfm` name
//! first and falls back to the earlier `memory` name.

use std::collections::BTreeMap;
use std::path::Path;

pub type Env = BTreeMap<String, String>;

const NEW_ENV: &str = "BFM_";
const OLD_ENV: &str = "MEMORY_";

#[must_use]
pub fn env_of<const N: usize>(pairs: [(&str, &str); N]) -> Env {
    pairs
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

#[must_use]
pub fn process_env() -> Env {
    std::env::vars().collect()
}

#[must_use]
fn old_env_name(name: &str) -> Option<String> {
    name.strip_prefix(NEW_ENV)
        .map(|rest| format!("{OLD_ENV}{rest}"))
}

#[must_use]
pub fn env_value(env: &Env, name: &str) -> Option<String> {
    let set = |k: &str| env.get(k).filter(|v| !v.is_empty()).cloned();
    set(name).or_else(|| old_env_name(name).and_then(|old| set(&old)))
}

#[must_use]
pub fn env_var(name: &str) -> Option<String> {
    env_value(&process_env(), name)
}

#[must_use]
fn state_dir_with(
    home: &str,
    exists: impl Fn(&str) -> bool,
    holds: impl Fn(&str) -> bool,
) -> String {
    let base = home.trim_end_matches('/');
    let new = format!("{base}/.bfm");
    let old = format!("{base}/.memory");
    if exists(&old) && !holds(&new) {
        old
    } else {
        new
    }
}

#[must_use]
pub fn state_dir(home: &str) -> String {
    state_dir_with(
        home,
        |p| Path::new(p).is_dir(),
        |d| {
            let p = Path::new(d);
            p.join("bfm.toml").is_file()
                || p.join("memory.toml").is_file()
                || std::fs::read_dir(p.join("data")).is_ok_and(|mut r| r.next().is_some())
        },
    )
}

#[must_use]
pub fn config_name_in(dir: &str) -> &'static str {
    let has = |n: &str| Path::new(dir).join(n).is_file();
    if !has("bfm.toml") && has("memory.toml") {
        "memory.toml"
    } else {
        "bfm.toml"
    }
}

#[must_use]
pub fn home_config(home: &str) -> String {
    let dir = state_dir(home);
    format!("{dir}/{}", config_name_in(&dir))
}

#[must_use]
pub fn header_name(suffix: &str) -> String {
    format!("x-bfm-{suffix}")
}

#[must_use]
pub fn old_header_name(suffix: &str) -> String {
    format!("x-memory-{suffix}")
}

#[must_use]
pub fn header_value<'a>(headers: &'a [(String, String)], suffix: &str) -> Option<&'a str> {
    let find = |n: String| {
        headers
            .iter()
            .find(|(k, _)| *k == n)
            .map(|(_, v)| v.as_str())
    };
    find(header_name(suffix)).or_else(|| find(old_header_name(suffix)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: [&str; 4] = [
        "BFM_DATA_DIR",
        "BFM_DATABASE_URL",
        "BFM_LLM_API_KEY",
        "BFM_UPGRADE_FREE_BYTES",
    ];

    #[test]
    fn every_old_name_has_a_new_twin_and_both_resolve() {
        for name in SAMPLE {
            let old = old_env_name(name).unwrap_or_default();
            assert!(old.starts_with(OLD_ENV), "{name}");
            assert_eq!(
                env_value(&env_of([(old.as_str(), "o")]), name).as_deref(),
                Some("o")
            );
            assert_eq!(
                env_value(&env_of([(name, "n")]), name).as_deref(),
                Some("n")
            );
        }
    }

    #[test]
    fn the_new_name_wins_over_the_old_one() {
        let env = env_of([("BFM_X", "new"), ("MEMORY_X", "old")]);
        assert_eq!(env_value(&env, "BFM_X").as_deref(), Some("new"));
        let env = env_of([("BFM_X", ""), ("MEMORY_X", "old")]);
        assert_eq!(env_value(&env, "BFM_X").as_deref(), Some("old"));
        assert_eq!(env_value(&env, "BFM_Y"), None);
        assert_eq!(env_value(&env, "MEMORY_X").as_deref(), Some("old"));
    }

    #[test]
    fn the_state_dir_prefers_a_bfm_dir_that_holds_a_store_else_an_existing_memory_dir() {
        let has = |set: &'static [&'static str]| move |p: &str| set.contains(&p);
        let dir = |e: &'static [&'static str], f: &'static [&'static str]| {
            state_dir_with("/h", has(e), has(f))
        };
        assert_eq!(dir(&[], &[]), "/h/.bfm");
        assert_eq!(
            state_dir_with("/h/", has(&["/h/.memory"]), has(&[])),
            "/h/.memory"
        );
        assert_eq!(dir(&["/h/.bfm"], &[]), "/h/.bfm");
        assert_eq!(dir(&["/h/.bfm", "/h/.memory"], &["/h/.bfm"]), "/h/.bfm");
        assert_eq!(dir(&["/h/.bfm", "/h/.memory"], &[]), "/h/.memory");
    }

    #[test]
    fn a_bfm_dir_holding_nothing_does_not_hide_a_memory_dir_on_disk() {
        let h = std::env::temp_dir().join(format!("bfm-sd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&h);
        let home = h.to_string_lossy().into_owned();
        assert!(std::fs::create_dir_all(h.join(".memory/data/x")).is_ok());
        assert!(std::fs::create_dir_all(h.join(".bfm/data")).is_ok());
        assert!(std::fs::write(h.join(".bfm/keep.txt"), "x").is_ok());
        assert_eq!(state_dir(&home), format!("{home}/.memory"));
        assert!(std::fs::write(h.join(".bfm/data/y"), "x").is_ok());
        assert_eq!(state_dir(&home), format!("{home}/.bfm"));
        assert!(std::fs::remove_file(h.join(".bfm/data/y")).is_ok());
        assert!(std::fs::write(h.join(".bfm/bfm.toml"), "").is_ok());
        assert_eq!(state_dir(&home), format!("{home}/.bfm"));
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn the_config_name_prefers_bfm_toml() {
        let dir = std::env::temp_dir().join(format!("bfm-compat-{}", std::process::id()));
        assert!(std::fs::create_dir_all(&dir).is_ok());
        let d = dir.to_string_lossy().into_owned();
        assert_eq!(config_name_in(&d), "bfm.toml");
        assert!(std::fs::write(dir.join("memory.toml"), "").is_ok());
        assert_eq!(config_name_in(&d), "memory.toml");
        assert!(std::fs::write(dir.join("bfm.toml"), "").is_ok());
        assert_eq!(config_name_in(&d), "bfm.toml");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_header_resolves_under_either_name() {
        let h = |k: &str| vec![(k.to_owned(), "5".to_owned())];
        assert_eq!(header_value(&h("x-bfm-stale-ok"), "stale-ok"), Some("5"));
        assert_eq!(header_value(&h("x-memory-stale-ok"), "stale-ok"), Some("5"));
        assert_eq!(header_value(&h("x-other"), "stale-ok"), None);
        let both = vec![
            ("x-memory-cache".to_owned(), "old".to_owned()),
            ("x-bfm-cache".to_owned(), "new".to_owned()),
        ];
        assert_eq!(header_value(&both, "cache"), Some("new"));
    }
}

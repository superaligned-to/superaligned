//! The one resolver for the product's names: environment variables, the state
//! directory, the config file and request headers.

use std::collections::BTreeMap;

pub type Env = BTreeMap<String, String>;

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
pub fn env_value(env: &Env, name: &str) -> Option<String> {
    env.get(name).filter(|v| !v.is_empty()).cloned()
}

#[must_use]
pub fn env_var(name: &str) -> Option<String> {
    env_value(&process_env(), name)
}

#[must_use]
pub fn state_dir(home: &str) -> String {
    format!("{}/.bfm", home.trim_end_matches('/'))
}

#[must_use]
pub fn home_config(home: &str) -> String {
    format!("{}/bfm.toml", state_dir(home))
}

#[must_use]
pub fn header_name(suffix: &str) -> String {
    format!("x-bfm-{suffix}")
}

#[must_use]
pub fn header_value<'a>(headers: &'a [(String, String)], suffix: &str) -> Option<&'a str> {
    let n = header_name(suffix);
    headers
        .iter()
        .find(|(k, _)| *k == n)
        .map(|(_, v)| v.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: [&str; 3] = ["BFM_DATA_DIR", "BFM_DATABASE_URL", "BFM_LLM_API_KEY"];

    #[test]
    fn a_bfm_name_resolves() {
        for name in SAMPLE {
            assert_eq!(
                env_value(&env_of([(name, "n")]), name).as_deref(),
                Some("n")
            );
        }
    }

    #[test]
    fn the_state_dir_and_config_live_under_dot_bfm() {
        assert_eq!(state_dir("/h"), "/h/.bfm");
        assert_eq!(state_dir("/h/"), "/h/.bfm");
        assert_eq!(home_config("/h/"), "/h/.bfm/bfm.toml");
    }

    #[test]
    fn a_header_resolves_under_the_bfm_name_only() {
        let h = |k: &str| vec![(k.to_owned(), "5".to_owned())];
        assert_eq!(header_value(&h("x-bfm-stale-ok"), "stale-ok"), Some("5"));
        assert_eq!(header_value(&h("x-other"), "stale-ok"), None);
    }
}

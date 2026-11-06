//! Environment lookups.
//!
//! `Env` is an owned `BTreeMap<String, String>`: an absent key is an unset
//! variable and an empty string is a set-but-empty one. Callers build it from
//! the process (`process_env`) or from a test's pairs.

use std::collections::BTreeMap;

/// Environment lookups: an absent key is unset, `""` is set and empty. A plain
/// map rather than a newtype, so a caller can hand the process environment, a
/// parsed `.env`, or a test's pairs to the same functions.
pub type Env = BTreeMap<String, String>;

/// Shorthand for a `map` of environment entries, mirroring an object literal.
#[must_use]
pub fn env_of<const N: usize>(pairs: [(&str, &str); N]) -> Env {
    pairs
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

/// Every variable of the current process; the production constructor.
#[must_use]
pub fn process_env() -> Env {
    std::env::vars().collect()
}

/// The value of `name`, with an empty value read as unset.
#[must_use]
pub fn env_value(env: &Env, name: &str) -> Option<String> {
    env.get(name).filter(|v| !v.is_empty()).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_value_is_unset() {
        let env = env_of([("MEMORY_X", "x"), ("MEMORY_Y", "")]);
        assert_eq!(env_value(&env, "MEMORY_X").as_deref(), Some("x"));
        assert_eq!(env_value(&env, "MEMORY_Y"), None);
        assert_eq!(env_value(&env, "MEMORY_Z"), None);
    }
}

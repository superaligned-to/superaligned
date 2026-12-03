use bfm_engine::core::compat::{Env, env_value};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessSettings {
    pub url: Option<String>,
    pub token: Option<String>,
}

fn env_trimmed(env: &Env, name: &str) -> Option<String> {
    env_value(env, name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

#[must_use]
pub fn read_settings(env: &Env) -> HarnessSettings {
    HarnessSettings {
        url: env_trimmed(env, "SUPERALIGNED_URL").or_else(|| env_trimmed(env, "BFM_URL")),
        token: env_trimmed(env, "SUPERALIGNED_TOKEN").or_else(|| env_trimmed(env, "BFM_TOKEN")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn superaligned_env_overrides_bfm_fallback_and_ignores_blank_values() {
        let mut env = Env::new();
        assert_eq!(
            read_settings(&env),
            HarnessSettings {
                url: None,
                token: None,
            }
        );

        env.insert("BFM_URL".to_owned(), " http://127.0.0.1:9000 ".to_owned());
        env.insert("BFM_TOKEN".to_owned(), " tok-bfm ".to_owned());
        assert_eq!(
            read_settings(&env),
            HarnessSettings {
                url: Some("http://127.0.0.1:9000".to_owned()),
                token: Some("tok-bfm".to_owned()),
            }
        );

        env.insert("SUPERALIGNED_URL".to_owned(), "   ".to_owned());
        env.insert("SUPERALIGNED_TOKEN".to_owned(), "".to_owned());
        assert_eq!(
            read_settings(&env),
            HarnessSettings {
                url: Some("http://127.0.0.1:9000".to_owned()),
                token: Some("tok-bfm".to_owned()),
            }
        );

        env.insert(
            "SUPERALIGNED_URL".to_owned(),
            "https://mem.example.com".to_owned(),
        );
        env.insert("SUPERALIGNED_TOKEN".to_owned(), " tok-sa ".to_owned());
        assert_eq!(
            read_settings(&env),
            HarnessSettings {
                url: Some("https://mem.example.com".to_owned()),
                token: Some("tok-sa".to_owned()),
            }
        );
    }
}

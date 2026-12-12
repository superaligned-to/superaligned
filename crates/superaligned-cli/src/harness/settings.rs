use superaligned_engine::core::compat::{Env, env_value};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessSettings {
    pub url: Option<String>,
    pub token: Option<String>,
}

pub(crate) fn env_trimmed(env: &Env, name: &str) -> Option<String> {
    env_value(env, name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

#[must_use]
pub fn read_settings(env: &Env) -> HarnessSettings {
    HarnessSettings {
        url: env_trimmed(env, "SUPERALIGNED_URL"),
        token: env_trimmed(env, "SUPERALIGNED_TOKEN"),
    }
}

#[must_use]
pub fn read_worker_token(env: &Env) -> Option<String> {
    env_trimmed(env, "SUPERALIGNED_WORKER_TOKEN")
        .or_else(|| env_trimmed(env, "SUPERALIGNED_ACLP_TOKEN"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_come_from_the_environment_and_ignore_blank_values() {
        let mut env = Env::new();
        assert_eq!(
            read_settings(&env),
            HarnessSettings {
                url: None,
                token: None,
            }
        );

        env.insert("SUPERALIGNED_URL".to_owned(), "   ".to_owned());
        env.insert("SUPERALIGNED_TOKEN".to_owned(), "".to_owned());
        assert_eq!(
            read_settings(&env),
            HarnessSettings {
                url: None,
                token: None,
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

    #[test]
    fn worker_token_prefers_the_worker_variable_over_the_aclp_one() {
        let mut env = Env::new();
        assert_eq!(read_worker_token(&env), None);

        env.insert(
            "SUPERALIGNED_ACLP_TOKEN".to_owned(),
            " aclp-tok ".to_owned(),
        );
        assert_eq!(read_worker_token(&env).as_deref(), Some("aclp-tok"));

        env.insert(
            "SUPERALIGNED_WORKER_TOKEN".to_owned(),
            " worker-tok ".to_owned(),
        );
        assert_eq!(read_worker_token(&env).as_deref(), Some("worker-tok"));

        env.insert("SUPERALIGNED_WORKER_TOKEN".to_owned(), "   ".to_owned());
        assert_eq!(read_worker_token(&env).as_deref(), Some("aclp-tok"));
    }
}

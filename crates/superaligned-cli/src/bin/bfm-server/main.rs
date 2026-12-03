#![forbid(unsafe_code)]
#![recursion_limit = "512"]

use bfm_engine::core::compat::{Env, env_value, process_env};
use bfm_engine::server::boot::{BootOpts, boot, runtime};
use bfm_engine::service::config::{
    ADMIN_TOKEN_ENV, Config, env_config, parse_config, require_database_url,
};

mod probe;

const ENV_ALIASES: [(&str, &str); 11] = [
    ("SUPERALIGNED_DATABASE_URL", "BFM_DATABASE_URL"),
    ("SUPERALIGNED_LISTEN_ADDRESS", "BFM_LISTEN_ADDRESS"),
    ("SUPERALIGNED_LISTEN_PORT", "BFM_LISTEN_PORT"),
    ("SUPERALIGNED_AUTH_MODE", "BFM_AUTH_MODE"),
    ("SUPERALIGNED_PUBLIC_URL", "BFM_PUBLIC_URL"),
    ("SUPERALIGNED_ALLOWED_HOSTS", "BFM_ALLOWED_HOSTS"),
    ("SUPERALIGNED_ADMIN_TOKEN", "BFM_ADMIN_TOKEN"),
    ("SUPERALIGNED_LOG_LEVEL", "BFM_LOG_LEVEL"),
    ("SUPERALIGNED_PG_POOL_MAX", "BFM_PG_POOL_MAX"),
    (
        "SUPERALIGNED_HTTP_MAX_CONNECTIONS",
        "BFM_HTTP_MAX_CONNECTIONS",
    ),
    (
        "SUPERALIGNED_PROJECTION_MEMORY_MB",
        "BFM_PROJECTION_MEMORY_MB",
    ),
];

fn trimmed(env: &Env, name: &str) -> Option<String> {
    env_value(env, name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn trimmed_alias(env: &Env, primary: &str, legacy: &str) -> Option<String> {
    trimmed(env, primary).or_else(|| trimmed(env, legacy))
}

fn effective_env(env: &Env) -> Env {
    let mut out = env.clone();
    for (primary, legacy) in ENV_ALIASES {
        if let Some(val) = trimmed_alias(env, primary, legacy) {
            out.insert(primary.to_owned(), val.clone());
            out.insert(legacy.to_owned(), val);
        }
    }
    if let Some(token) = trimmed_alias(env, "SUPERALIGNED_ADMIN_TOKEN", "BFM_ADMIN_TOKEN")
        .or_else(|| trimmed(env, ADMIN_TOKEN_ENV))
    {
        out.insert("SUPERALIGNED_ADMIN_TOKEN".to_owned(), token.clone());
        out.insert("BFM_ADMIN_TOKEN".to_owned(), token.clone());
        out.insert(ADMIN_TOKEN_ENV.to_owned(), token);
    }
    out
}

fn config_of(env: &Env) -> Result<Config, String> {
    if let Some(addr) = trimmed_alias(env, "SUPERALIGNED_LISTEN_ADDRESS", "BFM_LISTEN_ADDRESS")
        && addr.parse::<std::net::IpAddr>().is_err()
    {
        return Err(format!(
            "SUPERALIGNED_LISTEN_ADDRESS \"{addr}\" is not an IP address, such as 0.0.0.0 or ::"
        ));
    }
    if let Some(u) = trimmed_alias(env, "SUPERALIGNED_PUBLIC_URL", "BFM_PUBLIC_URL") {
        let ok = url::Url::parse(&u).is_ok_and(|p| {
            matches!(p.scheme(), "http" | "https")
                && p.host_str().is_some()
                && p.username().is_empty()
                && p.password().is_none()
        });
        if !ok {
            return Err(format!(
                "SUPERALIGNED_PUBLIC_URL \"{u}\" must be an http or https URL with a host, such as https://bfm.example.com"
            ));
        }
    }
    if let Some(token) = trimmed_alias(env, "SUPERALIGNED_ADMIN_TOKEN", "BFM_ADMIN_TOKEN")
        .or_else(|| trimmed(env, ADMIN_TOKEN_ENV))
        && !(token.len() >= 32
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
    {
        return Err(
            "SUPERALIGNED_ADMIN_TOKEN must be at least 32 letters, digits, _ or -, such as the output of `openssl rand -hex 32`"
                .to_owned(),
        );
    }
    let normalized = effective_env(env);
    parse_config(&env_config(&normalized), &normalized)
        .and_then(require_database_url)
        .map_err(|e| e.text().to_owned())
}

fn run() -> Result<(), String> {
    let env = effective_env(&process_env());
    let cfg = config_of(&env)?;
    let rt = runtime().map_err(|e| e.to_string())?;
    rt.block_on(async {
        let booted = boot(
            cfg,
            BootOpts {
                env: Some(env),
                ..BootOpts::default()
            },
        )
        .await
        .map_err(|e| e.to_string())?;
        booted.wait_for_signal().await;
        Ok(())
    })
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("bfm-server {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("probe") {
        std::process::exit(i32::from(!probe::ready(probe::port_of(&process_env()))));
    }
    if let Err(e) = run() {
        bfm_engine::core::log::error(
            "server",
            "bfm-server failed to start",
            &[("error", serde_json::Value::String(e))],
        );
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use bfm_engine::core::compat::env_of;
    use bfm_engine::server::transport::{guard_policy_for, host_refusal};

    use bfm_engine::service::config::AuthMode;

    use super::*;

    const URL: (&str, &str) = ("SUPERALIGNED_DATABASE_URL", "postgres://u:p@db/bfm");
    const LEGACY_URL: (&str, &str) = ("BFM_DATABASE_URL", "postgres://legacy:p@db/bfm");

    #[test]
    fn the_database_url_alone_is_a_config() {
        let cfg = config_of(&env_of([URL])).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.database_url, URL.1);
        assert_eq!(cfg.listen_address, "0.0.0.0");
        assert_eq!(cfg.listen_port, 8787);

        let legacy = config_of(&env_of([LEGACY_URL])).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(legacy.database_url, LEGACY_URL.1);

        let override_cfg = config_of(&env_of([LEGACY_URL, URL])).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(override_cfg.database_url, URL.1);
    }

    #[test]
    fn a_missing_database_url_is_refused() {
        assert!(config_of(&Env::new()).is_err());
    }

    #[test]
    fn the_public_url_host_passes_and_another_is_refused() {
        let cfg = config_of(&env_of([
            URL,
            ("SUPERALIGNED_PUBLIC_URL", "http://bfm.test"),
            ("SUPERALIGNED_AUTH_MODE", "tokens"),
            ("SUPERALIGNED_LISTEN_ADDRESS", "127.0.0.1"),
            ("SUPERALIGNED_ALLOWED_HOSTS", "extra.test"),
            ("SUPERALIGNED_LISTEN_PORT", "18787"),
        ]))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.listen_port, 18787);
        assert_eq!(cfg.allowed_hosts.as_deref(), Some("extra.test"));
        let policy = guard_policy_for(&cfg);
        assert!(host_refusal(Some("bfm.test"), &policy).is_none());
        assert!(host_refusal(Some("extra.test"), &policy).is_none());
        assert!(host_refusal(Some("evil.test"), &policy).is_some());

        let legacy = config_of(&env_of([
            LEGACY_URL,
            ("BFM_PUBLIC_URL", "http://legacy.test"),
            ("BFM_AUTH_MODE", "tokens"),
            ("BFM_LISTEN_ADDRESS", "127.0.0.1"),
        ]))
        .unwrap_or_else(|e| panic!("{e}"));
        let legacy_policy = guard_policy_for(&legacy);
        assert!(host_refusal(Some("legacy.test"), &legacy_policy).is_none());
        assert!(host_refusal(Some("evil.test"), &legacy_policy).is_some());
    }

    #[test]
    fn invalid_listen_address_and_public_url_are_refused() {
        for (name, val, expected_var) in [
            (
                "SUPERALIGNED_LISTEN_ADDRESS",
                "not-an-ip",
                "SUPERALIGNED_LISTEN_ADDRESS",
            ),
            (
                "SUPERALIGNED_LISTEN_ADDRESS",
                "localhost",
                "SUPERALIGNED_LISTEN_ADDRESS",
            ),
            (
                "BFM_LISTEN_ADDRESS",
                "localhost",
                "SUPERALIGNED_LISTEN_ADDRESS",
            ),
            (
                "SUPERALIGNED_PUBLIC_URL",
                "not a url",
                "SUPERALIGNED_PUBLIC_URL",
            ),
            (
                "SUPERALIGNED_PUBLIC_URL",
                "ftp://bfm.test",
                "SUPERALIGNED_PUBLIC_URL",
            ),
            (
                "BFM_PUBLIC_URL",
                concat!("https://user", ":", "pw@bfm.test"),
                "SUPERALIGNED_PUBLIC_URL",
            ),
        ] {
            let e = config_of(&env_of([URL, (name, val)]))
                .err()
                .unwrap_or_default();
            assert!(e.contains(expected_var), "{name}={val}: {e}");
        }
    }

    #[test]
    fn the_admin_token_becomes_the_admin_account_and_a_weak_one_is_refused() {
        let token = "f".repeat(32);
        let cfg = config_of(&env_of([
            URL,
            ("SUPERALIGNED_AUTH_MODE", "tokens"),
            ("SUPERALIGNED_ADMIN_TOKEN", &token),
        ]))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.auth_mode, AuthMode::Tokens);
        assert!(cfg.has_admin());

        let legacy = config_of(&env_of([
            LEGACY_URL,
            ("BFM_AUTH_MODE", "tokens"),
            ("BFM_ADMIN_TOKEN", &token),
        ]))
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(legacy.has_admin());

        let unset = config_of(&env_of([URL, ("SUPERALIGNED_AUTH_MODE", "tokens")]))
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(!unset.has_admin());
        for var in ["SUPERALIGNED_ADMIN_TOKEN", "BFM_ADMIN_TOKEN"] {
            for weak in [
                "hunter2",
                &"f".repeat(31),
                &format!("{token} {token}"),
                &format!("{token}!"),
            ] {
                let e = config_of(&env_of([URL, (var, weak)]))
                    .err()
                    .unwrap_or_default();
                assert!(e.starts_with("SUPERALIGNED_ADMIN_TOKEN must be"), "{e}");
                assert!(!e.contains(weak), "{e}");
            }
        }
    }
}

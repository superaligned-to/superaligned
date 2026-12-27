#![forbid(unsafe_code)]
#![recursion_limit = "512"]

use superaligned_engine::core::compat::{Env, env_value, process_env};
use superaligned_engine::server::boot::{BootOpts, boot, runtime};
use superaligned_engine::service::config::{
    ADMIN_TOKEN_ENV, Config, env_config, parse_config, require_database_url,
};

mod probe;

const ENV_NAMES: [&str; 20] = [
    "SUPERALIGNED_DATABASE_URL",
    "SUPERALIGNED_LISTEN_ADDRESS",
    "SUPERALIGNED_LISTEN_PORT",
    "SUPERALIGNED_AUTH_MODE",
    "SUPERALIGNED_PUBLIC_URL",
    "SUPERALIGNED_ALLOWED_HOSTS",
    ADMIN_TOKEN_ENV,
    "SUPERALIGNED_LOG_LEVEL",
    "SUPERALIGNED_PG_POOL_MAX",
    "SUPERALIGNED_HTTP_MAX_CONNECTIONS",
    "SUPERALIGNED_PROJECTION_MEMORY_MB",
    "SUPERALIGNED_VECTOR_MEMORY_MB",
    "SUPERALIGNED_METRICS_ADDRESS",
    "OTEL_EXPORTER_OTLP_ENDPOINT",
    "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
    "OTEL_EXPORTER_OTLP_HEADERS",
    "OTEL_SERVICE_NAME",
    "OTEL_RESOURCE_ATTRIBUTES",
    "OTEL_TRACES_SAMPLER_ARG",
    "OTEL_SDK_DISABLED",
];

fn trimmed(env: &Env, name: &str) -> Option<String> {
    env_value(env, name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn effective_env(env: &Env) -> Env {
    let mut out = env.clone();
    for name in ENV_NAMES {
        if let Some(val) = trimmed(env, name) {
            out.insert(name.to_owned(), val);
        }
    }
    out
}

fn config_of(env: &Env) -> Result<Config, String> {
    if let Some(addr) = trimmed(env, "SUPERALIGNED_LISTEN_ADDRESS")
        && addr.parse::<std::net::IpAddr>().is_err()
    {
        return Err(format!(
            "SUPERALIGNED_LISTEN_ADDRESS \"{addr}\" is not an IP address, such as 0.0.0.0 or ::"
        ));
    }
    if let Some(u) = trimmed(env, "SUPERALIGNED_PUBLIC_URL") {
        let ok = url::Url::parse(&u).is_ok_and(|p| {
            matches!(p.scheme(), "http" | "https")
                && p.host_str().is_some()
                && p.username().is_empty()
                && p.password().is_none()
        });
        if !ok {
            return Err(format!(
                "SUPERALIGNED_PUBLIC_URL \"{u}\" must be an http or https URL with a host, such as https://superaligned.example.com"
            ));
        }
    }
    if let Some(token) = trimmed(env, ADMIN_TOKEN_ENV)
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

fn legacy_db_url(dsn: &str, err: &str) -> Option<String> {
    if !err.contains("(SQLSTATE 3D000)") {
        return None;
    }
    let mut u = url::Url::parse(dsn).ok()?;
    if u.path() != "/superaligned" {
        return None;
    }
    u.set_path("bfm");
    Some(u.to_string())
}

fn run() -> Result<(), String> {
    let cfg = config_of(&process_env())?;
    let rt = runtime().map_err(|e| e.to_string())?;
    rt.block_on(async {
        let booted = match boot(cfg.clone(), BootOpts::default()).await {
            Ok(b) => b,
            Err(e) => {
                let Some(url) = legacy_db_url(&cfg.database_url, &e.0) else {
                    return Err(e.to_string());
                };
                superaligned_engine::core::log::warn(
                    "server",
                    "database superaligned does not exist yet; using database bfm until it is renamed",
                    &[],
                );
                boot(
                    Config {
                        database_url: url,
                        ..cfg
                    },
                    BootOpts::default(),
                )
                .await
                .map_err(|fallback| format!("{e}; database bfm also failed: {fallback}"))?
            }
        };
        booted.wait_for_signal().await;
        Ok(())
    })
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("superaligned-server {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("probe") {
        std::process::exit(i32::from(!probe::ready(probe::port_of(&process_env()))));
    }
    if let Err(e) = run() {
        superaligned_engine::core::log::error(
            "server",
            "superaligned-server failed to start",
            &[("error", serde_json::Value::String(e))],
        );
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use superaligned_engine::core::compat::env_of;
    use superaligned_engine::server::transport::{guard_policy_for, host_refusal};

    use superaligned_engine::service::config::AuthMode;

    use super::*;

    const URL: (&str, &str) = (
        "SUPERALIGNED_DATABASE_URL",
        "postgres://u:p@db/superaligned",
    );

    #[test]
    fn only_a_missing_superaligned_database_falls_back_to_bfm() {
        let missing = "db error: FATAL: database \"superaligned\" does not exist (SQLSTATE 3D000)";
        assert_eq!(
            legacy_db_url(
                "postgres://memory:pw@db:5432/superaligned?sslmode=disable",
                missing
            ),
            Some("postgres://memory:pw@db:5432/bfm?sslmode=disable".to_owned())
        );
        assert_eq!(
            legacy_db_url("postgres://memory:pw@db:5432/other", missing),
            None
        );
        assert_eq!(
            legacy_db_url(
                "postgres://memory:pw@db:5432/superaligned",
                "db error: FATAL: password authentication failed (SQLSTATE 28P01)"
            ),
            None
        );
    }

    #[tokio::test]
    async fn a_missing_database_reports_sqlstate_3d000() {
        let Some(url) =
            superaligned_engine::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL")
        else {
            eprintln!("missing database test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset");
            return;
        };
        let mut u = url::Url::parse(&url).unwrap_or_else(|e| panic!("{e}"));
        u.set_path(&format!("absent_{}", uuid::Uuid::new_v4().simple()));
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .and_then(|l| l.local_addr())
            .map(|a| a.port().to_string())
            .unwrap_or_else(|e| panic!("{e}"));
        let cfg = config_of(&env_of([
            ("SUPERALIGNED_DATABASE_URL", u.as_str()),
            ("SUPERALIGNED_AUTH_MODE", "none"),
            ("SUPERALIGNED_LISTEN_ADDRESS", "127.0.0.1"),
            ("SUPERALIGNED_LISTEN_PORT", &port),
        ]))
        .unwrap_or_else(|e| panic!("{e}"));
        let err = boot(cfg, BootOpts::default())
            .await
            .err()
            .unwrap_or_else(|| panic!("boot must fail"));
        assert!(err.0.contains("(SQLSTATE 3D000)"), "{}", err.0);
    }

    #[test]
    fn the_database_url_alone_is_a_config() {
        let cfg = config_of(&env_of([URL])).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.database_url, URL.1);
        assert_eq!(cfg.listen_address, "0.0.0.0");
        assert_eq!(cfg.listen_port, 8787);
    }

    #[test]
    fn a_missing_database_url_is_refused() {
        assert!(config_of(&Env::new()).is_err());
    }

    #[test]
    fn the_public_url_host_passes_and_another_is_refused() {
        let cfg = config_of(&env_of([
            URL,
            ("SUPERALIGNED_PUBLIC_URL", "http://superaligned.test"),
            ("SUPERALIGNED_AUTH_MODE", "tokens"),
            ("SUPERALIGNED_LISTEN_ADDRESS", "127.0.0.1"),
            ("SUPERALIGNED_ALLOWED_HOSTS", "extra.test"),
            ("SUPERALIGNED_LISTEN_PORT", "18787"),
        ]))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.listen_port, 18787);
        assert_eq!(cfg.allowed_hosts.as_deref(), Some("extra.test"));
        let policy = guard_policy_for(&cfg);
        assert!(host_refusal(Some("superaligned.test"), &policy).is_none());
        assert!(host_refusal(Some("extra.test"), &policy).is_none());
        assert!(host_refusal(Some("evil.test"), &policy).is_some());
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
                "SUPERALIGNED_PUBLIC_URL",
                "not a url",
                "SUPERALIGNED_PUBLIC_URL",
            ),
            (
                "SUPERALIGNED_PUBLIC_URL",
                "ftp://superaligned.test",
                "SUPERALIGNED_PUBLIC_URL",
            ),
            (
                "SUPERALIGNED_PUBLIC_URL",
                concat!("https://user", ":", "pw@superaligned.test"),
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

        let unset = config_of(&env_of([URL, ("SUPERALIGNED_AUTH_MODE", "tokens")]))
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(!unset.has_admin());
        for weak in [
            "hunter2",
            &"f".repeat(31),
            &format!("{token} {token}"),
            &format!("{token}!"),
        ] {
            let e = config_of(&env_of([URL, ("SUPERALIGNED_ADMIN_TOKEN", weak)]))
                .err()
                .unwrap_or_default();
            assert!(e.starts_with("SUPERALIGNED_ADMIN_TOKEN must be"), "{e}");
            assert!(!e.contains(weak), "{e}");
        }
    }

    #[test]
    fn telemetry_env_reaches_server_config_and_rejects_bad_metrics_addr() {
        let cfg = config_of(&env_of([
            URL,
            ("SUPERALIGNED_METRICS_ADDRESS", "0.0.0.0:9464"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://otel:4318"),
            ("OTEL_SERVICE_NAME", "sa-prod"),
        ]))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            cfg.telemetry.metrics_address.as_deref(),
            Some("0.0.0.0:9464")
        );
        assert_eq!(cfg.telemetry.service_name, "sa-prod");

        let err = config_of(&env_of([
            URL,
            ("SUPERALIGNED_METRICS_ADDRESS", "not-an-ip"),
        ]))
        .err()
        .unwrap_or_default();
        assert!(err.contains("SUPERALIGNED_METRICS_ADDRESS"), "{err}");
    }
}

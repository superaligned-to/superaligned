#![forbid(unsafe_code)]
#![recursion_limit = "512"]

use bfm_engine::core::compat::{Env, env_value, process_env};
use bfm_engine::server::boot::{BootOpts, boot, runtime};
use bfm_engine::service::config::{
    ADMIN_TOKEN_ENV, Config, default_home, env_config, parse_config,
};

mod probe;

fn trimmed(env: &Env, name: &str) -> Option<String> {
    env_value(env, name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn config_of(env: &Env) -> Result<Config, String> {
    if let Some(driver) = trimmed(env, "BFM_STORAGE_DRIVER").filter(|d| d != "postgres") {
        return Err(format!(
            "bfm-server runs on Postgres only: BFM_STORAGE_DRIVER \"{driver}\" is not supported, set BFM_DATABASE_URL and drop BFM_STORAGE_DRIVER"
        ));
    }
    if let Some(addr) = trimmed(env, "BFM_LISTEN_ADDRESS")
        && addr.parse::<std::net::IpAddr>().is_err()
    {
        return Err(format!(
            "BFM_LISTEN_ADDRESS \"{addr}\" is not an IP address, such as 0.0.0.0 or ::"
        ));
    }
    if let Some(u) = trimmed(env, "BFM_PUBLIC_URL") {
        let ok = url::Url::parse(&u).is_ok_and(|p| {
            matches!(p.scheme(), "http" | "https")
                && p.host_str().is_some()
                && p.username().is_empty()
                && p.password().is_none()
        });
        if !ok {
            return Err(format!(
                "BFM_PUBLIC_URL \"{u}\" must be an http or https URL with a host, such as https://bfm.example.com"
            ));
        }
    }
    if let Some(token) = trimmed(env, ADMIN_TOKEN_ENV)
        && !(token.len() >= 32
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
    {
        return Err(format!(
            "{ADMIN_TOKEN_ENV} must be at least 32 letters, digits, _ or -, such as the output of `openssl rand -hex 32`"
        ));
    }
    let data_dir = trimmed(env, "BFM_DATA_DIR").unwrap_or_else(|| "/data".to_owned());
    parse_config(
        &env_config(env, &data_dir, "postgres"),
        env,
        &default_home(),
    )
    .map_err(|e| e.text().to_owned())
}

fn run() -> Result<(), String> {
    let env = process_env();
    let cfg = config_of(&env)?;
    let rt = runtime().map_err(|e| e.to_string())?;
    rt.block_on(async {
        let booted = boot(
            cfg,
            BootOpts {
                container: true,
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

    use bfm_engine::service::config::{AuthMode, StorageDriver};

    use super::*;

    const URL: (&str, &str) = ("BFM_DATABASE_URL", "postgres://u:p@db/bfm");

    #[test]
    fn a_padded_storage_driver_is_accepted() {
        let cfg = config_of(&env_of([URL, ("BFM_STORAGE_DRIVER", " postgres ")]))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.storage_driver, StorageDriver::Postgres);
    }

    #[test]
    fn the_database_url_alone_is_a_config() {
        let cfg = config_of(&env_of([URL])).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.storage_driver, StorageDriver::Postgres);
        assert_eq!(cfg.listen_address, "0.0.0.0");
        assert_eq!(cfg.listen_port, 8787);
    }

    #[test]
    fn a_missing_database_url_is_refused() {
        assert!(config_of(&Env::new()).is_err());
    }

    #[test]
    fn embedded_postgres_is_refused() {
        let e = config_of(&env_of([URL, ("BFM_STORAGE_DRIVER", "postgres-embedded")]))
            .err()
            .unwrap_or_default();
        assert!(e.contains("Postgres only"), "{e}");
    }

    #[test]
    fn the_public_url_host_passes_and_another_is_refused() {
        let cfg = config_of(&env_of([
            URL,
            ("BFM_PUBLIC_URL", "http://bfm.test"),
            ("BFM_AUTH_MODE", "tokens"),
            ("BFM_LISTEN_ADDRESS", "127.0.0.1"),
        ]))
        .unwrap_or_else(|e| panic!("{e}"));
        let policy = guard_policy_for(&cfg);
        assert!(host_refusal(Some("bfm.test"), &policy).is_none());
        assert!(host_refusal(Some("evil.test"), &policy).is_some());
    }

    #[test]
    fn invalid_listen_address_and_public_url_are_refused() {
        for (name, val) in [
            ("BFM_LISTEN_ADDRESS", "not-an-ip"),
            ("BFM_LISTEN_ADDRESS", "localhost"),
            ("BFM_PUBLIC_URL", "not a url"),
            ("BFM_PUBLIC_URL", "ftp://bfm.test"),
            ("BFM_PUBLIC_URL", "https://user:pw@bfm.test"),
        ] {
            let e = config_of(&env_of([URL, (name, val)]))
                .err()
                .unwrap_or_default();
            assert!(e.contains(name), "{name}={val}: {e}");
        }
    }

    #[test]
    fn the_admin_token_becomes_the_admin_account_and_a_weak_one_is_refused() {
        let token = "f".repeat(32);
        let cfg = config_of(&env_of([
            URL,
            ("BFM_AUTH_MODE", "tokens"),
            ("BFM_ADMIN_TOKEN", &token),
        ]))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.auth_mode, AuthMode::Tokens);
        assert!(cfg.has_admin());
        let unset = config_of(&env_of([URL, ("BFM_AUTH_MODE", "tokens")]))
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(!unset.has_admin());
        for weak in [
            "hunter2",
            &"f".repeat(31),
            &format!("{token} {token}"),
            &format!("{token}!"),
        ] {
            let e = config_of(&env_of([URL, ("BFM_ADMIN_TOKEN", weak)]))
                .err()
                .unwrap_or_default();
            assert!(e.starts_with("BFM_ADMIN_TOKEN must be"), "{e}");
            assert!(!e.contains(weak), "{e}");
        }
    }

    #[test]
    fn the_data_dir_is_trimmed() {
        let cfg = config_of(&env_of([URL, ("BFM_DATA_DIR", " /srv/bfm ")]))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.data_dir, "/srv/bfm");
    }
}

#![forbid(unsafe_code)]
#![recursion_limit = "512"]

use bfm_core::compat::{Env, env_value, process_env};
use bfm_server::boot::{BootOpts, boot, runtime};
use bfm_service::config::{Config, default_home, env_config, parse_config};

fn config_of(env: &Env) -> Result<Config, String> {
    if let Some(driver) = env_value(env, "BFM_STORAGE_DRIVER").filter(|d| d != "postgres") {
        return Err(format!(
            "bfm-server runs on Postgres only: BFM_STORAGE_DRIVER \"{driver}\" is not supported, set BFM_DATABASE_URL and drop BFM_STORAGE_DRIVER"
        ));
    }
    let data_dir = env_value(env, "BFM_DATA_DIR").unwrap_or_else(|| "/data".to_owned());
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
    if let Err(e) = run() {
        eprintln!("bfm-server: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use bfm_core::compat::env_of;
    use bfm_server::transport::{guard_policy_for, host_refusal};

    use bfm_service::config::StorageDriver;

    use super::*;

    const URL: (&str, &str) = ("BFM_DATABASE_URL", "postgres://u:p@db/bfm");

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
    fn sqlite_and_embedded_postgres_are_refused() {
        for driver in ["sqlite", "postgres-embedded"] {
            let e = config_of(&env_of([URL, ("BFM_STORAGE_DRIVER", driver)]))
                .err()
                .unwrap_or_default();
            assert!(e.contains("Postgres only"), "{driver}: {e}");
        }
    }

    #[test]
    fn the_public_url_host_passes_and_another_is_refused() {
        let cfg = config_of(&env_of([
            URL,
            ("BFM_PUBLIC_URL", "http://bfm.test"),
            ("BFM_LISTEN_ADDRESS", "127.0.0.1"),
        ]))
        .unwrap_or_else(|e| panic!("{e}"));
        let policy = guard_policy_for(&cfg);
        assert!(host_refusal(Some("bfm.test"), &policy).is_none());
        assert!(host_refusal(Some("evil.test"), &policy).is_some());
    }
}

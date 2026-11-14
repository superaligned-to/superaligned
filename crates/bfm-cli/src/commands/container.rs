use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::Path;

use bfm_core::compat::{Env, env_value};
use bfm_service::config::{env_config, load_config_file, parse_config};

use super::serve::{ServeOpts, run_serve};
use crate::harness::plan::path_join;
use crate::result::CommandResult;
use crate::sys::Sys;

const DATA_DIR: &str = "/data";

fn trimmed(env: &Env, name: &str) -> Option<String> {
    env_value(env, name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

pub fn ensure_container_config(data_dir: &str) -> Result<(String, bool), String> {
    let file = path_join(&[data_dir, bfm_core::compat::config_name_in(data_dir)]);
    if Path::new(&file).exists() {
        return Ok((file, false));
    }
    Err(file)
}

fn write_container_config(env: &Env, data_dir: &str, file: &str) -> Result<(), String> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(data_dir)
        .map_err(|e| e.to_string())?;
    let body = bfm_core::toml_json::to_string(&env_config(env, data_dir, "sqlite"));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(file)
        .map_err(|e| e.to_string())?;
    std::io::Write::write_all(&mut f, body.as_bytes()).map_err(|e| e.to_string())
}

pub async fn run_container(sys: &Sys) -> CommandResult {
    match container(&sys.env, &sys.home).await {
        Ok(r) => r,
        Err(e) => CommandResult::fail(vec![e]),
    }
}

/// A container runs no backup scheduler and its default backup directory
/// would sit on whatever the container happens to mount, so a configured
/// sink needs an explicit `backup_dir`.
pub fn backup_check(cfg: &bfm_service::config::Config) -> Result<(), String> {
    if cfg.backup_driver != bfm_service::config::BackupDriver::None && cfg.backup_dir.is_none() {
        return Err(format!(
            "backup_driver \"{}\" in a container needs an explicit backup_dir; containers run no backup scheduler, so run `bfm backup now` from your own scheduler",
            cfg.backup_driver.as_str()
        ));
    }
    Ok(())
}

async fn container(env: &Env, home: &str) -> Result<CommandResult, String> {
    let data_dir = trimmed(env, "BFM_DATA_DIR").unwrap_or_else(|| DATA_DIR.to_owned());
    let postgres = env_value(env, "BFM_STORAGE_DRIVER").as_deref() == Some("postgres");
    let mut created: Option<String> = None;
    let cfg = if postgres {
        parse_config(&env_config(env, &data_dir, "sqlite"), env, home)
            .map_err(|e| e.text().to_owned())?
    } else {
        let file = match ensure_container_config(&data_dir) {
            Ok((found, _)) => {
                if let Some(line) =
                    crate::dispatch::legacy_tree_notice(std::path::Path::new(&found), env, home)
                {
                    eprintln!("{line}");
                }
                found
            }
            Err(file) => {
                write_container_config(env, &data_dir, &file)?;
                created = Some(file.clone());
                file
            }
        };
        load_config_file(&file, env, home, true).map_err(|e| e.text().to_owned())?
    };
    if let Some(file) = created {
        println!("wrote {file} from the environment; edit it on the volume to change it");
    }
    backup_check(&cfg)?;
    Ok(run_serve(
        &cfg,
        &ServeOpts {
            container: true,
            env: Some(env.clone()),
            serve_lock: None,
            embedded_home: None,
            config_path: None,
        },
    )
    .await)
}

#[cfg(test)]
mod tests {
    use bfm_core::js_json::JsonValue;

    use super::*;

    fn cfg_of(raw: &str) -> bfm_service::config::Config {
        let v = bfm_core::toml_json::parse(raw).unwrap_or(JsonValue::Null);
        parse_config(&v, &Env::new(), "/home/x").unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn a_container_sink_needs_an_explicit_backup_dir() {
        assert!(backup_check(&cfg_of("data_dir = \"/data\"\n")).is_ok());
        let e = backup_check(&cfg_of(
            "data_dir = \"/data\"\nbackup_driver = \"filesystem\"\n",
        ))
        .err()
        .unwrap_or_default();
        assert!(e.contains("needs an explicit backup_dir"), "{e}");
        assert!(
            backup_check(&cfg_of(
                "data_dir = \"/data\"\nbackup_driver = \"filesystem\"\nbackup_dir = \"/backups\"\n"
            ))
            .is_ok()
        );
    }
    use bfm_core::compat::env_of;

    #[test]
    fn env_config_uses_personal_default_namespace_unless_selected() {
        assert_eq!(
            env_config(&Env::new(), "/data", "sqlite")
                .get("default_namespace")
                .and_then(JsonValue::as_str),
            Some("default")
        );
        assert_eq!(
            env_config(&env_of([("BFM_NAMESPACE", "work")]), "/data", "sqlite")
                .get("default_namespace")
                .and_then(JsonValue::as_str),
            Some("work")
        );
        let cfg = env_config(&Env::new(), "/data", "sqlite");
        let namespaces = cfg
            .get("namespaces")
            .and_then(JsonValue::as_array)
            .unwrap_or_else(|| panic!("container config has no namespaces array"));
        assert_eq!(
            namespaces[0].get("name").and_then(JsonValue::as_str),
            Some("default")
        );
        assert!(namespaces[0].get("readPrincipals").is_none());
        assert!(namespaces[0].get("writePrincipals").is_none());
    }

    #[test]
    fn a_fresh_volume_gets_bfm_toml() {
        let dir = std::env::temp_dir().join(format!("memory-container-{}", uuid::Uuid::new_v4()));
        let data_dir = dir.to_string_lossy().into_owned();
        let file = match ensure_container_config(&data_dir) {
            Err(file) => file,
            Ok(found) => panic!("{found:?}"),
        };
        assert!(write_container_config(&Env::new(), &data_dir, &file).is_ok());
        assert_eq!(ensure_container_config(&data_dir), Ok((file, false)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

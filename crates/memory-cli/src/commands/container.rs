use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::Path;

use memory_core::js_json::JsonValue;
use memory_service::config::{LlmProvider, load_config_file, parse_config};
use memory_service::env_compat::{Env, env_value};

use super::serve::{ServeOpts, run_serve};
use super::store_write::{obj, str_val};
use crate::harness::plan::path_join;
use crate::result::CommandResult;
use crate::sys::Sys;

const DATA_DIR: &str = "/data";

fn trimmed(env: &Env, name: &str) -> Option<String> {
    env_value(env, name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

pub fn container_config(env: &Env, data_dir: &str) -> JsonValue {
    let namespace = trimmed(env, "MEMORY_NAMESPACE").unwrap_or_else(|| "default".to_owned());
    let provider = trimmed(env, "MEMORY_LLM_PROVIDER")
        .unwrap_or_else(|| LlmProvider::OpenAi.as_str().to_owned());
    let mut m: Vec<(String, JsonValue)> = vec![
        ("data_dir".to_owned(), str_val(data_dir)),
        ("storage_driver".to_owned(), str_val("sqlite")),
        ("default_namespace".to_owned(), str_val(&namespace)),
        (
            "namespaces".to_owned(),
            JsonValue::Array(vec![obj(vec![("name", str_val(&namespace))])]),
        ),
        ("listen_address".to_owned(), str_val("0.0.0.0")),
        ("listen_port".to_owned(), JsonValue::Number(8787.0)),
        ("llm_provider".to_owned(), str_val(&provider)),
        (
            "codex_home".to_owned(),
            str_val(&path_join(&[data_dir, "codex"])),
        ),
    ];
    for (key, name) in [
        ("model_fast", "MEMORY_MODEL_FAST"),
        ("model_deep", "MEMORY_MODEL_DEEP"),
        ("llm_base_url", "MEMORY_LLM_BASE_URL"),
        ("embedding_model", "MEMORY_EMBEDDING_MODEL"),
    ] {
        if let Some(v) = trimmed(env, name) {
            m.push((key.to_owned(), str_val(&v)));
        }
    }
    JsonValue::Object(m)
}

pub fn ensure_container_config(data_dir: &str) -> Result<(String, bool), String> {
    let file = path_join(&[data_dir, "memory.toml"]);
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
    let body = memory_core::toml_json::to_string(&container_config(env, data_dir));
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
pub fn backup_check(cfg: &memory_service::config::Config) -> Result<(), String> {
    if cfg.backup_driver != memory_service::config::BackupDriver::None && cfg.backup_dir.is_none() {
        return Err(format!(
            "backup_driver \"{}\" in a container needs an explicit backup_dir; containers run no backup scheduler, so run `memory backup now` from your own scheduler",
            cfg.backup_driver.as_str()
        ));
    }
    Ok(())
}

async fn container(env: &Env, home: &str) -> Result<CommandResult, String> {
    let data_dir = trimmed(env, "MEMORY_DATA_DIR").unwrap_or_else(|| DATA_DIR.to_owned());
    let postgres = env_value(env, "MEMORY_STORAGE_DRIVER").as_deref() == Some("postgres");
    let mut created: Option<String> = None;
    let cfg = if postgres {
        parse_config(&container_config(env, &data_dir), env, home)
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
    use super::*;

    fn cfg_of(raw: &str) -> memory_service::config::Config {
        let v = memory_core::toml_json::parse(raw).unwrap_or(JsonValue::Null);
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
    use memory_service::env_compat::env_of;

    #[test]
    fn container_config_uses_personal_default_namespace_unless_selected() {
        assert_eq!(
            container_config(&Env::new(), "/data")
                .get("default_namespace")
                .and_then(JsonValue::as_str),
            Some("default")
        );
        assert_eq!(
            container_config(&env_of([("MEMORY_NAMESPACE", "work")]), "/data")
                .get("default_namespace")
                .and_then(JsonValue::as_str),
            Some("work")
        );
        let cfg = container_config(&Env::new(), "/data");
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
    fn a_fresh_volume_gets_memory_toml() {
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

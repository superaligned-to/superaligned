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
        ("dataDir".to_owned(), str_val(data_dir)),
        ("storageDriver".to_owned(), str_val("filesystem")),
        (
            "tokenStorePath".to_owned(),
            str_val(&path_join(&[data_dir, "tokens.json"])),
        ),
        ("defaultNamespace".to_owned(), str_val(&namespace)),
        (
            "namespaces".to_owned(),
            JsonValue::Array(vec![obj(vec![("name", str_val(&namespace))])]),
        ),
        ("listenAddress".to_owned(), str_val("0.0.0.0")),
        ("listenPort".to_owned(), JsonValue::Number(8787.0)),
        ("llmProvider".to_owned(), str_val(&provider)),
        (
            "codexHome".to_owned(),
            str_val(&path_join(&[data_dir, "codex"])),
        ),
    ];
    if let Some(u) = trimmed(env, "MEMORY_PUBLIC_URL") {
        m.push(("publicUrl".to_owned(), str_val(u.trim_end_matches('/'))));
    }
    for (key, name) in [
        ("modelFast", "MEMORY_MODEL_FAST"),
        ("modelDeep", "MEMORY_MODEL_DEEP"),
        ("llmBaseUrl", "MEMORY_LLM_BASE_URL"),
        ("embeddingModel", "MEMORY_EMBEDDING_MODEL"),
    ] {
        if let Some(v) = trimmed(env, name) {
            m.push((key.to_owned(), str_val(&v)));
        }
    }
    JsonValue::Object(m)
}

pub fn ensure_container_config(data_dir: &str) -> Result<(String, bool), String> {
    let file = path_join(&[data_dir, "memory.json"]);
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
    let body = format!(
        "{}\n",
        container_config(env, data_dir).to_json_pretty_string()
    );
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(file)
        .map_err(|e| e.to_string())?;
    std::io::Write::write_all(&mut f, body.as_bytes()).map_err(|e| e.to_string())
}

pub async fn run_container(argv: &[String], sys: &Sys) -> CommandResult {
    match container(argv, &sys.env, &sys.home).await {
        Ok(r) => r,
        Err(e) => CommandResult::fail(vec![e]),
    }
}

async fn container(argv: &[String], env: &Env, home: &str) -> Result<CommandResult, String> {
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
                    crate::dispatch::pin_driver(std::path::Path::new(&found), env, home)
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
    Ok(run_serve(
        &cfg,
        argv,
        &ServeOpts {
            container: true,
            env: Some(env.clone()),
            ui_dir: None,
            serve_lock: None,
            embedded_home: None,
        },
    )
    .await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use memory_service::env_compat::env_of;

    #[test]
    fn container_config_uses_personal_default_namespace_unless_selected() {
        assert_eq!(
            container_config(&Env::new(), "/data")
                .get("defaultNamespace")
                .and_then(JsonValue::as_str),
            Some("default")
        );
        assert_eq!(
            container_config(&env_of([("MEMORY_NAMESPACE", "work")]), "/data")
                .get("defaultNamespace")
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
    fn a_fresh_volume_gets_memory_json() {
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

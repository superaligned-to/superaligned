use std::path::{Path, PathBuf};

use memory_core::js_json::JsonValue;
use serde::{Deserialize, Serialize};

use crate::pg_embedded::private_dir;
use crate::private_file::write_private;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub run: String,
    pub from: String,
    pub to: String,
    pub dst: String,
    pub copied: bool,
    pub verified: bool,
    pub switched: bool,
}

#[must_use]
pub fn runs_dir(home: &str) -> PathBuf {
    Path::new(&memory_core::compat::state_dir(home)).join("migrations")
}

pub fn save(home: &str, m: &Manifest) -> Result<PathBuf, String> {
    let dir = runs_dir(home).join(&m.run);
    private_dir(&dir)?;
    let path = dir.join("manifest.json");
    let body = serde_json::to_string_pretty(m).map_err(|e| e.to_string())? + "\n";
    write_private(&path.to_string_lossy(), &body)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// The newest run between the same two stores that never finished.
#[must_use]
pub fn open_run(home: &str, from: &str, to: &str, dst: &str) -> Option<Manifest> {
    let mut runs: Vec<Manifest> = std::fs::read_dir(runs_dir(home))
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|e| std::fs::read_to_string(e.path().join("manifest.json")).ok())
        .filter_map(|s| serde_json::from_str::<Manifest>(&s).ok())
        .filter(|m| m.from == from && m.to == to && m.dst == dst && !m.verified)
        .collect();
    runs.sort_by(|a, b| a.run.cmp(&b.run));
    runs.pop()
}

pub struct Switch<'a> {
    pub driver: &'a str,
    pub database_url: Option<&'a str>,
    pub data_dir: Option<&'a str>,
}

/// Rewrites the store keys of the config after a copy of it is kept next to
/// the run's manifest.
pub fn switch_config(config_path: &str, run_dir: &Path, s: &Switch<'_>) -> Result<PathBuf, String> {
    let raw = std::fs::read_to_string(config_path).map_err(|e| format!("{config_path}: {e}"))?;
    let JsonValue::Object(mut entries) =
        memory_core::toml_json::parse(&raw).map_err(|e| format!("{config_path}: {e}"))?
    else {
        return Err(format!("{config_path} is not a TOML table"));
    };
    private_dir(run_dir)?;
    let backup = run_dir.join("config.before.toml");
    write_private(&backup.to_string_lossy(), &raw)
        .map_err(|e| format!("{}: {e}", backup.display()))?;
    entries.retain(|(k, _)| k != "database_url");
    let mut v = JsonValue::Object(entries);
    v.object_insert("storage_driver", JsonValue::String(s.driver.to_owned()));
    if let Some(u) = s.database_url {
        v.object_insert("database_url", JsonValue::String(u.to_owned()));
    }
    if let Some(d) = s.data_dir {
        v.object_insert("data_dir", JsonValue::String(d.to_owned()));
    }
    write_private(config_path, &memory_core::toml_json::to_string(&v))
        .map_err(|e| format!("{config_path}: {e}"))?;
    Ok(backup)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_switch_keeps_a_backup_and_rewrites_only_the_store_keys() {
        let dir = std::env::temp_dir().join(format!("nm-switch-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&dir);
        let cfg = dir.join("memory.toml");
        let before = "data_dir = \"/d\"\nstorage_driver = \"sqlite\"\ndatabase_url = \"sqlite:///x\"\nlisten_port = 9\n";
        let _ = std::fs::write(&cfg, before);
        let path = cfg.to_string_lossy().into_owned();
        let backup = switch_config(
            &path,
            &dir.join("run"),
            &Switch {
                driver: "postgres-embedded",
                database_url: None,
                data_dir: None,
            },
        );
        assert!(backup.is_ok());
        let after = std::fs::read_to_string(&cfg).unwrap_or_default();
        let v = memory_core::toml_json::parse(&after).unwrap_or(JsonValue::Null);
        assert_eq!(
            v.get("storage_driver").and_then(JsonValue::as_str),
            Some("postgres-embedded")
        );
        assert!(v.get("database_url").is_none());
        assert_eq!(v.get("listen_port").map(JsonValue::to_number), Some(9.0));
        let kept = std::fs::read_to_string(dir.join("run").join("config.before.toml"));
        assert_eq!(kept.ok().as_deref(), Some(before));
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&cfg).map(|m| m.permissions().mode() & 0o777);
        assert_eq!(mode.ok(), Some(0o600));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

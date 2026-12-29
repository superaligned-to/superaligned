use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::MigrateError;
use crate::events::GraphExecutionStats;

pub const CHECKPOINT_VERSION: u32 = 1;
pub const MAX_CHECKPOINT_BYTES: u64 = 64 * 1024 * 1024;

static TMP_SEQ: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphCheckpoint {
    pub local_graph: String,
    pub cloud_graph: String,
    pub is_custom_ontology: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ontology_binding: Option<String>,
    #[serde(default)]
    pub graph_created: bool,
    #[serde(default)]
    pub ontology_synced: bool,
    #[serde(default)]
    pub nodes_cursor: usize,
    #[serde(default)]
    pub nodes_done: bool,
    #[serde(default)]
    pub memories_cursor: usize,
    #[serde(default)]
    pub memories_done: bool,
    #[serde(default)]
    pub links_cursor: usize,
    #[serde(default)]
    pub links_done: bool,
    #[serde(default)]
    pub edges_cursor: usize,
    #[serde(default)]
    pub edges_done: bool,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub id_map: BTreeMap<String, String>,
    #[serde(default)]
    pub stats: GraphExecutionStats,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationCheckpoint {
    pub version: u32,
    pub run_id: String,
    pub created_at: String,
    pub updated_at: String,
    pub source_url: String,
    pub target_url: String,
    #[serde(default)]
    pub include_candidates: bool,
    #[serde(default)]
    pub include_history: bool,
    #[serde(default)]
    pub scrub_pii: bool,
    #[serde(default)]
    pub batch_size: usize,
    #[serde(default)]
    pub completed: bool,
    #[serde(default)]
    pub graphs: Vec<GraphCheckpoint>,
}

#[must_use]
pub fn default_checkpoint_dir(home: &str) -> PathBuf {
    Path::new(home).join(".superaligned").join("migrations")
}

#[must_use]
pub fn checkpoint_path(dir: &Path, run_id: &str) -> PathBuf {
    dir.join(format!("{run_id}.json"))
}

pub fn validate_run_id(run_id: &str) -> Result<(), MigrateError> {
    if run_id.is_empty()
        || run_id.len() > 128
        || !run_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(MigrateError::InvalidArgument {
            message: format!("invalid migration run id: {run_id:?}"),
        });
    }
    Ok(())
}

pub fn save_checkpoint(dir: &Path, cp: &MigrationCheckpoint) -> Result<PathBuf, MigrateError> {
    validate_run_id(&cp.run_id)?;
    fs::create_dir_all(dir).map_err(|e| MigrateError::Io {
        message: format!("could not create checkpoint dir {}: {e}", dir.display()),
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|e| {
            MigrateError::Io {
                message: format!(
                    "could not set permissions on checkpoint dir {}: {e}",
                    dir.display()
                ),
            }
        })?;
    }

    let target = checkpoint_path(dir, &cp.run_id);
    let mut payload = serde_json::to_string_pretty(cp).map_err(|e| MigrateError::Json {
        message: format!("serialize checkpoint failed: {e}"),
    })?;
    payload.push('\n');

    write_atomic_private(&target, payload.as_bytes()).map_err(|e| MigrateError::Io {
        message: format!("could not write checkpoint {}: {e}", target.display()),
    })?;
    Ok(target)
}

pub fn load_checkpoint(dir: &Path, run_id: &str) -> Result<MigrationCheckpoint, MigrateError> {
    validate_run_id(run_id)?;
    let path = checkpoint_path(dir, run_id);
    load_checkpoint_file(&path)
}

pub fn read_bounded_file(path: &Path, max_bytes: u64, label: &str) -> Result<String, MigrateError> {
    let file = File::open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            MigrateError::CheckpointNotFound {
                message: format!("{label} not found: {}", path.display()),
            }
        } else {
            MigrateError::Io {
                message: format!("could not open {label} {}: {e}", path.display()),
            }
        }
    })?;
    let meta = file.metadata().map_err(|e| MigrateError::Io {
        message: format!("could not stat {label} {}: {e}", path.display()),
    })?;
    if !meta.is_file() {
        return Err(MigrateError::InvalidArgument {
            message: format!("{label} {} is not a regular file", path.display()),
        });
    }
    let mut raw = String::new();
    let read_res = file
        .take(max_bytes.saturating_add(1))
        .read_to_string(&mut raw);
    if let Err(e) = read_res {
        return Err(MigrateError::Io {
            message: format!("could not read {label} {}: {e}", path.display()),
        });
    }
    if raw.len() as u64 > max_bytes {
        return Err(MigrateError::Io {
            message: format!(
                "{label} {} exceeds maximum allowed size of {} bytes",
                path.display(),
                max_bytes
            ),
        });
    }
    Ok(raw)
}

pub fn load_checkpoint_file(path: &Path) -> Result<MigrationCheckpoint, MigrateError> {
    let raw = read_bounded_file(path, MAX_CHECKPOINT_BYTES, "migration checkpoint")?;
    let cp: MigrationCheckpoint = serde_json::from_str(&raw).map_err(|e| MigrateError::Json {
        message: format!("invalid checkpoint JSON in {}: {e}", path.display()),
    })?;
    if cp.version != CHECKPOINT_VERSION {
        return Err(MigrateError::InvalidArgument {
            message: format!(
                "unsupported checkpoint version {} in {}",
                cp.version,
                path.display()
            ),
        });
    }
    validate_run_id(&cp.run_id)?;
    Ok(cp)
}

pub fn find_latest_incomplete_checkpoint(
    dir: &Path,
) -> Result<Option<(PathBuf, MigrationCheckpoint)>, MigrateError> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(MigrateError::Io {
                message: format!("could not read checkpoint dir {}: {e}", dir.display()),
            });
        }
    };

    let mut best: Option<(PathBuf, MigrationCheckpoint)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Ok(cp) = load_checkpoint_file(&path) else {
            continue;
        };
        if cp.completed {
            continue;
        }
        let replace = match &best {
            None => true,
            Some((_, prev)) => {
                cp.updated_at > prev.updated_at
                    || (cp.updated_at == prev.updated_at && cp.run_id > prev.run_id)
            }
        };
        if replace {
            best = Some((path, cp));
        }
    }
    Ok(best)
}

fn write_atomic_private(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = PathBuf::from(format!(
        "{}.{}.{:08x}.tmp",
        target.display(),
        std::process::id(),
        nanos ^ seq.rotate_left(16)
    ));

    let res = (|| {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&tmp, target)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sa-mig-cp-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn checkpoint_saves_atomically_with_0600_and_finds_latest_incomplete() {
        let dir = temp_dir("rw");

        let older = MigrationCheckpoint {
            version: CHECKPOINT_VERSION,
            run_id: "mig_older".to_owned(),
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            updated_at: "2026-01-01T00:05:00Z".to_owned(),
            source_url: "http://127.0.0.1:8787".to_owned(),
            target_url: "https://platform.superaligned.to".to_owned(),
            include_candidates: false,
            include_history: false,
            scrub_pii: false,
            batch_size: 100,
            completed: false,
            graphs: Vec::new(),
        };
        let done = MigrationCheckpoint {
            run_id: "mig_done".to_owned(),
            updated_at: "2026-01-03T00:00:00Z".to_owned(),
            completed: true,
            ..older.clone()
        };
        let newer = MigrationCheckpoint {
            run_id: "mig_newer".to_owned(),
            updated_at: "2026-01-02T00:00:00Z".to_owned(),
            completed: false,
            ..older.clone()
        };

        let p1 = save_checkpoint(&dir, &older).unwrap_or_else(|e| panic!("{e}"));
        save_checkpoint(&dir, &done).unwrap_or_else(|e| panic!("{e}"));
        save_checkpoint(&dir, &newer).unwrap_or_else(|e| panic!("{e}"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&p1)
                .unwrap_or_else(|e| panic!("{e}"))
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let loaded = load_checkpoint(&dir, "mig_newer").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(loaded, newer);

        let latest = find_latest_incomplete_checkpoint(&dir)
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("expected incomplete checkpoint"));
        assert_eq!(latest.1.run_id, "mig_newer");

        assert!(validate_run_id("../escape").is_err());
        assert!(validate_run_id(" mig_space").is_err());
        assert!(validate_run_id("mig_space ").is_err());

        let bad_cp_path = dir.join("tampered.json");
        fs::write(
            &bad_cp_path,
            serde_json::json!({
                "version": 1,
                "run_id": "../evil",
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-01T00:00:00Z",
                "source_url": "http://127.0.0.1:8787",
                "target_url": "https://platform.superaligned.to"
            })
            .to_string(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(load_checkpoint_file(&bad_cp_path).is_err());

        let tiny_limit = read_bounded_file(&p1, 8, "checkpoint");
        assert!(tiny_limit.is_err());
        assert!(read_bounded_file(&dir, 1024, "checkpoint").is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}

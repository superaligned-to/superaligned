//! What a snapshot may hold. Everything not named here stays behind: harness
//! homes, config files, logs, audit trails, credential and token stores.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use memory_core::js_json::JsonValue;
use memory_core::namespaces::encode_namespace;
use memory_core::toml_json;
use memory_service::settings::{SECRET_KEYS, editable_keys, parse_patch};

pub const SETTINGS: &str = "state/settings.toml";
const LEGACY_SETTINGS: &str = "state/settings.json";

/// Settings that point an install at somewhere else; a restore keeps the
/// target's own unless asked not to.
pub const ENDPOINT_KEYS: [&str; 1] = ["llm_base_url"];

const NAMESPACE_FILES: [&str; 12] = [
    "ingest-journal.jsonl",
    "ingest-journal-dropped.json",
    "recall-journal.jsonl",
    "recall-journal-dropped.json",
    "ingest-log.jsonl",
    "ingest-log-dropped.json",
    "recall-log.jsonl",
    "recall-log-dropped.json",
    "aliases.jsonl",
    "documents.json",
    "vectors.jsonl",
    "source-turns.jsonl",
];
const STATE_FILES: [&str; 7] = [
    "settings.toml",
    "settings.json",
    "corrections.jsonl",
    "corrections-dropped.json",
    "recall-feedback.jsonl",
    "recall-feedback-dropped.json",
    "idempotency.jsonl",
];
const STATE_DIRS: [&str; 3] = ["pending/", "idempotency/", "costs/"];

/// The encoded directory of every namespace a snapshot carries.
#[must_use]
pub fn namespace_dirs<'a>(names: impl IntoIterator<Item = &'a str>) -> BTreeSet<String> {
    names.into_iter().map(encode_namespace).collect()
}

#[must_use]
pub fn allowed(rel: &str, namespaces: &BTreeSet<String>) -> bool {
    let Some((head, rest)) = rel.split_once('/') else {
        return false;
    };
    match head {
        "state" => STATE_FILES.contains(&rest) || STATE_DIRS.iter().any(|d| rest.starts_with(d)),
        "stats" => !rest.is_empty(),
        ns if namespaces.contains(ns) => {
            NAMESPACE_FILES.contains(&rest) || rest.starts_with("memories/")
        }
        _ => false,
    }
}

/// Whether a key of a plain-file tree is store content under any namespace.
#[must_use]
pub fn tree_key(rel: &str) -> bool {
    let Some((head, rest)) = rel.split_once('/') else {
        return false;
    };
    match head {
        "state" => STATE_FILES.contains(&rest) || STATE_DIRS.iter().any(|d| rest.starts_with(d)),
        "stats" => !rest.is_empty(),
        _ => NAMESPACE_FILES.contains(&rest) || rest.starts_with("memories/"),
    }
}

fn files_under(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("{}: {e}", dir.display())),
        };
        for entry in rd {
            let entry = entry.map_err(|e| e.to_string())?;
            let ty = entry.file_type().map_err(|e| e.to_string())?;
            if ty.is_dir() {
                stack.push(entry.path());
            } else {
                out.push(entry.path());
            }
        }
    }
    out.sort();
    Ok(out)
}

#[must_use]
pub fn rel_key(root: &Path, p: &Path) -> Option<String> {
    let rel = p.strip_prefix(root).ok()?;
    let segs: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    Some(segs.join("/"))
}

/// Every regular file under `root` as a sorted key list.
pub fn keys_under(root: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    Ok(files_under(root)?
        .into_iter()
        .filter_map(|p| rel_key(root, &p).map(|k| (k, p)))
        .collect())
}

/// Removes every file the allow-list does not name; returns their keys.
pub fn prune(root: &Path, namespaces: &BTreeSet<String>) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for (k, p) in keys_under(root)? {
        let regular = std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_file());
        if !regular || !allowed(&k, namespaces) {
            std::fs::remove_file(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            out.push(k);
        }
    }
    Ok(out)
}

/// Rebuilds `state/settings.toml` from its editable, non-secret keys through
/// the settings parser, dropping `also`. A snapshot that still carries the
/// legacy `state/settings.json` is converted. Returns the keys it left out.
pub fn rebuild_settings(root: &Path, also: &[&str]) -> Result<Vec<String>, String> {
    let path = root.join(SETTINGS);
    let legacy = root.join(LEGACY_SETTINGS);
    let (raw, from_json) = match std::fs::read_to_string(&path) {
        Ok(raw) => (raw, false),
        Err(_) => match std::fs::read_to_string(&legacy) {
            Ok(raw) => (raw, true),
            Err(_) => return Ok(Vec::new()),
        },
    };
    let parsed = if from_json {
        JsonValue::from_json_str(&raw).map_err(|e| format!("{LEGACY_SETTINGS}: {e}"))?
    } else {
        toml_json::parse(&raw).map_err(|e| format!("{SETTINGS}: {e}"))?
    };
    let JsonValue::Object(entries) = parsed else {
        return Err(format!("{SETTINGS}: not a table"));
    };
    let editable = editable_keys();
    let (kept, dropped): (Vec<_>, Vec<_>) = entries.into_iter().partition(|(k, _)| {
        editable.contains(&k.as_str())
            && !SECRET_KEYS.contains(&k.as_str())
            && !also.contains(&k.as_str())
    });
    let parsed = parse_patch(&JsonValue::Object(kept)).map_err(|e| format!("{SETTINGS}: {e}"))?;
    crate::private_file::write_private(
        &path.to_string_lossy(),
        &toml_json::to_string(&JsonValue::Object(parsed)),
    )
    .map_err(|e| format!("{SETTINGS}: {e}"))?;
    if from_json {
        std::fs::remove_file(&legacy).map_err(|e| format!("{LEGACY_SETTINGS}: {e}"))?;
    }
    Ok(dropped
        .into_iter()
        .map(|(k, _)| format!("{SETTINGS}: {k}"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_store_content_is_allowed() {
        let ns = namespace_dirs(["team"]);
        for k in [
            "team/ingest-log.jsonl",
            "team/memories/a/b.md",
            "team/vectors.jsonl",
            "state/settings.toml",
            "state/settings.json",
            "state/pending/abc.json",
            "stats/team/ingest-hours/1.json",
        ] {
            assert!(allowed(k, &ns), "{k}");
        }
        for k in [
            "memory.toml",
            "bfm.toml",
            "codex/auth.json",
            "claude/.credentials.json",
            "logs/server.log",
            "state/audit.jsonl",
            "state/tokens.json",
            "state/token-usage.json",
            "state/text-read-audit.jsonl",
            "state/server.json",
            "state/rule-proposals.jsonl",
            "state/governance/gov-1.json",
            "other/memories/x.md",
            "team/notes.txt",
        ] {
            assert!(!allowed(k, &ns), "{k}");
        }
    }

    #[test]
    fn a_legacy_json_snapshot_is_rebuilt_as_toml_without_secrets() {
        let dir = std::env::temp_dir().join(format!("memory-allow-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("state")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            dir.join(LEGACY_SETTINGS),
            r#"{"model_fast":"m","llm_api_key":"sk-secret","not_a_setting":1}"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let left_out = rebuild_settings(&dir, &[]).unwrap_or_else(|e| panic!("{e}"));
        let toml = std::fs::read_to_string(dir.join(SETTINGS)).unwrap_or_default();
        assert!(toml.contains("model_fast = \"m\""), "{toml}");
        assert!(!toml.contains("sk-secret"), "{toml}");
        assert!(!dir.join(LEGACY_SETTINGS).exists());
        assert_eq!(left_out.len(), 2, "{left_out:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

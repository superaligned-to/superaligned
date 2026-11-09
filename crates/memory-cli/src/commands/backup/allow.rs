//! What a snapshot may hold. Everything not named here stays behind: harness
//! homes, config files, logs, audit trails, credential and token stores.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use memory_core::js_json::JsonValue;
use memory_core::namespaces::encode_namespace;
use memory_service::settings::{SECRET_KEYS, editable_keys, parse_patch};

pub const SETTINGS: &str = "state/settings.json";

/// Settings that point an install at somewhere else; a restore keeps the
/// target's own unless asked not to.
pub const ENDPOINT_KEYS: [&str; 5] = [
    "llm_base_url",
    "decision_base_url",
    "embedding_base_url",
    "telegram_chat_id",
    "telegram_thread_id",
];

const NAMESPACE_FILES: [&str; 7] = [
    "ingest-journal.jsonl",
    "ingest-journal-dropped.json",
    "recall-journal.jsonl",
    "recall-journal-dropped.json",
    "aliases.jsonl",
    "documents.json",
    "vectors.jsonl",
];
const STATE_FILES: [&str; 8] = [
    "settings.json",
    "corrections.jsonl",
    "corrections-dropped.json",
    "recall-feedback.jsonl",
    "recall-feedback-dropped.json",
    "rule-proposals.jsonl",
    "rule-proposals-dropped.json",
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

/// Rebuilds `state/settings.json` from its editable, non-secret keys through
/// the settings parser, dropping `also`. Returns the keys it left out.
pub fn rebuild_settings(root: &Path, also: &[&str]) -> Result<Vec<String>, String> {
    let path = root.join(SETTINGS);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Ok(Vec::new());
    };
    let JsonValue::Object(entries) =
        JsonValue::from_json_str(&raw).map_err(|e| format!("{SETTINGS}: {e}"))?
    else {
        return Err(format!("{SETTINGS}: not a JSON object"));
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
        &JsonValue::Object(parsed).to_json_string(),
    )
    .map_err(|e| format!("{SETTINGS}: {e}"))?;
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
            "team/ingest-journal.jsonl",
            "team/memories/a/b.md",
            "team/vectors.jsonl",
            "state/settings.json",
            "state/rule-proposals.jsonl",
            "state/pending/abc.json",
            "stats/team/ingest-hours/1.json",
        ] {
            assert!(allowed(k, &ns), "{k}");
        }
        for k in [
            "memory.toml",
            "codex/auth.json",
            "claude/.credentials.json",
            "logs/server.log",
            "state/audit.jsonl",
            "state/tokens.json",
            "state/token-usage.json",
            "state/text-read-audit.jsonl",
            "state/server.json",
            "state/ingest-alarm.json",
            "state/janitor-ledger.jsonl",
            "state/janitor-proposals/janitor-1.json",
            "state/governance/gov-1.json",
            "janitor-entities:team/vectors.jsonl",
            "other/memories/x.md",
            "team/notes.txt",
        ] {
            assert!(!allowed(k, &ns), "{k}");
        }
    }
}

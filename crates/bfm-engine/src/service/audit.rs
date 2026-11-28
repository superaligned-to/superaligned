//! The audit trail of operator actions and its retention sweep.

use std::path::{Path, PathBuf};

use crate::core::access::Actor;
use crate::core::log;
use crate::store::port::StoreError;
use crate::store::registry::{append_state_file, read_state, with_state_lock, write_state_file};
use serde_json::Value;

pub const AUDIT_TAIL: usize = 50;
pub const AUDIT_RETENTION_DAYS: u32 = 90;

#[must_use]
pub fn audit_path(data_dir: &str) -> PathBuf {
    Path::new(data_dir).join("state").join("audit.jsonl")
}

#[derive(Debug, Clone, PartialEq)]
pub struct AuditEntry {
    pub at: String,
    pub actor: Actor,
    pub graph: String,
    pub key: String,
    pub from: Value,
    pub to: Value,
}

impl AuditEntry {
    #[must_use]
    pub fn to_json_value(&self) -> Value {
        Value::Object(
            vec![
                ("at".to_owned(), Value::String(self.at.clone())),
                (
                    "actor".to_owned(),
                    serde_json::to_value(&self.actor).unwrap_or(Value::Null),
                ),
                ("graph".to_owned(), Value::String(self.graph.clone())),
                ("key".to_owned(), Value::String(self.key.clone())),
                ("from".to_owned(), self.from.clone()),
                ("to".to_owned(), self.to.clone()),
            ]
            .into_iter()
            .collect(),
        )
    }
}

/// Throws: a read leaves no trace of its own, so one that cannot be audited
/// must fail.
pub async fn append_audit_strict(data_dir: &str, entry: &AuditEntry) -> Result<(), StoreError> {
    let target = audit_path(data_dir);
    let line = format!("{}\n", entry.to_json_value());
    // The sweep replaces the file from a snapshot, so an append and a rewrite
    // queue on the same chain.
    with_state_lock(&target, || async {
        append_state_file(&target, &line).await
    })
    .await
}

fn parse_audit_lines(raw: &str) -> Vec<Value> {
    raw.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return None;
            }
            serde_json::from_str::<Value>(trimmed).ok()
        })
        .collect()
}

pub async fn read_audit_tail(data_dir: &str, limit: usize) -> Result<Vec<Value>, StoreError> {
    let raw = match read_state(&audit_path(data_dir)).await {
        Ok(Some(raw)) => raw,
        Ok(None) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let all = parse_audit_lines(&raw);
    let start = all.len().saturating_sub(limit);
    let mut tail: Vec<Value> = all[start..].to_vec();
    tail.reverse();
    Ok(tail)
}

const DAY_MS: f64 = 86_400_000.0;

/// Drops lines older than the retention; returns how many went. Undated lines
/// go too.
pub async fn sweep_audit(
    data_dir: &str,
    retention_days: u32,
    now_ms: f64,
) -> Result<usize, StoreError> {
    let target = audit_path(data_dir);
    let cutoff = now_ms - f64::from(retention_days) * DAY_MS;
    with_state_lock(&target, || async {
        let raw = match read_state(&target).await {
            Ok(Some(raw)) => raw,
            Ok(None) => return Ok(0),
            Err(error) => return Err(error),
        };
        let mut kept: Vec<String> = Vec::new();
        let mut removed = 0_usize;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let at = serde_json::from_str::<Value>(trimmed)
                .ok()
                .and_then(|entry| entry.get("at").and_then(Value::as_str).map(str::to_owned))
                .and_then(|at| parse_iso_ms(&at));
            match at {
                Some(at) if at >= cutoff => kept.push(trimmed.to_owned()),
                _ => removed += 1,
            }
        }
        if removed == 0 {
            return Ok(0);
        }
        let body = if kept.is_empty() {
            String::new()
        } else {
            format!("{}\n", kept.join("\n"))
        };
        match write_state_file(&target, &body).await {
            Ok(()) => Ok(removed),
            Err(error) => {
                log::warn(
                    "service",
                    "audit sweep left the file untouched",
                    &[("reason", Value::String(error.to_string()))],
                );
                Ok(0)
            }
        }
    })
    .await
}

fn parse_iso_ms(value: &str) -> Option<f64> {
    let parsed = chrono::DateTime::parse_from_rfc3339(value).ok()?;
    Some(parsed.timestamp_millis() as f64)
}

fn scrub_audit_value(val: &mut Value, ids: &[String], needles: &[String]) -> bool {
    match val {
        Value::String(s) => {
            if crate::service::sanitize::text_matches_erased(s, ids, needles) {
                *s = "[erased]".to_owned();
                return true;
            }
            false
        }
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                changed |= scrub_audit_value(item, ids, needles);
            }
            changed
        }
        Value::Object(map) => {
            let mut changed = false;
            for v in map.values_mut() {
                changed |= scrub_audit_value(v, ids, needles);
            }
            changed
        }
        _ => false,
    }
}

fn redact_audit_strings(val: &mut Value) {
    match val {
        Value::String(s) => *s = "[erased]".to_owned(),
        Value::Array(items) => {
            for item in items {
                redact_audit_strings(item);
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                redact_audit_strings(v);
            }
        }
        _ => {}
    }
}

/// Redacts erased node ids and content needles inside prior `audit.jsonl`
/// `from`/`to` payloads while keeping the audit envelope (`at`, `actor`, `key`).
pub async fn scrub_audit(
    data_dir: &str,
    ids: &[String],
    needles: &[String],
) -> Result<usize, StoreError> {
    if ids.is_empty() && needles.is_empty() {
        return Ok(0);
    }
    let target = audit_path(data_dir);
    with_state_lock(&target, || async {
        let raw = match read_state(&target).await? {
            Some(raw) => raw,
            None => return Ok(0),
        };
        let mut lines: Vec<String> = Vec::new();
        let mut scrubbed = 0_usize;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(mut entry) = serde_json::from_str::<Value>(trimmed) else {
                lines.push(trimmed.to_owned());
                continue;
            };
            let mut changed = false;
            if let Some(obj) = entry.as_object_mut() {
                if let Some(from) = obj.get_mut("from") {
                    changed |= scrub_audit_value(from, ids, needles);
                }
                if let Some(to) = obj.get_mut("to") {
                    changed |= scrub_audit_value(to, ids, needles);
                }
                if changed {
                    if let Some(from) = obj.get_mut("from") {
                        redact_audit_strings(from);
                    }
                    if let Some(to) = obj.get_mut("to") {
                        redact_audit_strings(to);
                    }
                }
            }
            if changed {
                scrubbed += 1;
                lines.push(entry.to_string());
            } else {
                lines.push(trimmed.to_owned());
            }
        }
        if scrubbed == 0 {
            return Ok(0);
        }
        let body = if lines.is_empty() {
            String::new()
        } else {
            format!("{}\n", lines.join("\n"))
        };
        write_state_file(&target, &body).await?;
        Ok(scrubbed)
    })
    .await
}

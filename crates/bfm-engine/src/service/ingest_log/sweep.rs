//! The ingest log's retention sweep: retained text expires first, whole
//! lines later, and what goes is archived before it is gone.

use crate::core::log;
use std::path::Path;

use crate::store::backup::BackupSink;
use serde_json::{Map, Value};

use crate::service::ingest_log::{log_path_for, swept_path_for};
use crate::service::stream_sweep::{Archive, Plan, Verdict, sweep};

const DAY_MS: f64 = 86_400_000.0;

/// One namespace's sweep outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SweepOutcome {
    pub namespace: String,
    pub stripped: i64,
    pub removed: i64,
}

/// A swept file body with the counts of what the sweep changed.
pub struct Swept {
    pub body: String,
    pub stripped: i64,
    pub removed: i64,
    pub archived: Vec<String>,
}

/// Lines past the text window beyond this many go, oldest first, so a busy
/// store's log stays a bounded read. Lines inside the window always stay.
pub const LOG_MAX_ROWS: usize = 100_000;

/// What the sweep does to one file body. A line the sweep cannot date is a
/// line it cannot bound, so it goes: `read_log` already reads past it, and
/// keeping it would make it the one thing in the file that never expires.
/// The original lines it strips or drops come back verbatim in `archived`.
#[must_use]
pub fn sweep_body_archived(raw: &str, text_cutoff_ms: f64, drop_cutoff_ms: f64) -> Swept {
    let mut archived: Vec<String> = Vec::new();
    let mut kept: Vec<(String, bool)> = Vec::new();
    let mut stripped = 0i64;
    let mut removed = 0i64;
    for line in raw.split('\n') {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(trimmed) else {
            archived.push(trimmed.to_owned());
            removed += 1;
            continue;
        };
        let at = entry
            .get("at")
            .and_then(Value::as_str)
            .and_then(crate::core::temporal::parse_instant);
        let Some(at) = at else {
            archived.push(trimmed.to_owned());
            removed += 1;
            continue;
        };
        if at < drop_cutoff_ms {
            archived.push(trimmed.to_owned());
            removed += 1;
            continue;
        }
        let detail_is_text = entry.get("stage").and_then(Value::as_str) == Some("persist")
            && entry.get("verdict").and_then(Value::as_str) == Some("judge")
            && entry.get("error").is_none()
            && entry.get("detail").is_some();
        let refused = entry.get("refused");
        let refused_is_text = refused.is_some_and(|refused| {
            refused.get("text").is_some()
                || (refused.get("verdict").and_then(Value::as_str) == Some("judge")
                    && refused.get("detail").is_some())
        });
        if at < text_cutoff_ms && (entry.get("text").is_some() || detail_is_text || refused_is_text)
        {
            // Verbatim except the text fields: a field this module has never
            // heard of still survives.
            let mut rebuilt = Map::new();
            for (key, value) in entry.as_object().into_iter().flatten() {
                if key == "text" || (key == "detail" && detail_is_text) {
                    continue;
                }
                if key == "refused" {
                    let refused_entries = value.as_object().cloned().unwrap_or_default();
                    let verdict_is_judge =
                        refused_entries.get("verdict").and_then(Value::as_str) == Some("judge");
                    let filtered: Map<String, Value> = refused_entries
                        .into_iter()
                        .filter(|(k, _)| !(k == "text" || (k == "detail" && verdict_is_judge)))
                        .collect();
                    rebuilt.insert(key.clone(), Value::Object(filtered));
                    continue;
                }
                rebuilt.insert(key.clone(), value.clone());
            }
            kept.push((Value::Object(rebuilt).to_string(), true));
            archived.push(trimmed.to_owned());
            stripped += 1;
            continue;
        }
        kept.push((trimmed.to_owned(), at < text_cutoff_ms));
    }
    let mut over = kept.len().saturating_sub(LOG_MAX_ROWS);
    if over > 0 {
        kept.retain(|(line, old)| {
            if over == 0 || !*old {
                return true;
            }
            over -= 1;
            archived.push(line.clone());
            removed += 1;
            false
        });
    }
    let kept: Vec<String> = kept.into_iter().map(|(line, _)| line).collect();
    let body = if kept.is_empty() {
        String::new()
    } else {
        format!("{}\n", kept.join("\n"))
    };
    Swept {
        body,
        stripped,
        removed,
        archived,
    }
}

/// What landed while the sweep was deciding. Appends only ever grow the
/// log, so the bytes the sweep read must still be its prefix; anything else
/// means the file was rewritten under the sweep and the offset names nothing.
#[must_use]
pub fn appended_tail(before: &str, after: &str) -> Option<String> {
    after.strip_prefix(before).map(str::to_owned)
}

/// `ingest-log/<ns>/<id>-<n>.jsonl`, unique per sweep.
#[must_use]
pub fn archive_key(namespace: &str, now_ms: f64) -> String {
    format!(
        "ingest-log/{}/{}-{}.jsonl",
        crate::core::namespaces::encode_namespace(namespace),
        crate::service::backup::id_of(now_ms),
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    )
}

/// The sweep's read-modify-write for one namespace.
pub async fn sweep_namespace(
    data_dir: &Path,
    namespace: &str,
    text_cutoff_ms: f64,
    drop_cutoff_ms: f64,
) -> Option<SweepOutcome> {
    sweep_namespace_into(
        data_dir,
        namespace,
        text_cutoff_ms,
        drop_cutoff_ms,
        None,
        0.0,
    )
    .await
}

/// [`sweep_namespace`] that first archives what it strips or drops into
/// `sink`; when that write fails the log is left as it was.
pub async fn sweep_namespace_into(
    data_dir: &Path,
    namespace: &str,
    text_cutoff_ms: f64,
    drop_cutoff_ms: f64,
    sink: Option<&dyn BackupSink>,
    now_ms: f64,
) -> Option<SweepOutcome> {
    let target = log_path_for(data_dir, namespace);
    let mark = swept_path_for(data_dir, namespace);
    let base = archive_key(namespace, now_ms);
    let name = |part: u32| match part {
        0 => base.clone(),
        n => format!("{}-{n}.jsonl", base.trim_end_matches(".jsonl")),
    };
    let verdict = |raw: &str| {
        let swept = sweep_body_archived(raw, text_cutoff_ms, drop_cutoff_ms);
        Verdict {
            body: swept.body,
            stripped: swept.stripped,
            removed: swept.removed,
        }
    };
    let plan = Plan {
        text_cutoff_ms,
        drop_cutoff_ms,
        max_rows: LOG_MAX_ROWS as u64,
        full_scan_rows: crate::service::stream_sweep::FULL_SCAN_ROWS,
        verdict: &verdict,
        archive: sink.map(|sink| Archive { sink, key: &name }),
    };
    match sweep(&target, &mark, &plan).await {
        Ok(counts) => Some(SweepOutcome {
            namespace: namespace.to_owned(),
            stripped: counts.stripped,
            removed: counts.removed,
        }),
        Err(e) => {
            log::warn(
                "service",
                "ingest log sweep stopped",
                &[
                    ("namespace", Value::String(namespace.to_string())),
                    ("error", Value::String(e.to_string())),
                ],
            );
            None
        }
    }
}

/// Retained text expires, whole lines expire later, and every configured
/// namespace is swept.
pub async fn sweep_logs(
    data_dir: &Path,
    namespaces: &[String],
    ingest_log_retention_days: u32,
    ingest_log_max_age_days: u32,
    now_ms: f64,
    audit_retention_days: Option<u32>,
    sink: Option<&dyn BackupSink>,
) -> Vec<SweepOutcome> {
    let text_cutoff_ms = now_ms - f64::from(ingest_log_retention_days) * DAY_MS;
    let drop_cutoff_ms = now_ms - f64::from(ingest_log_max_age_days) * DAY_MS;
    let mut swept = Vec::new();
    for namespace in namespaces {
        if let Some(outcome) = sweep_namespace_into(
            data_dir,
            namespace,
            text_cutoff_ms,
            drop_cutoff_ms,
            sink,
            now_ms,
        )
        .await
        {
            swept.push(outcome);
        }
    }
    if let Some(days) = audit_retention_days {
        let _ = crate::service::audit::sweep_audit(&data_dir.to_string_lossy(), days, now_ms).await;
    }
    swept
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::port::StoreError;

    use crate::service::ingest_log::{ObservedInput, observed_entry};

    fn namespace_dir(prefix: &str) -> std::path::PathBuf {
        crate::service::test_support::bound_dir(prefix)
    }

    async fn sweep_fixture(
        prefix: &str,
    ) -> (
        std::path::PathBuf,
        std::path::PathBuf,
        f64,
        f64,
        String,
        String,
    ) {
        let dir = namespace_dir(prefix);
        let now_ms = crate::core::temporal::parse_instant("2026-06-01T00:00:00.000Z")
            .unwrap_or_else(|| panic!("now"));
        let day = 86_400_000.0;
        let old_at = crate::core::temporal::iso_instant(now_ms - 30.0 * day).unwrap_or_default();
        let recent_at = crate::core::temporal::iso_instant(now_ms - day).unwrap_or_default();
        let ancient_at =
            crate::core::temporal::iso_instant(now_ms - 200.0 * day).unwrap_or_default();
        let mut body = String::from("{not json\n");
        for at in [&ancient_at, &old_at, &recent_at] {
            let entry = observed_entry(&ObservedInput {
                at: Some(at.clone()),
                namespace: "main".to_owned(),
                session_key: "s1".to_owned(),
                observation_id: "obs-1".to_owned(),
                role: None,
                content: Some(if at == &ancient_at { "ancient" } else { "kept" }.to_owned()),
                never_store: Vec::new(),
                token_id: None,
            });
            body.push_str(&serde_json::to_string(&entry).unwrap_or_default());
            body.push('\n');
        }
        let file = log_path_for(&dir, "main");
        for line in body.lines() {
            crate::store::registry::append_state_file(&file, &format!("{line}\n"))
                .await
                .unwrap_or_else(|error| panic!("{error}"));
        }
        (dir, file, now_ms, day, recent_at, body)
    }

    #[tokio::test]
    async fn the_sweep_strips_text_then_lines() {
        let (dir, file, now_ms, day, recent_at, _) = sweep_fixture("memory-sweep-").await;
        let outcome = sweep_namespace(&dir, "main", now_ms - 14.0 * day, now_ms - 90.0 * day)
            .await
            .unwrap_or_else(|| panic!("the sweep ran"));
        assert_eq!(
            outcome.stripped, 1,
            "the 30-day line keeps its verdict, loses its text"
        );
        assert_eq!(outcome.removed, 2, "the 200-day line and the bad line go");
        let after = crate::store::registry::read_state(&file)
            .await
            .unwrap_or_else(|error| panic!("{error}"))
            .unwrap_or_default();
        assert!(after.contains(&recent_at));
        assert!(!after.contains("ancient"));
        assert!(!after.contains("{not json"));
        assert_eq!(
            after.matches("\"text\"").count(),
            1,
            "only the recent line keeps its text: {after}"
        );
    }

    struct Refusing;

    impl BackupSink for Refusing {
        fn put<'a>(
            &'a self,
            _: &'a str,
            _: &'a [u8],
        ) -> crate::store::backup::BoxFut<'a, Result<(), StoreError>> {
            Box::pin(async { Err(StoreError::message("sink down")) })
        }
        fn get<'a>(
            &'a self,
            _: &'a str,
        ) -> crate::store::backup::BoxFut<'a, Result<Option<Vec<u8>>, StoreError>> {
            Box::pin(async { Ok(None) })
        }
        fn list<'a>(
            &'a self,
            _: &'a str,
        ) -> crate::store::backup::BoxFut<'a, Result<Vec<String>, StoreError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn dirs<'a>(
            &'a self,
            _: &'a str,
        ) -> crate::store::backup::BoxFut<'a, Result<Vec<String>, StoreError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn delete<'a>(
            &'a self,
            _: &'a str,
        ) -> crate::store::backup::BoxFut<'a, Result<(), StoreError>> {
            Box::pin(async { Ok(()) })
        }
        fn describe(&self) -> String {
            "refusing".to_owned()
        }
    }

    #[tokio::test]
    async fn a_failing_archive_strips_nothing() {
        let (dir, file, now_ms, day, _, body) = sweep_fixture("memory-sweep-refused-").await;
        let outcome = sweep_namespace_into(
            &dir,
            "main",
            now_ms - 14.0 * day,
            now_ms - 90.0 * day,
            Some(&Refusing),
            now_ms,
        )
        .await;
        assert!(outcome.is_none());
        assert_eq!(
            crate::store::registry::read_state(&file)
                .await
                .ok()
                .flatten(),
            Some(body)
        );
    }

    #[tokio::test]
    async fn the_archive_holds_what_the_sweep_strips_and_drops() {
        let (dir, file, now_ms, day, recent_at, body) =
            sweep_fixture("memory-sweep-archived-").await;
        let archive = namespace_dir("memory-sweep-archive-");
        let sink = crate::store::backup::FsSink::new(&archive);
        let outcome = sweep_namespace_into(
            &dir,
            "main",
            now_ms - 14.0 * day,
            now_ms - 90.0 * day,
            Some(&sink),
            now_ms,
        )
        .await
        .unwrap_or_else(|| panic!("the sweep ran"));
        assert_eq!((outcome.stripped, outcome.removed), (1, 2));
        let keys = sink.list("ingest-log/main/").await.unwrap_or_default();
        assert_eq!(keys.len(), 1, "{keys:?}");
        let got = sink.get(&keys[0]).await.ok().flatten().unwrap_or_default();
        let got = String::from_utf8(got).unwrap_or_default();
        let swept: Vec<&str> = body.lines().filter(|l| !l.contains(&recent_at)).collect();
        assert_eq!(got.lines().collect::<Vec<_>>(), swept);
        assert!(got.contains("ancient") && got.contains("\"text\":\"kept\""));
        let after = crate::store::registry::read_state(&file)
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
        assert_eq!(after.matches("\"text\"").count(), 1);
    }

    #[test]
    fn the_row_cap_drops_the_oldest_lines_outside_the_text_window_only() {
        let day = 86_400_000.0;
        let now = 1_780_000_000_000.0;
        let line = |ms: f64, n: usize| {
            format!(
                r#"{{"at":"{}","stage":"observed","namespace":"team","n":{n}}}"#,
                crate::core::temporal::iso_instant(ms).unwrap_or_default()
            )
        };
        let old = LOG_MAX_ROWS + 10;
        let mut raw = String::new();
        for n in 0..old {
            raw.push_str(&line(now - 20.0 * day + n as f64, n));
            raw.push('\n');
        }
        for n in 0..5 {
            raw.push_str(&line(now - day + n as f64, old + n));
            raw.push('\n');
        }
        let swept = sweep_body_archived(&raw, now - 14.0 * day, now - 90.0 * day);
        let kept: Vec<&str> = swept.body.lines().collect();
        assert_eq!(kept.len(), LOG_MAX_ROWS);
        assert_eq!(swept.removed, 15);
        assert_eq!(swept.archived.len(), 15);
        assert!(kept[0].contains(r#""n":15}"#));
        assert!(
            kept.last()
                .is_some_and(|l| l.contains(&format!(r#""n":{}}}"#, old + 4)))
        );

        let mut fresh = String::new();
        for n in 0..LOG_MAX_ROWS + 3 {
            fresh.push_str(&line(now - day + n as f64, n));
            fresh.push('\n');
        }
        let swept = sweep_body_archived(&fresh, now - 14.0 * day, now - 90.0 * day);
        assert_eq!(
            swept.removed, 0,
            "lines inside the text window are never capped"
        );
        assert_eq!(swept.body.lines().count(), LOG_MAX_ROWS + 3);
    }
}

//! Ingest counts and the rolling stats read back for diagnostics.

use std::path::{Path, PathBuf};

use bfm_store::port::StoreError;
use bfm_store::registry::{read_state, with_state_lock, write_state_file};
use serde::{Deserialize, Serialize};

use crate::ingest_log::{LogEntry, read_log};

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct IngestCounts {
    pub arrived: u64,
    pub kept: u64,
    pub refused: u64,
    pub errors: u64,
}

impl IngestCounts {
    fn of(entry: &LogEntry) -> Self {
        if entry.is_stage_error() {
            return Self {
                errors: 1,
                ..Self::default()
            };
        }
        let persist = entry.stage == "persist";
        let kept = persist
            && matches!(
                entry.verdict.as_deref(),
                Some("written" | "kept_by_operator")
            );
        Self {
            arrived: u64::from(entry.stage == "observed"),
            kept: u64::from(kept),
            refused: u64::from(persist && !kept),
            errors: 0,
        }
    }

    fn add(&mut self, other: Self) {
        self.arrived += other.arrived;
        self.kept += other.kept;
        self.refused += other.refused;
        self.errors += other.errors;
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct IngestStats {
    pub hours: std::collections::BTreeMap<i64, IngestCounts>,
    pub last_write: Option<String>,
}

const HOUR: i64 = 3_600_000;

fn ingest_path(data_dir: &Path, namespace: &str) -> PathBuf {
    data_dir
        .join("stats")
        .join(bfm_core::namespaces::encode_namespace(namespace))
        .join("ingest.json")
}

fn hour_path(data_dir: &Path, namespace: &str, hour: i64) -> PathBuf {
    data_dir
        .join("stats")
        .join(bfm_core::namespaces::encode_namespace(namespace))
        .join("ingest-hours")
        .join(format!("{hour}.json"))
}

fn apply_ingest(row: &mut IngestStats, entry: &LogEntry) -> Option<(i64, i64, IngestCounts)> {
    let at = crate::parse_instant(&entry.at)? as i64;
    let hour = at.div_euclid(HOUR);
    let counts = IngestCounts::of(entry);
    row.hours.entry(hour).or_default().add(counts);
    if counts.kept > 0
        && row
            .last_write
            .as_deref()
            .is_none_or(|old| entry.at.as_str() > old)
    {
        row.last_write = Some(entry.at.clone());
    }
    Some((hour, at, counts))
}

pub async fn ingest_window(
    data_dir: &Path,
    namespace: &str,
    row: &IngestStats,
    from: f64,
    to: f64,
) -> Result<IngestCounts, StoreError> {
    let (from, to) = (from as i64, to as i64);
    let mut total = IngestCounts::default();
    if to <= from {
        return Ok(total);
    }
    let first = from.div_euclid(HOUR);
    let last = (to - 1).div_euclid(HOUR);
    for (hour, counts) in row.hours.range(first..=last) {
        if from <= hour * HOUR && to >= (hour + 1) * HOUR {
            total.add(*counts);
        } else if let Some(entries) = load::<std::collections::BTreeMap<i64, IngestCounts>>(
            &hour_path(data_dir, namespace, *hour),
        )
        .await?
        {
            for (_, counts) in entries.range(from..to) {
                total.add(*counts);
            }
        }
    }
    Ok(total)
}

async fn save<T: Serialize>(path: &Path, row: &T) -> Result<(), StoreError> {
    let raw = serde_json::to_string(row).map_err(|err| StoreError::message(err.to_string()))?;
    write_state_file(path, &raw).await
}

async fn load<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, StoreError> {
    read_state(path)
        .await?
        .map(|raw| serde_json::from_str(&raw).map_err(|err| StoreError::message(err.to_string())))
        .transpose()
}

pub async fn ingest(data_dir: &Path, namespace: &str) -> Result<IngestStats, StoreError> {
    let path = ingest_path(data_dir, namespace);
    if let Some(row) = load(&path).await? {
        return Ok(row);
    }
    rebuild_ingest(data_dir, namespace).await
}

pub async fn rebuild_ingest(data_dir: &Path, namespace: &str) -> Result<IngestStats, StoreError> {
    let target = crate::ingest_log::log_path_for(data_dir, namespace);
    with_state_lock(&target, || async {
        let mut row = IngestStats::default();
        let mut hours: std::collections::BTreeMap<
            i64,
            std::collections::BTreeMap<i64, IngestCounts>,
        > = Default::default();
        let newest = read_log(data_dir, namespace, 1)
            .await?
            .first()
            .and_then(|e| crate::parse_instant(&e.at));
        let mut bound = newest.map_or(f64::INFINITY, |ms| ms - 16.0 * 86_400_000.0);
        loop {
            let mut any_kept = false;
            bfm_store::ledger::each_since::<LogEntry>(
                &target,
                bound,
                |e| crate::parse_instant(&e.at),
                |entry| {
                    any_kept |= IngestCounts::of(&entry).kept > 0;
                    if let Some((hour, at, counts)) = apply_ingest(&mut row, &entry) {
                        hours
                            .entry(hour)
                            .or_default()
                            .entry(at)
                            .or_default()
                            .add(counts);
                    }
                },
            )
            .await?;
            if any_kept || bound <= 0.0 {
                break;
            }
            row = IngestStats::default();
            hours.clear();
            bound = 0.0;
        }
        if let Some(newest) = row.hours.keys().next_back().copied() {
            row.hours.retain(|hour, _| *hour >= newest - 15 * 24);
        }
        for (hour, entries) in hours
            .into_iter()
            .filter(|(hour, _)| row.hours.contains_key(hour))
        {
            save(&hour_path(data_dir, namespace, hour), &entries).await?;
        }
        save(&ingest_path(data_dir, namespace), &row).await?;
        Ok(row)
    })
    .await
}

pub async fn log_appended(data_dir: &Path, entry: &LogEntry) -> Result<(), StoreError> {
    let path = ingest_path(data_dir, &entry.namespace);
    with_state_lock(&path, || async {
        let Some(mut row) = load::<IngestStats>(&path).await? else {
            return rebuild_ingest(data_dir, &entry.namespace).await.map(|_| ());
        };
        if let Some((hour, at, counts)) = apply_ingest(&mut row, entry) {
            let bucket = hour_path(data_dir, &entry.namespace, hour);
            let mut events = load::<std::collections::BTreeMap<i64, IngestCounts>>(&bucket)
                .await?
                .unwrap_or_default();
            events.entry(at).or_default().add(counts);
            save(&bucket, &events).await?;
        }
        if let Some(newest) = row.hours.keys().next_back().copied() {
            row.hours.retain(|hour, _| *hour >= newest - 15 * 24);
        }
        save(&path, &row).await
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> crate::test_support::TempDir {
        crate::test_support::temp_dir("memory-ingest-stats-")
    }

    fn entry(at: &str, stage: &str, verdict: Option<&str>) -> LogEntry {
        LogEntry {
            at: at.to_owned(),
            namespace: "main".to_owned(),
            stage: stage.to_owned(),
            verdict: verdict.map(str::to_owned),
            ..LogEntry::default()
        }
    }

    #[tokio::test]
    async fn hour_buckets_keep_exact_partial_window_boundaries() {
        let dir = dir();
        let entries = [
            entry("2026-01-02T00:12:00.000Z", "observed", None),
            entry("2026-01-02T00:12:01.000Z", "observed", None),
            entry("2026-01-02T00:30:00.000Z", "persist", Some("written")),
            entry("2026-01-02T01:01:00.000Z", "persist", Some("judge")),
        ];
        for entry in &entries {
            crate::ingest_log::append_log_entry(dir.path(), entry).await;
        }
        let row = ingest(dir.path(), "main")
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        let from = crate::parse_instant("2026-01-02T00:12:01.000Z").unwrap_or_default();
        let to = crate::parse_instant("2026-01-02T01:01:00.000Z").unwrap_or_default();
        let counts = ingest_window(dir.path(), "main", &row, from, to)
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(counts.arrived, 1);
        assert_eq!(counts.kept, 1);
        assert_eq!(counts.refused, 0);
        let raw = serde_json::to_string(&row).unwrap_or_else(|err| panic!("{err}"));
        assert!(!raw.contains("observed"));
        assert!(!raw.contains("events"));
    }
}

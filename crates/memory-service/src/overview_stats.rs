use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use memory_core::stats::MemoryStats;
use memory_store::port::{StorageLike, StoreError};
use memory_store::registry::{read_state, with_state_lock, write_state_file};
use serde::{Deserialize, Serialize};

use crate::ingest_queue::{QueueEntry, read_queue};
use crate::memory_summary::{AgeBucket, MemorySummary, MemorySummaryFeedback, MemorySummaryItem};
use crate::recall_feedback::{RecallFeedbackEntry, read_recall_feedback};

const DAY: f64 = 86_400_000.0;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct IngestCounts {
    pub arrived: u64,
    pub kept: u64,
    pub refused: u64,
    pub errors: u64,
}

impl IngestCounts {
    fn of(entry: &QueueEntry) -> Self {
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
        .join(memory_core::namespaces::encode_namespace(namespace))
        .join("ingest.json")
}

fn hour_path(data_dir: &Path, namespace: &str, hour: i64) -> PathBuf {
    data_dir
        .join("stats")
        .join(memory_core::namespaces::encode_namespace(namespace))
        .join("ingest-hours")
        .join(format!("{hour}.json"))
}

fn apply_ingest(row: &mut IngestStats, entry: &QueueEntry) -> Option<(i64, i64, IngestCounts)> {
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

fn feedback_path(data_dir: &Path) -> PathBuf {
    data_dir.join("stats").join("feedback.json")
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
    let target = crate::ingest_queue::queue_path_for(data_dir, namespace);
    with_state_lock(&target, || async {
        let mut row = IngestStats::default();
        let mut hours: std::collections::BTreeMap<
            i64,
            std::collections::BTreeMap<i64, IngestCounts>,
        > = Default::default();
        let newest = read_queue(data_dir, namespace, 1)
            .await?
            .first()
            .and_then(|e| crate::parse_instant(&e.at));
        let mut bound = newest.map_or(f64::INFINITY, |ms| ms - 16.0 * 86_400_000.0);
        loop {
            let mut any_kept = false;
            memory_store::ledger::each_since::<QueueEntry>(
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

pub async fn queue_appended(data_dir: &Path, entry: &QueueEntry) -> Result<(), StoreError> {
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

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct VerdictCounts {
    used: u64,
    irrelevant: u64,
    wrong: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct NamespaceFeedback {
    memories: std::collections::BTreeMap<String, VerdictCounts>,
    records: std::collections::BTreeMap<String, u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FeedbackStats {
    namespaces: std::collections::BTreeMap<String, NamespaceFeedback>,
}

impl FeedbackStats {
    fn apply(&mut self, entry: &RecallFeedbackEntry) {
        let row = self.namespaces.entry(entry.namespace.clone()).or_default();
        let ids: BTreeSet<_> = entry.memory_ids.iter().cloned().collect();
        for id in &ids {
            let counts = row.memories.entry(id.clone()).or_default();
            match entry.verdict.as_str() {
                "used" => counts.used += 1,
                "irrelevant" => counts.irrelevant += 1,
                "wrong" => counts.wrong += 1,
                _ => {}
            }
        }
        let key = serde_json::to_string(&ids).unwrap_or_default();
        *row.records.entry(key).or_default() += 1;
    }
}

pub async fn feedback(data_dir: &Path) -> Result<FeedbackStats, StoreError> {
    let path = feedback_path(data_dir);
    if let Some(row) = load(&path).await? {
        return Ok(row);
    }
    refresh_feedback(data_dir).await
}

pub async fn refresh_feedback(data_dir: &Path) -> Result<FeedbackStats, StoreError> {
    let target = crate::recall_feedback::recall_feedback_path(data_dir);
    with_state_lock(&target, || async {
        let mut row = FeedbackStats::default();
        for entry in read_recall_feedback(data_dir).await? {
            row.apply(&entry);
        }
        save(&feedback_path(data_dir), &row).await?;
        Ok(row)
    })
    .await
}

pub async fn feedback_appended(
    data_dir: &Path,
    entry: &RecallFeedbackEntry,
) -> Result<(), StoreError> {
    let path = feedback_path(data_dir);
    with_state_lock(&path, || async {
        let Some(mut row) = load::<FeedbackStats>(&path).await? else {
            return refresh_feedback(data_dir).await.map(|_| ());
        };
        row.apply(entry);
        save(&path, &row).await
    })
    .await
}

pub async fn rebuild<S: StorageLike>(
    storage: &S,
    data_dir: &Path,
    namespace: &str,
    now_ms: f64,
) -> Result<MemoryStats, StoreError> {
    let row = storage.rebuild_stats(namespace, now_ms).await?;
    rebuild_ingest(data_dir, namespace).await?;
    refresh_feedback(data_dir).await?;
    Ok(row)
}

pub async fn memory_summary<S: StorageLike>(
    storage: &S,
    data_dir: &Path,
    namespace: &str,
    now_ms: f64,
) -> Result<(MemorySummary, Option<String>), StoreError> {
    let mut row = match storage.read_stats(namespace).await? {
        Some(row) => row,
        None => rebuild(storage, data_dir, namespace, now_ms).await?,
    };
    row.advance(now_ms);
    use std::ops::Bound::{Excluded, Included, Unbounded};
    let count_created = |from, to| {
        row.created_instants
            .range((from, to))
            .map(|(_, count)| *count)
            .sum::<u64>()
    };
    let now = now_ms as i64;
    let day7 = (now_ms - 7.0 * DAY) as i64;
    let day30 = (now_ms - 30.0 * DAY) as i64;
    let day90 = (now_ms - 90.0 * DAY) as i64;
    let counts = [
        count_created(Excluded(day7), Included(now)),
        count_created(Excluded(day30), Included(day7)),
        count_created(Excluded(day90), Included(day30)),
        count_created(Unbounded, Included(day90)),
    ];
    let all_feedback = feedback(data_dir).await?;
    let relevant = all_feedback
        .namespaces
        .get(namespace)
        .cloned()
        .unwrap_or_default();
    let mut ids = BTreeSet::new();
    let mut agg = MemorySummaryFeedback::default();
    let feedback_ids: Vec<_> = relevant.memories.keys().cloned().collect();
    ids.extend(
        storage
            .current_memory_ids(namespace, &feedback_ids, now_ms)
            .await?,
    );
    for id in &ids {
        if let Some(counts) = relevant.memories.get(id) {
            agg.used += counts.used;
            agg.irrelevant += counts.irrelevant;
            agg.wrong += counts.wrong;
        }
    }
    agg.memories = ids.len();
    for (key, count) in &relevant.records {
        let group: BTreeSet<String> =
            serde_json::from_str(key).map_err(|err| StoreError::message(err.to_string()))?;
        if group.iter().any(|id| ids.contains(id)) {
            agg.records += count;
        }
    }
    let item = |item: &memory_core::stats::StatsItem| MemorySummaryItem {
        id: item.id.clone(),
        preview: item.preview.clone(),
        created: item.created.clone(),
        access_count: item.access_count,
    };
    Ok((
        MemorySummary {
            total_stored: row.stored as usize,
            current: row.current as usize,
            inactive: row.stored.saturating_sub(row.current) as usize,
            accessed: row.accessed,
            no_recorded_access: row.current.saturating_sub(row.accessed),
            accessed_last7_days: row
                .accessed_instants
                .range(day7..=now)
                .map(|(_, count)| *count)
                .sum(),
            recorded_accesses: row.recorded_accesses,
            average_age_days: (row.dated > 0)
                .then(|| (now_ms - row.created_sum as f64 / row.dated as f64) / DAY),
            unknown_age: row.current.saturating_sub(row.dated),
            subject_attributed: row.subject_attributed,
            subject_fill_pct: if row.current == 0 {
                0.0
            } else {
                row.subject_attributed as f64 / row.current as f64 * 100.0
            },
            feedback: agg,
            age_buckets: ["Under 7 days", "7–30 days", "30–90 days", "90+ days"]
                .into_iter()
                .zip(counts)
                .map(|(label, count)| AgeBucket { label, count })
                .collect(),
            oldest: row.oldest.iter().take(5).map(item).collect(),
            newest: row.newest.iter().take(5).map(item).collect(),
        },
        row.last_write,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use memory_core::types::{MemoryCategory, MemoryFrontmatter, MemoryWrite};

    fn dir() -> crate::test_support::TempDir {
        crate::test_support::temp_dir("memory-overview-stats-")
    }

    fn entry(at: &str, stage: &str, verdict: Option<&str>) -> QueueEntry {
        QueueEntry {
            at: at.to_owned(),
            namespace: "main".to_owned(),
            stage: stage.to_owned(),
            verdict: verdict.map(str::to_owned),
            ..QueueEntry::default()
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
            crate::ingest_queue::append_queue_entry(dir.path(), entry).await;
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

    #[tokio::test]
    async fn age_and_access_windows_keep_exact_instants_within_a_day() {
        let dir = dir();
        let storage = dir.storage();
        let mut fm = MemoryFrontmatter::new(
            "a",
            MemoryCategory::Fact,
            "2026-01-01T13:00:00.000Z",
            "2026-01-01T13:00:00.000Z",
            "test",
            "main",
        );
        fm.set("accessCount", 1.0);
        fm.set("lastAccessed", "2026-01-01T01:00:00.000Z");
        storage
            .write_memory(MemoryWrite {
                frontmatter: fm,
                content: "a fact".to_owned(),
            })
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        let now = crate::parse_instant("2026-01-08T12:00:00.000Z").unwrap_or_default();
        let (summary, _) = memory_summary(&storage, dir.path(), "main", now)
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(summary.age_buckets[0].count, 1);
        assert_eq!(summary.age_buckets[1].count, 0);
        assert_eq!(summary.accessed_last7_days, 0);
    }

    #[tokio::test]
    async fn feedback_refresh_and_appends_preserve_every_verdict() {
        let dir = dir();
        let root = dir.path().to_path_buf();
        let append = tokio::spawn(async move {
            for _ in 0..50 {
                crate::recall_feedback::append_recall_feedback(
                    &root,
                    &RecallFeedbackEntry {
                        at: "2026-01-01T00:00:00.000Z".to_owned(),
                        token_id: "agent".to_owned(),
                        namespace: "main".to_owned(),
                        session_key: None,
                        memory_ids: vec!["a".to_owned()],
                        verdict: "used".to_owned(),
                    },
                )
                .await;
            }
        });
        for _ in 0..10 {
            refresh_feedback(dir.path())
                .await
                .unwrap_or_else(|err| panic!("{err}"));
        }
        append.await.unwrap_or_else(|err| panic!("{err}"));
        let row = feedback(dir.path())
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(
            row.namespaces
                .get("main")
                .and_then(|ns| ns.memories.get("a"))
                .map(|counts| counts.used),
            Some(50)
        );
    }

    #[tokio::test]
    async fn overview_uses_rows_after_the_queue_is_unreadable() {
        let dir = dir();
        let storage = dir.storage();
        storage
            .write_memory(MemoryWrite {
                frontmatter: MemoryFrontmatter::new(
                    "a",
                    MemoryCategory::Fact,
                    "2026-01-01T00:00:00.000Z",
                    "2026-01-01T00:00:00.000Z",
                    "test",
                    "main",
                ),
                content: "a stored fact".to_owned(),
            })
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        crate::ingest_queue::append_queue_entry(
            dir.path(),
            &entry("2026-01-02T00:00:00.000Z", "persist", Some("written")),
        )
        .await;
        let now = || "2026-01-02T12:00:00.000Z".to_owned();
        rebuild(
            &storage,
            dir.path(),
            "main",
            crate::parse_instant(&now()).unwrap_or_default(),
        )
        .await
        .unwrap_or_else(|err| panic!("{err}"));
        memory_store::registry::write_state_file(
            &crate::ingest_queue::queue_path_for(dir.path(), "main"),
            "not a queue",
        )
        .await
        .unwrap_or_else(|err| panic!("{err}"));
        let deps = crate::overview::OverviewDeps {
            data_dir: dir.path(),
            storage: &storage,
            agents: Vec::new(),
            usage: Default::default(),
            silence_hours: 24.0,
            now: &now,
            graph: None,
        };
        let overview = crate::overview::build_overview(&deps, "main")
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(overview.today.kept, 1.0);
        assert_eq!(overview.memories.map(|row| row.current), Some(1));
    }
}

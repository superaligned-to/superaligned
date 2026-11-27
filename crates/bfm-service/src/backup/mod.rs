//! Backup policy the engine owns: which sink a config names, how snapshots are
//! named and dated, which ones retention keeps, and when the last one landed.
//! Days are local days in [`default_zone`], for the schedule and retention
//! alike.
//!
//! Snapshots are point-in-time copies: backups taken before a memory is
//! erased or purged still retain that memory's content until those snapshots
//! expire or are deleted.

pub mod allow;
pub mod bundle;
pub mod side;
pub mod tree;
pub mod units;
pub mod verify;

use std::collections::BTreeSet;
use std::sync::Arc;

use bfm_store::backup::{BoxFut, FsSink, SharedSink};
use bfm_store::port::StoreError;
use bfm_store::postgres::{PostgresOptions, PostgresStore, open_postgres_storage_backed};
use bfm_store::upgrade::{Backup, Old};
use chrono::{DateTime, Datelike as _, Local, NaiveDateTime, TimeZone, Timelike as _, Utc};
use serde_json::Value;

use crate::config::{BackupDriver, Config};

/// Backs up a v6 (or older) store with the existing bundle mechanism before
/// the schema v7 upgrade runs.
pub struct UpgradeBackup {
    driver: String,
    root: String,
}

impl UpgradeBackup {
    #[must_use]
    pub fn new(cfg: &Config) -> Self {
        Self {
            driver: cfg.storage_driver.as_str().to_owned(),
            root: cfg.backup_root(),
        }
    }
}

impl Backup for UpgradeBackup {
    fn take<'a>(&'a self, old: &'a Old) -> BoxFut<'a, Result<String, StoreError>> {
        Box::pin(async move {
            let sink: SharedSink = Arc::new(FsSink::new(&self.root));
            let now = Utc::now().timestamp_millis() as f64;
            let src = side::Side::old(old);
            let manifest = bundle::create_bundle(&self.driver, &src, None, &sink, now)
                .await
                .map_err(StoreError::message)?;
            Ok(format!("{}/{}", self.root, manifest.id))
        })
    }
}

/// Opens the PostgreSQL store for `cfg`, backing it up automatically if it
/// holds data and is leaving schema version 6 or older.
pub async fn open_postgres_for(
    cfg: &Config,
    options: PostgresOptions,
) -> Result<PostgresStore, StoreError> {
    let backup = UpgradeBackup::new(cfg);
    open_postgres_storage_backed(options, &backup).await
}

pub const MANIFEST: &str = "manifest.json";
pub const INGEST_LOG: &str = "ingest-log";
/// The prefixes the archive had under its earlier names.
pub const EARLIER_ARCHIVE: [&str; 2] = ["queue", "journal"];
pub const STALE_MS: f64 = 36.0 * 3_600_000.0;
pub const ORPHAN_MS: f64 = 6.0 * 3_600_000.0;
const DAY_MS: f64 = 86_400_000.0;
const ID_FORMAT: &str = "%Y%m%dT%H%M%SZ";
const STAMP_LEN: usize = 16;

pub fn open_sink(cfg: &Config) -> Result<Option<SharedSink>, String> {
    sink_of(cfg.backup_driver, &cfg.backup_root())
}

pub fn sink_of(driver: BackupDriver, root: &str) -> Result<Option<SharedSink>, String> {
    match driver {
        BackupDriver::None => Ok(None),
        BackupDriver::Filesystem => Ok(Some(Arc::new(FsSink::new(root)))),
    }
}

/// `backups` beside the data directory.
#[must_use]
pub fn default_root(data_dir: &str) -> String {
    let data = std::path::Path::new(data_dir);
    data.parent()
        .unwrap_or(data)
        .join("backups")
        .to_string_lossy()
        .into_owned()
}

/// The sink the effective settings name, from their read-only
/// `backup_driver`, `backup_dir` and `data_dir`. Absent means off.
pub fn sink_of_settings(
    driver: Option<&str>,
    dir: Option<&str>,
    data_dir: &str,
) -> Result<Option<SharedSink>, String> {
    let driver = BackupDriver::parse(driver.unwrap_or("none")).unwrap_or(BackupDriver::None);
    let root = dir.map_or_else(|| default_root(data_dir), str::to_owned);
    sink_of(driver, &root)
}

static UP_SINCE: std::sync::OnceLock<f64> = std::sync::OnceLock::new();

/// No backup in [`STALE_MS`]; a process that has never seen one waits as
/// long from its first look before it calls that stale.
#[must_use]
pub fn stale(last: Option<f64>, now: f64) -> bool {
    let since = *UP_SINCE.get_or_init(|| now);
    match last {
        Some(at) => now - at > STALE_MS,
        None => now - since > STALE_MS,
    }
}

/// The `backup` block of `ingest_health`.
pub async fn health(sink: Result<Option<SharedSink>, String>, now: f64) -> Value {
    let sink = match sink {
        Ok(Some(s)) => s,
        Ok(None) => {
            return Value::Object(
                vec![("enabled".to_owned(), Value::Bool(false))]
                    .into_iter()
                    .collect(),
            );
        }
        Err(e) => {
            return Value::Object(
                vec![
                    ("enabled".to_owned(), Value::Bool(true)),
                    ("error".to_owned(), Value::String(e)),
                ]
                .into_iter()
                .collect(),
            );
        }
    };
    let last = last_backup_ms(&sink, now).await;
    Value::Object(
        vec![
            ("enabled".to_owned(), Value::Bool(true)),
            ("sink".to_owned(), Value::String(sink.describe())),
            (
                "lastBackupAt".to_owned(),
                last.and_then(bfm_core::iso_instant)
                    .map_or(Value::Null, Value::String),
            ),
            ("stale".to_owned(), Value::Bool(stale(last, now))),
        ]
        .into_iter()
        .collect(),
    )
}

/// The UTC timestamp part of a snapshot id or archive name.
#[must_use]
pub fn id_of(ms: f64) -> String {
    let at = Utc
        .timestamp_millis_opt(ms as i64)
        .single()
        .unwrap_or_default();
    at.format(ID_FORMAT).to_string()
}

/// A snapshot id unique to this run, so a failed run never deletes another
/// run's snapshot from the same second.
#[must_use]
pub fn new_id(ms: f64) -> String {
    format!(
        "{}-{}",
        id_of(ms),
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    )
}

#[must_use]
pub fn parse_id(id: &str) -> Option<DateTime<Utc>> {
    let stamp = id.get(..STAMP_LEN)?;
    let rest = &id[STAMP_LEN..];
    let suffix_ok = rest.is_empty()
        || rest
            .strip_prefix('-')
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit()));
    if !suffix_ok {
        return None;
    }
    NaiveDateTime::parse_from_str(stamp, ID_FORMAT)
        .ok()
        .map(|n| n.and_utc())
}

fn ms_of(id: &str) -> Option<f64> {
    parse_id(id).map(|at| at.timestamp_millis() as f64)
}

/// Top-level snapshot directories, complete (with a manifest) or not,
/// newest first.
pub async fn snapshot_dirs(sink: &SharedSink) -> Result<Vec<String>, String> {
    let mut ids: Vec<String> = sink
        .dirs("")
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|d| parse_id(d).is_some())
        .collect();
    ids.sort();
    ids.reverse();
    Ok(ids)
}

/// Complete snapshots, newest first.
pub async fn list_snapshots(sink: &SharedSink) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for id in snapshot_dirs(sink).await? {
        if sink
            .exists(&format!("{id}/{MANIFEST}"))
            .await
            .map_err(|e| e.to_string())?
        {
            out.push(id);
        }
    }
    Ok(out)
}

/// The newest complete snapshot not dated in the future.
pub async fn last_backup_ms(sink: &SharedSink, now: f64) -> Option<f64> {
    list_snapshots(sink)
        .await
        .ok()?
        .iter()
        .filter_map(|id| ms_of(id))
        .find(|ms| *ms <= now)
}

/// Snapshot directories without a manifest, older than [`ORPHAN_MS`]: what
/// a run that died between its parts and its manifest leaves.
pub async fn orphans(sink: &SharedSink, now: f64) -> Result<Vec<String>, String> {
    let complete: BTreeSet<String> = list_snapshots(sink).await?.into_iter().collect();
    Ok(snapshot_dirs(sink)
        .await?
        .into_iter()
        .filter(|id| !complete.contains(id))
        .filter(|id| ms_of(id).is_some_and(|ms| now - ms > ORPHAN_MS))
        .collect())
}

/// The process's zone: chrono's `Local` reads `TZ`, then `/etc/localtime`,
/// and falls back to UTC.
#[must_use]
pub fn default_zone() -> Local {
    Local
}

fn instant<Z: TimeZone>(ms: f64, zone: &Z) -> Option<DateTime<Z>> {
    if !ms.is_finite() {
        return None;
    }
    DateTime::<Utc>::from_timestamp_millis(ms.floor() as i64).map(|utc| utc.with_timezone(zone))
}

/// `YYYY-MM-DD` of `ms` in `zone`.
#[must_use]
pub fn local_day<Z: TimeZone>(ms: f64, zone: &Z) -> Option<String> {
    Some(
        instant(ms, zone)?
            .date_naive()
            .format("%Y-%m-%d")
            .to_string(),
    )
}

fn minutes_of_day<Z: TimeZone>(ms: f64, zone: &Z) -> Option<f64> {
    let at = instant(ms, zone)?;
    Some(f64::from(at.hour()) * 60.0 + f64::from(at.minute()))
}

/// Minutes after midnight of an `HH:MM` the config already validated.
fn parse_time_of_day(text: &str) -> f64 {
    let (h, m) = text.split_once(':').unwrap_or((text, "0"));
    let n = |v: &str| v.trim().parse::<f64>().unwrap_or(0.0);
    n(h) * 60.0 + n(m)
}

/// The local day a backup is due on, if one is due now: once a day, at or
/// after the configured time, unless today already has one.
#[must_use]
pub fn due<Z: TimeZone>(last: Option<&str>, now: f64, time: &str, zone: &Z) -> Option<String> {
    let today = local_day(now, zone)?;
    if last == Some(today.as_str()) {
        return None;
    }
    (minutes_of_day(now, zone)? >= parse_time_of_day(time)).then_some(today)
}

/// The ids retention drops: the newest per local day for the newest `daily`
/// days stay, then the newest per ISO week, older than those, for `weekly`
/// weeks. `keep` (the snapshot just written) and ids dated after `now` are
/// never dropped and take no slot.
#[must_use]
pub fn expired<Z: TimeZone>(
    ids: &[String],
    daily: usize,
    weekly: usize,
    zone: &Z,
    now: f64,
    keep: Option<&str>,
) -> Vec<String> {
    let mut dated: Vec<(&String, DateTime<Z>)> = ids
        .iter()
        .filter(|id| Some(id.as_str()) != keep)
        .filter_map(|id| parse_id(id).map(|at| (id, at.with_timezone(zone))))
        .filter(|(_, at)| at.timestamp_millis() as f64 <= now)
        .collect();
    dated.sort_by_key(|a| std::cmp::Reverse(a.1.timestamp_millis()));
    let kept_day = keep
        .and_then(parse_id)
        .map(|at| at.with_timezone(zone).date_naive());
    let mut keep_ids: BTreeSet<&String> = BTreeSet::new();
    let mut days = BTreeSet::new();
    if let Some(d) = kept_day {
        days.insert(d);
    }
    let mut oldest_daily = kept_day;
    for (id, at) in &dated {
        if days.len() >= daily {
            break;
        }
        if days.insert(at.date_naive()) {
            keep_ids.insert(id);
            oldest_daily = Some(at.date_naive());
        }
    }
    let mut weeks = BTreeSet::new();
    for (id, at) in &dated {
        if weeks.len() == weekly {
            break;
        }
        if oldest_daily.is_some_and(|o| at.date_naive() >= o) {
            continue;
        }
        let w = at.iso_week();
        if weeks.insert((w.year(), w.week())) {
            keep_ids.insert(id);
        }
    }
    dated
        .iter()
        .filter(|(id, _)| !keep_ids.contains(id))
        .map(|(id, _)| (*id).clone())
        .collect()
}

/// Archived ingest log objects older than `days`, by the stamp in their name.
#[must_use]
pub fn expired_archive(keys: &[String], days: u32, now: f64) -> Vec<String> {
    let cutoff = now - f64::from(days) * DAY_MS;
    keys.iter()
        .filter(|k| {
            [INGEST_LOG, EARLIER_ARCHIVE[0], EARLIER_ARCHIVE[1]]
                .iter()
                .any(|p| k.starts_with(&format!("{p}/")))
        })
        .filter(|k| {
            k.rsplit('/')
                .next()
                .and_then(|name| name.get(..STAMP_LEN))
                .and_then(ms_of)
                .is_some_and(|ms| ms < cutoff)
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const UTC: Utc = Utc;

    fn tokyo() -> chrono::FixedOffset {
        chrono::FixedOffset::east_opt(9 * 3600).unwrap_or_else(|| panic!("offset"))
    }

    fn ms(d: u32, h: u32) -> f64 {
        Utc.with_ymd_and_hms(2026, 6, d, h, 0, 0)
            .single()
            .map_or(0.0, |t| t.timestamp_millis() as f64)
    }

    fn day_ids(n: i64) -> Vec<String> {
        let start = ms(1, 3) as i64;
        (0..n)
            .map(|d| id_of((start + d * 86_400_000) as f64))
            .collect()
    }

    fn at(h: u32, m: u32) -> f64 {
        Utc.with_ymd_and_hms(2026, 6, 1, h, m, 0)
            .single()
            .map_or(0.0, |d| d.timestamp_millis() as f64)
    }

    const FAR: f64 = 9.0e15;

    #[test]
    fn local_days_and_times_follow_the_zone() {
        let tokyo = tokyo();
        let t = at(16, 30);
        assert_eq!(local_day(t, &UTC).as_deref(), Some("2026-06-01"));
        assert_eq!(local_day(t, &tokyo).as_deref(), Some("2026-06-02"));
        assert_eq!(minutes_of_day(t, &tokyo), Some(90.0));
        assert_eq!(parse_time_of_day("03:30"), 210.0);
        assert_eq!(local_day(f64::NAN, &UTC), None);
        assert_eq!(due(None, t, "01:00", &tokyo).as_deref(), Some("2026-06-02"));
        assert_eq!(due(None, t, "02:00", &tokyo), None);
    }

    #[test]
    fn a_backup_is_due_once_a_day_after_its_time() {
        assert_eq!(due(None, at(3, 0), "03:30", &UTC), None);
        assert_eq!(
            due(None, at(3, 30), "03:30", &UTC).as_deref(),
            Some("2026-06-01")
        );
        assert_eq!(due(Some("2026-06-01"), at(9, 0), "03:30", &UTC), None);
        assert_eq!(
            due(Some("2026-05-31"), at(23, 59), "03:30", &UTC).as_deref(),
            Some("2026-06-01")
        );
    }

    #[test]
    fn retention_keeps_seven_daily_and_four_weekly() {
        let ids = day_ids(60);
        let gone = expired(&ids, 7, 4, &UTC, FAR, None);
        let kept: Vec<&String> = ids.iter().filter(|i| !gone.contains(i)).collect();
        assert_eq!(kept.len(), 11, "{kept:?}");
        let newest: Vec<&String> = ids.iter().rev().take(7).collect();
        assert!(newest.iter().all(|i| kept.contains(i)));
        let weeks: BTreeSet<_> = kept
            .iter()
            .filter(|i| !newest.contains(i))
            .filter_map(|i| parse_id(i))
            .map(|at| at.iso_week().week())
            .collect();
        assert_eq!(weeks.len(), 4);
    }

    #[test]
    fn one_daily_and_no_weekly_keeps_only_the_newest() {
        let ids = day_ids(10);
        let gone = expired(&ids, 1, 0, &UTC, FAR, None);
        assert_eq!(gone.len(), 9);
        assert!(!gone.contains(&ids[9]));
    }

    #[test]
    fn the_snapshot_just_written_survives_and_fills_todays_slot() {
        let mut ids = vec![
            "20260601T033000Z".to_owned(),
            "20260601T120000Z".to_owned(),
            "20260602T033000Z".to_owned(),
        ];
        let just = "20260602T090000Z-0a1b2c3d".to_owned();
        ids.push(just.clone());
        let gone = expired(&ids, 1, 0, &UTC, ms(2, 12), Some(&just));
        assert!(!gone.contains(&just));
        assert_eq!(gone.len(), 3, "{gone:?}");
        assert_eq!(
            expired(&ids, 7, 0, &UTC, ms(2, 12), Some(&just)),
            vec!["20260602T033000Z".to_owned(), "20260601T033000Z".to_owned()]
        );
    }

    #[test]
    fn a_future_dated_id_is_kept_and_takes_no_slot() {
        let ids = vec![
            "20260601T033000Z".to_owned(),
            "20260602T033000Z".to_owned(),
            "20300101T000000Z".to_owned(),
        ];
        let gone = expired(&ids, 1, 0, &UTC, ms(2, 12), None);
        assert_eq!(gone, vec!["20260601T033000Z".to_owned()]);
    }

    #[test]
    fn days_are_local_days() {
        let tokyo = tokyo();
        let ids = vec!["20260601T140000Z".to_owned(), "20260601T160000Z".to_owned()];
        assert!(expired(&ids, 7, 0, &UTC, FAR, None).len() == 1);
        assert!(expired(&ids, 7, 0, &tokyo, FAR, None).is_empty());
    }

    #[test]
    fn ids_carry_a_run_suffix() {
        let id = new_id(ms(1, 3));
        assert!(id.starts_with("20260601T030000Z-"), "{id}");
        assert!(parse_id(&id).is_some());
        assert!(parse_id("20260601T030000Z").is_some());
        assert!(parse_id("20260601T030000Z-").is_none());
        assert!(parse_id("20260601T030000Z-xyz").is_none());
        assert!(parse_id("queue").is_none());
    }

    #[test]
    fn the_ingest_log_archive_expires_by_its_stamp() {
        let keys = vec![
            "ingest-log/team/20250101T000000Z-cc.jsonl".to_owned(),
            "queue/team/ingest/20250101T000000Z-aa.jsonl".to_owned(),
            "queue/team/ingest/20260601T000000Z-bb.jsonl".to_owned(),
            "20250101T000000Z/manifest.json".to_owned(),
        ];
        assert_eq!(
            expired_archive(&keys, 365, ms(2, 0)),
            vec![
                "ingest-log/team/20250101T000000Z-cc.jsonl".to_owned(),
                "queue/team/ingest/20250101T000000Z-aa.jsonl".to_owned()
            ]
        );
    }

    #[tokio::test]
    async fn an_unconfigured_install_has_no_sink() {
        let cfg = crate::config::parse_config(
            &Value::Object(
                vec![(
                    "data_dir".to_owned(),
                    Value::String("/tmp/memory-unconfigured/data".to_owned()),
                )]
                .into_iter()
                .collect(),
            ),
            &bfm_core::compat::Env::new(),
            "/tmp/memory-unconfigured",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.backup_driver, BackupDriver::None);
        assert!(matches!(open_sink(&cfg), Ok(None)));
        assert!(matches!(sink_of_settings(None, None, "/x"), Ok(None)));
        assert_eq!(
            health(open_sink(&cfg), 0.0).await,
            Value::Object(
                vec![("enabled".to_owned(), Value::Bool(false))]
                    .into_iter()
                    .collect()
            )
        );
    }
}

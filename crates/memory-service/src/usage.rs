use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Serialize;

use crate::parse_instant;

const CACHE_MS: f64 = 60_000.0;
const DAYS_KEPT: usize = 14;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct UsageStream {
    pub name: String,
    #[serde(rename = "where")]
    pub where_: String,
    pub bytes: u64,
    pub files: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct UsageDay {
    pub day: String,
    pub bytes: u64,
    pub files: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageReport {
    pub data_dir: String,
    pub total_bytes: u64,
    pub files: u64,
    pub streams: Vec<UsageStream>,
    pub memory_bytes: u64,
    pub memory_files: u64,
    pub memory_per_day: Vec<UsageDay>,
    pub measured_at: String,
    pub remote: bool,
}

static CACHE: Mutex<BTreeMap<String, (f64, UsageReport)>> = Mutex::new(BTreeMap::new());

const BUCKETS: [(&str, &str); 11] = [
    ("memories", "*/memories/<day>/"),
    ("vectors", "*/vectors.jsonl"),
    ("ingest queue", "*/ingest-journal.jsonl"),
    ("source turns", "*/source-turns.jsonl"),
    ("recall journal", "*/recall-journal.jsonl"),
    ("aliases", "*/aliases.jsonl"),
    ("temporary", "*.tmp"),
    ("costs", "state/costs/"),
    ("state", "state/"),
    ("logs", "logs/"),
    ("other", ""),
];

fn day_in(rel: &str) -> Option<&str> {
    let mut from = 0;
    while let Some(pos) = rel[from..].find("/memories/") {
        let start = from + pos + "/memories/".len();
        let rest = &rel[start..];
        if let Some(day) = rest.get(..10)
            && rest.as_bytes().get(10) == Some(&b'/')
            && day.bytes().enumerate().all(|(i, b)| match i {
                4 | 7 => b == b'-',
                _ => b.is_ascii_digit(),
            })
        {
            return Some(day);
        }
        from = start;
    }
    None
}

fn bucket_of(rel: &str) -> &'static str {
    if day_in(rel).is_some() {
        "memories"
    } else if rel.ends_with("/vectors.jsonl") {
        "vectors"
    } else if rel.ends_with("/ingest-journal.jsonl") {
        "ingest queue"
    } else if rel.ends_with("/source-turns.jsonl") {
        "source turns"
    } else if rel.ends_with("/recall-journal.jsonl") {
        "recall journal"
    } else if rel.ends_with("/aliases.jsonl") {
        "aliases"
    } else if rel.ends_with(".tmp") {
        "temporary"
    } else if rel.starts_with("state/costs/") {
        "costs"
    } else if rel.starts_with("state/") {
        "state"
    } else if rel.starts_with("logs/") {
        "logs"
    } else {
        "other"
    }
}

fn where_of(name: &str) -> &'static str {
    BUCKETS
        .iter()
        .find(|(bucket, _)| *bucket == name)
        .map_or("", |(_, loc)| loc)
}

#[derive(Default)]
struct Walk {
    totals: BTreeMap<&'static str, (u64, u64)>,
    days: BTreeMap<String, (u64, u64)>,
    total_bytes: u64,
    files: u64,
    memory_bytes: u64,
    memory_files: u64,
    remote: bool,
}

fn walk(root: &Path, dir: &Path, acc: &mut Walk) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        acc.remote = true;
        return;
    };
    for entry in entries.flatten() {
        let full: PathBuf = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            walk(root, &full, acc);
            continue;
        }
        if !kind.is_file() {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&full) else {
            continue;
        };
        let size = meta.len();
        let rel = full
            .strip_prefix(root)
            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let bucket = bucket_of(&rel);
        let row = acc.totals.entry(bucket).or_default();
        row.0 += size;
        row.1 += 1;
        acc.total_bytes += size;
        acc.files += 1;
        if bucket == "memories" {
            acc.memory_bytes += size;
            acc.memory_files += 1;
            if let Some(day) = day_in(&rel) {
                let row = acc.days.entry(day.to_owned()).or_default();
                row.0 += size;
                row.1 += 1;
            }
        }
    }
}

fn measure(root: &Path, measured_at: String) -> UsageReport {
    let mut acc = Walk::default();
    walk(root, root, &mut acc);
    let mut streams: Vec<UsageStream> = acc
        .totals
        .iter()
        .filter(|(_, row)| row.1 > 0)
        .map(|(name, row)| UsageStream {
            name: (*name).to_owned(),
            where_: where_of(name).to_owned(),
            bytes: row.0,
            files: row.1,
        })
        .collect();
    streams.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    let mut per_day: Vec<UsageDay> = acc
        .days
        .into_iter()
        .map(|(day, row)| UsageDay {
            day,
            bytes: row.0,
            files: row.1,
        })
        .collect();
    per_day.sort_by(|a, b| b.day.cmp(&a.day));
    per_day.truncate(DAYS_KEPT);
    UsageReport {
        data_dir: root.to_string_lossy().into_owned(),
        total_bytes: acc.total_bytes,
        files: acc.files,
        streams,
        memory_bytes: acc.memory_bytes,
        memory_files: acc.memory_files,
        memory_per_day: per_day,
        measured_at,
        remote: acc.remote,
    }
}

pub async fn measure_usage(data_dir: &Path, now: &(dyn Fn() -> String + Sync)) -> UsageReport {
    let root = std::path::absolute(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
    let key = root.to_string_lossy().into_owned();
    let stamp = now();
    let at_ms = parse_instant(&stamp).unwrap_or(f64::NAN);
    {
        let cache = CACHE.lock().unwrap_or_else(|err| err.into_inner());
        if let Some((at, report)) = cache.get(&key)
            && at_ms - *at < CACHE_MS
        {
            return report.clone();
        }
    }
    let walked = root.clone();
    let measured = stamp.clone();
    let report = tokio::task::spawn_blocking(move || measure(&walked, measured))
        .await
        .unwrap_or_else(|_| measure(&root, stamp));
    CACHE
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .insert(key, (at_ms, report.clone()));
    report
}

pub fn cached_usage(data_dir: &Path) -> Option<UsageReport> {
    let root = std::path::absolute(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
    CACHE
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .get(&root.to_string_lossy().into_owned())
        .map(|(_, report)| report.clone())
}

pub async fn refresh_usage(data_dir: &Path, now: &(dyn Fn() -> String + Sync)) -> UsageReport {
    let root = std::path::absolute(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
    let stamp = now();
    let walked = root.clone();
    let measured = stamp.clone();
    let report = tokio::task::spawn_blocking(move || measure(&walked, measured))
        .await
        .unwrap_or_else(|_| UsageReport {
            data_dir: root.to_string_lossy().into_owned(),
            total_bytes: 0,
            files: 0,
            streams: Vec::new(),
            memory_bytes: 0,
            memory_files: 0,
            memory_per_day: Vec::new(),
            measured_at: stamp.clone(),
            remote: true,
        });
    CACHE.lock().unwrap_or_else(|err| err.into_inner()).insert(
        root.to_string_lossy().into_owned(),
        (parse_instant(&stamp).unwrap_or(0.0), report.clone()),
    );
    report
}

pub fn clear_usage_cache() {
    CACHE.lock().unwrap_or_else(|err| err.into_inner()).clear();
}

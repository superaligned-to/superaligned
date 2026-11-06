use std::collections::BTreeSet;

use memory_core::digest::recall_feedback::{RecallFeedbackEntry, aggregate_recall_feedback};
use memory_core::js_text::is_js_whitespace;
use memory_core::temporal::is_current;
use memory_core::types::MemoryFile;
use serde::Serialize;

use crate::activity::locale_cmp;
use crate::parse_instant;

const DAY: f64 = 86_400_000.0;
const PREVIEW_UNITS: usize = 140;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemorySummaryItem {
    pub id: String,
    pub preview: String,
    pub created: String,
    pub access_count: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct MemorySummaryFeedback {
    pub used: u64,
    pub irrelevant: u64,
    pub wrong: u64,
    pub records: u64,
    pub memories: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AgeBucket {
    pub label: &'static str,
    pub count: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemorySummary {
    pub total_stored: usize,
    pub current: usize,
    pub inactive: usize,
    pub accessed: u64,
    pub no_recorded_access: u64,
    pub accessed_last7_days: u64,
    pub recorded_accesses: f64,
    pub average_age_days: Option<f64>,
    pub unknown_age: u64,
    pub subject_attributed: u64,
    pub subject_fill_pct: f64,
    pub feedback: MemorySummaryFeedback,
    pub age_buckets: Vec<AgeBucket>,
    pub oldest: Vec<MemorySummaryItem>,
    pub newest: Vec<MemorySummaryItem>,
}

fn preview_of(content: &str) -> String {
    let mut collapsed = String::new();
    let mut space = false;
    for c in content.chars() {
        if is_js_whitespace(c) {
            space = true;
            continue;
        }
        if space {
            collapsed.push(' ');
            space = false;
        }
        collapsed.push(c);
    }
    if space {
        collapsed.push(' ');
    }
    let mut out = String::new();
    let mut units = 0;
    for c in collapsed.chars() {
        units += c.len_utf16();
        if units > PREVIEW_UNITS {
            break;
        }
        out.push(c);
    }
    out
}

fn number(file: &MemoryFile, key: &str) -> Option<f64> {
    file.frontmatter.get(key).and_then(|val| val.as_f64())
}

fn string<'a>(file: &'a MemoryFile, key: &str) -> Option<&'a str> {
    file.frontmatter.get(key).and_then(|val| val.as_str())
}

pub fn summarize_memories(
    files: &[MemoryFile],
    now_ms: f64,
    feedback: &[RecallFeedbackEntry],
) -> MemorySummary {
    let current: Vec<&MemoryFile> = files
        .iter()
        .filter(|file| is_current(&file.frontmatter, now_ms))
        .collect();
    let mut res = MemorySummary {
        total_stored: files.len(),
        current: current.len(),
        inactive: files.len() - current.len(),
        accessed: 0,
        no_recorded_access: 0,
        accessed_last7_days: 0,
        recorded_accesses: 0.0,
        average_age_days: None,
        unknown_age: 0,
        subject_attributed: 0,
        subject_fill_pct: 0.0,
        feedback: MemorySummaryFeedback::default(),
        age_buckets: ["Under 7 days", "7–30 days", "30–90 days", "90+ days"]
            .into_iter()
            .map(|label| AgeBucket { label, count: 0 })
            .collect(),
        oldest: Vec::new(),
        newest: Vec::new(),
    };
    let mut dated: Vec<(f64, MemorySummaryItem)> = Vec::new();
    let mut age_sum = 0.0;
    for file in &current {
        let count = number(file, "accessCount")
            .filter(|n| n.is_finite())
            .map_or(0.0, |n| n.max(0.0));
        let last = string(file, "lastAccessed")
            .and_then(parse_instant)
            .unwrap_or(f64::NAN);
        if count > 0.0 || last.is_finite() {
            res.accessed += 1;
        } else {
            res.no_recorded_access += 1;
        }
        if last <= now_ms && last >= now_ms - 7.0 * DAY {
            res.accessed_last7_days += 1;
        }
        res.recorded_accesses += count;
        if file.frontmatter.get("subject").is_some() {
            res.subject_attributed += 1;
        }
        let created = string(file, "created").unwrap_or("");
        let stamp = parse_instant(created).unwrap_or(f64::NAN);
        if !stamp.is_finite() || stamp > now_ms {
            res.unknown_age += 1;
            continue;
        }
        let age = (now_ms - stamp) / DAY;
        age_sum += age;
        let bucket = if age < 7.0 {
            0
        } else if age < 30.0 {
            1
        } else if age < 90.0 {
            2
        } else {
            3
        };
        res.age_buckets[bucket].count += 1;
        dated.push((
            stamp,
            MemorySummaryItem {
                id: file.frontmatter.id().unwrap_or("").to_owned(),
                preview: preview_of(&file.content),
                created: created.to_owned(),
                access_count: count,
            },
        ));
    }
    dated.sort_by(|a, b| {
        a.0.partial_cmp(&b.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| locale_cmp(&a.1.id, &b.1.id))
    });
    res.average_age_days = (!dated.is_empty()).then(|| age_sum / dated.len() as f64);
    res.subject_fill_pct = if current.is_empty() {
        0.0
    } else {
        res.subject_attributed as f64 / current.len() as f64 * 100.0
    };
    let ids: BTreeSet<String> = current
        .iter()
        .filter_map(|file| file.frontmatter.id().map(str::to_owned))
        .collect();
    let agg = aggregate_recall_feedback(feedback, &ids);
    res.feedback = MemorySummaryFeedback {
        used: agg.used,
        irrelevant: agg.irrelevant,
        wrong: agg.wrong,
        records: agg.records,
        memories: agg.memories,
    };
    res.oldest = dated.iter().take(5).map(|(_, item)| item.clone()).collect();
    res.newest = dated
        .iter()
        .rev()
        .take(5)
        .map(|(_, item)| item.clone())
        .collect();
    res
}

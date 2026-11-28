//! Retention for a stream of one line per row, without reading the stream
//! whole: the window that needs work is found by sequence, rewritten row by
//! row, and the rest is never fetched.

use crate::core::log;
use serde_json::Value;
use std::path::Path;

use crate::store::backup::BackupSink;
use crate::store::ledger::first_since;
use crate::store::port::StoreError;
use crate::store::registry::{
    AnyStateStore, read_state, state_resource, with_state_lock_result, write_state_file,
};

const PAGE: usize = 2_000;
const BATCH_BYTES: usize = 8 * 1024 * 1024;
const BATCH_ROWS: usize = 20_000;
pub(crate) const FULL_SCAN_ROWS: u64 = 50_000;

pub(crate) struct Verdict {
    pub body: String,
    pub stripped: i64,
    pub removed: i64,
}

pub(crate) struct Archive<'a> {
    pub sink: &'a dyn BackupSink,
    pub key: &'a (dyn Fn(u32) -> String + Sync),
}

/// One pass: text older than `text_cutoff_ms` is stripped, lines older than
/// `drop_cutoff_ms` go, and rows past `max_rows` go oldest first. `verdict`
/// judges one row body and says what it stripped and removed.
pub(crate) struct Plan<'a> {
    pub text_cutoff_ms: f64,
    pub drop_cutoff_ms: f64,
    pub max_rows: u64,
    pub full_scan_rows: u64,
    pub verdict: &'a (dyn Fn(&str) -> Verdict + Sync),
    pub archive: Option<Archive<'a>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub stripped: i64,
    pub removed: i64,
}

#[must_use]
fn first_line_at(body: &str) -> Option<f64> {
    let line = body.lines().find(|l| !l.trim().is_empty())?;
    let value: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    crate::core::temporal::parse_instant(value.get("at")?.as_str()?)
}

#[derive(Default)]
struct Batch {
    changes: Vec<(i64, String)>,
    raw: String,
}

struct Run<'a> {
    store: &'a AnyStateStore,
    key: &'a str,
    plan: &'a Plan<'a>,
    part: u32,
    counts: Counts,
    batch: Batch,
}

impl Run<'_> {
    async fn flush(&mut self) -> Result<(), StoreError> {
        if self.batch.changes.is_empty() {
            return Ok(());
        }
        if let Some(archive) = &self.plan.archive {
            let name = (archive.key)(self.part);
            archive
                .sink
                .put(&name, self.batch.raw.as_bytes())
                .await
                .map_err(|e| {
                    StoreError::message(format!("archive {}: {e}", archive.sink.describe()))
                })?;
            self.part += 1;
        }
        self.store
            .stream_replace_many(self.key, &self.batch.changes)
            .await?;
        self.batch = Batch::default();
        Ok(())
    }

    async fn range(
        &mut self,
        from: i64,
        to: i64,
        verdict: &(dyn Fn(&str) -> Verdict + Sync),
    ) -> Result<(), StoreError> {
        let mut at = from;
        while at < to {
            let page = self.store.stream_seek(self.key, at, PAGE).await?;
            let Some(last) = page.last().map(|(seq, _)| *seq) else {
                break;
            };
            let n = page.len();
            for (seq, body) in page {
                if seq >= to {
                    break;
                }
                let v = verdict(&body);
                if v.stripped == 0 && v.removed == 0 {
                    continue;
                }
                self.counts.stripped += v.stripped;
                self.counts.removed += v.removed;
                self.batch.raw.push_str(&body);
                if !body.ends_with('\n') {
                    self.batch.raw.push('\n');
                }
                self.batch.changes.push((seq, v.body));
            }
            if self.batch.raw.len() >= BATCH_BYTES || self.batch.changes.len() >= BATCH_ROWS {
                self.flush().await?;
            }
            if n < PAGE {
                break;
            }
            at = last + 1;
        }
        Ok(())
    }
}

fn remove_all(body: &str) -> Verdict {
    Verdict {
        body: String::new(),
        stripped: 0,
        removed: i64::try_from(body.lines().filter(|l| !l.trim().is_empty()).count())
            .unwrap_or(i64::MAX)
            .max(1),
    }
}

async fn watermark(mark: &Path) -> i64 {
    read_state(mark)
        .await
        .ok()
        .flatten()
        .and_then(|raw| raw.trim().parse().ok())
        .unwrap_or(0)
}

static SWEEP_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Scrubs lines matching `rewrite` across either a single-document state
/// payload (`lo == 0`) or streamed rows (`lo > 0`).
pub(crate) async fn scrub_stream(
    target: &Path,
    rewrite: &(dyn Fn(&str) -> Verdict + Sync),
) -> Result<(), StoreError> {
    let _turn = SWEEP_LOCK.lock().await;
    let Ok((store, key)) = state_resource(target) else {
        return Ok(());
    };
    let Some((lo, hi)) = store.stream_bounds(&key).await? else {
        return Ok(());
    };
    if lo == 0 {
        with_state_lock_result(target, || async {
            let Some(raw) = read_state(target).await? else {
                return Ok(());
            };
            let v = rewrite(&raw);
            if v.stripped > 0 || v.removed > 0 {
                write_state_file(target, &v.body).await?;
            }
            Ok(())
        })
        .await?;
        return Ok(());
    }
    let plan = Plan {
        text_cutoff_ms: 0.0,
        drop_cutoff_ms: 0.0,
        max_rows: u64::MAX,
        full_scan_rows: FULL_SCAN_ROWS,
        verdict: rewrite,
        archive: None,
    };
    let mut run = Run {
        store: &store,
        key: &key,
        plan: &plan,
        part: 0,
        counts: Counts::default(),
        batch: Batch::default(),
    };
    run.range(lo, hi + 1, rewrite).await?;
    run.flush().await?;
    Ok(())
}

/// One retention pass over the stream at `target`. `mark` names where the
/// pass keeps the sequence below which text is already stripped, so a pass
/// only reads rows that crossed the text cutoff since the last one. Rows are
/// rewritten in place and never collapse into one body; appends are never
/// blocked.
pub(crate) async fn sweep(
    target: &Path,
    mark: &Path,
    plan: &Plan<'_>,
) -> Result<Counts, StoreError> {
    let _turn = SWEEP_LOCK.lock().await;
    let (store, key) = state_resource(target)?;
    let Some((lo, hi)) = store.stream_bounds(&key).await? else {
        return Ok(Counts::default());
    };
    if lo == 0 {
        log::warn(
            "service",
            "stream is still held whole; its retention waits for the next open",
            &[("key", Value::String(key.to_string()))],
        );
        return Ok(Counts::default());
    }
    let mut run = Run {
        store: &store,
        key: &key,
        plan,
        part: 0,
        counts: Counts::default(),
        batch: Batch::default(),
    };
    if store.stream_count(&key).await? <= plan.full_scan_rows {
        run.range(lo, hi + 1, plan.verdict).await?;
        run.flush().await?;
        return Ok(run.counts);
    }
    let drop_seq = first_since(&store, &key, lo, hi, plan.drop_cutoff_ms, &first_line_at).await?;
    let text_seq = first_since(&store, &key, lo, hi, plan.text_cutoff_ms, &first_line_at)
        .await?
        .max(drop_seq);
    run.range(lo, drop_seq, plan.verdict).await?;
    let done = watermark(mark).await;
    run.range(done.max(drop_seq), text_seq, plan.verdict)
        .await?;
    run.flush().await?;
    if text_seq > done {
        write_state_file(mark, &format!("{text_seq}\n")).await?;
    }
    let count = store.stream_count(&key).await?;
    if count > plan.max_rows
        && let Some(cut) = store.stream_nth(&key, count - plan.max_rows).await?
    {
        let first = store.stream_bounds(&key).await?.map_or(lo, |(l, _)| l);
        run.range(first, cut.min(text_seq), &remove_all).await?;
        run.flush().await?;
    }
    Ok(run.counts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::registry::{append_state_file, read_state};

    const DAY: f64 = 86_400_000.0;
    const NOW: f64 = 1_780_000_000_000.0;

    fn line(days_ago: f64, n: usize, text: bool) -> String {
        let at = crate::core::temporal::iso_instant(NOW - days_ago * DAY).unwrap_or_default();
        let extra = if text { ",\"text\":\"secret\"" } else { "" };
        format!("{{\"at\":\"{at}\",\"n\":{n}{extra}}}\n")
    }

    fn strip(raw: &str, text_cutoff: f64, drop_cutoff: f64) -> Verdict {
        let swept =
            crate::service::ingest_log::sweep::sweep_body_archived(raw, text_cutoff, drop_cutoff);
        Verdict {
            body: swept.body,
            stripped: swept.stripped,
            removed: swept.removed,
        }
    }

    async fn run(target: &Path, mark: &Path, max_rows: u64) -> Counts {
        pass(target, mark, max_rows, 0).await
    }

    async fn pass(target: &Path, mark: &Path, max_rows: u64, full_scan_rows: u64) -> Counts {
        let (text_cutoff_ms, drop_cutoff_ms) = (NOW - 14.0 * DAY, NOW - 90.0 * DAY);
        let verdict = |raw: &str| strip(raw, text_cutoff_ms, drop_cutoff_ms);
        let plan = Plan {
            text_cutoff_ms,
            drop_cutoff_ms,
            max_rows,
            full_scan_rows,
            verdict: &verdict,
            archive: None,
        };
        sweep(target, mark, &plan)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    }

    #[tokio::test]
    async fn a_pass_reads_only_what_crossed_a_cutoff_and_never_collapses_the_rows() {
        let dir = crate::service::test_support::bound_dir("memory-stream-sweep-");
        let target = dir.join("team").join("ingest-log.jsonl");
        let mark = dir.join("team").join("ingest-log-swept.json");
        let ages = [200.0, 150.0, 40.0, 30.0, 10.0, 5.0, 1.0];
        for (n, age) in ages.iter().enumerate() {
            append_state_file(&target, &line(*age, n, true))
                .await
                .unwrap_or_else(|e| panic!("{e}"));
        }
        let first = run(&target, &mark, 100_000).await;
        assert_eq!((first.stripped, first.removed), (2, 2));
        let (store, key) = state_resource(&target).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(store.stream_count(&key).await.ok(), Some(5));
        let body = read_state(&target).await.ok().flatten().unwrap_or_default();
        assert_eq!(body.matches("secret").count(), 3);
        let again = run(&target, &mark, 100_000).await;
        assert_eq!(again, Counts::default());
        assert!(
            store
                .stream_bounds(&key)
                .await
                .ok()
                .flatten()
                .is_some_and(|(lo, _)| lo > 0),
            "the rows never become one body"
        );
    }

    #[tokio::test]
    async fn a_small_stream_is_swept_whole_whatever_order_its_rows_arrived_in() {
        let dir = crate::service::test_support::bound_dir("memory-stream-small-");
        let target = dir.join("team").join("recall-log.jsonl");
        let mark = dir.join("team").join("recall-log-swept.json");
        for (n, age) in [1.0, 200.0, 30.0, 2.0, 150.0].iter().enumerate() {
            append_state_file(&target, &line(*age, n, true))
                .await
                .unwrap_or_else(|e| panic!("{e}"));
        }
        let counts = pass(&target, &mark, 100_000, FULL_SCAN_ROWS).await;
        assert_eq!((counts.stripped, counts.removed), (1, 2));
        let (store, key) = state_resource(&target).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(store.stream_count(&key).await.ok(), Some(3));
    }

    #[tokio::test]
    async fn the_row_cap_drops_the_oldest_rows_outside_the_text_window() {
        let dir = crate::service::test_support::bound_dir("memory-stream-cap-");
        let target = dir.join("team").join("recall-log.jsonl");
        let mark = dir.join("team").join("recall-log-swept.json");
        for n in 0..6 {
            append_state_file(&target, &line(30.0 - n as f64, n, false))
                .await
                .unwrap_or_else(|e| panic!("{e}"));
        }
        for n in 6..9 {
            append_state_file(&target, &line(1.0, n, false))
                .await
                .unwrap_or_else(|e| panic!("{e}"));
        }
        let counts = run(&target, &mark, 5).await;
        assert_eq!(counts.removed, 4);
        let (store, key) = state_resource(&target).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(store.stream_count(&key).await.ok(), Some(5));
        let body = read_state(&target).await.ok().flatten().unwrap_or_default();
        assert!(body.contains("\"n\":4") && !body.contains("\"n\":3"));
    }
}

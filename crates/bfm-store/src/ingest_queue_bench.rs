use std::sync::Arc;
use std::time::Instant;

use crate::ingest_queue::{Claim, IngestQueueStore, NewItem};

const ITEMS: usize = 20_000;
const BATCH: usize = 100;
const CLAIMS: usize = 400;

fn item(n: usize) -> NewItem {
    NewItem {
        external_id: Some(format!("bench-{n}")),
        session: Some(format!("s{}", n % 50)),
        ..NewItem::queued(
            "bench",
            "bench",
            "turn",
            "2026-11-11T00:00:00.000Z",
            "x".repeat(400),
        )
    }
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    sorted[((sorted.len() - 1) as f64 * p) as usize]
}

pub(crate) async fn run<Q: IngestQueueStore + 'static>(label: &str, q: Arc<Q>) {
    let started = Instant::now();
    for start in (0..ITEMS).step_by(BATCH) {
        let batch: Vec<NewItem> = (start..start + BATCH).map(item).collect();
        q.enqueue(&batch, None, 1_000)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    let secs = started.elapsed().as_secs_f64();
    println!(
        "{label}: enqueued {ITEMS} items in batches of {BATCH}: {:.0} items/s",
        ITEMS as f64 / secs
    );

    let started = Instant::now();
    for n in 0..1_000 {
        q.enqueue(&[item(ITEMS + n)], None, 1_000)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    println!(
        "{label}: 1000 single enqueues: {:.0} items/s",
        1_000.0 / started.elapsed().as_secs_f64()
    );

    let mut latencies = Vec::with_capacity(CLAIMS);
    for _ in 0..CLAIMS {
        let t = Instant::now();
        let got = q
            .claim(Claim::default(), 25, "bench", 60_000, 2_000)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        latencies.push(t.elapsed().as_secs_f64() * 1000.0);
        let ids: Vec<i64> = got.iter().map(|i| i.id).collect();
        q.complete(&ids, 3_000)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    latencies.sort_by(f64::total_cmp);
    println!(
        "{label}: claim of 25 from a queue of {} waiting: p50 {:.2} ms, p99 {:.2} ms",
        ITEMS + 1_000 - CLAIMS * 25,
        pct(&latencies, 0.5),
        pct(&latencies, 0.99)
    );
}

use std::sync::Arc;
use std::time::Instant;

use crate::store::ingest_queue::{IngestQueueStore, NewItem};

const ITEMS: usize = 20_000;
const BATCH: usize = 100;

fn item(n: usize) -> NewItem {
    NewItem {
        external_id: Some(format!("bench-{n}")),
        session: Some(format!("s{}", n % 50)),
        ..NewItem::queued("bench", "turn", "2026-11-11T00:00:00.000Z", "x".repeat(400))
    }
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

    let st = q.stats().await.unwrap_or_else(|e| panic!("{e}"));
    println!("{label}: queued = {}", st.queued);
}

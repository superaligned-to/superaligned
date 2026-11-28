use std::time::Instant;

use bfm_engine::core::content_hash::compute_hash;
use bfm_engine::core::types::{MemoryFrontmatter, MemoryWrite};
use bfm_engine::memory::service::{RecallIn, recall};
use bfm_engine::service::service::Clock;
use bfm_engine::store::port::StorageLike;
use bfm_engine::store::registry::vector_store_at;
use bfm_engine::store::testing::temp_dir;
use bfm_engine::store::vectors::{Owner, SpaceHeader, VectorRow};
use bfm_tests::recall_bench::{hash_vector, open_bench};

const NS: &str = "latency";
const AT: &str = "2026-01-01T00:00:00.000Z";
const DIMS: u32 = 64;
const TOPICS: [&str; 14] = [
    "replica",
    "backup",
    "deploy",
    "invoice",
    "network",
    "storage",
    "alert",
    "token",
    "gateway",
    "release",
    "support",
    "incident",
    "migration",
    "billing",
];
const PASSES: usize = 5;

type Error = Box<dyn std::error::Error + Send + Sync>;

#[tokio::main]
async fn main() -> Result<(), Error> {
    let dir = temp_dir("bfm-pg-latency-");
    let bench = open_bench(dir.path(), NS, "hash", DIMS, Clock::system()).await?;
    let vectors = vector_store_at(dir.path()).ok_or("missing PostgreSQL vector store")?;
    let space = SpaceHeader {
        id: format!("hash@{DIMS}"),
        model: "hash".to_owned(),
        dimensions: DIMS,
        revision: None,
    };
    let mut seeded = 0;
    for size in [10_000, 30_000, 100_000, 150_000] {
        eprintln!("seeding {size} memories");
        for start in (seeded..size).step_by(500) {
            let end = (start + 500).min(size);
            let rows = dir.store().state().with_lock_result("benchmark-seed", || async {
                let mut rows = Vec::with_capacity(end - start);
                for i in start..end {
                    let topic = TOPICS[i % TOPICS.len()];
                    let id = format!("mem-{i:08x}");
                    let content = format!(
                        "The {topic} runbook entry {i} records a maintenance check in region {}.",
                        i % 30
                    );
                    let hash = compute_hash(&content);
                    let mut frontmatter =
                        MemoryFrontmatter::new(&id, "fact", AT, AT, "latency", NS);
                    frontmatter.set("status", "active");
                    frontmatter.set("entityRef", format!("project-{topic}-{}", i % 100));
                    frontmatter.set("contentHash", hash.clone());
                    let v = hash_vector(&content, DIMS as usize)
                        .into_iter()
                        .map(|v| v as f32)
                        .collect();
                    bench
                        .storage
                        .write_memory(MemoryWrite {
                            frontmatter,
                            content,
                        })
                        .await?;
                    rows.push(VectorRow {
                        owner: Owner::Node,
                        space_id: space.id.clone(),
                        hash: Some(hash),
                        memory_id: id,
                        v,
                    });
                }
                Ok(rows)
            }).await?;
            vectors.upsert(&space, rows).await?;
        }
        seeded = size;
        bench.svc.warm(&bench.read_namespaces).await;
        let access = bench.access();
        let graph = bench.graph();
        let mut samples = Vec::with_capacity(TOPICS.len() * PASSES);
        for pass in 0..=PASSES {
            for topic in TOPICS {
                let prompt = format!("What does the {topic} maintenance runbook record?");
                let mut request = RecallIn::new(&prompt);
                request.overrides.budget_tokens = Some(4_000.0);
                let started = Instant::now();
                let reply = recall(&bench.svc, access.permit(&graph)?, &request).await?;
                let ms = started.elapsed().as_secs_f64() * 1_000.0;
                if reply.result.context.is_empty() {
                    return Err(format!("empty recall for {topic} at size {size}").into());
                }
                if pass != 0 {
                    samples.push(ms);
                }
            }
        }
        samples.sort_by(f64::total_cmp);
        let p50 = samples[(samples.len() - 1) / 2];
        let p95 = samples[(samples.len() * 95).div_ceil(100) - 1];
        println!("{size},{},{p50:.2},{p95:.2}", samples.len());
    }
    Ok(())
}

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use memory_core::access::{AccessContext, Capabilities};
use memory_service::embeddings::{Embeddings, OpenAiEmbeddingConfig, OpenAiEmbeddings};
use memory_service::service::{Clock, MemoryService, RecallIn, WriteRequest};
use memory_store::port::StorageLike;

use crate::recall_bench::{HashEmbeddings, Timings, open_service, pct};
use crate::workload::{self, Spec};

pub struct Opts {
    pub embed: Option<(String, String)>,
    pub memories: usize,
    pub recalls: usize,
    pub writes: usize,
    pub graphs: usize,
}

const NS: &str = "default";

fn spec(memories: usize) -> Spec {
    Spec {
        seed: 20_261_107,
        memories,
        namespaces: 1,
        queries: 200,
    }
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn row(name: &str, xs: &[f64]) -> String {
    let mut v = xs.to_vec();
    v.sort_by(f64::total_cmp);
    format!(
        "{name:<14} n={:<5} p50={:>9.1} p95={:>9.1} max={:>9.1}\n",
        v.len(),
        pct(&v, 50.0),
        pct(&v, 95.0),
        v.last().copied().unwrap_or(0.0)
    )
}

fn rss_mib() -> f64 {
    std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<f64>().ok())
        .map_or(0.0, |kib| kib / 1024.0)
}

/// Seeds `storage` with the synthetic graph corpus when it is empty, then times
/// recall (steady and right after a write) and `GET /v1/graph` through the
/// service. Answers the report.
pub async fn run<S: StorageLike + 'static>(
    work: &Path,
    storage: Arc<S>,
    opts: &Opts,
) -> Result<String, String> {
    let mut out = String::new();
    let spec = spec(opts.memories);
    let corpus = workload::corpus(&spec);
    let have = storage
        .read_all_memories(Some(NS))
        .await
        .map_err(|e| e.to_string())?
        .len();
    if have == 0 {
        let t = Instant::now();
        for w in workload::corpus_writes(&corpus, true) {
            storage.write_memory(w).await.map_err(|e| e.to_string())?;
        }
        out.push_str(&format!(
            "seeded {} memories in {:.1}s\n",
            corpus.len(),
            ms(t) / 1000.0
        ));
    } else {
        out.push_str(&format!("store holds {have} memories\n"));
    }
    let prompts: Vec<String> = workload::queries(&spec, &corpus)
        .into_iter()
        .map(|q| q.prompt)
        .collect();
    let embeddings: Arc<dyn Embeddings> = match &opts.embed {
        None => Arc::new(HashEmbeddings::new("qwen3-embedding:0.6b", 1024)?),
        Some((url, model)) => Arc::new(
            OpenAiEmbeddings::new(OpenAiEmbeddingConfig {
                base_url: url.clone(),
                api_key: None,
                model: model.clone(),
                dimensions: Some(1024),
                revision: None,
                batch_size: None,
                timeout_ms: Some(30_000),
                max_retries: Some(0),
                client: None,
                data_dir: None,
            })
            .map_err(|e| e.to_string())?,
        ),
    };
    let svc: MemoryService<S> =
        open_service(work, storage, NS, embeddings, Clock::system()).await?;
    let read = vec![NS.to_owned()];
    let access = AccessContext {
        token_id: "tok-bench",
        read_namespaces: &read,
        write_namespace: NS,
        capabilities: Capabilities::default(),
    };
    let recall = |i: usize| {
        let svc = &svc;
        let access = &access;
        let p = prompts[i % prompts.len()].clone();
        async move {
            let t = Instant::now();
            let r = svc.recall(access, &RecallIn::new(&p)).await;
            r.map(|r| (ms(t), r.stages)).map_err(|e| e.to_string())
        }
    };
    let (cold, stages) = recall(0).await?;
    out.push_str(&format!("cold recall    {cold:.1} ms {stages:?}\n"));
    let mut steady = Timings::default();
    for i in 1..=opts.recalls {
        let (t, stages) = recall(i).await?;
        steady.push(t, &stages);
    }
    out.push_str(&row("recall", &steady.total));
    for k in &steady.order {
        out.push_str(&row(&format!("  {k}"), &steady.stages[k]));
    }
    let mut after = Timings::default();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    for i in 0..opts.writes {
        let w = WriteRequest::new(
            &format!(
                "graph bench write {nonce}-{i}: {}",
                prompts[i % prompts.len()]
            ),
            "fact",
        );
        svc.write(&access, &w).await.map_err(|e| e.to_string())?;
        let (t, stages) = recall(i).await?;
        after.push(t, &stages);
    }
    out.push_str(&row("recall+write", &after.total));
    for k in ["projection", "assembly"] {
        if let Some(xs) = after.stages.get(k) {
            out.push_str(&row(&format!("  {k}"), xs));
        }
    }
    let mut graph = Vec::new();
    let mut nodes = 0;
    for _ in 0..opts.graphs {
        let t = Instant::now();
        let v = svc
            .graph_view(&access, None)
            .await
            .map_err(|e| e.to_string())?;
        graph.push(ms(t));
        nodes = v
            .get("nodes")
            .and_then(|n| n.as_array())
            .map_or(0, |a| a.len());
    }
    out.push_str(&row("graph", &graph));
    let mut past = Vec::new();
    for _ in 0..opts.graphs {
        let t = Instant::now();
        svc.graph_view(&access, Some("2026-01-01T02:00:00.000Z"))
            .await
            .map_err(|e| e.to_string())?;
        past.push(ms(t));
    }
    out.push_str(&row("graph as-of", &past));
    out.push_str(&format!(
        "graph nodes    {nodes}\nrss            {:.0} MiB\n",
        rss_mib()
    ));
    Ok(out)
}

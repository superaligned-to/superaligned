use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use memory_core::access::{AccessContext, Capabilities};
use memory_core::graph::store::GraphStore;
use memory_core::js_json::JsonValue;
use memory_core::namespaces::encode_namespace;
use memory_core::recall::{RecallDeps, RecallRequest, RecallResult, cap_of, recall, seed_width};
use memory_service::config::parse_config;
use memory_service::embeddings::{
    EmbedOpts, EmbeddingError, EmbeddingSpace, Embeddings, make_space,
};
use memory_service::entity_alias::read_alias_table_for_namespaces;
use memory_service::env_compat::Env;
use memory_service::llm::{
    CompletionResult, LlmError, LlmOptions, Transport, TransportFuture, TransportRequest,
    create_llm_client,
};
use memory_service::service::{
    ArmedSearch, Clock, MemoryService, RecallIn, RecallOverrides, ServiceDeps, WriteRequest,
    arm_one, graph_options_of, resolve_agent_settings, snapshot,
};
use memory_store::filesystem::FsStorage;
use memory_store::port::StorageLike;

pub struct HashEmbeddings {
    space: EmbeddingSpace,
}

impl HashEmbeddings {
    pub fn new(model: &str, dims: u32) -> Result<Self, String> {
        let space = make_space(model, f64::from(dims), None).map_err(|e| e.message)?;
        Ok(Self { space })
    }
}

#[must_use]
pub fn hash_vector(text: &str, dims: usize) -> Vec<f64> {
    let mut x: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        x ^= u64::from(b);
        x = x.wrapping_mul(0x0100_0000_01b3);
    }
    (0..dims)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
        })
        .collect()
}

impl Embeddings for HashEmbeddings {
    fn space(&self) -> Result<EmbeddingSpace, EmbeddingError> {
        Ok(self.space.clone())
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        _opts: EmbedOpts,
    ) -> TransportFuture<'a, Result<Vec<Vec<f64>>, EmbeddingError>> {
        let dims = self.space.dimensions as usize;
        Box::pin(async move { Ok(texts.iter().map(|t| hash_vector(t, dims)).collect()) })
    }
}

struct Refuse;

impl Transport for Refuse {
    fn complete<'a>(
        &'a self,
        _req: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        Box::pin(async { Err(LlmError::message("no model in the recall bench")) })
    }
}

#[derive(Clone, Debug)]
pub struct Prompt {
    pub text: String,
    pub overrides: RecallOverrides,
    pub selected: Vec<String>,
}

pub fn read_prompts(path: &Path) -> Result<Vec<Prompt>, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = Vec::new();
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        let entry = crate::json_value(line)?;
        let Some(text) = entry.get("prompt").and_then(JsonValue::as_str) else {
            continue;
        };
        let num = |k: &str| {
            entry
                .get("params")
                .and_then(|p| p.get(k))
                .and_then(JsonValue::as_f64)
        };
        let selected = entry
            .get("selectedIds")
            .and_then(JsonValue::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        out.push(Prompt {
            text: text.to_owned(),
            overrides: RecallOverrides {
                limit: num("limit"),
                budget_tokens: num("budgetTokens"),
                max_hops: num("maxHops"),
                beam_width: num("beamWidth"),
                min_score: num("minScore"),
                hop_decay: num("hopDecay"),
                mmr_lambda: num("mmrLambda"),
                ..RecallOverrides::default()
            },
            selected,
        });
    }
    Ok(out)
}

fn copy_tree(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    for entry in std::fs::read_dir(src).map_err(|e| format!("{}: {e}", src.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let to = dst.join(entry.file_name());
        if entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            copy_tree(&entry.path(), &to)?;
        } else {
            std::fs::copy(entry.path(), &to).map_err(|e| format!("{}: {e}", to.display()))?;
        }
    }
    Ok(())
}

pub fn stage_corpus(corpus: &Path, work: &Path, ns: &str) -> Result<(), String> {
    if work.exists() {
        return Err(format!("{} exists; pass a fresh work dir", work.display()));
    }
    let dir = work.join(encode_namespace(ns));
    copy_tree(&corpus.join("memories"), &dir.join("memories"))?;
    for f in ["vectors.jsonl", "aliases.jsonl"] {
        let src = corpus.join(f);
        if src.exists() {
            std::fs::copy(&src, dir.join(f)).map_err(|e| format!("{f}: {e}"))?;
        }
    }
    Ok(())
}

pub struct Bench {
    pub svc: MemoryService<FsStorage>,
    pub storage: Arc<FsStorage>,
    pub embeddings: Arc<HashEmbeddings>,
    pub token_id: String,
    pub read_namespaces: Vec<String>,
    pub write_namespace: String,
    pub data_dir: PathBuf,
}

pub async fn open_bench(
    work: &Path,
    ns: &str,
    model: &str,
    dims: u32,
    clock: Clock,
) -> Result<Bench, String> {
    let storage = Arc::new(FsStorage::new(work));
    let embeddings = Arc::new(HashEmbeddings::new(model, dims)?);
    let svc = open_service(work, storage.clone(), ns, embeddings.clone(), clock).await?;
    Ok(Bench {
        svc,
        storage,
        embeddings,
        token_id: "tok-bench".to_owned(),
        read_namespaces: vec![ns.to_owned()],
        write_namespace: ns.to_owned(),
        data_dir: work.to_path_buf(),
    })
}

/// The service over `storage` with no model and deterministic hash
/// embeddings, its state kept under `work`.
pub async fn open_service<S: StorageLike + 'static>(
    work: &Path,
    storage: Arc<S>,
    ns: &str,
    embeddings: Arc<HashEmbeddings>,
    clock: Clock,
) -> Result<MemoryService<S>, String> {
    let s = |v: &str| JsonValue::String(v.to_owned());
    let raw = JsonValue::Object(vec![
        ("dataDir".to_owned(), s(&work.to_string_lossy())),
        (
            "tokenStorePath".to_owned(),
            s(&work.join("tokens.json").to_string_lossy()),
        ),
        (
            "namespaces".to_owned(),
            JsonValue::Array(vec![JsonValue::Object(vec![("name".to_owned(), s(ns))])]),
        ),
    ]);
    let cfg = parse_config(&raw, &Env::new(), "/nonexistent-home").map_err(|e| e.to_string())?;
    storage
        .ensure_directories()
        .await
        .map_err(|e| e.to_string())?;
    let client = create_llm_client(LlmOptions {
        transport: Arc::new(Refuse),
        max_in_flight: 1,
        max_queue: 1,
        models: Box::new(|| ("none".to_owned(), "none".to_owned())),
    });
    let mut deps = ServiceDeps::new(cfg, storage, Arc::new(client));
    deps.embeddings = Some(embeddings);
    deps.clock = clock;
    MemoryService::open(deps).await.map_err(|e| e.to_string())
}

impl Bench {
    pub fn access_context(&self) -> AccessContext<'_> {
        AccessContext {
            token_id: &self.token_id,
            read_namespaces: &self.read_namespaces,
            write_namespace: &self.write_namespace,
            capabilities: Capabilities::default(),
        }
    }

    pub fn recall_in(&self, p: &Prompt) -> RecallIn {
        let mut req = RecallIn::new(&p.text);
        req.overrides = p.overrides.clone();
        req
    }

    pub async fn reference(&self, p: &Prompt, now_ms: f64) -> Result<RecallResult, String> {
        let svc = &self.svc;
        let req = self.recall_in(p);
        let eff = svc.settings().read().await;
        let settings = resolve_agent_settings(&eff, &self.token_id, &req.overrides);
        let limit = cap_of(settings.limit as i64);
        let rreq = RecallRequest {
            prompt: p.text.clone(),
            namespace: self.write_namespace.clone(),
            namespaces: Some(self.read_namespaces.clone()),
            as_of_ms: None,
            limit,
            budget_chars: (settings.budget_tokens * 4.0) as i64,
            budget_tokens: settings.budget_tokens as i64,
            trace: true,
            bind: false,
            count_access: None,
            include_derived: false,
        };
        let snap = snapshot(&*self.storage, &self.read_namespaces)
            .await
            .map_err(|e| e.to_string())?;
        let aliases = read_alias_table_for_namespaces(&self.data_dir, &self.read_namespaces)
            .await
            .map_err(|e| e.to_string())?;
        let emb: &dyn Embeddings = self.embeddings.as_ref();
        let vectors = arm_one(
            &self.data_dir,
            Some(emb),
            &self.write_namespace,
            Some(&self.read_namespaces),
            &p.text,
            seed_width(limit, settings.budget_tokens as i64),
            None,
        )
        .await;
        let mut search = ArmedSearch::new(&snap, vectors);
        let mut store = GraphStore::new(&snap, Some(aliases.clone()));
        let view = store.view(&self.read_namespaces);
        let deps = RecallDeps {
            source: &snap,
            search: &mut search,
            mmr_lambda: settings.mmr_lambda,
            now_ms,
            graph: Some(&view),
            graph_options: Some(graph_options_of(&settings, req.overrides.max_nodes)),
            profile: None,
            aliases: Some(&aliases),
        };
        recall(deps, &rreq).map_err(|e| e.message)
    }
}

#[must_use]
pub fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[idx.clamp(1, sorted.len()) - 1]
}

#[derive(Default)]
pub struct Timings {
    pub total: Vec<f64>,
    pub stages: BTreeMap<&'static str, Vec<f64>>,
    pub order: Vec<&'static str>,
}

impl Timings {
    pub fn push(&mut self, total: f64, stages: &[(&'static str, f64)]) {
        self.total.push(total);
        for (k, v) in stages {
            if !self.order.contains(k) {
                self.order.push(k);
            }
            self.stages.entry(k).or_default().push(*v);
        }
    }

    #[must_use]
    pub fn render(&self) -> String {
        let row = |name: &str, xs: &[f64]| {
            let mut v = xs.to_vec();
            v.sort_by(f64::total_cmp);
            let mean = v.iter().sum::<f64>() / v.len().max(1) as f64;
            format!(
                "{name:<10} {:>10.1} {:>10.1} {:>10.1} {:>10.1}\n",
                pct(&v, 50.0),
                pct(&v, 95.0),
                v.last().copied().unwrap_or(0.0),
                mean
            )
        };
        let mut out = format!(
            "{:<10} {:>10} {:>10} {:>10} {:>10}\n",
            "stage(ms)", "p50", "p95", "max", "mean"
        );
        out.push_str(&row("total", &self.total));
        for k in &self.order {
            out.push_str(&row(k, &self.stages[k]));
        }
        out
    }
}

pub struct Run {
    pub timings: Timings,
    pub over: usize,
    pub results: Vec<(usize, RecallResult)>,
}

pub async fn replay(
    bench: &Bench,
    prompts: &[Prompt],
    warmup: usize,
    limit_ms: f64,
    write_every: usize,
) -> Result<Run, String> {
    let mut run = Run {
        timings: Timings::default(),
        over: 0,
        results: Vec::new(),
    };
    for (i, p) in prompts.iter().enumerate() {
        let access = bench.access_context();
        if write_every > 0 && i > 0 && i % write_every == 0 {
            let w = WriteRequest::new(&format!("recall bench write {i}: {}", p.text), "fact");
            bench
                .svc
                .write(&access, &w)
                .await
                .map_err(|e| format!("write {i}: {e}"))?;
        }
        let req = bench.recall_in(p);
        let t = Instant::now();
        let out = bench
            .svc
            .recall(&access, &req)
            .await
            .map_err(|e| format!("prompt {i}: {e}"))?;
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        if i < warmup {
            continue;
        }
        if ms > limit_ms {
            run.over += 1;
        }
        run.timings.push(ms, &out.stages);
        run.results.push((i, out.result));
    }
    Ok(run)
}

#[must_use]
pub fn dump_line(i: usize, res: &RecallResult) -> String {
    let ranked = res
        .trace
        .as_ref()
        .map(|t| {
            t.ranked
                .iter()
                .map(|r| {
                    JsonValue::Array(vec![
                        JsonValue::from(r.id.clone()),
                        JsonValue::Number(r.score),
                    ])
                })
                .collect()
        })
        .unwrap_or_default();
    JsonValue::Object(vec![
        ("i".to_owned(), JsonValue::from(i as u64)),
        (
            "ids".to_owned(),
            JsonValue::Array(ids_of(res).into_iter().map(JsonValue::from).collect()),
        ),
        ("ranked".to_owned(), JsonValue::Array(ranked)),
        ("context".to_owned(), JsonValue::from(res.context.clone())),
    ])
    .to_json_string()
}

#[must_use]
pub fn ids_of(res: &RecallResult) -> Vec<String> {
    res.included_memories.iter().map(|m| m.id.clone()).collect()
}

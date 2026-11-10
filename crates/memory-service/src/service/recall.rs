use std::collections::{BTreeSet, HashMap};

use memory_core::access::AccessContext;
use memory_core::js_json::JsonValue;
use memory_core::recall::{
    RecallDeps, RecallRequest, RecallResult, Surface, TurnSeeds, abstain_below, assembly_sourced,
    cap_of, gated, seed_stage, seed_width,
};
use memory_core::recall_sections::estimate_tokens;
use memory_core::search::port::SearchHit;
use memory_core::source::{MapSource, MemorySource};
use memory_core::temporal::{iso_instant, parse_as_of_timestamp};

use memory_core::types::MemoryFile;
use memory_store::port::StorageLike;

use crate::decide::rerank;
use crate::decide::select::DecisionConfig;
use crate::fault::Fault;
use crate::recall_journal::{
    RecallInput, RecallParams, RecordedRerank, RecordedWalk, RerankProb, recall_entry,
};

use super::agent::{RecallOverrides, ResolvedSettings, graph_options_of, resolve_agent_settings};
use super::policy::vocabulary_for;
use super::recall_json::recall_json;
use super::settings::Eff;

use super::recorder::Served;
use super::vectors::{ArmedSearch, EXCEEDED, arm_one, arm_with_turns};
use super::{MemoryService, MsFn, require_text};

pub type Stages = Vec<(&'static str, f64)>;

struct Laps {
    mono: MsFn,
    at: f64,
    stages: Stages,
}

impl Laps {
    fn new(mono: &MsFn) -> Self {
        Self {
            mono: mono.clone(),
            at: mono(),
            stages: Vec::new(),
        }
    }

    fn lap(&mut self, name: &'static str) {
        let now = (self.mono)();
        self.stages.push((name, now - self.at));
        self.at = now;
    }

    fn overlapped(&mut self, parts: &[(&'static str, f64)]) {
        self.stages.extend_from_slice(parts);
        self.at = (self.mono)();
    }
}

#[derive(Clone, Debug)]
pub struct RecallIn {
    pub prompt: Option<JsonValue>,
    pub session_key: Option<JsonValue>,
    /// Soft budget for setup and query embedding, in integer milliseconds.
    /// Kept raw so explicit nulls and invalid types cannot bypass validation.
    pub semantic_budget_ms: Option<JsonValue>,

    pub overrides: RecallOverrides,
    pub as_of: Option<String>,
    pub surface: Option<Surface>,
    /// Return each packed memory's id and content with the result.
    pub with_memories: bool,
    /// The caller's repository or directory; its memories rank first on a tie.
    pub workspace: Option<String>,
}

impl RecallIn {
    #[must_use]
    pub fn new(prompt: &str) -> Self {
        Self {
            prompt: Some(JsonValue::String(prompt.to_owned())),
            session_key: None,
            semantic_budget_ms: None,

            overrides: RecallOverrides::default(),
            as_of: None,
            surface: None,
            with_memories: false,
            workspace: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct RecallOut {
    pub result: RecallResult,
    pub settings: ResolvedSettings,
    pub trace: bool,
    pub stages: Stages,
    /// The packed memories as `(id, content)`, in packed order, when asked.
    pub memories: Option<Vec<(String, String)>>,
    /// The best vector similarity and the floor, when a prompt-time recall
    /// found nothing close enough and returned no context.
    pub abstained: Option<(f64, f64)>,
}

impl RecallOut {
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        let mut out = recall_json(&self.result, &self.settings, self.trace);
        if let (Some(list), JsonValue::Object(fields)) = (&self.memories, &mut out) {
            let items = list
                .iter()
                .map(|(id, content)| {
                    JsonValue::Object(vec![
                        ("id".to_owned(), JsonValue::String(id.clone())),
                        ("content".to_owned(), JsonValue::String(content.clone())),
                    ])
                })
                .collect();
            fields.push(("memories".to_owned(), JsonValue::Array(items)));
        }
        if let (Some((similarity, floor)), JsonValue::Object(fields)) = (self.abstained, &mut out) {
            fields.push((
                "abstained".to_owned(),
                JsonValue::Object(vec![
                    ("similarity".to_owned(), JsonValue::Number(similarity)),
                    ("floor".to_owned(), JsonValue::Number(floor)),
                ]),
            ));
        }
        out
    }
}

impl<S: StorageLike + 'static> MemoryService<S> {
    async fn rerank_pass(
        &self,
        req: &RecallIn,
        context: &AccessContext<'_>,
        prompt: &str,
        eff: &Eff,
        base: &RecallResult,
        snap: &MapSource,
    ) -> Option<(Option<BTreeSet<String>>, RecordedRerank)> {
        let (cfg, recent) = self.rerank.as_ref()?;
        let model = self.decision.as_ref()?;
        if !matches!(req.surface, Some(Surface::Hook | Surface::Aclp)) || gated(prompt) {
            return None;
        }
        let earlier = req
            .session_key
            .as_ref()
            .and_then(JsonValue::as_str)
            .map(|k| recent.take(&format!("{}\0{k}", context.token_id), prompt))
            .unwrap_or_default();
        let ranked = &base.trace.as_ref()?.ranked;
        if ranked.len() <= cfg.floor {
            return None;
        }
        let cap = match model.caps().max_questions {
            0 => rerank::TOP_K,
            n => n.min(rerank::TOP_K),
        };
        let files: Vec<MemoryFile> = ranked
            .iter()
            .take(cap)
            .filter_map(|s| snap.get_memory_by_id(&s.id))
            .collect();
        let ids: Vec<String> = files
            .iter()
            .map(|f| f.frontmatter.id().unwrap_or_default().to_owned())
            .collect();
        let refs: Vec<&MemoryFile> = files.iter().collect();
        let fragment = vocabulary_for(&self.cfg, context.write_namespace)
            .ok()
            .and_then(|v| v.instructions.rerank);
        let dreq = rerank::request_with(
            prompt,
            &earlier,
            &refs,
            prompt,
            cfg.deadline_ms,
            fragment.as_deref(),
        );
        let (res, latency_ms) = rerank::judge(model.as_ref(), &dreq, cfg.deadline_ms).await;
        let provider = DecisionConfig::from_entries(&eff.0)
            .provider
            .as_str()
            .to_owned();
        Some(match res {
            Ok(d) => {
                let ps = rerank::probs(&d);
                let mut keep = rerank::keep(&ids, &ps, cfg.floor);
                keep.extend(ranked.iter().skip(cap).map(|s| s.id.clone()));
                let rec = RecordedRerank {
                    provider,
                    model: Some(d.model),
                    latency_ms,
                    outcome: "applied".to_owned(),
                    error: None,
                    probs: ids
                        .iter()
                        .zip(ps)
                        .map(|(id, p)| RerankProb { id: id.clone(), p })
                        .collect(),
                    kept: keep.len(),
                };
                (Some(keep), rec)
            }
            Err(err) => (
                None,
                RecordedRerank {
                    provider,
                    model: None,
                    latency_ms,
                    outcome: rerank::outcome(&err).to_owned(),
                    error: Some(err.to_string()),
                    probs: Vec::new(),
                    kept: ids.len(),
                },
            ),
        })
    }

    pub async fn recall(
        &self,
        context: &AccessContext<'_>,
        req: &RecallIn,
    ) -> Result<RecallOut, Fault> {
        let entered = tokio::time::Instant::now();
        let semantic_deadline = match req.semantic_budget_ms.as_ref() {
            None => None,
            Some(JsonValue::Number(ms))
                if ms.is_finite() && ms.fract() == 0.0 && (1.0..=30_000.0).contains(ms) =>
            {
                Some(entered + std::time::Duration::from_millis(*ms as u64))
            }
            Some(_) => {
                return Err(Fault::bad_request(
                    "semanticBudgetMs must be an integer from 1 to 30000",
                ));
            }
        };
        let missing = JsonValue::Null;
        require_text("prompt", req.prompt.as_ref().unwrap_or(&missing))?;
        if let Some(key) = &req.session_key {
            require_text("sessionKey", key)?;
        }
        let prompt = req
            .prompt
            .as_ref()
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_owned();
        let mut laps = Laps::new(&self.clock.mono_ms);
        let eff = self.settings.read().await;
        let settings = resolve_agent_settings(&eff, context.token_id, &req.overrides);
        let started = (self.clock.mono_ms)();
        let as_of_ms = match &req.as_of {
            None => None,
            Some(raw) => {
                Some(parse_as_of_timestamp(Some(raw)).map_err(|e| Fault::range(e.message()))?)
            }
        };
        let limit = cap_of(settings.limit as i64);
        let rreq = RecallRequest {
            prompt: prompt.clone(),
            namespace: context.write_namespace.to_owned(),
            namespaces: Some(context.read_namespaces.to_vec()),
            as_of_ms,
            limit,
            budget_chars: (settings.budget_tokens * 4.0) as i64,
            budget_tokens: settings.budget_tokens as i64,
            trace: true,
            bind: req.overrides.bind,
            count_access: None,
            include_derived: req.overrides.include_derived,
            workspace: req.workspace.clone(),
        };
        laps.lap("context");
        let width = seed_width(limit, settings.budget_tokens as i64);
        let include_source = req
            .overrides
            .include_source
            .unwrap_or_else(|| eff.flag("recall_include_source"));
        let turn_idx = if include_source {
            self.turn_index(context.read_namespaces).await
        } else {
            None
        };
        let with_turns = turn_idx.is_some();
        let embed = {
            let warming = self.embeddings.is_some() && self.is_warming();
            let (dir, emb, mono) = (
                self.data_dir.clone(),
                self.embeddings.clone(),
                self.clock.mono_ms.clone(),
            );
            let (write, read, text) = (
                context.write_namespace.to_owned(),
                context.read_namespaces.to_vec(),
                prompt.clone(),
            );
            tokio::spawn(crate::costs::carried(async move {
                let at = mono();
                if let (false, true, Some(emb)) = (warming, with_turns, emb.as_deref()) {
                    let (vectors, turns) =
                        arm_with_turns(&dir, emb, &write, &read, &text, width, semantic_deadline)
                            .await;
                    return (vectors, turns.ok(), mono() - at);
                }
                let vectors = if warming {
                    HashMap::from([(text, Err(super::warm::WARMING.to_owned()))])
                } else {
                    arm_one(
                        &dir,
                        emb.as_deref(),
                        &write,
                        Some(&read),
                        &text,
                        width,
                        semantic_deadline,
                    )
                    .await
                };
                (vectors, None, mono() - at)
            }))
        };
        let at = (self.clock.mono_ms)();
        let proj = self
            .projections
            .get(
                &*self.storage,
                &self.data_dir,
                context.read_namespaces,
                self.graph,
            )
            .await?;
        let late = semantic_deadline.is_some_and(|d| tokio::time::Instant::now() >= d);
        let lexical = proj.bm25.search(&prompt, width);
        let prep_ms = (self.clock.mono_ms)() - at;
        let (mut vectors, turn_vectors, embed_ms) = embed.await.unwrap_or_else(|e| {
            let failed = format!("query embedding failed: {e}");
            (HashMap::from([(prompt.clone(), Err(failed))]), None, 0.0)
        });
        let warming = matches!(vectors.get(&prompt), Some(Err(e)) if e == super::warm::WARMING);
        if late && self.embeddings.is_some() && !warming {
            vectors = HashMap::from([(prompt.clone(), Err(EXCEEDED.to_owned()))]);
        }
        laps.overlapped(&[("projection", prep_ms), ("vectors", embed_ms)]);
        let now_ms = (self.clock.wall_ms)();
        let turn_seeds = turn_idx.as_ref().map(|idx| TurnSeeds {
            turns: &idx.turns,
            lexical: idx
                .bm25
                .search(&prompt, width)
                .into_iter()
                .map(|(id, score)| SearchHit { id, score })
                .collect(),
            vector: turn_vectors.unwrap_or_default(),
        });
        let (result, seeded) = {
            let mut search = ArmedSearch::new(&proj.snap, vectors)
                .primed(proj.key.clone(), proj.bm25.clone())
                .with_lexical(&proj.key, &prompt, width, lexical);
            let mut deps = RecallDeps {
                source: &proj.snap,
                search: &mut search,
                mmr_lambda: settings.mmr_lambda,
                now_ms,
                graph: proj.graph(),
                graph_options: Some(graph_options_of(&settings, req.overrides.max_nodes)),
                profile: None,
                aliases: Some(&proj.aliases),
            };
            let seeded = seed_stage(&mut deps, &rreq).map_err(|e| Fault::internal(e.message))?;
            laps.lap("seed");
            let r = assembly_sourced(&deps, &rreq, &seeded, None, turn_seeds.as_ref())
                .map_err(|e| Fault::internal(e.message))?;
            (r, seeded)
        };
        laps.lap("assembly");
        let mut result = result;
        let abstained = matches!(req.surface, Some(Surface::Hook | Surface::Aclp))
            .then(|| eff.num("recall_prompt_min_similarity"))
            .and_then(|floor| {
                let best = abstain_below(result.trace.as_ref()?, floor)?;
                Some((best, floor))
            });
        if abstained.is_some() {
            result.context.clear();
            result.included_memories.clear();
            result.truncated = false;
        }
        let rerank = if abstained.is_some() {
            None
        } else {
            self.rerank_pass(req, context, &prompt, &eff, &result, &proj.snap)
                .await
        };
        let result = match &rerank {
            Some((Some(keep), _)) => {
                let mut search = ArmedSearch::new(&proj.snap, HashMap::new());
                let deps = RecallDeps {
                    source: &proj.snap,
                    search: &mut search,
                    mmr_lambda: settings.mmr_lambda,
                    now_ms,
                    graph: proj.graph(),
                    graph_options: Some(graph_options_of(&settings, req.overrides.max_nodes)),
                    profile: None,
                    aliases: Some(&proj.aliases),
                };
                assembly_sourced(&deps, &rreq, &seeded, Some(keep), turn_seeds.as_ref())
                    .map_err(|e| Fault::internal(e.message))?
            }
            _ => result,
        };
        if rerank.is_some() {
            laps.lap("rerank");
        }
        let accessed = iso_instant((self.clock.wall_ms)()).unwrap_or_default();
        let accessed_ids: Vec<_> = result
            .included_memories
            .iter()
            .map(|memory| memory.id.clone())
            .collect();
        let session_key = req
            .session_key
            .as_ref()
            .and_then(JsonValue::as_str)
            .map(str::to_owned);
        let latency = ((self.clock.mono_ms)() - started).ceil();
        let policy = self.ingest_policy().await?;
        let trace = result.trace.clone();
        let entry = recall_entry(&RecallInput {
            at: self.now(),
            token_id: context.token_id.to_owned(),
            namespace: context.write_namespace.to_owned(),
            session_key,
            context: Some(result.context.clone()),
            prompt,
            params: RecallParams {
                budget_tokens: settings.budget_tokens,
                limit: settings.limit,
                max_hops: settings.max_hops,
                beam_width: settings.beam_width,
                min_score: settings.min_score,
                hop_decay: settings.hop_decay,
                mmr_lambda: settings.mmr_lambda,
            },
            seeds: trace.as_ref().map(|t| t.merged.clone()).unwrap_or_default(),
            selected_ids: result
                .included_memories
                .iter()
                .map(|m| m.id.clone())
                .collect(),
            walk: Some(
                trace
                    .as_ref()
                    .map(|t| {
                        t.walk
                            .iter()
                            .map(|w| RecordedWalk {
                                id: w.id.clone(),
                                score: w.score,
                                hops: w.hops as f64,
                                from: w.from.clone(),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            ),
            ranked: trace
                .as_ref()
                .map(|t| t.ranked.iter().map(|r| (r.id.clone(), r.score)).collect())
                .unwrap_or_default(),
            packed_tokens: estimate_tokens(&result.context) as f64,
            truncated: result.truncated,
            latency_ms: latency,
            never_store: policy.never_store,
            rerank: rerank.map(|(_, r)| r),
        });
        self.recorder.record(Served {
            ids: accessed_ids,
            at: accessed,
            entry,
        });
        laps.lap("journal");
        let memories = req.with_memories.then(|| {
            result
                .included_memories
                .iter()
                .filter_map(|m| {
                    let file = proj.snap.get_memory_by_id(&m.id)?;
                    Some((m.id.clone(), file.content))
                })
                .collect()
        });
        Ok(RecallOut {
            result,
            settings,
            trace: req.overrides.trace,
            stages: laps.stages,
            memories,
            abstained,
        })
    }
}

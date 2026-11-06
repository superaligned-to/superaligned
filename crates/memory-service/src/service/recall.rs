use std::collections::{BTreeSet, HashMap};

use memory_core::access::AccessContext;
use memory_core::js_json::JsonValue;
use memory_core::recall::{
    JanitorNotice, RecallDeps, RecallRequest, RecallResult, Surface, assembly_kept, assembly_stage,
    gated, seed_stage, seed_width,
};
use memory_core::recall_sections::estimate_tokens;
use memory_core::source::{MapSource, MemorySource};
use memory_core::temporal::{iso_instant, parse_as_of_timestamp};

use memory_core::types::MemoryFile;
use memory_store::port::StorageLike;

use crate::decide::rerank;
use crate::decide::select::DecisionConfig;
use crate::fault::Fault;
use crate::janitor::ledger::read_ledger;
use crate::recall_journal::{
    RecallInput, RecallParams, RecordedRerank, RecordedWalk, RerankProb, append_recall_entry,
    recall_entry,
};

use super::agent::{RecallOverrides, ResolvedSettings, graph_options_of, resolve_agent_settings};
use super::recall_json::recall_json;
use super::settings::Eff;

use super::vectors::{ArmedSearch, arm_one};
use super::{MemoryService, MsFn, require_text};

const NOTICE_WINDOW_MS: f64 = 86_400_000.0;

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
        }
    }
}

#[derive(Clone, Debug)]
pub struct RecallOut {
    pub result: RecallResult,
    pub janitor: Option<JanitorNotice>,
    pub settings: ResolvedSettings,
    pub trace: bool,
    pub stages: Stages,
}

impl RecallOut {
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        recall_json(
            &self.result,
            self.janitor.as_ref(),
            &self.settings,
            self.trace,
        )
    }
}

async fn recent_janitor_notice(
    data_dir: &std::path::Path,
    namespace: &str,
    now_ms: f64,
) -> Option<JanitorNotice> {
    let entries = read_ledger(data_dir, 20, None).await.ok()?;
    for entry in entries {
        if entry.namespace != namespace || !entry.applied {
            continue;
        }
        if entry.governance_actions == 0 && entry.entity_merges == 0 {
            continue;
        }
        let at = memory_core::temporal::parse_instant(&entry.at);
        match at {
            Some(at) if at.is_finite() && now_ms - at <= NOTICE_WINDOW_MS => {
                return Some(JanitorNotice {
                    at: entry.at,
                    run_id: entry.run_id,
                    archived: entry.governance_actions.max(0) as u64,
                    entity_merges: entry.entity_merges.max(0) as u64,
                });
            }
            _ => return None,
        }
    }
    None
}

impl<S: StorageLike + 'static> MemoryService<S> {
    async fn rerank_pass(
        &self,
        req: &RecallIn,
        token: &str,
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
            .map(|k| recent.take(&format!("{token}\0{k}"), prompt))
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
        let dreq = rerank::request(prompt, &earlier, &refs, prompt, cfg.deadline_ms);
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
        let limit = settings.limit as i64;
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
        };
        laps.lap("context");
        let proj = self
            .projections
            .get(
                &*self.storage,
                &self.data_dir,
                context.read_namespaces,
                self.graph,
            )
            .await?;
        laps.lap("projection");
        let vectors = arm_one(
            &self.data_dir,
            self.embeddings.as_deref(),
            context.write_namespace,
            Some(context.read_namespaces),
            &prompt,
            seed_width(limit),
            semantic_deadline,
        )
        .await;
        laps.lap("vectors");
        let now_ms = (self.clock.wall_ms)();
        let (result, seeded) = {
            let mut search =
                ArmedSearch::new(&proj.snap, vectors).primed(proj.key.clone(), proj.bm25.clone());
            let mut deps = RecallDeps {
                source: &proj.snap,
                search: &mut search,
                mmr_lambda: settings.mmr_lambda,
                now_ms,
                graph: proj.graph.as_ref(),
                graph_options: Some(graph_options_of(&settings, req.overrides.max_nodes)),
                profile: None,
                aliases: Some(&proj.aliases),
            };
            let seeded = seed_stage(&mut deps, &rreq).map_err(|e| Fault::internal(e.message))?;
            laps.lap("seed");
            let r =
                assembly_stage(&deps, &rreq, &seeded).map_err(|e| Fault::internal(e.message))?;
            (r, seeded)
        };
        laps.lap("assembly");
        let rerank = self
            .rerank_pass(req, context.token_id, &prompt, &eff, &result, &proj.snap)
            .await;
        let result = match &rerank {
            Some((Some(keep), _)) => {
                let mut search = ArmedSearch::new(&proj.snap, HashMap::new());
                let deps = RecallDeps {
                    source: &proj.snap,
                    search: &mut search,
                    mmr_lambda: settings.mmr_lambda,
                    now_ms,
                    graph: proj.graph.as_ref(),
                    graph_options: Some(graph_options_of(&settings, req.overrides.max_nodes)),
                    profile: None,
                    aliases: Some(&proj.aliases),
                };
                assembly_kept(&deps, &rreq, &seeded, Some(keep))
                    .map_err(|e| Fault::internal(e.message))?
            }
            _ => result,
        };
        if rerank.is_some() {
            laps.lap("rerank");
        }
        let janitor = recent_janitor_notice(
            &self.data_dir,
            context.write_namespace,
            (self.clock.wall_ms)(),
        )
        .await;
        laps.lap("janitor");
        let accessed = iso_instant((self.clock.wall_ms)()).unwrap_or_default();
        let accessed_ids: Vec<_> = result
            .included_memories
            .iter()
            .map(|memory| memory.id.clone())
            .collect();
        if let Err(err) = self
            .storage
            .record_access_many(&accessed_ids, &accessed)
            .await
        {
            eprintln!("memory: could not record recall access error={err}");
        }
        laps.lap("access");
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
        append_recall_entry(&self.data_dir, &entry).await;
        laps.lap("journal");
        Ok(RecallOut {
            result,
            janitor,
            settings,
            trace: req.overrides.trace,
            stages: laps.stages,
        })
    }
}

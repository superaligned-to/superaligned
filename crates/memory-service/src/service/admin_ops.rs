use std::path::Path;
use std::sync::Arc;

use memory_core::access::AccessContext;
use memory_core::graph::store::GraphStore;
use memory_core::js_json::JsonValue;
use memory_core::js_text::js_trim;
use memory_core::recall::{RecallDeps, seed_width};
use memory_store::port::StorageLike;

use crate::admin::eff::{n, obj, s};
use crate::admin::probe_jobs::{ProbeJobStart, SweepFn, SweepScore, SweepSummary};
use crate::admin::probe_set::load_probe_set;
use crate::embeddings::Embeddings;
use crate::entity_alias::read_alias_table_for_namespaces;
use crate::fault::{Fault, ServiceCode};
use crate::ingest_journal::{
    JournalEntry, PersistInput, RefusedInput, persist_entry, read_journal,
};
use crate::overview::build_overview;
use crate::persist::{PersistDeps, PersistJournalRecord, PersistRequest, persist_facts};
use crate::sanitize::screen_content;
use crate::sweep::{Combination, SweepRequest, assemble_one, seed_widest};

use super::MemoryService;
use super::agent::{RecallOverrides, graph_options_of, resolve_agent_settings};
use super::settings::SharedSettings;
use super::vectors::{ArmedSearch, arm_one, read_set_vectors, snapshot};

fn num_of(v: &JsonValue, key: &str) -> Option<f64> {
    v.get(key).and_then(JsonValue::as_f64)
}

fn overrides_of(c: &JsonValue) -> RecallOverrides {
    RecallOverrides {
        limit: num_of(c, "limit"),
        budget_tokens: num_of(c, "budgetTokens"),
        max_hops: num_of(c, "maxHops"),
        beam_width: num_of(c, "beamWidth"),
        max_nodes: num_of(c, "maxNodes"),
        min_score: num_of(c, "minScore"),
        hop_decay: num_of(c, "hopDecay"),
        mmr_lambda: num_of(c, "mmrLambda"),
        ..RecallOverrides::default()
    }
}

fn ser<T: serde::Serialize>(v: &T) -> JsonValue {
    serde_json::to_string(v)
        .ok()
        .and_then(|t| JsonValue::from_json_str(&t).ok())
        .unwrap_or(JsonValue::Null)
}

pub(crate) struct SweepEnv<S: StorageLike + 'static> {
    pub storage: Arc<S>,
    pub data_dir: std::path::PathBuf,
    pub embeddings: Option<Arc<dyn Embeddings>>,
    pub graph: bool,
    pub settings: Arc<SharedSettings>,
    pub wall_ms: super::MsFn,
}

async fn sweep_json<S: StorageLike + 'static>(
    env: &SweepEnv<S>,
    access: &AccessContext<'_>,
    prompt: &str,
    ns: &str,
    combos: &JsonValue,
) -> Result<JsonValue, Fault> {
    let list = combos.as_array().unwrap_or(&[]);
    if list.is_empty() {
        return Err(Fault::bad_request("combinations must not be empty"));
    }
    let eff = env.settings.read().await;
    let base = resolve_agent_settings(&eff, access.token_id, &RecallOverrides::default());
    let empty = JsonValue::Object(Vec::new());
    let combinations: Vec<Combination> = list
        .iter()
        .enumerate()
        .map(|(i, raw)| {
            let c = if matches!(raw, JsonValue::Object(_)) {
                raw
            } else {
                &empty
            };
            let r = resolve_agent_settings(&eff, access.token_id, &overrides_of(c));
            Combination {
                id: match c.get("id") {
                    Some(JsonValue::String(id)) => id.clone(),
                    _ => format!("c{i}"),
                },
                limit: r.limit as i64,
                budget_tokens: r.budget_tokens as i64,
                graph_options: graph_options_of(&r, num_of(c, "maxNodes")),
                mmr_lambda: r.mmr_lambda,
            }
        })
        .collect();
    let widest = combinations.iter().map(|c| c.limit).max().unwrap_or(0);
    let read = access.read_namespaces.to_vec();
    let snap = snapshot(&*env.storage, &read).await?;
    let aliases = read_alias_table_for_namespaces(&env.data_dir, &read).await?;
    let vectors = arm_one(
        &env.data_dir,
        env.embeddings.as_deref(),
        ns,
        Some(&read),
        prompt,
        seed_width(widest),
        None,
    )
    .await;
    let sweep_req = SweepRequest {
        prompt: prompt.to_owned(),
        namespace: ns.to_owned(),
        as_of_ms: None,
    };
    let outcome = {
        let mut search = ArmedSearch::new(&snap, vectors);
        let mut store = GraphStore::new(&snap, Some(aliases.clone()));
        let view = if env.graph {
            Some(store.view(&read))
        } else {
            None
        };
        let mut deps = RecallDeps {
            source: &snap,
            search: &mut search,
            mmr_lambda: base.mmr_lambda,
            now_ms: (env.wall_ms)(),
            graph: view.as_ref(),
            graph_options: Some(graph_options_of(&base, None)),
            profile: None,
            aliases: Some(&aliases),
        };
        seed_widest(&mut deps, &sweep_req, widest).map_err(|e| Fault::internal(e.message))?
    };
    let mut results: Vec<crate::sweep::CombinationResult> = Vec::with_capacity(combinations.len());
    for combo in &combinations {
        let fresh = snapshot(&*env.storage, &read).await?;
        let one = {
            let mut search = ArmedSearch::new(&fresh, std::collections::HashMap::new());
            let mut store = GraphStore::new(&fresh, Some(aliases.clone()));
            let view = if env.graph {
                Some(store.view(&read))
            } else {
                None
            };
            let mut deps = RecallDeps {
                source: &fresh,
                search: &mut search,
                mmr_lambda: base.mmr_lambda,
                now_ms: (env.wall_ms)(),
                graph: view.as_ref(),
                graph_options: Some(graph_options_of(&base, None)),
                profile: None,
                aliases: Some(&aliases),
            };
            assemble_one(&mut deps, &sweep_req, combo, &outcome)
                .map_err(|e| Fault::internal(e.message))?
        };
        let accessed = memory_core::temporal::iso_instant((env.wall_ms)()).unwrap_or_default();
        for included in &one.result.included_memories {
            let _ = env.storage.record_access(&included.id, &accessed).await;
        }
        results.push(one);
    }
    let report = crate::sweep::SweepReport {
        searches: 1,
        influence: crate::sweep::influence_report(&results),
        combinations: results,
    };
    let winner =
        report
            .combinations
            .iter()
            .fold(
                None::<&crate::sweep::CombinationResult>,
                |best, c| match best {
                    Some(b)
                        if b.result.included_memories.len() >= c.result.included_memories.len() =>
                    {
                        Some(b)
                    }
                    _ => Some(c),
                },
            );
    let influence: Vec<JsonValue> = report
        .influence
        .iter()
        .map(|i| {
            obj(vec![
                ("knob", s(i.knob.clone())),
                ("influential", JsonValue::Bool(i.influential)),
                ("comparisons", n(i.comparisons as f64)),
                ("detail", s(i.detail.clone())),
            ])
        })
        .collect();
    let rows: Vec<JsonValue> = report
        .combinations
        .iter()
        .map(|c| {
            let g = &c.combination.graph_options;
            obj(vec![
                ("id", s(c.id.clone())),
                (
                    "combination",
                    obj(vec![
                        ("id", s(c.combination.id.clone())),
                        ("limit", n(c.combination.limit as f64)),
                        ("budgetTokens", n(c.combination.budget_tokens as f64)),
                        ("mmrLambda", n(c.combination.mmr_lambda)),
                        (
                            "graphOptions",
                            obj(vec![
                                ("maxHops", n(g.max_hops as f64)),
                                ("beamWidth", n(g.beam_width as f64)),
                                ("minScore", n(g.min_score)),
                                ("hopDecay", n(g.hop_decay)),
                                ("maxNodes", n(g.max_nodes as f64)),
                            ]),
                        ),
                    ]),
                ),
                ("bind", c.result.bind.as_ref().map_or(JsonValue::Null, ser)),
                ("selectedCount", n(c.result.included_memories.len() as f64)),
                ("truncated", JsonValue::Bool(c.result.truncated)),
                ("clamped", JsonValue::Bool(c.clamped)),
            ])
        })
        .collect();
    let mut out = vec![
        ("mode", s("sweep")),
        ("searches", n(report.searches as f64)),
        ("influence", JsonValue::Array(influence)),
        ("combinations", JsonValue::Array(rows)),
    ];
    if let Some(w) = winner {
        out.push((
            "winner",
            obj(vec![
                ("id", s(w.id.clone())),
                (
                    "selected",
                    JsonValue::Array(
                        w.result
                            .included_memories
                            .iter()
                            .map(|m| s(m.id.clone()))
                            .collect(),
                    ),
                ),
            ]),
        ));
    }
    Ok(obj(out))
}

fn summary_of(report: &JsonValue) -> SweepSummary {
    let rows = report
        .get("combinations")
        .and_then(JsonValue::as_array)
        .unwrap_or(&[]);
    SweepSummary {
        combinations: rows
            .iter()
            .map(|c| SweepScore {
                id: c
                    .get("id")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                selected: c
                    .get("selectedCount")
                    .and_then(JsonValue::as_f64)
                    .unwrap_or(0.0) as usize,
            })
            .collect(),
        winner: report
            .get("winner")
            .and_then(|w| w.get("id"))
            .and_then(JsonValue::as_str)
            .map(str::to_owned),
    }
}

fn is_refused(e: &JournalEntry) -> bool {
    e.stage == "persist"
        && !e.is_stage_error()
        && e.verdict() != Some("written")
        && e.verdict() != Some("kept_by_operator")
}

async fn find_refused(
    data_dir: &Path,
    namespaces: &[String],
    observation_id: &str,
    fact_index: usize,
) -> Result<Option<JournalEntry>, Fault> {
    for ns in namespaces {
        let entries = read_journal(data_dir, ns, usize::MAX).await?;
        let mut refused: Vec<JournalEntry> = entries
            .into_iter()
            .filter(|e| e.observation_id == observation_id && is_refused(e))
            .collect();
        if refused.is_empty() {
            continue;
        }
        refused.reverse();
        return Ok(refused.into_iter().nth(fact_index));
    }
    Ok(None)
}

impl<S: StorageLike + 'static> MemoryService<S> {
    fn sweep_env(&self) -> SweepEnv<S> {
        SweepEnv {
            storage: self.storage.clone(),
            data_dir: self.data_dir.clone(),
            embeddings: self.embeddings.clone(),
            graph: self.graph,
            settings: self.settings.clone(),
            wall_ms: self.clock.wall_ms.clone(),
        }
    }

    pub async fn diagnose_sweep(
        &self,
        access: &AccessContext<'_>,
        prompt: &str,
        combos: &JsonValue,
    ) -> Result<JsonValue, Fault> {
        if !access.capabilities.admin {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "sweep is not authorized",
            ));
        }
        sweep_json(
            &self.sweep_env(),
            access,
            prompt,
            access.write_namespace,
            combos,
        )
        .await
    }

    pub async fn start_probe(
        &self,
        access: &AccessContext<'_>,
        combos: &JsonValue,
    ) -> Result<JsonValue, Fault> {
        if !access.capabilities.admin {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "probe is not authorized",
            ));
        }
        let ns = access.write_namespace.to_owned();
        let set = load_probe_set(self.cfg.probe_set_path.as_deref())
            .map_err(|e| Fault::bad_request(e.to_string()))?;
        if !set.present {
            return Err(Fault::bad_request(
                set.reason.unwrap_or_else(|| "nothing to run".to_owned()),
            ));
        }
        if combos.as_array().is_none_or(<[JsonValue]>::is_empty) {
            return Err(Fault::bad_request("combinations must not be empty"));
        }
        let env = Arc::new(self.sweep_env());
        let combos = combos.clone();
        let target = ns.clone();
        let token_id = access.token_id.to_owned();
        let read = access.read_namespaces.to_vec();
        let capabilities = access.capabilities;
        let sweep: SweepFn = Arc::new(move |prompt: String| {
            let env = env.clone();
            let combos = combos.clone();
            let ns = target.clone();
            let token_id = token_id.clone();
            let read = read.clone();
            Box::pin(async move {
                let diagnostic = AccessContext {
                    token_id: &token_id,
                    read_namespaces: &read,
                    write_namespace: &ns,
                    capabilities,
                };
                sweep_json(&env, &diagnostic, &prompt, &ns, &combos)
                    .await
                    .map(|r| summary_of(&r))
                    .map_err(|e| e.message().to_owned())
            })
        });
        let (id, total) = self.probes.start(ProbeJobStart {
            namespace: ns,
            probes: set.probes,
            sweep,
        });
        Ok(obj(vec![("jobId", s(id)), ("probes", n(total as f64))]))
    }

    pub async fn probe_status(
        &self,
        access: &AccessContext<'_>,
        raw_id: &JsonValue,
    ) -> Result<JsonValue, Fault> {
        let JsonValue::String(id) = raw_id else {
            return Err(Fault::bad_request("jobId must be a string"));
        };
        let missing = || Fault::not_found(format!("no such probe run: {id}"));
        let job = self.probes.get(id).ok_or_else(missing)?;
        let ns = job
            .get("namespace")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        if !access.can_read(ns) {
            return Err(missing());
        }
        Ok(job)
    }

    pub async fn refresh_overview_stats(&self, access: &AccessContext<'_>) -> Result<(), Fault> {
        let now = || self.now();
        let now_ms = crate::parse_instant(&now()).unwrap_or(0.0);
        for ns in access.read_namespaces {
            let mut row = self.storage.read_stats(ns).await?;
            if let Some(row) = row.as_mut() {
                row.advance(now_ms);
            }
            if row.is_none_or(|row| {
                row.needs_rebuild || (row.dated > 0 && row.created_instants.is_empty())
            }) {
                crate::overview_stats::rebuild(&*self.storage, &self.data_dir, ns, now_ms).await?;
            }
            if self.graph {
                let read = std::slice::from_ref(ns);
                let snap = snapshot(&*self.storage, read).await?;
                let aliases = read_alias_table_for_namespaces(&self.data_dir, read).await?;
                let mut store = GraphStore::new(&snap, Some(aliases));
                let view = store.view(read);
                let count = view
                    .adjacency
                    .values()
                    .flat_map(|bucket| bucket.iter().map(memory_core::graph::types::edge_id))
                    .collect::<std::collections::BTreeSet<_>>()
                    .len();
                crate::overview::cache_connections(&self.data_dir, ns, count);
            }
        }
        crate::usage::refresh_usage(&self.data_dir, &now).await;
        Ok(())
    }

    pub async fn overview(&self, access: &AccessContext<'_>) -> Result<JsonValue, Fault> {
        if !access.capabilities.admin {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "overview is not authorized",
            ));
        }
        let eff = self.settings.read().await;
        let ns = access.write_namespace;
        let now = || self.now();
        let out = build_overview(
            &crate::overview::OverviewDeps {
                data_dir: &self.data_dir,
                storage: &*self.storage,
                agents: Vec::new(),
                usage: Default::default(),
                silence_hours: eff.num("agentSilenceHours"),
                now: &now,
                graph: None,
            },
            ns,
        )
        .await?;
        Ok(ser(&out))
    }

    pub async fn keep_refused(
        &self,
        access: &AccessContext<'_>,
        body: &JsonValue,
    ) -> Result<JsonValue, Fault> {
        if !access.capabilities.admin {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "ingest-journal.keep is not authorized",
            ));
        }
        let policy = self.ingest_policy().await?;
        let observation_id = match body.get("observationId") {
            Some(JsonValue::String(v)) if !js_trim(v).is_empty() => v.clone(),
            _ => {
                return Err(Fault::bad_request(
                    "observationId must be a non-empty string",
                ));
            }
        };
        let fact_index = match body.get("factIndex") {
            Some(JsonValue::Number(v)) if v.fract() == 0.0 && *v >= 0.0 => *v as usize,
            _ => {
                return Err(Fault::bad_request(
                    "factIndex takes a whole number, at least 0",
                ));
            }
        };
        let readable = access.read_namespaces.to_vec();
        let Some(refused) =
            find_refused(&self.data_dir, &readable, &observation_id, fact_index).await?
        else {
            return Err(Fault::not_found(format!(
                "no refused fact {fact_index} for observation {observation_id}"
            )));
        };
        let edited = match body.get("content") {
            None => None,
            Some(JsonValue::String(v)) if !js_trim(v).is_empty() => Some(v.clone()),
            Some(_) => return Err(Fault::bad_request("content must be a non-empty string")),
        };
        let Some(content) = edited.or_else(|| refused.text.clone()) else {
            return Err(Fault::bad_request(
                "the refused text is no longer retained; send content",
            ));
        };
        let screen = screen_content(&content, &policy.never_store);
        if !screen.store {
            return Err(Fault::bad_request(format!(
                "content refused: {}",
                screen.reason.unwrap_or_else(|| "screened".to_owned())
            )));
        }
        if !access.can_write(&refused.namespace) {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "refused fact namespace is not writable",
            ));
        }
        let ns = access.write_namespace.to_owned();
        let batch_id = uuid::Uuid::new_v4().to_string();
        let observation_ids = refused.observation_ids.clone().unwrap_or_default();
        let mk = |verdict: &str, content: &str| PersistInput {
            at: Some(self.now()),
            namespace: ns.clone(),
            session_key: refused.session_key.clone(),
            observation_id: observation_id.clone(),
            batch_id: batch_id.clone(),
            observation_ids: observation_ids.clone(),
            verdict: verdict.to_owned(),
            content: Some(content.to_owned()),
            never_store: policy.never_store.clone(),
            ..PersistInput::default()
        };
        let read = vec![ns.clone()];
        let wiring = match self.embeddings.as_deref() {
            None => None,
            Some(emb) => {
                Some(read_set_vectors(&self.data_dir, &ns, &read, emb).map_err(Fault::internal)?)
            }
        };
        let now = || self.now();
        let mut records: Vec<PersistJournalRecord> = Vec::new();
        let persisted = {
            let mut sink = |r: PersistJournalRecord| records.push(r);
            persist_facts(
                &PersistDeps {
                    storage: &*self.storage,
                    client: &self.client,
                    vectors: wiring
                        .as_ref()
                        .map(|v| v as &dyn crate::persist::VectorIndex),
                    embeddings: self.embeddings.as_deref(),
                    never_store: policy.never_store.clone(),
                    semantic_dedup_threshold: policy.semantic_dedup_threshold,
                    importance_threshold: None,
                    judge_enabled: Some(false),
                    now: &now,
                },
                &PersistRequest {
                    facts: vec![crate::extraction::ExtractedFact {
                        content: content.clone(),
                        category: "fact".to_owned(),
                        subject: None,
                        confidence: None,
                        entity_ref: None,
                        structured_attributes: None,
                        tags: None,
                        valid_at: None,
                        quote: None,
                    }],
                    namespace: ns.clone(),
                    namespaces: read,
                    agent: None,
                    session_key: refused.session_key.clone(),
                    source: "operator".to_owned(),
                    document_ref: None,
                    chunk_hash: None,
                },
                &mut sink,
            )
            .await
        };
        for r in records {
            if r.verdict == "written" {
                continue;
            }
            let mut input = mk(&r.verdict, &r.content);
            input.detail = r.detail.clone();
            input.kept_id = r.kept_id.clone();
            self.journal(persist_entry(&input)).await;
        }
        let outcome = persisted.map_err(Fault::internal)?;
        let Some(written) = outcome.written.first() else {
            let why = outcome.rejected.first();
            let dup =
                why.is_some_and(|w| w.reason == "duplicate" || w.reason == "semantic_duplicate");
            let msg = format!(
                "content refused: {}{}",
                why.map_or("unknown", |w| w.reason.as_str()),
                why.and_then(|w| w.kept_id.as_ref())
                    .map_or(String::new(), |k| format!(" ({k})"))
            );
            return Err(if dup {
                Fault::service(ServiceCode::Conflict, msg)
            } else {
                Fault::bad_request(msg)
            });
        };
        let memory_id = written
            .frontmatter
            .get("id")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_owned();
        let mut kept = mk("kept_by_operator", &content);
        kept.memory_id = Some(memory_id.clone());
        kept.kept_by = Some(access.token_id.to_owned());
        kept.refused = Some(RefusedInput {
            verdict: refused.verdict().unwrap_or_default().to_owned(),
            detail: refused.detail.clone(),
            content: refused.text.clone(),
        });
        self.journal(persist_entry(&kept)).await;
        self.reindex(&ns).await;
        crate::janitor::queue::enqueue_dirty(&self.data_dir, &ns, &outcome.written).await;
        Ok(obj(vec![("memoryId", s(memory_id))]))
    }
}

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use serde_json::json;

use crate::core::access::{Access, GraphName};
use crate::core::compat::Env;
use crate::core::entity_alias::{AliasEntry, Verdict};
use crate::core::ontology::{GraphOntology, OntologyDocument, OntologyRef};
use crate::core::types::{MemoryFrontmatter, MemoryWrite};
use crate::service::config::parse_config;
use crate::service::ontology::compile_document;
use crate::service::service::{Clock, ServiceDeps};
use crate::store::postgres::{ALIAS, ORDERED_IDS, OrderedIds, PostgresStorage};
use crate::store::testing::{TempDir, alias_node, temp_dir};

use super::*;

const SEEDS: std::ops::RangeInclusive<u64> = 1..=12;
const START_MS: f64 = 1_780_272_000_000.0;
const FOREIGN: &str = "mem-ffffffffffffffffffffffff";
const ENTITIES: [&str; 8] = [
    "person:ana",
    "ana",
    "project:orbit",
    "orbit",
    "person:bo",
    "Project:Comet",
    "comet",
    "person:orbit",
];
const NAMES: [&str; 5] = ["ana", "orbit", "bo", "project:comet", "desk"];

#[derive(Clone, Copy, PartialEq)]
enum Path {
    Batched,
    InOrder,
    Alone,
}

struct Side {
    dir: TempDir,
    svc: MemoryService<PostgresStorage>,
    path: Path,
    batches: AtomicU64,
    derived: AtomicU64,
    reruns: AtomicUsize,
    ids: HashMap<String, String>,
    labels: HashMap<String, String>,
}

struct Plan {
    ops: Vec<BatchOp>,
    key: Option<String>,
    lifecycle: bool,
}

struct Gen {
    seed: u64,
    ruled: bool,
    memories: Vec<String>,
    nodes: Vec<String>,
    edges: Vec<String>,
    sent: Vec<(String, Vec<BatchOp>)>,
}

fn ruled_document() -> OntologyDocument {
    serde_json::from_value(json!({
        "name": "ruled",
        "node_types": [
            {"name": "fact", "kind": "category", "fallback": true},
            {"name": "correction", "kind": "category"},
            {"name": "person", "kind": "entity", "fallback": true},
            {"name": "project", "kind": "entity"},
            {"name": "alias"},
            {"name": "guide", "upsert_by": ["name"], "properties": [
                {"name": "name", "value_type": "string", "required": true},
                {"name": "review_reason", "value_type": "string"},
                {"name": "size", "value_type": "number"}
            ]}
        ],
        "edge_types": [
            {"name": "about", "role": "mention", "weight": 0.7, "timeless": true},
            {"name": "supports", "role": "link"},
            {"name": "supersedes"},
            {"name": "relies_on"}
        ],
        "rules": [{
            "name": "flag_guide",
            "on": ["node_closed", "node_retracted", "node_superseded", "edge_added"],
            "walk_incoming": ["relies_on"],
            "max_depth": 2,
            "target_types": ["guide"],
            "set": {"review_reason": "Changed: {{trigger.label}}"}
        }]
    }))
    .unwrap_or_else(|e| panic!("{e}"))
}

impl Side {
    async fn open(ruled: bool, path: Path, calls_per_ms: u64, clock: &Arc<AtomicU64>) -> Self {
        let dir = temp_dir("superaligned-batch-parity-");
        let cfg = parse_config(&json!({}), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
        let mut deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
        let at = |calls: u64| {
            let clock = Arc::clone(clock);
            move || {
                let ticks = ORDERED_IDS
                    .try_with(|ids| ids.ticks.replace(ids.ticks.get() + calls))
                    .unwrap_or_default();
                let batch = clock.load(Ordering::SeqCst) * 1000;
                START_MS + (batch + ticks / calls_per_ms) as f64
            }
        };
        let (now, wall) = (at(1), at(0));
        deps.clock = Clock {
            now: Arc::new(move || iso_instant(now()).unwrap_or_default()),
            wall_ms: Arc::new(wall),
            mono_ms: Arc::new(|| 0.0),
        };
        if ruled {
            let compiled = compile_document(&ruled_document()).unwrap_or_else(|e| panic!("{e}"));
            deps.ontology = Some((
                Arc::new(compiled),
                GraphOntology::Pinned(OntologyRef {
                    graph: "ruled".to_owned(),
                    revision: 1,
                }),
            ));
        }
        let svc = MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"));
        let st = dir.storage();
        st.materialize_with_schema(svc.vocab(), ruled)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let mut fm = MemoryFrontmatter::new(
            FOREIGN,
            "fact",
            "2026-03-01T00:00:00.000Z",
            "2026-03-01T00:00:00.000Z",
            "test",
            "elsewhere",
        );
        fm.set("entityRef", "person:ana");
        st.write_memory(MemoryWrite {
            frontmatter: fm,
            content: "fact 1".to_owned(),
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        Self {
            dir,
            svc,
            path,
            batches: AtomicU64::new(0),
            derived: AtomicU64::new(0),
            reruns: AtomicUsize::new(0),
            ids: HashMap::new(),
            labels: HashMap::new(),
        }
    }

    fn id(&self, label: &str) -> String {
        self.ids
            .get(label)
            .cloned()
            .unwrap_or_else(|| label.to_owned())
    }

    fn bind(&self, ops: &[BatchOp]) -> Vec<BatchOp> {
        let bind_links = |links: &mut Value| {
            for link in links.as_array_mut().into_iter().flatten() {
                if let Some(id) = link.get("targetId").and_then(Value::as_str) {
                    let id = self.id(id);
                    link["targetId"] = Value::String(id);
                }
            }
        };
        ops.iter()
            .cloned()
            .map(|mut op| {
                match &mut op {
                    BatchOp::Write(op) => {
                        if let Some(links) = op.links.as_mut() {
                            bind_links(links);
                        }
                        for id in op
                            .supersedes
                            .iter_mut()
                            .chain(op.derived_from.iter_mut().flatten())
                        {
                            *id = self.id(id);
                        }
                    }
                    BatchOp::Retract(op) => op.target_id = self.id(&op.target_id),
                    BatchOp::AddLinks(op) => {
                        op.target_id = self.id(&op.target_id);
                        bind_links(&mut op.links);
                    }
                    BatchOp::UpdateAttributes(op) => op.target_id = self.id(&op.target_id),
                    BatchOp::UpdateLifecycle(op) => {
                        op.target_id = self.id(&op.target_id);
                        op.superseded_by = op.superseded_by.as_deref().map(|id| self.id(id));
                    }
                    BatchOp::SetNode(op) => op.id = self.id(&op.id),
                    BatchOp::CloseNode(op) => op.id = self.id(&op.id),
                    BatchOp::AddEdge(op) => {
                        op.from = self.id(&op.from);
                        op.to = self.id(&op.to);
                    }
                    BatchOp::SetEdge(op) => {
                        op.id = self.id(&op.id);
                        op.from = self.id(&op.from);
                        op.to = self.id(&op.to);
                    }
                    BatchOp::CloseEdge(op) => op.id = self.id(&op.id),
                    BatchOp::AddNode(_) => {}
                }
                op
            })
            .collect()
    }

    async fn apply(&self, plan: &Plan) -> Result<ApplyOutcome, Fault> {
        let first = self.batches.fetch_add(1, Ordering::SeqCst) << 20;
        let ids = OrderedIds {
            first,
            next: Cell::new(first),
            derived: Cell::new(self.derived.load(Ordering::SeqCst)),
            ..OrderedIds::default()
        };
        let counted = async {
            let res = self.apply_in_order(plan).await;
            ORDERED_IDS.with(|ids| {
                self.reruns.fetch_add(ids.reruns.get(), Ordering::SeqCst);
                self.derived.store(ids.derived.get(), Ordering::SeqCst);
            });
            res
        };
        ORDERED_IDS.scope(ids, counted).await
    }

    async fn apply_in_order(&self, plan: &Plan) -> Result<ApplyOutcome, Fault> {
        let ops = self.bind(&plan.ops);
        let st = self.dir.storage();
        match self.path {
            Path::Batched => self.send(plan, ops).await,
            Path::InOrder => st
                .with_lock(
                    "in-order",
                    Box::pin(async { Ok(self.send(plan, ops).await) }),
                )
                .await
                .unwrap_or_else(|e| panic!("{e}")),
            Path::Alone => {
                let mut refusal = None;
                let work = Box::pin(async {
                    self.send_alone(plan, ops).await.map_err(|fault| {
                        refusal = Some(fault);
                        StoreError::message("refused")
                    })
                });
                let sent = st.with_lock("alone", work).await;
                sent.map_err(|e| refusal.unwrap_or(Fault::from(e)))
            }
        }
    }

    async fn send(&self, plan: &Plan, operations: Vec<BatchOp>) -> Result<ApplyOutcome, Fault> {
        let access = Access::full("tester");
        let graph = GraphName::default();
        let write = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));
        let lifecycle = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));
        let req = ApplyRequest {
            idempotency_key: plan.key.clone(),
            session_key: Some("s-batch".to_owned()),
            agent: None,
            operations,
        };
        self.svc
            .apply_request(
                Some(write),
                plan.lifecycle.then_some(lifecycle),
                &req,
                Some("body"),
            )
            .await
    }

    async fn send_alone(&self, plan: &Plan, ops: Vec<BatchOp>) -> Result<ApplyOutcome, Fault> {
        let mut refs: BTreeMap<String, String> = BTreeMap::new();
        let mut all = ApplyOutcome {
            revision: None,
            idempotent_replay: false,
            results: Vec::new(),
        };
        for (i, mut op) in ops.into_iter().enumerate() {
            if i > 0 {
                ORDERED_IDS.with(|ids| ids.ticks.set(ids.ticks.get() - 1));
            }
            let mut ref_id = None;
            match &mut op {
                BatchOp::Write(op) => {
                    ref_id = op.ref_id.take();
                    let links = op.links.iter_mut().flat_map(|l| l.as_array_mut());
                    for link in links.flatten() {
                        let id = link["targetId"].as_str().unwrap_or_default();
                        link["targetId"] = resolve_ref(&refs, id).into();
                    }
                    for id in op
                        .supersedes
                        .iter_mut()
                        .chain(op.derived_from.iter_mut().flatten())
                    {
                        *id = resolve_ref(&refs, id);
                    }
                }
                BatchOp::Retract(op) => op.target_id = resolve_ref(&refs, &op.target_id),
                other => panic!("{other:?} is not sent alone"),
            }
            let mut outcome = self.send(plan, vec![op]).await?;
            let res = outcome.results.remove(0);
            if let (
                Some(ref_id),
                BatchOpResult::Written { id, .. } | BatchOpResult::Deduplicated { kept_id: id, .. },
            ) = (ref_id, &res)
            {
                refs.insert(ref_id, id.clone());
            }
            all.results.push(res);
        }
        Ok(all)
    }

    fn learn(&mut self, batch: usize, outcome: &ApplyOutcome) {
        for (i, res) in outcome.results.iter().enumerate() {
            let (kind, id) = match res {
                BatchOpResult::Written { id, .. } => ("m", id),
                BatchOpResult::NodeAdded { id, .. } => ("n", id),
                BatchOpResult::EdgeAdded { id } => ("e", id),
                _ => continue,
            };
            if !self.labels.contains_key(id) {
                let label = format!("@{kind}:{batch}:{i}");
                self.labels.insert(id.clone(), label.clone());
                self.ids.insert(label, id.clone());
            }
        }
    }

    async fn learn_derived(&mut self) {
        let rows = self
            .lines(
                "select id || ' ' || type || ':' || (properties->>'name') || case when revision_to is null then '' else ' gone' end \
                 from nodes where provenance ? 'derived' order by revision_to nulls last",
            )
            .await;
        self.ids.retain(|label, _| !label.starts_with("@d:"));
        for row in rows {
            let Some((id, name)) = row.split_once(' ') else {
                continue;
            };
            let label = format!("@d:{name}");
            if !name.ends_with(" gone") {
                self.ids.insert(label.clone(), id.to_owned());
            }
            if self
                .labels
                .get(id)
                .is_none_or(|held| held.starts_with("@d:"))
            {
                self.labels.insert(id.to_owned(), label);
            }
        }
    }

    async fn lines(&self, sql: &str) -> Vec<String> {
        let backend = self.dir.store().backend();
        let conn = backend
            .work_client()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        conn.client()
            .query(sql, &[])
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
            .iter()
            .map(|row| row.get(0))
            .collect()
    }

    fn named(&self, text: &str) -> String {
        let hex = |s: &str| s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while !rest.is_empty() {
            let id = [28, 36]
                .into_iter()
                .filter_map(|n| rest.get(..n))
                .find(|id| {
                    id.strip_prefix("mem-").is_some_and(hex)
                        || (id.len() == 36 && hex(id) && id.matches('-').count() == 4)
                });
            if let Some(id) = id {
                out.push_str(
                    self.labels
                        .get(id)
                        .map_or(if id == FOREIGN { FOREIGN } else { "?" }, String::as_str),
                );
                rest = &rest[id.len()..];
                continue;
            }
            let n = rest.chars().next().map_or(1, char::len_utf8);
            out.push_str(&rest[..n]);
            rest = &rest[n..];
        }
        out
    }

    async fn dump(&self) -> Vec<(&'static str, Vec<String>)> {
        const LINKS: &str = r#"provenance = '{"field":"links"}'"#;
        let mut out = Vec::new();
        for (name, sql) in [
            (
                "nodes",
                "select to_jsonb(n)::text from nodes n where not (provenance ? 'derived')".to_owned(),
            ),
            (
                "derived nodes",
                "select type || ' ' || properties::text || provenance::text from nodes where provenance ? 'derived' and revision_to is null".to_owned(),
            ),
            (
                "edges",
                format!("select to_jsonb(e)::text from edges e where not (provenance ? 'derived') and not ({LINKS})"),
            ),
            (
                "link edges",
                format!("select (to_jsonb(e) - 'id')::text from edges e where {LINKS}"),
            ),
            (
                "derived edges",
                "select (to_jsonb(e) - 'id' - 'revision_from')::text from edges e where provenance ? 'derived' and revision_to is null".to_owned(),
            ),
            (
                "node ids",
                "select id from node_ids i where not exists (select 1 from nodes n where n.id = i.id and n.provenance ? 'derived')".to_owned(),
            ),
            ("tombstones", "select to_jsonb(t)::text from node_tombstones t".to_owned()),
            ("counters", "select to_jsonb(c)::text from node_counters c".to_owned()),
            ("graph nodes", "select to_jsonb(g)::text from graph_nodes g".to_owned()),
            ("graph edges", "select to_jsonb(g)::text from graph_edges g".to_owned()),
            ("relations", "select to_jsonb(r)::text from entity_relations r".to_owned()),
            ("replays", "select key || (body::jsonb - 'revision')::text from idempotency".to_owned()),
            (
                "revisions",
                "select revision || ' ' || projection_revision || ' ' || (derived_revision = projection_revision) from schema_version".to_owned(),
            ),
        ] {
            let mut rows: Vec<String> = self
                .lines(&sql)
                .await
                .iter()
                .map(|row| self.named(row))
                .collect();
            rows.sort();
            out.push((name, rows));
        }
        out
    }
}

impl Gen {
    fn new(seed: u64, ruled: bool) -> Self {
        Self {
            seed: seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1,
            ruled,
            memories: Vec::new(),
            nodes: Vec::new(),
            edges: Vec::new(),
            sent: Vec::new(),
        }
    }

    fn below(&mut self, n: usize) -> usize {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        (self.seed >> 11) as usize % n.max(1)
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.below(from.len())]
    }

    fn known(&mut self, list: fn(&Self) -> &Vec<String>) -> Option<String> {
        let len = list(self).len();
        if len == 0 {
            return None;
        }
        let i = self.below(len);
        Some(list(self)[i].clone())
    }

    fn memory(&mut self, refs: &[String]) -> String {
        if !refs.is_empty() && self.chance(35) {
            let i = self.below(refs.len());
            return format!("${}", refs[i]);
        }
        if self.below(200) == 0 {
            return FOREIGN.to_owned();
        }
        self.known(|g| &g.memories)
            .unwrap_or_else(|| FOREIGN.to_owned())
    }

    fn node(&mut self, refs: &[String]) -> String {
        if !refs.is_empty() && self.chance(40) {
            let i = self.below(refs.len());
            return format!("${}", refs[i]);
        }
        self.known(|g| &g.nodes)
            .unwrap_or_else(|| "nowhere".to_owned())
    }

    fn instant(&mut self) -> String {
        self.pick(&[
            "2026-01-01T00:00:00.000Z",
            "2026-02-01T00:00:00Z",
            "2026-05-01T00:00:00.000Z",
        ])
        .to_owned()
    }

    fn links(&mut self, refs: &[String]) -> Value {
        let n = 1 + self.below(2);
        let mut links: Vec<Value> = Vec::new();
        for _ in 0..n {
            let target = self.memory(refs);
            if links.iter().all(|l| l["targetId"] != target.as_str()) {
                links.push(json!({"kind": "supports", "targetId": target}));
            }
        }
        Value::Array(links)
    }

    fn write(&mut self, i: usize, refs: &[String]) -> BatchWriteOp {
        let content = match self.below(20) {
            0 => "You are the reviewer. Review this card only.".to_owned(),
            1 => format!("  é ß {}  ", self.below(3)),
            _ => format!("fact {}", self.below(18)),
        };
        let category = if self.ruled {
            self.pick(&["fact", "fact", "correction"])
        } else {
            self.pick(&["fact", "decision", "preference", "correction", "principle"])
        };
        let mut op = BatchWriteOp::new(&content, category);
        if self.chance(60) {
            op.ref_id = Some(format!("m{i}"));
        }
        if self.chance(65) {
            op.entity_ref = Some(self.pick(&ENTITIES).to_owned());
            if self.chance(60) {
                op.structured_attributes = Some(vec![(
                    self.pick(&["field", "state"]).to_owned(),
                    self.pick(&["owner", "open"]).to_owned(),
                )]);
            }
            if self.chance(15) {
                op.structured_attribute_bools = vec![("done".to_owned(), self.chance(50))];
            }
        }
        if self.chance(25) {
            op.valid_at = Some(self.instant());
        }
        if self.chance(8) {
            op.invalid_at = Some("2026-05-15T00:00:00.000Z".to_owned());
        }
        let claims = op.entity_ref.is_some() && op.structured_attributes.is_some();
        op.condition = match self.below(10) {
            0..=2 => WriteCondition::IfAbsentByHash,
            3..=5 if claims || self.chance(1) => WriteCondition::SupersedeByKey { cause: None },
            _ => WriteCondition::Always,
        };
        if self.chance(25) {
            op.relations = vec![("depends_on".to_owned(), self.pick(&ENTITIES).to_owned())];
        }
        let targets = !refs.is_empty() || !self.memories.is_empty();
        if targets && self.chance(25) {
            op.links = Some(self.links(refs));
        }
        if targets && self.chance(8) {
            op.supersedes = vec![self.memory(refs)];
            if self.chance(50) {
                op.consolidated = true;
                op.derived_from = Some(op.supersedes.clone());
            }
        }
        if self.chance(10) {
            op.status = Some(MemoryStatus::Candidate);
        }
        if self.chance(20) {
            op.session_key = Some(self.pick(&["s-1", "s-2"]).to_owned());
        }
        if self.chance(15) {
            op.extra_properties.insert(
                "weight".to_owned(),
                json!([1.0, 2.5e3, "é", {"b": 1, "a": null}]),
            );
        }
        op
    }

    fn lifecycle(&mut self, refs: &[String]) -> BatchUpdateLifecycleOp {
        let mut op = BatchUpdateLifecycleOp {
            target_id: self.memory(refs),
            ..Default::default()
        };
        match self.below(6) {
            0 | 1 => op.corroborate_session = Some(self.pick(&["s-1", "s-2", "s-3"]).to_owned()),
            2 => op.confirm = true,
            3 => op.status = Some(MemoryStatus::Archived),
            4 => op.status = Some(MemoryStatus::Forgotten),
            _ => {
                op.status = Some(MemoryStatus::Superseded);
                op.superseded_by = Some(self.memory(refs));
                op.reason = Some("moved".to_owned());
            }
        }
        op
    }

    fn alias(&mut self) -> BatchAddNodeOp {
        let entry = AliasEntry {
            from: self.pick(&ENTITIES).to_owned(),
            to: self.pick(&ENTITIES).to_owned(),
            verdict: if self.chance(80) {
                Verdict::Same
            } else {
                Verdict::Distinct
            },
            at: String::new(),
            reason: None,
        };
        BatchAddNodeOp {
            kind: ALIAS.to_owned(),
            properties: alias_node("default", &entry).properties,
            ..Default::default()
        }
    }

    fn node_properties(&mut self, kind: &str) -> Map<String, Value> {
        let mut out = Map::new();
        out.insert("name".to_owned(), self.pick(&NAMES).into());
        if kind != "playbook" && self.chance(30) {
            out.insert("size".to_owned(), json!(self.below(3)));
        }
        out
    }

    fn node_kind(&mut self) -> String {
        if self.ruled {
            self.pick(&["person", "project", "guide"]).to_owned()
        } else {
            self.pick(&["person", "project", "tool", "playbook"])
                .to_owned()
        }
    }

    fn add_node(&mut self, i: usize) -> BatchAddNodeOp {
        if self.chance(25) {
            return self.alias();
        }
        let kind = self.node_kind();
        BatchAddNodeOp {
            ref_id: self.chance(70).then(|| format!("n{i}")),
            properties: self.node_properties(&kind),
            kind,
            valid_at: self.chance(20).then(|| self.instant()),
            condition: match self.below(4) {
                0 => NodeCondition::IfAbsentByName,
                1 => NodeCondition::IfAbsentByFields {
                    fields: vec!["name".to_owned(), "size".to_owned()],
                },
                _ => NodeCondition::Always,
            },
            ..Default::default()
        }
    }

    fn add_edge(&mut self, memories: &[String], nodes: &[String]) -> BatchAddEdgeOp {
        let (from, to) = match self.below(4) {
            0 => (self.node(nodes), self.memory(memories)),
            1 => (self.memory(memories), self.node(nodes)),
            _ => (self.node(nodes), self.node(nodes)),
        };
        let mut properties = Map::new();
        if self.chance(30) {
            properties.insert("why".to_owned(), json!(self.below(2)));
        }
        let kinds = if self.ruled {
            ["relies_on", "relies_on", "supersedes"]
        } else {
            ["depends_on", "depends_on", "source"]
        };
        BatchAddEdgeOp {
            kind: self.pick(&kinds).to_owned(),
            from,
            to,
            properties,
            condition: if self.chance(60) {
                EdgeCondition::IfAbsent
            } else {
                EdgeCondition::Always
            },
            ..Default::default()
        }
    }

    fn plan(&mut self, batch: usize) -> Plan {
        if !self.sent.is_empty() && self.chance(8) {
            let i = self.below(self.sent.len());
            let (key, ops) = self.sent[i].clone();
            return Plan {
                ops,
                key: Some(key),
                lifecycle: true,
            };
        }
        let most = if self.chance(50) { 5 } else { 24 };
        let len = 1 + self.below(most);
        let (mut memories, mut nodes): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
        let mut ops = Vec::with_capacity(len);
        for i in 0..len {
            let turn = match self.below(100) {
                40..=62 if memories.is_empty() && self.memories.is_empty() => 0,
                77.. if nodes.is_empty() || memories.is_empty() => 63,
                turn => turn,
            };
            let op = match turn {
                0..=39 => {
                    let op = self.write(i, &memories);
                    memories.extend(op.ref_id.clone());
                    BatchOp::Write(op)
                }
                40..=44 => BatchOp::Retract(BatchRetractOp::new(
                    self.memory(&memories),
                    SupersessionCause::Correction,
                )),
                45..=51 => BatchOp::UpdateLifecycle(self.lifecycle(&memories)),
                52..=57 => BatchOp::AddLinks(BatchAddLinksOp {
                    target_id: self.memory(&memories),
                    links: self.links(&memories),
                }),
                58..=62 => BatchOp::UpdateAttributes(BatchUpdateAttributesOp {
                    target_id: self.memory(&memories),
                    patch: json!({"field": self.pick(&["owner", "lead"]), "state": null}),
                }),
                63..=76 => {
                    let op = self.add_node(i);
                    nodes.extend(op.ref_id.clone());
                    BatchOp::AddNode(op)
                }
                77..=80 => {
                    let kind = self.node_kind();
                    BatchOp::SetNode(BatchSetNodeOp {
                        id: self.node(&nodes),
                        properties: self.node_properties(&kind),
                        kind,
                        ..Default::default()
                    })
                }
                81..=83 => BatchOp::CloseNode(BatchCloseNodeOp {
                    id: self.node(&nodes),
                }),
                84..=94 => BatchOp::AddEdge(self.add_edge(&memories, &nodes)),
                95..=97 => match self.known(|g| &g.edges) {
                    Some(id) => {
                        let edge = self.add_edge(&memories, &nodes);
                        BatchOp::SetEdge(BatchSetEdgeOp {
                            id,
                            kind: edge.kind,
                            from: edge.from,
                            to: edge.to,
                            properties: edge.properties,
                            ..Default::default()
                        })
                    }
                    None => BatchOp::AddEdge(self.add_edge(&memories, &nodes)),
                },
                _ => match self.known(|g| &g.edges) {
                    Some(id) => BatchOp::CloseEdge(BatchCloseEdgeOp { id }),
                    None => BatchOp::AddNode(self.alias()),
                },
            };
            ops.push(op);
        }
        let key = self.chance(20).then(|| format!("key-{batch}"));
        if let Some(key) = &key {
            self.sent.push((key.clone(), ops.clone()));
        }
        Plan {
            ops,
            key,
            lifecycle: !self.chance(3),
        }
    }

    fn undated_writes(&mut self, batch: usize) -> Plan {
        let len = 2 + self.below(14);
        let mut refs: Vec<String> = Vec::new();
        let mut ops = Vec::with_capacity(len);
        while ops.len() < len {
            let i = ops.len();
            if self.chance(12) && !(refs.is_empty() && self.memories.is_empty()) {
                ops.push(BatchOp::Retract(BatchRetractOp::new(
                    self.memory(&refs),
                    SupersessionCause::Correction,
                )));
                continue;
            }
            let mut op = self.write(i, &refs);
            if rejects_task_brief(&op) {
                continue;
            }
            if let Some(links) = op.links.as_mut().and_then(Value::as_array_mut) {
                links.truncate(1);
            }
            if self.chance(70) {
                op.valid_at = None;
                op.invalid_at = None;
            }
            if matches!(op.condition, WriteCondition::SupersedeByKey { .. })
                || !op.supersedes.is_empty()
            {
                op.content = format!("fact {batch} {i}");
            }
            refs.extend(op.ref_id.clone());
            ops.push(BatchOp::Write(op));
        }
        Plan {
            ops,
            key: None,
            lifecycle: true,
        }
    }

    fn learn(&mut self, side: &Side, batch: usize, outcome: &ApplyOutcome) {
        for (i, res) in outcome.results.iter().enumerate() {
            match res {
                BatchOpResult::Written { superseded_ids, .. } => {
                    self.memories.push(format!("@m:{batch}:{i}"));
                    if self.chance(80) {
                        self.memories
                            .retain(|m| !superseded_ids.contains(&side.id(m)));
                    }
                }
                BatchOpResult::Retracted { id, .. } => {
                    self.memories.retain(|m| side.id(m) != *id);
                }
                BatchOpResult::LifecycleUpdated { id, status, .. } if status != "active" => {
                    self.memories.retain(|m| side.id(m) != *id);
                }
                BatchOpResult::NodeAdded { .. } => {
                    self.nodes.push(format!("@n:{batch}:{i}"));
                }
                BatchOpResult::NodeClosed { id, .. } => {
                    self.nodes.retain(|n| side.id(n) != *id);
                }
                BatchOpResult::EdgeAdded { .. } => {
                    self.edges.push(format!("@e:{batch}:{i}"));
                }
                _ => {}
            }
        }
        self.nodes.retain(|label| !label.starts_with("@d:"));
        let mut derived: Vec<&String> = side
            .ids
            .keys()
            .filter(|label| label.starts_with("@d:"))
            .collect();
        derived.sort();
        self.nodes.extend(derived.into_iter().cloned());
    }
}

fn shown(side: &Side, res: &Result<ApplyOutcome, Fault>) -> String {
    side.named(&match res {
        Ok(out) => format!("{} {:?}", out.idempotent_replay, out.results),
        Err(fault) => format!("{fault:?}"),
    })
}

async fn compare(seed: u64, ruled: bool, path: Path, batches: usize) -> (usize, usize, usize) {
    let clock = Arc::new(AtomicU64::new(0));
    let calls_per_ms = if path == Path::Alone { 1 } else { 2 };
    let mut old = Side::open(ruled, path, calls_per_ms, &clock).await;
    let mut new = Side::open(ruled, Path::Batched, calls_per_ms, &clock).await;
    let mut plans = Gen::new(seed, ruled);
    let (mut applied, mut refused) = (0, 0);
    for batch in 0..batches {
        clock.fetch_add(1, Ordering::SeqCst);
        let plan = if path == Path::Alone {
            plans.undated_writes(batch)
        } else {
            plans.plan(batch)
        };
        let at = format!("seed {seed} ruled {ruled} batch {batch}: {:#?}", plan.ops);
        let want = old.apply(&plan).await;
        let got = new.apply(&plan).await;
        if let (Ok(want), Ok(got)) = (&want, &got)
            && !want.idempotent_replay
        {
            old.learn(batch, want);
            new.learn(batch, got);
            old.learn_derived().await;
            new.learn_derived().await;
            plans.learn(&old, batch, want);
            applied += 1;
        } else {
            refused += 1;
        }
        let both_refused = want.is_err() && got.is_err();
        if path != Path::Alone || !both_refused {
            assert_eq!(shown(&old, &want), shown(&new, &got), "results of {at}");
        }
        for ((name, want), (_, got)) in old.dump().await.into_iter().zip(new.dump().await) {
            let missing: Vec<&String> = want.iter().filter(|row| !got.contains(row)).collect();
            let extra: Vec<&String> = got.iter().filter(|row| !want.contains(row)).collect();
            assert!(
                missing.is_empty() && extra.is_empty() && want.len() == got.len(),
                "{name} of {at}\nmissing {missing:#?}\nextra {extra:#?}"
            );
        }
    }
    (applied, refused, new.reruns.load(Ordering::SeqCst))
}

async fn compare_seeds(ruled: bool) {
    let (mut applied, mut refused, mut reruns) = (0, 0, 0);
    for seed in SEEDS {
        let counts = compare(seed, ruled, Path::InOrder, 25).await;
        applied += counts.0;
        refused += counts.1;
        reruns += counts.2;
    }
    let total = applied + refused;
    assert!(
        applied * 2 > total && refused * 20 > total && reruns * 5 < total,
        "{applied} applied, {refused} refused, {reruns} saved one by one"
    );
}

#[tokio::test]
async fn a_batch_leaves_the_rows_that_its_operations_leave_one_by_one() {
    compare_seeds(false).await;
}

#[tokio::test]
async fn a_batch_under_rules_leaves_the_rows_that_its_operations_leave_one_by_one() {
    compare_seeds(true).await;
}

#[tokio::test]
async fn a_batch_of_undated_writes_leaves_the_rows_that_a_request_for_each_leaves() {
    let (mut applied, mut refused) = (0, 0);
    for seed in SEEDS {
        let counts = compare(seed, false, Path::Alone, 25).await;
        applied += counts.0;
        refused += counts.1;
    }
    assert!(applied > refused, "{applied} applied, {refused} refused");
}

fn ops_of_each_kind(count: usize) -> Vec<BatchOp> {
    (0..count)
        .flat_map(|i| {
            let mut write = BatchWriteOp::new(&format!("note {count} {i}"), "fact");
            write.ref_id = Some(format!("m{i}"));
            write.entity_ref = Some(format!("person:p{}", i % 2));
            if i > 0 {
                write.links = Some(json!([{"kind": "supports", "targetId": "$m0"}]));
            }
            let entry = AliasEntry {
                from: format!("nick{count}-{i}"),
                to: format!("person:p{}", i % 2),
                verdict: Verdict::Same,
                at: String::new(),
                reason: None,
            };
            let node = |ref_id: Option<String>, kind: &str, properties| {
                BatchOp::AddNode(BatchAddNodeOp {
                    ref_id,
                    kind: kind.to_owned(),
                    properties,
                    ..Default::default()
                })
            };
            let mut named = Map::new();
            named.insert("name".to_owned(), format!("tool {count} {i}").into());
            [
                BatchOp::Write(write),
                node(None, ALIAS, alias_node("default", &entry).properties),
                node(Some(format!("n{i}")), "tool", named),
                BatchOp::AddEdge(BatchAddEdgeOp {
                    kind: "depends_on".to_owned(),
                    from: format!("$n{i}"),
                    to: format!("$m{i}"),
                    ..Default::default()
                }),
            ]
        })
        .collect()
}

#[tokio::test]
async fn a_large_batch_writes_in_as_many_statements_as_a_small_one() {
    let clock = Arc::new(AtomicU64::new(0));
    let side = Side::open(false, Path::Batched, 1, &clock).await;
    {
        let conn = side
            .dir
            .store()
            .backend()
            .work_client()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let mut sql = "create table statements (name text); \
            create function note() returns trigger language plpgsql as \
            $$ begin insert into statements values (tg_op || ' ' || tg_table_name); return null; end $$;"
            .to_owned();
        for table in [
            "node_ids",
            "nodes",
            "edges",
            "graph_nodes",
            "graph_edges",
            "entity_relations",
            "schema_version",
        ] {
            sql.push_str(&format!(
                "create trigger note after insert or update or delete on {table} for each statement execute function note();"
            ));
        }
        conn.client()
            .batch_execute(&sql)
            .await
            .unwrap_or_else(|e| panic!("{e:?}"));
    }
    let mut statements = Vec::new();
    for count in [3, 2, 20] {
        clock.fetch_add(1, Ordering::SeqCst);
        side.apply(&Plan {
            ops: ops_of_each_kind(count),
            key: None,
            lifecycle: true,
        })
        .await
        .unwrap_or_else(|e| panic!("{e:?}"));
        let mut names = side
            .lines("with gone as (delete from statements returning name) select name from gone")
            .await;
        names.sort();
        statements.push(names);
    }
    assert_eq!(statements[1], statements[2]);
}

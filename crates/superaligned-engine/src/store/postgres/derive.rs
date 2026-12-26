use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use crate::core::entity_alias::{AliasEntry, AliasTable, build_alias_table};
use crate::core::entity_type::{bare_entity_name_in, majority_of, normalize_entity_name_for_type};
use crate::core::graph::build::{BuiltGraph, GraphFacts, assemble, declared_subtype};
use crate::core::graph::types::{
    Edge, GraphEdge, Node, NodeKind, entity_node_id, resolved_entity_ref,
};
use crate::core::vocab::{EdgeRole, Vocabulary};
use serde_json::{Map, Value};

use super::aliases::AliasRow;
use super::edges::{EDGE_COLUMNS, edge_of};
use super::record::{NODE_COLUMNS, node_of};
use super::{Backend, PostgresStorage, derived_id, store_error};
use crate::store::port::StoreError;

pub const DERIVED: &str = "derived";

const DERIVE_VERSION: &str = "derive-v2";
const MIGRATION: &str = "migration";
const ASSEMBLY: &str = "assembly";

const EDGE_BATCH: usize = 1000;

const SELECT_MARK: &str = "select projection_revision::bigint, derived_revision, derived_ontology from schema_version where singleton";

const SET_MARK: &str =
    "update schema_version set derived_revision = $1, derived_ontology = $2 where singleton";

pub(super) const SPELLINGS: &str = "select entity from graph_nodes where entity is not null union select target from entity_relations";

const AROUND: &str = "n.indexable and n.id in (select unnest($1::text[]) \
union select id from graph_nodes where superseded_by = any($2))";

const VOTES: &str = "with live as (select n.id, n.entity from graph_nodes n join nodes m on m.id = n.id and m.revision_to is null \
where n.indexable and n.entity is not null and (n.entity = any($1) \
or n.id in (select memory_id from entity_relations where target = any($1)))) \
select spelling, count(*)::bigint from (select entity as spelling from live \
union all select r.target from entity_relations r join live on live.id = r.memory_id) v \
where spelling = any($1) group by spelling";

pub(super) struct Ontology {
    pub(super) vocab: Vocabulary,
    pinned: bool,
    pub(super) mark: String,
}

#[derive(Clone, Debug)]
pub(super) struct Change {
    pub(super) id: String,
    pub(super) before: Option<GraphFacts>,
    pub(super) after: Option<GraphFacts>,
}

pub(super) enum Scope<'a> {
    All,
    Around(&'a [Change]),
}

#[derive(Clone, Copy, Default)]
pub(super) struct Order<'a> {
    pub(super) hidden: &'a [String],
    pub(super) changes: &'a [Change],
    pub(super) joined: &'a [(usize, String)],
}

#[derive(Clone, Default)]
struct Ballot {
    name: String,
    total: i64,
    declared: HashMap<String, i64>,
}

type Votes = BTreeMap<String, i64>;
type Tally = BTreeMap<String, Ballot>;

#[derive(Default)]
struct Course {
    turns: bool,
    absent: HashSet<String>,
    kinds: HashMap<String, Option<String>>,
}

#[derive(Default)]
struct Reach {
    raw_names: BTreeSet<String>,
    bare_names: BTreeSet<String>,
}

impl Reach {
    fn query_names(&self, vocab: &Vocabulary) -> Vec<String> {
        let mut names: BTreeSet<String> = BTreeSet::new();
        for name in &self.raw_names {
            names.insert(name.clone());
        }
        for bare in &self.bare_names {
            names.insert(bare.clone());
            for entity in vocab.entities() {
                names.insert(format!("{}:{bare}", entity.prefix));
            }
        }
        names.into_iter().collect()
    }
}

fn reach_of(names: &BTreeSet<String>, tables: &[AliasTable], vocab: &Vocabulary) -> Reach {
    let mut reach = Reach::default();
    for (name, aliases) in names
        .iter()
        .flat_map(|n| tables.iter().map(move |t| (n, t)))
    {
        let name = resolved_entity_ref(name, Some(&|name| aliases.resolve(name)));
        let bare = bare_entity_name_in(vocab, &name).to_owned();
        reach.raw_names.insert(name);
        reach.bare_names.insert(bare);
    }
    reach
}

fn names_in(change: &Change) -> impl Iterator<Item = String> {
    [&change.before, &change.after]
        .into_iter()
        .flatten()
        .flat_map(spellings)
        .map(str::to_owned)
}

fn lower_name(node: &Node) -> String {
    let name = node.properties.get("name").and_then(Value::as_str);
    name.unwrap_or_default().trim().to_lowercase()
}

type EdgeKey = (String, String, String, Option<String>, Option<String>);
type EntityKey = (String, String);

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Explicit {
    id: String,
    name: String,
}

struct Entity {
    name: String,
    subtype: Option<String>,
}

fn key_of(edge: &Edge) -> EdgeKey {
    let text = |key: &str| {
        edge.properties
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    (
        edge.kind.clone(),
        edge.from.clone(),
        edge.to.clone(),
        text("label"),
        text("origin"),
    )
}

fn same(held: &Edge, want: &Edge) -> bool {
    let confidence = |edge: &Edge| edge.properties.get("confidence").and_then(Value::as_f64);
    confidence(held) == confidence(want)
        && held.valid_at == want.valid_at
        && held.invalid_at == want.invalid_at
}

pub(super) fn merged(held: &[AliasRow]) -> AliasTable {
    let mut by_ns: BTreeMap<&str, Vec<AliasEntry>> = BTreeMap::new();
    for row in held {
        by_ns.entry(&row.ns).or_default().push(row.entry.clone());
    }
    if by_ns.len() == 1 {
        return build_alias_table(&by_ns.pop_first().map(|(_, log)| log).unwrap_or_default());
    }
    let mut all: Vec<AliasEntry> = Vec::new();
    for log in by_ns.values() {
        all.extend(build_alias_table(log).entries().to_vec());
    }
    build_alias_table(&all)
}

fn spellings(f: &GraphFacts) -> Vec<&str> {
    let Some(raw) = f.entity.as_deref() else {
        return Vec::new();
    };
    std::iter::once(raw)
        .chain(f.relations.iter().map(|(_, target)| target.as_str()))
        .collect()
}

pub(super) fn named(f: &GraphFacts, resolve: &dyn Fn(&str) -> String) -> Vec<(String, String)> {
    spellings(f)
        .into_iter()
        .map(|spelling| {
            (
                entity_node_id(spelling, Some(resolve)),
                resolved_entity_ref(spelling, Some(resolve)),
            )
        })
        .collect()
}

pub(super) fn explicit_name(vocab: &Vocabulary, node: &Node) -> Option<(bool, String)> {
    let name = node.properties.get("name")?.as_str()?.trim();
    let norm = normalize_entity_name_for_type(vocab, &node.kind, name);
    let bare = norm.to_lowercase();
    (!bare.is_empty()).then_some((norm.len() != name.len(), bare))
}

fn mentioned(
    built: &BuiltGraph,
    corpus: &[GraphFacts],
    resolve: &dyn Fn(&str) -> String,
) -> BTreeMap<String, Entity> {
    corpus
        .iter()
        .flat_map(|f| named(f, resolve))
        .filter_map(|(id, name)| {
            let node = built.nodes.get(&id)?;
            let subtype = node.subtype.clone();
            (node.kind == NodeKind::Entity).then_some((id, Entity { name, subtype }))
        })
        .collect()
}

fn count(
    tally: &mut Tally,
    spelling: &str,
    votes: i64,
    resolve: &dyn Fn(&str) -> String,
    vocab: &Vocabulary,
) -> String {
    let id = entity_node_id(spelling, Some(resolve));
    let ballot = tally.entry(id.clone()).or_insert_with(|| Ballot {
        name: resolved_entity_ref(spelling, Some(resolve)),
        ..Ballot::default()
    });
    ballot.total += votes;
    if let Some(subtype) = declared_subtype(vocab, spelling, Some(resolve)) {
        *ballot.declared.entry(subtype).or_default() += votes;
    }
    id
}

impl Ballot {
    fn winner(&self, vocab: &Vocabulary) -> Option<String> {
        majority_of(vocab, |prefix| {
            let votes = self.declared.get(prefix).copied().unwrap_or(0);
            usize::try_from(votes).unwrap_or(0)
        })
    }
}

fn elected(tally: &Tally, vocab: &Vocabulary) -> BTreeMap<String, Entity> {
    tally
        .iter()
        .map(|(id, ballot)| {
            let entity = Entity {
                name: ballot.name.clone(),
                subtype: ballot.winner(vocab),
            };
            (id.clone(), entity)
        })
        .collect()
}

fn tally_of(votes: &Votes, aliases: &AliasTable, vocab: &Vocabulary) -> Tally {
    let resolve = |name: &str| aliases.resolve(name);
    let mut tally = Tally::new();
    for (spelling, n) in votes {
        count(&mut tally, spelling, *n, &resolve, vocab);
    }
    tally
}

impl Course {
    fn note(&mut self, id: &str, ballot: Option<&Ballot>, vocab: &Vocabulary) {
        let Some(ballot) = ballot.filter(|ballot| ballot.total > 0) else {
            self.absent.insert(id.to_owned());
            return;
        };
        let kind = ballot.winner(vocab);
        let returned = self.absent.contains(id) && self.kinds.contains_key(id);
        let held = self.kinds.entry(id.to_owned()).or_insert(kind.clone());
        self.turns |= returned || *held != kind;
    }
}

fn retrace(
    mut votes: Votes,
    tables: &[AliasTable],
    changes: &[Change],
    order: Order<'_>,
    vocab: &Vocabulary,
) -> Course {
    let mut course = Course::default();
    let Some((last, earlier)) = tables.split_last() else {
        return course;
    };
    let mut aliases = last;
    let mut earlier = earlier.iter().rev();
    let mut joined = order.joined.iter().rev().peekable();
    let mut tally = tally_of(&votes, aliases, vocab);
    for (id, ballot) in &tally {
        course.note(id, Some(ballot), vocab);
    }
    let mut left = changes.len() + order.joined.len();
    let mut at = changes.len();
    while left > 1 {
        left -= 1;
        let mut touched: BTreeSet<String> = BTreeSet::new();
        if joined.next_if(|(before, _)| *before == at).is_some() {
            let Some(table) = earlier.next() else {
                break;
            };
            aliases = table;
            touched.extend(std::mem::take(&mut tally).into_keys());
            tally = tally_of(&votes, aliases, vocab);
            touched.extend(tally.keys().cloned());
        } else {
            at -= 1;
            let resolve = |name: &str| aliases.resolve(name);
            for (facts, n) in [(&changes[at].after, -1), (&changes[at].before, 1)] {
                for spelling in facts.iter().filter(|f| f.indexable).flat_map(spellings) {
                    *votes.entry(spelling.to_owned()).or_default() += n;
                    touched.insert(count(&mut tally, spelling, n, &resolve, vocab));
                }
            }
        }
        for id in &touched {
            course.note(id, tally.get(id), vocab);
        }
    }
    course
}

fn order_decides() -> StoreError {
    StoreError::message("the order of the operations decides the derived rows")
}

fn derived_edge(edge: &GraphEdge, from: &str, to: &str, provenance: &Map<String, Value>) -> Edge {
    let mut properties = Map::new();
    properties.insert("confidence".to_owned(), Value::from(edge.confidence));
    if let Some(label) = &edge.label {
        properties.insert("label".to_owned(), Value::from(label.clone()));
    }
    if let Some(origin) = &edge.origin {
        properties.insert("origin".to_owned(), Value::from(origin.clone()));
    }
    Edge {
        id: derived_id(),
        kind: edge.kind.clone(),
        from: from.to_owned(),
        to: to.to_owned(),
        properties,
        valid_at: edge.valid_at.clone(),
        invalid_at: edge.invalid_at.clone(),
        provenance: provenance.clone(),
    }
}

impl Ontology {
    pub(super) fn new(vocab: &Vocabulary, pinned: bool) -> Self {
        Self {
            mark: crate::core::content_hash::sha256_hex(&format!(
                "{DERIVE_VERSION}:{pinned}:{:?}:{vocab:?}",
                vocab.fallback_entity()
            )),
            vocab: vocab.clone(),
            pinned,
        }
    }
}

impl Backend {
    pub(super) fn ontology(&self) -> Option<Arc<Ontology>> {
        self.ontology
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(super) fn mark_in_step(&self) {
        if let Some(ontology) = self.ontology() {
            self.mark_derived(&ontology.mark);
        }
    }

    pub(super) async fn derive_lock(&self) -> Result<(), StoreError> {
        if self.ontology().is_some() {
            self.lock(DERIVED).await?;
        }
        Ok(())
    }

    async fn votes(
        &self,
        reach: &Reach,
        tables: &[AliasTable],
        vocab: &Vocabulary,
    ) -> Result<Votes, StoreError> {
        if reach.bare_names.is_empty() && reach.raw_names.is_empty() {
            return Ok(Votes::new());
        }
        let client = self.active_client()?;
        let spellings: Vec<String> = client
            .query(SPELLINGS, &[])
            .await
            .map_err(store_error)?
            .iter()
            .map(|row| row.get::<_, String>(0))
            .filter(|spelling| {
                tables.iter().any(|aliases| {
                    let resolved =
                        resolved_entity_ref(spelling, Some(&|name| aliases.resolve(name)));
                    let bare = bare_entity_name_in(vocab, &resolved);
                    reach.bare_names.contains(bare) || reach.raw_names.contains(&resolved)
                })
            })
            .collect();
        if spellings.is_empty() {
            return Ok(Votes::new());
        }
        let rows = client
            .query(VOTES, &[&spellings])
            .await
            .map_err(store_error)?;
        Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
    }

    pub(super) async fn facts_around(
        &self,
        changes: &[Change],
    ) -> Result<Vec<GraphFacts>, StoreError> {
        let own: Vec<&str> = changes.iter().map(|c| c.id.as_str()).collect();
        let mut ids = own.clone();
        ids.extend(
            changes
                .iter()
                .filter_map(|c| c.after.as_ref()?.superseded_by.as_deref()),
        );
        self.facts_where(AROUND, &[&ids, &own]).await
    }

    async fn held_nodes(
        &self,
        scope: &Scope<'_>,
        reach: &Reach,
        vocab: &Vocabulary,
    ) -> Result<HashMap<EntityKey, Vec<Node>>, StoreError> {
        let client = self.active_client()?;
        let base = format!(
            "select {NODE_COLUMNS} from nodes where revision_to is null and content is null and provenance ? '{DERIVED}'"
        );
        let rows = match scope {
            Scope::All => client.query(&base, &[]).await,
            Scope::Around(_) => {
                let query_names = reach.query_names(vocab);
                let names: Vec<&str> = query_names.iter().map(String::as_str).collect();
                client
                    .query(
                        &format!("{base} and lower(btrim(properties->>'name')) = any($1)"),
                        &[&names],
                    )
                    .await
            }
        }
        .map_err(store_error)?;
        let mut out: HashMap<EntityKey, Vec<Node>> = HashMap::new();
        for row in &rows {
            let node = node_of(row)?;
            let bare = bare_entity_name_in(vocab, &lower_name(&node)).to_owned();
            out.entry((node.kind.clone(), bare)).or_default().push(node);
        }
        for ((_, bare), list) in &mut out {
            list.sort_by(|a, b| {
                let a_clean =
                    a.properties.get("name").and_then(Value::as_str) == Some(bare.as_str());
                let b_clean =
                    b.properties.get("name").and_then(Value::as_str) == Some(bare.as_str());
                b_clean.cmp(&a_clean).then_with(|| a.id.cmp(&b.id))
            });
        }
        Ok(out)
    }

    async fn explicit_nodes(
        &self,
        scope: &Scope<'_>,
        reach: &Reach,
        vocab: &Vocabulary,
        hidden: &[String],
    ) -> Result<HashMap<EntityKey, Explicit>, StoreError> {
        let client = self.active_client()?;
        let base = format!(
            "select {NODE_COLUMNS} from nodes where revision_to is null and content is null and not (provenance ? '{DERIVED}') and jsonb_typeof(properties->'name') = 'string'"
        );
        let rows = match scope {
            Scope::All => client.query(&base, &[]).await,
            Scope::Around(_) => {
                let query_names = reach.query_names(vocab);
                let names: Vec<&str> = query_names.iter().map(String::as_str).collect();
                client
                    .query(
                        &format!("{base} and lower(btrim(properties->>'name')) = any($1)"),
                        &[&names],
                    )
                    .await
            }
        }
        .map_err(store_error)?;
        let mut best: HashMap<EntityKey, (bool, Explicit)> = HashMap::new();
        for row in &rows {
            let node = node_of(row)?;
            if hidden.contains(&node.id) {
                continue;
            }
            let Some((has_prefix, bare)) = explicit_name(vocab, &node) else {
                continue;
            };
            let name = lower_name(&node);
            let key = (node.kind, bare);
            let candidate = (has_prefix, Explicit { id: node.id, name });
            match best.get(&key) {
                Some(existing) if existing <= &candidate => {}
                _ => {
                    best.insert(key, candidate);
                }
            }
        }
        Ok(best.into_iter().map(|(k, (_, node))| (k, node)).collect())
    }

    async fn held_edges(
        &self,
        scope: &Scope<'_>,
        entities: &[&str],
    ) -> Result<Vec<Edge>, StoreError> {
        let client = self.active_client()?;
        let base = format!(
            "select {EDGE_COLUMNS} from edges where revision_to is null and provenance ? '{DERIVED}'"
        );
        let rows = match scope {
            Scope::All => client.query(&base, &[]).await,
            Scope::Around(changes) => {
                let ids: Vec<&str> = changes.iter().map(|c| c.id.as_str()).collect();
                client
                    .query(
                        &format!(
                            "{base} and (src = any($1) or dst = any($1) or (properties->>'origin' = any($1) and src = any($2)))"
                        ),
                        &[&ids, &entities],
                    )
                    .await
            }
        }
        .map_err(store_error)?;
        rows.iter().map(edge_of).collect()
    }

    pub(super) async fn derive(&self, scope: Scope<'_>) -> Result<(), StoreError> {
        self.derive_in_order(scope, Order::default()).await
    }

    pub(super) async fn derive_in_order(
        &self,
        scope: Scope<'_>,
        order: Order<'_>,
    ) -> Result<(), StoreError> {
        let Some(ontology) = self.ontology() else {
            return Ok(());
        };
        self.mark_derived(&ontology.mark);
        if let Scope::Around(changes) = &scope
            && changes.iter().all(|c| c.before == c.after)
        {
            return Ok(());
        }
        self.lock(DERIVED).await?;
        self.derive_as(&ontology, scope, ASSEMBLY, order).await?;
        Ok(())
    }

    async fn derive_as(
        &self,
        ontology: &Ontology,
        scope: Scope<'_>,
        origin: &str,
        order: Order<'_>,
    ) -> Result<(usize, usize), StoreError> {
        let vocab = &ontology.vocab;
        let mut rows = self.raw_aliases().await?;
        let aliases = merged(&rows);
        let resolve = |name: &str| aliases.resolve(name);
        let changes = match &scope {
            Scope::All => order.changes,
            Scope::Around(changes) => *changes,
        };
        let steps = changes.len() + order.joined.len();
        let own: HashSet<&str> = changes.iter().map(|c| c.id.as_str()).collect();
        let mut names: BTreeSet<String> = changes.iter().flat_map(names_in).collect();
        let mut tables = vec![aliases.clone()];
        for (_, id) in order.joined.iter().rev() {
            if let Some(at) = rows.iter().position(|row| row.order.3 == *id) {
                let entry = rows.remove(at).entry;
                names.extend([entry.from, entry.to]);
            }
            tables.push(merged(&rows));
        }
        tables.reverse();
        let reach = reach_of(&names, &tables, vocab);
        let mut votes = Votes::new();
        if steps > 1 || matches!(scope, Scope::Around(_)) {
            votes = self.votes(&reach, &tables, vocab).await?;
        }
        let tally = tally_of(&votes, &aliases, vocab);
        let mut course = Course::default();
        if steps > 1 {
            course = retrace(votes, &tables, changes, order, vocab);
        }
        if course.turns {
            return Err(order_decides());
        }
        let mut corpus = match &scope {
            Scope::All => self.facts_where("n.indexable", &[]).await?,
            Scope::Around(changes) => self.facts_around(changes).await?,
        };
        corpus.sort_by(|a, b| (&a.namespace, &a.id).cmp(&(&b.namespace, &b.id)));
        let built = assemble(&corpus, Some(&resolve), vocab);
        let entities = match &scope {
            Scope::All => mentioned(&built, &corpus, &resolve),
            Scope::Around(_) => elected(&tally, vocab),
        };
        let thread = vocab
            .edge_for(EdgeRole::Thread)
            .map_or("", |def| def.name.as_str());
        let covers = |edge: &GraphEdge| match &scope {
            Scope::All => true,
            Scope::Around(_) => {
                own.contains(edge.from.as_str())
                    || own.contains(edge.to.as_str())
                    || edge.origin.as_deref().is_some_and(|id| own.contains(id))
            }
        };
        let provenance: Map<String, Value> =
            std::iter::once((DERIVED.to_owned(), Value::from(origin))).collect();

        let mut held = self.held_nodes(&scope, &reach, vocab).await?;
        let explicit = self
            .explicit_nodes(&scope, &reach, vocab, order.hidden)
            .await?;
        let entity_names: BTreeMap<String, String> = held
            .values()
            .flatten()
            .map(|node| (node.id.clone(), lower_name(node)))
            .chain(explicit.values().map(|e| (e.id.clone(), e.name.clone())))
            .collect();
        let ends: Vec<&str> = entity_names.keys().map(String::as_str).collect();
        let mut near: HashSet<(&str, &str)> = HashSet::new();
        for change in changes.iter().filter(|_| steps > 1) {
            let names = reach_of(&names_in(change).collect(), &tables, vocab).query_names(vocab);
            near.extend(
                entity_names
                    .iter()
                    .filter(|(_, name)| names.contains(name))
                    .map(|(id, _)| (change.id.as_str(), id.as_str())),
            );
        }
        let out_of_reach = |edge: &Edge| {
            let origin = edge.properties.get("origin").and_then(Value::as_str);
            steps > 1
                && matches!(scope, Scope::Around(_))
                && !own.contains(edge.from.as_str())
                && !own.contains(edge.to.as_str())
                && !origin.is_some_and(|id| near.contains(&(id, edge.from.as_str())))
        };
        let mut old: HashMap<EdgeKey, Edge> = HashMap::new();
        let mut gone: Vec<String> = Vec::new();
        let held_edges = self.held_edges(&scope, &ends).await?;
        for edge in held_edges.into_iter().filter(|edge| !out_of_reach(edge)) {
            if let Some(twin) = old.insert(key_of(&edge), edge) {
                gone.push(twin.id);
            }
        }

        let mut wanted: Vec<(&str, String, String)> = Vec::new();
        let mut skipped: HashSet<&str> = HashSet::new();
        for (id, entity) in &entities {
            let kind = match entity.subtype.clone() {
                Some(subtype) => Some(subtype),
                None if ontology.pinned => vocab.fallback_entity().map(str::to_owned),
                None => Some(String::new()),
            };
            let Some(kind) = kind else {
                skipped.insert(id.as_str());
                continue;
            };
            let bare_name = bare_entity_name_in(vocab, &entity.name).to_owned();
            wanted.push((id.as_str(), kind, bare_name));
        }

        if matches!(scope, Scope::Around(_)) {
            let twice: Vec<&str> = wanted
                .iter()
                .filter(|(_, kind, bare_name)| {
                    let key = (kind.clone(), bare_name.clone());
                    (explicit.contains_key(&key) && held.contains_key(&key))
                        || held.get(&key).is_some_and(|rows| rows.len() > 1)
                })
                .map(|(id, _, _)| *id)
                .collect();
            if !twice.is_empty() {
                if steps > 1
                    && (!order.hidden.is_empty()
                        || twice.iter().any(|id| course.absent.contains(*id)))
                {
                    return Err(order_decides());
                }
                return Box::pin(self.derive_as(ontology, Scope::All, origin, order)).await;
            }
        }

        let mut ids: HashMap<&str, String> = HashMap::new();
        let mut canonical_ids: HashMap<EntityKey, String> = HashMap::new();
        let mut unmatched: Vec<EntityKey> = Vec::new();
        let mut extra_close: Vec<Node> = Vec::new();
        let (mut nodes, mut edges) = (0, 0);

        let mut unique_keys: BTreeMap<EntityKey, bool> = BTreeMap::new();
        for (id, kind, bare_name) in &wanted {
            *unique_keys
                .entry((kind.clone(), bare_name.clone()))
                .or_insert(true) &= course.absent.contains(*id);
        }

        for (key, returned) in unique_keys {
            let (kind, bare_name) = key.clone();
            if let Some(node) = explicit.get(&key) {
                canonical_ids.insert(key, node.id.clone());
            } else if let Some(mut rows) = held.remove(&key)
                && !rows.is_empty()
            {
                if returned {
                    return Err(order_decides());
                }
                let mut row = rows.remove(0);
                extra_close.extend(rows);
                let current_name = row.properties.get("name").and_then(Value::as_str);
                if row.kind != kind || current_name != Some(bare_name.as_str()) {
                    row.kind = kind;
                    row.properties
                        .insert("name".to_owned(), Value::from(bare_name));
                    row.provenance = provenance.clone();
                    self.replace_node(&row).await?;
                    nodes += 1;
                }
                canonical_ids.insert(key, row.id);
            } else {
                unmatched.push(key);
            }
        }

        let mut added: Vec<Node> = Vec::new();
        for key in unmatched {
            let (kind, bare_name) = key.clone();
            let same_bare_key = held
                .keys()
                .filter(|(_, held_bare)| held_bare == &bare_name)
                .min()
                .cloned();
            if let Some(old_key) = same_bare_key
                && let Some(mut rows) = held.remove(&old_key)
                && !rows.is_empty()
            {
                if steps > 1 {
                    return Err(order_decides());
                }
                let mut row = rows.remove(0);
                extra_close.extend(rows);
                row.kind = kind;
                row.properties
                    .insert("name".to_owned(), Value::from(bare_name));
                row.provenance = provenance.clone();
                self.replace_node(&row).await?;
                nodes += 1;
                canonical_ids.insert(key, row.id);
            } else {
                let row = Node {
                    id: derived_id(),
                    kind,
                    properties: std::iter::once(("name".to_owned(), Value::from(bare_name)))
                        .collect(),
                    provenance: provenance.clone(),
                    ..Node::default()
                };
                canonical_ids.insert(key, row.id.clone());
                added.push(row);
            }
        }
        self.insert_nodes(&added.iter().collect::<Vec<_>>()).await?;
        nodes += added.len();

        for (built_id, kind, bare_name) in wanted {
            if let Some(id) = canonical_ids.get(&(kind, bare_name)) {
                ids.insert(built_id, id.clone());
            }
        }

        let resolve_end = |id: &str| -> Option<String> {
            if skipped.contains(id) {
                return None;
            }
            if built
                .nodes
                .get(id)
                .is_some_and(|n| n.kind == NodeKind::Entity)
            {
                return ids.get(id).cloned();
            }
            Some(id.to_owned())
        };
        let mut fresh: Vec<Edge> = Vec::new();
        for edge in &built.edges {
            if (edge.label.is_none() && vocab.is_link(&edge.kind))
                || (edge.label.is_none() && !thread.is_empty() && edge.kind == thread)
                || !covers(edge)
            {
                continue;
            }
            let (Some(from), Some(to)) = (resolve_end(&edge.from), resolve_end(&edge.to)) else {
                continue;
            };
            if from == to {
                continue;
            }
            let mut want = derived_edge(edge, &from, &to, &provenance);
            match old.remove(&key_of(&want)) {
                Some(row) if same(&row, &want) => {}
                Some(row) => {
                    want.id = row.id;
                    self.replace_edge(&want).await?;
                    edges += 1;
                }
                None => fresh.push(want),
            }
        }
        gone.extend(old.into_values().map(|edge| edge.id));
        self.close_edges(&gone).await?;
        for batch in fresh.chunks(EDGE_BATCH) {
            self.add_edges(batch).await?;
        }
        let leftover: Vec<Node> = held.into_values().flatten().chain(extra_close).collect();
        for node in &leftover {
            self.close_entity(&node.id).await?;
        }
        nodes += leftover.len();
        edges += fresh.len() + gone.len();
        if nodes + edges > 0 {
            self.mark_versions();
            self.mark_dirty(false);
        }
        Ok((nodes, edges))
    }

    async fn materialize_with_schema(
        &self,
        vocab: &Vocabulary,
        pinned: bool,
    ) -> Result<bool, StoreError> {
        let ontology = Arc::new(Ontology::new(vocab, pinned));
        *self
            .ontology
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&ontology));
        self.transaction_result(|| async {
            self.lock(DERIVED).await?;
            let client = self.active_client()?;
            let row = client
                .query_one(SELECT_MARK, &[])
                .await
                .map_err(store_error)?;
            let (at, held): (i64, Option<i64>) = (row.get(0), row.get(1));
            let mark: Option<String> = row.get(2);
            if held == Some(at) && mark.as_deref() == Some(ontology.mark.as_str()) {
                return Ok(false);
            }
            let started = std::time::Instant::now();
            let origin = if held.is_none() { MIGRATION } else { ASSEMBLY };
            let (nodes, edges) = self
                .derive_as(&ontology, Scope::All, origin, Order::default())
                .await?;
            client
                .execute(SET_MARK, &[&at, &ontology.mark])
                .await
                .map_err(store_error)?;
            crate::core::log::info(
                "store",
                "derived the graph from its records",
                &[
                    ("graph", Value::String(self.graph.clone())),
                    ("by", Value::from(origin)),
                    ("nodes", Value::from(nodes)),
                    ("edges", Value::from(edges)),
                    ("ms", Value::from(started.elapsed().as_millis() as u64)),
                ],
            );
            Ok(true)
        })
        .await
    }
}

impl PostgresStorage {
    pub async fn materialize_with_schema(
        &self,
        vocab: &Vocabulary,
        pinned: bool,
    ) -> Result<bool, StoreError> {
        self.backend.materialize_with_schema(vocab, pinned).await
    }
}

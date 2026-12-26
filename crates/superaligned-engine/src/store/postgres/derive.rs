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

use super::edges::{EDGE_COLUMNS, edge_of};
use super::record::{NODE_COLUMNS, node_of};
use super::{Backend, PostgresStorage, store_error};
use crate::store::port::StoreError;

pub const DERIVED: &str = "derived";

const DERIVE_VERSION: &str = "derive-v2";
const MIGRATION: &str = "migration";
const ASSEMBLY: &str = "assembly";

const EDGE_BATCH: usize = 1000;

const SELECT_MARK: &str = "select projection_revision::bigint, derived_revision, derived_ontology from schema_version where singleton";

const SET_MARK: &str =
    "update schema_version set derived_revision = $1, derived_ontology = $2 where singleton";

const SPELLINGS: &str = "select entity from graph_nodes where entity is not null union select target from entity_relations";

const AROUND: &str = "n.indexable and n.id in (select unnest($1::text[]) \
union select id from graph_nodes where superseded_by = any($2))";

const VOTES: &str = "with live as (select n.id, n.entity from graph_nodes n join nodes m on m.id = n.id and m.revision_to is null \
where n.indexable and n.entity is not null and (n.entity = any($1) \
or n.id in (select memory_id from entity_relations where target = any($1)))) \
select spelling, count(*)::bigint from (select entity as spelling from live \
union all select r.target from entity_relations r join live on live.id = r.memory_id) v \
where spelling = any($1) group by spelling";

pub(super) struct Ontology {
    vocab: Vocabulary,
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

type EdgeKey = (String, String, String, Option<String>, Option<String>);
type EntityKey = (String, String);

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

fn merged(held: Vec<(String, AliasEntry)>) -> AliasTable {
    let mut by_ns: BTreeMap<String, Vec<AliasEntry>> = BTreeMap::new();
    for (ns, entry) in held {
        by_ns.entry(ns).or_default().push(entry);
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

fn named(f: &GraphFacts, resolve: &dyn Fn(&str) -> String) -> Vec<(String, String)> {
    let Some(raw) = f.entity.as_deref() else {
        return Vec::new();
    };
    std::iter::once(raw)
        .chain(f.relations.iter().map(|(_, target)| target.as_str()))
        .map(|spelling| {
            (
                entity_node_id(spelling, Some(resolve)),
                resolved_entity_ref(spelling, Some(resolve)),
            )
        })
        .collect()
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

fn elected(
    votes: &[(String, i64)],
    resolve: &dyn Fn(&str) -> String,
    vocab: &Vocabulary,
) -> BTreeMap<String, Entity> {
    let mut tally: BTreeMap<String, (String, HashMap<String, usize>)> = BTreeMap::new();
    for (spelling, count) in votes {
        let (_, declared) = tally
            .entry(entity_node_id(spelling, Some(resolve)))
            .or_insert_with(|| (resolved_entity_ref(spelling, Some(resolve)), HashMap::new()));
        if let Some(subtype) = declared_subtype(vocab, spelling, Some(resolve)) {
            *declared.entry(subtype).or_default() += usize::try_from(*count).unwrap_or(0);
        }
    }
    tally
        .into_iter()
        .map(|(id, (name, declared))| {
            let subtype = majority_of(vocab, |prefix| declared.get(prefix).copied().unwrap_or(0));
            (id, Entity { name, subtype })
        })
        .collect()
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
        id: uuid::Uuid::new_v4().to_string(),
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
    fn ontology(&self) -> Option<Arc<Ontology>> {
        self.ontology
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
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
        aliases: &AliasTable,
        vocab: &Vocabulary,
    ) -> Result<Vec<(String, i64)>, StoreError> {
        if reach.bare_names.is_empty() && reach.raw_names.is_empty() {
            return Ok(Vec::new());
        }
        let resolve = |name: &str| aliases.resolve(name);
        let client = self.active_client()?;
        let spellings: Vec<String> = client
            .query(SPELLINGS, &[])
            .await
            .map_err(store_error)?
            .iter()
            .map(|row| row.get::<_, String>(0))
            .filter(|spelling| {
                let resolved = resolved_entity_ref(spelling, Some(&resolve));
                let bare = bare_entity_name_in(vocab, &resolved);
                reach.bare_names.contains(bare) || reach.raw_names.contains(&resolved)
            })
            .collect();
        if spellings.is_empty() {
            return Ok(Vec::new());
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
            let raw = node
                .properties
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let lower = raw.trim().to_lowercase();
            let bare = bare_entity_name_in(vocab, &lower).to_owned();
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
    ) -> Result<HashMap<EntityKey, String>, StoreError> {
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
        let mut best: HashMap<EntityKey, (bool, String)> = HashMap::new();
        for row in &rows {
            let node = node_of(row)?;
            let Some(raw) = node.properties.get("name").and_then(Value::as_str) else {
                continue;
            };
            let trimmed = raw.trim();
            let norm = normalize_entity_name_for_type(vocab, &node.kind, trimmed);
            let bare = norm.to_lowercase();
            if bare.is_empty() {
                continue;
            }
            let has_prefix = norm.len() != trimmed.len();
            let key = (node.kind.clone(), bare);
            let candidate = (has_prefix, node.id);
            match best.get(&key) {
                Some(existing) if existing <= &candidate => {}
                _ => {
                    best.insert(key, candidate);
                }
            }
        }
        Ok(best.into_iter().map(|(k, (_, id))| (k, id)).collect())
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
        self.derive_as(&ontology, scope, ASSEMBLY).await?;
        Ok(())
    }

    async fn derive_as(
        &self,
        ontology: &Ontology,
        scope: Scope<'_>,
        origin: &str,
    ) -> Result<(usize, usize), StoreError> {
        let vocab = &ontology.vocab;
        let aliases = merged(self.aliases().await?);
        let resolve = |name: &str| aliases.resolve(name);
        let mut reach = Reach::default();
        let own: HashSet<&str> = match &scope {
            Scope::All => HashSet::new(),
            Scope::Around(changes) => changes.iter().map(|c| c.id.as_str()).collect(),
        };
        if let Scope::Around(changes) = &scope {
            for f in changes.iter().flat_map(|c| [&c.before, &c.after]).flatten() {
                for (_, name) in named(f, &resolve) {
                    let bare = bare_entity_name_in(vocab, &name).to_owned();
                    reach.raw_names.insert(name);
                    reach.bare_names.insert(bare);
                }
            }
        }
        let mut corpus = match &scope {
            Scope::All => self.facts_where("n.indexable", &[]).await?,
            Scope::Around(changes) => self.facts_around(changes).await?,
        };
        corpus.sort_by(|a, b| (&a.namespace, &a.id).cmp(&(&b.namespace, &b.id)));
        let built = assemble(&corpus, Some(&resolve), vocab);
        let entities = match &scope {
            Scope::All => mentioned(&built, &corpus, &resolve),
            Scope::Around(_) => {
                let votes = self.votes(&reach, &aliases, vocab).await?;
                elected(&votes, &resolve, vocab)
            }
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
        let explicit = self.explicit_nodes(&scope, &reach, vocab).await?;
        let mut entity_ids: Vec<String> = held
            .values()
            .flatten()
            .map(|node| node.id.clone())
            .chain(explicit.values().cloned())
            .collect();
        entity_ids.sort();
        entity_ids.dedup();
        let ends: Vec<&str> = entity_ids.iter().map(String::as_str).collect();
        let mut old: HashMap<EdgeKey, Edge> = HashMap::new();
        let mut gone: Vec<String> = Vec::new();
        for edge in self.held_edges(&scope, &ends).await? {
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
            let needs_full = wanted.iter().any(|(_, kind, bare_name)| {
                let key = (kind.clone(), bare_name.clone());
                (explicit.contains_key(&key) && held.contains_key(&key))
                    || held.get(&key).is_some_and(|rows| rows.len() > 1)
            });
            if needs_full {
                return Box::pin(self.derive_as(ontology, Scope::All, origin)).await;
            }
        }

        let mut ids: HashMap<&str, String> = HashMap::new();
        let mut canonical_ids: HashMap<EntityKey, String> = HashMap::new();
        let mut unmatched: Vec<EntityKey> = Vec::new();
        let mut extra_close: Vec<Node> = Vec::new();
        let (mut nodes, mut edges) = (0, 0);

        let mut unique_keys: BTreeSet<EntityKey> = BTreeSet::new();
        for (_, kind, bare_name) in &wanted {
            unique_keys.insert((kind.clone(), bare_name.clone()));
        }

        for key in unique_keys {
            let (kind, bare_name) = key.clone();
            if let Some(explicit_id) = explicit.get(&key) {
                canonical_ids.insert(key, explicit_id.clone());
            } else if let Some(mut rows) = held.remove(&key)
                && !rows.is_empty()
            {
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
                    id: uuid::Uuid::new_v4().to_string(),
                    kind,
                    properties: std::iter::once(("name".to_owned(), Value::from(bare_name)))
                        .collect(),
                    provenance: provenance.clone(),
                    ..Node::default()
                };
                self.insert_node(&row).await?;
                nodes += 1;
                canonical_ids.insert(key, row.id);
            }
        }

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
            let (nodes, edges) = self.derive_as(&ontology, Scope::All, origin).await?;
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

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use bfm_core::entity_alias::{AliasEntry, AliasTable, build_alias_table};
use bfm_core::graph::build::{GraphFacts, assemble};
use bfm_core::graph::types::{
    Edge, GraphEdge, Node, NodeKind, entity_node_id, resolved_entity_ref,
};
use bfm_core::vocab::{EdgeRole, Vocabulary};
use serde_json::{Map, Value};

use super::edges::{EDGE_COLUMNS, edge_of};
use super::record::{NODE_COLUMNS, node_of};
use super::{Backend, PostgresStorage, store_error};
use crate::port::StoreError;

/// The provenance key of a row the assembly derived from the records.
pub const DERIVED: &str = "derived";

/// Who derived a row: the pass that first filled a store, or a later one.
const MIGRATION: &str = "migration";
const ASSEMBLY: &str = "assembly";

const EDGE_BATCH: usize = 1000;

const SELECT_MARK: &str = "select projection_revision::bigint, derived_revision, derived_ontology from schema_version where singleton";

const SET_MARK: &str =
    "update schema_version set derived_revision = $1, derived_ontology = $2 where singleton";

const SPELLINGS: &str = "select entity from graph_nodes where entity is not null union select target from entity_relations";

const AROUND: &str = "n.indexable and (n.id = any($1) or n.thread = any($2) or n.superseded_by = $3 or n.entity = any($4) \
or exists (select 1 from entity_relations x where x.memory_id = n.id and x.target = any($4)))";

/// The vocabulary a store derives its rows under, and the mark that names it
/// in `derived_ontology`.
pub(super) struct Ontology {
    vocab: Vocabulary,
    pub(super) mark: String,
}

/// What a derivation covers: the whole graph, or the rows a change to one
/// record can move.
pub(super) enum Scope<'a> {
    All,
    Around {
        id: &'a str,
        before: Option<&'a GraphFacts>,
        after: Option<&'a GraphFacts>,
    },
}

#[derive(Default)]
struct Reach {
    names: BTreeSet<String>,
    threads: BTreeSet<(String, String)>,
}

type EdgeKey = (String, String, String, Option<String>, Option<String>);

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
    pub(super) fn new(vocab: &Vocabulary) -> Self {
        Self {
            mark: crate::locator::sha256_hex(&format!("{vocab:?}")),
            vocab: vocab.clone(),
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

    /// Serializes the derivations of one graph. A record is erased only under
    /// this lock, so a derivation never waits on an erasure that waits on it.
    pub(super) async fn derive_lock(&self) -> Result<(), StoreError> {
        if self.ontology().is_some() {
            self.lock(DERIVED).await?;
        }
        Ok(())
    }

    async fn corpus(
        &self,
        scope: &Scope<'_>,
        reach: &Reach,
        aliases: &AliasTable,
    ) -> Result<Vec<GraphFacts>, StoreError> {
        let resolve = |name: &str| aliases.resolve(name);
        let Scope::Around { id, after, .. } = scope else {
            return self.facts_where("n.indexable", &[]).await;
        };
        let mut ids = vec![(*id).to_owned()];
        ids.extend(after.and_then(|f| f.superseded_by.clone()));
        let threads: Vec<&str> = reach.threads.iter().map(|(_, t)| t.as_str()).collect();
        let mut spellings: Vec<String> = Vec::new();
        if !reach.names.is_empty() {
            let rows = self
                .active_client()?
                .query(SPELLINGS, &[])
                .await
                .map_err(store_error)?;
            spellings = rows
                .iter()
                .map(|row| row.get::<_, String>(0))
                .filter(|spelling| {
                    reach
                        .names
                        .contains(&resolved_entity_ref(spelling, Some(&resolve)))
                })
                .collect();
        }
        self.facts_where(AROUND, &[&ids, &threads, id, &spellings])
            .await
    }

    async fn held_nodes(
        &self,
        scope: &Scope<'_>,
        reach: &Reach,
    ) -> Result<HashMap<String, Node>, StoreError> {
        let client = self.active_client()?;
        let base = format!(
            "select {NODE_COLUMNS} from nodes where revision_to is null and content is null and provenance ? '{DERIVED}'"
        );
        let rows = match scope {
            Scope::All => client.query(&base, &[]).await,
            Scope::Around { .. } => {
                let names: Vec<&str> = reach.names.iter().map(String::as_str).collect();
                client
                    .query(
                        &format!("{base} and properties->>'name' = any($1)"),
                        &[&names],
                    )
                    .await
            }
        }
        .map_err(store_error)?;
        let mut out = HashMap::new();
        for row in &rows {
            let node = node_of(row)?;
            let name = node
                .properties
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            out.insert(name, node);
        }
        Ok(out)
    }

    async fn held_edges(
        &self,
        scope: &Scope<'_>,
        thread: &str,
        members: &HashSet<&str>,
        entities: &[&str],
    ) -> Result<Vec<Edge>, StoreError> {
        let client = self.active_client()?;
        let base = format!(
            "select {EDGE_COLUMNS} from edges where revision_to is null and provenance ? '{DERIVED}'"
        );
        let rows = match scope {
            Scope::All => client.query(&base, &[]).await,
            Scope::Around { id, .. } => {
                let members: Vec<&str> = members.iter().copied().collect();
                client
                    .query(
                        &format!(
                            "{base} and (src = $1 or dst = $1 or (type = $2 and src = any($3)) or (properties->>'origin' = $1 and src = any($4)))"
                        ),
                        &[id, &thread, &members, &entities],
                    )
                    .await
            }
        }
        .map_err(store_error)?;
        rows.iter().map(edge_of).collect()
    }

    /// Brings the derived rows in `scope` to what the assembly makes of the
    /// records and the alias decisions as this transaction sees them. Without
    /// an ontology nothing is derived, and the commit leaves the store marked
    /// as behind its records.
    pub(super) async fn derive(&self, scope: Scope<'_>) -> Result<(), StoreError> {
        let Some(ontology) = self.ontology() else {
            return Ok(());
        };
        self.mark_derived(&ontology.mark);
        if let Scope::Around { before, after, .. } = &scope
            && before == after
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
        if let Scope::Around { before, after, .. } = &scope {
            for f in before.iter().chain(after.iter()) {
                reach
                    .names
                    .extend(named(f, &resolve).into_iter().map(|(_, name)| name));
                if let Some(thread) = &f.thread {
                    reach.threads.insert((f.namespace.clone(), thread.clone()));
                }
            }
        }
        let mut corpus = self.corpus(&scope, &reach, &aliases).await?;
        corpus.sort_by(|a, b| (&a.namespace, &a.id).cmp(&(&b.namespace, &b.id)));
        let built = assemble(&corpus, Some(&resolve), vocab);
        let names: HashMap<String, String> =
            corpus.iter().flat_map(|f| named(f, &resolve)).collect();
        let thread = vocab
            .edge_for(EdgeRole::Thread)
            .map_or("", |def| def.name.as_str());
        let members: HashSet<&str> = corpus
            .iter()
            .filter(|f| {
                f.thread
                    .as_ref()
                    .is_some_and(|t| reach.threads.contains(&(f.namespace.clone(), t.clone())))
            })
            .map(|f| f.id.as_str())
            .collect();
        let covers = |edge: &GraphEdge| match &scope {
            Scope::All => true,
            Scope::Around { id, .. } => {
                edge.from == *id
                    || edge.to == *id
                    || edge.origin.as_deref() == Some(*id)
                    || (edge.kind == thread && members.contains(edge.from.as_str()))
            }
        };
        let provenance: Map<String, Value> =
            std::iter::once((DERIVED.to_owned(), Value::from(origin))).collect();

        let mut held = self.held_nodes(&scope, &reach).await?;
        let entities: Vec<String> = held.values().map(|node| node.id.clone()).collect();
        let entities: Vec<&str> = entities.iter().map(String::as_str).collect();
        let mut old: HashMap<EdgeKey, Edge> = HashMap::new();
        let mut gone: Vec<String> = Vec::new();
        for edge in self
            .held_edges(&scope, thread, &members, &entities)
            .await?
        {
            if let Some(twin) = old.insert(key_of(&edge), edge) {
                gone.push(twin.id);
            }
        }

        let mut ids: HashMap<&str, String> = HashMap::new();
        let (mut nodes, mut edges) = (0, 0);
        for node in built.nodes.values() {
            if node.kind != NodeKind::Entity {
                continue;
            }
            let Some(name) = names.get(&node.id) else {
                continue;
            };
            if matches!(scope, Scope::Around { .. }) && !reach.names.contains(name) {
                continue;
            }
            let kind = node.subtype.clone().unwrap_or_default();
            let id = match held.remove(name.as_str()) {
                Some(mut row) => {
                    if row.kind != kind {
                        row.kind = kind;
                        row.provenance = provenance.clone();
                        self.replace_node(&row).await?;
                        nodes += 1;
                    }
                    row.id
                }
                None => {
                    let row = Node {
                        id: uuid::Uuid::new_v4().to_string(),
                        kind,
                        properties: std::iter::once((
                            "name".to_owned(),
                            Value::from(name.clone()),
                        ))
                        .collect(),
                        provenance: provenance.clone(),
                        ..Node::default()
                    };
                    self.insert_node(&row).await?;
                    nodes += 1;
                    row.id
                }
            };
            ids.insert(node.id.as_str(), id);
        }

        let end = |id: &str| ids.get(id).cloned().unwrap_or_else(|| id.to_owned());
        let mut fresh: Vec<Edge> = Vec::new();
        for edge in &built.edges {
            if (edge.label.is_none() && vocab.is_link(&edge.kind)) || !covers(edge) {
                continue;
            }
            let mut want = derived_edge(edge, &end(&edge.from), &end(&edge.to), &provenance);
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
        for node in held.values() {
            self.close_entity(&node.id).await?;
        }
        nodes += held.len();
        edges += fresh.len() + gone.len();
        if nodes + edges > 0 {
            self.mark_versions();
            self.mark_dirty(false);
        }
        Ok((nodes, edges))
    }

    async fn materialize(&self, vocab: &Vocabulary) -> Result<bool, StoreError> {
        let ontology = Arc::new(Ontology::new(vocab));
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
            bfm_core::log::info(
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
    /// Makes the graph's derived rows true under `vocab` and keeps them true:
    /// the entity nodes and the `about`, `supersedes`, relation and thread
    /// edges the assembly makes of the records and the alias decisions. A
    /// store whose rows are behind its records, or were derived under another
    /// vocabulary, is derived whole in one revision; afterwards every record
    /// and alias write through this handle re-derives what it can move in its
    /// own transaction. Answers whether the whole graph was derived.
    pub async fn materialize(&self, vocab: &Vocabulary) -> Result<bool, StoreError> {
        self.backend.materialize(vocab).await
    }
}

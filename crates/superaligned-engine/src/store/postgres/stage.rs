use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use crate::core::entity_alias::AliasTable;
use crate::core::entity_type::bare_entity_name_in;
use crate::core::graph::build::graph_facts;
use crate::core::graph::types::{Edge, Node, resolved_entity_ref};
use crate::core::types::{MemoryFile, MemoryStatus};
use serde_json::Value;

use super::aliases::{ALIAS, AliasRow};
use super::derive::{Change, Order, SPELLINGS, Scope, explicit_name, merged, named};
use super::record::{file_of, split};
use super::{ACTIVE_TX, Backend, namespace_of, store_error};
use crate::store::port::{BatchReads, MemoryPatch, StoreError};

pub(super) const HASH: &str = "contentHash";
pub(super) const ENTITY: &str = "entityRef";

const NODE_STATE: &str = "select type, properties->>'name', provenance ? 'derived' from nodes \
where id = $1 and revision_to is null and content is null for update";

const NODE_ORIGINS: &str =
    "select id, type, provenance ? 'derived' from nodes where id = any($1) and revision_to is null";

const EDGE_IS_DERIVED: &str = "select e.provenance ? 'derived' or exists (select 1 from nodes n where n.id in (e.src, e.dst) \
and n.revision_to is null and n.provenance ? 'derived') from edges e where e.id = $1 and e.revision_to is null";

const PENDING: i64 = -1;

type Lookup = (String, &'static str, String);

enum Pending {
    Insert,
    Replace(Box<MemoryFile>),
}

#[derive(Default)]
struct Held {
    file: Option<MemoryFile>,
    locked: bool,
    pending: Option<Pending>,
}

pub(super) struct Staged {
    pub(super) before: Option<MemoryFile>,
    pub(super) after: MemoryFile,
}

#[derive(Default)]
struct Rows {
    memories: Vec<Staged>,
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    recurrences: Vec<(String, String)>,
}

impl Rows {
    fn is_empty(&self) -> bool {
        self.memories.is_empty()
            && self.nodes.is_empty()
            && self.edges.is_empty()
            && self.recurrences.is_empty()
    }
}

#[derive(Default)]
struct Rebuild {
    whole: bool,
    changes: Vec<Change>,
    joined: Vec<(usize, String)>,
    hidden: Vec<(String, String)>,
}

struct NodeState {
    kind: String,
    name: Option<String>,
    derived: bool,
}

#[derive(Default)]
pub(super) struct Stage {
    files: HashMap<String, Held>,
    lookups: HashMap<Lookup, BTreeSet<String>>,
    order: Vec<String>,
    rows: Rows,
    kinds: HashMap<String, (String, bool)>,
    childless: HashSet<String>,
    minted: HashSet<String>,
    rebuild: Option<Rebuild>,
    alias_rows: Option<Vec<AliasRow>>,
    aliases: Option<Arc<AliasTable>>,
    failed: bool,
}

fn lookup(ns: &str, field: &'static str, val: &str) -> Lookup {
    let val = if field == ENTITY {
        val.trim_matches(' ').to_lowercase()
    } else {
        val.to_owned()
    };
    (ns.to_owned(), field, val)
}

fn lookup_of(file: &MemoryFile, field: &'static str) -> Option<Lookup> {
    let val = file.frontmatter.get(field)?.as_str()?;
    Some(lookup(namespace_of(&file.frontmatter), field, val))
}

fn has_links(file: &MemoryFile) -> bool {
    file.frontmatter
        .get("links")
        .and_then(Value::as_array)
        .is_some_and(|links| !links.is_empty())
}

fn as_stored(file: &MemoryFile) -> MemoryFile {
    let (node, counters) = split(&file.frontmatter, &file.content);
    file_of(file.locator.clone(), node, &counters)
}

impl Stage {
    fn file(&self, id: &str) -> Option<&MemoryFile> {
        self.files.get(id)?.file.as_ref()
    }

    fn hold(&mut self, id: &str, file: Option<MemoryFile>, locked: bool) {
        let held = self.files.entry(id.to_owned()).or_default();
        held.file = file;
        held.locked |= locked;
    }

    fn hold_all(&mut self, ids: &[String], rows: Vec<MemoryFile>, locked: bool) {
        for id in ids {
            self.hold(id, None, locked);
        }
        for row in rows {
            if let Some(id) = row.frontmatter.id().map(str::to_owned) {
                self.hold(&id, Some(row), locked);
            }
        }
    }

    fn answer(&mut self, field: &'static str, keys: &[Lookup], rows: Vec<MemoryFile>) {
        let mut found: HashMap<&Lookup, BTreeSet<String>> =
            keys.iter().map(|key| (key, BTreeSet::new())).collect();
        for row in rows {
            let Some(id) = row.frontmatter.id().map(str::to_owned) else {
                continue;
            };
            if self.files.get(&id).is_some_and(|h| h.pending.is_some()) {
                continue;
            }
            let ids = match keys {
                [only] => found.get_mut(only),
                _ => lookup_of(&row, field).and_then(|key| found.get_mut(&key)),
            };
            let Some(ids) = ids else {
                return;
            };
            ids.insert(id.clone());
            if self.file(&id).is_none() {
                self.hold(&id, Some(row), false);
            }
        }
        for id in &self.order {
            if let Some(key) = self.file(id).and_then(|file| lookup_of(file, field))
                && let Some(ids) = found.get_mut(&key)
            {
                ids.insert(id.clone());
            }
        }
        let found: Vec<(Lookup, BTreeSet<String>)> = found
            .into_iter()
            .map(|(key, ids)| (key.clone(), ids))
            .collect();
        self.lookups.extend(found);
    }

    fn answered(&self, key: &Lookup) -> Option<Vec<MemoryFile>> {
        let ids = self.lookups.get(key)?;
        Some(ids.iter().filter_map(|id| self.file(id)).cloned().collect())
    }

    fn put(&mut self, before: Option<MemoryFile>, after: MemoryFile) {
        let id = after.frontmatter.id().unwrap_or_default().to_owned();
        for field in [HASH, ENTITY] {
            let old = before.as_ref().and_then(|file| lookup_of(file, field));
            let new = lookup_of(&after, field);
            if old == new {
                continue;
            }
            if let Some(ids) = old.and_then(|key| self.lookups.get_mut(&key)) {
                ids.remove(&id);
            }
            if let Some(ids) = new.and_then(|key| self.lookups.get_mut(&key)) {
                ids.insert(id.clone());
            }
        }
        if has_links(&after) {
            self.childless.remove(&id);
        } else if before.is_none() {
            self.childless.insert(id.clone());
        }
        let held = self.files.entry(id.clone()).or_default();
        if held.pending.is_none() {
            held.pending = Some(match before {
                Some(file) => Pending::Replace(Box::new(file)),
                None => Pending::Insert,
            });
            self.order.push(id.clone());
        }
        held.file = Some(after);
        held.locked = true;
    }

    fn take_rows(&mut self) -> Rows {
        let mut rows = std::mem::take(&mut self.rows);
        for id in std::mem::take(&mut self.order) {
            let Some(held) = self.files.get_mut(&id) else {
                continue;
            };
            let before = match held.pending.take() {
                Some(Pending::Replace(file)) => Some(*file),
                _ => None,
            };
            if let Some(after) = held.file.clone() {
                rows.memories.push(Staged { before, after });
            }
        }
        rows
    }

    fn kind_of(&self, id: &str) -> Option<&str> {
        if let Some(file) = self.file(id) {
            return Some(file.frontmatter.category_name().unwrap_or_default());
        }
        let (kind, derived) = self.kinds.get(id)?;
        (!derived || self.rebuild.is_none()).then_some(kind)
    }

    fn unsaved_edges_from(&self, id: &str) -> bool {
        self.rows.edges.iter().any(|edge| edge.from == id)
            || self.files.get(id).is_some_and(|held| {
                held.pending.is_some() && held.file.as_ref().is_some_and(has_links)
            })
    }
}

impl Backend {
    fn with_stage<R>(&self, f: impl FnOnce(&mut Stage) -> R) -> Option<R> {
        ACTIVE_TX
            .try_with(|slot| {
                slot.borrow_mut()
                    .as_mut()
                    .filter(|tx| tx.schema == self.schema)
                    .and_then(|tx| tx.stage.as_mut())
                    .map(f)
            })
            .ok()
            .flatten()
    }

    pub(super) fn begin_stage(&self) {
        let _ = ACTIVE_TX.try_with(|slot| {
            if let Some(tx) = slot.borrow_mut().as_mut()
                && tx.schema == self.schema
            {
                tx.stage = Some(Stage::default());
            }
        });
    }

    pub(super) fn staging(&self) -> bool {
        self.with_stage(|_| ()).is_some()
    }

    fn fail_stage(&self) {
        self.with_stage(|s| s.failed = true);
    }

    pub(super) async fn finish_stage(&self, complete: bool) -> bool {
        let done = if complete {
            self.flush().await
        } else {
            self.probe().await
        };
        done.is_ok() && !self.with_stage(|s| s.failed).unwrap_or(false)
    }

    async fn probe(&self) -> Result<(), StoreError> {
        self.flush_rows().await?;
        self.active_client()?
            .execute("select 1", &[])
            .await
            .map_err(store_error)?;
        Ok(())
    }

    fn rebuilding(&self) -> bool {
        self.with_stage(|s| s.rebuild.is_some()).unwrap_or(false)
    }

    pub(super) async fn flush(&self) -> Result<(), StoreError> {
        self.settle().await?;
        self.with_stage(|s| {
            *s = Stage {
                failed: s.failed,
                ..Stage::default()
            };
        });
        Ok(())
    }

    pub(super) async fn settled(&self) -> Result<(), StoreError> {
        if self.staging() {
            Box::pin(self.flush()).await?;
        }
        Ok(())
    }

    async fn settle(&self) -> Result<(), StoreError> {
        self.flush_rows().await?;
        let Some(rebuild) = self.with_stage(|s| s.rebuild.take()).flatten() else {
            return Ok(());
        };
        let hidden: Vec<String> = rebuild.hidden.into_iter().map(|(id, _)| id).collect();
        let scope = if rebuild.whole {
            Scope::All
        } else {
            Scope::Around(&rebuild.changes)
        };
        let order = Order {
            hidden: &hidden,
            changes: &rebuild.changes,
            joined: &rebuild.joined,
        };
        if let Err(err) = self.derive_in_order(scope, order).await {
            self.fail_stage();
            return Err(err);
        }
        self.with_stage(|s| s.kinds.retain(|_, (_, derived)| !*derived));
        Ok(())
    }

    pub(super) async fn flush_rows(&self) -> Result<(), StoreError> {
        let Some(rows) = self
            .with_stage(Stage::take_rows)
            .filter(|rows| !rows.is_empty())
        else {
            return Ok(());
        };
        let saved = self.save_rows(&rows).await;
        if matches!(saved, Ok(true)) {
            return Ok(());
        }
        self.fail_stage();
        saved?;
        Err(StoreError::message(
            "the batch names a row that is taken or gone",
        ))
    }

    async fn save_rows(&self, rows: &Rows) -> Result<bool, StoreError> {
        let records: Vec<_> = rows
            .memories
            .iter()
            .map(|m| (m, split(&m.after.frontmatter, &m.after.content)))
            .collect();
        let (new, held): (Vec<_>, Vec<_>) = records.iter().partition(|(m, _)| m.before.is_none());
        let inserts: Vec<&Node> = new
            .iter()
            .map(|(_, (node, _))| node)
            .chain(&rows.nodes)
            .collect();
        let replaces: Vec<&Node> = held.iter().map(|(_, (node, _))| node).collect();
        if !self.insert_nodes(&inserts).await? || !self.replace_records(&replaces).await? {
            return Ok(false);
        }
        for (m, (node, counters)) in &records {
            self.save_counters(m.before.as_ref(), &node.id, counters)
                .await?;
        }
        if !rows.memories.is_empty() {
            self.sync_links_of(&rows.memories).await?;
            self.graph_put_all(&rows.memories).await?;
            for (_, (node, _)) in &records {
                self.mark_changed(&node.id);
            }
            self.mark_dirty(true);
            self.mark_in_step();
        }
        if !rows.nodes.is_empty() {
            self.mark_dirty(rows.nodes.iter().any(|node| node.kind == ALIAS));
        }
        self.bump_recurrences(&rows.recurrences).await?;
        if rows.edges.is_empty() {
            return Ok(true);
        }
        if !self.lock_ends(&rows.edges).await? {
            return Ok(false);
        }
        self.add_edges(&rows.edges).await?;
        Ok(true)
    }

    pub(super) async fn prefetch(&self, reads: &BatchReads) -> Result<(), StoreError> {
        if !reads.updated.is_empty() {
            let rows = self
                .raw_records(
                    " and id = any($1) order by id collate \"C\" for update of nodes",
                    &[&reads.updated],
                )
                .await?;
            self.with_stage(|s| s.hold_all(&reads.updated, rows, true));
        }
        if !reads.read.is_empty() {
            let rows = self
                .raw_records(" and id = any($1)", &[&reads.read])
                .await?;
            self.with_stage(|s| s.hold_all(&reads.read, rows, false));
        }
        for (field, vals) in [(HASH, &reads.hashes), (ENTITY, &reads.entities)] {
            if !vals.is_empty() {
                self.load(&reads.namespace, field, vals).await?;
            }
        }
        Ok(())
    }

    async fn load(&self, ns: &str, field: &'static str, vals: &[String]) -> Result<(), StoreError> {
        let filter = if field == ENTITY {
            " and properties->>'namespace' = $1 and lower(btrim(properties->>'entityRef')) = any(array(select lower(btrim(x)) from unnest($2::text[]) x))"
        } else {
            " and properties->>'namespace' = $1 and properties->>'contentHash' = any($2)"
        };
        let rows = self.raw_records(filter, &[&ns, &vals]).await?;
        let keys: Vec<Lookup> = vals.iter().map(|val| lookup(ns, field, val)).collect();
        self.with_stage(|s| s.answer(field, &keys, rows));
        Ok(())
    }

    pub(super) async fn staged_lookup(
        &self,
        ns: &str,
        field: &'static str,
        val: &str,
    ) -> Result<Vec<MemoryFile>, StoreError> {
        let key = lookup(ns, field, val);
        if let Some(files) = self.with_stage(|s| s.answered(&key)).flatten() {
            return Ok(files);
        }
        self.load(ns, field, &[val.to_owned()]).await?;
        Ok(self
            .with_stage(|s| s.answered(&key))
            .flatten()
            .unwrap_or_default())
    }

    pub(super) async fn staged_record(
        &self,
        id: &str,
        lock: bool,
    ) -> Result<Option<MemoryFile>, StoreError> {
        let held = self
            .with_stage(|s| {
                s.files
                    .get(id)
                    .filter(|held| held.locked || !lock)
                    .map(|held| held.file.clone())
            })
            .flatten();
        if let Some(file) = held {
            return Ok(file);
        }
        let file = if lock {
            self.record_for_update(id).await?
        } else {
            self.raw_records(" and id = $1", &[&id]).await?.pop()
        };
        self.with_stage(|s| s.hold(id, file.clone(), lock));
        Ok(file)
    }

    pub(super) fn mint(&self, id: &str) -> bool {
        self.with_stage(|s| {
            s.file(id).is_none() && {
                s.minted.insert(id.to_owned());
                true
            }
        })
        .unwrap_or(false)
    }

    pub(super) fn stages_new(&self, id: &str) -> bool {
        self.with_stage(|s| s.minted.contains(id) && s.file(id).is_none())
            .unwrap_or(false)
    }

    pub(super) async fn stage_update(
        &self,
        id: &str,
        patch: &MemoryPatch,
        clear: &[&str],
    ) -> Result<Option<MemoryFile>, StoreError> {
        let Some(before) = self.staged_record(id, true).await? else {
            return Ok(None);
        };
        let after = self.patched(&before, id, patch, clear)?;
        self.stage_memory(Some(before), &after).await?;
        Ok(Some(after))
    }

    pub(super) async fn stage_memory(
        &self,
        before: Option<MemoryFile>,
        after: &MemoryFile,
    ) -> Result<(), StoreError> {
        let id = after.frontmatter.id().unwrap_or_default();
        let change = Change {
            id: id.to_owned(),
            before: before.as_ref().and_then(graph_facts),
            after: graph_facts(after),
        };
        let moved = change.before != change.after && self.ontology().is_some();
        if moved && self.names_hidden(&change).await? {
            self.settle().await?;
        }
        self.with_stage(|s| {
            s.put(before, as_stored(after));
            if moved {
                s.rebuild.get_or_insert_default().changes.push(change);
            }
        });
        if after.frontmatter.status() == Some(MemoryStatus::Forgotten) {
            self.flush().await?;
            self.erase_history(id).await?;
        }
        Ok(())
    }

    async fn names_hidden(&self, change: &Change) -> Result<bool, StoreError> {
        let hidden: HashSet<String> = self
            .with_stage(|s| {
                let hidden = s.rebuild.iter().flat_map(|r| &r.hidden);
                hidden.map(|(_, name)| name.clone()).collect()
            })
            .unwrap_or_default();
        if hidden.is_empty() {
            return Ok(false);
        }
        let names = self.bare_names(std::slice::from_ref(change)).await?;
        Ok(names.iter().any(|name| hidden.contains(name)))
    }

    pub(super) fn stage_recurrence(&self, id: &str, at: &str) {
        self.with_stage(|s| {
            s.rows.recurrences.push((id.to_owned(), at.to_owned()));
        });
    }

    async fn stage_aliases(&self) -> Result<Arc<AliasTable>, StoreError> {
        if let Some(table) = self.with_stage(|s| s.aliases.clone()).flatten() {
            return Ok(table);
        }
        let rows = match self.with_stage(|s| s.alias_rows.take()).flatten() {
            Some(rows) => rows,
            None => {
                self.flush_rows().await?;
                self.raw_aliases().await?
            }
        };
        let table = Arc::new(merged(&rows));
        self.with_stage(|s| {
            s.alias_rows = Some(rows);
            s.aliases = Some(Arc::clone(&table));
        });
        Ok(table)
    }

    async fn bare_names(&self, changes: &[Change]) -> Result<BTreeSet<String>, StoreError> {
        let Some(ontology) = self.ontology() else {
            return Ok(BTreeSet::new());
        };
        let aliases = self.stage_aliases().await?;
        let resolve = |name: &str| aliases.resolve(name);
        Ok(changes
            .iter()
            .flat_map(|c| [&c.before, &c.after])
            .flatten()
            .flat_map(|f| named(f, &resolve))
            .map(|(_, name)| bare_entity_name_in(&ontology.vocab, &name).to_owned())
            .collect())
    }

    fn note_node(&self, node: &Node) {
        let Some((_, name)) = self
            .ontology()
            .and_then(|ontology| explicit_name(&ontology.vocab, node))
        else {
            return;
        };
        self.with_stage(|s| {
            if let Some(rebuild) = &mut s.rebuild {
                rebuild.hidden.push((node.id.clone(), name));
            }
        });
    }

    fn rebuild_whole(&self, alias: &str) {
        self.with_stage(|s| {
            s.aliases = None;
            let rebuild = s.rebuild.get_or_insert_default();
            rebuild.whole = true;
            rebuild.hidden.clear();
            rebuild
                .joined
                .push((rebuild.changes.len(), alias.to_owned()));
        });
    }

    fn pending_alias(&self, node: &Node) -> Option<AliasRow> {
        let seq = match node.properties.get("seq") {
            None | Some(Value::Null) => None,
            Some(seq) => Some(seq.as_i64()?),
        };
        self.alias_row(node.properties.clone(), PENDING, seq, node.id.clone())
            .ok()
    }

    pub(super) async fn stage_node(&self, node: &Node) -> Result<(), StoreError> {
        if node.kind != ALIAS {
            self.note_node(node);
        }
        self.with_stage(|s| {
            s.kinds.insert(node.id.clone(), (node.kind.clone(), false));
            s.childless.insert(node.id.clone());
            s.rows.nodes.push(node.clone());
        });
        if node.kind == ALIAS {
            let row = self.pending_alias(node);
            self.with_stage(|s| {
                s.alias_rows = s.alias_rows.take().zip(row).map(|(mut rows, row)| {
                    rows.push(row);
                    rows.sort_by(|a, b| a.order.cmp(&b.order));
                    rows
                });
            });
            self.rebuild_whole(&node.id);
        }
        Ok(())
    }

    pub(super) async fn stage_edge(&self, edge: &Edge) -> Result<bool, StoreError> {
        let ends = [edge.from.clone(), edge.to.clone()];
        let kinds = self.stage_kinds(&ends).await?;
        if !ends.iter().all(|end| kinds.contains_key(end)) {
            return Ok(false);
        }
        self.with_stage(|s| {
            s.childless.remove(&edge.from);
            s.rows.edges.push(edge.clone());
        });
        Ok(true)
    }

    pub(super) async fn stage_kinds(
        &self,
        ids: &[String],
    ) -> Result<BTreeMap<String, String>, StoreError> {
        let mut out: BTreeMap<String, String> = BTreeMap::new();
        let mut miss: Vec<&str> = Vec::new();
        self.with_stage(|s| {
            for id in ids {
                match s.kind_of(id) {
                    Some(kind) => {
                        out.insert(id.clone(), kind.to_owned());
                    }
                    None => miss.push(id),
                }
            }
        });
        if miss.is_empty() {
            return Ok(out);
        }
        let mut found = self.node_origins(&miss).await?;
        if self.rebuilding() && found.iter().any(|(_, _, derived)| *derived) {
            self.flush().await?;
            found = self.node_origins(&miss).await?;
        }
        self.with_stage(|s| {
            for (id, kind, derived) in &found {
                s.kinds.insert(id.clone(), (kind.clone(), *derived));
            }
        });
        out.extend(found.into_iter().map(|(id, kind, _)| (id, kind)));
        Ok(out)
    }

    async fn node_origins(&self, ids: &[&str]) -> Result<Vec<(String, String, bool)>, StoreError> {
        let rows = self
            .active_client()?
            .query(NODE_ORIGINS, &[&ids])
            .await
            .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| (row.get(0), row.get(1), row.get(2)))
            .collect())
    }

    async fn node_state(&self, id: &str) -> Result<Option<NodeState>, StoreError> {
        let row = self
            .active_client()?
            .query_opt(NODE_STATE, &[&id])
            .await
            .map_err(store_error)?;
        Ok(row.map(|row| NodeState {
            kind: row.get(0),
            name: row.get(1),
            derived: row.get(2),
        }))
    }

    pub(super) async fn stage_set_node(&self, node: &Node) -> Result<bool, StoreError> {
        self.flush_rows().await?;
        let Some(held) = self.node_state(&node.id).await? else {
            return Ok(false);
        };
        let name = node.properties.get("name").and_then(Value::as_str);
        let moves = held.kind != node.kind || held.name.as_deref() != name;
        let alias = held.kind == ALIAS || node.kind == ALIAS;
        if self.rebuilding() && (held.derived || moves || alias) {
            self.flush().await?;
            if self.node_state(&node.id).await?.is_none() {
                return Ok(false);
            }
        }
        self.replace_node(node).await?;
        self.mark_dirty(node.kind == ALIAS);
        self.with_stage(|s| {
            s.kinds.insert(node.id.clone(), (node.kind.clone(), false));
            if alias {
                s.alias_rows = None;
                s.aliases = None;
            }
        });
        if node.kind == ALIAS {
            self.rebuild_whole(&node.id);
        }
        Ok(true)
    }

    pub(super) async fn stage_close_node(&self, id: &str) -> Result<bool, StoreError> {
        self.flush_rows().await?;
        let Some(held) = self.node_state(id).await? else {
            return Ok(false);
        };
        if self.rebuilding()
            && (held.derived || held.kind == ALIAS || self.names_an_entity(&held).await?)
        {
            self.flush().await?;
        }
        let closed = self.close_entity(id).await?;
        self.with_stage(|s| {
            s.kinds.remove(id);
            s.childless.remove(id);
            if held.kind == ALIAS {
                s.alias_rows = None;
                s.aliases = None;
            }
        });
        Ok(closed)
    }

    async fn names_an_entity(&self, held: &NodeState) -> Result<bool, StoreError> {
        let Some(ontology) = self.ontology() else {
            return Ok(false);
        };
        let node = Node {
            kind: held.kind.clone(),
            properties: held
                .name
                .iter()
                .map(|name| ("name".to_owned(), Value::from(name.as_str())))
                .collect(),
            ..Node::default()
        };
        let Some((_, name)) = explicit_name(&ontology.vocab, &node) else {
            return Ok(false);
        };
        let aliases = self.stage_aliases().await?;
        let resolve = |spelling: &str| aliases.resolve(spelling);
        let rows = self
            .active_client()?
            .query(SPELLINGS, &[])
            .await
            .map_err(store_error)?;
        Ok(rows.iter().any(|row| {
            let resolved = resolved_entity_ref(row.get(0), Some(&resolve));
            bare_entity_name_in(&ontology.vocab, &resolved) == name
        }))
    }

    pub(super) async fn settle_edge(&self, id: &str, ends: &[String]) -> Result<(), StoreError> {
        self.flush_rows().await?;
        if self.rebuilding() {
            self.stage_kinds(ends).await?;
        }
        if !self.rebuilding() {
            return Ok(());
        }
        let derived = self
            .active_client()?
            .query_opt(EDGE_IS_DERIVED, &[&id])
            .await
            .map_err(store_error)?
            .is_some_and(|row| row.get(0));
        if derived {
            self.flush().await?;
        }
        Ok(())
    }

    pub(super) fn stage_moved_edge(&self, from: &str) {
        self.with_stage(|s| s.childless.remove(from));
    }

    pub(super) async fn has_no_edges_from(&self, ids: &[String]) -> Result<bool, StoreError> {
        let (childless, unsaved) = self
            .with_stage(|s| {
                (
                    ids.iter().all(|id| s.childless.contains(id)),
                    ids.iter().any(|id| s.unsaved_edges_from(id)),
                )
            })
            .unwrap_or_default();
        if unsaved {
            self.flush_rows().await?;
        }
        Ok(childless)
    }
}

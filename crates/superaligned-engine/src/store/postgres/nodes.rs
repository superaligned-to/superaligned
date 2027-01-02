use std::collections::BTreeMap;

use crate::core::graph::types::{GraphStats, Node};
use crate::core::search::nodes::Cmp;
use crate::core::types::SourceNode;
use serde_json::Value;
use tokio_postgres::Row;

use super::aliases::ALIAS;
use super::client::Param;
use super::derive::Scope;
use super::record::{Counters, NODE_COLUMNS, file_of, json, node_of, object};
use super::{Backend, PostgresStorage, fresh_id, store_error};
use crate::store::port::{Candidates, StoreError};
use crate::store::schema::METADATA_MISSING;

const NODE_KINDS: &str = "select id, type from nodes where id = any($1) and revision_to is null";

const GRAPH_COUNTS: &str = "select 'revision', '', revision from schema_version where singleton \
union all select 'node', type, count(*) from nodes where revision_to is null group by 2 \
union all select 'edge', type, count(*) from edges where revision_to is null group by 2 \
union all select 'agent', properties->>'agent', count(*) from nodes \
where revision_to is null and properties ? 'agent' and btrim(coalesce(properties->>'agent', '')) <> '' group by 2 \
union all select 'status', lower(btrim(properties->>'status')), count(*) from nodes \
where revision_to is null and lower(btrim(coalesce(properties->>'status', ''))) in ('active', 'candidate', 'dormant', 'superseded', 'retired', 'archived', 'forgotten') \
and (btrim(coalesce(properties->>'supersessionCause', '')) = '' or btrim(coalesce(properties->>'supersededBy', '')) <> '') group by 2";

const SELECT_REVISION: &str = "select revision from schema_version where singleton";

const INSERT_NODE: &str = "with identity as (insert into node_ids(id) values ($1) on conflict do nothing) \
insert into nodes(id, revision_from, type, properties, content, valid_at, invalid_at, provenance) \
values ($1, -1, $2, $3::text::jsonb, $4, $5, $6, $7::text::jsonb)";

const REPLACE_NODE: &str = "with old as (select * from nodes where id = $1 and revision_to is null and revision_from >= 0), \
new as (update nodes set revision_from = -1, type = $2, properties = $3::text::jsonb, content = $4, valid_at = $5, invalid_at = $6, provenance = $7::text::jsonb \
where id = $1 and revision_to is null returning 1) \
insert into nodes(id, revision_from, revision_to, type, properties, content, valid_at, invalid_at, provenance) \
select id, revision_from, -1, type, properties, content, valid_at, invalid_at, provenance from old where exists (select 1 from new)";

const INSERT_NODES: &str = "with want as (\
select * from unnest($1::text[], $2::text[], $3::text[], $4::text[], $5::text[], $6::text[], $7::text[]) \
as w(id, kind, props, content, valid_at, invalid_at, provenance)\
), \
identity as (insert into node_ids(id) select id from want on conflict do nothing returning id) \
insert into nodes(id, revision_from, type, properties, content, valid_at, invalid_at, provenance) \
select id, -1, kind, props::jsonb, content, valid_at, invalid_at, provenance::jsonb \
from want where id in (select id from identity)";

const REPLACE_RECORDS: &str = "with want as (\
select * from unnest($1::text[], $2::text[], $3::text[], $4::text[], $5::text[], $6::text[], $7::text[]) \
as w(id, kind, props, content, valid_at, invalid_at, provenance)\
), \
old as (\
select n.* from nodes n where n.id = any($1) and n.revision_to is null and n.revision_from >= 0\
), \
updated as (\
update nodes n \
set revision_from = -1, type = w.kind, properties = w.props::jsonb, content = w.content, \
valid_at = w.valid_at, invalid_at = w.invalid_at, provenance = w.provenance::jsonb \
from want w where n.id = w.id and n.revision_to is null \
returning n.id\
), \
archived as (\
insert into nodes(id, revision_from, revision_to, type, properties, content, valid_at, invalid_at, provenance) \
select id, revision_from, -1, type, properties, content, valid_at, invalid_at, provenance \
from old where id in (select id from updated)\
) \
select count(*)::bigint from updated";

const REPLACE_NODES_BATCH: &str = "with want as (\
select * from unnest($1::text[], $2::text[], $3::text[], $4::text[], $5::text[], $6::text[], $7::text[]) \
as w(id, kind, props, content, valid_at, invalid_at, provenance)\
), \
locked as (\
select n.id from nodes n join want w on w.id = n.id \
where n.revision_to is null and n.content is null order by n.id collate \"C\" for update\
), \
old as (\
select n.* from nodes n join locked l on l.id = n.id \
where n.revision_to is null and n.revision_from >= 0\
), \
updated as (\
update nodes n \
set revision_from = -1, type = w.kind, properties = w.props::jsonb, content = w.content, \
valid_at = w.valid_at, invalid_at = w.invalid_at, provenance = w.provenance::jsonb \
from want w join locked l on l.id = w.id \
where n.id = l.id and n.revision_to is null \
returning n.id\
), \
archived as (\
insert into nodes(id, revision_from, revision_to, type, properties, content, valid_at, invalid_at, provenance) \
select id, revision_from, -1, type, properties, content, valid_at, invalid_at, provenance \
from old where id in (select id from updated)\
) \
select count(*)::bigint from updated";

const LOCK_ENTITY: &str = "select revision_from from nodes where id = $1 and revision_to is null and content is null for update";

const CLOSE_NODE: &str = "update nodes set revision_to = -1 where id = $1 and revision_to is null";

const DROP_UNSEEN_NODE: &str = "with gone as (delete from nodes where id = $1 and revision_from < 0) \
delete from node_ids i where i.id = $1 and not exists (select 1 from nodes n where n.id = $1 and n.revision_from >= 0)";

const CLOSE_EDGES_OF: &str = "with gone as (delete from edges where (src = $1 or dst = $1) and revision_to is null and revision_from < 0) \
update edges set revision_to = -1 where (src = $1 or dst = $1) and revision_to is null and revision_from >= 0";

const ERASE_NODE: &str = "with gone_edges as (delete from edges where properties->>'origin' = $1), \
gone_node as (delete from node_ids where id = $1 returning id) \
insert into node_tombstones(id, erased_at_revision) \
select id, -1 from gone_node \
on conflict (id) do update set erased_at_revision = excluded.erased_at_revision \
returning id";

const SELECT_SOURCES: &str = "with cited as (select dst as id, array_agg(src order by src) as cites from edges \
where type = 'source' and revision_to is null and src = any($1) group by dst), \
hit as (select n.id, n.type, n.properties->>'session' as session, n.properties, c.cites from nodes n join cited c on c.id = n.id \
where n.revision_to is null), \
seq as (select n.id, n.type, n.properties->>'session' as session, \
row_number() over (partition by n.type, n.properties->>'session' order by n.properties->>'at', n.id) as pos \
from nodes n where n.content is null and n.revision_to is null \
and n.properties->>'session' in (select session from hit) and n.type in (select type from hit)), \
core as (select s.type, s.session, s.pos from seq s join cited c on c.id = s.id), \
near as (select distinct s.id, s.pos from seq s join core k on k.type = s.type and k.session = s.session \
and s.pos between k.pos - $2 and k.pos + $2) \
select n.id, m.properties::text, n.pos, coalesce(c.cites, '{}') from near n \
join nodes m on m.id = n.id and m.revision_to is null left join cited c on c.id = n.id \
union all select id, properties::text, 0, cites from hit where session is null";

const SELECT_TOMBSTONE: &str = "select erased_at_revision from node_tombstones where id = $1";

const NODE_CHANGES: &str = "select id from (\
select id from nodes \
where (revision_from > $1 and revision_from <= $2) \
or (revision_to > $1 and revision_to <= $2) \
union \
select id from node_tombstones \
where erased_at_revision > $1 and erased_at_revision <= $2\
) changed \
order by id collate \"C\"";

const CHANGED_NODES: &str = "with changed as (\
select id from nodes where revision_from > $1 and revision_from <= $2 \
union select id from nodes where revision_to > $1 and revision_to <= $2 \
union select id from node_tombstones where erased_at_revision > $1 and erased_at_revision <= $2\
), \
page as (select id from changed where $5::text is null or id collate \"C\" > $5 order by id collate \"C\" limit $3 offset $4) \
select n.id, n.type, n.properties::text, n.content, n.valid_at, n.invalid_at, n.provenance::text, page.id as changed_id \
from page left join nodes n on n.id = page.id and n.revision_from between 0 and $2 \
and (n.revision_to is null or n.revision_to < 0 or n.revision_to > $2) \
order by page.id collate \"C\"";

const ERASE_HISTORY: &str = "with gone as (delete from edges where (src = $1 or dst = $1 or properties->>'origin' = $1) and revision_to is not null) \
delete from nodes where id = $1 and revision_to is not null";

const LIVE: &str = "revision_to is null";

const AT_REVISION: &str = "revision_from >= 0 and revision_from <= $1 and (revision_to is null or revision_to < 0 or revision_to > $1)";

pub struct Changes<T> {
    pub rows: Vec<T>,
    pub removed: Vec<String>,
    pub next_after: Option<String>,
}

pub(super) fn ordered_by_id(table: &str, columns: &str, conds: &str, page: &str) -> String {
    if page.is_empty() {
        return format!("select {columns} from {table} where {conds} order by id collate \"C\"");
    }
    format!(
        "select {columns} from {table} where {conds} and id = any(array(\
        select id from {table} where {conds} order by id collate \"C\"{page})) \
        order by id collate \"C\""
    )
}

impl Backend {
    pub(super) async fn changes_between<T>(
        &self,
        sql: &str,
        read: fn(&Row) -> Result<T, StoreError>,
        [since, rev]: [i64; 2],
        limit: usize,
        offset: usize,
        after: Option<&str>,
    ) -> Result<Changes<T>, StoreError> {
        let cap = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);
        let skip = i64::try_from(offset).unwrap_or(i64::MAX);
        let found = self
            .work_client()
            .await?
            .client()
            .query(sql, &[&since, &rev, &cap, &skip, &after])
            .await
            .map_err(store_error)?;
        let mut out = Changes {
            rows: Vec::new(),
            removed: Vec::new(),
            next_after: found
                .get(limit)
                .and(found.iter().take(limit).next_back())
                .map(|row| row.get("changed_id")),
        };
        for row in found.iter().take(limit) {
            if row.get::<_, Option<String>>(0).is_some() {
                out.rows.push(read(row)?);
            } else {
                out.removed.push(row.get("changed_id"));
            }
        }
        Ok(out)
    }
}

pub(super) fn versions_at(columns: &str, table: &str, rev: Option<i64>) -> String {
    let at = if rev.is_some() { AT_REVISION } else { LIVE };
    format!("select {columns} from {table} where {at} order by id collate \"C\"")
}

fn storable(text: &str) -> bool {
    !text.contains('\0')
}

fn property_order(p: usize, descending: bool) -> String {
    let dir = if descending { " desc" } else { "" };
    let kind = format!("jsonb_typeof(properties -> ${p}::text)");
    let text = format!("(properties ->> ${p}::text)");
    format!(
        "case {kind} when 'number' then 0 when 'string' then 1 when 'boolean' then 2 else 3 end, \
case {kind} when 'number' then {text}::numeric end{dir}, \
case {kind} when 'string' then {text} end collate \"C\"{dir}, \
case {kind} when 'boolean' then {text}::boolean end{dir}, "
    )
}

struct NodeColumns<'a> {
    ids: Vec<&'a str>,
    kinds: Vec<&'a str>,
    props: Vec<String>,
    contents: Vec<Option<&'a str>>,
    valid_ats: Vec<Option<&'a str>>,
    invalid_ats: Vec<Option<&'a str>>,
    provenances: Vec<String>,
}

impl<'a> NodeColumns<'a> {
    fn of(nodes: &[&'a Node]) -> Result<Self, StoreError> {
        Ok(Self {
            ids: nodes.iter().map(|n| n.id.as_str()).collect(),
            kinds: nodes.iter().map(|n| n.kind.as_str()).collect(),
            props: nodes
                .iter()
                .map(|n| json(&n.properties))
                .collect::<Result<_, _>>()?,
            contents: nodes.iter().map(|n| n.content.as_deref()).collect(),
            valid_ats: nodes.iter().map(|n| n.valid_at.as_deref()).collect(),
            invalid_ats: nodes.iter().map(|n| n.invalid_at.as_deref()).collect(),
            provenances: nodes
                .iter()
                .map(|n| json(&n.provenance))
                .collect::<Result<_, _>>()?,
        })
    }

    fn params(&self) -> [&dyn Param; 7] {
        [
            &self.ids,
            &self.kinds,
            &self.props,
            &self.contents,
            &self.valid_ats,
            &self.invalid_ats,
            &self.provenances,
        ]
    }
}

impl Backend {
    pub(super) async fn insert_node(&self, node: &Node) -> Result<(), StoreError> {
        self.write_node(INSERT_NODE, node).await
    }

    pub(super) async fn replace_node(&self, node: &Node) -> Result<(), StoreError> {
        self.write_node(REPLACE_NODE, node).await
    }

    pub(super) async fn insert_nodes(&self, nodes: &[&Node]) -> Result<bool, StoreError> {
        if nodes.is_empty() {
            return Ok(true);
        }
        let cols = NodeColumns::of(nodes)?;
        let added = self
            .active_client()?
            .execute(INSERT_NODES, &cols.params())
            .await
            .map_err(store_error)?;
        self.mark_versions();
        Ok(usize::try_from(added).is_ok_and(|n| n == nodes.len()))
    }

    pub(super) async fn replace_records(&self, nodes: &[&Node]) -> Result<bool, StoreError> {
        if nodes.is_empty() {
            return Ok(true);
        }
        let cols = NodeColumns::of(nodes)?;
        let row = self
            .active_client()?
            .query_one(REPLACE_RECORDS, &cols.params())
            .await
            .map_err(store_error)?;
        self.mark_versions();
        Ok(usize::try_from(row.get::<_, i64>(0)).is_ok_and(|n| n == nodes.len()))
    }

    async fn write_node(&self, statement: &str, node: &Node) -> Result<(), StoreError> {
        let properties = json(&node.properties)?;
        let provenance = json(&node.provenance)?;
        self.active_client()?
            .execute(
                statement,
                &[
                    &node.id,
                    &node.kind,
                    &properties,
                    &node.content,
                    &node.valid_at,
                    &node.invalid_at,
                    &provenance,
                ],
            )
            .await
            .map_err(store_error)?;
        self.mark_versions();
        Ok(())
    }

    pub(super) async fn close_entity(&self, id: &str) -> Result<bool, StoreError> {
        let client = self.active_client()?;
        let Some(open) = client
            .query_opt(LOCK_ENTITY, &[&id])
            .await
            .map_err(store_error)?
        else {
            return Ok(false);
        };
        client
            .execute(CLOSE_EDGES_OF, &[&id])
            .await
            .map_err(store_error)?;
        let statement = if open.get::<_, i64>(0) < 0 {
            DROP_UNSEEN_NODE
        } else {
            CLOSE_NODE
        };
        client
            .execute(statement, &[&id])
            .await
            .map_err(store_error)?;
        self.mark_versions();
        self.mark_dirty(false);
        Ok(true)
    }

    pub(super) async fn erase_node(&self, id: &str) -> Result<bool, StoreError> {
        let erased = self
            .active_client()?
            .query_opt(ERASE_NODE, &[&id])
            .await
            .map_err(store_error)?
            .is_some();
        if erased {
            self.mark_versions();
        }
        Ok(erased)
    }

    pub(super) async fn erase_history(&self, id: &str) -> Result<(), StoreError> {
        self.active_client()?
            .execute(ERASE_HISTORY, &[&id])
            .await
            .map_err(store_error)?;
        Ok(())
    }
}

fn record_refused() -> StoreError {
    StoreError::message("a node with content is a record and is written as a memory")
}

impl PostgresStorage {
    pub async fn revision(&self) -> Result<i64, StoreError> {
        let row = self
            .backend
            .work_client()
            .await?
            .client()
            .query_opt(SELECT_REVISION, &[])
            .await
            .map_err(store_error)?;
        row.map(|row| row.get(0))
            .ok_or_else(|| StoreError::message(METADATA_MISSING))
    }

    pub async fn nodes_at(&self, rev: Option<i64>) -> Result<Vec<Node>, StoreError> {
        let sql = versions_at(NODE_COLUMNS, "nodes", rev);
        let client = self.backend.work_client().await?;
        let rows = match rev {
            Some(rev) => client.client().query(&sql, &[&rev]).await,
            None => client.client().query(&sql, &[]).await,
        }
        .map_err(store_error)?;
        rows.iter().map(node_of).collect()
    }

    pub async fn candidate_nodes(
        &self,
        ask: Candidates<'_>,
        cap: usize,
    ) -> Result<(Vec<Node>, bool), StoreError> {
        let nested = |path: &str| path.contains('.') || !storable(path);
        if ask.order_by.is_some_and(|(by, _)| nested(by)) {
            return Ok((self.nodes_at(ask.revision).await?, true));
        }
        let limit = i64::try_from(cap).unwrap_or(i64::MAX);
        let mut params: Vec<&dyn Param> = Vec::new();
        let at = match &ask.revision {
            Some(rev) => {
                params.push(rev);
                AT_REVISION
            }
            None => LIVE,
        };
        let mut conds = vec![at.to_owned()];
        if let Some(kind) = ask.kind.as_ref().filter(|k| storable(k)) {
            params.push(kind);
            conds.push(format!("type = ${}", params.len()));
        }
        for cond in ask.conditions.iter().filter(|c| !nested(&c.path)) {
            for cmp in &cond.cmps {
                let (op, want) = match cmp {
                    Cmp::Eq(Value::String(want)) => ("=", want),
                    Cmp::Gt(Value::String(want)) => (">", want),
                    Cmp::Gte(Value::String(want)) => (">=", want),
                    Cmp::Lt(Value::String(want)) => ("<", want),
                    Cmp::Lte(Value::String(want)) => ("<=", want),
                    _ => continue,
                };
                if !storable(want) {
                    continue;
                }
                params.push(&cond.path);
                params.push(want);
                let (path, val) = (params.len() - 1, params.len());
                conds.push(format!(
                    "jsonb_typeof(properties -> ${path}::text) = 'string' and (properties ->> ${path}::text) collate \"C\" {op} ${val}"
                ));
            }
        }
        let mut order = String::new();
        if let Some((by, descending)) = &ask.order_by {
            params.push(by);
            order = property_order(params.len(), *descending);
        }
        params.push(&limit);
        let sql = format!(
            "select {NODE_COLUMNS} from nodes where (id, revision_from) in (\
select id, revision_from from nodes where {} order by {order}id collate \"C\" limit ${}) order by id collate \"C\"",
            conds.join(" and "),
            params.len()
        );
        let client = self.backend.work_client().await?;
        let rows = client
            .client()
            .query(&sql, &params)
            .await
            .map_err(store_error)?;
        let nodes = rows.iter().map(node_of).collect::<Result<Vec<_>, _>>()?;
        let all = nodes.len() < cap;
        Ok((nodes, all))
    }

    pub async fn node_changes(
        &self,
        from_rev: i64,
        to_rev: i64,
    ) -> Result<Option<Vec<String>>, StoreError> {
        if from_rev < 0 || to_rev < from_rev {
            return Ok(None);
        }
        if to_rev == from_rev {
            return Ok(Some(Vec::new()));
        }
        let client = self.backend.work_client().await?;
        let rows = client
            .client()
            .query(NODE_CHANGES, &[&from_rev, &to_rev])
            .await
            .map_err(store_error)?;
        Ok(Some(rows.iter().map(|r| r.get(0)).collect()))
    }

    pub async fn changed_nodes(
        &self,
        since: i64,
        rev: i64,
        limit: usize,
        offset: usize,
        after: Option<&str>,
    ) -> Result<Changes<Node>, StoreError> {
        self.backend
            .changes_between(CHANGED_NODES, node_of, [since, rev], limit, offset, after)
            .await
    }

    pub async fn node_by_id(&self, id: &str, rev: Option<i64>) -> Result<Option<Node>, StoreError> {
        let client = self.backend.work_client().await?;
        let row = match rev {
            Some(rev) => {
                let sql = format!(
                    "select {NODE_COLUMNS} from nodes where id = $1 and revision_from >= 0 and revision_from <= $2 and (revision_to is null or revision_to < 0 or revision_to > $2)"
                );
                client.client().query_opt(&sql, &[&id, &rev]).await
            }
            None => {
                let sql =
                    format!("select {NODE_COLUMNS} from nodes where id = $1 and revision_to is null");
                client.client().query_opt(&sql, &[&id]).await
            }
        }
        .map_err(store_error)?;
        row.as_ref().map(node_of).transpose()
    }

    pub async fn list_nodes_filtered(
        &self,
        kind: Option<&str>,
        rev: Option<i64>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> Result<Vec<Node>, StoreError> {
        let limit_i64 = limit.map(|cap| i64::try_from(cap).unwrap_or(i64::MAX));
        let offset_i64 = offset.map(|skip| i64::try_from(skip).unwrap_or(i64::MAX));
        let mut conds: Vec<String> = Vec::new();
        let mut params: Vec<&dyn Param> = Vec::new();
        if let Some(ref r) = rev {
            params.push(r);
            let p = params.len();
            conds.push(format!(
                "revision_from >= 0 and revision_from <= ${p} and (revision_to is null or revision_to < 0 or revision_to > ${p})"
            ));
        } else {
            conds.push("revision_to is null".to_owned());
        }
        if let Some(ref k) = kind {
            params.push(k);
            conds.push(format!("type = ${}", params.len()));
        }
        let mut page = String::new();
        if let Some(ref cap) = limit_i64 {
            params.push(cap);
            page.push_str(&format!(" limit ${}", params.len()));
        }
        if let Some(ref skip) = offset_i64 {
            params.push(skip);
            page.push_str(&format!(" offset ${}", params.len()));
        }
        let sql = ordered_by_id("nodes", NODE_COLUMNS, &conds.join(" and "), &page);
        let client = self.backend.work_client().await?;
        let rows = client
            .client()
            .query(&sql, &params)
            .await
            .map_err(store_error)?;
        rows.iter().map(node_of).collect()
    }

    pub async fn graph_stats(&self) -> Result<GraphStats, StoreError> {
        if self.backend.in_transaction() {
            return self.count_graph().await;
        }
        let mut counted = self.backend.counted.lock().await;
        let rev = self.revision().await?;
        if let Some(stats) = counted.as_ref().filter(|stats| stats.revision == rev) {
            return Ok(stats.clone());
        }
        let stats = self.count_graph().await?;
        *counted = Some(stats.clone());
        Ok(stats)
    }

    async fn count_graph(&self) -> Result<GraphStats, StoreError> {
        let rows = self
            .backend
            .work_client()
            .await?
            .client()
            .query(GRAPH_COUNTS, &[])
            .await
            .map_err(store_error)?;
        let mut stats = GraphStats::default();
        for row in rows {
            let (what, name, n) = (row.get::<_, &str>(0), row.get::<_, String>(1), row.get(2));
            let count = u64::try_from(n).unwrap_or(0);
            match what {
                "revision" => stats.revision = n,
                "node" => {
                    stats.nodes = stats.nodes.saturating_add(count);
                    if name.is_empty() {
                        stats.untyped_nodes = count;
                    }
                    stats.node_types.insert(name, count);
                }
                "edge" => {
                    stats.edges = stats.edges.saturating_add(count);
                    stats.edge_types.insert(name, count);
                }
                "agent" => drop(stats.agents.insert(name, count)),
                _ => drop(stats.node_statuses.insert(name, count)),
            }
        }
        Ok(stats)
    }

    pub async fn node_kinds(&self, ids: &[String]) -> Result<BTreeMap<String, String>, StoreError> {
        if ids.is_empty() {
            return Ok(BTreeMap::new());
        }
        if self.backend.staging() {
            return self.backend.stage_kinds(ids).await;
        }
        let client = self.backend.work_client().await?;
        let rows = client
            .client()
            .query(NODE_KINDS, &[&ids])
            .await
            .map_err(store_error)?;
        Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
    }

    pub async fn nodes_by_types(&self, kinds: &[String]) -> Result<Vec<Node>, StoreError> {
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "select {NODE_COLUMNS} from nodes where revision_to is null and content is null and type = any($1) order by id collate \"C\""
        );
        self.backend.flush_rows().await?;
        let client = self.backend.raw_client().await?;
        let rows = client
            .client()
            .query(&sql, &[&kinds])
            .await
            .map_err(store_error)?;
        rows.iter().map(node_of).collect()
    }

    pub async fn nodes_by_ids(&self, ids: &[String]) -> Result<Vec<Node>, StoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "select {NODE_COLUMNS} from nodes where id = any($1) and revision_to is null order by id collate \"C\""
        );
        let client = self.backend.work_client().await?;
        let rows = client
            .client()
            .query(&sql, &[&ids])
            .await
            .map_err(store_error)?;
        rows.iter().map(node_of).collect()
    }

    pub async fn latest_nodes_by_ids(
        &self,
        ids: &[String],
    ) -> Result<Vec<(Node, bool)>, StoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "select distinct on (id) {NODE_COLUMNS}, (revision_to is not null) as closed from nodes where id = any($1) order by id, (revision_to is null) desc, revision_from desc"
        );
        let client = self.backend.work_client().await?;
        let rows = client
            .client()
            .query(&sql, &[&ids])
            .await
            .map_err(store_error)?;
        rows.iter()
            .map(|row| Ok((node_of(row)?, row.get::<_, bool>(7))))
            .collect()
    }

    pub async fn source_nodes(
        &self,
        ids: &[String],
        radius: i64,
    ) -> Result<Vec<SourceNode>, StoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows = self
            .backend
            .work_client()
            .await?
            .client()
            .query(SELECT_SOURCES, &[&ids, &radius])
            .await
            .map_err(store_error)?;
        rows.iter()
            .map(|row| {
                let props = object(&row.get::<_, String>(1))?;
                let text = |k: &str| props.get(k).and_then(Value::as_str).map(str::to_owned);
                Ok(SourceNode {
                    id: row.get(0),
                    session: text("session"),
                    pos: row.get(2),
                    role: text("role"),
                    at: text("at"),
                    content: text("content").unwrap_or_default(),
                    cites: row.get(3),
                })
            })
            .collect()
    }

    pub async fn add_node(&self, mut node: Node) -> Result<Node, StoreError> {
        if node.content.is_some() {
            return Err(record_refused());
        }
        node.id = fresh_id();
        let backend = &self.backend;
        if backend.staging() {
            backend.stage_node(&node).await?;
            return Ok(node);
        }
        backend
            .transaction_result(|| async {
                backend.insert_node(&node).await?;
                backend.mark_dirty(node.kind == ALIAS);
                if node.kind == ALIAS {
                    backend.derive(Scope::All).await?;
                }
                Ok(())
            })
            .await?;
        Ok(node)
    }

    pub async fn set_node(&self, node: &Node) -> Result<bool, StoreError> {
        if node.content.is_some() {
            return Err(record_refused());
        }
        let backend = &self.backend;
        if backend.staging() {
            return backend.stage_set_node(node).await;
        }
        backend
            .transaction_result(|| async {
                let client = backend.active_client()?;
                let open = client
                    .query_opt(LOCK_ENTITY, &[&node.id])
                    .await
                    .map_err(store_error)?;
                if open.is_none() {
                    return Ok(false);
                }
                backend.replace_node(node).await?;
                backend.mark_dirty(node.kind == ALIAS);
                if node.kind == ALIAS {
                    backend.derive(Scope::All).await?;
                }
                Ok(true)
            })
            .await
    }

    pub async fn set_nodes_batch(&self, nodes: &[Node]) -> Result<usize, StoreError> {
        if nodes.is_empty() {
            return Ok(0);
        }
        if nodes.len() == 1 {
            return Ok(usize::from(self.set_node(&nodes[0]).await?));
        }
        if nodes.iter().any(|node| node.content.is_some()) {
            return Err(record_refused());
        }
        let mut deduped: Vec<&Node> = Vec::with_capacity(nodes.len());
        let mut seen: std::collections::HashSet<&str> =
            std::collections::HashSet::with_capacity(nodes.len());
        for node in nodes.iter().rev() {
            if seen.insert(node.id.as_str()) {
                deduped.push(node);
            }
        }
        deduped.reverse();
        let cols = NodeColumns::of(&deduped)?;
        let has_alias = deduped.iter().any(|n| n.kind == ALIAS);
        let backend = &self.backend;
        backend
            .transaction_result(|| async {
                let row = backend
                    .active_client()?
                    .query_one(REPLACE_NODES_BATCH, &cols.params())
                    .await
                    .map_err(store_error)?;
                let count = usize::try_from(row.get::<_, i64>(0)).unwrap_or(0);
                if count > 0 {
                    backend.mark_versions();
                    backend.mark_dirty(has_alias);
                    if has_alias {
                        backend.derive(Scope::All).await?;
                    }
                }
                Ok(count)
            })
            .await
    }

    pub async fn close_node(&self, id: &str) -> Result<bool, StoreError> {
        let backend = &self.backend;
        if backend.staging() {
            return backend.stage_close_node(id).await;
        }
        backend
            .transaction_result(|| backend.close_entity(id))
            .await
    }

    pub async fn erase_node(&self, id: &str) -> Result<bool, StoreError> {
        let backend = &self.backend;
        backend
            .transaction_result(|| async {
                if backend.record_for_update(id).await?.is_some() {
                    backend.remove_memory(id).await?;
                    return Ok(true);
                }
                backend.derive_lock().await?;
                let erased = backend.erase_node(id).await?;
                if erased {
                    backend.mark_dirty(true);
                }
                Ok(erased)
            })
            .await
    }

    pub async fn node_versions(
        &self,
        id: &str,
    ) -> Result<Vec<crate::core::types::MemoryFile>, StoreError> {
        let sql =
            format!("select {NODE_COLUMNS} from nodes where id = $1 order by revision_from asc");
        let rows = self
            .backend
            .work_client()
            .await?
            .client()
            .query(&sql, &[&id])
            .await
            .map_err(store_error)?;
        rows.iter()
            .map(|row| {
                let node = node_of(row)?;
                let locator = self.backend.locator_for(&node.id);
                Ok(file_of(locator, node, &Counters::default()))
            })
            .collect()
    }

    pub async fn tombstone(&self, id: &str) -> Result<Option<i64>, StoreError> {
        let row = self
            .backend
            .work_client()
            .await?
            .client()
            .query_opt(SELECT_TOMBSTONE, &[&id])
            .await
            .map_err(store_error)?;
        Ok(row.map(|r| r.get(0)))
    }
}

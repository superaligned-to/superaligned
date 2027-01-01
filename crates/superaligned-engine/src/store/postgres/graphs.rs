use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use tokio_postgres::error::SqlState;

use crate::core::ontology::{GraphOntology, METAMODEL_GRAPH, OntologyRef};

use super::client::Client;
use super::{BEGIN, Backend, COMMIT, Pool, PostgresStorage, PostgresStore, ROLLBACK, store_error};
use crate::store::port::StoreError;
use crate::store::schema::{
    self, ADVISORY_XACT_LOCK, DEFAULT_GRAPH, DEFAULT_SCHEMA, catalog_lock_key, graph_schema,
    quote_schema,
};

const INDEX_RETRY: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 5 });

const SELECT_GRAPHS: &str = "select name, ontology_graph, ontology_revision, schemaless, is_default from graphs order by name collate \"C\"";
const SELECT_GRAPH_ROW: &str = "select name, ontology_graph, ontology_revision, schemaless, is_default, schema_name from graphs where name = $1";
const SELECT_GRAPH: &str = "select 1 from graphs where name = $1";
const SELECT_DEFAULT_GRAPH: &str = "select name from graphs where is_default limit 1";
const SELECT_NAMESPACE_OR_SCHEMA: &str = "select 1 from pg_namespace where nspname = $1 union all select 1 from graphs where schema_name = $1 limit 1";
const INSERT_GRAPH: &str = "insert into graphs(name, ontology_graph, ontology_revision, schemaless, is_default, schema_name) values ($1, $2, $3, $4, false, $5) on conflict do nothing";
const RENAME_GRAPH: &str = "update graphs set name = $2, schema_name = $3 where name = $1";
const RENAME_GRAPH_ONTOLOGY_REFS: &str =
    "update graphs set ontology_graph = $2 where ontology_graph = $1";
const MERGE_TOKEN_GRANTS: &str = "insert into token_grants(token_id, graph, scopes) select token_id, $2, scopes from token_grants where graph = $1 on conflict (token_id, graph) do update set scopes = token_grants.scopes | excluded.scopes";
const CLEAR_DEFAULT_GRAPH: &str =
    "update graphs set is_default = false where is_default and name <> $1";
const SET_DEFAULT_GRAPH: &str = "update graphs set is_default = true where name = $1";
const DELETE_GRAPH: &str = "delete from graphs where name = $1";
const DELETE_GRANTS: &str = "delete from token_grants where graph = $1";
const CLEAR_BASE_GRAPH_DATA: &str =
    "truncate table idempotency, node_ids, node_tombstones, recall_events, graph_events cascade";
const RESET_BASE_SCHEMA_VERSION: &str = "update schema_version set identity = $1::text::uuid, revision = 0, projection_revision = 0, derived_revision = null, derived_ontology = null where singleton";
const RECORD_DEFAULT_BINDING: &str = "update graphs set ontology_graph = $1, ontology_revision = $2, schemaless = $3 where is_default and ontology_graph is null and not schemaless";
const UPDATE_GRAPH_ONTOLOGY: &str = "update graphs set ontology_graph = $2, ontology_revision = $3, schemaless = $4 where name = $1";

fn encode_binding(binding: &GraphOntology) -> (Option<&str>, Option<i64>, bool) {
    match binding {
        GraphOntology::Unset => (None, None, false),
        GraphOntology::None => (None, None, true),
        GraphOntology::Metamodel => (Some(METAMODEL_GRAPH), Some(0), false),
        GraphOntology::Pinned(r) => (Some(r.graph.as_str()), Some(r.revision), false),
    }
}

fn decode_binding(
    ontology_graph: Option<String>,
    ontology_revision: Option<i64>,
    schemaless: bool,
) -> GraphOntology {
    if schemaless {
        return GraphOntology::None;
    }
    match (ontology_graph, ontology_revision) {
        (Some(g), _) if g == METAMODEL_GRAPH => GraphOntology::Metamodel,
        (Some(graph), Some(revision)) => GraphOntology::Pinned(OntologyRef { graph, revision }),
        _ => GraphOntology::Unset,
    }
}

fn graph_of(row: &tokio_postgres::Row) -> Graph {
    Graph {
        name: row.get(0),
        ontology_ref: decode_binding(row.get(1), row.get(2), row.get(3)),
        is_default: row.get(4),
    }
}

pub(super) async fn open_store(
    url: String,
    schema: String,
    graph: &str,
    max: usize,
) -> Result<PostgresStore, StoreError> {
    let pool = Arc::new(Pool::new(url, max));
    open_with_pool(pool, true, schema, graph).await
}

async fn try_upkeep(pool: &Arc<Pool>, schema: &str) -> Result<bool, StoreError> {
    let _turn = pool.index_turn.lock().await;
    let mut conn = pool.acquire(schema).await?;
    let done = schema::upkeep(conn.client(), schema).await?;
    conn.keep();
    Ok(done)
}

async fn upkeep(pool: Arc<Pool>, schema: String) {
    let done = loop {
        match try_upkeep(&pool, &schema).await {
            Ok(false) => tokio::time::sleep(INDEX_RETRY).await,
            done => break done,
        }
    };
    if let Err(err) = done
        && !pool.is_closed()
    {
        crate::core::log::warn(
            "store",
            "an index could not be built or a table not tidied; saves and recalls stay slower",
            &[
                ("schema", serde_json::Value::String(schema)),
                ("error", serde_json::Value::String(err.to_string())),
            ],
        );
    }
}

async fn open_with_pool(
    pool: Arc<Pool>,
    owns_pool: bool,
    schema: String,
    graph: &str,
) -> Result<PostgresStore, StoreError> {
    schema::validate_schema_name(&schema)?;
    let mut migration = pool.acquire(&schema).await?;
    migration
        .client()
        .execute(BEGIN, &[])
        .await
        .map_err(store_error)?;
    let migrated = async {
        if owns_pool && schema == DEFAULT_SCHEMA {
            schema::rename_legacy(migration.client()).await?;
        }
        let identity = schema::migrate(&migration.client_arc(), &schema).await?;
        let upkeep_is_due = schema::upkeep_is_due(migration.client()).await?;
        if let Some(vs) = schema::detect_pgvector(migration.client()).await? {
            schema::add_vector_columns(migration.client(), &vs).await?;
            let _ = pool
                .vectors
                .set(super::vectors::VectorBackend::pgvector(vs));
        }
        if owns_pool {
            schema::install_catalog(migration.client()).await?;
        }
        Ok((identity, upkeep_is_due))
    }
    .await;
    let (identity, upkeep_is_due) = match migrated {
        Ok(opened) => opened,
        Err(error) => {
            let _ = migration.client().execute(ROLLBACK, &[]).await;
            return Err(error);
        }
    };
    migration
        .client()
        .execute(COMMIT, &[])
        .await
        .map_err(store_error)?;
    migration.keep();
    drop(migration);
    if upkeep_is_due {
        tokio::spawn(upkeep(Arc::clone(&pool), schema.clone()));
    }
    let locked = Arc::clone(&pool.locked);
    let backend = Arc::new(Backend {
        pool,
        schema,
        owns_pool,
        closed: AtomicBool::new(false),
        graph: graph.to_owned(),
        identity,
        key_turns: std::sync::Mutex::new(HashMap::new()),
        locked,
        changes: crate::store::changes::ChangeLog::default(),
        ontology: std::sync::RwLock::new(None),
        idem_pruned: std::sync::Mutex::new(None),
        embedded: tokio::sync::Mutex::new(None),
        counted: tokio::sync::Mutex::new(None),
    });
    Ok(PostgresStore {
        storage: PostgresStorage { backend },
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Graph {
    pub name: String,
    pub ontology_ref: GraphOntology,
    pub is_default: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing {
    pub graph: Graph,
    pub identity: String,
}

type Slot = Arc<tokio::sync::Mutex<Option<PostgresStore>>>;

pub struct Graphs {
    default: PostgresStore,
    open: std::sync::Mutex<HashMap<String, Slot>>,
}

impl Graphs {
    #[must_use]
    pub fn new(default: PostgresStore) -> Self {
        Self {
            default,
            open: std::sync::Mutex::default(),
        }
    }

    fn slot(&self, name: &str) -> Slot {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = open.get(name) {
            return Arc::clone(slot);
        }
        open.retain(|_, slot| {
            Arc::strong_count(slot) > 1 || slot.try_lock().is_ok_and(|store| store.is_some())
        });
        Arc::clone(open.entry(name.to_owned()).or_default())
    }

    fn effective_schema(
        &self,
        name: &str,
        stored_schema: Option<&str>,
    ) -> Result<String, StoreError> {
        match stored_schema {
            Some(schema) => {
                schema::validate_schema_name(schema)?;
                Ok(schema.to_owned())
            }
            None => graph_schema(self.default.schema(), name),
        }
    }

    async fn allocate_schema(&self, client: &Client, name: &str) -> Result<String, StoreError> {
        let base = self.default.schema();
        let preferred = format!("{base}_g_{name}");
        if !schema::schema_name_is_valid(name) || !schema::schema_name_is_valid(&preferred) {
            return Err(StoreError::message("Invalid graph name"));
        }
        let taken = client
            .query_opt(SELECT_NAMESPACE_OR_SCHEMA, &[&preferred])
            .await
            .map_err(store_error)?;
        if taken.is_none() {
            return Ok(preferred);
        }
        let prefix = format!("{base}_g_g");
        let avail = 63usize.saturating_sub(prefix.len());
        if avail < 6 {
            return Err(StoreError::message("Invalid graph name"));
        }
        for _ in 0..16 {
            let hex = uuid::Uuid::new_v4().simple().to_string();
            let candidate = format!("{prefix}{}", &hex[..avail.min(12)]);
            let used = client
                .query_opt(SELECT_NAMESPACE_OR_SCHEMA, &[&candidate])
                .await
                .map_err(store_error)?;
            if used.is_none() {
                return Ok(candidate);
            }
        }
        Err(StoreError::message(format!(
            "failed to allocate schema for graph {name}"
        )))
    }

    pub async fn default_graph_name(&self) -> Result<String, StoreError> {
        let row = self
            .default
            .backend()
            .work_client()
            .await?
            .client()
            .query_opt(SELECT_DEFAULT_GRAPH, &[])
            .await
            .map_err(store_error)?;
        Ok(row
            .map(|r| r.get::<_, String>(0))
            .unwrap_or_else(|| DEFAULT_GRAPH.to_owned()))
    }

    pub async fn list(&self) -> Result<Vec<Graph>, StoreError> {
        let rows = self
            .default
            .backend()
            .work_client()
            .await?
            .client()
            .query(SELECT_GRAPHS, &[])
            .await
            .map_err(store_error)?;
        Ok(rows.iter().map(graph_of).collect())
    }

    pub async fn get(&self, name: &str) -> Result<Option<Graph>, StoreError> {
        let row = self
            .default
            .backend()
            .work_client()
            .await?
            .client()
            .query_opt(SELECT_GRAPH_ROW, &[&name])
            .await
            .map_err(store_error)?;
        Ok(row.as_ref().map(graph_of))
    }

    pub async fn standing(&self, name: &str) -> Result<Option<Standing>, StoreError> {
        let _ = graph_schema(self.default.schema(), name)?;
        let work = self.default.backend().work_client().await?;
        let client = work.client();
        let Some(row) = client
            .query_opt(SELECT_GRAPH_ROW, &[&name])
            .await
            .map_err(store_error)?
        else {
            return Ok(None);
        };
        let stored_schema: Option<String> = row.get(5);
        let schema = self.effective_schema(name, stored_schema.as_deref())?;
        let sql = format!(
            "select identity::text from {}.schema_version",
            quote_schema(&schema)
        );
        match client.query_one(&sql, &[]).await {
            Ok(found) => Ok(Some(Standing {
                graph: graph_of(&row),
                identity: found.get(0),
            })),
            Err(err)
                if err.code() == Some(&SqlState::UNDEFINED_TABLE)
                    || err.code() == Some(&SqlState::INVALID_SCHEMA_NAME) =>
            {
                Ok(None)
            }
            Err(err) => Err(store_error(err)),
        }
    }

    pub async fn create_graph(&self, name: &str) -> Result<PostgresStore, StoreError> {
        self.create_graph_with(name, &GraphOntology::Unset).await
    }

    pub async fn create_graph_with(
        &self,
        name: &str,
        binding: &GraphOntology,
    ) -> Result<PostgresStore, StoreError> {
        let _ = graph_schema(self.default.schema(), name)?;
        let (onto_graph, onto_rev, schemaless) = encode_binding(binding);
        let onto_graph = onto_graph.map(str::to_owned);
        let slot = self.slot(name);
        let mut open = slot.lock().await;
        let backend = self.default.backend();
        let lock_key = catalog_lock_key(self.default.schema());
        let schema = backend
            .transaction_result(|| async {
                let client = backend.active_client()?;
                client
                    .execute(ADVISORY_XACT_LOCK, &[&lock_key])
                    .await
                    .map_err(store_error)?;
                if client
                    .query_opt(SELECT_GRAPH, &[&name])
                    .await
                    .map_err(store_error)?
                    .is_some()
                {
                    return Err(StoreError::message(format!("graph {name} already exists")));
                }
                let schema = self.allocate_schema(&client, name).await?;
                let added = client
                    .execute(
                        INSERT_GRAPH,
                        &[&name, &onto_graph, &onto_rev, &schemaless, &schema],
                    )
                    .await
                    .map_err(store_error)?;
                if added == 0 {
                    return Err(StoreError::message(format!("graph {name} already exists")));
                }
                client
                    .execute(&format!("create schema {}", quote_schema(&schema)), &[])
                    .await
                    .map_err(store_error)?;
                Ok(schema)
            })
            .await?;
        let store = self.sibling(name, schema).await?;
        *open = Some(store.clone());
        Ok(store)
    }

    pub async fn open_graph(&self, name: &str) -> Result<Option<PostgresStore>, StoreError> {
        let _ = graph_schema(self.default.schema(), name)?;
        let slot = self.slot(name);
        let mut open = slot.lock().await;
        if open.is_some() {
            return Ok(open.clone());
        }
        let Some(row) = self
            .default
            .backend()
            .work_client()
            .await?
            .client()
            .query_opt(SELECT_GRAPH_ROW, &[&name])
            .await
            .map_err(store_error)?
        else {
            return Ok(None);
        };
        let stored_schema: Option<String> = row.get(5);
        let schema = self.effective_schema(name, stored_schema.as_deref())?;
        let store = if schema == self.default.schema() {
            let base = self.default.backend();
            let backend = Arc::new(Backend {
                pool: Arc::clone(&base.pool),
                schema,
                owns_pool: false,
                closed: AtomicBool::new(false),
                graph: name.to_owned(),
                identity: base.identity.clone(),
                key_turns: std::sync::Mutex::new(HashMap::new()),
                locked: Arc::clone(&base.locked),
                changes: crate::store::changes::ChangeLog::default(),
                ontology: std::sync::RwLock::new(None),
                idem_pruned: std::sync::Mutex::new(None),
                embedded: tokio::sync::Mutex::new(None),
                counted: tokio::sync::Mutex::new(None),
            });
            PostgresStore {
                storage: PostgresStorage { backend },
            }
        } else {
            self.sibling(name, schema).await?
        };
        *open = Some(store.clone());
        Ok(Some(store))
    }

    pub async fn forget(&self, name: &str) {
        self.slot(name).lock().await.take();
    }

    pub async fn update_graph(
        &self,
        name: &str,
        new_name: Option<&str>,
        is_default: Option<bool>,
    ) -> Result<Option<Graph>, StoreError> {
        let _ = graph_schema(self.default.schema(), name)?;
        if let Some(target) = new_name {
            let _ = graph_schema(self.default.schema(), target)?;
        }
        let target = new_name.filter(|target| *target != name);
        let mut names: Vec<&str> = std::iter::once(name).chain(target).collect();
        names.sort_unstable();
        let mut open = Vec::new();
        for name in names {
            open.push(self.slot(name).lock_owned().await);
        }
        let backend = self.default.backend();
        let lock_key = catalog_lock_key(self.default.schema());
        let updated = backend
            .transaction_result(|| async {
                let client = backend.active_client()?;
                client
                    .execute(ADVISORY_XACT_LOCK, &[&lock_key])
                    .await
                    .map_err(store_error)?;
                let Some(row) = client
                    .query_opt(SELECT_GRAPH_ROW, &[&name])
                    .await
                    .map_err(store_error)?
                else {
                    return Ok(None);
                };
                let current = graph_of(&row);
                let stored_schema: Option<String> = row.get(5);
                if is_default == Some(false) && current.is_default {
                    return Err(StoreError::message(
                        "cannot unset default graph directly; set is_default: true on another graph",
                    ));
                }
                if is_default == Some(true) && current.ontology_ref.is_metamodel() {
                    return Err(StoreError::message(
                        "schema graph cannot be set as the default graph",
                    ));
                }
                let mut active_name = name.to_owned();
                if let Some(target) = target {
                    if client
                        .query_opt(SELECT_GRAPH, &[&target])
                        .await
                        .map_err(store_error)?
                        .is_some()
                    {
                        return Err(StoreError::message(format!(
                            "graph {target} already exists"
                        )));
                    }
                    let resolved_schema = self.effective_schema(name, stored_schema.as_deref())?;
                    client
                        .execute(RENAME_GRAPH, &[&name, &target, &resolved_schema])
                        .await
                        .map_err(store_error)?;
                    client
                        .execute(RENAME_GRAPH_ONTOLOGY_REFS, &[&name, &target])
                        .await
                        .map_err(store_error)?;
                    client
                        .execute(MERGE_TOKEN_GRANTS, &[&name, &target])
                        .await
                        .map_err(store_error)?;
                    client
                        .execute(DELETE_GRANTS, &[&name])
                        .await
                        .map_err(store_error)?;
                    let quoted = quote_schema(&resolved_schema);
                    let nodes_table = format!("{quoted}.nodes");
                    let has_nodes: Option<String> = client
                        .query_one("select to_regclass($1)::text", &[&nodes_table])
                        .await
                        .map_err(store_error)?
                        .get(0);
                    if has_nodes.is_some() {
                        let lock_nodes =
                            format!("lock table {quoted}.nodes in share row exclusive mode");
                        client
                            .execute(&lock_nodes, &[])
                            .await
                            .map_err(store_error)?;
                        let rename_ns = format!(
                            "update {quoted}.nodes set properties = jsonb_set(properties, '{{namespace}}', to_jsonb($2::text), false) where properties->>'namespace' = $1"
                        );
                        client
                            .execute(&rename_ns, &[&name, &target])
                            .await
                            .map_err(store_error)?;
                        let bump_proj = format!(
                            "update {quoted}.schema_version set projection_revision = projection_revision + 1 where singleton"
                        );
                        client.execute(&bump_proj, &[]).await.map_err(store_error)?;
                    }
                    active_name = target.to_owned();
                }
                if is_default == Some(true) {
                    client
                        .execute(CLEAR_DEFAULT_GRAPH, &[&active_name])
                        .await
                        .map_err(store_error)?;
                    client
                        .execute(SET_DEFAULT_GRAPH, &[&active_name])
                        .await
                        .map_err(store_error)?;
                }
                let after = client
                    .query_opt(SELECT_GRAPH_ROW, &[&active_name])
                    .await
                    .map_err(store_error)?;
                Ok(after.as_ref().map(graph_of))
            })
            .await?;
        if updated.is_some() && target.is_some() {
            for mut store in open {
                if let Some(store) = store.take()
                    && !store.backend().owns_pool
                {
                    store.close().await?;
                }
            }
        }
        Ok(updated)
    }

    pub async fn drop_graph(&self, name: &str) -> Result<bool, StoreError> {
        let _ = graph_schema(self.default.schema(), name)?;
        let slot = self.slot(name);
        let mut open = slot.lock().await;
        let backend = self.default.backend();
        let lock_key = catalog_lock_key(self.default.schema());
        let dropped_schema = backend
            .transaction_result(|| async {
                let client = backend.active_client()?;
                client
                    .execute(ADVISORY_XACT_LOCK, &[&lock_key])
                    .await
                    .map_err(store_error)?;
                let Some(row) = client
                    .query_opt(SELECT_GRAPH_ROW, &[&name])
                    .await
                    .map_err(store_error)?
                else {
                    return Ok(None);
                };
                let is_default: bool = row.get(4);
                if is_default {
                    return Err(StoreError::message("the default graph cannot be dropped"));
                }
                let stored_schema: Option<String> = row.get(5);
                let schema = self.effective_schema(name, stored_schema.as_deref())?;
                client
                    .execute(DELETE_GRAPH, &[&name])
                    .await
                    .map_err(store_error)?;
                client
                    .execute(DELETE_GRANTS, &[&name])
                    .await
                    .map_err(store_error)?;
                if schema == self.default.schema() {
                    client
                        .batch_execute(CLEAR_BASE_GRAPH_DATA)
                        .await
                        .map_err(store_error)?;
                    let fresh_identity = uuid::Uuid::new_v4().to_string();
                    client
                        .execute(RESET_BASE_SCHEMA_VERSION, &[&fresh_identity])
                        .await
                        .map_err(store_error)?;
                } else {
                    client
                        .execute(
                            &format!("drop schema if exists {} cascade", quote_schema(&schema)),
                            &[],
                        )
                        .await
                        .map_err(store_error)?;
                }
                Ok(Some(schema))
            })
            .await?;
        if dropped_schema.is_some() {
            if let Some(store) = open.take()
                && !store.backend().owns_pool
            {
                store.close().await?;
            }
            return Ok(true);
        }
        Ok(false)
    }

    pub async fn set_graph_ontology(
        &self,
        name: &str,
        binding: &GraphOntology,
    ) -> Result<bool, StoreError> {
        let (onto_graph, onto_rev, schemaless) = encode_binding(binding);
        let onto_graph = onto_graph.map(str::to_owned);
        let updated = self
            .default
            .backend()
            .work_client()
            .await?
            .client()
            .execute(
                UPDATE_GRAPH_ONTOLOGY,
                &[&name, &onto_graph, &onto_rev, &schemaless],
            )
            .await
            .map_err(store_error)?;
        Ok(updated > 0)
    }

    pub async fn record_default_ontology_binding(
        &self,
        binding: &GraphOntology,
    ) -> Result<(), StoreError> {
        let (onto_graph, onto_rev, schemaless) = encode_binding(binding);
        let onto_graph = onto_graph.map(str::to_owned);
        self.default
            .backend()
            .work_client()
            .await?
            .client()
            .execute(
                RECORD_DEFAULT_BINDING,
                &[&onto_graph, &onto_rev, &schemaless],
            )
            .await
            .map_err(store_error)?;
        Ok(())
    }

    async fn sibling(&self, name: &str, schema: String) -> Result<PostgresStore, StoreError> {
        let backend = self.default.backend();
        open_with_pool(Arc::clone(&backend.pool), false, schema, name).await
    }
}

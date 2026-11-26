use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use bfm_core::ontology::{GraphOntology, METAMODEL_GRAPH, OntologyRef};
use tokio::sync::Semaphore;

use super::{
    BEGIN, Backend, COMMIT, LOCKED_RESERVE, Pool, PostgresStateStore, PostgresStorage,
    PostgresStore, ROLLBACK, chunk, graph, store_error,
};
use crate::cache::AnyCache;
use crate::port::StoreError;
use crate::schema::{self, DEFAULT_GRAPH, graph_schema, quote_schema};
use crate::upgrade::Backup;

const SELECT_GRAPHS: &str = "select name, ontology, ontology_graph, ontology_revision, schemaless from graphs order by name collate \"C\"";
const SELECT_GRAPH_ROW: &str = "select name, ontology, ontology_graph, ontology_revision, schemaless from graphs where name = $1";
const SELECT_GRAPH: &str = "select 1 from graphs where name = $1";
const INSERT_GRAPH: &str = "insert into graphs(name, ontology, ontology_graph, ontology_revision, schemaless) values ($1, $2, $3, $4, $5) on conflict do nothing";
const DELETE_GRAPH: &str = "delete from graphs where name = $1";
const DELETE_GRANTS: &str = "delete from token_grants where graph = $1";
const RECORD_ONTOLOGY: &str =
    "update graphs set ontology = $2 where name = $1 and ontology is null";
const RECORD_DEFAULT_BINDING: &str = "update graphs set ontology_graph = $2, ontology_revision = $3, schemaless = $4 where name = $1 and ontology_graph is null and not schemaless";
const SET_ONTOLOGY_BINDING: &str =
    "update graphs set ontology_graph = $2, ontology_revision = $3, schemaless = $4 where name = $1";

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
        ontology: row.get(1),
        ontology_ref: decode_binding(row.get(2), row.get(3), row.get(4)),
    }
}

/// Opens the store bound to `graph`, whose tables live in `schema`: the ladder
/// runs in one transaction under that schema's migration lock, and the
/// `default` graph's schema also gets the catalog. A store that holds data
/// leaves version 6 only once `backup` has taken its backup.
pub(super) async fn open_store(
    url: String,
    schema: String,
    graph: &str,
    cache: Option<Arc<AnyCache>>,
    max: usize,
    backup: Option<&dyn Backup>,
) -> Result<PostgresStore, StoreError> {
    schema::validate_schema_name(&schema)?;
    let pool = Arc::new(Pool::new(url, schema.clone(), max));
    // The migration runs on the first pooled connection inside its own
    // transaction; the same connection becomes the pool's first reusable one.
    let mut migration = pool.acquire().await?;
    migration
        .client()
        .execute(BEGIN, &[])
        .await
        .map_err(store_error)?;
    let migrated = match schema::migrate(&migration.client_arc(), &schema, backup).await {
        Ok(identity) if graph == DEFAULT_GRAPH => schema::install_catalog(migration.client())
            .await
            .map(|()| identity),
        other => other,
    };
    let identity = match migrated {
        Ok(identity) => identity,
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
    chunk::chunk_documents(migration.client(), &schema).await?;
    graph::backfill(migration.client()).await?;
    migration.keep();
    drop(migration);
    let backend = Arc::new(Backend {
        pool,
        graph: graph.to_owned(),
        cache,
        identity,
        key_turns: std::sync::Mutex::new(HashMap::new()),
        locked: Arc::new(Semaphore::new(max - LOCKED_RESERVE)),
        list_indexes: AtomicBool::new(false),
        changes: crate::changes::ChangeLog::default(),
        ontology: std::sync::RwLock::new(None),
    });
    backend.import_aliases().await?;
    Ok(PostgresStore {
        storage: PostgresStorage {
            backend: Arc::clone(&backend),
        },
        state: PostgresStateStore::new(backend),
    })
}

/// A catalog row. `ontology` lists the profile ids the graph resolved when it
/// was created; `None` means none has been recorded yet. `ontology_ref` holds
/// the tri-state graph ontology binding (pinned ontology graph+revision,
/// schemaless, metamodel, or unset).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Graph {
    pub name: String,
    pub ontology: Option<Vec<String>>,
    pub ontology_ref: GraphOntology,
}

/// The graphs of one installation: the catalog kept in the `default` graph's
/// schema, and the one open handle per graph that every caller shares.
pub struct Graphs {
    default: PostgresStore,
    open: tokio::sync::Mutex<HashMap<String, PostgresStore>>,
}

impl Graphs {
    #[must_use]
    pub fn new(default: PostgresStore) -> Self {
        Self {
            default,
            open: tokio::sync::Mutex::new(HashMap::new()),
        }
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

    /// Reads one graph's catalog row, or `None` when not listed.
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

    /// Creates graph `name` with its own schema and answers its handle.
    ///
    /// # Errors
    ///
    /// Refuses an invalid name before any statement runs, and a name the
    /// catalog already lists.
    pub async fn create_graph(
        &self,
        name: &str,
        ontology: &[String],
    ) -> Result<PostgresStore, StoreError> {
        self.create_graph_with(name, ontology, &GraphOntology::Unset)
            .await
    }

    /// Creates graph `name` with an explicit tri-state ontology binding recorded
    /// on the catalog row.
    pub async fn create_graph_with(
        &self,
        name: &str,
        ontology: &[String],
        binding: &GraphOntology,
    ) -> Result<PostgresStore, StoreError> {
        let schema = graph_schema(self.default.schema(), name)?;
        let (onto_graph, onto_rev, schemaless) = encode_binding(binding);
        let onto_graph = onto_graph.map(str::to_owned);
        let mut open = self.open.lock().await;
        let backend = self.default.backend();
        backend
            .transaction_result(|| async {
                let client = backend.active_client()?;
                let added = client
                    .execute(
                        INSERT_GRAPH,
                        &[&name, &ontology, &onto_graph, &onto_rev, &schemaless],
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
                Ok(())
            })
            .await?;
        let store = self.sibling(name, schema).await?;
        open.insert(name.to_owned(), store.clone());
        Ok(store)
    }

    /// The handle bound to graph `name`, opened and migrated on first use;
    /// `None` when the catalog does not list it.
    pub async fn open_graph(&self, name: &str) -> Result<Option<PostgresStore>, StoreError> {
        if name == DEFAULT_GRAPH {
            return Ok(Some(self.default.clone()));
        }
        let schema = graph_schema(self.default.schema(), name)?;
        let mut open = self.open.lock().await;
        if let Some(store) = open.get(name) {
            return Ok(Some(store.clone()));
        }
        let listed = self
            .default
            .backend()
            .work_client()
            .await?
            .client()
            .query_opt(SELECT_GRAPH, &[&name])
            .await
            .map_err(store_error)?;
        if listed.is_none() {
            return Ok(None);
        }
        let store = self.sibling(name, schema).await?;
        open.insert(name.to_owned(), store.clone());
        Ok(Some(store))
    }

    /// Closes graph `name`, then removes its schema, its catalog row and the
    /// token grants that name it in one transaction, so a later graph of the
    /// same name inherits none. Answers whether the catalog listed it.
    ///
    /// # Errors
    ///
    /// Refuses `default`: its schema holds the catalog.
    pub async fn drop_graph(&self, name: &str) -> Result<bool, StoreError> {
        if name == DEFAULT_GRAPH {
            return Err(StoreError::message("the default graph cannot be dropped"));
        }
        let schema = graph_schema(self.default.schema(), name)?;
        let mut open = self.open.lock().await;
        if let Some(store) = open.remove(name) {
            store.close().await?;
        }
        let backend = self.default.backend();
        backend
            .transaction_result(|| async {
                let client = backend.active_client()?;
                let removed = client
                    .execute(DELETE_GRAPH, &[&name])
                    .await
                    .map_err(store_error)?;
                if removed == 0 {
                    return Ok(false);
                }
                client
                    .execute(DELETE_GRANTS, &[&name])
                    .await
                    .map_err(store_error)?;
                client
                    .execute(
                        &format!("drop schema if exists {} cascade", quote_schema(&schema)),
                        &[],
                    )
                    .await
                    .map_err(store_error)?;
                Ok(true)
            })
            .await
    }

    /// Records the ontology graph `default` resolved, unless one is recorded:
    /// that graph exists before anything resolves an ontology for it.
    pub async fn record_default_ontology(&self, ontology: &[String]) -> Result<(), StoreError> {
        self.default
            .backend()
            .work_client()
            .await?
            .client()
            .execute(RECORD_ONTOLOGY, &[&DEFAULT_GRAPH, &ontology])
            .await
            .map_err(store_error)?;
        Ok(())
    }

    /// Records the ontology binding on `default` when none is recorded yet.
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
                &[&DEFAULT_GRAPH, &onto_graph, &onto_rev, &schemaless],
            )
            .await
            .map_err(store_error)?;
        Ok(())
    }

    /// Updates a graph's ontology binding in the catalog.
    pub async fn set_ontology_binding(
        &self,
        name: &str,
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
                SET_ONTOLOGY_BINDING,
                &[&name, &onto_graph, &onto_rev, &schemaless],
            )
            .await
            .map_err(store_error)?;
        Ok(())
    }

    async fn sibling(&self, name: &str, schema: String) -> Result<PostgresStore, StoreError> {
        let backend = self.default.backend();
        open_store(
            backend.pool.url.clone(),
            schema,
            name,
            backend.cache.clone(),
            backend.pool.max,
            None,
        )
        .await
    }
}

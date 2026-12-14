use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use tokio_postgres::error::SqlState;

use crate::core::ontology::{GraphOntology, METAMODEL_GRAPH, OntologyRef};

use super::{BEGIN, Backend, COMMIT, Pool, PostgresStorage, PostgresStore, ROLLBACK, store_error};
use crate::store::port::StoreError;
use crate::store::schema::{self, DEFAULT_GRAPH, DEFAULT_SCHEMA, graph_schema, quote_schema};

const SELECT_GRAPHS: &str = "select name, ontology_graph, ontology_revision, schemaless from graphs order by name collate \"C\"";
const SELECT_GRAPH_ROW: &str =
    "select name, ontology_graph, ontology_revision, schemaless from graphs where name = $1";
const SELECT_GRAPH: &str = "select 1 from graphs where name = $1";
const INSERT_GRAPH: &str = "insert into graphs(name, ontology_graph, ontology_revision, schemaless) values ($1, $2, $3, $4) on conflict do nothing";
const DELETE_GRAPH: &str = "delete from graphs where name = $1";
const DELETE_GRANTS: &str = "delete from token_grants where graph = $1";
const RECORD_DEFAULT_BINDING: &str = "update graphs set ontology_graph = $2, ontology_revision = $3, schemaless = $4 where name = $1 and ontology_graph is null and not schemaless";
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
        if schema == DEFAULT_SCHEMA && graph == DEFAULT_GRAPH {
            schema::rename_legacy(migration.client()).await?;
        }
        let opened = schema::migrate(&migration.client_arc(), &schema).await?;
        if let Some(vs) = schema::detect_pgvector(migration.client()).await? {
            schema::add_vector_column(migration.client(), &vs).await?;
            let _ = pool
                .vectors
                .set(super::vectors::VectorBackend::pgvector(vs));
        }
        if graph == DEFAULT_GRAPH {
            schema::install_catalog(migration.client()).await?;
        }
        Ok(opened)
    }
    .await;
    let identity = match migrated {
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
    });
    Ok(PostgresStore {
        storage: PostgresStorage { backend },
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Graph {
    pub name: String,
    pub ontology_ref: GraphOntology,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing {
    pub graph: Graph,
    pub identity: String,
}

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
        let schema = graph_schema(self.default.schema(), name)?;
        let work = self.default.backend().work_client().await?;
        let client = work.client();
        let Some(row) = client
            .query_opt(SELECT_GRAPH_ROW, &[&name])
            .await
            .map_err(store_error)?
        else {
            return Ok(None);
        };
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
        let schema = graph_schema(self.default.schema(), name)?;
        let (onto_graph, onto_rev, schemaless) = encode_binding(binding);
        let onto_graph = onto_graph.map(str::to_owned);
        let mut open = self.open.lock().await;
        let backend = self.default.backend();
        backend
            .transaction_result(|| async {
                let client = backend.active_client()?;
                let added = client
                    .execute(INSERT_GRAPH, &[&name, &onto_graph, &onto_rev, &schemaless])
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

    pub async fn forget(&self, name: &str) {
        self.open.lock().await.remove(name);
    }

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
                &[&DEFAULT_GRAPH, &onto_graph, &onto_rev, &schemaless],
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

//! The backup a store takes before it leaves schema version 6.
//!
//! The version 7 step rewrites every memory, so a store that holds data runs
//! it only after a [`Backup`] has answered. The backup reads the store through
//! [`Old`], inside the migration transaction and before that step: a refusal
//! rolls the transaction back and leaves the store as it was.

use std::sync::Arc;

use crate::core::types::{MemoryFile, MemoryFrontmatter};
use serde_json::Value;
use tokio_postgres::Client;

use crate::store::backup::BoxFut;
use crate::store::port::StoreError;
use crate::store::postgres::store_error;
use crate::store::vectors::{Owner, SpaceHeader, VectorRow};

const HOLDS_DATA: &str = "select exists(select 1 from memories) or exists(select 1 from documents) or exists(select 1 from stream_entries)";
const LOCK_DATA: &str = "lock table memories, documents, stream_entries in exclusive mode";
const MEMORIES: &str = "select frontmatter::text, content from memories order by id collate \"C\"";
const HAS_VECTORS: &str = "select to_regclass('vectors') is not null";
const LAYOUT: &str = "select distinct v.namespace, s.space_id, s.model, s.dimensions, s.revision \
from vectors v join vector_spaces s on s.space_id = v.space_id order by v.namespace, s.space_id";
const ROWS: &str = "select namespace, space_id, hash, memory_id, embedding::real[] from vectors \
where namespace = $1 and space_id = $2 order by hash collate \"C\"";

/// Takes the backup a store needs before the version 7 step.
pub trait Backup: Send + Sync {
    /// Backs up everything `old` holds and answers where the backup is.
    fn take<'a>(&'a self, old: &'a Old) -> BoxFut<'a, Result<String, StoreError>>;
}

/// A store as schema version 6 holds it, read without changing it.
#[derive(Clone)]
pub struct Old {
    client: Arc<Client>,
}

impl Old {
    pub async fn memories(&self) -> Result<Vec<MemoryFile>, StoreError> {
        let rows = self
            .client
            .query(MEMORIES, &[])
            .await
            .map_err(store_error)?;
        rows.iter()
            .map(|row| {
                let fm: Value = serde_json::from_str(row.get(0))
                    .map_err(|err| StoreError::message(err.to_string()))?;
                let Value::Object(entries) = fm else {
                    return Err(StoreError::message("a stored frontmatter is not an object"));
                };
                Ok(MemoryFile {
                    locator: String::new(),
                    frontmatter: MemoryFrontmatter::from_entries(entries),
                    content: row.get(1),
                })
            })
            .collect()
    }

    pub async fn keys(&self) -> Result<Vec<String>, StoreError> {
        let rows = self
            .client
            .query(crate::store::postgres::LIST_KEYS, &[&""])
            .await
            .map_err(store_error)?;
        Ok(rows.iter().map(|row| row.get(0)).collect())
    }

    pub async fn read(&self, key: &str) -> Result<Option<String>, StoreError> {
        let row = self
            .client
            .query_one(crate::store::postgres::READ_BODIES, &[&key])
            .await
            .map_err(store_error)?;
        let body: Option<Vec<u8>> = row.get(0);
        Ok(body.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
    }

    async fn has_vectors(&self) -> Result<bool, StoreError> {
        let row = self
            .client
            .query_one(HAS_VECTORS, &[])
            .await
            .map_err(store_error)?;
        Ok(row.get(0))
    }

    /// Every (namespace, space) the vector tables hold rows for.
    pub async fn vector_layout(&self) -> Result<Vec<(String, SpaceHeader)>, StoreError> {
        if !self.has_vectors().await? {
            return Ok(Vec::new());
        }
        let rows = self.client.query(LAYOUT, &[]).await.map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| {
                let space = SpaceHeader {
                    id: row.get(1),
                    model: row.get(2),
                    dimensions: u32::try_from(row.get::<_, i32>(3)).unwrap_or(0),
                    revision: row.get(4),
                };
                (row.get(0), space)
            })
            .collect())
    }

    pub async fn vector_rows(&self, ns: &str, space: &str) -> Result<Vec<VectorRow>, StoreError> {
        if !self.has_vectors().await? {
            return Ok(Vec::new());
        }
        let rows = self
            .client
            .query(ROWS, &[&ns, &space])
            .await
            .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| {
                let row_ns: String = row.get(0);
                let owner = if row_ns.starts_with("sources:") {
                    Owner::Turn
                } else {
                    Owner::Node
                };
                VectorRow {
                    owner,
                    space_id: row.get(1),
                    hash: Some(row.get(2)),
                    memory_id: row.get(3),
                    v: row.get(4),
                }
            })
            .collect())
    }
}

fn refusal(schema: &str, version: i32, why: &str) -> StoreError {
    StoreError::message(format!(
        "the store in schema {schema} is at version {version} and holds data, and moving it to version {} rewrites every memory, so it needs a backup first. {why} Nothing was changed, and the bfm version that wrote this store still opens it.",
        crate::store::schema::CURRENT_VERSION
    ))
}

/// Backs up a store that holds data, or refuses to let it move.
pub(crate) async fn guard(
    client: &Arc<Client>,
    schema: &str,
    version: i32,
    backup: Option<&dyn Backup>,
) -> Result<(), StoreError> {
    let holds: bool = client
        .query_one(HOLDS_DATA, &[])
        .await
        .map_err(store_error)?
        .get(0);
    if !holds {
        return Ok(());
    }
    let Some(backup) = backup else {
        return Err(refusal(
            schema,
            version,
            "This open was given no backup to take: start `bfm serve` or `bfm-server`, which take one, or open the store with a backup.",
        ));
    };
    client.execute(LOCK_DATA, &[]).await.map_err(store_error)?;
    let old = Old {
        client: Arc::clone(client),
    };
    match backup.take(&old).await {
        Ok(at) => {
            crate::core::log::info(
                "store",
                "backed up before the schema upgrade",
                &[
                    ("schema", Value::String(schema.to_owned())),
                    ("from", Value::from(version)),
                    ("backup", Value::String(at)),
                ],
            );
            Ok(())
        }
        Err(err) => Err(refusal(
            schema,
            version,
            &format!("The backup failed: {err}. Fix that and start again."),
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::store::postgres::{
        PostgresOptions, open_postgres_storage, open_postgres_storage_backed,
    };
    use crate::store::tests_support::{drop_schema, v6};

    #[derive(Default)]
    struct Seen {
        held: Mutex<Vec<String>>,
        fail: bool,
    }

    impl Backup for Seen {
        fn take<'a>(&'a self, old: &'a Old) -> BoxFut<'a, Result<String, StoreError>> {
            Box::pin(async move {
                let mut held: Vec<String> = Vec::new();
                for file in old.memories().await? {
                    held.push(format!(
                        "{}={}",
                        file.frontmatter.id().unwrap_or_default(),
                        file.content
                    ));
                }
                for key in old.keys().await? {
                    let body = old.read(&key).await?.unwrap_or_default();
                    held.push(format!("{key}={body}"));
                }
                held.push(format!("spaces={}", old.vector_layout().await?.len()));
                *self.held.lock().unwrap_or_else(|p| p.into_inner()) = held;
                if self.fail {
                    return Err(StoreError::message("the disk is full"));
                }
                Ok("a safe place".to_owned())
            })
        }
    }

    fn target() -> Option<(String, String)> {
        let url = crate::core::compat::env_var("BFM_TEST_DATABASE_URL")?;
        Some((url, format!("t_{}", uuid::Uuid::new_v4().simple())))
    }

    fn opts(url: &str, schema: &str) -> PostgresOptions {
        PostgresOptions {
            url: url.to_owned(),
            schema: Some(schema.to_owned()),
            cache: None,
            pool_max: None,
        }
    }

    async fn version(client: &Client) -> i32 {
        client
            .query_one("select version from schema_version", &[])
            .await
            .unwrap_or_else(|err| panic!("{err}"))
            .get(0)
    }

    #[tokio::test]
    async fn a_store_that_holds_data_leaves_version_six_only_after_its_backup() {
        let Some((url, schema)) = target() else {
            return;
        };
        let (client, driver) = v6(&url, &schema).await;
        client
            .batch_execute(
                "insert into memories(id, namespace, frontmatter, content) values ('mem-1', 'default', '{\"id\":\"mem-1\",\"namespace\":\"default\"}', 'kept'); \
                 insert into documents(key, body) values ('default/documents.json', convert_to('{}', 'UTF8')); \
                 insert into stream_entries(key, body) values ('default/ingest-log.jsonl', convert_to('one', 'UTF8')), ('default/ingest-log.jsonl', convert_to('two', 'UTF8'))",
            )
            .await
            .unwrap_or_else(|err| panic!("{err}"));

        let bare = open_postgres_storage(opts(&url, &schema))
            .await
            .err()
            .unwrap_or_else(|| panic!("an open without a backup must be refused"))
            .to_string();
        assert!(bare.contains("is at version 6 and holds data"), "{bare}");
        assert!(bare.contains("was given no backup to take"), "{bare}");
        assert_eq!(version(&client).await, 6);

        let full = Seen {
            fail: true,
            ..Seen::default()
        };
        let failed = open_postgres_storage_backed(opts(&url, &schema), &full)
            .await
            .err()
            .unwrap_or_else(|| panic!("a failed backup must refuse the upgrade"))
            .to_string();
        assert!(
            failed.contains("The backup failed: the disk is full. Fix that and start again."),
            "{failed}"
        );
        assert!(failed.contains("Nothing was changed"), "{failed}");
        assert_eq!(version(&client).await, 6);
        let kept: i64 = client
            .query_one("select count(*) from memories", &[])
            .await
            .unwrap_or_else(|err| panic!("{err}"))
            .get(0);
        assert_eq!(kept, 1);

        let seen = Seen::default();
        let store = open_postgres_storage_backed(opts(&url, &schema), &seen)
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(
            *seen.held.lock().unwrap_or_else(|p| p.into_inner()),
            [
                "mem-1=kept",
                "default/documents.json={}",
                "default/ingest-log.jsonl=onetwo",
                "spaces=0"
            ]
        );
        assert_eq!(version(&client).await, 7);
        store.close().await.unwrap_or_else(|err| panic!("{err}"));
        drop(client);
        let _ = driver.await;
        drop_schema(&url, &schema).await;
    }

    #[tokio::test]
    async fn an_empty_store_moves_without_a_backup() {
        let Some((url, schema)) = target() else {
            return;
        };
        let (client, driver) = v6(&url, &schema).await;
        let store = open_postgres_storage(opts(&url, &schema))
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(version(&client).await, 7);
        store.close().await.unwrap_or_else(|err| panic!("{err}"));
        drop(client);
        let _ = driver.await;
        drop_schema(&url, &schema).await;
    }
}

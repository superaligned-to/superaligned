use std::path::PathBuf;
use std::sync::Arc;

use bfm_service::config::{CacheDriver, Config, StorageDriver};
use bfm_service::vector_store::import_pg_sidecars;
use bfm_store::cache::{AnyCache, MemoryCache, MemoryCacheOptions, NoopCache};
use bfm_store::postgres::{PostgresOptions, PostgresStorage, PostgresStore, open_postgres_storage};
use bfm_store::postgres_vectors::ensure_vector_schema;
use bfm_store::registry::{AnyStateStore, StateBinding, bind_state_store};
use bfm_store::sqlite::{SqliteStorage, open_sqlite, sqlite_file};
use bfm_store::vectors::AnyVectorStore;

pub const NO_STORE: &str = "this command needs the store open";

pub enum Storage {
    Pg(PostgresStorage),
    Sqlite(SqliteStorage),
}

pub struct Backend {
    pub storage: Storage,
    binding: StateBinding,
    pg: Option<(PostgresStore, Arc<AnyCache>)>,
}

impl Backend {
    pub async fn close(self) {
        drop(self.binding);
        if let Some((store, cache)) = self.pg {
            let _ = store.close().await;
            cache.close().await;
        }
    }
}

pub async fn open_backend(cfg: &Config) -> Result<Backend, String> {
    let dir = PathBuf::from(&cfg.data_dir);
    match cfg.storage_driver {
        StorageDriver::PostgresEmbedded => {
            Err("postgres-embedded storage must be resolved to its socket DSN first".to_owned())
        }
        StorageDriver::Postgres => {
            let url = cfg
                .database_url
                .clone()
                .ok_or_else(|| "database_url is required for postgres storage".to_owned())?;
            let cache = Arc::new(match cfg.cache_driver {
                CacheDriver::Memory => {
                    AnyCache::Memory(MemoryCache::new(MemoryCacheOptions::default()))
                }
                CacheDriver::None => AnyCache::Noop(NoopCache),
            });
            let store = open_postgres_storage(PostgresOptions {
                url,
                schema: None,
                cache: Some(Arc::clone(&cache)),
                pool_max: None,
            })
            .await
            .map_err(|e| e.to_string())?;
            store.only_default().await.map_err(|e| e.to_string())?;
            let vectors = ensure_vector_schema(&store)
                .await
                .map_err(|e| e.to_string())?;
            import_pg_sidecars(&store.state(), &vectors)
                .await
                .map_err(|e| e.to_string())?;
            let binding = bind_state_store(
                &dir,
                AnyStateStore::Postgres(store.state()),
                Some(AnyVectorStore::Postgres(vectors)),
            );
            Ok(Backend {
                storage: Storage::Pg(store.storage()),
                binding,
                pg: Some((store, cache)),
            })
        }
        StorageDriver::Sqlite => {
            let file = sqlite_file(cfg.database_url.as_deref(), &dir).map_err(|e| e.to_string())?;
            let store = open_sqlite(&file).map_err(|e| e.to_string())?;
            store.only_default().await.map_err(|e| e.to_string())?;
            let binding = store.bind(&dir);
            Ok(Backend {
                storage: Storage::Sqlite(store.storage()),
                binding,
                pg: None,
            })
        }
    }
}

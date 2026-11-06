use std::path::{Path, PathBuf};
use std::sync::Arc;

use memory_service::config::{CacheDriver, Config, StorageDriver};
use memory_service::vector_store::import_pg_sidecars;
use memory_store::cache::{
    AnyCache, MemoryCache, MemoryCacheOptions, NoopCache, RedisCacheOptions, open_redis_cache,
};
use memory_store::filesystem::{FilesystemStateStore, FsStorage};
use memory_store::port::StorageLike as _;
use memory_store::postgres::{
    PostgresOptions, PostgresStorage, PostgresStore, open_postgres_storage,
};
use memory_store::postgres_vectors::ensure_vector_schema;
use memory_store::registry::{AnyStateStore, StateBinding, bind_state_store};
use memory_store::sqlite::{SqliteStorage, open_sqlite, sqlite_file};
use memory_store::vectors::AnyVectorStore;

pub enum Storage {
    Fs(FsStorage),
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
        StorageDriver::Filesystem => {
            let storage = FsStorage::new(&dir);
            let binding = bind_state_store(
                &dir,
                AnyStateStore::Filesystem(FilesystemStateStore::new(&dir)),
                None,
                None,
            );
            storage
                .ensure_directories()
                .await
                .map_err(|e| e.to_string())?;
            Ok(Backend {
                storage: Storage::Fs(storage),
                binding,
                pg: None,
            })
        }
        StorageDriver::Postgres => {
            let url = cfg
                .database_url
                .clone()
                .ok_or_else(|| "databaseUrl is required for postgres storage".to_owned())?;
            let cache = Arc::new(match cfg.cache_driver {
                CacheDriver::Memory => {
                    AnyCache::Memory(MemoryCache::new(MemoryCacheOptions::default()))
                }
                CacheDriver::Redis => {
                    open_redis_cache(RedisCacheOptions {
                        url: cfg.redis_url.clone(),
                        prefix: "memory:".to_owned(),
                        ..RedisCacheOptions::default()
                    })
                    .await
                }
                CacheDriver::None => AnyCache::Noop(NoopCache),
            });
            let store = open_postgres_storage(PostgresOptions {
                url,
                schema: None,
                cache: Some(Arc::clone(&cache)),
            })
            .await
            .map_err(|e| e.to_string())?;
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
                Some(Path::new(&cfg.token_store_path)),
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
            let binding = bind_state_store(
                &dir,
                AnyStateStore::Sqlite(store.state()),
                Some(AnyVectorStore::Sqlite(store.vectors())),
                Some(Path::new(&cfg.token_store_path)),
            );
            Ok(Backend {
                storage: Storage::Sqlite(store.storage()),
                binding,
                pg: None,
            })
        }
    }
}

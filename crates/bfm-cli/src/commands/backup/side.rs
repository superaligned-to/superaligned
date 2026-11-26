use std::path::{Path, PathBuf};

use bfm_core::namespaces::{decode_namespace, encode_namespace};
use bfm_core::types::{MemoryFile, MemoryWrite};
use bfm_service::embeddings::vector_store::{
    SIDECAR, SIDECAR_VERSION, SidecarHeader, SidecarRow, SpaceHeader as WireSpace, parse_sidecar,
    sidecar_name, sidecar_owner,
};
use bfm_store::port::{StorageLike as _, StoreError};
use bfm_store::postgres::{PostgresOptions, PostgresStore, open_postgres_storage};
use bfm_store::postgres_vectors::ensure_vector_schema;
use bfm_store::registry::AnyStateStore;
use bfm_store::vectors::{AnyVectorStore, SpaceHeader, VectorRow};

use bfm_service::config::{Config, StorageDriver};
use bfm_store::postgres::PostgresStorage;

use crate::pg_embedded::{Layout, Running, ensure_running};

const PAGE: usize = 1000;

pub enum Kind {
    Db {
        storage: PostgresStorage,
        state: AnyStateStore,
    },
    Tree {
        dir: PathBuf,
    },
}

pub struct Side {
    pub label: String,
    pub kind: Kind,
    pub vectors: Option<AnyVectorStore>,
    pg: Option<PostgresStore>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub driver: StorageDriver,
    pub url: Option<String>,
    pub data_dir: String,
}

#[must_use]
pub fn redact(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut u) if u.password().is_some() => {
            let _ = u.set_password(Some("***"));
            u.to_string()
        }
        _ => url.to_owned(),
    }
}

#[must_use]
pub fn source_of(cfg: &Config) -> Target {
    Target {
        driver: cfg.storage_driver,
        url: cfg.database_url.clone(),
        data_dir: cfg.data_dir.clone(),
    }
}

pub async fn open_side(t: &Target, home: &str) -> Result<(Side, Option<Running>), String> {
    match t.driver {
        StorageDriver::Postgres => {
            let url = t
                .url
                .as_deref()
                .ok_or_else(|| "database_url is required for postgres storage".to_owned())?;
            let label = format!("postgres {}", redact(url));
            Ok((Side::postgres(&label, url, None).await?, None))
        }
        StorageDriver::PostgresEmbedded => {
            let run = ensure_running(&Layout::at(home, &t.data_dir)).await?;
            match Side::postgres("embedded PostgreSQL", &run.dsn, None).await {
                Ok(s) => Ok((s, Some(run))),
                Err(e) => {
                    let _ = run.stop_if_started().await;
                    Err(e)
                }
            }
        }
    }
}

fn err(e: StoreError) -> String {
    e.to_string()
}

/// Runtime files that live in a data directory but are not store content.
#[must_use]
pub fn keep(key: &str) -> bool {
    let parts: Vec<&str> = key.split('/').collect();
    if matches!(parts.first(), Some(&"logs")) || key == "state/server.json" {
        return false;
    }
    if parts.get(1) == Some(&"memories") {
        return false;
    }
    !(parts.len() == 2 && parts[1] == SIDECAR)
}

impl Side {
    #[must_use]
    pub fn tree(dir: &Path) -> Self {
        Self {
            label: format!("files {}", dir.display()),
            kind: Kind::Tree {
                dir: dir.to_path_buf(),
            },
            vectors: None,
            pg: None,
        }
    }

    pub async fn postgres(label: &str, url: &str, schema: Option<&str>) -> Result<Self, String> {
        let store = open_postgres_storage(PostgresOptions {
            url: url.to_owned(),
            schema: schema.map(str::to_owned),
            cache: None,
            pool_max: None,
        })
        .await
        .map_err(err)?;
        let vectors = ensure_vector_schema(&store).await.map_err(err)?;
        Ok(Self {
            label: label.to_owned(),
            kind: Kind::Db {
                storage: store.storage(),
                state: AnyStateStore::Postgres(store.state()),
            },
            vectors: Some(AnyVectorStore::Postgres(vectors)),
            pg: Some(store),
        })
    }

    pub async fn close(self) {
        if let Some(s) = self.pg {
            let _ = s.close().await;
        }
    }

    pub async fn memories(&self) -> Result<Vec<MemoryFile>, String> {
        match &self.kind {
            Kind::Tree { dir } => crate::tree::read_memories(dir),
            Kind::Db { storage, .. } => storage.read_all_memories(None).await.map_err(err),
        }
    }

    pub async fn put(&self, f: &MemoryFile) -> Result<(), String> {
        let w = MemoryWrite {
            frontmatter: f.frontmatter.clone(),
            content: f.content.clone(),
        };
        match &self.kind {
            Kind::Tree { dir } => crate::tree::write_memory(dir, &w),
            Kind::Db { storage, .. } => storage.write_memory(w).await.map(|_| ()).map_err(err),
        }
    }

    pub async fn keys(&self) -> Result<Vec<String>, String> {
        let all = match &self.kind {
            Kind::Tree { dir } => crate::tree::keys(dir)?,
            Kind::Db { state, .. } => state.list("").await.map_err(err)?,
        };
        let mut keys: Vec<String> = all.into_iter().filter(|k| keep(k)).collect();
        keys.sort();
        keys.dedup();
        Ok(keys)
    }

    pub async fn read(&self, key: &str) -> Result<Option<String>, String> {
        match &self.kind {
            Kind::Tree { dir } => crate::tree::read(dir, key),
            Kind::Db { state, .. } => state.read(key).await.map_err(err),
        }
    }

    pub async fn write(&self, key: &str, body: &str) -> Result<(), String> {
        match &self.kind {
            Kind::Tree { dir } => crate::tree::write(dir, key, body),
            Kind::Db { state, .. } => state.write(key, body).await.map_err(err),
        }
    }

    pub async fn append(&self, key: &str, body: &str) -> Result<(), String> {
        match &self.kind {
            Kind::Tree { dir } => crate::tree::append(dir, key, body),
            Kind::Db { state, .. } => state.append(key, body).await.map_err(err),
        }
    }

    /// Every (sidecar name, space) holding vectors: the database tables, and
    /// a `vectors.jsonl` state key for a name the tables have nothing for.
    pub async fn vector_layout(&self) -> Result<Vec<(String, SpaceHeader)>, String> {
        let mut out: Vec<(String, SpaceHeader)> = match &self.vectors {
            Some(v) => v
                .layout()
                .await
                .map_err(err)?
                .into_iter()
                .map(|(owner, space)| (sidecar_name(owner), space))
                .collect(),
            None => Vec::new(),
        };
        let listed = match &self.kind {
            Kind::Tree { dir } => crate::tree::keys(dir)?,
            Kind::Db { state, .. } => state.list("").await.map_err(err)?,
        };
        for k in listed
            .iter()
            .filter(|k| k.ends_with(&format!("/{SIDECAR}")))
        {
            let Some((enc, _)) = k.split_once('/') else {
                continue;
            };
            let ns = decode_namespace(enc);
            if out.iter().any(|(n, _)| *n == ns) {
                continue;
            }
            if let Some((space, _)) = self.sidecar(&ns).await? {
                out.push((ns, space));
            }
        }
        out.sort_by(|a, b| (&a.0, &a.1.id).cmp(&(&b.0, &b.1.id)));
        Ok(out)
    }

    async fn sidecar(&self, ns: &str) -> Result<Option<(SpaceHeader, Vec<VectorRow>)>, String> {
        let Some(owner) = sidecar_owner(ns) else {
            return Ok(None);
        };
        let key = format!("{}/{SIDECAR}", encode_namespace(ns));
        let Some(raw) = self.read(&key).await? else {
            return Ok(None);
        };
        Ok(parse_sidecar(owner, &raw))
    }

    pub async fn vector_rows(&self, ns: &str, space: &str) -> Result<Vec<VectorRow>, String> {
        let Some(owner) = sidecar_owner(ns) else {
            return Ok(Vec::new());
        };
        if let Some(v) = &self.vectors
            && v.count(owner, space).await.map_err(err)? > 0
        {
            let mut out: Vec<VectorRow> = Vec::new();
            loop {
                let after = out.last().map(|r| r.memory_id.clone());
                let page = v
                    .iter(owner, space, after.as_deref(), PAGE)
                    .await
                    .map_err(err)?;
                let n = page.len();
                out.extend(page);
                if n < PAGE {
                    return Ok(out);
                }
            }
        }
        Ok(match self.sidecar(ns).await? {
            Some((s, rows)) if s.id == space => rows,
            _ => Vec::new(),
        })
    }
}

/// Each f32 is written as its shortest decimal, so a sidecar that came from
/// f32-origin values is reproduced byte for byte.
#[must_use]
pub fn render_sidecar(space: &SpaceHeader, rows: &[VectorRow]) -> String {
    let header = SidecarHeader {
        version: SIDECAR_VERSION,
        space: WireSpace {
            id: space.id.clone(),
            model: space.model.clone(),
            dimensions: space.dimensions,
            revision: space.revision.clone(),
        },
    };
    let mut lines = vec![serde_json::to_string(&header).unwrap_or_default()];
    for r in rows {
        let row = SidecarRow {
            hash: r.hash.clone().unwrap_or_default(),
            id: r.memory_id.clone(),
            v: r.v
                .iter()
                .map(|x| x.to_string().parse::<f64>().unwrap_or(f64::from(*x)))
                .collect(),
        };
        lines.push(serde_json::to_string(&row).unwrap_or_default());
    }
    format!("{}\n", lines.join("\n"))
}

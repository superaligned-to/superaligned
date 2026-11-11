use std::path::{Path, PathBuf};

use memory_core::namespaces::{decode_namespace, encode_namespace};
use memory_core::types::{MemoryFile, MemoryWrite};
use memory_service::vector_store::{
    SIDECAR, SIDECAR_VERSION, SidecarHeader, SidecarRow, SpaceHeader as WireSpace, parse_sidecar,
};
use memory_store::port::{StorageLike as _, StoreError};
use memory_store::postgres::{PostgresOptions, PostgresStore, open_postgres_storage};
use memory_store::postgres_vectors::ensure_vector_schema;
use memory_store::registry::AnyStateStore;
use memory_store::sqlite::open_sqlite;
use memory_store::vectors::{AnyVectorStore, SpaceHeader, VectorRow};

use crate::backend::Storage;

const PAGE: usize = 1000;

pub enum Kind {
    Db {
        storage: Storage,
        state: AnyStateStore,
    },
    Tree {
        dir: PathBuf,
        legacy: bool,
    },
}

pub struct Side {
    pub label: String,
    pub kind: Kind,
    pub vectors: Option<AnyVectorStore>,
    pg: Option<PostgresStore>,
}

fn err(e: StoreError) -> String {
    e.to_string()
}

/// Runtime files that live in a data directory but are not store content.
#[must_use]
pub fn keep(key: &str) -> bool {
    let parts: Vec<&str> = key.split('/').collect();
    if matches!(parts.first(), Some(&"logs"))
        || key == "state/server.json"
        || memory_store::renames::is_marker(key)
    {
        return false;
    }
    if parts.len() == 1 && key.contains(".sqlite3") {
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
        Self::files(dir, false)
    }

    /// A data directory of the removed filesystem store: only store content is read.
    pub fn legacy_tree(dir: &Path) -> Self {
        Self::files(dir, true)
    }

    fn files(dir: &Path, legacy: bool) -> Self {
        Self {
            label: format!("files {}", dir.display()),
            kind: Kind::Tree {
                dir: dir.to_path_buf(),
                legacy,
            },
            vectors: None,
            pg: None,
        }
    }

    pub fn sqlite(file: &Path) -> Result<Self, String> {
        let s = open_sqlite(file).map_err(err)?;
        Ok(Self {
            label: format!("sqlite {}", file.display()),
            kind: Kind::Db {
                storage: Storage::Sqlite(s.storage()),
                state: AnyStateStore::Sqlite(s.state()),
            },
            vectors: Some(AnyVectorStore::Sqlite(s.vectors())),
            pg: None,
        })
    }

    pub async fn postgres(label: &str, url: &str, schema: Option<&str>) -> Result<Self, String> {
        let store = open_postgres_storage(PostgresOptions {
            url: url.to_owned(),
            schema: schema.map(str::to_owned),
            cache: None,
        })
        .await
        .map_err(err)?;
        let vectors = ensure_vector_schema(&store).await.map_err(err)?;
        Ok(Self {
            label: label.to_owned(),
            kind: Kind::Db {
                storage: Storage::Pg(store.storage()),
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
            Kind::Tree { dir, .. } => crate::tree::read_memories(dir),
            Kind::Db {
                storage: Storage::Pg(s),
                ..
            } => s.read_all_memories(None).await.map_err(err),
            Kind::Db {
                storage: Storage::Sqlite(s),
                ..
            } => s.read_all_memories(None).await.map_err(err),
        }
    }

    pub async fn put(&self, f: &MemoryFile) -> Result<(), String> {
        let w = MemoryWrite {
            frontmatter: f.frontmatter.clone(),
            content: f.content.clone(),
        };
        match &self.kind {
            Kind::Tree { dir, .. } => crate::tree::write_memory(dir, &w),
            Kind::Db {
                storage: Storage::Pg(s),
                ..
            } => s.write_memory(w).await.map(|_| ()).map_err(err),
            Kind::Db {
                storage: Storage::Sqlite(s),
                ..
            } => s.write_memory(w).await.map(|_| ()).map_err(err),
        }
    }

    pub async fn keys(&self) -> Result<Vec<String>, String> {
        let (all, legacy) = match &self.kind {
            Kind::Tree { dir, legacy } => (crate::tree::keys(dir)?, *legacy),
            Kind::Db { state, .. } => (state.list("").await.map_err(err)?, false),
        };
        let mut keys: Vec<String> = all
            .into_iter()
            .filter(|k| keep(k) && (!legacy || crate::commands::backup::allow::tree_key(k)))
            .collect();
        keys.sort();
        keys.dedup();
        Ok(keys)
    }

    pub async fn read(&self, key: &str) -> Result<Option<String>, String> {
        match &self.kind {
            Kind::Tree { dir, .. } => crate::tree::read(dir, key),
            Kind::Db { state, .. } => state.read(key).await.map_err(err),
        }
    }

    pub async fn write(&self, key: &str, body: &str) -> Result<(), String> {
        match &self.kind {
            Kind::Tree { dir, .. } => crate::tree::write(dir, key, body),
            Kind::Db { state, .. } => state.write(key, body).await.map_err(err),
        }
    }

    pub async fn append(&self, key: &str, body: &str) -> Result<(), String> {
        match &self.kind {
            Kind::Tree { dir, .. } => crate::tree::append(dir, key, body),
            Kind::Db { state, .. } => state.append(key, body).await.map_err(err),
        }
    }

    /// Every (namespace, space) holding vectors: the database tables, and a
    /// `vectors.jsonl` state key for a namespace the tables have nothing for.
    pub async fn vector_layout(&self) -> Result<Vec<(String, SpaceHeader)>, String> {
        let mut out = match &self.vectors {
            Some(v) => v.layout().await.map_err(err)?,
            None => Vec::new(),
        };
        let listed = match &self.kind {
            Kind::Tree { dir, .. } => crate::tree::keys(dir)?,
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
        let key = format!("{}/{SIDECAR}", encode_namespace(ns));
        let Some(raw) = self.read(&key).await? else {
            return Ok(None);
        };
        Ok(parse_sidecar(ns, &raw))
    }

    pub async fn vector_rows(&self, ns: &str, space: &str) -> Result<Vec<VectorRow>, String> {
        if let Some(v) = &self.vectors
            && v.count(ns, space).await.map_err(err)? > 0
        {
            let mut out: Vec<VectorRow> = Vec::new();
            loop {
                let after = out.last().map(|r| r.hash.clone());
                let page = v
                    .iter(ns, space, after.as_deref(), PAGE)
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
            hash: r.hash.clone(),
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

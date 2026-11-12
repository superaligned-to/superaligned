use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use memory_service::backup::{MANIFEST, new_id};
use memory_service::config::{Config, StorageDriver};
use memory_store::backup::{SharedSink, check_key};
use serde::{Deserialize, Serialize};

use super::allow::{ENDPOINT_KEYS, keys_under, namespace_dirs, prune, rebuild_settings};
use crate::commands::migrate_store::side::Side;
use crate::commands::migrate_store::units::{Copied, Opts, copy, preflight};
use crate::commands::migrate_store::verify::{Digest, compare, digest};
use crate::commands::migrate_store::{open_side, source_of};
use crate::pg_embedded::dist::sha256_file;
use crate::pg_embedded::{Running, dump_into};

pub const FORMAT: u32 = 1;
pub const PG_DUMP: &str = "pg.dump";
pub const MANIFEST_MAX: usize = 64 << 20;
const STORE: &str = "store";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Part {
    pub key: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Sums {
    pub memories: BTreeMap<String, (usize, String)>,
    pub state: BTreeMap<String, String>,
    pub vectors: Vec<(String, String, usize, String)>,
}

impl Sums {
    fn of(d: &Digest) -> Self {
        Self {
            memories: d.memories.clone(),
            state: d.state.clone(),
            vectors: d
                .vectors
                .iter()
                .map(|((ns, sp), (n, h))| (ns.clone(), sp.clone(), *n, h.clone()))
                .collect(),
        }
    }

    #[must_use]
    pub fn digest(&self) -> Digest {
        Digest {
            memories: self.memories.clone(),
            state: self.state.clone(),
            vectors: self
                .vectors
                .iter()
                .map(|(ns, sp, n, h)| ((ns.clone(), sp.clone()), (*n, h.clone())))
                .collect(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Manifest {
    pub format: u32,
    pub id: String,
    pub created: String,
    pub engine: String,
    pub driver: String,
    pub memories: usize,
    pub keys: usize,
    pub vectors: usize,
    pub sums: Sums,
    pub parts: Vec<Part>,
    pub excluded: Vec<String>,
}

impl Manifest {
    #[must_use]
    pub fn size(&self) -> u64 {
        self.parts.iter().map(|p| p.size).sum()
    }

    #[must_use]
    pub fn store_parts(&self) -> Vec<&Part> {
        let pre = format!("{}/{STORE}/", self.id);
        self.parts
            .iter()
            .filter(|p| p.key.starts_with(&pre))
            .collect()
    }

    #[must_use]
    pub fn dump_part(&self) -> Option<&Part> {
        let key = format!("{}/{PG_DUMP}", self.id);
        self.parts.iter().find(|p| p.key == key)
    }

    /// Namespaces the snapshot holds memories or vectors for.
    #[must_use]
    pub fn namespaces(&self) -> Vec<&str> {
        self.sums
            .memories
            .keys()
            .map(String::as_str)
            .chain(self.sums.vectors.iter().map(|(ns, ..)| ns.as_str()))
            .collect()
    }
}

pub struct TmpDir(pub PathBuf);

impl TmpDir {
    pub fn new(what: &str) -> Result<Self, String> {
        let p = std::env::temp_dir().join(format!("memory-{what}-{}", uuid::Uuid::new_v4()));
        crate::pg_embedded::private_dir(&p)?;
        Ok(Self(p))
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn store_namespaces(cfg: &Config) -> Vec<&str> {
    cfg.namespaces
        .iter()
        .map(|n| n.name.as_str())
        .chain([cfg.default_namespace.as_str()])
        .collect()
}

/// Opt-in: a database dump cannot be scrubbed, so it carries the install's
/// secrets in plain text.
async fn pg_dump(cfg: &Config, run: Option<&Running>, out: &Path) -> Result<bool, String> {
    if !cfg.backup_pg_dump {
        return Ok(false);
    }
    if let Some(r) = run {
        r.dump(out).await?;
        return Ok(true);
    }
    if cfg.storage_driver != StorageDriver::Postgres {
        return Ok(false);
    }
    let raw = cfg.database_url.as_deref().unwrap_or_default();
    dump_url(raw, out).await.map(|()| true)
}

pub async fn dump_url(raw: &str, out: &Path) -> Result<(), String> {
    let mut url = url::Url::parse(raw).map_err(|e| format!("database_url: {e}"))?;
    let pass = url.password().map(str::to_owned);
    let _ = url.set_password(None);
    let mut cmd = tokio::process::Command::new("pg_dump");
    cmd.args([
        "-Fc",
        "-Z",
        "6",
        "-n",
        memory_store::schema::DEFAULT_SCHEMA,
        "-n",
        memory_store::schema::OLD_SCHEMA,
    ])
    .arg(format!("--dbname={url}"));
    if let Some(p) = pass {
        cmd.env("PGPASSWORD", p);
    }
    dump_into(&mut cmd, out).await
}

async fn upload(sink: &SharedSink, key: String, p: &Path) -> Result<Part, String> {
    let size = std::fs::metadata(p)
        .map_err(|e| format!("{}: {e}", p.display()))?
        .len();
    let sha256 = sha256_file(p)?;
    sink.put_file(&key, p)
        .await
        .map_err(|e| format!("{key}: {e}"))?;
    Ok(Part { key, sha256, size })
}

async fn upload_all(
    sink: &SharedSink,
    id: &str,
    tree: &Path,
    dump: Option<PathBuf>,
) -> Result<Vec<Part>, String> {
    let mut parts = Vec::new();
    for (rel, p) in keys_under(tree)? {
        parts.push(upload(sink, format!("{id}/{STORE}/{rel}"), &p).await?);
    }
    if let Some(p) = dump {
        parts.push(upload(sink, format!("{id}/{PG_DUMP}"), &p).await?);
    }
    Ok(parts)
}

/// One snapshot of the live store: a portable tree of plain files any driver
/// restores from, an opt-in `pg_dump` beside it, and the manifest last, so a
/// snapshot without one never counts.
pub async fn create(
    cfg: &Config,
    home: &str,
    sink: &SharedSink,
    now: f64,
) -> Result<Manifest, String> {
    let (src, run) = open_side(&source_of(cfg), home).await?;
    let res = create_from(cfg, &src, run.as_ref(), sink, now).await;
    src.close().await;
    if let Some(r) = run
        && let Err(e) = r.stop_if_started().await
    {
        eprintln!("bfm: could not stop the embedded PostgreSQL: {e}");
    }
    res
}

pub async fn create_from(
    cfg: &Config,
    src: &Side,
    run: Option<&Running>,
    sink: &SharedSink,
    now: f64,
) -> Result<Manifest, String> {
    let id = new_id(now);
    let tmp = TmpDir::new("backup")?;
    let tree = tmp.0.join(STORE);
    let (d, excluded, dumped) = snapshot(cfg, src, run, &tree, &tmp.0).await?;
    let parts = match upload_all(sink, &id, &tree, dumped.then(|| tmp.0.join(PG_DUMP))).await {
        Ok(p) => p,
        Err(e) => {
            let _ = delete(sink, &id).await;
            return Err(e);
        }
    };
    let (memories, keys, vectors) = d.totals();
    let m = Manifest {
        format: FORMAT,
        id: id.clone(),
        created: memory_service::iso_instant(now).unwrap_or_default(),
        engine: env!("CARGO_PKG_VERSION").to_owned(),
        driver: cfg.storage_driver.as_str().to_owned(),
        memories,
        keys,
        vectors,
        sums: Sums::of(&d),
        parts,
        excluded,
    };
    let body = serde_json::to_vec_pretty(&m).map_err(|e| e.to_string())?;
    if let Err(e) = sink.put(&format!("{id}/{MANIFEST}"), &body).await {
        let _ = delete(sink, &id).await;
        return Err(format!("{id}/{MANIFEST}: {e}"));
    }
    Ok(m)
}

async fn snapshot(
    cfg: &Config,
    src: &Side,
    run: Option<&Running>,
    tree: &Path,
    tmp: &Path,
) -> Result<(Digest, Vec<String>, bool), String> {
    let dst = Side::tree(tree);
    preflight(src, &dst, false).await?;
    copy(src, &dst, Opts::default()).await?;
    dst.close().await;
    let mut excluded = prune(tree, &namespace_dirs(store_namespaces(cfg)))?;
    excluded.extend(rebuild_settings(tree, &[])?);
    let d = digest(&Side::tree(tree)).await?;
    let dumped = pg_dump(cfg, run, &tmp.join(PG_DUMP)).await?;
    Ok((d, excluded, dumped))
}

pub struct RestoreOpts {
    pub keep_endpoints: bool,
}

/// Downloads `m`, checks it against its manifest, keeps only allow-listed
/// keys and the target's own endpoints and secrets, copies it into an empty
/// `dst` and checks the copy.
pub async fn restore_into(
    sink: &SharedSink,
    m: &Manifest,
    dst: &Side,
    opts: &RestoreOpts,
) -> Result<Copied, String> {
    if m.format != FORMAT {
        return Err(format!(
            "backup format {} is not {FORMAT}; use a matching engine",
            m.format
        ));
    }
    let tmp = TmpDir::new("restore")?;
    fetch(sink, m, &tmp.0).await?;
    let src = Side::tree(&tmp.0);
    if let Some(why) = compare(&m.sums.digest(), &digest(&src).await?) {
        return Err(format!("the backup does not match its manifest: {why}"));
    }
    prune(&tmp.0, &namespace_dirs(m.namespaces()))?;
    let also: &[&str] = if opts.keep_endpoints {
        &[]
    } else {
        &ENDPOINT_KEYS
    };
    rebuild_settings(&tmp.0, also)?;
    let want = digest(&src).await?;
    preflight(&src, dst, false).await?;
    let c = copy(&src, dst, Opts::default()).await?;
    match compare(&want, &digest(dst).await?) {
        None => Ok(c),
        Some(why) => Err(format!("restored, but verify failed: {why}")),
    }
}

pub async fn manifest(sink: &SharedSink, id: &str) -> Result<Manifest, String> {
    let key = format!("{id}/{MANIFEST}");
    let raw = sink
        .get(&key)
        .await
        .map_err(|e| format!("{key}: {e}"))?
        .ok_or_else(|| format!("no backup {id} in {}", sink.describe()))?;
    if raw.len() > MANIFEST_MAX {
        return Err(format!("{key} is larger than {MANIFEST_MAX} bytes"));
    }
    let m: Manifest = serde_json::from_slice(&raw).map_err(|e| format!("{key}: {e}"))?;
    if m.id != id {
        return Err(format!("{key} names backup {}, not {id}", m.id));
    }
    Ok(m)
}

async fn fetch_part(sink: &SharedSink, p: &Part, dst: &Path) -> Result<(), String> {
    if !sink
        .get_file(&p.key, dst)
        .await
        .map_err(|e| format!("{}: {e}", p.key))?
    {
        return Err(format!("{} is missing from {}", p.key, sink.describe()));
    }
    let size = std::fs::metadata(dst)
        .map_err(|e| format!("{}: {e}", dst.display()))?
        .len();
    if size != p.size {
        return Err(format!("{} is {size} bytes, not {}", p.key, p.size));
    }
    if sha256_file(dst)? != p.sha256 {
        return Err(format!("{} does not match its checksum", p.key));
    }
    Ok(())
}

/// The snapshot's store tree, downloaded and checked part by part.
pub async fn fetch(sink: &SharedSink, m: &Manifest, root: &Path) -> Result<(), String> {
    let pre = format!("{}/{STORE}/", m.id);
    for p in m.store_parts() {
        let rel = &p.key[pre.len()..];
        check_key(rel).map_err(|e| format!("{}: {e}", p.key))?;
        let dst = rel
            .split('/')
            .fold(root.to_path_buf(), |acc, s| acc.join(s));
        fetch_part(sink, p, &dst).await?;
    }
    Ok(())
}

/// The opt-in `pg.dump`, downloaded and checked, when the snapshot has one.
pub async fn fetch_dump(sink: &SharedSink, m: &Manifest, dst: &Path) -> Result<bool, String> {
    let Some(p) = m.dump_part() else {
        return Ok(false);
    };
    fetch_part(sink, p, dst).await.map(|()| true)
}

pub async fn delete(sink: &SharedSink, id: &str) -> Result<(), String> {
    let keys = sink
        .list(&format!("{id}/"))
        .await
        .map_err(|e| e.to_string())?;
    let (manifests, rest): (Vec<String>, Vec<String>) =
        keys.into_iter().partition(|k| k.ends_with(MANIFEST));
    for k in manifests.iter().chain(rest.iter()) {
        sink.delete(k).await.map_err(|e| format!("{k}: {e}"))?;
    }
    Ok(())
}

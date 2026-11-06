use std::path::Path;

use memory_service::config::{Config, StorageDriver};
use memory_store::port::StorageLike as _;
use memory_store::postgres::{PostgresOptions, open_postgres_storage};
use memory_store::postgres_vectors::ensure_vector_schema;
use memory_store::sqlite::{open_sqlite, sqlite_file};

use crate::commands::migrate_store::redact;
use crate::pg_embedded::{Layout, cluster, dist, pins, read_install, target};

#[derive(Debug, Default)]
pub struct Report {
    pub out: Vec<String>,
    pub err: Vec<String>,
    pub memories: usize,
}

/// Markdown files under `<dir>/<ns>/memories`, counted without parsing them.
#[must_use]
pub fn memory_files(dir: &Path) -> usize {
    fn walk(p: &Path) -> usize {
        std::fs::read_dir(p).map_or(0, |rd| {
            rd.flatten()
                .map(|e| {
                    let p = e.path();
                    if p.is_dir() {
                        walk(&p)
                    } else {
                        usize::from(p.extension().is_some_and(|x| x == "md"))
                    }
                })
                .sum()
        })
    }
    std::fs::read_dir(dir).map_or(0, |rd| {
        rd.flatten().map(|e| walk(&e.path().join("memories"))).sum()
    })
}

pub async fn vector_mode(url: &str) -> Result<String, String> {
    let store = open_postgres_storage(PostgresOptions {
        url: url.to_owned(),
        schema: None,
        cache: None,
    })
    .await
    .map_err(|e| e.to_string())?;
    let mode = ensure_vector_schema(&store)
        .await
        .map(|v| v.mode().as_str().to_owned())
        .map_err(|e| e.to_string());
    let _ = store.close().await;
    mode
}

fn has_pgvector(dist: &Path) -> bool {
    ["share/postgresql/extension", "share/extension"]
        .iter()
        .any(|d| dist.join(d).join("vector.control").is_file())
}

async fn embedded(home: &str, r: &mut Report) {
    let l = Layout::at(home);
    let inst = match read_install(&l) {
        Ok(Some(i)) => i,
        Ok(None) => {
            r.err.push("storage: postgres-embedded, but PostgreSQL is not installed; run `memory doctor --fix` (or `memory postgres install`)".to_owned());
            return;
        }
        Err(e) => {
            r.err.push(format!("storage: {e}"));
            return;
        }
    };
    let d = l.dist(&inst.pg, &inst.target);
    if !dist::installed(&d) {
        r.err.push(format!(
            "storage: embedded PostgreSQL {} is recorded but its binaries are missing from {}; run `memory doctor --fix`",
            inst.pg,
            d.display()
        ));
        return;
    }
    let pinned = target::target(&target::host())
        .ok()
        .and_then(pins::pin)
        .is_some_and(|p| p.sha256 == inst.sha256);
    r.out.push(format!(
        "storage: embedded PostgreSQL {} ({}), sha256 {}, pgvector {}",
        inst.pg,
        inst.target,
        if pinned {
            "matches this binary's pin"
        } else {
            "differs from this binary's pin"
        },
        if has_pgvector(&d) {
            "present"
        } else {
            "absent (vectors use portable mode)"
        }
    ));
    if !cluster::running(&d, &l.data()).await {
        r.out.push(
            "storage: cluster stopped; `memory serve` starts it and stops it on exit".to_owned(),
        );
        return;
    }
    let Some(sock) = cluster::pid_socket(&l.data()) else {
        r.out.push("storage: cluster running".to_owned());
        return;
    };
    match vector_mode(&cluster::dsn(&sock)).await {
        Ok(m) => r.out.push(format!(
            "storage: cluster running on {}, vectors {m}",
            sock.display()
        )),
        Err(e) => r
            .err
            .push(format!("storage: cluster running but unreachable: {e}")),
    }
}

pub async fn report(cfg: &Config, home: &str) -> Report {
    let mut r = Report::default();
    match cfg.storage_driver {
        StorageDriver::Filesystem => {
            r.memories = memory_files(Path::new(&cfg.data_dir));
            r.out.push(format!(
                "storage: filesystem at {} ({} memory files), vectors in vectors.jsonl sidecars",
                cfg.data_dir, r.memories
            ));
        }
        StorageDriver::Sqlite => {
            match sqlite_file(cfg.database_url.as_deref(), Path::new(&cfg.data_dir)) {
                Ok(f) if !f.exists() => r.out.push(format!(
                    "storage: sqlite {} (created on first use)",
                    f.display()
                )),
                Ok(f) => match open_sqlite(&f) {
                    Ok(s) => match s.storage().read_all_memories(None).await {
                        Ok(m) => {
                            r.memories = m.len();
                            r.out.push(format!(
                                "storage: sqlite {} ({} memories), vectors in the file",
                                f.display(),
                                r.memories
                            ));
                        }
                        Err(e) => r.err.push(format!("storage: sqlite {}: {e}", f.display())),
                    },
                    Err(e) => r.err.push(format!("storage: sqlite {}: {e}", f.display())),
                },
                Err(e) => r.err.push(format!("storage: {e}")),
            }
        }
        StorageDriver::Postgres => {
            let url = cfg.database_url.clone().unwrap_or_default();
            match vector_mode(&url).await {
                Ok(m) => r.out.push(format!(
                    "storage: postgres {} reachable, vectors {m}",
                    redact(&url)
                )),
                Err(e) => r
                    .err
                    .push(format!("storage: postgres {}: {e}", redact(&url))),
            }
        }
        StorageDriver::PostgresEmbedded => embedded(home, &mut r).await,
    }
    r
}

/// Data on a driver other than the default is worth moving, but only on an
/// explicit yes: with no terminal the doctor names the command and stops.
pub fn offer(
    driver: StorageDriver,
    memories: usize,
    prompt: bool,
    ask: &dyn Fn(&str) -> bool,
) -> (Option<String>, bool) {
    if memories == 0 || !matches!(driver, StorageDriver::Filesystem | StorageDriver::Sqlite) {
        return (None, false);
    }
    let hint = format!(
        "storage: managed PostgreSQL is the default now; `memory migrate-store --to postgres-embedded` copies these {memories} memories into it, verifies them and leaves the {} copy untouched",
        driver.as_str()
    );
    if !prompt {
        return (Some(hint), false);
    }
    let yes = ask(&format!(
        "Move these {memories} memories into managed PostgreSQL now? The {} copy stays as it is.",
        driver.as_str()
    ));
    (Some(hint), yes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn the_doctor_never_moves_data_without_a_yes() {
        let asked = Cell::new(0);
        let no = |_: &str| {
            asked.set(asked.get() + 1);
            false
        };
        let (hint, go) = offer(StorageDriver::Filesystem, 3, false, &no);
        assert!(!go && asked.get() == 0);
        assert!(hint.is_some_and(|h| h.contains("migrate-store --to postgres-embedded")));
        let (_, go) = offer(StorageDriver::Sqlite, 3, true, &no);
        assert!(!go && asked.get() == 1);
        let (_, go) = offer(StorageDriver::Filesystem, 3, true, &|_| true);
        assert!(go);
        for (d, n) in [
            (StorageDriver::Filesystem, 0),
            (StorageDriver::Postgres, 5),
            (StorageDriver::PostgresEmbedded, 5),
        ] {
            assert_eq!(offer(d, n, true, &|_| true), (None, false));
        }
    }

    #[test]
    fn memory_files_counts_markdown_under_each_namespace() {
        let dir = std::env::temp_dir().join(format!("nm-doctor-files-{}", uuid::Uuid::new_v4()));
        for p in [
            "team/memories/2026-03-01/a.md",
            "team/memories/2026-03-02/b.md",
            "ops/memories/2026-03-01/c.md",
            "team/documents.json",
            "logs/x.md",
        ] {
            let f = dir.join(p);
            let _ = std::fs::create_dir_all(f.parent().unwrap_or(&dir));
            let _ = std::fs::write(&f, "x");
        }
        assert_eq!(memory_files(&dir), 3);
        assert_eq!(memory_files(&dir.join("missing")), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

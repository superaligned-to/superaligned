use superaligned_engine::service::config::Config;
use superaligned_engine::store::postgres::{
    PostgresOptions, open_postgres_storage, read_schema_version,
};
use superaligned_engine::store::schema::CURRENT_VERSION;

use crate::pg::{
    Layout, attached, dist, installed, not_installed, read_install, run_install, upgrade,
};

#[derive(Debug, Default)]
pub struct Report {
    pub out: Vec<String>,
    pub err: Vec<String>,
}

async fn probe(url: &str, fix: bool) -> Result<(), String> {
    if fix {
        return migrate(url).await;
    }
    let (schema, ver) = read_schema_version(url).await.map_err(|e| e.to_string())?;
    match ver {
        Some(v) if v == CURRENT_VERSION => Ok(()),
        Some(v) if v < CURRENT_VERSION => Err(format!(
            "schema \"{schema}\" is at version {v}, expected {CURRENT_VERSION}; run `superaligned doctor --fix` to migrate"
        )),
        Some(v) => Err(format!(
            "schema \"{schema}\" is at version {v}, newer than this build ({CURRENT_VERSION}); upgrade superaligned"
        )),
        None => Err(format!(
            "schema \"{schema}\" is missing; run `superaligned doctor --fix` to create it"
        )),
    }
}

async fn migrate(url: &str) -> Result<(), String> {
    let store = open_postgres_storage(PostgresOptions {
        url: url.to_owned(),
        schema: None,
        pool_max: None,
        index: superaligned_engine::store::port::EmbeddingIndex::Scan,
    })
    .await
    .map_err(|e| e.to_string())?;
    let _ = store.close().await;
    Ok(())
}

fn redact(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut u) if u.password().is_some() => {
            let _ = u.set_password(Some("***"));
            u.to_string()
        }
        _ => url.to_owned(),
    }
}

pub async fn report(cfg: &Config, home: &str, fix: bool) -> Report {
    let mut r = Report::default();
    let layout = Layout::local(home);
    if layout.is_local_dsn(&cfg.database_url) {
        if fix && !installed(&layout) {
            match run_install(&layout).await {
                Ok(msgs) => r.out.extend(msgs),
                Err(e) => {
                    r.err.push(format!("storage: {e}"));
                    return r;
                }
            }
        }
        let inst = match read_install(&layout) {
            Ok(Some(i)) if dist::installed(&layout.dist(&i.pg, &i.target)) => i,
            Ok(_) => {
                r.err.push(format!("storage: {}", not_installed()));
                return r;
            }
            Err(e) => {
                r.err.push(format!("storage: {e}"));
                return r;
            }
        };
        match upgrade::plan(layout.data_version().as_deref(), &inst.pg) {
            upgrade::Plan::Fresh | upgrade::Plan::Same => {}
            upgrade::Plan::Major { from, to } => {
                r.err.push(format!(
                    "storage: local cluster is PostgreSQL {from}, binaries are {to}"
                ));
                return r;
            }
            upgrade::Plan::Refuse(e) => {
                r.err.push(format!("storage: {e}"));
                return r;
            }
        }
        match attached(&layout).await {
            Ok(Some(dsn)) => match probe(&dsn, fix).await {
                Ok(()) => r.out.push(format!(
                    "storage: local postgres {} ({}) running and reachable",
                    inst.pg, inst.target
                )),
                Err(e) => r.err.push(format!(
                    "storage: local postgres {} ({}): {e}",
                    inst.pg, inst.target
                )),
            },
            Ok(None) => r.out.push(format!(
                "storage: local postgres {} ({}) installed; cluster stopped (`superaligned serve` starts it and stops it on exit)",
                inst.pg, inst.target
            )),
            Err(e) => r.err.push(format!("storage: {e}")),
        }
        return r;
    }

    let url = redact(&cfg.database_url);
    match probe(&cfg.database_url, fix).await {
        Ok(()) => r.out.push(format!("storage: postgres {url} reachable")),
        Err(e) => r.err.push(format!("storage: postgres {url}: {e}")),
    }
    r
}

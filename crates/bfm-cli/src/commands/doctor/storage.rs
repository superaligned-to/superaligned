use bfm_engine::service::config::Config;
use bfm_engine::store::postgres::{PostgresOptions, open_postgres_storage};
use bfm_engine::store::postgres_vectors::ensure_vector_schema;

#[derive(Debug, Default)]
pub struct Report {
    pub out: Vec<String>,
    pub err: Vec<String>,
}

async fn probe(url: &str) -> Result<(), String> {
    let store = open_postgres_storage(PostgresOptions {
        url: url.to_owned(),
        schema: None,
        cache: None,
        pool_max: None,
    })
    .await
    .map_err(|e| e.to_string())?;
    let res = ensure_vector_schema(&store)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string());
    let _ = store.close().await;
    res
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

pub async fn report(cfg: &Config) -> Report {
    let mut r = Report::default();
    let url = redact(&cfg.database_url);
    match probe(&cfg.database_url).await {
        Ok(()) => r.out.push(format!(
            "storage: postgres {url} reachable, pgvector present"
        )),
        Err(e) => r.err.push(format!("storage: postgres {url}: {e}")),
    }
    r
}

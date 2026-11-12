use std::sync::Arc;

use super::{Pool, store_error};
use crate::port::StoreError;
use crate::schema::{DEFAULT_SCHEMA, OLD_SCHEMA, migrate_lock_key, quote_schema};

const COUNTS: &str = "select table_name || '=' || (xpath('/row/c/text()', query_to_xml(format('select count(*) as c from %I.%I', table_schema, table_name), false, true, '')))[1]::text from information_schema.tables where table_type = 'BASE TABLE' and table_schema = $1 order by 1";

const SCHEMAS: &str = "select nspname, to_regclass(quote_ident(nspname) || '.schema_version') is not null from pg_namespace where nspname in ($1, $2)";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub old_store: bool,
    pub new_exists: bool,
    pub new_store: bool,
}

async fn open(url: &str) -> Result<(tokio_postgres::Client, Arc<Pool>), StoreError> {
    let pool = Arc::new(Pool::new(url.to_owned(), "public".to_owned()));
    let client = pool.connect().await?;
    Ok((client, pool))
}

pub async fn inspect(url: &str) -> Result<Found, StoreError> {
    let (client, pool) = open(url).await?;
    let rows = client
        .query(SCHEMAS, &[&DEFAULT_SCHEMA, &OLD_SCHEMA])
        .await
        .map_err(store_error)?;
    let mut found = Found::default();
    for r in rows {
        let name: String = r.get(0);
        let store: bool = r.get(1);
        if name == OLD_SCHEMA {
            found.old_store = store;
        } else {
            found.new_exists = true;
            found.new_store = store;
        }
    }
    drop(client);
    pool.close().await;
    Ok(found)
}

pub async fn counts(url: &str, schema: &str) -> Result<Vec<String>, StoreError> {
    let (client, pool) = open(url).await?;
    let rows = client
        .query(COUNTS, &[&schema])
        .await
        .map_err(store_error)?;
    drop(client);
    pool.close().await;
    Ok(rows.iter().map(|r| r.get::<_, String>(0)).collect())
}

pub fn schema_inverse() -> String {
    format!(
        "alter schema {} rename to {}",
        quote_schema(DEFAULT_SCHEMA),
        quote_schema(OLD_SCHEMA)
    )
}

pub async fn rename_schema(url: &str) -> Result<(), StoreError> {
    let (client, pool) = open(url).await?;
    let run = async {
        client.batch_execute("begin").await.map_err(store_error)?;
        for schema in [OLD_SCHEMA, DEFAULT_SCHEMA] {
            client
                .execute(
                    crate::schema::ADVISORY_XACT_LOCK,
                    &[&migrate_lock_key(schema)],
                )
                .await
                .map_err(store_error)?;
        }
        let taken = client
            .query_one(
                "select exists(select 1 from pg_namespace where nspname = $1)",
                &[&DEFAULT_SCHEMA],
            )
            .await
            .map_err(store_error)?;
        if taken.get::<_, bool>(0) {
            return Err(StoreError::message(format!(
                "schema {DEFAULT_SCHEMA} already exists"
            )));
        }
        client
            .batch_execute(&format!(
                "alter schema {} rename to {}",
                quote_schema(OLD_SCHEMA),
                quote_schema(DEFAULT_SCHEMA)
            ))
            .await
            .map_err(store_error)
    };
    let out = run.await;
    let end = if out.is_ok() { "commit" } else { "rollback" };
    let ended = client.batch_execute(end).await.map_err(store_error);
    drop(client);
    pool.close().await;
    out.and(ended)
}

pub async fn execute_in_tx(url: &str, statements: &[String]) -> Result<(), StoreError> {
    let (client, pool) = open(url).await?;
    let body = format!("begin; {}; commit", statements.join("; "));
    let out = client.batch_execute(&body).await.map_err(store_error);
    if out.is_err() {
        let _ = client.batch_execute("rollback").await;
    }
    drop(client);
    pool.close().await;
    out
}

pub async fn query_strings(url: &str, sql: &str) -> Result<Vec<String>, StoreError> {
    let (client, pool) = open(url).await?;
    let rows = client.query(sql, &[]).await.map_err(store_error)?;
    drop(client);
    pool.close().await;
    Ok(rows.iter().map(|r| r.get::<_, String>(0)).collect())
}

pub async fn execute(url: &str, sql: &str) -> Result<(), StoreError> {
    let (client, pool) = open(url).await?;
    let out = client.batch_execute(sql).await.map_err(store_error);
    drop(client);
    pool.close().await;
    out
}

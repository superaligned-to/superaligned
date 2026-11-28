//! Projection definitions of one graph, stored with their history.
//!
//! The store keeps a definition as the JSON it is given; validating it is the
//! caller's job. Each change of a name writes a new version and never edits an
//! old one, so a version is the same forever.

use serde_json::Value;

use super::{PostgresStorage, store_error};
use crate::store::port::{StoreError, StoredProjection};

const COLUMNS: &str = "name, version, definition::text, deleted, \
to_char(created_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'), created_by";

const LOCK_NAME: &str = "select pg_advisory_xact_lock(hashtextextended('projection:' || $1, 0))";

const LATEST: &str = "select name, version, definition::text, deleted, \
to_char(created_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'), created_by \
from graph_projections where name = $1 order by version desc limit 1";

const INSERT: &str = "insert into graph_projections(name, version, definition, deleted, created_by) \
values ($1, (select coalesce(max(version), 0) + 1 from graph_projections where name = $1), $2::text::jsonb, $3, $4) \
returning name, version, definition::text, deleted, \
to_char(created_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'), created_by";

fn json_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            x == y || matches!((x.as_f64(), y.as_f64()), (Some(ax), Some(by)) if ax == by)
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(a, b)| json_eq(a, b))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|yv| json_eq(v, yv)))
        }
        _ => a == b,
    }
}

fn stored(row: &tokio_postgres::Row) -> Result<StoredProjection, StoreError> {
    let text: String = row.get(2);
    Ok(StoredProjection {
        name: row.get(0),
        version: row.get(1),
        definition: serde_json::from_str(&text)
            .map_err(|e| StoreError::message(format!("stored projection is not JSON: {e}")))?,
        deleted: row.get(3),
        created_at: row.get(4),
        created_by: row.get(5),
    })
}

impl PostgresStorage {
    /// Stores `definition` as the next version of `name`, unless the live
    /// version already holds it. Answers the live version and whether a
    /// version was written.
    pub async fn put_projection(
        &self,
        name: &str,
        definition: &Value,
        actor: &str,
    ) -> Result<(StoredProjection, bool), StoreError> {
        let text = definition.to_string();
        let backend = &self.backend;
        backend
            .transaction_result(|| async {
                let client = backend.active_client()?;
                client
                    .execute(LOCK_NAME, &[&name])
                    .await
                    .map_err(store_error)?;
                if let Some(row) = client
                    .query_opt(LATEST, &[&name])
                    .await
                    .map_err(store_error)?
                {
                    let latest = stored(&row)?;
                    if !latest.deleted && json_eq(&latest.definition, definition) {
                        return Ok((latest, false));
                    }
                }
                let row = client
                    .query_one(INSERT, &[&name, &text, &false, &actor])
                    .await
                    .map_err(store_error)?;
                Ok((stored(&row)?, true))
            })
            .await
    }

    /// The live version of `name`, or `version` of it when given. A retired
    /// name has no live version; an old version stays readable.
    pub async fn get_projection(
        &self,
        name: &str,
        version: Option<i64>,
    ) -> Result<Option<StoredProjection>, StoreError> {
        let client = self.backend.work_client().await?;
        let row = match version {
            Some(v) => client
                .client()
                .query_opt(
                    &format!(
                        "select {COLUMNS} from graph_projections where name = $1 and version = $2"
                    ),
                    &[&name, &v],
                )
                .await,
            None => client.client().query_opt(LATEST, &[&name]).await,
        }
        .map_err(store_error)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let found = stored(&row)?;
        Ok((!found.deleted || version.is_some()).then_some(found))
    }

    /// The live version of every projection, by name.
    pub async fn list_projections(&self) -> Result<Vec<StoredProjection>, StoreError> {
        let rows = self
            .backend
            .work_client()
            .await?
            .client()
            .query(
                &format!(
                    "select distinct on (name collate \"C\") {COLUMNS} from graph_projections order by name collate \"C\", version desc"
                ),
                &[],
            )
            .await
            .map_err(store_error)?;
        let mut out = Vec::new();
        for row in &rows {
            let found = stored(row)?;
            if !found.deleted {
                out.push(found);
            }
        }
        Ok(out)
    }

    /// Every version of `name`, oldest first, retirements included.
    pub async fn projection_history(
        &self,
        name: &str,
    ) -> Result<Vec<StoredProjection>, StoreError> {
        let rows = self
            .backend
            .work_client()
            .await?
            .client()
            .query(
                &format!(
                    "select {COLUMNS} from graph_projections where name = $1 order by version"
                ),
                &[&name],
            )
            .await
            .map_err(store_error)?;
        rows.iter().map(stored).collect()
    }

    /// Retires `name` by writing a version that keeps the last definition and
    /// marks it deleted. Answers `false` when no live version exists.
    pub async fn delete_projection(&self, name: &str, actor: &str) -> Result<bool, StoreError> {
        let backend = &self.backend;
        backend
            .transaction_result(|| async {
                let client = backend.active_client()?;
                client
                    .execute(LOCK_NAME, &[&name])
                    .await
                    .map_err(store_error)?;
                let Some(row) = client
                    .query_opt(LATEST, &[&name])
                    .await
                    .map_err(store_error)?
                else {
                    return Ok(false);
                };
                let latest = stored(&row)?;
                if latest.deleted {
                    return Ok(false);
                }
                client
                    .query_one(
                        INSERT,
                        &[&name, &latest.definition.to_string(), &true, &actor],
                    )
                    .await
                    .map_err(store_error)?;
                Ok(true)
            })
            .await
    }
}

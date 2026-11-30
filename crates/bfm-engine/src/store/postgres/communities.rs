//! Derived community detection runs stored in one graph's schema.
//!
//! All reads and writes stay strictly within `community_runs`,
//! `community_levels`, and `community_memberships`; canonical `nodes` and
//! `edges` are never applied here.

use tokio_postgres::types::ToSql;

use super::{Backend, PostgresStorage, store_error};
use crate::store::port::{
    CommunityMemberFilter, CommunityStorageUsage, NewCommunityRun, StoreError,
    StoredCommunityLevel, StoredCommunityMember, StoredCommunityRun,
};

const RUN_COLUMNS: &str = "id, run_key, revision, projection_name, projection_version, \
parameters::text, seed, node_count, edge_count, level_count, capped, \
to_char(created_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'), created_by";

const FORGET_NODE_MEMBERSHIPS: &str = "delete from community_memberships where node_id = $1";

fn stored_run(row: &tokio_postgres::Row) -> Result<StoredCommunityRun, StoreError> {
    let params_text: String = row.get(5);
    let seed_raw: i64 = row.get(6);
    Ok(StoredCommunityRun {
        id: row.get(0),
        run_key: row.get(1),
        revision: row.get(2),
        projection_name: row.get(3),
        projection_version: row.get(4),
        parameters: serde_json::from_str(&params_text).map_err(|e| {
            StoreError::message(format!("stored community parameters not JSON: {e}"))
        })?,
        seed: seed_raw as u64,
        node_count: row.get(7),
        edge_count: row.get(8),
        level_count: row.get(9),
        capped: row.get(10),
        created_at: row.get(11),
        created_by: row.get(12),
    })
}

impl Backend {
    /// Removes all stored community memberships referencing `id`.
    /// Called inside `erase_node`'s transaction so erased nodes vanish from
    /// derived community tables too.
    pub(super) async fn forget_node_communities(&self, id: &str) -> Result<(), StoreError> {
        self.active_client()?
            .execute(FORGET_NODE_MEMBERSHIPS, &[&id])
            .await
            .map_err(store_error)?;
        Ok(())
    }
}

impl PostgresStorage {
    /// Looks up a community run by its canonical `run_key`.
    pub async fn get_community_run_by_key(
        &self,
        run_key: &str,
    ) -> Result<Option<StoredCommunityRun>, StoreError> {
        let row = self
            .backend
            .work_client()
            .await?
            .client()
            .query_opt(
                &format!("select {RUN_COLUMNS} from community_runs where run_key = $1"),
                &[&run_key],
            )
            .await
            .map_err(store_error)?;
        row.as_ref().map(stored_run).transpose()
    }

    /// Looks up a community run by its `id`.
    pub async fn get_community_run(
        &self,
        id: &str,
    ) -> Result<Option<StoredCommunityRun>, StoreError> {
        let row = self
            .backend
            .work_client()
            .await?
            .client()
            .query_opt(
                &format!("select {RUN_COLUMNS} from community_runs where id = $1"),
                &[&id],
            )
            .await
            .map_err(store_error)?;
        row.as_ref().map(stored_run).transpose()
    }

    /// Lists stored community runs, newest first.
    pub async fn list_community_runs(
        &self,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<StoredCommunityRun>, StoreError> {
        let rows = self
            .backend
            .work_client()
            .await?
            .client()
            .query(
                &format!(
                    "select {RUN_COLUMNS} from community_runs \
                     order by created_at desc, id collate \"C\" asc limit $1 offset $2"
                ),
                &[&limit, &offset],
            )
            .await
            .map_err(store_error)?;
        rows.iter().map(stored_run).collect()
    }

    /// Saves a derived community run, its levels, and its memberships in one
    /// transaction. If `run_key` already exists, returns the existing run and
    /// `false` without overwriting it.
    pub async fn save_community_run(
        &self,
        run: &NewCommunityRun,
    ) -> Result<(StoredCommunityRun, bool), StoreError> {
        let params_text = run.parameters.to_string();
        let seed_raw = run.seed as i64;
        let backend = &self.backend;
        backend
            .transaction_result(|| async {
                let client = backend.active_client()?;
                let inserted = client
                    .query_opt(
                        &format!(
                            "insert into community_runs \
                             (id, run_key, revision, projection_name, projection_version, \
                              parameters, seed, node_count, edge_count, level_count, capped, created_by) \
                             values ($1, $2, $3, $4, $5, $6::text::jsonb, $7, $8, $9, $10, $11, $12) \
                             on conflict (run_key) do nothing \
                             returning {RUN_COLUMNS}"
                        ),
                        &[
                            &run.id,
                            &run.run_key,
                            &run.revision,
                            &run.projection_name,
                            &run.projection_version,
                            &params_text,
                            &seed_raw,
                            &run.node_count,
                            &run.edge_count,
                            &run.level_count,
                            &run.capped,
                            &run.created_by,
                        ],
                    )
                    .await
                    .map_err(store_error)?;

                let Some(row) = inserted else {
                    let existing = client
                        .query_one(
                            &format!(
                                "select {RUN_COLUMNS} from community_runs where run_key = $1"
                            ),
                            &[&run.run_key],
                        )
                        .await
                        .map_err(store_error)?;
                    return Ok((stored_run(&existing)?, false));
                };
                let stored = stored_run(&row)?;

                if !run.levels.is_empty() {
                    let levels: Vec<i32> = run.levels.iter().map(|l| l.level).collect();
                    let counts: Vec<i32> = run.levels.iter().map(|l| l.community_count).collect();
                    let mods: Vec<f64> = run.levels.iter().map(|l| l.modularity).collect();
                    client
                        .execute(
                            "insert into community_levels (run_id, level, community_count, modularity) \
                             select $1, t.lvl, t.cnt, t.mod \
                             from unnest($2::int4[], $3::int4[], $4::float8[]) as t(lvl, cnt, mod)",
                            &[&stored.id, &levels, &counts, &mods],
                        )
                        .await
                        .map_err(store_error)?;
                }

                if !run.members.is_empty() {
                    let levels: Vec<i32> = run.members.iter().map(|m| m.level).collect();
                    let nodes: Vec<&str> =
                        run.members.iter().map(|m| m.node_id.as_str()).collect();
                    let comms: Vec<i32> = run.members.iter().map(|m| m.community_id).collect();
                    client
                        .execute(
                            "insert into community_memberships (run_id, level, node_id, community_id) \
                             select $1, t.lvl, t.nid, t.cid \
                             from unnest($2::int4[], $3::text[], $4::int4[]) as t(lvl, nid, cid)",
                            &[&stored.id, &levels, &nodes, &comms],
                        )
                        .await
                        .map_err(store_error)?;
                }

                Ok((stored, true))
            })
            .await
    }

    /// Deletes a stored community run and cascades to its levels and
    /// memberships. Answers `false` when no run with `id` exists.
    pub async fn delete_community_run(&self, id: &str) -> Result<bool, StoreError> {
        let count = self
            .backend
            .work_client()
            .await?
            .client()
            .execute("delete from community_runs where id = $1", &[&id])
            .await
            .map_err(store_error)?;
        Ok(count > 0)
    }

    /// Returns stored hierarchy levels for `run_id`, finest first.
    pub async fn get_community_levels(
        &self,
        run_id: &str,
    ) -> Result<Vec<StoredCommunityLevel>, StoreError> {
        let rows = self
            .backend
            .work_client()
            .await?
            .client()
            .query(
                "select level, community_count, modularity \
                 from community_levels where run_id = $1 order by level asc",
                &[&run_id],
            )
            .await
            .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|r| StoredCommunityLevel {
                level: r.get(0),
                community_count: r.get(1),
                modularity: r.get(2),
            })
            .collect())
    }

    /// Queries stored memberships for `run_id` matching `filter`.
    pub async fn get_community_members(
        &self,
        run_id: &str,
        filter: &CommunityMemberFilter,
    ) -> Result<Vec<StoredCommunityMember>, StoreError> {
        let mut sql = String::from(
            "select level, node_id, community_id from community_memberships where run_id = $1",
        );
        let mut params: Vec<&(dyn ToSql + Sync)> = vec![&run_id];
        if let Some(level) = &filter.level {
            params.push(level);
            sql.push_str(&format!(" and level = ${}", params.len()));
        }
        if let Some(community_id) = &filter.community_id {
            params.push(community_id);
            sql.push_str(&format!(" and community_id = ${}", params.len()));
        }
        if let Some(node_id) = &filter.node_id {
            params.push(node_id);
            sql.push_str(&format!(" and node_id = ${}", params.len()));
        }
        sql.push_str(" order by level asc, community_id asc, node_id collate \"C\" asc");
        if let Some(limit) = &filter.limit {
            params.push(limit);
            sql.push_str(&format!(" limit ${}", params.len()));
        }
        if let Some(offset) = &filter.offset {
            params.push(offset);
            sql.push_str(&format!(" offset ${}", params.len()));
        }
        let rows = self
            .backend
            .work_client()
            .await?
            .client()
            .query(&sql, &params)
            .await
            .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|r| StoredCommunityMember {
                level: r.get(0),
                node_id: r.get(1),
                community_id: r.get(2),
            })
            .collect())
    }

    /// Current derived community storage usage in this graph's schema.
    pub async fn community_storage_usage(&self) -> Result<CommunityStorageUsage, StoreError> {
        let row = self
            .backend
            .work_client()
            .await?
            .client()
            .query_one(
                "select (select count(*) from community_runs), \
                        (select count(*) from community_memberships)",
                &[],
            )
            .await
            .map_err(store_error)?;
        Ok(CommunityStorageUsage {
            runs: row.get(0),
            memberships: row.get(1),
        })
    }
}

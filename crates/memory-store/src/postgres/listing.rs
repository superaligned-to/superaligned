use std::collections::BTreeMap;
use std::future::Future;

use super::{PostgresStorage, store_error};
use crate::port::{ListPage, ListQuery, StoreError};
use memory_core::js_json::JsonValue;
use memory_core::temporal::{is_current, iso_instant};
use memory_core::types::MemoryFile;
use tokio_postgres::types::ToSql;

const PLAIN: &str = r#"coalesce((coalesce(frontmatter->'status','null'::jsonb) in ('null'::jsonb,'"active"'::jsonb) and coalesce(btrim(case when jsonb_typeof(frontmatter->'valid_at')='string' then frontmatter->>'valid_at' end),'')='' and coalesce(btrim(case when jsonb_typeof(frontmatter->'invalid_at')='string' then frontmatter->>'invalid_at' end),'')='' and jsonb_typeof(frontmatter->'created')='string' and (frontmatter->>'created') ~ '^[0-9]{4}-(((0[1-9]|1[0-2])-(0[1-9]|1[0-9]|2[0-8]))|((0[13-9]|1[0-2])-(29|30))|((0[13578]|1[02])-31))T([01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9]\.[0-9]{3}Z$'), false)"#;

const KEY: &str = r#"((coalesce(case when jsonb_typeof(frontmatter->'created')='string' then frontmatter->>'created' end,'')||':'||coalesce(case when jsonb_typeof(frontmatter->'id')='string' then frontmatter->>'id' end,'')) collate "C")"#;

const ENTITY: &str =
    "case when jsonb_typeof(frontmatter->'entityRef')='string' then frontmatter->>'entityRef' end";

pub(super) fn indexes() -> [(&'static str, String); 4] {
    let make = |name: &'static str, body: String| {
        (
            name,
            format!("create index concurrently if not exists {name} on memories {body}"),
        )
    };
    [
        make(
            "memories_namespace_id_c",
            r#"(namespace, id collate "C")"#.to_owned(),
        ),
        make("memories_list_key", format!("(namespace, {KEY})")),
        make(
            "memories_list_plain",
            format!("(namespace, (frontmatter->>'created')) where {PLAIN}"),
        ),
        make(
            "memories_list_irregular",
            format!("(namespace) where not {PLAIN}"),
        ),
    ]
}

fn entity_eq(n: usize) -> String {
    format!(" and {ENTITY} = ${n}")
}

type Tally = BTreeMap<(String, Option<String>), i64>;

impl PostgresStorage {
    async fn snapshot<T, F, Fut>(&self, work: F) -> Result<T, StoreError>
    where
        T: Send,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = Result<T, StoreError>> + Send,
    {
        if self.backend.in_transaction() {
            return work().await;
        }
        self.backend
            .transaction_result(|| async {
                self.backend
                    .active_client()?
                    .batch_execute("set transaction isolation level repeatable read, read only")
                    .await
                    .map_err(store_error)?;
                work().await
            })
            .await
    }

    pub(super) async fn list_current(
        &self,
        q: ListQuery<'_>,
    ) -> Result<Option<ListPage>, StoreError> {
        self.backend.ensure_list_indexes();
        let Some(now) = iso_instant(q.now_ms) else {
            return Ok(None);
        };
        self.snapshot(|| self.list_in(q, &now)).await.map(Some)
    }

    async fn list_in(&self, q: ListQuery<'_>, now: &str) -> Result<ListPage, StoreError> {
        let need = q.limit + 1;
        let mut found: Vec<(String, String, MemoryFile)> = Vec::new();
        for ns in q.namespaces {
            found.extend(
                self.current_after(ns, q.entity_ref, q.after, need, q.now_ms)
                    .await?,
            );
        }
        found.sort_by(|a, b| b.0.cmp(&a.0));
        let has_more = found.len() > q.limit;
        found.truncate(q.limit);

        let per_ns = |t: &Tally| {
            let mut m: BTreeMap<String, usize> = BTreeMap::new();
            for ((ns, _), n) in t {
                *m.entry(ns.clone()).or_default() += usize::try_from(*n).unwrap_or(0);
            }
            m
        };
        let counts = per_ns(&self.tally(q.scope, None, false, q.now_ms, now).await?);
        let matched = match q.entity_ref {
            None => q
                .namespaces
                .iter()
                .map(|ns| counts.get(ns).copied().unwrap_or(0))
                .sum(),
            Some(e) => per_ns(
                &self
                    .tally(q.namespaces, Some(e), false, q.now_ms, now)
                    .await?,
            )
            .values()
            .sum(),
        };
        Ok(ListPage {
            items: found.into_iter().map(|(_, ns, f)| (ns, f)).collect(),
            has_more,
            matched,
            counts: counts.into_iter().collect(),
        })
    }

    pub(super) async fn entity_counts(
        &self,
        namespace: &str,
        now_ms: f64,
    ) -> Result<Option<Vec<(String, usize)>>, StoreError> {
        self.backend.ensure_list_indexes();
        let Some(now) = iso_instant(now_ms) else {
            return Ok(None);
        };
        let ns = [namespace.to_owned()];
        let t = self
            .snapshot(|| self.tally(&ns, None, true, now_ms, &now))
            .await?;
        Ok(Some(
            t.into_iter()
                .filter_map(|((_, e), n)| e.map(|e| (e, usize::try_from(n).unwrap_or(0))))
                .collect(),
        ))
    }

    async fn current_after(
        &self,
        ns: &str,
        entity: Option<&str>,
        after: Option<&str>,
        need: usize,
        now_ms: f64,
    ) -> Result<Vec<(String, String, MemoryFile)>, StoreError> {
        let batch = i64::try_from(need + 16).unwrap_or(i64::MAX);
        let client = self.backend.work_client().await?;
        let mut cursor = after.map(str::to_owned);
        let mut out = Vec::new();
        loop {
            let rows = {
                let mut sql = format!(
                    "select id, namespace, frontmatter::text, content, {KEY} from memories where namespace = $1"
                );
                let mut params: Vec<&(dyn ToSql + Sync)> = vec![&ns];
                if let Some(c) = &cursor {
                    sql.push_str(&format!(" and {KEY} < ${}", params.len() + 1));
                    params.push(c);
                }
                if let Some(e) = &entity {
                    sql.push_str(&entity_eq(params.len() + 1));
                    params.push(e);
                }
                sql.push_str(&format!(" order by {KEY} desc limit ${}", params.len() + 1));
                params.push(&batch);
                client
                    .client()
                    .query(&sql, &params)
                    .await
                    .map_err(store_error)?
            };
            let full = i64::try_from(rows.len()).unwrap_or(i64::MAX) == batch;
            for row in &rows {
                let key: String = row.get(4);
                let file = self.backend.file_from_row(row)?;
                cursor = Some(key.clone());
                if is_current(&file.frontmatter, now_ms) {
                    out.push((key, row.get(1), file));
                    if out.len() >= need {
                        return Ok(out);
                    }
                }
            }
            if !full {
                return Ok(out);
            }
        }
    }

    async fn tally(
        &self,
        namespaces: &[String],
        entity: Option<&str>,
        by_entity: bool,
        now_ms: f64,
        now: &str,
    ) -> Result<Tally, StoreError> {
        let client = self.backend.work_client().await?;
        let c = client.client();
        let mut t = Tally::new();
        let mut add = |ns: String, e: Option<String>, n: i64| {
            *t.entry((ns, e)).or_default() += n;
        };

        let group = if by_entity { ENTITY } else { "null::text" };
        let filter = if entity.is_some() {
            entity_eq(2)
        } else {
            String::new()
        };
        let mut params: Vec<&(dyn ToSql + Sync)> = vec![&namespaces];
        if let Some(e) = &entity {
            params.push(e);
        }
        let n = params.len() + 1;
        if by_entity {
            let sql = format!(
                "select namespace, {group}, count(*) from memories where namespace = any($1) and {PLAIN} and (frontmatter->>'created') <= ${n}{filter} group by 1, 2"
            );
            let mut p = params.clone();
            p.push(&now);
            for r in c.query(&sql, &p).await.map_err(store_error)? {
                add(r.get(0), r.get(1), r.get(2));
            }
        } else {
            let all = format!(
                "select namespace, count(*) from memories where namespace = any($1) and {PLAIN}{filter} group by 1"
            );
            for r in c.query(&all, &params).await.map_err(store_error)? {
                add(r.get(0), None, r.get(1));
            }
            let future = format!(
                "select namespace, count(*) from memories where namespace = any($1) and {PLAIN} and (frontmatter->>'created') > ${n}{filter} group by 1"
            );
            let mut p = params.clone();
            p.push(&now);
            for r in c.query(&future, &p).await.map_err(store_error)? {
                add(r.get(0), None, -r.get::<_, i64>(1));
            }
        }

        let irregular = format!(
            "select id, namespace, frontmatter::text, '' from memories where namespace = any($1) and not {PLAIN}{filter}"
        );
        for r in c.query(&irregular, &params).await.map_err(store_error)? {
            let file = self.backend.file_from_row(&r)?;
            if !is_current(&file.frontmatter, now_ms) {
                continue;
            }
            let e = if by_entity {
                file.frontmatter
                    .get("entityRef")
                    .and_then(JsonValue::as_str)
                    .map(str::to_owned)
            } else {
                None
            };
            add(r.get(1), e, 1);
        }
        Ok(t)
    }
}

#[cfg(test)]
#[path = "listing_tests.rs"]
mod tests;

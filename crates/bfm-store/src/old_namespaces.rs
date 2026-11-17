use bfm_core::namespaces::{NAMESPACE, encode_namespace};
use serde_json::Value;

use crate::port::StoreError;

pub(crate) const FOUND: &str =
    "select namespace from memories union select namespace from ingest_queue order by 1";

/// The statements that move everything stored under `name` to the one pool.
#[must_use]
pub fn rename_sql(name: &str, schema: &str) -> String {
    let enc = encode_namespace(name);
    let old = format!("\"namespace\":{}", Value::String(name.to_owned())).replace('\'', "''");
    let new = format!("\"namespace\":\"{NAMESPACE}\"");
    let front = format!("jsonb_set(frontmatter, '{{namespace}}', '\"{NAMESPACE}\"')");
    let body =
        format!("convert_to(replace(convert_from(body, 'UTF8'), '{old}', '{new}'), 'UTF8')");
    let mut sql = format!(
        "begin; set local search_path to {schema}, public; update memories set namespace = '{NAMESPACE}', frontmatter = {front};"
    );
    for table in ["graph_nodes", "ingest_queue"] {
        sql.push_str(&format!(" update {table} set namespace = '{NAMESPACE}';"));
    }
    let lit = name.replace('\'', "''");
    for pre in ["", "sources:"] {
        sql.push_str(&format!(
            " update vectors set namespace = '{pre}{NAMESPACE}' where namespace = '{pre}{lit}';"
        ));
    }
    for table in ["documents", "stream_entries"] {
        sql.push_str(&format!(" update {table} set body = {body};"));
        for dir in ["", "stats/", "ingest-log/"] {
            let from = format!("{dir}{enc}/");
            let n = from.len();
            sql.push_str(&format!(
                " update {table} set key = '{dir}{NAMESPACE}/' || substr(key, {}) where substr(key, 1, {n}) = '{from}';",
                n + 1
            ));
        }
    }
    sql.push_str(" commit;");
    sql
}

/// Refuses a store that holds memories or queued jobs outside the one pool.
///
/// # Errors
///
/// Names every namespace found; for a single one, lists the statements that
/// rename it.
pub fn only_default(found: &[String], schema: &str) -> Result<(), StoreError> {
    let old: Vec<&str> = found
        .iter()
        .map(String::as_str)
        .filter(|n| *n != NAMESPACE)
        .collect();
    let intro = "namespaces were removed and only \"default\" is read; nothing was changed";
    match (old.as_slice(), found.len()) {
        ([], _) => Ok(()),
        ([name], 1) => Err(StoreError::message(format!(
            "this store holds its data under the namespace \"{name}\": {intro}. To keep the data, stop every bfm process, back up the database, run the statements below against it, then start again. They are one transaction, so a statement that fails changes nothing. If the stored settings (document key state/settings.toml) hold a namespaces entry, delete it and move that namespace's profile ids into a top-level profiles list.\n{}",
            rename_sql(name, schema)
        ))),
        _ => Err(StoreError::message(format!(
            "this store holds data under more than one namespace ({}): {intro}. Merge them by hand into \"default\" before starting.",
            found
                .iter()
                .map(|n| format!("\"{n}\""))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

#[cfg(test)]
mod tests {
    use bfm_core::types::{MemoryCategory, MemoryFrontmatter, MemoryWrite};

    use super::*;
    use crate::ingest_queue::{IngestQueueStore, NewItem, Stats};
    use crate::port::{StateStore, StorageLike};

    const AT: &str = "2026-03-01T00:00:00.000Z";
    const LEFT: &str = "select (select count(*) from memories where namespace <> 'default') \
        + (select count(*) from graph_nodes where namespace <> 'default') \
        + (select count(*) from vectors where namespace not in ('default', 'sources:default')) \
        + (select count(*) from ingest_queue where namespace <> 'default') \
        + (select count(*) from documents where key like '%team/%') \
        + (select count(*) from stream_entries where key like '%team/%')";

    async fn seed<S: StorageLike, T: StateStore + IngestQueueStore>(storage: &S, state: &T) {
        let fm = MemoryFrontmatter::new("mem-1", MemoryCategory::Fact, AT, AT, "test", "team");
        storage
            .write_memory(MemoryWrite {
                frontmatter: fm,
                content: "kept".to_owned(),
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        for (key, body) in [
            ("team/aliases.jsonl", "{\"alias\":\"a\"}\n"),
            ("team/source-turns.jsonl", "{\"turn\":1}\n"),
            ("stats/team/ingest.json", "{}"),
        ] {
            state
                .write(key, body)
                .await
                .unwrap_or_else(|e| panic!("{e}"));
        }
        state
            .append(
                "team/ingest-log.jsonl",
                "{\"namespace\":\"team\",\"id\":1}\n",
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let job = NewItem::queued("team", "observe", "turn", AT, "{}".to_owned());
        if state.enqueue(&[job], None, 0).await.is_err() {
            panic!("the job was not queued");
        }
    }

    async fn renamed<S: StorageLike, T: StateStore + IngestQueueStore>(storage: &S, state: &T) {
        let got = storage
            .get_memory_by_id("mem-1", Some(NAMESPACE))
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("the memory is not under default"));
        assert_eq!(got.content, "kept");
        assert_eq!(
            got.frontmatter.get("namespace").and_then(Value::as_str),
            Some(NAMESPACE)
        );
        for (key, body) in [
            ("default/aliases.jsonl", "{\"alias\":\"a\"}\n"),
            ("default/source-turns.jsonl", "{\"turn\":1}\n"),
            ("stats/default/ingest.json", "{}"),
            (
                "default/ingest-log.jsonl",
                "{\"namespace\":\"default\",\"id\":1}\n",
            ),
        ] {
            assert_eq!(
                state.read(key).await.ok().flatten().as_deref(),
                Some(body),
                "{key}"
            );
        }
        let queued = state.stats(Some(NAMESPACE)).await.map(|s| s.queued);
        assert_eq!(queued.ok(), Some(1));
        assert_eq!(state.stats(Some("team")).await.ok(), Some(Stats::default()));
    }

    fn refused(res: Result<(), StoreError>, sql: &str) {
        let msg = res
            .err()
            .unwrap_or_else(|| panic!("a store under team must be refused"))
            .to_string();
        assert!(msg.contains("under the namespace \"team\""), "{msg}");
        assert!(msg.ends_with(sql), "{msg}");
    }

    #[test]
    fn only_the_default_pool_passes() {
        let of = |names: &[&str]| {
            let found: Vec<String> = names.iter().map(|n| (*n).to_owned()).collect();
            only_default(&found, "bfm").err().map(|e| e.to_string())
        };
        assert_eq!(of(&[]), None);
        assert_eq!(of(&["default"]), None);
        for names in [["default", "team"], ["ops", "team"]] {
            let msg = of(&names).unwrap_or_else(|| panic!("{names:?} must be refused"));
            assert!(
                msg.contains(&format!("(\"{}\", \"{}\")", names[0], names[1])),
                "{msg}"
            );
            assert!(msg.contains("Merge them by hand"), "{msg}");
            assert!(!msg.contains("begin;"), "{msg}");
        }
    }

    #[tokio::test]
    async fn a_postgres_store_under_one_old_namespace_is_refused_and_its_statements_rename_it() {
        let Some(url) = bfm_core::compat::env_var("BFM_TEST_DATABASE_URL") else {
            eprintln!("PostgreSQL namespace test skipped: BFM_TEST_DATABASE_URL is unset");
            return;
        };
        let schema = format!("test_old_ns_{}", uuid::Uuid::new_v4().simple());
        let open = || {
            crate::postgres::open_postgres_storage(crate::postgres::PostgresOptions {
                url: url.clone(),
                schema: Some(schema.clone()),
                cache: None,
                pool_max: None,
            })
        };
        let store = open().await.unwrap_or_else(|e| panic!("{e}"));
        let vectors = crate::postgres_vectors::ensure_vector_schema(&store)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        seed(&store.storage(), &store.state()).await;
        let sql = rename_sql("team", &schema);
        refused(store.only_default().await, &sql);
        drop(vectors);
        store.close().await.unwrap_or_else(|e| panic!("{e}"));

        let config: tokio_postgres::Config = url.parse().unwrap_or_else(|e| panic!("{e}"));
        let (client, connection) = config
            .connect(tokio_postgres::NoTls)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let driver = tokio::spawn(connection);
        client
            .batch_execute(&sql)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        client
            .batch_execute(&format!("set search_path to {schema}, public"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let left: i64 = client
            .query_one(LEFT, &[])
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .get(0);
        assert_eq!(left, 0);
        drop(client);
        let _ = driver.await;

        let store = open().await.unwrap_or_else(|e| panic!("{e}"));
        assert!(store.only_default().await.is_ok());
        renamed(&store.storage(), &store.state()).await;
        store.close().await.unwrap_or_else(|e| panic!("{e}"));
        crate::tests_support::drop_schema(&url, &schema).await;
    }
}

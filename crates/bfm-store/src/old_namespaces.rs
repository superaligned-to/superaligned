use bfm_core::namespaces::{NAMESPACE, encode_namespace};
use serde_json::Value;

use crate::port::StoreError;

pub(crate) const FOUND: &str =
    "select namespace from memories union select namespace from ingest_queue order by 1";

/// The statements that move everything stored under `names` to the one pool.
#[must_use]
pub fn rename_sql(names: &[&str], schema: &str) -> String {
    let lit = |v: &str| v.replace('\'', "''");
    let front = format!("jsonb_set(frontmatter, '{{namespace}}', '\"{NAMESPACE}\"')");
    let mut sql = format!(
        "begin; set local search_path to {schema}, public; update memories set namespace = '{NAMESPACE}', frontmatter = {front} where namespace <> '{NAMESPACE}';"
    );
    for table in ["graph_nodes", "ingest_queue"] {
        sql.push_str(&format!(
            " update {table} set namespace = '{NAMESPACE}' where namespace <> '{NAMESPACE}';"
        ));
    }
    let new = format!("\"namespace\":\"{NAMESPACE}\"");
    let mut body = "convert_from(body, 'UTF8')".to_owned();
    let mut arms = String::new();
    let mut hits = Vec::new();
    for name in names {
        for pre in ["", "sources:", "janitor-entities:"] {
            sql.push_str(&format!(
                " update vectors set namespace = '{pre}{NAMESPACE}' where namespace = '{pre}{}';",
                lit(name)
            ));
        }
        let old = lit(&format!(
            "\"namespace\":{}",
            Value::String((*name).to_owned())
        ));
        body = format!("replace({body}, '{old}', '{new}')");
        hits.push(format!("position(convert_to('{old}', 'UTF8') in body) > 0"));
        let enc = lit(&encode_namespace(name));
        for dir in ["", "stats/", "ingest-log/", "state/janitor-entities/"] {
            let from = format!("{dir}{enc}/");
            let n = from.chars().count();
            arms.push_str(&format!(
                " when left(key, {n}) = '{from}' then '{dir}{NAMESPACE}/' || substr(key, {})",
                n + 1
            ));
            hits.push(format!("left(key, {n}) = '{from}'"));
        }
    }
    for table in ["documents", "stream_entries"] {
        sql.push_str(&format!(
            " update {table} set key = case{arms} else key end, body = convert_to({body}, 'UTF8') where {};",
            hits.join(" or ")
        ));
    }
    sql.push_str(" commit;");
    sql
}

/// Refuses a store that holds memories or queued jobs outside the one pool.
///
/// # Errors
///
/// Names every namespace found and lists the statements that move them to
/// the one pool.
pub fn only_default(found: &[String], schema: &str) -> Result<(), StoreError> {
    let old: Vec<&str> = found
        .iter()
        .map(String::as_str)
        .filter(|n| *n != NAMESPACE)
        .collect();
    if old.is_empty() {
        return Ok(());
    }
    let held = found
        .iter()
        .map(|n| format!("\"{n}\""))
        .collect::<Vec<_>>()
        .join(", ");
    Err(StoreError::message(format!(
        "this store holds data under the namespaces {held}: namespaces were removed and only \"{NAMESPACE}\" is read; nothing was changed. To keep the data, stop every bfm process, back up the database, run the statements below against it, then start again. They move everything into \"{NAMESPACE}\" in one transaction, so a statement that fails changes nothing; one fails when two namespaces hold the same key, and those need a merge by hand.\n{}",
        rename_sql(&old, schema)
    )))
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
        + (select count(*) from vectors where namespace not in ('default', 'sources:default', 'janitor-entities:default')) \
        + (select count(*) from ingest_queue where namespace <> 'default') \
        + (select count(*) from documents where key like '%team/%' or key like '%ops/%') \
        + (select count(*) from stream_entries where key like '%team/%' or key like '%ops/%')";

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
            ("state/janitor-entities/team/catalog.json", "{}"),
            ("state/costs/started-at", "kept"),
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
            ("state/janitor-entities/default/catalog.json", "{}"),
            ("state/costs/started-at", "kept"),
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
        assert_eq!(queued.ok(), Some(2));
        assert_eq!(
            state
                .read("default/documents.json")
                .await
                .ok()
                .flatten()
                .as_deref(),
            Some("{}")
        );
        assert_eq!(state.stats(Some("team")).await.ok(), Some(Stats::default()));
    }

    fn refused(res: Result<(), StoreError>, sql: &str) {
        let msg = res
            .err()
            .unwrap_or_else(|| panic!("a store under team must be refused"))
            .to_string();
        assert!(
            msg.contains("under the namespaces \"ops\", \"team\""),
            "{msg}"
        );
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
        let msg = of(&["default", "team"]).unwrap_or_else(|| panic!("team must be refused"));
        assert!(msg.contains("\"default\", \"team\""), "{msg}");
        assert!(msg.ends_with(&rename_sql(&["team"], "bfm")), "{msg}");
    }

    #[test]
    fn each_table_is_updated_once_and_only_where_it_names_an_old_namespace() {
        let sql = rename_sql(&["a_b", "it's"], "bfm");
        for table in ["documents", "stream_entries"] {
            assert_eq!(sql.matches(&format!("update {table} set")).count(), 1);
        }
        assert!(sql.contains("left(key, 4) = 'a_b/'"), "{sql}");
        assert!(
            sql.contains("left(key, 27) = 'state/janitor-entities/a_b/'"),
            "{sql}"
        );
        assert!(
            sql.contains("where namespace = 'janitor-entities:it''s'"),
            "{sql}"
        );
        assert!(sql.contains("left(key, 9) = 'it~0027s/'"), "{sql}");
    }

    #[tokio::test]
    async fn a_postgres_store_under_old_namespaces_is_refused_and_its_statements_merge_them() {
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
        let extra = NewItem::queued("ops", "observe", "turn", AT, "{}".to_owned());
        if store.state().enqueue(&[extra], None, 0).await.is_err() {
            panic!("the job was not queued");
        }
        store
            .state()
            .write("ops/documents.json", "{}")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let sql = rename_sql(&["ops", "team"], &schema);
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

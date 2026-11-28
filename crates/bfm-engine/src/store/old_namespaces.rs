use crate::core::namespaces::{NAMESPACE, encode_namespace};
use serde_json::Value;

use crate::store::port::StoreError;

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
    use super::*;
    use crate::store::ingest_queue::IngestQueueStore;
    use crate::store::port::{StateStore, StorageLike};
    use crate::store::vectors::Owner;

    const AT: &str = "2026-03-01T00:00:00.000Z";
    const LEFT: &str = "select (select count(*) from memories where namespace <> 'default') \
        + (select count(*) from graph_nodes where namespace <> 'default') \
        + (select count(*) from vectors where namespace not in ('default', 'sources:default', 'janitor-entities:default')) \
        + (select count(*) from ingest_queue where namespace <> 'default') \
        + (select count(*) from documents where key like '%team/%' or key like '%ops/%') \
        + (select count(*) from stream_entries where key like '%team/%' or key like '%ops/%')";

    async fn seed(client: &tokio_postgres::Client) {
        let fm = format!(
            r#"{{"id":"mem-1","type":"fact","created":"{AT}","updated":"{AT}","source":"test","namespace":"team"}}"#
        );
        let run = |sql: String| async move {
            client
                .batch_execute(&sql)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
        };
        run(format!(
            "insert into memories(id, namespace, frontmatter, content) values ('mem-1', 'team', '{fm}', 'kept'); \
             insert into graph_nodes(id, namespace, indexable, importance, confidence) values ('mem-1', 'team', true, 0.4, 0.6); \
             create table vector_schema_version (singleton boolean primary key default true check (singleton), version integer not null, mode text not null, revision bigint not null default 0); \
             insert into vector_schema_version(version, mode) values (1, 'portable'); \
             create table vector_spaces (space_id text primary key, model text not null, dimensions integer not null, revision text); \
             insert into vector_spaces values ('s', 'm', 1, null); \
             create table vectors (namespace text not null, space_id text not null references vector_spaces, hash text not null, memory_id text not null, embedding real[] not null, primary key (namespace, space_id, hash)); \
             insert into vectors values ('team', 's', 'h', 'mem-1', '{{1}}'), ('sources:team', 's', 'h', 'turn-1', '{{1}}')"
        ))
        .await;
        for (key, body) in [
            ("team/aliases.jsonl", "{\"alias\":\"a\"}\n"),
            ("team/source-turns.jsonl", "{\"turn\":1}\n"),
            ("stats/team/ingest.json", "{}"),
            ("state/janitor-entities/team/catalog.json", "{}"),
            ("state/costs/started-at", "kept"),
            ("ops/documents.json", "{}"),
        ] {
            run(format!(
                "insert into documents(key, body) values ('{key}', convert_to('{body}', 'UTF8'))"
            ))
            .await;
        }
        run(
            "insert into stream_entries(key, body) values ('team/ingest-log.jsonl', convert_to('{\"namespace\":\"team\",\"id\":1}' || chr(10), 'UTF8'))"
                .to_owned(),
        )
        .await;
        for ns in ["team", "ops"] {
            run(format!(
                "insert into ingest_queue(namespace, source, kind, at, payload, created_ms, updated_ms) values ('{ns}', 'observe', 'turn', '{AT}', '{{}}', 0, 0)"
            ))
            .await;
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
        assert_eq!(
            state.read("default/aliases.jsonl").await.ok().flatten(),
            None
        );
        for (key, body) in [
            ("default/aliases.jsonl.imported", "{\"alias\":\"a\"}\n"),
            ("default/source-turns.jsonl", "{\"turn\":1}\n"),
            ("stats/default/ingest.json", "{}"),
            ("state/janitor-entities/default/catalog.json", "{}"),
            ("state/costs/started-at", "kept"),
            (
                "default/ingest-log.jsonl",
                "{\"namespace\":\"default\",\"id\":1}\n",
            ),
            ("default/documents.json", "{}"),
        ] {
            assert_eq!(
                state.read(key).await.ok().flatten().as_deref(),
                Some(body),
                "{key}"
            );
        }
        assert_eq!(state.stats().await.map(|s| s.queued).ok(), Some(2));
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
        let Some(url) = crate::core::compat::env_var("BFM_TEST_DATABASE_URL") else {
            eprintln!("PostgreSQL namespace test skipped: BFM_TEST_DATABASE_URL is unset");
            return;
        };
        let schema = format!("test_old_ns_{}", uuid::Uuid::new_v4().simple());
        let open = || {
            crate::store::postgres::open_postgres_storage_backed(
                crate::store::postgres::PostgresOptions {
                    url: url.clone(),
                    schema: Some(schema.clone()),
                    cache: None,
                    pool_max: None,
                },
                &crate::store::tests_support::Taken,
            )
        };
        let (client, driver) = crate::store::tests_support::v6(&url, &schema).await;
        seed(&client).await;

        let sql = rename_sql(&["ops", "team"], &schema);
        let msg = open()
            .await
            .err()
            .unwrap_or_else(|| panic!("a store under team must be refused"))
            .to_string();
        assert!(
            msg.contains("under the namespaces \"ops\", \"team\""),
            "{msg}"
        );
        assert!(msg.ends_with(&sql), "{msg}");
        let version: i32 = client
            .query_one("select version from schema_version", &[])
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .get(0);
        assert_eq!(version, 6, "a refused store is left as it was");

        client
            .batch_execute(&sql)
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
        renamed(&store.storage(), &store.state()).await;
        let vectors = crate::store::postgres_vectors::ensure_vector_schema(&store)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        for (owner, id) in [(Owner::Node, "mem-1"), (Owner::Turn, "turn-1")] {
            let held = vectors
                .lookup(owner, "s", &[id.to_owned()])
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(held.len(), 1, "{id} keeps its vector under {owner:?}");
        }
        store.close().await.unwrap_or_else(|e| panic!("{e}"));
        crate::store::tests_support::drop_schema(&url, &schema).await;
    }
}

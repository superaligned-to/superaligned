use std::collections::BTreeMap;

use super::*;
use crate::port::StorageLike;
use crate::postgres::{PostgresOptions, open_postgres_storage};
use memory_core::temporal::parse_instant;

const CREATED: [&str; 16] = [
    "ABSENT",
    r#""2026-02-30T00:00:00.000Z""#,
    r#""2026-04-31T00:00:00.000Z""#,
    r#""2026-05-01T24:00:00.000Z""#,
    r#""2028-02-29T00:00:00.000Z""#,
    r#""2026-01-01T00:00:00.000Z""#,
    r#""2026-05-31T23:59:59.999Z""#,
    r#""2026-06-01T00:00:00.000Z""#,
    r#""2026-06-01T00:00:00.001Z""#,
    r#""2027-01-01T00:00:00.000Z""#,
    r#""2026-03-01""#,
    r#""2026-03-01T00:00:00Z""#,
    r#""2026-06-01T02:00:00.000+02:00""#,
    r#"" 2026-03-01T00:00:00.000Z""#,
    r#""nope""#,
    "12345",
];

const SHAPES: [&str; 16] = [
    "{}",
    r#"{"status":"active"}"#,
    r#"{"status":null}"#,
    r#"{"status":"proposed"}"#,
    r#"{"status":"archived"}"#,
    r#"{"status":"forgotten"}"#,
    r#"{"status":"superseded","supersededAt":"2026-04-01T00:00:00.000Z"}"#,
    r#"{"status":"superseded","supersededAt":"2026-07-01T00:00:00.000Z"}"#,
    r#"{"status":"superseded"}"#,
    r#"{"valid_at":"2026-07-01T00:00:00.000Z"}"#,
    r#"{"valid_at":"  "}"#,
    r#"{"valid_at":"\t"}"#,
    r#"{"invalid_at":"2026-05-01T00:00:00.000Z"}"#,
    r#"{"invalid_at":"2026-08-01T00:00:00.000Z"}"#,
    r#"{"invalid_at":"garbage"}"#,
    r#"{"valid_at":5}"#,
];

const ENTITIES: [Option<&str>; 5] = [
    Some(r#""acme""#),
    Some(r#""Acme ""#),
    Some(r#""""#),
    Some("7"),
    None,
];

fn text(file: &MemoryFile, key: &str) -> String {
    file.frontmatter
        .get(key)
        .and_then(JsonValue::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn key_of(file: &MemoryFile) -> String {
    format!("{}:{}", text(file, "created"), text(file, "id"))
}

#[tokio::test]
async fn sql_pages_and_tallies_match_the_rust_current_rule() {
    let Ok(url) = std::env::var("MEMORY_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL listing test skipped: MEMORY_TEST_DATABASE_URL is unset");
        return;
    };
    let schema = format!("test_listing_{}", uuid::Uuid::new_v4().simple());
    let store = open_postgres_storage(PostgresOptions {
        url,
        schema: Some(schema.clone()),
        cache: None,
    })
    .await
    .unwrap_or_else(|err| panic!("{err}"));
    let storage = store.storage();
    let both = vec!["team".to_owned(), "private:me".to_owned()];
    {
        let conn = store
            .backend()
            .work_client()
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        let mut i = 0usize;
        for created in CREATED {
            for shape in SHAPES {
                let id = format!("mem-{i:03}");
                let ns = &both[usize::from(i.is_multiple_of(3))];
                let mut fm: serde_json::Value =
                    serde_json::from_str(shape).unwrap_or_else(|err| panic!("{err}"));
                fm["id"] = serde_json::json!(id);
                fm["namespace"] = serde_json::json!(ns);
                if created != "ABSENT" {
                    fm["created"] =
                        serde_json::from_str(created).unwrap_or_else(|err| panic!("{err}"));
                }
                if let Some(e) = ENTITIES[i % ENTITIES.len()] {
                    fm["entityRef"] = serde_json::from_str(e).unwrap_or_else(|err| panic!("{err}"));
                }
                let fm = fm.to_string();
                conn.client()
                    .execute(
                        "insert into memories(id, namespace, frontmatter, content) values ($1, $2, $3::text::jsonb, $4)",
                        &[&id, ns, &fm, &format!("body {i}")],
                    )
                    .await
                    .unwrap_or_else(|err| panic!("{err}"));
                i += 1;
            }
        }
    }

    let now_ms = parse_instant("2026-06-01T00:00:00.000Z").unwrap_or(f64::NAN);
    let mut current: Vec<(String, MemoryFile)> = Vec::new();
    for ns in &both {
        for f in storage
            .read_all_memories(Some(ns))
            .await
            .unwrap_or_else(|err| panic!("{err}"))
        {
            if is_current(&f.frontmatter, now_ms) {
                current.push((ns.clone(), f));
            }
        }
    }
    assert!(
        current.len() > 20 && current.len() < 150,
        "{}",
        current.len()
    );

    for entity in [None, Some("acme")] {
        let mut want: Vec<String> = current
            .iter()
            .filter(|(_, f)| entity.is_none_or(|e| text(f, "entityRef") == e))
            .map(|(_, f)| key_of(f))
            .collect();
        want.sort_by(|a, b| b.cmp(a));
        let mut got: Vec<String> = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let page = storage
                .list_current(ListQuery {
                    namespaces: &both,
                    scope: &both,
                    entity_ref: entity,
                    after: after.as_deref(),
                    limit: 7,
                    now_ms,
                })
                .await
                .unwrap_or_else(|err| panic!("{err}"))
                .unwrap_or_else(|| panic!("postgres answers list pages"));
            assert_eq!(page.matched, want.len(), "{entity:?}");
            let mut counts: BTreeMap<String, usize> = BTreeMap::new();
            for (ns, _) in &current {
                *counts.entry(ns.clone()).or_default() += 1;
            }
            assert_eq!(page.counts.into_iter().collect::<BTreeMap<_, _>>(), counts);
            got.extend(page.items.iter().map(|(_, f)| key_of(f)));
            if !page.has_more {
                break;
            }
            after = got.last().cloned();
        }
        assert_eq!(got, want, "{entity:?}");
    }

    for ns in &both {
        let mut want: BTreeMap<String, usize> = BTreeMap::new();
        for (_, f) in current.iter().filter(|(n, _)| n == ns) {
            if let Some(e) = f.frontmatter.get("entityRef").and_then(JsonValue::as_str) {
                *want.entry(e.to_owned()).or_default() += 1;
            }
        }
        let got: BTreeMap<String, usize> = storage
            .entity_counts(ns, now_ms)
            .await
            .unwrap_or_else(|err| panic!("{err}"))
            .unwrap_or_default()
            .into_iter()
            .collect();
        assert_eq!(got, want, "{ns}");
    }

    let conn = store
        .backend()
        .work_client()
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    let mut valid = 0i64;
    for _ in 0..100 {
        valid = conn
            .client()
            .query_one(
                "select count(*) from pg_index i join pg_class r on r.oid = i.indexrelid \
                 join pg_namespace n on n.oid = r.relnamespace where n.nspname = $1 and i.indisvalid \
                 and r.relname = any($2)",
                &[&schema, &indexes().map(|(name, _)| name).to_vec()],
            )
            .await
            .unwrap_or_else(|err| panic!("{err}"))
            .get(0);
        if valid == 4 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(valid, 4, "lazy list indexes");
    conn.client()
        .batch_execute(&format!("drop schema {schema} cascade"))
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    drop(conn);
    store.close().await.unwrap_or_else(|err| panic!("{err}"));
}

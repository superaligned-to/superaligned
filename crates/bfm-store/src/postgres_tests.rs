use super::*;

#[test]
fn uri_encoding_matches_the_node_vectors() {
    // Recorded from Node's `encodeURIComponent` (the locator format).
    for (id, encoded) in [
        ("mem-1", "mem-1"),
        ("a b", "a%20b"),
        ("ü", "%C3%BC"),
        ("日本語", "%E6%97%A5%E6%9C%AC%E8%AA%9E"),
        ("a/b?c=d&e", "a%2Fb%3Fc%3Dd%26e"),
        ("100%", "100%25"),
        ("quote'and(paren)*!~.-_", "quote'and(paren)*!~.-_"),
        ("tab\tnewline\n", "tab%09newline%0A"),
        ("emoji 🚀", "emoji%20%F0%9F%9A%80"),
        ("colon:colon", "colon%3Acolon"),
    ] {
        assert_eq!(encode_uri_component(id), encoded, "{id:?}");
        assert_eq!(
            decode_uri_component(encoded).unwrap_or_else(|error| panic!("{error}")),
            id,
            "{encoded}"
        );
    }
}

#[test]
fn uri_decoding_refuses_the_urierror_cases() {
    for broken in ["%", "%2", "%zz", "%FF", "%C3%28"] {
        assert!(
            decode_uri_component(broken).is_err(),
            "{broken} must be refused"
        );
        let error = decode_uri_component(broken)
            .err()
            .unwrap_or_else(|| panic!("{broken} must be refused"));
        assert_eq!(error.to_string(), "Invalid PostgreSQL memory locator");
    }
}

#[test]
fn sslmode_follows_the_node_default_and_rejects_unknown_values() {
    // postgres.js configures `ssl: false` unless the URL declares sslmode.
    assert_eq!(ssl_mode_for(None).ok(), Some((SslMode::Disable, false)));
    assert_eq!(
        ssl_mode_for(Some("disable")).ok(),
        Some((SslMode::Disable, false))
    );
    assert_eq!(
        ssl_mode_for(Some("allow")).ok(),
        Some((SslMode::Prefer, false))
    );
    assert_eq!(
        ssl_mode_for(Some("prefer")).ok(),
        Some((SslMode::Prefer, false))
    );
    assert_eq!(
        ssl_mode_for(Some("require")).ok(),
        Some((SslMode::Require, false))
    );
    assert_eq!(
        ssl_mode_for(Some("verify-full")).ok(),
        Some((SslMode::Require, true))
    );
    assert!(ssl_mode_for(Some("wobbly")).is_err());
}

#[test]
fn sslmode_is_split_out_of_both_dsn_forms() {
    let (cleaned, mode) = take_param(
        "postgres://u:p@h:5432/db?sslmode=require&application_name=x",
        "sslmode",
    );
    assert_eq!(cleaned, "postgres://u:p@h:5432/db?application_name=x");
    assert_eq!(mode.as_deref(), Some("require"));

    let (cleaned, mode) = take_param(
        "postgres://u:p@h:5432/db?application_name=x&sslmode=prefer",
        "sslmode",
    );
    assert_eq!(cleaned, "postgres://u:p@h:5432/db?application_name=x");
    assert_eq!(mode.as_deref(), Some("prefer"));

    let (cleaned, mode) = take_param("postgres://u:p@h:5432/db", "sslmode");
    assert_eq!(cleaned, "postgres://u:p@h:5432/db");
    assert_eq!(mode, None);

    let (cleaned, mode) = take_param("sslmode=require host=box user=otto", "sslmode");
    assert_eq!(cleaned, "host=box user=otto");
    assert_eq!(mode.as_deref(), Some("require"));
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/postgres/fixtures/tls")
        .join(name)
}

fn handshake(verified: bool, root: Option<&str>) -> Result<(), rustls::Error> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(fixture("server.pem"))
        .unwrap_or_else(|e| panic!("{e}"))
        .collect::<Result<_, _>>()
        .unwrap_or_else(|e| panic!("{e}"));
    let key = rustls::pki_types::PrivateKeyDer::from_pem_file(fixture("server.key"))
        .unwrap_or_else(|e| panic!("{e}"));
    let scfg = rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .and_then(|b| b.with_no_client_auth().with_single_cert(certs, key))
        .unwrap_or_else(|e| panic!("{e}"));
    let path = root.map(fixture);
    let ccfg = tls_config(verified, path.as_deref()).unwrap_or_else(|e| panic!("{e}"));
    let name =
        rustls::pki_types::ServerName::try_from("localhost").unwrap_or_else(|e| panic!("{e}"));
    let mut c =
        rustls::ClientConnection::new(Arc::new(ccfg), name).unwrap_or_else(|e| panic!("{e}"));
    let mut s = rustls::ServerConnection::new(Arc::new(scfg)).unwrap_or_else(|e| panic!("{e}"));
    let mut buf = Vec::new();
    for _ in 0..16 {
        if !c.is_handshaking() && !s.is_handshaking() {
            return Ok(());
        }
        buf.clear();
        while c.wants_write() {
            c.write_tls(&mut buf).unwrap_or_else(|e| panic!("{e}"));
        }
        let mut rd = buf.as_slice();
        while !rd.is_empty() {
            s.read_tls(&mut rd).unwrap_or_else(|e| panic!("{e}"));
            s.process_new_packets()?;
        }
        buf.clear();
        while s.wants_write() {
            s.write_tls(&mut buf).unwrap_or_else(|e| panic!("{e}"));
        }
        let mut rd = buf.as_slice();
        while !rd.is_empty() {
            c.read_tls(&mut rd).unwrap_or_else(|e| panic!("{e}"));
            c.process_new_packets()?;
        }
    }
    Err(rustls::Error::General(
        "handshake did not finish".to_owned(),
    ))
}

#[test]
fn verify_full_accepts_the_declared_root() {
    assert!(handshake(true, Some("ca.pem")).is_ok());
}

#[test]
fn verify_full_rejects_an_unknown_issuer() {
    let err = handshake(true, Some("other-ca.pem")).err();
    assert!(
        matches!(
            err,
            Some(rustls::Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer
            ))
        ),
        "{err:?}"
    );
}

#[test]
fn verify_full_without_a_root_rejects_the_test_ca() {
    assert!(handshake(true, None).is_err());
}

#[test]
fn require_ignores_sslrootcert() {
    assert!(handshake(false, Some("other-ca.pem")).is_ok());
}

#[test]
fn an_unusable_sslrootcert_is_refused() {
    let missing = Path::new("/nonexistent/ca.pem");
    let err = tls_config(true, Some(missing)).err().map(|e| e.to_string());
    assert!(
        err.as_deref()
            .is_some_and(|m| m.starts_with("could not load sslrootcert /nonexistent/ca.pem: ")),
        "{err:?}"
    );
    let empty = std::env::temp_dir().join(format!("bfm-empty-{}.pem", std::process::id()));
    std::fs::write(&empty, "not a pem\n").unwrap_or_else(|e| panic!("{e}"));
    let err = tls_config(true, Some(&empty)).err().map(|e| e.to_string());
    let _ = std::fs::remove_file(&empty);
    assert!(
        err.as_deref()
            .is_some_and(|m| m.starts_with("could not load sslrootcert ")),
        "{err:?}"
    );
}

#[test]
fn sslrootcert_is_split_out_of_both_dsn_forms() {
    let (cleaned, root) = take_param(
        "postgres://u:p@h/db?sslrootcert=%2Fetc%2Fca.pem&sslmode=verify-full",
        "sslrootcert",
    );
    assert_eq!(cleaned, "postgres://u:p@h/db?sslmode=verify-full");
    assert_eq!(root.as_deref(), Some("%2Fetc%2Fca.pem"));
    let (cleaned, _) = take_param(&cleaned, "sslmode");
    assert_eq!(cleaned, "postgres://u:p@h/db");
    assert!(cleaned.parse::<Config>().is_ok());

    let (cleaned, root) = take_param("host=box sslrootcert=/etc/ca.pem user=otto", "sslrootcert");
    assert_eq!(cleaned, "host=box user=otto");
    assert_eq!(root.as_deref(), Some("/etc/ca.pem"));
    assert!(cleaned.parse::<Config>().is_ok());
}

#[test]
fn a_cached_entry_must_belong_to_this_record() {
    let locator = "postgres:identity:one";
    let good = format!(
        r#"{{"locator":"{locator}","frontmatter":{{"id":"one","namespace":"default"}},"content":"body"}}"#
    );
    let parsed = parse_cached_file(&good, locator, "one").unwrap_or_else(|| panic!("valid"));
    assert_eq!(parsed.content, "body");
    assert_eq!(parsed.frontmatter.id(), Some("one"));

    let wrong_locator = good.replace("identity", "other");
    assert!(parse_cached_file(&wrong_locator, locator, "one").is_none());
    assert!(parse_cached_file(&good, locator, "two").is_none());
    let missing_frontmatter = r#"{"locator":"postgres:identity:one","content":"body"}"#;
    assert!(parse_cached_file(missing_frontmatter, locator, "one").is_none());
    let frontmatter_not_an_object =
        r#"{"locator":"postgres:identity:one","frontmatter":"x","content":"body"}"#;
    assert!(parse_cached_file(frontmatter_not_an_object, locator, "one").is_none());
    assert!(parse_cached_file("not json", locator, "one").is_none());
}

#[test]
fn a_closed_store_reports_the_database_error_class() {
    let error = closed_error();
    assert_eq!(error.to_string(), "Database storage operation failed");
    assert!(error.is_persistence());
}

#[tokio::test]
async fn same_key_waiters_never_starve_the_lock_holder_of_connections() {
    let Some(url) = bfm_core::compat::env_var("BFM_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL lock queue test skipped: BFM_TEST_DATABASE_URL is unset");
        return;
    };
    let schema = format!("test_turns_{}", uuid::Uuid::new_v4().simple());
    let store = Arc::new(
        open_postgres_storage(PostgresOptions {
            url: url.clone(),
            schema: Some(schema.clone()),
            cache: None,
            pool_max: None,
        })
        .await
        .unwrap_or_else(|err| panic!("{err}")),
    );
    let (entered, held) = tokio::sync::oneshot::channel::<()>();
    let holder = {
        let store = Arc::clone(&store);
        tokio::spawn(async move {
            store
                .state()
                .with_lock("state/pending/k.json", || async move {
                    let _ = entered.send(());
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    detached(async {
                        store
                            .backend()
                            .work_client()
                            .await
                            .unwrap_or_else(|err| panic!("{err}"))
                            .client()
                            .query_one("select 1", &[])
                            .await
                            .unwrap_or_else(|err| panic!("{err}"));
                    })
                    .await;
                })
                .await;
        })
    };
    held.await.unwrap_or_else(|err| panic!("{err}"));
    let waiters: Vec<_> = (0..MAX_CONNECTIONS + 4)
        .map(|_| {
            let store = Arc::clone(&store);
            tokio::spawn(async move {
                store
                    .state()
                    .with_lock("state/pending/k.json", || async {})
                    .await;
            })
        })
        .collect();
    tokio::time::timeout(Duration::from_secs(20), async {
        holder.await.unwrap_or_else(|err| panic!("{err}"));
        for w in waiters {
            w.await.unwrap_or_else(|err| panic!("{err}"));
        }
    })
    .await
    .unwrap_or_else(|_| panic!("same-key waiters starved the holder"));
    store.close().await.unwrap_or_else(|err| panic!("{err}"));
    crate::tests_support::drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn an_exhausted_pool_fails_locked_work_without_running_it() {
    let Some(url) = bfm_core::compat::env_var("BFM_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL pool exhaustion test skipped: BFM_TEST_DATABASE_URL is unset");
        return;
    };
    let schema = format!("test_busy_{}", uuid::Uuid::new_v4().simple());
    let store = open_postgres_storage(PostgresOptions {
        url: url.clone(),
        schema: Some(schema.clone()),
        cache: None,
        pool_max: None,
    })
    .await
    .unwrap_or_else(|err| panic!("{err}"));
    let mut held = Vec::new();
    for _ in 0..MAX_CONNECTIONS {
        held.push(
            detached(store.backend().work_client())
                .await
                .unwrap_or_else(|err| panic!("{err}")),
        );
    }
    let ran = std::sync::atomic::AtomicBool::new(false);
    let out: Result<(), StoreError> = store
        .state()
        .with_lock("settings/main", || async {
            ran.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        })
        .await;
    let err = out
        .err()
        .unwrap_or_else(|| panic!("an exhausted pool must fail the work"));
    assert!(err.is_busy(), "{err}");
    assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
    drop(held);
    let again: Result<u8, StoreError> = store
        .state()
        .with_lock("settings/main", || async { Ok(1) })
        .await;
    assert_eq!(again.ok(), Some(1));
    store.close().await.unwrap_or_else(|err| panic!("{err}"));
    crate::tests_support::drop_schema(&url, &schema).await;
}

async fn pg_test_store(url: &str, schema: &str) -> PostgresStore {
    open_postgres_storage(PostgresOptions {
        url: url.to_owned(),
        schema: Some(schema.to_owned()),
        cache: None,
        pool_max: None,
    })
    .await
    .unwrap_or_else(|err| panic!("{err}"))
}

#[tokio::test]
async fn earlier_state_names_are_renamed_once_and_a_clash_is_left_alone() {
    let Some(url) = bfm_core::compat::env_var("BFM_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL rename test skipped: BFM_TEST_DATABASE_URL is unset");
        return;
    };
    let schema = format!("test_rename_{}", uuid::Uuid::new_v4().simple());
    let store = pg_test_store(&url, &schema).await;
    let state = store.state();
    for (k, body) in [
        ("team/ingest-journal.jsonl", "{\"a\":1}\n"),
        ("team/ingest-journal.jsonl", "{\"a\":2}\n"),
        ("ops/ingest-journal.jsonl", "old\n"),
        ("ops/ingest-log.jsonl", "new\n"),
        ("kit/ingest-queue.jsonl", "{\"q\":1}\n"),
    ] {
        state
            .append(k, body)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    state
        .write("team/recall-journal-dropped.json", "{\"dropped\":1}\n")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    store.close().await.unwrap_or_else(|e| panic!("{e}"));

    let config: tokio_postgres::Config = url.parse().unwrap_or_else(|e| panic!("{e}"));
    let (client, connection) = config
        .connect(tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let driver = tokio::spawn(connection);
    client
        .execute(
            &format!("delete from {schema}.documents where key = $1"),
            &[&crate::renames::MARKER],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let state = pg_test_store(&url, &schema).await.state();
    let read = |k: &'static str| {
        let state = state.clone();
        async move { state.read(k).await.ok().flatten() }
    };
    assert_eq!(
        read("team/ingest-log.jsonl").await.as_deref(),
        Some("{\"a\":1}\n{\"a\":2}\n")
    );
    assert_eq!(read("team/ingest-journal.jsonl").await, None);
    assert_eq!(
        read("kit/ingest-log.jsonl").await.as_deref(),
        Some("{\"q\":1}\n")
    );
    assert_eq!(read("kit/ingest-queue.jsonl").await, None);
    assert_eq!(
        read("team/recall-log-dropped.json").await.as_deref(),
        Some("{\"dropped\":1}\n")
    );
    assert_eq!(
        read("ops/ingest-journal.jsonl").await.as_deref(),
        Some("old\n")
    );
    assert_eq!(read("ops/ingest-log.jsonl").await.as_deref(), Some("new\n"));
    assert!(read(crate::renames::MARKER).await.is_some());
    let listed = state.list("").await.unwrap_or_else(|e| panic!("{e}"));
    assert!(!listed.iter().any(|k| crate::renames::is_marker(k)));

    let again = pg_test_store(&url, &schema).await.state();
    assert_eq!(
        again
            .read("team/ingest-log.jsonl")
            .await
            .ok()
            .flatten()
            .as_deref(),
        Some("{\"a\":1}\n{\"a\":2}\n")
    );
    drop(client);
    let _ = driver.await;
    crate::tests_support::drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn seek_and_tail_reads_match_a_full_scan() {
    let Some(url) = bfm_core::compat::env_var("BFM_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL seek test skipped: BFM_TEST_DATABASE_URL is unset");
        return;
    };
    #[derive(serde::Deserialize)]
    struct Stamped {
        at: f64,
    }
    let schema = format!("test_seek_{}", uuid::Uuid::new_v4().simple());
    let store = pg_test_store(&url, &schema).await;
    let state = store.state();
    let key = "team/stamped.jsonl";
    let head: String = (0..10).map(|n| format!("{{\"at\":{n}}}\n")).collect();
    state
        .write(key, &head)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    for n in 10..3000 {
        state
            .append(
                key,
                &format!("{{\"at\":{n},\"pad\":\"{}\"}}\n", "x".repeat(40)),
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    let full = state
        .read(key)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_default();

    let (lo, hi) = state
        .stream_bounds(key)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("bounds"));
    assert_eq!(lo, 0);
    assert_eq!(hi, 2990);
    let page = state
        .stream_seek(key, 0, 5)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(page.first().map(|p| p.0), Some(0));
    assert!(page[0].1.starts_with("{\"at\":0}"));
    assert_eq!(page.len(), 5);
    assert!(
        state
            .stream_bounds("team/missing.jsonl")
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .is_none()
    );

    for want in [1usize, 100, 4_000, 60_000, 10_000_000] {
        let tail = state
            .read_tail(key, want)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("tail"));
        assert!(full.ends_with(&tail.text), "tail {want} is a suffix");
        assert_eq!(tail.from_start, tail.text == full, "tail {want}");
        assert_eq!(tail.text.len(), want.min(full.len()), "tail {want} length");
    }

    let dir = crate::tests_support::temp_dir("memory-pg-since-");
    let binding = crate::registry::bind_state_store(
        dir.path(),
        crate::registry::AnyStateStore::Postgres(state.clone()),
        None,
    );
    let target = dir.path().join(key);
    for bound in [0.0, 5.0, 10.0, 1234.0, 2999.0, 3000.0, 9999.0] {
        let got = crate::ledger::read_jsonl_since::<Stamped>(&target, bound, |e| Some(e.at))
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("seek"))
            .into_iter()
            .map(|e| e.at as u64)
            .collect::<Vec<_>>();
        let want = full
            .lines()
            .filter_map(|l| serde_json::from_str::<Stamped>(l).ok())
            .filter(|e| e.at >= bound)
            .map(|e| e.at as u64)
            .collect::<Vec<_>>();
        assert_eq!(got, want, "since {bound}");
    }
    drop(binding);
    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    crate::tests_support::drop_schema(&url, &schema).await;
}

fn url_in(base: &str, db: &str) -> String {
    let (head, _) = base.rsplit_once('/').unwrap_or((base, ""));
    format!("{head}/{db}")
}

#[tokio::test]
async fn the_default_schema_is_bfm_unless_only_an_old_store_exists_and_both_are_refused() {
    let Some(base) = bfm_core::compat::env_var("BFM_TEST_DATABASE_URL") else {
        eprintln!("default schema test skipped: BFM_TEST_DATABASE_URL is unset");
        return;
    };
    let db = format!("bfm_default_{}", uuid::Uuid::new_v4().simple());
    rename::execute(&base, &format!("create database {db}"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let url = url_in(&base, &db);
    let open = |schema: Option<&str>| {
        open_postgres_storage(PostgresOptions {
            url: url.clone(),
            schema: schema.map(str::to_owned),
            cache: None,
            pool_max: None,
        })
    };
    let fresh = open(None).await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(fresh.backend().schema(), "bfm");
    fresh.close().await.unwrap_or_else(|e| panic!("{e}"));
    rename::execute(&url, "alter schema bfm rename to memory")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let old = open(None).await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(old.backend().schema(), "memory");
    old.close().await.unwrap_or_else(|e| panic!("{e}"));
    let found = rename::inspect(&url)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(found.old_store && !found.new_exists);
    rename::execute(&url, "create schema bfm")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let both = open(None).await.err().map(|e| e.to_string());
    assert!(
        both.is_some_and(|m| m.contains("both exist")),
        "both schemas must be refused"
    );
    let refused = rename::rename_schema(&url).await;
    assert!(refused.is_err());
    rename::execute(&base, &format!("drop database {db} with (force)"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
}

#[tokio::test]
async fn schema_version_reports_current_stale_and_closed() {
    let Some(url) = bfm_core::compat::env_var("BFM_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL schema_version test skipped: BFM_TEST_DATABASE_URL is unset");
        return;
    };
    let schema = format!("test_schema_version_{}", uuid::Uuid::new_v4().simple());
    let store = open_postgres_storage(PostgresOptions {
        url: url.clone(),
        schema: Some(schema.clone()),
        cache: None,
        pool_max: None,
    })
    .await
    .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(
        store.storage().schema_version().await.ok(),
        Some(Some((6, 6)))
    );
    store
        .backend()
        .work_client()
        .await
        .unwrap_or_else(|err| panic!("{err}"))
        .client()
        .execute("update schema_version set version = 5 where singleton", &[])
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(
        store.storage().schema_version().await.ok(),
        Some(Some((5, 6)))
    );
    store.close().await.unwrap_or_else(|err| panic!("{err}"));
    assert!(store.storage().schema_version().await.is_err());
    crate::tests_support::drop_schema(&url, &schema).await;
}

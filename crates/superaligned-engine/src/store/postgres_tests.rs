use super::*;

#[test]
fn uri_encoding_matches_the_node_vectors() {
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
        .join("src/store/postgres/fixtures/tls")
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
    let empty = std::env::temp_dir().join(format!("superaligned-empty-{}.pem", std::process::id()));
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
fn a_closed_store_reports_the_database_error_class() {
    let error = closed_error();
    assert_eq!(error.to_string(), "Database storage operation failed");
    assert!(error.is_persistence());
}

#[tokio::test]
async fn same_key_waiters_never_starve_the_lock_holder_of_connections() {
    let Some(url) = crate::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL lock queue test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset");
        return;
    };
    let schema = format!("test_turns_{}", uuid::Uuid::new_v4().simple());
    let store = Arc::new(
        open_postgres_storage(PostgresOptions {
            url: url.clone(),
            schema: Some(schema.clone()),
            pool_max: None,
        })
        .await
        .unwrap_or_else(|err| panic!("{err}")),
    );
    let (entered, held) = tokio::sync::oneshot::channel::<()>();
    let holder = {
        let store = Arc::clone(&store);
        tokio::spawn(async move {
            let st = store.storage();
            let _ = st
                .with_lock(
                    "k",
                    Box::pin(async {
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
                        Ok(())
                    }),
                )
                .await;
        })
    };
    held.await.unwrap_or_else(|err| panic!("{err}"));
    let waiters: Vec<_> = (0..MAX_CONNECTIONS + 4)
        .map(|_| {
            let store = Arc::clone(&store);
            tokio::spawn(async move {
                let st = store.storage();
                let _ = st.with_lock("k", Box::pin(async { Ok(()) })).await;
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
    crate::store::tests_support::drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn an_exhausted_pool_fails_locked_work_without_running_it() {
    let Some(url) = crate::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL") else {
        eprintln!(
            "PostgreSQL pool exhaustion test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset"
        );
        return;
    };
    let schema = format!("test_busy_{}", uuid::Uuid::new_v4().simple());
    let store = open_postgres_storage(PostgresOptions {
        url: url.clone(),
        schema: Some(schema.clone()),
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
    let st = store.storage();
    let out: Result<(), StoreError> = st
        .with_lock(
            "settings/main",
            Box::pin(async {
                ran.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }),
        )
        .await;
    let err = out
        .err()
        .unwrap_or_else(|| panic!("an exhausted pool must fail the work"));
    assert!(err.is_busy(), "{err}");
    assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
    drop(held);
    let again: Result<u8, StoreError> = st
        .with_lock("settings/main", Box::pin(async { Ok(1) }))
        .await;
    assert_eq!(again.ok(), Some(1));
    store.close().await.unwrap_or_else(|err| panic!("{err}"));
    crate::store::tests_support::drop_schema(&url, &schema).await;
}

async fn pg_test_store(url: &str, schema: &str) -> PostgresStore {
    open_postgres_storage(PostgresOptions {
        url: url.to_owned(),
        schema: Some(schema.to_owned()),
        pool_max: None,
    })
    .await
    .unwrap_or_else(|err| panic!("{err}"))
}

#[tokio::test]
async fn an_idempotency_body_is_kept_per_fingerprint_and_replaced() {
    let Some(url) = crate::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL idempotency test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset");
        return;
    };
    let schema = format!("test_idem_{}", uuid::Uuid::new_v4().simple());
    let store = pg_test_store(&url, &schema).await;
    let st = store.storage();
    let fp = "team\u{0}batch\u{0}k1";
    assert_eq!(st.idem_get(fp).await.ok(), Some(None));
    st.idem_put(fp, "{\"a\":1}")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    st.idem_put(fp, "{\"a\":2}")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        st.idem_get(fp).await.ok(),
        Some(Some("{\"a\":2}".to_owned()))
    );
    assert_eq!(st.idem_get("team\u{0}batch\u{0}k2").await.ok(), Some(None));
    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    crate::store::tests_support::drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn idempotency_rows_past_retention_are_pruned() {
    let Some(url) = crate::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL idempotency test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset");
        return;
    };
    let schema = format!("test_idem_{}", uuid::Uuid::new_v4().simple());
    let store = pg_test_store(&url, &schema).await;
    let st = store.storage();
    let old = "team\u{0}batch\u{0}old";
    let new = "team\u{0}batch\u{0}new";
    st.idem_put(old, "{}")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    store
        .backend()
        .work_client()
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .client()
        .execute(
            "update idempotency set created_at = now() - interval '31 days'",
            &[],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    st.idem_put(new, "{}")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let pruned = store
        .backend()
        .idem_prune(crate::store::idempotency::IDEMPOTENCY_RETENTION_DAYS)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(pruned, 1);
    assert_eq!(st.idem_get(old).await.ok(), Some(None));
    assert_eq!(st.idem_get(new).await.ok(), Some(Some("{}".to_owned())));
    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    crate::store::tests_support::drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn schema_version_reports_current_stale_and_closed() {
    let Some(url) = crate::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL") else {
        eprintln!(
            "PostgreSQL schema_version test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset"
        );
        return;
    };
    let schema = format!("test_schema_version_{}", uuid::Uuid::new_v4().simple());
    let store = open_postgres_storage(PostgresOptions {
        url: url.clone(),
        schema: Some(schema.clone()),
        pool_max: None,
    })
    .await
    .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(
        store.storage().schema_version().await.ok(),
        Some(Some((
            i64::from(crate::store::schema::CURRENT_VERSION),
            i64::from(crate::store::schema::CURRENT_VERSION)
        )))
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
        Some(Some((5, i64::from(crate::store::schema::CURRENT_VERSION))))
    );
    store.close().await.unwrap_or_else(|err| panic!("{err}"));
    assert!(store.storage().schema_version().await.is_err());
    crate::store::tests_support::drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn a_refused_connection_names_the_io_cause() {
    let port = std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .unwrap_or_else(|err| panic!("{err}"));
    let err = tokio_postgres::connect(
        &format!("postgres://u:s3cret@127.0.0.1:{port}/db"),
        tokio_postgres::NoTls,
    )
    .await
    .err()
    .unwrap_or_else(|| panic!("nothing listens on {port}"));
    let text = store_error(err).to_string();
    assert!(text.starts_with("error connecting to server: "), "{text}");
    assert!(text.to_lowercase().contains("refused"), "{text}");
    assert!(!text.contains("s3cret"), "{text}");
}

#[tokio::test]
async fn a_server_error_names_the_message_and_sqlstate() {
    let Some(url) = crate::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL") else {
        eprintln!(
            "PostgreSQL error formatting test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset"
        );
        return;
    };
    let (client, driver) = crate::store::tests_support::connect(&url).await;
    let err = client
        .batch_execute(
            "do $$ begin raise exception 'shm gone' using errcode = '58P01', detail = 'segment missing', hint = 'restart postgres'; end $$",
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("the block must raise"));
    let text = store_error(err).to_string();
    assert_eq!(
        text,
        "db error: ERROR: shm gone (SQLSTATE 58P01); DETAIL: segment missing; HINT: restart postgres"
    );
    drop(client);
    let _ = driver.await;
}

#[tokio::test]
async fn a_denied_extension_names_the_permission_and_hint() {
    let Some(url) = crate::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL") else {
        eprintln!(
            "PostgreSQL denied extension test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset"
        );
        return;
    };
    let (client, driver) = crate::store::tests_support::connect(&url).await;
    let role = format!("test_role_{}", uuid::Uuid::new_v4().simple());
    let err = client
        .batch_execute(&format!(
            "begin; create role {role} nosuperuser; set local role {role}; create extension postgres_fdw"
        ))
        .await
        .err()
        .unwrap_or_else(|| panic!("a non-superuser must not create postgres_fdw"));
    let text = describe_error(&err);
    client
        .batch_execute("rollback")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        text,
        "db error: ERROR: permission denied to create extension \"postgres_fdw\" (SQLSTATE 42501); HINT: Must be superuser to create this extension."
    );
    drop(client);
    let _ = driver.await;
}

#[tokio::test]
async fn reading_the_schema_version_never_creates_the_schema() {
    let Some(url) = crate::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL") else {
        eprintln!(
            "PostgreSQL schema version test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset"
        );
        return;
    };
    let schema = format!("test_ver_{}", uuid::Uuid::new_v4().simple());
    let sep = if url.contains('?') { '&' } else { '?' };
    let dsn = format!("{url}{sep}schema={schema}");
    let read = || async {
        read_schema_version(&dsn)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    };
    assert_eq!(read().await, (schema.clone(), None));
    assert_eq!(read().await, (schema.clone(), None));
    let store = pg_test_store(&url, &schema).await;
    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        read().await,
        (schema.clone(), Some(schema::CURRENT_VERSION))
    );
    crate::store::tests_support::drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn schema_v16_migrates_to_v17_with_usage_counters() {
    let Some(url) = crate::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL") else {
        eprintln!(
            "PostgreSQL v16->v17 migration test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset"
        );
        return;
    };
    let schema = format!("test_mig16_{}", uuid::Uuid::new_v4().simple());
    let (client, driver) = crate::store::tests_support::connect(&url).await;
    client
        .batch_execute(&format!(
            "drop schema if exists \"{schema}\" cascade; create schema \"{schema}\"; set search_path to \"{schema}\";"
        ))
        .await
        .unwrap_or_else(|e| panic!("create schema: {e}"));
    client
        .batch_execute(schema::CREATE_SCHEMA_VERSION_TABLE)
        .await
        .unwrap_or_else(|e| panic!("schema_version: {e}"));
    for stmt in &schema::BASELINE_STATEMENTS[..38] {
        client
            .batch_execute(stmt)
            .await
            .unwrap_or_else(|e| panic!("v16 stmt: {e}"));
    }
    let ident = "00000000-0000-4000-8000-000000000016";
    client
        .execute(
            "insert into schema_version(singleton, version, identity) values (true, 16, $1::text::uuid)",
            &[&ident],
        )
        .await
        .unwrap_or_else(|e| panic!("seed v16: {e}"));
    client
        .batch_execute(
            "insert into node_ids(id) values ('mem-v16'); \
             insert into nodes(id, revision_from, type, properties, content) \
             values ('mem-v16', 1, 'fact', '{\"namespace\":\"default\",\"workspace\":\"alpha\"}'::jsonb, 'legacy v16 memory'); \
             insert into node_counters(node_id, access_count) values ('mem-v16', 2);",
        )
        .await
        .unwrap_or_else(|e| panic!("seed v16 row: {e}"));
    drop(client);
    let _ = driver.await;

    let store = pg_test_store(&url, &schema).await;
    let st = store.storage();
    assert_eq!(
        st.schema_version().await.ok(),
        Some(Some((
            i64::from(schema::CURRENT_VERSION),
            i64::from(schema::CURRENT_VERSION),
        )))
    );

    let before = st
        .get_memory_by_id("mem-v16", None)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("mem-v16 missing"));
    assert_eq!(
        before.frontmatter.get("accessCount"),
        Some(&serde_json::json!(2))
    );
    assert_eq!(before.frontmatter.get("usage"), None);

    st.bump_usage(
        &["mem-v16".to_owned()],
        crate::store::port::UsageField::Delivered,
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    for _ in 0..3 {
        st.bump_usage(
            &["mem-v16".to_owned()],
            crate::store::port::UsageField::Judged,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        st.bump_usage(
            &["mem-v16".to_owned()],
            crate::store::port::UsageField::Misleading,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    }

    let after = st
        .get_memory_by_id("mem-v16", None)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("mem-v16 missing"));
    assert_eq!(
        after.frontmatter.get("usage"),
        Some(&serde_json::json!({
            "delivered": 1,
            "judged": 3,
            "used": 0,
            "misleading": 3
        }))
    );

    let candidates = st
        .retraction_candidates(3, Some("alpha"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].id, "mem-v16");
    assert_eq!(candidates[0].content_preview, "legacy v16 memory");
    assert_eq!(candidates[0].delivered, 1);
    assert_eq!(candidates[0].judged, 3);
    assert_eq!(candidates[0].used, 0);
    assert_eq!(candidates[0].misleading, 3);

    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    crate::store::tests_support::drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn a_graph_without_a_valid_index_gets_it_after_it_opens() {
    let Some(url) = crate::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL") else {
        eprintln!("index test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset");
        return;
    };
    let schema = format!("test_entity_idx_{}", uuid::Uuid::new_v4().simple());
    let (client, driver) = crate::store::tests_support::connect(&url).await;
    let client = super::client::Client::new(client, None);
    let set_path = format!("set search_path to \"{schema}\"");
    let store = pg_test_store(&url, &schema).await;
    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    client
        .batch_execute(&set_path)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(schema::missing_indexes(&client).await.ok(), Some(vec![]));

    for (damage, missing) in [
        ("drop index nodes_entity_key", vec!["nodes_entity_key"]),
        (
            "update pg_index set indisvalid = false where indexrelid = to_regclass('nodes_entity_key')",
            vec!["nodes_entity_key"],
        ),
        (
            "drop index nodes_revision_from, nodes_revision_to",
            vec!["nodes_revision_from", "nodes_revision_to"],
        ),
    ] {
        client
            .batch_execute(damage)
            .await
            .unwrap_or_else(|e| panic!("{damage}: {e}"));
        let mut found = schema::missing_indexes(&client).await.unwrap_or_default();
        found.sort();
        assert_eq!(found, missing);
        let store = pg_test_store(&url, &schema).await;
        let mut built = false;
        for _ in 0..100 {
            built = schema::missing_indexes(&client).await.ok() == Some(vec![]);
            if built {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(built, "{damage}");
        store.close().await.unwrap_or_else(|e| panic!("{e}"));
    }

    client
        .batch_execute("set enable_seqscan = off")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let steps = client
        .query(
            "explain select id from nodes where content is not null and revision_to is null \
             and lower(btrim(properties->>'entityRef')) = lower(btrim('service:api'))",
            &[],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        steps
            .iter()
            .any(|row| row.get::<_, String>(0).contains("nodes_entity_key"))
    );
    drop(client);
    let _ = driver.await;
    crate::store::tests_support::drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn a_large_untidy_graph_is_tidied_after_it_opens() {
    let Some(url) = crate::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL") else {
        eprintln!("tidy test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset");
        return;
    };
    let schema = format!("test_tidy_{}", uuid::Uuid::new_v4().simple());
    let (client, driver) = crate::store::tests_support::connect(&url).await;
    let client = super::client::Client::new(client, None);
    let store = pg_test_store(&url, &schema).await;
    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    client
        .batch_execute(&format!(
            "set search_path to {schema}; \
             alter table nodes set (autovacuum_enabled = off); \
             insert into node_ids select 'n' || i from generate_series(1, 8000) i; \
             insert into nodes(id, revision_from, type, content) \
             select 'n' || i, 1, 'fact', repeat('x', 200) from generate_series(1, 8000) i"
        ))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        schema::untidy_tables(&client).await.ok(),
        Some(vec!["nodes".to_owned()])
    );

    let mut tidy = false;
    for _ in 0..20 {
        let store = pg_test_store(&url, &schema).await;
        for _ in 0..10 {
            tidy = schema::untidy_tables(&client).await.ok() == Some(vec![]);
            if tidy {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        store.close().await.unwrap_or_else(|e| panic!("{e}"));
        if tidy {
            break;
        }
    }
    assert!(tidy);
    let steps = client
        .query(
            "explain select id from nodes where revision_to is null order by id collate \"C\" limit 1 offset 7000",
            &[],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(steps.iter().any(|row| {
        row.get::<_, String>(0)
            .contains("Index Only Scan using nodes_id_order")
    }));

    drop(client);
    let _ = driver.await;
    crate::store::tests_support::drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn a_missing_index_is_built_once_another_session_lets_go_of_the_lock() {
    let Some(url) = crate::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL") else {
        eprintln!("index lock test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset");
        return;
    };
    let schema = format!("test_idx_lock_{}", uuid::Uuid::new_v4().simple());
    let (client, driver) = crate::store::tests_support::connect(&url).await;
    let client = super::client::Client::new(client, None);
    let store = pg_test_store(&url, &schema).await;
    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    client
        .batch_execute(&format!(
            "set search_path to {schema}; drop index nodes_revision_from; \
             select pg_advisory_lock(hashtextextended('memory:indexes:{schema}', 0))"
        ))
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let store = pg_test_store(&url, &schema).await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(
        schema::missing_indexes(&client).await.ok(),
        Some(vec!["nodes_revision_from".to_owned()])
    );
    client
        .batch_execute("select pg_advisory_unlock_all()")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let mut built = false;
    for _ in 0..100 {
        built = schema::missing_indexes(&client).await.ok() == Some(vec![]);
        if built {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(built);

    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    drop(client);
    let _ = driver.await;
    crate::store::tests_support::drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn a_graph_of_an_earlier_release_gets_the_embedding_revision_when_it_opens() {
    let Some(url) = crate::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL") else {
        eprintln!("embedding revision test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset");
        return;
    };
    let schema = format!("test_emb_rev_{}", uuid::Uuid::new_v4().simple());
    let (client, driver) = crate::store::tests_support::connect(&url).await;
    let store = pg_test_store(&url, &schema).await;
    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    client
        .batch_execute(&format!(
            "set search_path to {schema}; drop trigger embeddings_written on memory_embeddings; \
             drop trigger embeddings_deleted on memory_embeddings; \
             drop function raise_embedding_revision; drop table embedding_revision; \
             insert into node_ids(id) values ('mem-old');"
        ))
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    for opened in 0..2 {
        let store = pg_test_store(&url, &schema).await;
        let stamp = store.storage().embedding_stamp().await;
        assert_eq!(stamp.ok().flatten().map(|s| s.vectors), Some(opened));
        client
            .batch_execute(
                "insert into memory_embeddings(node_id, content_hash, model_id, dims, vec) \
                 values ('mem-old', 'h', 'm', 1, '\\x0000') on conflict (node_id) do update set vec = excluded.vec",
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let stamp = store.storage().embedding_stamp().await;
        assert_eq!(stamp.ok().flatten().map(|s| s.vectors), Some(opened + 1));
        assert_eq!(
            store.storage().schema_version().await.ok(),
            Some(Some((17, 17))),
            "an earlier release must still open the graph"
        );
        store.close().await.unwrap_or_else(|e| panic!("{e}"));
    }
    drop(client);
    let _ = driver.await;
    crate::store::tests_support::drop_schema(&url, &schema).await;
}

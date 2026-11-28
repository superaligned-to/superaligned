use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn erased_content_is_absent_at_every_revision_and_tombstone_recorded() {
    let (live, dir) = start_with_env(token_auth_config(), Env::new()).await;
    let port = live.port();

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "alpha", "ontology": "none"})),
        Some(ADMIN_TOK),
    )
    .await;
    assert_eq!(st, 201, "{v}");

    // Revision 1: create target node + survivor node.
    let (st, m1, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/mutate",
        Some(&json!({
            "operations": [
                {"op": "add_node", "type": "note", "properties": {"body": "ERASE_TARGET_V1"}},
                {"op": "add_node", "type": "note", "properties": {"body": "SURVIVOR_KEEP"}}
            ]
        })),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{m1}");
    let target_id = m1["results"][0]["id"].as_str().unwrap_or("").to_owned();
    let keep_id = m1["results"][1]["id"].as_str().unwrap_or("").to_owned();

    // Revision 2 & 3: update target node twice so multiple historical versions exist.
    for ver in ["ERASE_TARGET_V2", "ERASE_TARGET_V3"] {
        let (st, m, _) = req(
            port,
            "POST",
            "/v1/graphs/alpha/mutate",
            Some(&json!({
                "operations": [
                    {"op": "set_node", "id": target_id, "type": "note", "properties": {"body": ver}}
                ]
            })),
            Some(ALPHA_TOK),
        )
        .await;
        assert_eq!(st, 200, "{m}");
    }

    // Attach a vector to the target node.
    let (st, pv, _) = req(
        port,
        "PUT",
        &format!("/v1/graphs/alpha/nodes/{target_id}/vectors"),
        Some(&json!({
            "space": {"id": "erase_3d", "model": "test-embed", "dimensions": 3, "revision": "1"},
            "vector": [1.0, 0.0, 0.0]
        })),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{pv}");

    // Erase the node.
    let (st, er, _) = req(
        port,
        "DELETE",
        &format!("/v1/graphs/alpha/nodes/{target_id}"),
        None,
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{er}");
    assert_eq!(er["erased"], true);

    let (st, meta, _) = req(port, "GET", "/v1/graphs/alpha", None, Some(ALPHA_TOK)).await;
    assert_eq!(st, 200, "{meta}");
    let erased_rev = meta["revision"].as_i64().unwrap_or(0);
    assert!(
        erased_rev >= 4,
        "expected erased_rev >= 4, got {erased_rev}"
    );

    // Check every revision 0..=erased_rev: erased node and content must be absent everywhere.
    for rev in 0..=erased_rev {
        let (st, _, _) = req(
            port,
            "GET",
            &format!("/v1/graphs/alpha/nodes/{target_id}?revision={rev}"),
            None,
            Some(ALPHA_TOK),
        )
        .await;
        assert_eq!(st, 404, "erased node reappeared at revision {rev}");

        let (st, list, _) = req(
            port,
            "GET",
            &format!("/v1/graphs/alpha/nodes?revision={rev}"),
            None,
            Some(ALPHA_TOK),
        )
        .await;
        assert_eq!(st, 200, "list at rev {rev}: {list}");
        assert!(
            !list.to_string().contains(&target_id),
            "list leaked target_id at rev {rev}"
        );
        assert!(
            !list.to_string().contains("ERASE_TARGET"),
            "list leaked content at rev {rev}"
        );

        let (st, q, _) = req(
            port,
            "POST",
            "/v1/graphs/alpha/query",
            Some(&json!({"revision": rev, "limit": 50})),
            Some(ALPHA_TOK),
        )
        .await;
        assert_eq!(st, 200, "query at rev {rev}: {q}");
        assert!(
            !node_ids(&q).contains(&target_id),
            "query leaked target_id at rev {rev}"
        );

        let (st, lex, _) = req(
            port,
            "POST",
            "/v1/graphs/alpha/search/lexical",
            Some(&json!({"text": "ERASE_TARGET", "revision": rev, "limit": 20})),
            Some(ALPHA_TOK),
        )
        .await;
        assert_eq!(st, 200, "lexical at rev {rev}: {lex}");
        assert!(
            hit_ids(&lex).is_empty(),
            "lexical leaked erased content at rev {rev}: {lex}"
        );
    }

    // Vector search must also return 0 hits for the erased node.
    let (st, vs, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/vectors/search",
        Some(&json!({"space": "erase_3d", "vector": [1.0, 0.0, 0.0], "limit": 10})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{vs}");
    assert!(
        !hit_ids(&vs).contains(&target_id),
        "vector search leaked erased node: {vs}"
    );

    // Survivor node is untouched.
    let (st, keep, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/alpha/nodes/{keep_id}"),
        None,
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{keep}");
    assert_eq!(keep["properties"]["body"], "SURVIVOR_KEEP");

    // Tombstone is recorded in `node_tombstones`.
    let graphs = Graphs::new(dir.store().clone());
    let alpha_store = graphs
        .open_graph("alpha")
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("alpha graph store missing"));
    let tomb = alpha_store
        .storage()
        .tombstone(&target_id)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let tomb_rev = tomb.unwrap_or_else(|| panic!("tombstone must be recorded for erased node"));
    assert!(
        tomb_rev >= 1 && tomb_rev <= erased_rev,
        "tombstone revision {tomb_rev} out of expected range 1..={erased_rev}"
    );

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn credential_in_direct_write_refused_and_never_sent_to_embedding_endpoint() {
    // Mock OpenAI-compatible embedding server that counts every incoming HTTP request.
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let provider_port = listener
        .local_addr()
        .unwrap_or_else(|e| panic!("{e}"))
        .port();
    let embed_calls = Arc::new(AtomicUsize::new(0));
    let provider = {
        let embed_calls = Arc::clone(&embed_calls);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let embed_calls = Arc::clone(&embed_calls);
                tokio::spawn(async move {
                    let body = read_http_body(&mut sock).await;
                    embed_calls.fetch_add(1, Ordering::SeqCst);
                    let req_val: Value =
                        serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
                    let count = req_val["input"].as_array().map_or(1, Vec::len);
                    let data: Vec<Value> = (0..count)
                        .map(|i| json!({"index": i, "embedding": [1.0, 0.0, 0.0]}))
                        .collect();
                    let resp_body = json!({
                        "data": data,
                        "usage": {"prompt_tokens": 1, "total_tokens": 1}
                    })
                    .to_string();
                    let http = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = sock.write_all(http.as_bytes()).await;
                });
            }
        })
    };

    let mut cfg = token_auth_config();
    cfg["embedding_driver"] = json!("openai-compatible");
    cfg["embedding_base_url"] = json!(format!("http://127.0.0.1:{provider_port}/v1"));
    cfg["embedding_api_key"] = json!("test-only");
    cfg["embedding_model"] = json!("m-embed");
    cfg["embedding_dimensions"] = json!(3);
    cfg["embedding_timeout_ms"] = json!(5000);

    let (live, _dir) = start_with_env(cfg, Env::new()).await;
    let port = live.port();

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "alpha", "ontology": "none"})),
        Some(ADMIN_TOK),
    )
    .await;
    assert_eq!(st, 201, "{v}");

    let openai_key = "sk-proj-1234567890abcdefghijklmnop";
    let github_pat = "ghp_1234567890abcdefghijklmnopqrstuvwxyz";
    let aws_key = "AKIAIOSFODNN7EXAMPLE";

    // 1. Credential in POST /v1/graphs/alpha/mutate (write op) -> refused.
    let (st, resp, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/mutate",
        Some(&json!({
            "operations": [
                {"op": "write", "category": "fact", "content": format!("prod key is {openai_key}")}
            ]
        })),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(
        st, 400,
        "mutate write with credential must be refused: {resp}"
    );

    // 2. Credential in POST /v1/graphs/alpha/mutate (add_node op properties) -> refused.
    let (st, resp, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/mutate",
        Some(&json!({
            "operations": [
                {"op": "add_node", "type": "note", "properties": {"secret": format!("token {github_pat}")}}
            ]
        })),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(
        st, 400,
        "mutate add_node with credential must be refused: {resp}"
    );

    // 3. Credential in POST /v1/graphs/default/mutate write -> refused.
    let (st, resp, _) = req(
        port,
        "POST",
        "/v1/graphs/default/mutate",
        Some(&json!({
            "operations": [{
                "op": "write",
                "category": "fact",
                "content": format!("aws access key {aws_key} for staging")
            }]
        })),
        Some(ADMIN_TOK),
    )
    .await;
    assert_eq!(
        st, 400,
        "POST /v1/graphs/default/mutate write with credential must be refused: {resp}"
    );

    // Mock embedding endpoint must have received ZERO requests for all refused writes.
    assert_eq!(
        embed_calls.load(Ordering::SeqCst),
        0,
        "credential must never be sent to the embedding endpoint"
    );

    // Sanity check: a clean write succeeds and a clean text vector search reaches the mock embedder.
    let (st, ok_resp, _) = req(
        port,
        "POST",
        "/v1/graphs/default/mutate",
        Some(&json!({
            "operations": [{
                "op": "write",
                "category": "fact",
                "content": "clean deployment note without any secrets"
            }]
        })),
        Some(ADMIN_TOK),
    )
    .await;
    assert!(
        st == 200 || st == 201,
        "clean write must succeed: {st} {ok_resp}"
    );
    let (st, vs_resp, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/vectors/search",
        Some(&json!({"text": "clean deployment note", "limit": 5})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "clean vector search must succeed: {vs_resp}");
    assert!(
        embed_calls.load(Ordering::SeqCst) >= 1,
        "mock embedding server must be reachable on clean requests"
    );

    live.stop().await;
    provider.abort();
}

// --- Criterion 5: v6 migrated store passes recall equality on the default profile ---

const V6_AT: &str = "2026-06-15T03:00:00.000Z";
const V6_MODEL: &str = "text-embedding-3-small";
const V6_DIMS: i32 = 1536;
const V6_NOW_MS: f64 = 1_781_492_400_000.0;

async fn create_v6_store(
    url: &str,
    schema: &str,
) -> (Vec<MemoryFile>, String, Vec<(String, Vec<f32>)>) {
    let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let handle = tokio::spawn(async move {
        let _ = conn.await;
    });
    client
        .batch_execute(&format!(
            "create schema {schema}; set search_path to {schema}, public"
        ))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    client
        .batch_execute(CREATE_SCHEMA_VERSION_TABLE)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    for stmt in VERSION_1_STATEMENTS {
        client
            .batch_execute(stmt)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    let identity = "00000000-0000-4000-8000-000000003497";
    client
        .execute(INSERT_SCHEMA_VERSION, &[&identity])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    for stmt in VERSION_2_STATEMENTS
        .iter()
        .chain(&VERSION_3_STATEMENTS)
        .chain(&VERSION_4_STATEMENTS)
        .chain(&VERSION_5_STATEMENTS)
        .chain(&VERSION_6_STATEMENTS)
    {
        client
            .batch_execute(stmt)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }

    let raw_memories = vec![
        (
            "mem-1",
            json!({
                "id": "mem-1",
                "namespace": "default",
                "category": "fact",
                "source": "test",
                "entityRef": "helios corp",
                "threadId": "thread-1",
                "created": V6_AT,
                "updated": V6_AT,
                "status": "active",
                "confidence": 0.9,
                "accessCount": 4,
                "lastAccessed": V6_AT,
                "recurrence": {"count": 2, "firstSeen": V6_AT, "lastSeen": V6_AT},
                "supersededBy": "mem-2"
            }),
            "Helios Corp ran PostgreSQL 15 before the cluster upgrade.",
        ),
        (
            "mem-2",
            json!({
                "id": "mem-2",
                "namespace": "default",
                "category": "fact",
                "source": "test",
                "entityRef": "Helios",
                "threadId": "thread-1",
                "created": V6_AT,
                "updated": V6_AT,
                "status": "active",
                "confidence": 0.95,
                "accessCount": 7,
                "lastAccessed": V6_AT,
                "recurrence": {"count": 3, "firstSeen": V6_AT, "lastSeen": V6_AT}
            }),
            "Helios upgraded its primary database to PostgreSQL 17.",
        ),
        (
            "mem-3",
            json!({
                "id": "mem-3",
                "namespace": "default",
                "category": "decision",
                "source": "test",
                "entityRef": "Orion Gateway",
                "threadId": "thread-1",
                "created": V6_AT,
                "updated": V6_AT,
                "status": "active",
                "confidence": 0.85,
                "accessCount": 1,
                "lastAccessed": V6_AT,
                "recurrence": {"count": 1, "firstSeen": V6_AT, "lastSeen": V6_AT}
            }),
            "Orion Gateway connects to Helios over mutual TLS.",
        ),
    ];

    let mut files = Vec::new();
    let mut vecs = Vec::new();
    for (id, fm, content) in &raw_memories {
        client
            .execute(
                "insert into memories(id, namespace, frontmatter, content) values ($1, 'default', $2::text::jsonb, $3)",
                &[id, &fm.to_string(), content],
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let entries = fm.as_object().cloned().unwrap_or_default();
        files.push(MemoryFile {
            locator: format!("postgres:{identity}:{id}"),
            frontmatter: MemoryFrontmatter::from_entries(entries),
            content: (*content).to_owned(),
        });
        let v: Vec<f32> = hash_vector(content, V6_DIMS as usize)
            .into_iter()
            .map(|x| x as f32)
            .collect();
        vecs.push(((*id).to_owned(), v));
    }

    let alias_log = concat!(
        r#"{"from":"helios corp","to":"Helios","verdict":"same","at":"2026-06-15T03:00:00.000Z","reason":"alias"}"#,
        "\n"
    );
    client
        .execute(
            "insert into stream_entries(key, body) values ('default/aliases.jsonl', convert_to($1, 'UTF8'))",
            &[&alias_log],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let has_vector = client
        .batch_execute("create extension if not exists vector schema public")
        .await
        .is_ok();
    let (mode, col_ty, cast) = if has_vector {
        ("native", "public.vector", "$4::real[]::public.vector")
    } else {
        ("portable", "real[]", "$4::real[]")
    };
    client
        .batch_execute(&format!(
            "create table if not exists vector_schema_version (singleton boolean primary key default true check (singleton), version integer not null, mode text not null, revision bigint not null default 0); \
             create table if not exists vector_spaces (space_id text primary key, model text not null, dimensions integer not null, revision text); \
             create table if not exists vectors (namespace text not null, space_id text not null references vector_spaces, hash text not null, memory_id text not null, embedding {col_ty} not null, primary key (namespace, space_id, hash)); \
             insert into vector_schema_version(singleton, version, mode) values (true, 1, '{mode}')"
        ))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let space_id = bfm_engine::service::embeddings::make_space(V6_MODEL, f64::from(V6_DIMS), None)
        .unwrap_or_else(|e| panic!("{e}"))
        .id;
    client
        .execute(
            "insert into vector_spaces(space_id, model, dimensions, revision) values ($1, $2, $3, null)",
            &[&space_id, &V6_MODEL, &V6_DIMS],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    for (id, v) in &vecs {
        let hash = bfm_engine::core::content_hash::compute_hash(id);
        client
            .execute(
                &format!(
                    "insert into vectors(namespace, space_id, hash, memory_id, embedding) values ('default', $1, $2, $3, {cast})"
                ),
                &[&space_id, &hash, id, v],
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }

    drop(client);
    let _ = handle.await;
    (files, alias_log.to_owned(), vecs)
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let mut dot = 0.0_f64;
    let mut na = 0.0_f64;
    let mut nb = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += f64::from(x) * f64::from(y);
        na += f64::from(x) * f64::from(x);
        nb += f64::from(y) * f64::from(y);
    }
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na.sqrt() * nb.sqrt())
    }
}

async fn connect_schema(
    url: &str,
    schema: &str,
) -> (tokio_postgres::Client, tokio::task::JoinHandle<()>) {
    let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let task = tokio::spawn(async move {
        let _ = conn.await;
    });
    client
        .batch_execute(&format!("set search_path to {schema}, public"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    (client, task)
}

async fn recall_v6_baseline(
    url: &str,
    schema: &str,
    vocab: &Vocabulary,
    files: &[MemoryFile],
    alias_log: &str,
    vecs: &[(String, Vec<f32>)],
    queries: &[&str],
) -> Vec<RecallResult> {
    let aliases = build_alias_table(&parse_alias_entries(alias_log));
    let mut snap = MapSource::new();
    for f in files {
        snap.push(f.clone());
    }
    let settings = recall_settings(&RecallOverrides::default());
    let limit = cap_of(settings.limit as i64);
    let namespaces = vec![NAMESPACE.to_owned()];
    let (client, task) = connect_schema(url, schema).await;
    let mode: String = client
        .query_one(
            "select mode from vector_schema_version where singleton",
            &[],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .get(0);
    let space_id = bfm_engine::service::embeddings::make_space(V6_MODEL, f64::from(V6_DIMS), None)
        .unwrap_or_else(|e| panic!("{e}"))
        .id;
    let sw = seed_width(limit, settings.budget_tokens as i64).max(0) as usize;

    let mut out = Vec::new();
    for prompt in queries {
        let qv: Vec<f32> = hash_vector(prompt, V6_DIMS as usize)
            .into_iter()
            .map(|x| x as f32)
            .collect();
        let hits: Vec<SearchHit> = if mode == "native" {
            let rows = client
                .query(
                    "select memory_id, (1 - (embedding operator(public.<=>) $1::real[]::public.vector))::float8 from vectors where namespace = 'default' and space_id = $2 order by embedding operator(public.<=>) $1::real[]::public.vector, memory_id limit $3",
                    &[&qv, &space_id, &(sw as i64)],
                )
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            rows.iter()
                .map(|r| SearchHit {
                    id: r.get(0),
                    score: r.get(1),
                })
                .collect()
        } else {
            let mut h: Vec<SearchHit> = vecs
                .iter()
                .map(|(id, v)| SearchHit {
                    id: id.clone(),
                    score: cosine(&qv, v),
                })
                .collect();
            h.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
            h.truncate(sw);
            h
        };
        let rreq = RecallRequest {
            prompt: (*prompt).to_owned(),
            namespace: NAMESPACE.to_owned(),
            namespaces: Some(namespaces.clone()),
            as_of_ms: None,
            limit,
            budget_chars: (settings.budget_tokens * 4.0) as i64,
            budget_tokens: settings.budget_tokens as i64,
            trace: true,
            bind: false,
            count_access: None,
            include_derived: false,
            workspace: None,
        };
        let mut vec_hits = std::collections::HashMap::new();
        vec_hits.insert((*prompt).to_owned(), Ok(hits));
        let mut search = ArmedSearch::new(&snap, vec_hits);
        let mut store = GraphStore::new(&snap, Some(aliases.clone()), vocab);
        let view = store.view(&namespaces);
        let deps = RecallDeps {
            source: &snap,
            search: &mut search,
            mmr_lambda: settings.mmr_lambda,
            now_ms: V6_NOW_MS,
            graph: Some(&view),
            graph_options: Some(graph_options_of(&settings, None)),
            profile: None,
            aliases: Some(&aliases),
            entities: None,
            vocab,
        };
        out.push(recall(deps, &rreq, None).unwrap_or_else(|e| panic!("{}", e.message)));
    }
    drop(client);
    let _ = task.await;
    out
}

async fn recall_v7_migrated(
    vocab: &Vocabulary,
    data_dir: &Path,
    storage: &bfm_engine::store::postgres::PostgresStorage,
    queries: &[&str],
) -> Vec<RecallResult> {
    let emb_impl = HashEmbeddings::new(V6_MODEL, V6_DIMS as u32).unwrap_or_else(|e| panic!("{e}"));
    let emb: &dyn Embeddings = &emb_impl;
    let namespaces = vec![NAMESPACE.to_owned()];
    let snap = snapshot(storage, &namespaces)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let aliases = read_alias_table_for_namespaces(data_dir, &namespaces)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let settings = recall_settings(&RecallOverrides::default());
    let limit = cap_of(settings.limit as i64);

    let mut out = Vec::new();
    for prompt in queries {
        let vectors = arm_one(
            data_dir,
            Some(emb),
            prompt,
            seed_width(limit, settings.budget_tokens as i64),
            None,
        )
        .await;
        let rreq = RecallRequest {
            prompt: (*prompt).to_owned(),
            namespace: NAMESPACE.to_owned(),
            namespaces: Some(namespaces.clone()),
            as_of_ms: None,
            limit,
            budget_chars: (settings.budget_tokens * 4.0) as i64,
            budget_tokens: settings.budget_tokens as i64,
            trace: true,
            bind: false,
            count_access: None,
            include_derived: false,
            workspace: None,
        };
        let mut search = ArmedSearch::new(&snap, vectors);
        let mut store = GraphStore::new(&snap, Some(aliases.clone()), vocab);
        let view = store.view(&namespaces);
        let deps = RecallDeps {
            source: &snap,
            search: &mut search,
            mmr_lambda: settings.mmr_lambda,
            now_ms: V6_NOW_MS,
            graph: Some(&view),
            graph_options: Some(graph_options_of(&settings, None)),
            profile: None,
            aliases: Some(&aliases),
            entities: None,
            vocab,
        };
        out.push(recall(deps, &rreq, None).unwrap_or_else(|e| panic!("{}", e.message)));
    }
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn v6_migrated_store_passes_recall_equality_on_default_profile() {
    let base_url = database_url();
    let schema = format!(
        "test_accept_v6_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let tmp = temp_dir("accept-v6-");
    let data_dir = tmp.path().join("data");
    let backup_dir = tmp.path().join("backups");
    std::fs::create_dir_all(&data_dir).unwrap_or_else(|e| panic!("{e}"));

    let (files, alias_log, vecs) = create_v6_store(&base_url, &schema).await;
    let vocab = compile(default_profile()).unwrap_or_else(|e| panic!("{e}"));
    let queries = ["Helios PostgreSQL", "Orion Gateway TLS", "Helios"];
    let before = recall_v6_baseline(
        &base_url, &schema, &vocab, &files, &alias_log, &vecs, &queries,
    )
    .await;

    // Boot a real BFM HTTP server against the v6 schema so boot performs
    // automatic backup, SQL migration to v7, alias import, and materialization.
    let schema_url = url_in(&schema);
    let raw_cfg = json!({
        "data_dir": data_dir.to_string_lossy(),
        "backup_dir": backup_dir.to_string_lossy(),
        "storage_driver": "postgres",
        "database_url": schema_url,
        "embedding_driver": "none",
        "listen_address": "127.0.0.1"
    });
    let cfg: Config =
        parse_config(&raw_cfg, &Env::new(), "/home/test").unwrap_or_else(|e| panic!("{e:?}"));
    let live = boot(
        cfg,
        BootOpts {
            port: Some(0),
            env: Some(Env::new()),
            quiet: true,
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let port = live.port();

    // Automatic pre-migration backup must exist.
    let sink: SharedSink = Arc::new(FsSink::new(backup_dir.clone()));
    let snaps = list_snapshots(&sink)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        snaps.len(),
        1,
        "automatic v6 pre-migration backup must exist"
    );

    // HTTP recall endpoint serves the migrated default graph cleanly.
    let (st, http_recall, _) = req(
        port,
        "POST",
        "/v1/recalls",
        Some(&json!({"prompt": "Helios PostgreSQL"})),
        None,
    )
    .await;
    assert_eq!(st, 200, "migrated HTTP recall failed: {http_recall}");
    assert!(
        http_recall["context"]
            .as_str()
            .unwrap_or("")
            .contains("PostgreSQL 17"),
        "migrated HTTP recall missing expected memory: {http_recall}"
    );

    live.stop().await;

    // Verify exact recall equality on the default profile against the v6 baseline.
    let store = open_postgres_storage(PostgresOptions {
        url: base_url.clone(),
        schema: Some(schema.clone()),
        cache: None,
        pool_max: None,
    })
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let vectors = ensure_vector_schema(&store)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let _binding = bind_state_store(
        &data_dir,
        AnyStateStore::Postgres(store.state()),
        Some(AnyVectorStore::Postgres(vectors)),
    );
    let storage = store.storage();
    let after = recall_v7_migrated(&vocab, &data_dir, &storage, &queries).await;
    assert_eq!(after.len(), before.len());
    for (i, (b, a)) in before.iter().zip(after.iter()).enumerate() {
        assert_eq!(a.context, b.context, "query {i} context differs");
        assert_eq!(
            a.included_memories, b.included_memories,
            "query {i} included_memories differ"
        );
        assert_eq!(a.truncated, b.truncated, "query {i} truncated differs");
        assert_eq!(a.omitted, b.omitted, "query {i} omitted differs");
        assert_eq!(a.degraded, b.degraded, "query {i} degraded differs");
    }

    drop(_binding);
    store.close().await.unwrap_or_else(|e| panic!("{e}"));

    // Clean up test schema.
    let (client, conn) = tokio_postgres::connect(&base_url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let handle = tokio::spawn(async move {
        let _ = conn.await;
    });
    client
        .batch_execute(&format!("drop schema {schema} cascade"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    drop(client);
    let _ = handle.await;
}

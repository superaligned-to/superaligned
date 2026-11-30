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

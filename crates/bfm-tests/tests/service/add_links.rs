#![recursion_limit = "256"]

use std::sync::Arc;

use bfm_engine::core::access::{Access, GraphName, LOCAL};
use bfm_engine::core::compat::Env;
use bfm_engine::service::agent_identity::AgentIdentity;
use bfm_engine::service::config::parse_config;
use bfm_engine::service::sanitize::never_store_rule;
use bfm_engine::service::service::{
    Clock, Fault, MemoryService, ServiceCode, ServiceDeps, WriteRequest,
};
use bfm_engine::store::port::StorageLike;
use bfm_tests::recall_bench::{Bench, open_bench};
use bfm_tests::temp_dir;
use serde_json::{Value, json};

const NOW_MS: f64 = 1_790_000_000_000.0;
const NS: &str = "team";

async fn write(bench: &Bench, content: &str, links: Option<Value>) -> String {
    let mut req = WriteRequest::new(content, "decision");
    req.links = links;
    let access = bench.access();
    let graph = bench.graph();
    let permit = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));
    bench
        .svc
        .write(permit, &req)
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()))
        .id
}

async fn links_of(bench: &Bench, id: &str) -> Value {
    bench
        .storage
        .get_memory_by_id(id, None)
        .await
        .unwrap_or_else(|e| panic!("{e:?}"))
        .and_then(|f| f.frontmatter.get("links").cloned())
        .unwrap_or(Value::Null)
}

#[tokio::test]
async fn added_links_close_a_cycle_in_the_stored_graph_and_repeat_as_a_no_op() {
    let dir = temp_dir("memory-add-links-");
    let iso = bfm_engine::core::temporal::iso_instant(NOW_MS).unwrap_or_default();
    let bench = open_bench(dir.path(), NS, "hash", 8, Clock::fixed(&iso, NOW_MS))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let access = bench.access();
    let graph = bench.graph();
    let permit = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));
    let a = write(&bench, "The importer ships on Friday.", None).await;
    let fwd = json!([{"kind": "supports", "targetId": a}]);
    let b = write(&bench, "QA signed off on the importer.", Some(fwd.clone())).await;

    let back = json!([{"kind": "supports", "targetId": b}]);
    let file = bench
        .svc
        .add_links(permit, &json!(a), &back)
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
    assert_eq!(file.frontmatter.get("links"), Some(&back));
    assert_eq!(links_of(&bench, &a).await, back);
    assert_eq!(links_of(&bench, &b).await, fwd);

    let facts = bench
        .storage
        .graph_facts_by_ids(&[a.clone(), b.clone()])
        .await
        .unwrap_or_else(|e| panic!("{e:?}"))
        .unwrap_or_default();
    let targets = |id: &str| -> Vec<String> {
        facts
            .iter()
            .filter(|f| f.id == id)
            .flat_map(|f| f.links.iter().map(|(_, t)| t.clone()))
            .collect()
    };
    assert_eq!(targets(&a), vec![b.clone()]);
    assert_eq!(targets(&b), vec![a.clone()]);

    let same = bench
        .svc
        .add_links(permit, &json!(a), &back)
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
    assert_eq!(same.frontmatter, file.frontmatter);

    let unknown = json!([{"kind": "supports", "targetId": "mem-00000000deadbeef"}]);
    for (raw_id, links, want) in [
        (a.as_str(), &unknown, ServiceCode::BadRequest),
        ("mem-00000000deadbeef", &back, ServiceCode::NotFound),
    ] {
        let got = match bench.svc.add_links(permit, &json!(raw_id), links).await {
            Err(Fault::Service(e)) => Some(e.code),
            _ => None,
        };
        assert_eq!(got, Some(want), "{raw_id} {links}");
    }
    assert_eq!(links_of(&bench, &a).await, back);
}

#[tokio::test(flavor = "multi_thread")]
async fn add_links_and_update_attributes_screen_never_store_values() {
    let dir = temp_dir("add-links-ns-");
    let storage = dir.storage();
    storage
        .ensure_directories()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let cfg = parse_config(
        &json!({
            "data_dir": dir.path().display().to_string(),
            "storage_driver": "postgres",
            "database_url": dir.database_url(),
            "embedding_driver": "none",
        }),
        &Env::new(),
        "/home/test",
    )
    .unwrap_or_else(|e| panic!("{e:?}"));
    let mut deps = ServiceDeps::new(cfg, Arc::new(storage));
    deps.never_store = vec![never_store_rule("TOP_SECRET_ALPHA").unwrap_or_else(|e| panic!("{e}"))];
    deps.clock = Clock::fixed("2026-06-01T00:00:00.000Z", NOW_MS);
    let svc = MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"));
    let access = Access::full(LOCAL);
    let graph = GraphName::parse(NS).unwrap_or_else(|| panic!("graph"));
    let write_id = |content: String| {
        let svc = &svc;
        let p = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));
        async move {
            svc.write(p, &WriteRequest::new(&content, "decision"))
                .await
                .unwrap_or_else(|e| panic!("{e}"))
                .id
        }
    };
    let a = write_id("Source decision A.".to_owned()).await;
    let b = write_id("Target decision B.".to_owned()).await;

    let p = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));
    let bad_link = json!([{"kind": "relation", "targetId": b, "label": "TOP_SECRET_ALPHA"}]);
    let Err(err) = svc.add_links(p, &json!(a), &bad_link).await else {
        panic!("add_links must screen link payload");
    };
    assert!(
        matches!(err, Fault::Service(ref s) if s.code == ServiceCode::BadRequest),
        "{err}"
    );

    let p = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));
    let Err(err) = svc
        .update_attributes(p, &json!(a), &json!({"note": "TOP_SECRET_ALPHA"}), None)
        .await
    else {
        panic!("update_attributes must screen patch");
    };
    assert!(
        matches!(err, Fault::Service(ref s) if s.code == ServiceCode::BadRequest),
        "{err}"
    );

    let p = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));
    let bad_agent = AgentIdentity {
        kind: "harness".to_owned(),
        id: "cli".to_owned(),
        display_label: Some("TOP_SECRET_ALPHA".to_owned()),
    };
    let Err(err) = svc
        .update_attributes(p, &json!(a), &json!({"env": "prod"}), Some(&bad_agent))
        .await
    else {
        panic!("update_attributes must screen agent");
    };
    assert!(
        matches!(err, Fault::Service(ref s) if s.code == ServiceCode::BadRequest),
        "{err}"
    );
}

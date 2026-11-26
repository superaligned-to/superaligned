#![recursion_limit = "256"]

use bfm_service::service::{Clock, Fault, ServiceCode, WriteRequest};
use bfm_store::port::StorageLike;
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
    let iso = bfm_core::temporal::iso_instant(NOW_MS).unwrap_or_default();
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

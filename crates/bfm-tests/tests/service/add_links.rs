#![recursion_limit = "256"]

use bfm_core::access::AccessContext;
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
    bench
        .svc
        .write(&bench.access_context(), &req)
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
    let ctx = bench.access_context();
    let a = write(&bench, "The importer ships on Friday.", None).await;
    let fwd = json!([{"kind": "supports", "targetId": a}]);
    let b = write(&bench, "QA signed off on the importer.", Some(fwd.clone())).await;

    let back = json!([{"kind": "supports", "targetId": b}]);
    let file = bench
        .svc
        .add_links(&ctx, &json!(a), &back)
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
        .add_links(&ctx, &json!(a), &back)
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
    assert_eq!(same.frontmatter, file.frontmatter);

    let other = vec!["other".to_owned()];
    let both = vec![NS.to_owned(), "other".to_owned()];
    let scoped = |read_namespaces, write_namespace| AccessContext {
        read_namespaces,
        write_namespace,
        ..bench.access_context()
    };
    let unknown = json!([{"kind": "supports", "targetId": "mem-00000000deadbeef"}]);
    let more = json!([{"kind": "elaborates", "targetId": b}]);
    for (ctx, raw_id, links, want) in [
        (&ctx, a.as_str(), &unknown, ServiceCode::BadRequest),
        (&ctx, "mem-00000000deadbeef", &back, ServiceCode::NotFound),
        (
            &scoped(&other, "other"),
            a.as_str(),
            &more,
            ServiceCode::NotFound,
        ),
        (
            &scoped(&both, "other"),
            a.as_str(),
            &more,
            ServiceCode::Forbidden,
        ),
    ] {
        let got = match bench.svc.add_links(ctx, &json!(raw_id), links).await {
            Err(Fault::Service(e)) => Some(e.code),
            _ => None,
        };
        assert_eq!(got, Some(want), "{raw_id} {links}");
    }
    assert_eq!(links_of(&bench, &a).await, back);
}

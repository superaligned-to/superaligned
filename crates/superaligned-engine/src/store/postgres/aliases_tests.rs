use crate::core::entity_alias::{AliasEntry, Verdict};
use crate::core::graph::types::Node;
use serde_json::json;

use super::memory_tests::{AT, finish, ok, open, target};
use crate::store::port::StorageLike;
use crate::store::testing::alias_node;

fn decision(from: &str, to: &str, verdict: Verdict) -> AliasEntry {
    AliasEntry {
        from: from.to_owned(),
        to: to.to_owned(),
        verdict,
        at: AT.to_owned(),
        reason: (verdict == Verdict::Distinct).then(|| "alias removed; batch b1".to_owned()),
    }
}

#[tokio::test]
async fn alias_nodes_read_back_by_namespace_in_the_order_they_were_made() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    let first = decision("project:Orbit", "orbit", Verdict::Same);
    let other = decision("x", "y", Verdict::Same);
    let undone = decision("orbit", "atlas", Verdict::Distinct);
    ok(storage.add_node(alias_node("team", &first)).await);
    ok(storage.add_node(alias_node("main", &other)).await);
    ok(storage.add_node(alias_node("team", &undone)).await);
    let mut bare = alias_node("team", &first);
    bare.properties.remove("namespace");
    ok(storage.add_node(bare).await);

    assert_eq!(ok(storage.aliases("team").await), [first.clone(), undone]);
    assert_eq!(ok(storage.aliases("main").await), [other]);
    assert_eq!(ok(storage.aliases("elsewhere").await), []);
    assert_eq!(ok(storage.aliases(store.graph()).await), [first]);
    let nodes: Vec<Node> = ok(storage.nodes_at(None).await);
    assert_eq!(nodes.len(), 4);
    assert!(
        nodes
            .iter()
            .all(|n| n.kind == "alias" && n.content.is_none())
    );
    assert!(
        nodes
            .iter()
            .any(|n| n.properties.get("verdict") == Some(&json!("distinct")))
    );
    finish(&url, &schema, store).await;
}

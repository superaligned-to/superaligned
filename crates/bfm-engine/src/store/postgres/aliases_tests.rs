use crate::core::entity_alias::{AliasEntry, Verdict};
use serde_json::json;

use super::memory_tests::{AT, fields, finish, ok, open, target};
use super::{ALIAS, IMPORTED};
use crate::store::port::StateStore;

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
async fn alias_decisions_are_nodes_read_back_in_the_order_they_were_made() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let (storage, state) = (store.storage(), store.state());
    let empty = ok(storage.revision().await);
    let first = [
        decision("project:Orbit", "orbit", Verdict::Same),
        decision("orbit", "atlas", Verdict::Same),
    ];
    ok(state.add_aliases("team", &first).await);
    let merged = ok(storage.revision().await);
    assert_eq!(merged, empty + 1, "one batch is one revision");
    let other = [decision("x", "y", Verdict::Same)];
    ok(state.add_aliases("main", &other).await);
    let undone = [decision("orbit", "atlas", Verdict::Distinct)];
    ok(state.add_aliases("team", &undone).await);
    ok(state.add_aliases("team", &[]).await);
    assert_eq!(ok(storage.revision().await), empty + 3);

    let team = ok(state.aliases("team").await);
    assert_eq!(team, [&first[..], &undone[..]].concat());
    assert_eq!(ok(state.aliases("main").await), other);
    assert_eq!(ok(state.aliases("elsewhere").await), []);
    assert_eq!(
        ok(storage.aliases().await)
            .iter()
            .map(|(ns, entry)| (ns.as_str(), entry.from.as_str()))
            .collect::<Vec<_>>(),
        [
            ("team", "project:Orbit"),
            ("team", "orbit"),
            ("main", "x"),
            ("team", "orbit")
        ]
    );

    let nodes = ok(storage.nodes_at(None).await);
    assert_eq!(nodes.len(), 4);
    assert!(nodes.iter().all(|node| node.kind == ALIAS
        && node.content.is_none()
        && node.provenance == fields(json!({ "field": "aliases" }))));
    assert_eq!(ok(storage.nodes_at(Some(merged)).await).len(), 2);
    assert_eq!(ok(storage.nodes_at(Some(empty)).await), []);
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn the_alias_log_of_an_earlier_version_is_imported_once_and_kept_aside() {
    let Some((url, schema)) = target() else {
        return;
    };
    let held = [
        decision("project:orbit", "orbit", Verdict::Same),
        decision("auth", "module:auth", Verdict::Same),
    ];
    let log = format!(
        "{}not a decision\n{{\"from\":\"nul\\u0000\",\"to\":\"x\",\"verdict\":\"same\"}}\n{}",
        crate::core::entity_alias::alias_line(&held[0]),
        crate::core::entity_alias::alias_line(&held[1])
    );
    let store = open(&url, &schema).await;
    ok(store.state().append("default/aliases.jsonl", &log).await);
    assert_eq!(ok(store.state().aliases("default").await), []);
    ok(store.close().await);

    let store = open(&url, &schema).await;
    let state = store.state();
    assert_eq!(ok(state.aliases("default").await), held);
    assert_eq!(ok(state.read("default/aliases.jsonl").await), None);
    assert_eq!(
        ok(state.read(&format!("default/{IMPORTED}")).await),
        Some(log.clone())
    );
    let imported = ok(store.storage().revision().await);
    ok(store.close().await);

    let store = open(&url, &schema).await;
    assert_eq!(ok(store.state().aliases("default").await), held);
    assert_eq!(ok(store.storage().revision().await), imported);
    finish(&url, &schema, store).await;
}

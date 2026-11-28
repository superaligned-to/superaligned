use crate::core::graph::types::Node;
use serde_json::json;

use super::memory_tests::{finish, ok, open, target};
use crate::store::port::{
    CommunityMemberFilter, NewCommunityRun, StorageLike, StoredCommunityLevel,
    StoredCommunityMember,
};

#[tokio::test]
async fn community_runs_round_trip_idempotent_erase_and_cascade() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();

    // Add two canonical nodes so we can verify erase_node clears derived memberships.
    let n1 = ok(storage
        .add_node(Node {
            id: "n1".into(),
            kind: "person".into(),
            ..Node::default()
        })
        .await);
    let n2 = ok(storage
        .add_node(Node {
            id: "n2".into(),
            kind: "person".into(),
            ..Node::default()
        })
        .await);
    let rev_before = ok(storage.graph_revision().await);

    let run = NewCommunityRun {
        id: "cmr_testrun00000000000001".into(),
        run_key: "key_1".into(),
        revision: rev_before.unwrap_or(0),
        projection_name: Some("social".into()),
        projection_version: Some(1),
        parameters: json!({"resolution": 1.0, "max_iterations": 16}),
        seed: 42,
        node_count: 2,
        edge_count: 1,
        level_count: 2,
        capped: false,
        created_by: Some("ada".into()),
        levels: vec![
            StoredCommunityLevel {
                level: 0,
                community_count: 2,
                modularity: 0.0,
            },
            StoredCommunityLevel {
                level: 1,
                community_count: 1,
                modularity: 0.25,
            },
        ],
        members: vec![
            StoredCommunityMember {
                level: 0,
                node_id: n1.id.clone(),
                community_id: 0,
            },
            StoredCommunityMember {
                level: 0,
                node_id: n2.id.clone(),
                community_id: 1,
            },
            StoredCommunityMember {
                level: 1,
                node_id: n1.id.clone(),
                community_id: 0,
            },
            StoredCommunityMember {
                level: 1,
                node_id: n2.id.clone(),
                community_id: 0,
            },
        ],
    };

    let (saved, created) = ok(storage.save_community_run(&run).await);
    assert!(created);
    assert_eq!(saved.id, run.id);
    assert_eq!(saved.seed, 42);
    assert_eq!(saved.projection_name.as_deref(), Some("social"));

    // Saving the same run_key again is idempotent and does not duplicate.
    let (again, created) = ok(storage.save_community_run(&run).await);
    assert!(!created);
    assert_eq!(again.id, saved.id);

    // Nothing was written to nodes/edges or graph revision.
    assert_eq!(ok(storage.graph_revision().await), rev_before);

    // Storage usage reflects 1 run and 4 membership rows.
    let usage = ok(storage.community_storage_usage().await);
    assert_eq!(usage.runs, 1);
    assert_eq!(usage.memberships, 4);

    // Levels and filtered members query cleanly.
    let levels = ok(storage.get_community_levels(&saved.id).await);
    assert_eq!(levels.len(), 2);
    let top_members = ok(storage
        .get_community_members(
            &saved.id,
            &CommunityMemberFilter {
                level: Some(1),
                ..CommunityMemberFilter::default()
            },
        )
        .await);
    assert_eq!(top_members.len(), 2);

    // Erasing n1 removes n1 from stored community memberships across all levels.
    assert!(ok(storage.erase_node(&n1.id).await));
    let remaining = ok(storage
        .get_community_members(&saved.id, &CommunityMemberFilter::default())
        .await);
    assert_eq!(remaining.len(), 2);
    assert!(remaining.iter().all(|m| m.node_id == n2.id));

    // Deleting the run cascades levels and memberships.
    assert!(ok(storage.delete_community_run(&saved.id).await));
    assert!(!ok(storage.delete_community_run(&saved.id).await));
    assert_eq!(ok(storage.community_storage_usage().await).runs, 0);
    assert_eq!(ok(storage.community_storage_usage().await).memberships, 0);

    finish(&url, &schema, store).await;
}

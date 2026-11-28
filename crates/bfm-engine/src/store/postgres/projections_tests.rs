use serde_json::json;

use super::Graphs;
use super::memory_tests::{finish, ok, open, target};

#[tokio::test]
async fn projections_version_retire_isolate_per_graph_and_upgrade_in_place() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();

    let def1 = json!({
        "node_types": ["person"],
        "edge_types": { "knows": 2 },
        "temporal": { "kind": "any" }
    });
    let (v1, written) = ok(storage.put_projection("people", &def1, "ada").await);
    assert!(written);
    assert_eq!(v1.version, 1);
    assert!(!v1.deleted);
    assert_eq!(v1.created_by.as_deref(), Some("ada"));
    assert!(crate::core::temporal::parse_instant(&v1.created_at).is_some());

    // Identical definition (even with integer vs float JSON number) is idempotent.
    let def1_float = json!({
        "node_types": ["person"],
        "edge_types": { "knows": 2.0 },
        "temporal": { "kind": "any" }
    });
    let (again, written) = ok(storage.put_projection("people", &def1_float, "bob").await);
    assert!(!written);
    assert_eq!(again.version, 1);

    // Updating writes version 2.
    let def2 = json!({
        "node_types": ["person", "project"],
        "edge_types": { "knows": 2.0, "works_on": 1.5 },
        "temporal": { "kind": "any" }
    });
    let (v2, written) = ok(storage.put_projection("people", &def2, "ada").await);
    assert!(written);
    assert_eq!(v2.version, 2);

    assert_eq!(
        ok(storage.get_projection("people", None).await).map(|p| p.version),
        Some(2)
    );
    assert_eq!(
        ok(storage.get_projection("people", Some(1)).await).map(|p| p.version),
        Some(1)
    );
    assert_eq!(ok(storage.list_projections().await).len(), 1);

    // Per-graph isolation via Graphs catalog.
    let graphs = Graphs::new(store.clone());
    let other = ok(graphs.create_graph("other", &[]).await);
    assert!(ok(other.storage().list_projections().await).is_empty());
    let (ov1, written) = ok(other
        .storage()
        .put_projection("people", &def1, "other-actor")
        .await);
    assert!(written);
    assert_eq!(ov1.version, 1);
    assert_eq!(
        ok(storage.get_projection("people", None).await).map(|p| p.version),
        Some(2)
    );

    // Retiring hides from live list/get while keeping versioned history readable.
    assert!(ok(storage.delete_projection("people", "ada").await));
    assert!(!ok(storage.delete_projection("people", "ada").await));
    assert_eq!(ok(storage.get_projection("people", None).await), None);
    assert_eq!(
        ok(storage.get_projection("people", Some(1)).await).map(|p| p.version),
        Some(1)
    );
    assert!(ok(storage.list_projections().await).is_empty());
    let history = ok(storage.projection_history("people").await);
    assert_eq!(history.len(), 3);
    assert!(!history[0].deleted);
    assert!(!history[1].deleted);
    assert!(history[2].deleted);
    assert_eq!(history[2].version, 3);

    // Re-putting after delete creates version 4.
    let (v4, written) = ok(storage.put_projection("people", &def2, "ada").await);
    assert!(written);
    assert_eq!(v4.version, 4);
    assert!(!v4.deleted);

    // In-place upgrade: drop graph_projections on a v7 schema and reopen it.
    let (client, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let task = tokio::spawn(conn);
    client
        .batch_execute(&format!("drop table {schema}_g_other.graph_projections"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    drop(client);
    let _ = task.await;

    ok(other.close().await);
    let reopened = Graphs::new(store.clone())
        .open_graph("other")
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("other graph exists"));
    assert!(ok(reopened.storage().list_projections().await).is_empty());
    let (_, written) = ok(reopened
        .storage()
        .put_projection("after_upgrade", &def1, "ada")
        .await);
    assert!(written);

    ok(reopened.close().await);
    ok(graphs.drop_graph("other").await);
    finish(&url, &schema, store).await;
}

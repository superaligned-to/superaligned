use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigratePhase {
    Ontology,
    Entities,
    Memories,
    Links,
    Edges,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphPlanSummary {
    pub local_graph: String,
    pub cloud_graph: String,
    pub is_custom_ontology: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ontology_binding: Option<String>,
    pub exists_on_cloud: bool,
    pub local_entities: usize,
    pub already_on_cloud_entities: usize,
    pub new_entities: usize,
    pub local_memories: usize,
    pub already_on_cloud_memories: usize,
    pub new_memories: usize,
    pub local_edges: usize,
    pub already_on_cloud_edges: usize,
    pub new_edges: usize,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unknown_node_types: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unknown_edge_types: BTreeMap<String, usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphExecutionStats {
    pub entities_created: usize,
    pub entities_deduplicated: usize,
    pub memories_created: usize,
    pub memories_deduplicated: usize,
    pub links_added: usize,
    pub edges_created: usize,
    pub edges_deduplicated: usize,
    pub edges_skipped: usize,
    pub target_nodes_verified: usize,
    pub target_edges_verified: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum MigrateEvent {
    Preflight {
        stage: String,
        message: String,
    },
    Plan {
        run_id: String,
        source_url: String,
        target_url: String,
        graphs: Vec<GraphPlanSummary>,
        total_new_graphs: usize,
        total_new_entities: usize,
        total_new_memories: usize,
        total_new_edges: usize,
        total_already_synced: usize,
    },
    GraphStart {
        local_graph: String,
        cloud_graph: String,
        is_custom_ontology: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ontology_binding: Option<String>,
        graph_index: usize,
        graph_total: usize,
    },
    OntologySynced {
        local_graph: String,
        cloud_graph: String,
        imported: bool,
    },
    BatchProgress {
        local_graph: String,
        cloud_graph: String,
        phase: MigratePhase,
        processed: usize,
        total: usize,
        created: usize,
        deduplicated: usize,
    },
    GraphVerified {
        local_graph: String,
        cloud_graph: String,
        entities_synced: usize,
        memories_synced: usize,
        edges_synced: usize,
        target_nodes: usize,
        target_edges: usize,
    },
    Switched {
        mode: String,
        url: String,
        reconnected: Vec<String>,
    },
    Done {
        run_id: String,
        dry_run: bool,
        graphs_migrated: usize,
        entities_created: usize,
        entities_deduplicated: usize,
        memories_created: usize,
        memories_deduplicated: usize,
        edges_created: usize,
        edges_deduplicated: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checkpoint_path: Option<String>,
    },
    Error {
        code: String,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        resumable: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ndjson_events_roundtrip_with_snake_case_event_tag() {
        let events = vec![
            MigrateEvent::Preflight {
                stage: "source".to_owned(),
                message: "connected".to_owned(),
            },
            MigrateEvent::BatchProgress {
                local_graph: "default".to_owned(),
                cloud_graph: "default".to_owned(),
                phase: MigratePhase::Memories,
                processed: 50,
                total: 100,
                created: 45,
                deduplicated: 5,
            },
            MigrateEvent::Done {
                run_id: "mig-1".to_owned(),
                dry_run: false,
                graphs_migrated: 1,
                entities_created: 2,
                entities_deduplicated: 0,
                memories_created: 45,
                memories_deduplicated: 5,
                edges_created: 10,
                edges_deduplicated: 0,
                checkpoint_path: Some("/tmp/mig-1.json".to_owned()),
            },
        ];

        for ev in events {
            let line = serde_json::to_string(&ev).unwrap_or_else(|e| panic!("{e}"));
            assert!(!line.contains('\n'), "{line}");
            let decoded: MigrateEvent =
                serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(decoded, ev);
        }

        let tag_check = serde_json::to_value(MigrateEvent::GraphVerified {
            local_graph: "default".to_owned(),
            cloud_graph: "default".to_owned(),
            entities_synced: 1,
            memories_synced: 2,
            edges_synced: 3,
            target_nodes: 3,
            target_edges: 3,
        })
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(tag_check["event"], "graph_verified");
    }
}

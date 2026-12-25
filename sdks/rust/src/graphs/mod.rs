mod algo;
mod apply;
mod links;
mod types;

pub use algo::{
    GraphDirection, GraphSeed, GraphTraversalHit, GraphTraversalTelemetry, GraphTraverse,
    GraphTraverseResponse,
};
pub use apply::{
    ApplyBatch, ApplyBatchResponse, BatchAddEdge, BatchAddNode, BatchOp, BatchOpResult,
    BatchRetract, BatchSetEdge, BatchSetNode, BatchWrite, BatchWriteCondition, SupersessionCause,
};
pub use links::{Link, LinkKind, Source};
#[expect(deprecated, reason = "the old names stay available")]
pub use types::{
    BindGraphOntology, GraphOntologyBinding, GraphOntologyInit, GraphOntologyTarget,
    OntologyDocument, OntologyImportOutcome,
};
pub use types::{
    BindGraphSchema, CreateGraph, EdgeList, EdgeListQuery, EmitEvent, EmitEventResponse,
    GraphDeleted, GraphEdgeRecord, GraphEventRecord, GraphGc, GraphGcResponse, GraphInfo,
    GraphList, GraphNodeRecord, GraphSchemaBinding, GraphSchemaInit, GraphSchemaTarget,
    GraphSearchHit, GraphSearchResponse, GraphStats, GraphView, LexicalSearch, ListEventsQuery,
    ListEventsResponse, NodeErased, NodeList, NodeListQuery, NodeQuery, QueryOrder, SchemaDocument,
    SchemaImportOutcome, UpdateGraph,
};

use crate::client::Client;
use crate::error::Error;
use crate::ops;
use crate::recalls::{Recall, RecallResult};
use crate::transport::Call;

#[derive(Debug, Clone, Copy)]
pub struct Graphs<'a> {
    client: &'a Client,
}

impl Client {
    pub fn graphs(&self) -> Graphs<'_> {
        Graphs { client: self }
    }
}

fn push_view_query(
    query: &mut Vec<(&'static str, String)>,
    revision: Option<u64>,
    as_of: Option<&str>,
) {
    if let Some(rev) = revision {
        query.push(("revision", rev.to_string()));
    }
    if let Some(instant) = as_of {
        query.push(("as_of", instant.to_owned()));
    }
}

impl Graphs<'_> {
    pub async fn list(&self) -> Result<GraphList, Error> {
        self.client.send(Call::new(ops::GRAPHS_LIST)).await
    }

    pub async fn create(&self, req: &CreateGraph) -> Result<GraphInfo, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_CREATE).accepting(&[201]).json(req)?)
            .await
    }

    pub async fn get(&self, graph: &str) -> Result<GraphInfo, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_GET).param(graph))
            .await
    }

    pub async fn update(&self, graph: &str, req: &UpdateGraph) -> Result<GraphInfo, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_UPDATE).param(graph).json(req)?)
            .await
    }

    pub async fn delete(&self, graph: &str) -> Result<GraphDeleted, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_DELETE).param(graph))
            .await
    }

    pub async fn stats(&self, graph: &str) -> Result<GraphStats, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_STATS).param(graph))
            .await
    }

    pub async fn gc(&self, graph: &str, req: &GraphGc) -> Result<GraphGcResponse, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_GC).param(graph).json(req)?)
            .await
    }

    pub async fn list_nodes(&self, graph: &str, filter: &NodeListQuery) -> Result<NodeList, Error> {
        let mut query = Vec::new();
        if let Some(node_type) = &filter.node_type {
            query.push(("type", node_type.clone()));
        }
        push_view_query(&mut query, filter.revision, filter.as_of.as_deref());
        if let Some(limit) = filter.limit {
            query.push(("limit", limit.to_string()));
        }
        if let Some(offset) = filter.offset {
            query.push(("offset", offset.to_string()));
        }
        self.client
            .send(Call::new(ops::GRAPHS_NODES_LIST).param(graph).query(query))
            .await
    }

    pub async fn get_node(
        &self,
        graph: &str,
        id: &str,
        view: &GraphView,
    ) -> Result<GraphNodeRecord, Error> {
        let mut query = Vec::new();
        push_view_query(&mut query, view.revision, view.as_of.as_deref());
        self.client
            .send(
                Call::new(ops::GRAPHS_NODES_GET)
                    .param(graph)
                    .param(id)
                    .query(query),
            )
            .await
    }

    pub async fn erase_node(&self, graph: &str, id: &str) -> Result<NodeErased, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_NODES_ERASE).param(graph).param(id))
            .await
    }

    pub async fn list_edges(&self, graph: &str, filter: &EdgeListQuery) -> Result<EdgeList, Error> {
        let mut query = Vec::new();
        if let Some(edge_type) = &filter.edge_type {
            query.push(("type", edge_type.clone()));
        }
        if let Some(from) = &filter.from {
            query.push(("from", from.clone()));
        }
        if let Some(to) = &filter.to {
            query.push(("to", to.clone()));
        }
        push_view_query(&mut query, filter.revision, filter.as_of.as_deref());
        if let Some(limit) = filter.limit {
            query.push(("limit", limit.to_string()));
        }
        if let Some(offset) = filter.offset {
            query.push(("offset", offset.to_string()));
        }
        self.client
            .send(Call::new(ops::GRAPHS_EDGES_LIST).param(graph).query(query))
            .await
    }

    pub async fn get_edge(
        &self,
        graph: &str,
        id: &str,
        view: &GraphView,
    ) -> Result<GraphEdgeRecord, Error> {
        let mut query = Vec::new();
        push_view_query(&mut query, view.revision, view.as_of.as_deref());
        self.client
            .send(
                Call::new(ops::GRAPHS_EDGES_GET)
                    .param(graph)
                    .param(id)
                    .query(query),
            )
            .await
    }

    pub async fn apply(
        &self,
        graph: &str,
        batch: &ApplyBatch,
    ) -> Result<ApplyBatchResponse, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_APPLY).param(graph).json(batch)?)
            .await
    }

    pub async fn search_lexical(
        &self,
        graph: &str,
        req: &LexicalSearch,
    ) -> Result<GraphSearchResponse, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_SEARCH_LEXICAL)
                    .param(graph)
                    .json(req)?,
            )
            .await
    }

    pub async fn query(&self, graph: &str, req: &NodeQuery) -> Result<NodeList, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_QUERY).param(graph).json(req)?)
            .await
    }

    pub async fn export_schema(
        &self,
        graph: &str,
        revision: Option<u64>,
    ) -> Result<SchemaDocument, Error> {
        let query: Vec<(&str, String)> = revision
            .map(|rev| ("revision", rev.to_string()))
            .into_iter()
            .collect();
        self.client
            .send(
                Call::new(ops::GRAPHS_SCHEMA_EXPORT)
                    .param(graph)
                    .query(query),
            )
            .await
    }

    pub async fn bind_schema(
        &self,
        graph: &str,
        req: &BindGraphSchema,
    ) -> Result<GraphInfo, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_SCHEMA_BIND).param(graph).json(req)?)
            .await
    }

    pub async fn import_schema(
        &self,
        graph: &str,
        doc: &SchemaDocument,
    ) -> Result<SchemaImportOutcome, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_SCHEMA_IMPORT)
                    .param(graph)
                    .json(doc)?,
            )
            .await
    }

    #[deprecated(note = "use export_schema")]
    pub async fn export_ontology(
        &self,
        graph: &str,
        revision: Option<u64>,
    ) -> Result<SchemaDocument, Error> {
        self.export_schema(graph, revision).await
    }

    #[deprecated(note = "use bind_schema")]
    pub async fn bind_ontology(
        &self,
        graph: &str,
        req: &BindGraphSchema,
    ) -> Result<GraphInfo, Error> {
        self.bind_schema(graph, req).await
    }

    #[deprecated(note = "use import_schema")]
    pub async fn import_ontology(
        &self,
        graph: &str,
        doc: &SchemaDocument,
    ) -> Result<SchemaImportOutcome, Error> {
        self.import_schema(graph, doc).await
    }

    pub async fn traverse(
        &self,
        graph: &str,
        req: &GraphTraverse,
    ) -> Result<GraphTraverseResponse, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_TRAVERSE).param(graph).json(req)?)
            .await
    }

    pub async fn recall(&self, graph: &str, recall: &Recall) -> Result<RecallResult, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_RECALL).param(graph).json(recall)?)
            .await
    }

    pub async fn emit_event(
        &self,
        graph: &str,
        req: &EmitEvent,
    ) -> Result<EmitEventResponse, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_EVENTS_EMIT).param(graph).json(req)?)
            .await
    }

    pub async fn list_events(
        &self,
        graph: &str,
        filter: &ListEventsQuery,
    ) -> Result<ListEventsResponse, Error> {
        let mut query = Vec::new();
        if let Some(after) = filter.after {
            query.push(("after", after.to_string()));
        }
        if let Some(kinds) = &filter.kinds
            && !kinds.is_empty()
        {
            query.push(("kind", kinds.join(",")));
        }
        if let Some(workspace) = &filter.workspace {
            query.push(("workspace", workspace.clone()));
        }
        if let Some(target) = &filter.target {
            query.push(("target", target.clone()));
        }
        if let Some(limit) = filter.limit {
            query.push(("limit", limit.to_string()));
        }
        self.client
            .send(Call::new(ops::GRAPHS_EVENTS_LIST).param(graph).query(query))
            .await
    }
}

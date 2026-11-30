use std::collections::BTreeMap;
use std::sync::Arc;

use bfm::Client;
use bfm::graphs::{
    BatchAddEdge, BatchAddNode, BatchOp, BatchRetract, BatchSetNode, BatchWrite,
    BatchWriteCondition, LexicalSearch, MutateBatch, SupersessionCause,
};
use serde_json::{Value, json};

use crate::connectors::Unit;
use crate::llm::{ExtractionInput, Extractor};
use crate::ontology::{OntologySpec, Related};

const RELATED: u32 = 20;
const TURN: &str = "turn";

pub struct Processor {
    client: Client,
    extractor: Arc<dyn Extractor>,
    graph_instructions: BTreeMap<String, String>,
}

impl Processor {
    #[must_use]
    pub fn new(client: Client, extractor: Arc<dyn Extractor>) -> Self {
        Self {
            client,
            extractor,
            graph_instructions: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn with_graph_instructions(mut self, instructions: BTreeMap<String, String>) -> Self {
        self.graph_instructions = instructions;
        self
    }

    #[must_use]
    pub fn client(&self) -> &Client {
        &self.client
    }

    pub async fn write(&self, graph: &str, unit: &Unit) -> Result<(), String> {
        let graphs = self.client.graphs();
        let ontology_doc = graphs
            .export_ontology(graph, None)
            .await
            .map_err(|e| format!("export_ontology: {e}"))?;
        let ontology = OntologySpec::from_document(&ontology_doc);
        let related = graphs
            .search_lexical(graph, &LexicalSearch::new(&unit.content).limit(RELATED))
            .await
            .map_err(|e| format!("search_lexical: {e}"))?
            .hits
            .into_iter()
            .filter_map(|h| Related::of(&h.node))
            .collect();
        let input = ExtractionInput {
            graph: graph.to_owned(),
            source: unit.source.to_owned(),
            session_key: unit.session_key.clone(),
            role: unit.role.clone(),
            content: unit.content.clone(),
            at: unit.at.clone(),
            document_ref: unit.document_ref.clone(),
            ontology,
            instructions: self.graph_instructions.get(graph).cloned(),
            related,
        };
        let turns = unit.record_source_turn && input.ontology.declares(TURN, "source");
        let aliases = input.ontology.declares("alias", "");
        let plan = self.extractor.extract(&input).await?;
        let mut ops: Vec<BatchOp> = Vec::with_capacity(plan.mutation_count() + 1);
        if turns {
            ops.push(BatchOp::add_node(
                BatchAddNode::new(TURN)
                    .ref_id(TURN)
                    .properties(turn_props(unit)),
            ));
        }

        for node in &plan.nodes {
            let mut op = BatchAddNode::new(&node.node_type).properties(node.properties.clone());
            if let Some(ref_id) = &node.ref_id {
                op = op.ref_id(ref_id);
            }
            if let Some(valid_at) = &node.valid_at {
                op = op.valid_at(valid_at);
            } else if !unit.at.is_empty() {
                op = op.valid_at(&unit.at);
            }
            if !unit.provenance.is_empty() {
                op = op.provenance(unit.provenance.clone());
            }
            ops.push(BatchOp::add_node(op));
        }

        for upd in &plan.updates {
            let mut op =
                BatchSetNode::new(&upd.id, &upd.node_type).properties(upd.properties.clone());
            if let Some(valid_at) = &upd.valid_at {
                op = op.valid_at(valid_at);
            }
            if !unit.provenance.is_empty() {
                op = op.provenance(unit.provenance.clone());
            }
            ops.push(BatchOp::set_node(op));
        }

        for id in &plan.close_nodes {
            ops.push(BatchOp::close_node(id));
        }

        for edge in &plan.edges {
            let mut op = BatchAddEdge::new(&edge.edge_type, &edge.from, &edge.to)
                .properties(edge.properties.clone());
            if let Some(valid_at) = &edge.valid_at {
                op = op.valid_at(valid_at);
            } else if !unit.at.is_empty() {
                op = op.valid_at(&unit.at);
            }
            if !unit.provenance.is_empty() {
                op = op.provenance(unit.provenance.clone());
            }
            ops.push(BatchOp::add_edge(op));
        }

        for id in &plan.close_edges {
            ops.push(BatchOp::close_edge(id));
        }

        for (i, mem) in plan.memories.iter().enumerate() {
            let mut w = BatchWrite::new(&mem.content, &mem.category)
                .session_key(&unit.session_key)
                .condition(BatchWriteCondition::IfAbsentByHash);
            if let Some(entity_ref) = &mem.entity_ref {
                w = w.entity_ref(entity_ref);
            }
            if !mem.tags.is_empty() {
                w = w.tags(mem.tags.clone());
            }
            if let Some(valid_at) = &mem.valid_at {
                w = w.valid_at(valid_at);
            }
            if !unit.at.is_empty() {
                w = w.observed_at(&unit.at);
            }
            if let Some(doc_ref) = &unit.document_ref {
                w = w.document_ref(doc_ref);
            }
            if let Some(ws) = &unit.workspace {
                w = w.workspace(ws);
            }
            if turns {
                let r = format!("m{i}");
                ops.push(BatchOp::write(w.ref_id(&r)));
                ops.push(BatchOp::add_edge(BatchAddEdge::new("source", &r, TURN)));
            } else {
                ops.push(BatchOp::write(w));
            }
        }

        if aliases {
            for a in &plan.aliases {
                let mut props = BTreeMap::new();
                props.insert("from".to_owned(), json!(a.from));
                props.insert("to".to_owned(), json!(a.to));
                props.insert(
                    "verdict".to_owned(),
                    json!(if a.same { "same" } else { "distinct" }),
                );
                props.insert("at".to_owned(), json!(unit.at));
                if let Some(reason) = &a.reason {
                    props.insert("reason".to_owned(), json!(reason));
                }
                ops.push(BatchOp::add_node(
                    BatchAddNode::new("alias").properties(props),
                ));
            }
        }

        for ret in &plan.retractions {
            let mut r = BatchRetract::new(&ret.target_id)
                .cause(SupersessionCause::Correction)
                .session_key(&unit.session_key);
            if let Some(reason) = &ret.reason {
                r = r.reason(reason);
            }
            ops.push(BatchOp::retract(r));
        }

        if !ops.is_empty() {
            let batch = MutateBatch::new(ops)
                .idempotency_key(format!("worker:{}:{}", graph, unit.observation_id))
                .session_key(&unit.session_key);
            graphs
                .mutate(graph, &batch)
                .await
                .map_err(|e| format!("mutate: {e}"))?;
        }
        Ok(())
    }
}

fn turn_props(unit: &Unit) -> BTreeMap<String, Value> {
    let mut props = BTreeMap::new();
    props.insert("session".to_owned(), json!(unit.session_key));
    props.insert("role".to_owned(), json!(unit.role));
    props.insert("content".to_owned(), json!(unit.content));
    if !unit.at.is_empty() {
        props.insert("at".to_owned(), json!(unit.at));
    }
    if let Some(ws) = &unit.workspace {
        props.insert("workspace".to_owned(), json!(ws));
    }
    props
}

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::client::Client;
use crate::error::Error;
use crate::graphs::{
    ApplyBatch, ApplyBatchResponse, BatchAddEdge, BatchAddNode, BatchOp, BatchRetract, EdgeList,
    EdgeListQuery, GraphEdgeRecord, GraphNodeRecord, GraphSearchResponse, GraphTraverse,
    GraphTraverseResponse, GraphView, LexicalSearch, Link, NodeErased, NodeList, NodeQuery, Source,
    SupersessionCause,
};
use crate::ops;
use crate::recalls::{Recall, RecallResult};
use crate::transport::Call;

const DEFAULT_CORRECTION_REASON: &str = "corrected by newer memory";

#[derive(Debug, Clone, PartialEq)]
pub struct Remember {
    content: String,
    memory_type: String,
    graph: Option<String>,
    about: Option<String>,
    workspace: Option<String>,
    subject: Option<String>,
    tags: Vec<String>,
    attrs: BTreeMap<String, Value>,
    confidence: Option<f64>,
    valid_at: Option<String>,
    observed_at: Option<String>,
    session_key: Option<String>,
    document_ref: Option<String>,
    chunk_hash: Option<String>,
    origin: Option<String>,
    status: Option<String>,
    scope: Option<String>,
    sources: Vec<Source>,
    links: Vec<Link>,
    relations: Vec<(String, String)>,
    derived_from: Vec<String>,
    supersedes: Vec<String>,
    if_absent: bool,
    supersede_by_key: bool,
    idempotency_key: Option<String>,
}

impl Remember {
    pub fn new(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            memory_type: "fact".to_owned(),
            graph: None,
            about: None,
            workspace: None,
            subject: None,
            tags: Vec::new(),
            attrs: BTreeMap::new(),
            confidence: None,
            valid_at: None,
            observed_at: None,
            session_key: None,
            document_ref: None,
            chunk_hash: None,
            origin: None,
            status: None,
            scope: None,
            sources: Vec::new(),
            links: Vec::new(),
            relations: Vec::new(),
            derived_from: Vec::new(),
            supersedes: Vec::new(),
            if_absent: false,
            supersede_by_key: false,
            idempotency_key: None,
        }
    }

    #[must_use]
    pub fn kind(mut self, memory_type: impl Into<String>) -> Self {
        self.memory_type = memory_type.into();
        self
    }

    #[must_use]
    pub fn graph(mut self, graph: impl Into<String>) -> Self {
        self.graph = Some(graph.into());
        self
    }

    #[must_use]
    pub fn about(mut self, entity_ref: impl Into<String>) -> Self {
        self.about = Some(entity_ref.into());
        self
    }

    #[must_use]
    pub fn workspace(mut self, workspace: impl Into<String>) -> Self {
        self.workspace = Some(workspace.into());
        self
    }

    #[must_use]
    pub fn subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }

    #[must_use]
    pub fn tags<I, S>(mut self, tags: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.tags = tags.into_iter().map(Into::into).collect();
        self
    }

    #[must_use]
    pub fn attr(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.attrs.insert(key.into(), value.into());
        self
    }

    #[must_use]
    pub fn attrs(mut self, attrs: BTreeMap<String, Value>) -> Self {
        self.attrs = attrs;
        self
    }

    #[must_use]
    pub fn confidence(mut self, confidence: f64) -> Self {
        self.confidence = Some(confidence);
        self
    }

    #[must_use]
    pub fn valid_at(mut self, instant: impl Into<String>) -> Self {
        self.valid_at = Some(instant.into());
        self
    }

    #[must_use]
    pub fn observed_at(mut self, instant: impl Into<String>) -> Self {
        self.observed_at = Some(instant.into());
        self
    }

    #[must_use]
    pub fn session_key(mut self, key: impl Into<String>) -> Self {
        self.session_key = Some(key.into());
        self
    }

    #[must_use]
    pub fn document_ref(mut self, document_ref: impl Into<String>) -> Self {
        self.document_ref = Some(document_ref.into());
        self
    }

    #[must_use]
    pub fn chunk_hash(mut self, chunk_hash: impl Into<String>) -> Self {
        self.chunk_hash = Some(chunk_hash.into());
        self
    }

    #[must_use]
    pub fn origin(mut self, origin: impl Into<String>) -> Self {
        self.origin = Some(origin.into());
        self
    }

    #[must_use]
    pub fn status(mut self, status: impl Into<String>) -> Self {
        self.status = Some(status.into());
        self
    }

    #[must_use]
    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    #[must_use]
    pub fn source(mut self, source: Source) -> Self {
        self.sources.push(source);
        self
    }

    #[must_use]
    pub fn link(mut self, link: Link) -> Self {
        self.links.push(link);
        self
    }

    #[must_use]
    pub fn relation(mut self, edge_type: impl Into<String>, target: impl Into<String>) -> Self {
        self.relations.push((edge_type.into(), target.into()));
        self
    }

    #[must_use]
    pub fn derived_from<I, S>(mut self, ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.derived_from = ids.into_iter().map(Into::into).collect();
        self
    }

    #[must_use]
    pub fn supersedes<I, S>(mut self, ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.supersedes = ids.into_iter().map(Into::into).collect();
        self
    }

    #[must_use]
    pub fn if_absent(mut self) -> Self {
        self.if_absent = true;
        self.supersede_by_key = false;
        self
    }

    #[must_use]
    pub fn supersede_by_key(mut self) -> Self {
        self.supersede_by_key = true;
        self.if_absent = false;
        self
    }

    #[must_use]
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }

    fn into_batch(self) -> Result<(Option<String>, ApplyBatch), Error> {
        let mut op = Map::new();
        op.insert("op".to_owned(), Value::String("write".to_owned()));
        if !self.relations.is_empty() {
            op.insert("ref_id".to_owned(), Value::String("m1".to_owned()));
        }
        op.insert("content".to_owned(), Value::String(self.content));
        op.insert("category".to_owned(), Value::String(self.memory_type));
        if let Some(about) = self.about {
            op.insert("entity_ref".to_owned(), Value::String(about));
        }
        if let Some(workspace) = self.workspace {
            op.insert("workspace".to_owned(), Value::String(workspace));
        }
        if let Some(subject) = self.subject {
            op.insert("subject".to_owned(), Value::String(subject));
        }
        if !self.tags.is_empty() {
            op.insert("tags".to_owned(), json!(self.tags));
        }
        if !self.attrs.is_empty() {
            op.insert("structured_attributes".to_owned(), json!(self.attrs));
        }
        if let Some(confidence) = self.confidence {
            op.insert("confidence".to_owned(), json!(confidence));
        }
        if let Some(valid_at) = self.valid_at {
            op.insert("valid_at".to_owned(), Value::String(valid_at));
        }
        if let Some(observed_at) = self.observed_at {
            op.insert("observed_at".to_owned(), Value::String(observed_at));
        }
        if let Some(ref session_key) = self.session_key {
            op.insert("session_key".to_owned(), Value::String(session_key.clone()));
        }
        if let Some(document_ref) = self.document_ref {
            op.insert("document_ref".to_owned(), Value::String(document_ref));
        }
        if let Some(chunk_hash) = self.chunk_hash {
            op.insert("chunk_hash".to_owned(), Value::String(chunk_hash));
        }
        let stated = self.status.is_none()
            && op["category"]
                .as_str()
                .is_some_and(|c| c.trim().eq_ignore_ascii_case("procedure"));
        if let Some(origin) = self.origin.or(stated.then(|| "explicit".to_owned())) {
            op.insert("origin".to_owned(), Value::String(origin));
        }
        if let Some(status) = self.status {
            op.insert("status".to_owned(), Value::String(status));
        }
        if let Some(scope) = self.scope {
            op.insert("scope".to_owned(), Value::String(scope));
        }
        if !self.sources.is_empty() {
            op.insert(
                "sources".to_owned(),
                serde_json::to_value(self.sources)
                    .map_err(|_| Error::config("sources could not be serialized"))?,
            );
        }
        if !self.links.is_empty() {
            op.insert(
                "links".to_owned(),
                serde_json::to_value(self.links)
                    .map_err(|_| Error::config("links could not be serialized"))?,
            );
        }
        if !self.derived_from.is_empty() {
            op.insert("derived_from".to_owned(), json!(self.derived_from));
        }
        if !self.supersedes.is_empty() {
            op.insert("supersedes".to_owned(), json!(self.supersedes));
        }
        if self.supersede_by_key {
            op.insert(
                "condition".to_owned(),
                Value::String("supersede_by_key".to_owned()),
            );
        } else if self.if_absent {
            op.insert(
                "condition".to_owned(),
                Value::String("if_absent_by_hash".to_owned()),
            );
        }

        let mut ops = Vec::with_capacity(1 + self.relations.len());
        ops.push(BatchOp::raw(Value::Object(op)));
        for (edge_type, target) in self.relations {
            ops.push(BatchOp::add_edge(BatchAddEdge::new(
                edge_type, "m1", target,
            )));
        }

        let mut batch = ApplyBatch::new(ops);
        if let Some(key) = self.idempotency_key {
            batch = batch.idempotency_key(key);
        }
        if let Some(session_key) = self.session_key {
            batch = batch.session_key(session_key);
        }
        Ok((self.graph, batch))
    }
}

impl From<&str> for Remember {
    fn from(content: &str) -> Self {
        Self::new(content)
    }
}

impl From<String> for Remember {
    fn from(content: String) -> Self {
        Self::new(content)
    }
}

impl From<&Remember> for Remember {
    fn from(remember: &Remember) -> Self {
        remember.clone()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Correct {
    content: String,
    memory_type: String,
    graph: Option<String>,
    about: Option<String>,
    workspace: Option<String>,
    scope: Option<String>,
    tags: Vec<String>,
    attrs: BTreeMap<String, Value>,
    reason: Option<String>,
    keep_old: bool,
    session_key: Option<String>,
    idempotency_key: Option<String>,
}

impl Correct {
    pub fn new(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            memory_type: "correction".to_owned(),
            graph: None,
            about: None,
            workspace: None,
            scope: None,
            tags: Vec::new(),
            attrs: BTreeMap::new(),
            reason: None,
            keep_old: false,
            session_key: None,
            idempotency_key: None,
        }
    }

    #[must_use]
    pub fn kind(mut self, memory_type: impl Into<String>) -> Self {
        self.memory_type = memory_type.into();
        self
    }

    #[must_use]
    pub fn graph(mut self, graph: impl Into<String>) -> Self {
        self.graph = Some(graph.into());
        self
    }

    #[must_use]
    pub fn about(mut self, entity_ref: impl Into<String>) -> Self {
        self.about = Some(entity_ref.into());
        self
    }

    #[must_use]
    pub fn workspace(mut self, workspace: impl Into<String>) -> Self {
        self.workspace = Some(workspace.into());
        self
    }

    #[must_use]
    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    #[must_use]
    pub fn tags<I, S>(mut self, tags: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.tags = tags.into_iter().map(Into::into).collect();
        self
    }

    #[must_use]
    pub fn attr(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.attrs.insert(key.into(), value.into());
        self
    }

    #[must_use]
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    #[must_use]
    pub fn keep_old(mut self, keep_old: bool) -> Self {
        self.keep_old = keep_old;
        self
    }

    #[must_use]
    pub fn session_key(mut self, key: impl Into<String>) -> Self {
        self.session_key = Some(key.into());
        self
    }

    #[must_use]
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }

    fn into_batch(self, old_id: &str) -> (Option<String>, ApplyBatch) {
        let mut op = Map::new();
        op.insert("op".to_owned(), Value::String("write".to_owned()));
        op.insert("ref_id".to_owned(), Value::String("c1".to_owned()));
        op.insert("content".to_owned(), Value::String(self.content));
        op.insert("category".to_owned(), Value::String(self.memory_type));
        op.insert("origin".to_owned(), Value::String("explicit".to_owned()));
        op.insert("status".to_owned(), Value::String("active".to_owned()));
        if let Some(about) = self.about {
            op.insert("entity_ref".to_owned(), Value::String(about));
        }
        if let Some(workspace) = self.workspace {
            op.insert("workspace".to_owned(), Value::String(workspace));
        }
        if let Some(scope) = self.scope {
            op.insert("scope".to_owned(), Value::String(scope));
        }
        if let Some(ref session_key) = self.session_key {
            op.insert("session_key".to_owned(), Value::String(session_key.clone()));
        }
        if !self.attrs.is_empty() {
            op.insert("structured_attributes".to_owned(), json!(self.attrs));
        }
        if !self.tags.is_empty() {
            op.insert("tags".to_owned(), json!(self.tags));
        }
        if !self.keep_old {
            op.insert("supersedes".to_owned(), json!([old_id]));
            op.insert(
                "supersession_cause".to_owned(),
                Value::String("correction".to_owned()),
            );
            op.insert(
                "retraction_reason".to_owned(),
                Value::String(
                    self.reason
                        .unwrap_or_else(|| DEFAULT_CORRECTION_REASON.to_owned()),
                ),
            );
        }

        let ops = vec![
            BatchOp::raw(Value::Object(op)),
            BatchOp::add_edge(BatchAddEdge::new("corrects", "c1", old_id)),
        ];
        let mut batch = ApplyBatch::new(ops);
        if let Some(key) = self.idempotency_key {
            batch = batch.idempotency_key(key);
        }
        if let Some(session_key) = self.session_key {
            batch = batch.session_key(session_key);
        }
        (self.graph, batch)
    }
}

impl From<&str> for Correct {
    fn from(content: &str) -> Self {
        Self::new(content)
    }
}

impl From<String> for Correct {
    fn from(content: String) -> Self {
        Self::new(content)
    }
}

impl From<&Correct> for Correct {
    fn from(correct: &Correct) -> Self {
        correct.clone()
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Update {
    graph: Option<String>,
    attrs: BTreeMap<String, Value>,
    links: Vec<Link>,
    status: Option<String>,
    origin: Option<String>,
    corroborate_session: Option<String>,
    confirm: bool,
    idempotency_key: Option<String>,
}

impl Update {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn graph(mut self, graph: impl Into<String>) -> Self {
        self.graph = Some(graph.into());
        self
    }

    #[must_use]
    pub fn attr(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.attrs.insert(key.into(), value.into());
        self
    }

    #[must_use]
    pub fn attrs(mut self, attrs: BTreeMap<String, Value>) -> Self {
        self.attrs = attrs;
        self
    }

    #[must_use]
    pub fn link(mut self, link: Link) -> Self {
        self.links.push(link);
        self
    }

    #[must_use]
    pub fn status(mut self, status: impl Into<String>) -> Self {
        self.status = Some(status.into());
        self
    }

    #[must_use]
    pub fn origin(mut self, origin: impl Into<String>) -> Self {
        self.origin = Some(origin.into());
        self
    }

    #[must_use]
    pub fn corroborate_session(mut self, session_key: impl Into<String>) -> Self {
        self.corroborate_session = Some(session_key.into());
        self
    }

    #[must_use]
    pub fn confirm(mut self, on: bool) -> Self {
        self.confirm = on;
        self
    }

    #[must_use]
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Retract {
    graph: Option<String>,
    cause: Option<SupersessionCause>,
    reason: Option<String>,
    idempotency_key: Option<String>,
}

impl Retract {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn graph(mut self, graph: impl Into<String>) -> Self {
        self.graph = Some(graph.into());
        self
    }

    #[must_use]
    pub fn cause(mut self, cause: SupersessionCause) -> Self {
        self.cause = Some(cause);
        self
    }

    #[must_use]
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    #[must_use]
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entity {
    entity_type: String,
    name: String,
    graph: Option<String>,
    attrs: BTreeMap<String, Value>,
    valid_at: Option<String>,
    invalid_at: Option<String>,
    idempotency_key: Option<String>,
}

impl Entity {
    pub fn new(entity_type: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            entity_type: entity_type.into(),
            name: name.into(),
            graph: None,
            attrs: BTreeMap::new(),
            valid_at: None,
            invalid_at: None,
            idempotency_key: None,
        }
    }

    #[must_use]
    pub fn graph(mut self, graph: impl Into<String>) -> Self {
        self.graph = Some(graph.into());
        self
    }

    #[must_use]
    pub fn attr(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.attrs.insert(key.into(), value.into());
        self
    }

    #[must_use]
    pub fn attrs(mut self, attrs: BTreeMap<String, Value>) -> Self {
        self.attrs = attrs;
        self
    }

    #[must_use]
    pub fn valid_at(mut self, instant: impl Into<String>) -> Self {
        self.valid_at = Some(instant.into());
        self
    }

    #[must_use]
    pub fn invalid_at(mut self, instant: impl Into<String>) -> Self {
        self.invalid_at = Some(instant.into());
        self
    }

    #[must_use]
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LinkEdge {
    from: String,
    edge_type: String,
    to: String,
    graph: Option<String>,
    properties: BTreeMap<String, Value>,
    valid_at: Option<String>,
    invalid_at: Option<String>,
    idempotency_key: Option<String>,
}

impl LinkEdge {
    pub fn new(
        from: impl Into<String>,
        edge_type: impl Into<String>,
        to: impl Into<String>,
    ) -> Self {
        Self {
            from: from.into(),
            edge_type: edge_type.into(),
            to: to.into(),
            graph: None,
            properties: BTreeMap::new(),
            valid_at: None,
            invalid_at: None,
            idempotency_key: None,
        }
    }

    #[must_use]
    pub fn graph(mut self, graph: impl Into<String>) -> Self {
        self.graph = Some(graph.into());
        self
    }

    #[must_use]
    pub fn property(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.properties.insert(key.into(), value.into());
        self
    }

    #[must_use]
    pub fn valid_at(mut self, instant: impl Into<String>) -> Self {
        self.valid_at = Some(instant.into());
        self
    }

    #[must_use]
    pub fn invalid_at(mut self, instant: impl Into<String>) -> Self {
        self.invalid_at = Some(instant.into());
        self
    }

    #[must_use]
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }
}

impl Client {
    pub async fn recall(&self, req: impl Into<Recall>) -> Result<RecallResult, Error> {
        let recall = req.into();
        match self.cfg.graph.as_deref() {
            Some(graph) => self.graphs().recall(graph, &recall).await,
            None => self.send(Call::new(ops::RECALLS_RUN).json(&recall)?).await,
        }
    }

    pub async fn search(
        &self,
        req: impl Into<LexicalSearch>,
    ) -> Result<GraphSearchResponse, Error> {
        let search = req.into();
        self.graphs()
            .search_lexical(self.default_graph(), &search)
            .await
    }

    pub async fn remember(&self, req: impl Into<Remember>) -> Result<ApplyBatchResponse, Error> {
        let (graph_override, batch) = req.into().into_batch()?;
        let graph = graph_override.as_deref().unwrap_or(self.default_graph());
        self.graphs().apply(graph, &batch).await
    }

    pub async fn get(&self, id: &str) -> Result<GraphNodeRecord, Error> {
        self.get_at(id, &GraphView::new()).await
    }

    pub async fn get_at(&self, id: &str, view: &GraphView) -> Result<GraphNodeRecord, Error> {
        self.graphs().get_node(self.default_graph(), id, view).await
    }

    pub async fn get_edge(&self, id: &str, view: &GraphView) -> Result<GraphEdgeRecord, Error> {
        self.graphs().get_edge(self.default_graph(), id, view).await
    }

    pub async fn list(&self, query: &NodeQuery) -> Result<NodeList, Error> {
        self.graphs().query(self.default_graph(), query).await
    }

    pub async fn list_edges(&self, filter: &EdgeListQuery) -> Result<EdgeList, Error> {
        self.graphs().list_edges(self.default_graph(), filter).await
    }

    pub async fn update(&self, id: &str, update: &Update) -> Result<ApplyBatchResponse, Error> {
        let mut ops = Vec::new();
        if !update.attrs.is_empty() {
            ops.push(BatchOp::update_attributes(id, json!(update.attrs)));
        }
        if !update.links.is_empty() {
            ops.push(BatchOp::add_links(id, update.links.clone()));
        }
        if update.status.is_some()
            || update.origin.is_some()
            || update.corroborate_session.is_some()
            || update.confirm
        {
            let mut lc = Map::new();
            lc.insert(
                "op".to_owned(),
                Value::String("update_lifecycle".to_owned()),
            );
            lc.insert("target_id".to_owned(), Value::String(id.to_owned()));
            if let Some(status) = &update.status {
                lc.insert("status".to_owned(), Value::String(status.clone()));
            }
            if let Some(origin) = &update.origin {
                lc.insert("origin".to_owned(), Value::String(origin.clone()));
            }
            if let Some(cs) = &update.corroborate_session {
                lc.insert("corroborate_session".to_owned(), Value::String(cs.clone()));
            }
            if update.confirm {
                lc.insert("confirm".to_owned(), Value::Bool(true));
            }
            ops.push(BatchOp::raw(Value::Object(lc)));
        }
        if ops.is_empty() {
            return Err(Error::config(
                "update requires at least one of attrs, links, status, origin, confirm, or corroborate_session",
            ));
        }
        let mut batch = ApplyBatch::new(ops);
        if let Some(key) = &update.idempotency_key {
            batch = batch.idempotency_key(key.clone());
        }
        let graph = update.graph.as_deref().unwrap_or(self.default_graph());
        self.graphs().apply(graph, &batch).await
    }

    pub async fn correct(
        &self,
        id: &str,
        req: impl Into<Correct>,
    ) -> Result<ApplyBatchResponse, Error> {
        let (graph_override, batch) = req.into().into_batch(id);
        let graph = graph_override.as_deref().unwrap_or(self.default_graph());
        self.graphs().apply(graph, &batch).await
    }

    pub async fn retract(&self, id: &str) -> Result<ApplyBatchResponse, Error> {
        self.retract_with(id, &Retract::new()).await
    }

    pub async fn retract_with(
        &self,
        id: &str,
        opts: &Retract,
    ) -> Result<ApplyBatchResponse, Error> {
        let mut op = BatchRetract::new(id);
        if let Some(cause) = opts.cause {
            op = op.cause(cause);
        }
        if let Some(reason) = &opts.reason {
            op = op.reason(reason.clone());
        }
        let mut batch = ApplyBatch::new([BatchOp::retract(op)]);
        if let Some(key) = &opts.idempotency_key {
            batch = batch.idempotency_key(key.clone());
        }
        let graph = opts.graph.as_deref().unwrap_or(self.default_graph());
        self.graphs().apply(graph, &batch).await
    }

    pub async fn forget(&self, id: &str) -> Result<NodeErased, Error> {
        self.graphs().erase_node(self.default_graph(), id).await
    }

    pub async fn link(
        &self,
        from: &str,
        edge_type: &str,
        to: &str,
    ) -> Result<ApplyBatchResponse, Error> {
        self.link_with(&LinkEdge::new(from, edge_type, to)).await
    }

    pub async fn link_with(&self, edge: &LinkEdge) -> Result<ApplyBatchResponse, Error> {
        let mut op = BatchAddEdge::new(edge.edge_type.clone(), edge.from.clone(), edge.to.clone());
        if !edge.properties.is_empty() {
            op = op.properties(edge.properties.clone());
        }
        if let Some(valid_at) = &edge.valid_at {
            op = op.valid_at(valid_at.clone());
        }
        if let Some(invalid_at) = &edge.invalid_at {
            op = op.invalid_at(invalid_at.clone());
        }
        let mut batch = ApplyBatch::new([BatchOp::add_edge(op)]);
        if let Some(key) = &edge.idempotency_key {
            batch = batch.idempotency_key(key.clone());
        }
        let graph = edge.graph.as_deref().unwrap_or(self.default_graph());
        self.graphs().apply(graph, &batch).await
    }

    pub async fn neighbors(
        &self,
        req: impl Into<GraphTraverse>,
    ) -> Result<GraphTraverseResponse, Error> {
        let traverse = req.into();
        self.graphs()
            .traverse(self.default_graph(), &traverse)
            .await
    }

    pub async fn create_entity(
        &self,
        entity_type: &str,
        name: &str,
    ) -> Result<ApplyBatchResponse, Error> {
        self.create_entity_with(&Entity::new(entity_type, name))
            .await
    }

    pub async fn create_entity_with(&self, entity: &Entity) -> Result<ApplyBatchResponse, Error> {
        let mut props = entity.attrs.clone();
        props.insert("name".to_owned(), Value::String(entity.name.clone()));
        let mut op = BatchAddNode::new(entity.entity_type.clone())
            .ref_id("e1")
            .properties(props);
        if let Some(valid_at) = &entity.valid_at {
            op = op.valid_at(valid_at.clone());
        }
        if let Some(invalid_at) = &entity.invalid_at {
            op = op.invalid_at(invalid_at.clone());
        }
        let mut batch = ApplyBatch::new([BatchOp::add_node(op)]);
        if let Some(key) = &entity.idempotency_key {
            batch = batch.idempotency_key(key.clone());
        }
        let graph = entity.graph.as_deref().unwrap_or(self.default_graph());
        self.graphs().apply(graph, &batch).await
    }

    pub async fn close_entity(&self, id: &str) -> Result<ApplyBatchResponse, Error> {
        let batch = ApplyBatch::new([BatchOp::close_node(id)]);
        self.graphs().apply(self.default_graph(), &batch).await
    }

    pub async fn batch(&self, batch: &ApplyBatch) -> Result<ApplyBatchResponse, Error> {
        self.graphs().apply(self.default_graph(), batch).await
    }
}

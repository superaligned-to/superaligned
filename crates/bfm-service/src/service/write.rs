use bfm_core::access::AccessContext;
use bfm_store::idempotency::{has_fingerprint, record_fingerprint, write_lock_path};
use bfm_store::port::StorageLike;
use bfm_store::registry::with_state_lock;

use crate::extraction::ExtractedFact;
use crate::fault::Fault;

use crate::agent_identity::AgentIdentity;
use crate::persist::{PersistDeps, PersistRequest, persist_facts};

use super::MemoryService;

#[derive(Clone, Debug)]
pub struct WriteRequest {
    pub content: String,
    pub category: String,
    pub subject: Option<String>,
    pub session_key: Option<String>,
    pub entity_ref: Option<String>,
    pub structured_attributes: Option<Vec<(String, String)>>,
    pub idempotency_key: Option<String>,
    pub agent: Option<AgentIdentity>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Written {
    pub id: String,
    pub duplicate: bool,
}

impl WriteRequest {
    #[must_use]
    pub fn new(content: &str, category: &str) -> Self {
        Self {
            content: content.to_owned(),
            category: category.to_owned(),
            subject: None,
            session_key: None,
            entity_ref: None,
            structured_attributes: None,
            idempotency_key: None,
            agent: None,
        }
    }
}

pub(crate) fn tag_of(agent: Option<&AgentIdentity>) -> Option<String> {
    agent.map(|a| {
        bfm_core::js_json::JsonValue::Object(vec![
            (
                "kind".to_owned(),
                bfm_core::js_json::JsonValue::String(a.kind.clone()),
            ),
            (
                "id".to_owned(),
                bfm_core::js_json::JsonValue::String(a.id.clone()),
            ),
            (
                "display_label".to_owned(),
                a.display_label
                    .as_ref()
                    .map_or(bfm_core::js_json::JsonValue::Null, |label| {
                        bfm_core::js_json::JsonValue::String(label.clone())
                    }),
            ),
        ])
        .to_json_string()
    })
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn write(
        &self,
        context: &AccessContext<'_>,
        req: &WriteRequest,
    ) -> Result<Written, Fault> {
        self.refresh().await?;
        let namespace = context.write_namespace;
        let namespaces = context.read_namespaces.to_vec();
        let lock = write_lock_path(&self.data_dir, namespace);
        let (id, duplicate) =
            with_state_lock(&lock, || self.write_inner(req, namespace, &namespaces)).await?;
        if !duplicate {
            self.reindex(namespace).await;
        }
        Ok(Written { id, duplicate })
    }

    async fn write_inner(
        &self,
        req: &WriteRequest,
        namespace: &str,
        namespaces: &[String],
    ) -> Result<(String, bool), Fault> {
        let fingerprint = req
            .idempotency_key
            .as_ref()
            .map(|k| format!("{}\u{0}{k}", namespace));
        if let Some(fp) = &fingerprint
            && has_fingerprint(&self.data_dir, fp).await?
        {
            return Ok((String::new(), true));
        }
        let policy = self.ingest_policy().await?;
        let now = || self.now();
        let outcome = persist_facts(
            &PersistDeps {
                categories: Some(&policy.categories),
                judge_fragment: policy.judge_fragment.as_deref(),
                storage: &*self.storage,
                client: &self.client,
                vectors: None,
                embeddings: None,
                never_store: policy.never_store.clone(),
                semantic_dedup_threshold: policy.semantic_dedup_threshold,
                importance_threshold: None,
                judge_enabled: Some(false),
                now: &now,
            },
            &PersistRequest {
                workspace: None,
                facts: vec![ExtractedFact {
                    content: req.content.clone(),
                    category: req.category.clone(),
                    subject: req.subject.clone(),
                    confidence: None,
                    entity_ref: req.entity_ref.clone(),
                    structured_attributes: req.structured_attributes.clone(),
                    tags: None,
                    when: None,
                    valid_at: None,
                    quote: None,
                    relations: Vec::new(),
                    links: Vec::new(),
                }],
                namespace: namespace.to_owned(),
                namespaces: namespaces.to_vec(),
                agent: tag_of(req.agent.as_ref()),
                session_key: req
                    .session_key
                    .clone()
                    .unwrap_or_else(|| "direct".to_owned()),
                source: "write".to_owned(),
                document_ref: None,
                chunk_hash: None,
                observed_at: None,
                turns: Vec::new(),
            },
            &mut |_| {},
        )
        .await
        .map_err(Fault::internal)?;
        let Some(written) = outcome.written.first() else {
            let first = outcome.rejected.first();
            if let Some(r) = first
                && r.reason == "duplicate"
                && let Some(kept) = &r.kept_id
            {
                if let Some(fp) = &fingerprint {
                    record_fingerprint(&self.data_dir, fp).await?;
                }
                return Ok((kept.clone(), true));
            }
            let why = first.map_or("unknown", |r| r.reason.as_str());
            return Err(Fault::bad_request(format!("write refused: {why}")));
        };
        if let Some(fp) = &fingerprint {
            record_fingerprint(&self.data_dir, fp).await?;
        }
        let id = written.frontmatter.id().unwrap_or_default().to_owned();
        Ok((id, false))
    }
}

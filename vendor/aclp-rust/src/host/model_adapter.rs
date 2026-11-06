use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::Serialize;

use crate::protocol::{Counter, Id, Item, NonEmptyString, Residency, TokenizerIdentity};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelTarget {
    pub id: Id,
    pub tokenizer: TokenizerIdentity,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RenderBlock {
    pub installation_id: Id,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderBlock {
    pub installation_id: Id,
    pub items: Vec<Item>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FrozenModelInput {
    pub request_id: Id,
    pub target: ModelTarget,
    pub renderer_revision: NonEmptyString,
    pub baseline: Vec<String>,
    pub blocks: Vec<ProviderBlock>,
    pub context: String,
    pub payload: String,
}

#[derive(Debug, Clone)]
pub struct Measurement {
    pub snapshot: Arc<FrozenModelInput>,
    pub tokenizer: TokenizerIdentity,
    pub renderer_revision: NonEmptyString,
    pub full_input_tokens: Counter,
    pub context_container_tokens: Counter,
    pub provider_block_tokens: BTreeMap<Id, Counter>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchDisposition {
    Submitted { submission: String },
    NotSubmitted { reason: String },
    Unknown { reason: String },
}

impl DispatchDisposition {
    pub(crate) fn not_submitted(reason: impl Into<String>) -> Self {
        Self::NotSubmitted {
            reason: reason.into(),
        }
    }

    pub(crate) fn unknown(reason: impl Into<String>) -> Self {
        Self::Unknown {
            reason: reason.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct AdapterError(pub String);

pub type SubmissionTicket =
    Pin<Box<dyn Future<Output = Result<DispatchDisposition, AdapterError>> + Send>>;

pub trait ModelAdapter: Send + Sync + 'static {
    fn exact_accounting(&self) -> bool;

    fn residency(&self) -> Residency;

    fn renderer_revision(&self) -> &NonEmptyString;

    fn render(
        &self,
        request_id: &Id,
        target: &ModelTarget,
        baseline: &[String],
        blocks: &[RenderBlock],
    ) -> FrozenModelInput;

    fn count(
        &self,
        input: Arc<FrozenModelInput>,
    ) -> impl Future<Output = Result<Measurement, AdapterError>> + Send;

    fn handoff(&self, input: Arc<FrozenModelInput>) -> SubmissionTicket;
}

pub(crate) fn valid_measurement(input: &Arc<FrozenModelInput>, m: &Measurement) -> bool {
    Arc::ptr_eq(&m.snapshot, input)
        && m.renderer_revision == input.renderer_revision
        && m.tokenizer == input.target.tokenizer
        && input
            .blocks
            .iter()
            .all(|b| m.provider_block_tokens.contains_key(&b.installation_id))
}

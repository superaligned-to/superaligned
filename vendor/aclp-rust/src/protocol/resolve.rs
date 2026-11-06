use serde::{Deserialize, Serialize};

use super::primitives::{
    Boundary, Counter, Id, Input, PositiveCounter, Relevance, Scope, SourceRef, TokenizerIdentity,
    Truncation, present,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    pub max_tokens: Counter,
    pub max_items: Counter,
    pub max_bytes: Counter,
    pub tokenizer: TokenizerIdentity,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: Id,
    pub content: String,
    pub scope: Scope,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub relevance: Option<Relevance>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub source_refs: Option<Vec<SourceRef>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolveParams {
    pub connection_id: Id,
    pub session_id: Id,
    pub model_request_id: Id,
    pub boundary: Boundary,
    pub generation: Counter,
    pub scope: Scope,
    pub cause_event_ids: Vec<Id>,
    pub input: Input,
    pub truncations: Vec<Truncation>,
    pub budget: Budget,
    pub timeout_ms: PositiveCounter,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ResolveResult {
    pub items: Vec<Item>,
}

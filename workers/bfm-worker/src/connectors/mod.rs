pub mod document;
pub mod session;

use std::collections::BTreeMap;

use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Unit {
    pub source: &'static str,
    pub session_key: String,
    pub observation_id: String,
    pub role: String,
    pub content: String,
    pub at: String,
    pub workspace: Option<String>,
    pub record_source_turn: bool,
    pub document_ref: Option<String>,
    pub provenance: BTreeMap<String, Value>,
}

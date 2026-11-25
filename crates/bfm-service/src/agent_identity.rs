//! The calling agent identity stamped on writes.

/// Generic capture-agent provenance, independent of authentication credentials.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AgentIdentity {
    pub kind: String,
    pub id: String,
    pub display_label: Option<String>,
}

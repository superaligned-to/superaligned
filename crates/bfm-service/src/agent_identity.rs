//! The calling agent identity stamped on writes.

/// Capture-agent identity, separate from authentication credentials.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AgentIdentity {
    pub kind: String,
    pub id: String,
    pub display_label: Option<String>,
}

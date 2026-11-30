use std::collections::BTreeMap;

use serde_json::json;

use crate::buffer::Turn;
use crate::connectors::Unit;

pub const SOURCE: &str = "agent-session";

#[must_use]
pub fn units(session: &str, turns: &[Turn]) -> Vec<Unit> {
    turns
        .iter()
        .map(|t| Unit {
            source: SOURCE,
            session_key: session.to_owned(),
            observation_id: t.id.clone(),
            role: t.role.clone(),
            content: t.content.clone(),
            at: t.at.clone(),
            workspace: t.workspace.clone(),
            record_source_turn: true,
            document_ref: None,
            provenance: BTreeMap::from([
                ("source".to_owned(), json!(SOURCE)),
                ("session_key".to_owned(), json!(session)),
                ("observation_id".to_owned(), json!(t.id)),
            ]),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_turn_becomes_a_unit_that_records_its_source_turn() {
        let turn = |id: &str, role: &str| Turn {
            id: id.to_owned(),
            role: role.to_owned(),
            content: format!("{role} said"),
            at: "2026-11-30T10:00:00Z".to_owned(),
            workspace: Some("atlas".to_owned()),
        };
        let us = units("s1", &[turn("t1", "user"), turn("t2", "assistant")]);
        assert_eq!(us.len(), 2);
        assert_eq!(us[0].observation_id, "t1");
        assert_eq!(us[1].role, "assistant");
        assert!(
            us.iter()
                .all(|u| u.record_source_turn && u.session_key == "s1")
        );
        assert_eq!(us[0].workspace.as_deref(), Some("atlas"));
        assert_eq!(us[0].provenance.get("source"), Some(&json!(SOURCE)));
    }
}

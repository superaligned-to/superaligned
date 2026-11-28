//! Agent session connector (`turn`, `session`, and `buffer` queue items).

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::json;

use crate::connectors::{
    ConnectorUnit, Origin, SourceConnector, deserialize_origin, merge_origin, resolve_at,
    unwrap_work_body,
};
use crate::queue::QueueItem;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnPayload {
    #[serde(default)]
    pub session_key: String,
    #[serde(default)]
    pub observation_id: String,
    #[serde(default = "default_role")]
    pub role: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub at: String,
    #[serde(default, alias = "access", deserialize_with = "deserialize_origin")]
    pub origin: Origin,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionTurnEntry {
    #[serde(default)]
    observation_id: String,
    #[serde(default = "default_role")]
    role: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    at: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionPayload {
    #[serde(default)]
    session_key: String,
    #[serde(default)]
    turns: Vec<SessionTurnEntry>,
    #[serde(default)]
    at: String,
    #[serde(default, alias = "access", deserialize_with = "deserialize_origin")]
    origin: Origin,
}

fn default_role() -> String {
    "user".to_owned()
}

/// Shipped source connector for agent conversation turns and multi-turn sessions.
#[derive(Clone, Copy, Debug, Default)]
pub struct AgentSessionConnector;

impl SourceConnector for AgentSessionConnector {
    fn name(&self) -> &'static str {
        "agent-session"
    }

    fn supports(&self, source: &str, kind: &str) -> bool {
        matches!(kind, "turn" | "session" | "buffer")
            || matches!(source, "observe" | "session" | "agent")
    }

    fn decode(&self, item: &QueueItem) -> Result<Vec<ConnectorUnit>, String> {
        if item.kind == "session" {
            let (parsed, top_origin, top_at) =
                unwrap_work_body::<SessionPayload>(&item.payload, "session")?;
            if parsed.turns.is_empty() {
                return Ok(Vec::new());
            }
            let session_key = resolve_session_key(&parsed.session_key, item.session.as_deref());
            let origin = merge_origin(parsed.origin, top_origin, item.actor.as_deref());
            let base_id = item
                .external_id
                .clone()
                .unwrap_or_else(|| format!("q-{}", item.id));
            let fallback_at = resolve_at(parsed.at, top_at, &item.at);

            let mut units = Vec::with_capacity(parsed.turns.len());
            for (idx, turn) in parsed.turns.into_iter().enumerate() {
                let obs_id = if turn.observation_id.is_empty() {
                    format!("{base_id}:t{idx}")
                } else {
                    turn.observation_id
                };
                let at = if turn.at.is_empty() {
                    fallback_at.clone()
                } else {
                    turn.at
                };
                let mut provenance = BTreeMap::new();
                provenance.insert("source".to_owned(), json!("agent-session"));
                provenance.insert("session_key".to_owned(), json!(session_key));
                provenance.insert("observation_id".to_owned(), json!(obs_id));
                units.push(ConnectorUnit {
                    session_key: session_key.clone(),
                    observation_id: obs_id,
                    role: turn.role,
                    content: turn.content,
                    at,
                    origin: origin.clone(),
                    record_source_turn: true,
                    buffer_only: false,
                    document_ref: None,
                    provenance,
                });
            }
            return Ok(units);
        }

        let (mut payload, top_origin, top_at) =
            unwrap_work_body::<TurnPayload>(&item.payload, "turn")?;
        payload.session_key = resolve_session_key(&payload.session_key, item.session.as_deref());
        payload.at = resolve_at(payload.at, top_at, &item.at);
        if payload.observation_id.is_empty() {
            payload.observation_id = item
                .external_id
                .clone()
                .unwrap_or_else(|| format!("q-{}", item.id));
        }
        payload.origin = merge_origin(payload.origin, top_origin, item.actor.as_deref());

        let mut provenance = BTreeMap::new();
        provenance.insert("source".to_owned(), json!("agent-session"));
        provenance.insert("session_key".to_owned(), json!(payload.session_key));
        provenance.insert("observation_id".to_owned(), json!(payload.observation_id));

        Ok(vec![ConnectorUnit {
            session_key: payload.session_key,
            observation_id: payload.observation_id,
            role: payload.role,
            content: payload.content,
            at: payload.at,
            origin: payload.origin,
            record_source_turn: true,
            buffer_only: item.kind == "buffer",
            document_ref: None,
            provenance,
        }])
    }
}

fn resolve_session_key(payload_session: &str, item_session: Option<&str>) -> String {
    if !payload_session.trim().is_empty() {
        return payload_session.to_owned();
    }
    if let Some(s) = item_session
        && !s.trim().is_empty()
    {
        return s.to_owned();
    }
    "default".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::Status;

    fn sample_item(kind: &str, payload: serde_json::Value) -> QueueItem {
        QueueItem {
            id: 42,
            graph: "ops".to_owned(),
            source: "observe".to_owned(),
            kind: kind.to_owned(),
            external_id: Some("ext-42".to_owned()),
            at: "2026-11-27T12:00:00Z".to_owned(),
            session: Some("sess-fallback".to_owned()),
            actor: Some("tok-actor".to_owned()),
            payload: payload.to_string(),
            status: Status::Claimed,
            attempts: 0,
            claimed_by: None,
            lease_until_ms: None,
            not_before_ms: 0,
            last_error: None,
            created_ms: 0,
            updated_ms: 0,
        }
    }

    #[test]
    fn decodes_multi_turn_session_payload() {
        let item = sample_item(
            "session",
            json!({
                "sessionKey": "incident-bridge-1",
                "origin": { "token": "tok-ada", "principal": "ada" },
                "turns": [
                    { "role": "user", "content": "Payments API is returning 503s" },
                    { "role": "assistant", "content": "Opened P1 incident INC-404 affecting payments-api" }
                ]
            }),
        );
        let units = AgentSessionConnector
            .decode(&item)
            .unwrap_or_else(|e| panic!("decode: {e}"));
        assert_eq!(units.len(), 2);
        assert_eq!(units[0].session_key, "incident-bridge-1");
        assert_eq!(units[0].observation_id, "ext-42:t0");
        assert_eq!(units[1].observation_id, "ext-42:t1");
        assert!(units[0].record_source_turn);
        assert_eq!(units[0].origin.token, "tok-ada");
    }

    #[test]
    fn decodes_wrapped_turn_payload_with_top_origin_and_at() {
        let item = sample_item(
            "turn",
            json!({
                "origin": { "principal": "ada", "token": "tok-ada" },
                "at": "2026-11-28T10:15:00Z",
                "body": {
                    "sessionKey": "sess-wrapped",
                    "role": "user",
                    "content": "Ship the release checklist"
                }
            }),
        );
        let units = AgentSessionConnector
            .decode(&item)
            .unwrap_or_else(|e| panic!("decode wrapped turn: {e}"));
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].session_key, "sess-wrapped");
        assert_eq!(units[0].content, "Ship the release checklist");
        assert_eq!(units[0].at, "2026-11-28T10:15:00Z");
        assert_eq!(units[0].origin.token, "tok-ada");
        assert_eq!(units[0].origin.principal, "ada");
        assert!(units[0].record_source_turn);
    }
}

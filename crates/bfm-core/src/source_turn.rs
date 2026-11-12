use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::js_json::JsonValue;
use crate::types::MemoryFrontmatter;

pub const TURN_PREFIX: &str = "turn-";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceTurn {
    pub id: String,
    pub namespace: String,
    pub session_key: String,
    pub pos: u32,
    pub role: String,
    pub at: String,
    pub text: String,
}

#[must_use]
pub fn is_turn_id(id: &str) -> bool {
    id.starts_with(TURN_PREFIX)
}

#[must_use]
pub fn linked_turn_ids(fm: &MemoryFrontmatter) -> Vec<String> {
    match fm.get("sourceTurnIds") {
        Some(JsonValue::Array(items)) => items
            .iter()
            .filter_map(|i| i.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

#[derive(Clone, Debug, Default)]
pub struct SourceTurns {
    turns: Vec<SourceTurn>,
    by_id: HashMap<String, usize>,
    sessions: HashMap<(String, String), Vec<usize>>,
}

impl SourceTurns {
    #[must_use]
    pub fn new(turns: Vec<SourceTurn>) -> Self {
        let mut by_id = HashMap::with_capacity(turns.len());
        let mut sessions: HashMap<(String, String), Vec<usize>> = HashMap::new();
        for (i, t) in turns.iter().enumerate() {
            by_id.insert(t.id.clone(), i);
            sessions
                .entry((t.namespace.clone(), t.session_key.clone()))
                .or_default()
                .push(i);
        }
        for list in sessions.values_mut() {
            list.sort_by_key(|&i| turns[i].pos);
        }
        Self {
            turns,
            by_id,
            sessions,
        }
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&SourceTurn> {
        self.by_id.get(id).map(|&i| &self.turns[i])
    }

    pub fn iter(&self) -> impl Iterator<Item = &SourceTurn> {
        self.turns.iter()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.turns.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.turns.is_empty()
    }

    #[must_use]
    pub fn window(&self, id: &str, radius: u32) -> Vec<&SourceTurn> {
        let Some(t) = self.get(id) else {
            return Vec::new();
        };
        let Some(list) = self
            .sessions
            .get(&(t.namespace.clone(), t.session_key.clone()))
        else {
            return Vec::new();
        };
        let (lo, hi) = (t.pos.saturating_sub(radius), t.pos.saturating_add(radius));
        list.iter()
            .map(|&i| &self.turns[i])
            .filter(|n| n.pos >= lo && n.pos <= hi)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(id: &str, session: &str, pos: u32) -> SourceTurn {
        SourceTurn {
            id: id.to_owned(),
            namespace: "ns".to_owned(),
            session_key: session.to_owned(),
            pos,
            role: "user".to_owned(),
            at: "2023-05-08T13:56:00.000Z".to_owned(),
            text: format!("text {id}"),
        }
    }

    #[test]
    fn a_window_stays_inside_its_session_and_comes_back_in_position_order() {
        let all = SourceTurns::new(vec![
            turn("turn-c", "s1", 2),
            turn("turn-a", "s1", 0),
            turn("turn-b", "s1", 1),
            turn("turn-x", "s2", 1),
            turn("turn-d", "s1", 5),
        ]);
        let ids = |id: &str, r: u32| -> Vec<String> {
            all.window(id, r).iter().map(|t| t.id.clone()).collect()
        };
        assert_eq!(ids("turn-b", 1), ["turn-a", "turn-b", "turn-c"]);
        assert_eq!(ids("turn-a", 1), ["turn-a", "turn-b"]);
        assert_eq!(ids("turn-d", 1), ["turn-d"]);
        assert_eq!(ids("turn-x", 3), ["turn-x"]);
        assert!(ids("turn-none", 1).is_empty());
    }

    #[test]
    fn turn_ids_are_told_apart_from_memory_ids() {
        assert!(is_turn_id("turn-0a"));
        assert!(!is_turn_id("mem-0a"));
    }
}

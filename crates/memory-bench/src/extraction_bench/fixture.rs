use memory_core::js_json::JsonValue;
use memory_service::buffer::{Role, Turn};

const BUILT_IN: &str = include_str!("../../fixtures/coding/conversations.json");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gold {
    pub name: String,
    pub terms: Vec<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conversation {
    pub id: String,
    pub at: String,
    pub turns: Vec<Turn>,
    pub gold: Vec<Gold>,
    pub allowed: Vec<Gold>,
}

pub fn built_in() -> Result<Vec<Conversation>, String> {
    parse(BUILT_IN)
}

pub fn parse(text: &str) -> Result<Vec<Conversation>, String> {
    let root = crate::json_value(text)?;
    let items = list(&root, "conversations")?;

    items.iter().map(conversation).collect()
}

fn conversation(val: &JsonValue) -> Result<Conversation, String> {
    let id = text(val, "id")?;
    let at = text(val, "at")?;

    let turns = list(val, "turns")?
        .iter()
        .map(|t| turn(t, &at))
        .collect::<Result<Vec<Turn>, String>>()
        .map_err(|e| format!("{id}: {e}"))?;

    let gold = golds(val, "gold").map_err(|e| format!("{id}: {e}"))?;
    let allowed = golds(val, "allowed").map_err(|e| format!("{id}: {e}"))?;

    Ok(Conversation {
        id,
        at,
        turns,
        gold,
        allowed,
    })
}

fn turn(val: &JsonValue, at: &str) -> Result<Turn, String> {
    let role = match text(val, "role")?.as_str() {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        other => return Err(format!("unknown role {other:?}")),
    };

    Ok(Turn {
        role,
        content: text(val, "text")?,
        at: at.to_owned(),
        token_id: None,
    })
}

fn golds(val: &JsonValue, key: &str) -> Result<Vec<Gold>, String> {
    list(val, key)?.iter().map(gold).collect()
}

fn gold(val: &JsonValue) -> Result<Gold, String> {
    let name = text(val, "name")?;

    let terms = list(val, "terms")?
        .iter()
        .map(|t| alternatives(t, &name))
        .collect::<Result<Vec<Vec<String>>, String>>()?;

    if terms.is_empty() {
        return Err(format!("{name}: no terms"));
    }

    Ok(Gold { name, terms })
}

fn alternatives(val: &JsonValue, name: &str) -> Result<Vec<String>, String> {
    let items = val
        .as_array()
        .ok_or_else(|| format!("{name}: a term must be an array of alternatives"))?;

    if items.is_empty() {
        return Err(format!("{name}: a term has no alternatives"));
    }

    items
        .iter()
        .map(|a| {
            a.as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{name}: an alternative must be a string"))
        })
        .collect()
}

fn text(val: &JsonValue, key: &str) -> Result<String, String> {
    val.get(key)
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("missing string {key:?}"))
}

fn list<'a>(val: &'a JsonValue, key: &str) -> Result<&'a [JsonValue], String> {
    val.get(key)
        .and_then(JsonValue::as_array)
        .ok_or_else(|| format!("missing array {key:?}"))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::extraction_bench::matcher::tokens_of;

    #[test]
    fn the_built_in_corpus_parses_with_unique_ids() {
        let convs = built_in().unwrap_or_default();
        let ids: BTreeSet<&str> = convs.iter().map(|c| c.id.as_str()).collect();

        assert_eq!(convs.len(), 17);
        assert_eq!(ids.len(), convs.len());
    }

    #[test]
    fn the_built_in_corpus_has_conversations_with_nothing_to_remember() {
        let convs = built_in().unwrap_or_default();
        let empty = convs.iter().filter(|c| c.gold.is_empty()).count();

        assert!(empty >= 3);
        assert!(convs.iter().any(|c| !c.gold.is_empty()));
    }

    #[test]
    fn every_built_in_term_is_one_token_that_survives_normalisation() {
        for c in built_in().unwrap_or_default() {
            for g in c.gold.iter().chain(&c.allowed) {
                for alt in g.terms.iter().flatten() {
                    assert_eq!(tokens_of(alt).len(), 1, "{}: {alt}", g.name);
                }
            }
        }
    }

    #[test]
    fn every_conversation_has_a_user_turn_and_a_date() {
        for c in built_in().unwrap_or_default() {
            assert!(c.turns.iter().any(|t| t.role == Role::User), "{}", c.id);
            assert!(c.at.starts_with("2026-"), "{}", c.id);
        }
    }

    #[test]
    fn a_malformed_fixture_names_the_problem() {
        assert!(parse("{}").is_err());
        assert!(parse("not json").is_err());

        let bad_role = r#"{"conversations":[{"id":"x","at":"t","turns":[{"role":"bot","text":"hi"}],"gold":[],"allowed":[]}]}"#;
        let err = parse(bad_role).err().unwrap_or_default();
        assert!(err.contains("unknown role"), "{err}");

        let no_terms = r#"{"conversations":[{"id":"x","at":"t","turns":[],"gold":[{"name":"n","terms":[]}],"allowed":[]}]}"#;
        assert!(parse(no_terms).is_err());
    }
}

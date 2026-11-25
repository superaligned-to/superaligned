//! The memory fields a response exposes, as JSON.

use bfm_core::types::MemoryFrontmatter;
use serde_json::Value;

const KEYS: [&str; 9] = [
    "category",
    "subject",
    "threadId",
    "entityRef",
    "namespace",
    "created",
    "observedAt",
    "source",
    "importance",
];

pub fn memory_fields(fm: &MemoryFrontmatter, include_quotes: bool) -> Value {
    let mut out: Vec<(String, Value)> = Vec::new();
    for key in KEYS {
        if let Some(val) = fm.get(key) {
            out.push((key.to_owned(), val.clone()));
        }
    }
    if let Some(val) = fm.get("recurrence") {
        out.push(("recurrence".to_owned(), val.clone()));
    }
    if let Some(Value::Array(sources)) = fm.get("sources") {
        out.push((
            "sources".to_owned(),
            Value::Array(
                sources
                    .iter()
                    .map(|s| provenance_fields(s, include_quotes))
                    .collect(),
            ),
        ));
    }
    if let Some(val) = fm.get("tags") {
        out.push(("tags".to_owned(), val.clone()));
    }
    Value::Object(out.into_iter().collect())
}

fn provenance_fields(src: &Value, include_quote: bool) -> Value {
    let mut out: Vec<(String, Value)> = Vec::new();
    let mut keys = vec![
        "sessionKey",
        "turnId",
        "observedAt",
        "charStart",
        "charEnd",
        "kind",
        "id",
        "url",
        "title",
        "author",
        "channel",
    ];
    if include_quote {
        keys.push("quote");
    }
    for key in keys {
        if let Some(val) = src.get(key) {
            out.push((key.to_owned(), val.clone()));
        }
    }
    Value::Object(out.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bfm_core::types::MemoryCategory;

    #[test]
    fn quotes_travel_only_when_permitted() {
        let mut fm = MemoryFrontmatter::new(
            "mem-1",
            MemoryCategory::Fact,
            "2026-01-01T00:00:00.000Z",
            "2026-01-01T00:00:00.000Z",
            "t",
            "main",
        );
        let src = serde_json::from_str::<Value>(
            r#"[{"sessionKey":"s","observedAt":"o","charStart":1,"charEnd":2,"quote":"q"}]"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        fm.set("sources", src);
        let with = memory_fields(&fm, true).to_string();
        let without = memory_fields(&fm, false).to_string();
        assert!(with.contains("\"quote\":\"q\""));
        assert!(!without.contains("quote"));
        assert!(without.contains("\"charEnd\":2"));
    }
}

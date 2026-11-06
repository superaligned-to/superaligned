use memory_core::js_json::JsonValue;
use memory_core::types::MemoryFrontmatter;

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

pub fn memory_fields(fm: &MemoryFrontmatter, include_quotes: bool) -> JsonValue {
    let mut out: Vec<(String, JsonValue)> = Vec::new();
    for key in KEYS {
        if let Some(val) = fm.get(key) {
            out.push((key.to_owned(), val.clone()));
        }
    }
    if let Some(val) = fm.get("recurrence") {
        out.push(("recurrence".to_owned(), val.clone()));
    }
    if let Some(JsonValue::Array(sources)) = fm.get("sources") {
        out.push((
            "sources".to_owned(),
            JsonValue::Array(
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
    JsonValue::Object(out)
}

fn provenance_fields(src: &JsonValue, include_quote: bool) -> JsonValue {
    let mut out: Vec<(String, JsonValue)> = Vec::new();
    let mut keys = vec!["sessionKey", "observedAt", "charStart", "charEnd"];
    if include_quote {
        keys.push("quote");
    }
    for key in keys {
        if let Some(val) = src.get(key) {
            out.push((key.to_owned(), val.clone()));
        }
    }
    JsonValue::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use memory_core::types::MemoryCategory;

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
        let src = JsonValue::from_json_str(
            r#"[{"sessionKey":"s","observedAt":"o","charStart":1,"charEnd":2,"quote":"q"}]"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        fm.set("sources", src);
        let with = memory_fields(&fm, true).to_json_string();
        let without = memory_fields(&fm, false).to_json_string();
        assert!(with.contains("\"quote\":\"q\""));
        assert!(!without.contains("quote"));
        assert!(without.contains("\"charEnd\":2"));
    }
}

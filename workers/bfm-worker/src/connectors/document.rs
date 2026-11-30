use std::collections::BTreeMap;

use serde_json::json;

use crate::connectors::Unit;

pub const SOURCE: &str = "document-import";
pub const MAX_CHUNK_CHARS: usize = 4_000;

#[must_use]
pub fn units(path: &str, text: &str, at: &str, max_chars: usize) -> Vec<Unit> {
    let chunks = chunk_text(text, max_chars);
    let n = chunks.len();
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, content)| Unit {
            source: SOURCE,
            session_key: format!("doc:{path}"),
            observation_id: if n <= 1 {
                path.to_owned()
            } else {
                format!("{path}#chunk-{i}")
            },
            role: "document".to_owned(),
            content,
            at: at.to_owned(),
            workspace: None,
            record_source_turn: false,
            document_ref: Some(path.to_owned()),
            provenance: BTreeMap::from([
                ("source".to_owned(), json!("document")),
                ("document_ref".to_owned(), json!(path)),
                ("chunk_index".to_owned(), json!(i)),
                ("chunk_count".to_owned(), json!(n)),
            ]),
        })
        .collect()
}

#[must_use]
pub fn chunk_text(text: &str, max_chars: usize) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let limit = max_chars.max(1);
    if trimmed.chars().count() <= limit {
        return vec![trimmed.to_owned()];
    }

    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;

    for para in trimmed.split("\n\n") {
        let p = para.trim();
        if p.is_empty() {
            continue;
        }
        let p_len = p.chars().count();
        if p_len > limit {
            if !current.is_empty() {
                chunks.push(std::mem::take(&mut current));
                current_len = 0;
            }
            let mut buf = String::new();
            let mut count = 0usize;
            for ch in p.chars() {
                if count >= limit {
                    chunks.push(std::mem::take(&mut buf));
                    count = 0;
                }
                buf.push(ch);
                count += 1;
            }
            if !buf.is_empty() {
                chunks.push(buf);
            }
            continue;
        }
        let sep_len = if current.is_empty() { 0 } else { 2 };
        if current_len + sep_len + p_len > limit {
            chunks.push(std::mem::take(&mut current));
            current_len = 0;
        }
        if !current.is_empty() {
            current.push_str("\n\n");
            current_len += 2;
        }
        current.push_str(p);
        current_len += p_len;
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_document_splits_on_paragraphs_with_chunk_ids_and_provenance() {
        let us = units(
            "runbooks/payments.md",
            "First paragraph about payments-api.\n\nSecond paragraph about failover steps.",
            "2026-11-27T12:00:00Z",
            40,
        );
        assert_eq!(us.len(), 2);
        assert_eq!(us[0].observation_id, "runbooks/payments.md#chunk-0");
        assert_eq!(us[1].observation_id, "runbooks/payments.md#chunk-1");
        assert!(!us[0].record_source_turn);
        assert_eq!(us[0].document_ref.as_deref(), Some("runbooks/payments.md"));
        assert_eq!(us[0].session_key, "doc:runbooks/payments.md");
        assert_eq!(us[1].provenance.get("chunk_count"), Some(&json!(2)));
    }

    #[test]
    fn a_short_document_is_one_unit_named_by_its_path() {
        let us = units(
            "notes.md",
            "Restart the gateway first.",
            "t",
            MAX_CHUNK_CHARS,
        );
        assert_eq!(us.len(), 1);
        assert_eq!(us[0].observation_id, "notes.md");
        assert!(units("empty.md", "  \n ", "t", MAX_CHUNK_CHARS).is_empty());
    }
}

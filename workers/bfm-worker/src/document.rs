pub const MAX_CHUNK_CHARS: usize = 4_000;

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
    fn a_long_document_splits_on_paragraphs() {
        let text = "First paragraph about payments-api.\n\nSecond paragraph about failover steps.";
        assert_eq!(
            chunk_text(text, 40),
            [
                "First paragraph about payments-api.",
                "Second paragraph about failover steps."
            ]
        );
        assert_eq!(
            chunk_text("Restart the gateway first.", MAX_CHUNK_CHARS).len(),
            1
        );
        assert!(chunk_text("  \n ", MAX_CHUNK_CHARS).is_empty());
        assert_eq!(chunk_text(&"x".repeat(25), 10).len(), 3);
    }
}

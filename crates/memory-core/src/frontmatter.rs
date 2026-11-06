//! Memory file frontmatter: `key: <JSON value>` inside `---` fences.
//!
//! JSON is a YAML subset, so the result is valid YAML that any reader can
//! parse, while the writer avoids hand-rolling block sequences, quoting rules
//! and escape handling — the three places a bespoke serialiser goes wrong.
//! Keys are sorted so two records with the same fields serialise identically
//! regardless of construction order, which is what makes the content hash
//! stable.
//!
//! The byte contract with the Node writer is exact: same fence, one
//! `key: <compact JSON>` line per field in key order, one blank line, the body
//! with its trailing whitespace trimmed, one final newline. `frontmatter.rs`
//! in the TypeScript tree is the reference; `fixtures/store/frontmatter-shapes.json`
//! records what it wrote and a Rust lane compares against those bytes.

use crate::js_json::JsonValue;
use crate::js_text::{js_trim, js_trim_end};
use crate::types::{MemoryFrontmatter, REQUIRED_FIELDS};

pub const FENCE: &str = "---";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrontmatterParseError {
    MissingOpeningFence,
    UnclosedFence,
    MalformedLine { line: String },
    MalformedValue { key: String, raw_value: String },
    MissingRequiredField { field: &'static str },
}

impl std::fmt::Display for FrontmatterParseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrontmatterParseError::MissingOpeningFence => {
                formatter.write_str("memory file does not open with a frontmatter fence")
            }
            FrontmatterParseError::UnclosedFence => {
                formatter.write_str("frontmatter fence is not closed")
            }
            FrontmatterParseError::MalformedLine { line } => {
                write!(formatter, "malformed frontmatter line: {line}")
            }
            FrontmatterParseError::MalformedValue { key, raw_value } => {
                write!(formatter, "malformed value for key \"{key}\": {raw_value}")
            }
            FrontmatterParseError::MissingRequiredField { field } => {
                write!(
                    formatter,
                    "frontmatter is missing required field \"{field}\""
                )
            }
        }
    }
}

impl std::error::Error for FrontmatterParseError {}

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedMemory {
    pub frontmatter: MemoryFrontmatter,
    pub content: String,
}

/// The block itself: fence, sorted `key: <JSON>` lines, fence.
///
/// Key order is the field map's own order, which is byte order; the Node
/// writer sorts with `<` (UTF-16 code units). The two agree on every key
/// either writer emits — they differ only for astral-plane characters in a
/// key, which no frontmatter key has.
#[must_use]
pub fn serialize_frontmatter(frontmatter: &MemoryFrontmatter) -> String {
    let mut lines = vec![FENCE.to_owned()];
    for (key, value) in frontmatter.entries() {
        lines.push(format!("{key}: {}", value.to_json_string()));
    }
    lines.push(FENCE.to_owned());
    lines.join("\n")
}

#[must_use]
pub fn serialize_memory(frontmatter: &MemoryFrontmatter, content: &str) -> String {
    format!(
        "{}\n\n{}\n",
        serialize_frontmatter(frontmatter),
        js_trim_end(content)
    )
}

pub fn parse_memory(raw: &str) -> Result<ParsedMemory, FrontmatterParseError> {
    // A byte-order mark before the fence is tolerated; only the leading one.
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let lines: Vec<&str> = text.split('\n').collect();

    let first = lines.first().copied().unwrap_or("");
    if js_trim(first) != FENCE {
        return Err(FrontmatterParseError::MissingOpeningFence);
    }

    let mut end = None;
    for (index, line) in lines.iter().enumerate().skip(1) {
        if js_trim(line) == FENCE {
            end = Some(index);
            break;
        }
    }
    let Some(end) = end else {
        return Err(FrontmatterParseError::UnclosedFence);
    };

    let mut entries = Vec::new();
    for line in &lines[1..end] {
        if js_trim(line).is_empty() {
            continue;
        }
        let Some(separator) = line.find(':') else {
            return Err(FrontmatterParseError::MalformedLine {
                line: (*line).to_owned(),
            });
        };
        if separator == 0 {
            return Err(FrontmatterParseError::MalformedLine {
                line: (*line).to_owned(),
            });
        }
        let key = js_trim(&line[..separator]).to_owned();
        let raw_value = js_trim(&line[separator + 1..]);
        match JsonValue::from_json_str(raw_value) {
            Ok(value) => entries.push((key, value)),
            Err(_) => {
                return Err(FrontmatterParseError::MalformedValue {
                    key,
                    raw_value: raw_value.to_owned(),
                });
            }
        }
    }

    let frontmatter = MemoryFrontmatter::from_entries(entries);
    for field in REQUIRED_FIELDS {
        let present = frontmatter
            .get(field)
            .and_then(JsonValue::as_str)
            .is_some_and(|text| !text.is_empty());
        if !present {
            return Err(FrontmatterParseError::MissingRequiredField { field });
        }
    }

    let body = lines[end + 1..].join("\n");
    let content = js_trim(&body);
    Ok(ParsedMemory {
        frontmatter,
        content: content.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::MemoryCategory;

    fn base() -> MemoryFrontmatter {
        MemoryFrontmatter::new(
            "mem-1",
            MemoryCategory::Fact,
            "2026-03-01T00:00:00.000Z",
            "2026-03-01T00:00:00.000Z",
            "test",
            "default",
        )
    }

    fn parsed(raw: &str) -> ParsedMemory {
        match parse_memory(raw) {
            Ok(parsed) => parsed,
            Err(error) => panic!("expected a parse, got: {error}"),
        }
    }

    fn error_of(raw: &str) -> FrontmatterParseError {
        match parse_memory(raw) {
            Ok(_) => panic!("expected a parse error for: {raw:?}"),
            Err(error) => error,
        }
    }

    #[test]
    fn keys_serialise_in_sorted_order() {
        let mut frontmatter = base();
        frontmatter.set("tags", JsonValue::Array(vec!["x".into()]));
        frontmatter.set("confidence", 0.5);
        let serialised = serialize_frontmatter(&frontmatter);
        let keys: Vec<&str> = serialised
            .split('\n')
            .skip(1)
            .take_while(|line| *line != FENCE)
            .map(|line| &line[..line.find(':').unwrap_or(0)])
            .collect();
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        assert_eq!(keys, sorted);
        assert_eq!(keys.first(), Some(&"category"));
        assert_eq!(keys.last(), Some(&"updated"));
    }

    #[test]
    fn the_agent_tag_serialises_as_its_own_line_and_parses_back() {
        let mut frontmatter = base();
        frontmatter.set("agent", "laptop/claude-code");
        let tagged = serialize_memory(&frontmatter, "body");
        assert!(tagged.contains("\nagent: \"laptop/claude-code\"\n"));
        assert_eq!(
            parsed(&tagged)
                .frontmatter
                .get("agent")
                .and_then(JsonValue::as_str),
            Some("laptop/claude-code")
        );

        let plain = serialize_memory(&base(), "body");
        assert!(!plain.contains("agent"));
        assert!(parsed(&plain).frontmatter.get("agent").is_none());
    }

    #[test]
    fn absent_optional_fields_are_omitted_not_emitted_as_null() {
        let out = serialize_frontmatter(&base());
        assert!(!out.contains("invalid_at"));
        assert!(!out.contains("supersededBy"));
        assert!(!out.contains("null"));
    }

    #[test]
    fn a_value_containing_a_colon_a_leading_dash_and_a_newline_round_trips() {
        let nasty = "note: - dashed\nsecond line\twith tab";
        let mut frontmatter = base();
        frontmatter.set("source", nasty);
        let raw = serialize_memory(&frontmatter, "body");
        assert_eq!(
            parsed(&raw)
                .frontmatter
                .get("source")
                .and_then(JsonValue::as_str),
            Some(nasty)
        );
    }

    #[test]
    fn quotes_backslashes_and_unicode_round_trip() {
        let nasty = "he said \"hi\" \\ 日本語 — ✓";
        let mut frontmatter = base();
        frontmatter.set("source", nasty);
        let raw = serialize_memory(&frontmatter, "body");
        assert_eq!(
            parsed(&raw)
                .frontmatter
                .get("source")
                .and_then(JsonValue::as_str),
            Some(nasty)
        );
    }

    #[test]
    fn nested_objects_and_arrays_round_trip() {
        let mut frontmatter = base();
        frontmatter.set(
            "structuredAttributes",
            JsonValue::from_json_str(r#"{"city":"NYC","country":"US"}"#)
                .unwrap_or_else(|error| panic!("fixture value failed to parse: {error}")),
        );
        frontmatter.set(
            "importance",
            JsonValue::from_json_str(r#"{"score":0.8,"level":"high","reasons":["decision"]}"#)
                .unwrap_or_else(|error| panic!("fixture value failed to parse: {error}")),
        );
        frontmatter.set(
            "tags",
            JsonValue::from_json_str(r#"["a","b"]"#)
                .unwrap_or_else(|error| panic!("fixture value failed to parse: {error}")),
        );
        let round_tripped = serialise_again(&serialize_memory(&frontmatter, "body"));
        assert_eq!(
            round_tripped
                .get("structuredAttributes")
                .map(JsonValue::to_json_string),
            Some("{\"city\":\"NYC\",\"country\":\"US\"}".to_owned())
        );
        assert_eq!(
            round_tripped
                .get("importance")
                .map(JsonValue::to_json_string),
            Some("{\"score\":0.8,\"level\":\"high\",\"reasons\":[\"decision\"]}".to_owned())
        );
        assert_eq!(
            round_tripped.get("tags").map(JsonValue::to_json_string),
            Some("[\"a\",\"b\"]".to_owned())
        );
    }

    fn serialise_again(raw: &str) -> MemoryFrontmatter {
        parsed(raw).frontmatter
    }

    #[test]
    fn body_content_survives_exactly_including_internal_blank_lines() {
        let body = "first\n\nsecond\n\nthird";
        assert_eq!(parsed(&serialize_memory(&base(), body)).content, body);
    }

    #[test]
    fn a_trailing_whitespace_body_is_written_trimmed_and_reads_back_trimmed() {
        let raw = serialize_memory(&base(), "body   \n\n");
        assert!(raw.ends_with("\n\nbody\n"));
        assert_eq!(parsed(&raw).content, "body");
    }

    #[test]
    fn an_empty_body_round_trips() {
        let raw = serialize_memory(&base(), "");
        assert_eq!(raw, format!("{}\n\n\n", serialize_frontmatter(&base())));
        assert_eq!(parsed(&raw).content, "");
    }

    #[test]
    fn a_missing_opening_fence_raises_rather_than_returning_a_partial_record() {
        assert_eq!(
            error_of("id: mem-1\n---\nbody"),
            FrontmatterParseError::MissingOpeningFence
        );
        assert_eq!(error_of(""), FrontmatterParseError::MissingOpeningFence);
    }

    #[test]
    fn a_fence_ahead_of_the_first_line_still_opens_the_block() {
        // `lines[0].trim() === "---"` is the whole opening rule: leading
        // whitespace on the fence is fine.
        let raw = "  ---  \nid: \"mem-1\"\ncategory: \"fact\"\ncreated: \"t\"\nupdated: \"t\"\nsource: \"s\"\nnamespace: \"n\"\n---\nbody";
        assert_eq!(parsed(raw).frontmatter.id(), Some("mem-1"));
    }

    #[test]
    fn an_unclosed_fence_raises() {
        assert_eq!(
            error_of("---\nid: \"mem-1\"\nbody"),
            FrontmatterParseError::UnclosedFence
        );
    }

    #[test]
    fn a_malformed_value_raises_and_names_the_key() {
        let error = error_of("---\nid: \"mem-1\"\ncategory: {oops\n---\nbody");
        assert_eq!(
            error.to_string(),
            "malformed value for key \"category\": {oops"
        );
    }

    #[test]
    fn a_line_without_a_separator_or_starting_with_one_is_malformed() {
        assert_eq!(
            error_of("---\nid: \"mem-1\"\noops\n---\nbody").to_string(),
            "malformed frontmatter line: oops"
        );
        assert_eq!(
            error_of("---\n: value\n---\nbody").to_string(),
            "malformed frontmatter line: : value"
        );
    }

    #[test]
    fn a_missing_required_field_raises_and_names_it() {
        let error = error_of("---\nid: \"mem-1\"\ncategory: \"fact\"\n---\nbody");
        assert_eq!(
            error.to_string(),
            "frontmatter is missing required field \"created\""
        );
        assert_eq!(
            error,
            FrontmatterParseError::MissingRequiredField { field: "created" }
        );
    }

    #[test]
    fn a_non_string_or_empty_required_field_counts_as_missing() {
        for raw in [
            "---\nid: 42\ncategory: \"fact\"\ncreated: \"t\"\nupdated: \"t\"\nsource: \"s\"\nnamespace: \"n\"\n---\nbody",
            "---\nid: \"\"\ncategory: \"fact\"\ncreated: \"t\"\nupdated: \"t\"\nsource: \"s\"\nnamespace: \"n\"\n---\nbody",
            "---\nid: null\ncategory: \"fact\"\ncreated: \"t\"\nupdated: \"t\"\nsource: \"s\"\nnamespace: \"n\"\n---\nbody",
        ] {
            assert_eq!(
                error_of(raw),
                FrontmatterParseError::MissingRequiredField { field: "id" },
                "for {raw:?}"
            );
        }
    }

    #[test]
    fn a_whitespace_only_required_field_still_passes_as_the_node_parser_has_it() {
        // The Node check is `length > 0`, so blanks pass; the port keeps that
        // rather than tightening a rule the corpus relies on.
        let raw = "---\nid: \" \"\ncategory: \"fact\"\ncreated: \"t\"\nupdated: \"t\"\nsource: \"s\"\nnamespace: \"n\"\n---\nbody";
        assert_eq!(parsed(raw).frontmatter.id(), Some(" "));
    }

    #[test]
    fn a_byte_order_mark_before_the_fence_is_tolerated() {
        let raw = format!("\u{feff}{}", serialize_memory(&base(), "body"));
        assert_eq!(parsed(&raw).frontmatter.id(), Some("mem-1"));
    }

    #[test]
    fn carriage_returns_are_tolerated_and_normalise_away_on_write() {
        let crlf = "---\r\nid: \"mem-1\"\r\ncategory: \"fact\"\r\ncreated: \"t\"\r\nupdated: \"t\"\r\nsource: \"s\"\r\nnamespace: \"n\"\r\n---\r\n\r\nbody\r\n";
        let parsed = parsed(crlf);
        assert_eq!(parsed.frontmatter.id(), Some("mem-1"));
        assert_eq!(parsed.content, "body");
        let rewritten = serialize_memory(&parsed.frontmatter, &parsed.content);
        assert!(!rewritten.contains('\r'));
    }

    #[test]
    fn blank_lines_inside_the_fence_are_skipped() {
        let raw = "---\n\nid: \"mem-1\"\n\ncategory: \"fact\"\ncreated: \"t\"\nupdated: \"t\"\nsource: \"s\"\nnamespace: \"n\"\n\n---\nbody";
        assert_eq!(parsed(raw).frontmatter.id(), Some("mem-1"));
    }

    #[test]
    fn a_repeated_key_takes_the_last_value() {
        let raw = "---\nid: \"mem-1\"\nid: \"mem-2\"\ncategory: \"fact\"\ncreated: \"t\"\nupdated: \"t\"\nsource: \"s\"\nnamespace: \"n\"\n---\nbody";
        assert_eq!(parsed(raw).frontmatter.id(), Some("mem-2"));
    }

    #[test]
    fn a_null_value_parses_keeps_its_key_and_re_serialises_as_null() {
        let mut frontmatter = base();
        frontmatter.set("supersededBy", JsonValue::Null);
        let raw = serialize_memory(&frontmatter, "body");
        assert!(raw.contains("\nsupersededBy: null\n"));
        let parsed = parsed(&raw);
        assert!(parsed.frontmatter.superseded_by().is_none());
        assert_eq!(
            parsed.frontmatter.get("supersededBy"),
            Some(&JsonValue::Null)
        );
    }

    #[test]
    fn the_retired_heat_and_decay_fields_parse_and_survive_a_re_serialise_round_trip() {
        // A file the previous writer left: the keys are gone from the type,
        // but an older record still carries them and must not lose its body or
        // its values.
        let raw = "---\ncategory: \"fact\"\ncreated: \"2026-03-01T00:00:00.000Z\"\ndecayScore: 0.17\nheatScore: 0.42\nid: \"mem-1\"\nnamespace: \"default\"\nsource: \"test\"\nupdated: \"2026-03-01T00:00:00.000Z\"\n---\n\nbody\n";
        let first = parsed(raw);
        assert_eq!(
            first
                .frontmatter
                .get("heatScore")
                .and_then(JsonValue::as_f64),
            Some(0.42)
        );
        assert_eq!(
            first
                .frontmatter
                .get("decayScore")
                .and_then(JsonValue::as_f64),
            Some(0.17)
        );

        let again = serialize_memory(&first.frontmatter, &first.content);
        assert!(again.contains("\nheatScore: 0.42\n"));
        assert!(again.contains("\ndecayScore: 0.17\n"));
        assert_eq!(parsed(&again).content, "body");
    }

    #[test]
    fn an_integer_valued_confidence_writes_the_way_javascript_writes_it() {
        let mut frontmatter = base();
        frontmatter.set("confidence", 1.0);
        let out = serialize_frontmatter(&frontmatter);
        assert!(out.contains("\nconfidence: 1\n"), "{out}");
        assert!(!out.contains("1.0"));
    }

    #[test]
    fn the_writer_is_a_fixed_point_of_the_reader() {
        let mut frontmatter = base();
        frontmatter.set("valid_at", "2026-03-01T00:00:00.000Z");
        frontmatter.set("tags", JsonValue::Array(vec!["a".into(), "b".into()]));
        frontmatter.set(
            "importance",
            JsonValue::from_json_str(r#"{"score":0.8,"level":"high","reasons":["decision"]}"#)
                .unwrap_or_else(|error| panic!("fixture value failed to parse: {error}")),
        );
        let first = serialize_memory(&frontmatter, "body\n\nwith blanks   ");
        let parsed = parsed(&first);
        let second = serialize_memory(&parsed.frontmatter, &parsed.content);
        assert_eq!(first, second);
    }
}

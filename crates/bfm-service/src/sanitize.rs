//! Credential screening and operator never-store rules.
//!
//! A credential pasted into a conversation would otherwise be extracted as a
//! durable fact, written to plaintext markdown, sent to a third-party embedding
//! endpoint and re-injected into future prompts; this runs before both the
//! storage write and the embedding call.
//!
//! Patterns are high-confidence shapes only. A loose matcher here silently
//! drops real memories, which is the failure nobody notices. The shapes are
//! compiled once; each shape's example is asserted in the unit tests.

use std::sync::LazyLock;

use bfm_core::types::MemoryFrontmatter;
use regex::{Regex, RegexBuilder};
use serde_json::{Map, Value};

/// Compiles an operator-supplied pattern: always case-insensitive, Rust regex
/// syntax. Look-around and backreferences are refused.
pub fn operator_regex(src: &str) -> Result<Regex, String> {
    RegexBuilder::new(src)
        .case_insensitive(true)
        .build()
        .map_err(|err| err.to_string())
}

/// One matched credential shape. The excerpt names the shape and its first
/// characters, never the secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialMatch {
    pub kind: String,
    pub excerpt: String,
}

/// The built-in shapes in evaluation order, with the Node flags. Most are
/// `u`; the two prose-shaped ones carry `i`.
const SHAPES: [(&str, &str, bool); 12] = [
    (
        "private-key-block",
        "-----BEGIN [A-Z ]*PRIVATE KEY-----",
        false,
    ),
    ("openai-key", "\\bsk-[A-Za-z0-9_-]{20,}\\b", false),
    ("anthropic-key", "\\bsk-ant-[A-Za-z0-9_-]{20,}\\b", false),
    (
        "github-token",
        "\\b(ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{30,}\\b",
        false,
    ),
    ("github-pat", "\\bgithub_pat_[A-Za-z0-9_]{30,}\\b", false),
    ("aws-access-key", "\\b(AKIA|ASIA)[0-9A-Z]{16}\\b", false),
    ("slack-token", "\\bxox[abprs]-[A-Za-z0-9-]{10,}\\b", false),
    ("google-api-key", "\\bAIza[0-9A-Za-z_-]{35}\\b", false),
    (
        "jwt",
        "\\beyJ[A-Za-z0-9_-]{10,}\\.eyJ[A-Za-z0-9_-]{10,}\\.[A-Za-z0-9_-]{10,}\\b",
        false,
    ),
    (
        "bearer-header",
        "\\bAuthorization:\\s*Bearer\\s+\\S{16,}",
        true,
    ),
    ("memory-token", "\\b(?:mn|nr)_[0-9a-f]{40,}\\b", false),
    (
        "url-with-password",
        "\\b[a-z][a-z0-9+.-]*:\\/\\/[^\\s:@/]+:[^\\s@/]{4,}@",
        true,
    ),
];

static SHAPE_RES: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    SHAPES
        .iter()
        .map(|(kind, src, icase)| {
            let re = RegexBuilder::new(src)
                .case_insensitive(*icase)
                .build()
                .unwrap_or_else(|err| panic!("credential shape {kind}: {err}"));
            (*kind, re)
        })
        .collect()
});

/// Every built-in shape that matches `content`, first match per shape.
#[must_use]
pub fn find_credentials(content: &str) -> Vec<CredentialMatch> {
    SHAPE_RES
        .iter()
        .filter_map(|(kind, re)| {
            re.find(content).map(|m| CredentialMatch {
                kind: (*kind).to_owned(),
                excerpt: excerpt_of(m.as_str()),
            })
        })
        .collect()
}

fn excerpt_of(matched: &str) -> String {
    let mut excerpt = String::new();
    let mut units = 0;
    for c in matched.chars() {
        units += c.len_utf16();
        if units > 6 {
            break;
        }
        excerpt.push(c);
    }
    format!("{excerpt}\u{2026}")
}

/// One operator rule: a compiled pattern and its source, which appears in
/// refusals and log details.
#[derive(Clone, Debug)]
pub struct NeverStoreRule {
    pub pattern: Regex,
    pub source: String,
}

/// A refused operator pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NeverStoreError {
    message: String,
}

impl NeverStoreError {
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for NeverStoreError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for NeverStoreError {}

/// `parseNeverStore`: one pattern per line, `#` comments, blank lines
/// skipped. An unparseable line is refused rather than skipped: a rule the
/// operator believes is active but which never matches is worse than a
/// startup failure.
pub fn parse_never_store(text: &str) -> Result<Vec<NeverStoreRule>, NeverStoreError> {
    let mut rules = Vec::new();
    for (index, raw) in text.split('\n').enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let rule = never_store_rule(line).map_err(|error| NeverStoreError {
            message: format!(
                "never-store pattern on line {} is not a valid regex: {}",
                index + 1,
                error
            ),
        })?;
        rules.push(rule);
    }
    Ok(rules)
}

/// One rule from one source line; `parse_never_store` and the settings write
/// wrap the engine detail.
pub fn never_store_rule(source: &str) -> Result<NeverStoreRule, String> {
    Ok(NeverStoreRule {
        pattern: operator_regex(source)?,
        source: source.to_owned(),
    })
}

/// `compileNeverStore`: the settings write path's view of the same rules,
/// with the `never_store_patterns[i]` index in the message.
pub fn compile_never_store(patterns: &[String]) -> Result<Vec<NeverStoreRule>, NeverStoreError> {
    patterns
        .iter()
        .enumerate()
        .map(|(index, source)| {
            never_store_rule(source).map_err(|error| NeverStoreError {
                message: format!(
                    "never_store_patterns[{index}] is not a valid regex: {}",
                    error
                ),
            })
        })
        .collect()
}

/// `screenContent`: the store verdict, with the reason naming the shape or
/// rule and never the value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrubVerdict {
    pub store: bool,
    pub reason: Option<String>,
}

#[must_use]
pub fn screen_content(content: &str, never_store: &[NeverStoreRule]) -> ScrubVerdict {
    let credentials = find_credentials(content);
    if !credentials.is_empty() {
        let kinds: Vec<&str> = credentials.iter().map(|c| c.kind.as_str()).collect();
        return ScrubVerdict {
            store: false,
            reason: Some(format!("credential shape: {}", kinds.join(", "))),
        };
    }
    for rule in never_store {
        if rule.pattern.is_match(content) {
            return ScrubVerdict {
                store: false,
                reason: Some(format!("never-store rule: {}", rule.source)),
            };
        }
    }
    ScrubVerdict {
        store: true,
        reason: None,
    }
}

/// Recursively screens every string (including object keys) inside a JSON [`Value`].
#[must_use]
pub fn screen_value(value: &Value, never_store: &[NeverStoreRule]) -> ScrubVerdict {
    match value {
        Value::String(text) => screen_content(text, never_store),
        Value::Array(items) => {
            for item in items {
                let verdict = screen_value(item, never_store);
                if !verdict.store {
                    return verdict;
                }
            }
            ScrubVerdict {
                store: true,
                reason: None,
            }
        }
        Value::Object(map) => screen_map(map, never_store),
        Value::Null | Value::Bool(_) | Value::Number(_) => ScrubVerdict {
            store: true,
            reason: None,
        },
    }
}

fn screen_map(map: &Map<String, Value>, never_store: &[NeverStoreRule]) -> ScrubVerdict {
    for (key, value) in map {
        let key_verdict = screen_content(key, never_store);
        if !key_verdict.store {
            return key_verdict;
        }
        let val_verdict = screen_value(value, never_store);
        if !val_verdict.store {
            return val_verdict;
        }
    }
    ScrubVerdict {
        store: true,
        reason: None,
    }
}

/// Screens `content` and every string property in `frontmatter` (keys and values).
#[must_use]
pub fn screen_frontmatter_and_content(
    content: &str,
    frontmatter: &MemoryFrontmatter,
    never_store: &[NeverStoreRule],
) -> ScrubVerdict {
    let content_verdict = screen_content(content, never_store);
    if !content_verdict.store {
        return content_verdict;
    }
    for (key, value) in frontmatter.entries() {
        let key_verdict = screen_content(key, never_store);
        if !key_verdict.store {
            return key_verdict;
        }
        let val_verdict = screen_value(value, never_store);
        if !val_verdict.store {
            return val_verdict;
        }
    }
    ScrubVerdict {
        store: true,
        reason: None,
    }
}

/// Screens an edge's `kind` and every key/value in its `properties`.
#[must_use]
pub fn screen_edge_properties(
    kind: &str,
    properties: &Map<String, Value>,
    never_store: &[NeverStoreRule],
) -> ScrubVerdict {
    let kind_verdict = screen_content(kind, never_store);
    if !kind_verdict.store {
        return kind_verdict;
    }
    screen_map(properties, never_store)
}

/// Returns true when `haystack` contains an erased node id or matches/contains
/// a non-empty erased content/key needle (requiring exact equality for very
/// short strings to avoid spurious redaction).
pub(crate) fn text_matches_erased(haystack: &str, ids: &[String], needles: &[String]) -> bool {
    ids.iter()
        .any(|id| !id.is_empty() && haystack.contains(id.as_str()))
        || needles.iter().any(|needle| {
            !needle.is_empty()
                && (haystack == needle || (needle.len() >= 4 && haystack.contains(needle.as_str())))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(source: &str) -> NeverStoreRule {
        never_store_rule(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn every_shape_matches_and_excerpts_its_example() {
        let cases: [(&str, &str); 12] = [
            ("private-key-block", "x -----BEGIN RSA PRIVATE KEY----- y"),
            ("openai-key", "key sk-abcdefghij0123456789xy end"),
            ("anthropic-key", "key sk-ant-abcdefghij0123456789xy end"),
            ("github-token", &format!("x ghp_{} y", "a".repeat(36))),
            ("github-pat", &format!("x github_pat_{} y", "a".repeat(30))),
            ("aws-access-key", "id AKIAIOSFODNN7EXAMPLE done"),
            ("slack-token", "xoxb-1234567890"),
            ("google-api-key", "AIzaSyA1234567890abcdefghijklmnopqrstuv"),
            (
                "jwt",
                "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abcdefghij",
            ),
            ("bearer-header", "authorization: Bearer abcdefghijklmnop"),
            ("memory-token", &format!("mn_{} x", "a".repeat(40))),
            ("url-with-password", "postgres://user:hunter2@host/db"),
        ];
        for (kind, content) in cases {
            let found = find_credentials(content);
            let hit = found
                .iter()
                .find(|entry| entry.kind == kind)
                .unwrap_or_else(|| panic!("{kind} did not match: {found:?}"));
            assert!(hit.excerpt.ends_with('\u{2026}'), "{kind}");
            assert!(hit.excerpt.chars().count() <= 7, "{kind}: {}", hit.excerpt);
            assert!(
                !hit.excerpt.contains("hunter2"),
                "the excerpt never carries the secret"
            );
        }
    }

    #[test]
    fn screening_refuses_credentials_then_rules_in_order() {
        let rule = rule("secret_\\d+");
        let verdict = screen_content("say secret_123", std::slice::from_ref(&rule));
        assert!(!verdict.store);
        assert_eq!(
            verdict.reason.as_deref(),
            Some("never-store rule: secret_\\d+")
        );
        // A credential wins over a rule when both match: shapes are checked
        // first, exactly as Node orders them.
        let verdict = screen_content(
            "sk-abcdefghij0123456789xy and secret_123",
            std::slice::from_ref(&rule),
        );
        assert_eq!(
            verdict.reason.as_deref(),
            Some("credential shape: openai-key")
        );
        assert!(screen_content("nothing here", &[]).store);
    }

    #[test]
    fn parsing_skips_comments_and_refuses_bad_lines() {
        let rules = match parse_never_store("# a comment\n\n  secret_\\d+  \n") {
            Ok(rules) => rules,
            Err(error) => panic!("{error}"),
        };
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].source, "secret_\\d+");
        assert!(rules[0].pattern.is_match("secret_42"));
        let error = match parse_never_store("\n(\n") {
            Err(error) => error,
            Ok(_) => panic!("refused"),
        };
        assert!(
            error
                .message()
                .starts_with("never-store pattern on line 2 is not a valid regex: "),
            "{}",
            error.message()
        );
    }

    #[test]
    fn compile_never_store_names_the_index() {
        let error = match compile_never_store(&["fine".to_owned(), "(".to_owned()]) {
            Err(error) => error,
            Ok(_) => panic!("refused"),
        };
        assert!(
            error
                .message()
                .starts_with("never_store_patterns[1] is not a valid regex: "),
            "{}",
            error.message()
        );
        assert!(never_store_rule("(?=x)").is_err());
    }

    #[test]
    fn screen_value_and_edge_properties_catch_nested_credentials_and_rules() {
        let rule = rule("forbidden_token");
        let rules = std::slice::from_ref(&rule);

        let nested = serde_json::json!({
            "structuredAttributes": {
                "api_key": "sk-abcdefghij0123456789xy"
            }
        });
        let v = screen_value(&nested, rules);
        assert!(!v.store);
        assert_eq!(v.reason.as_deref(), Some("credential shape: openai-key"));

        let in_key = serde_json::json!({
            "forbidden_token": "harmless"
        });
        let v = screen_value(&in_key, rules);
        assert!(!v.store);
        assert_eq!(
            v.reason.as_deref(),
            Some("never-store rule: forbidden_token")
        );

        let mut edge_props = Map::new();
        edge_props.insert(
            "note".to_owned(),
            Value::String("postgres://user:hunter2@host/db".to_owned()),
        );
        let v = screen_edge_properties("related", &edge_props, rules);
        assert!(!v.store);
        assert_eq!(
            v.reason.as_deref(),
            Some("credential shape: url-with-password")
        );
    }
}

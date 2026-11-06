//! The log scrubber: credential shapes masked wherever they appear in text.
//!
//! Ported from `apps/server/src/log.ts`. log.ts's full sink and ring buffer
//! are not ported; they land with `health`/`doctor` if a caller needs them.
//! The ingest journal, the alarm state and the Telegram sender need `scrub_text`
//! and the two key rules. A value that names credential material, or a value
//! that *looks* like one, is masked before it reaches a log line, an alarm or a
//! stamped error.

use std::sync::OnceLock;

use memory_core::pattern::{Flags, Pattern};

/// The value shapes: the `mn_`/`nr_` bearer, provider keys, compact JWS, and any
/// base64url high-entropy run — which is what an authorization code, a session
/// id and a refresh token are.
const TOKEN_SHAPE: &str = "\\b(?:mn|nr)_[A-Za-z0-9_-]{8,}\\b|\\bsk-[A-Za-z0-9_-]{16,}\\b|\\beyJ[A-Za-z0-9_-]{4,}\\.[A-Za-z0-9_-]{4,}\\.[A-Za-z0-9_-]{4,}\\b|\\b[A-Za-z0-9_-]{32,}\\b";

/// A key that names credential material, masked whatever its value's shape.
const SECRET_KEY: &str = "^(?:auth)?(?:token|orization)$|^(?:api[-_]?key|secret|password|credential|bearer)$|^(?:access|refresh|id|device|user|csrf)[-_]?token$|^(?:authorization|device|user)[-_]?code$|^(?:code[-_]?verifier|client[-_]?secret|session[-_]?id|nonce|assertion|cookie|jwt|pkce)$";

/// A key that carries conversational content.
const BODY_KEY: &str = "^(body|content|text|prompt|turn|memory|assertion|quote)$";

/// A prefix is only safe to show when most of the value stays hidden.
const KEPT_PREFIX: usize = 6;

fn compiled(source: &str, flags: Flags) -> Pattern {
    Pattern::compile(source, flags)
        .unwrap_or_else(|error| panic!("the log scrubber's own pattern must compile: {error}"))
}

/// `scrubText`: every token shape replaced by its first six characters and an
/// ellipsis. The match scan is left-to-right and non-overlapping, exactly as a
/// global `replace` runs.
#[must_use]
pub fn scrub_text(text: &str) -> String {
    static PATTERN: OnceLock<Pattern> = OnceLock::new();
    let pattern = PATTERN.get_or_init(|| compiled(TOKEN_SHAPE, Flags::u()));
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut position = 0usize;
    while position <= chars.len() {
        let Some((start, end)) = pattern.find_in_chars(&chars, position) else {
            break;
        };
        out.extend(&chars[position..start]);
        let matched: String = chars[start..end].iter().collect();
        out.push_str(&mask_token(&matched));
        position = if end > start { end } else { end + 1 };
    }
    if position < chars.len() {
        out.extend(&chars[position..]);
    }
    out
}

/// `maskToken`: the kept prefix plus `…`.
#[must_use]
pub fn mask_token(token: &str) -> String {
    let prefix: String = token.chars().take(KEPT_PREFIX).collect();
    format!("{prefix}\u{2026}")
}

/// The key rule: a key that names credential material is masked whatever its
/// shape. `tokenId` and the other `…Id` audit identifiers stay readable on
/// purpose: they are the names rows are keyed by, not the material.
#[must_use]
pub fn is_secret_key(key: &str) -> bool {
    static PATTERN: OnceLock<Pattern> = OnceLock::new();
    PATTERN
        .get_or_init(|| compiled(SECRET_KEY, Flags::iu()))
        .test(key)
}

/// A key that carries conversational content (`body`, `content`, `prompt`, …).
#[must_use]
pub fn is_body_key(key: &str) -> bool {
    static PATTERN: OnceLock<Pattern> = OnceLock::new();
    PATTERN
        .get_or_init(|| compiled(BODY_KEY, Flags::iu()))
        .test(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_shapes_are_masked_with_their_prefix() {
        assert_eq!(
            scrub_text("key sk-abcdefghij0123456789xy here"),
            "key sk-abc\u{2026} here"
        );
        assert_eq!(
            scrub_text("bearer mn_0123456789abcdef0123456789abcdef01234567"),
            "bearer mn_012\u{2026}"
        );
        // A short run is not a token shape.
        assert_eq!(scrub_text("abc123"), "abc123");
        // Two shapes in one string are both masked.
        let masked =
            scrub_text("sk-abcdefghij0123456789xy and mn_0123456789abcdef0123456789abcdef01234567");
        assert_eq!(masked.matches('\u{2026}').count(), 2);
    }

    #[test]
    fn the_key_rules_name_the_shapes() {
        assert!(is_secret_key("apiKey"));
        assert!(is_secret_key("api_key"));
        assert!(is_secret_key("api-key"));
        assert!(is_secret_key("refresh_token"));
        assert!(is_secret_key("refreshtoken"));
        assert!(is_secret_key("Authorization"));
        assert!(is_secret_key("session_id"));
        assert!(!is_secret_key("tokenId"));
        assert!(!is_secret_key("namespace"));
        assert!(is_body_key("content"));
        assert!(is_body_key("quote"));
        assert!(!is_body_key("count"));
    }
}

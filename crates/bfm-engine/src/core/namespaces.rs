//! Utilities for configured namespace identifiers and their on-disk/index encodings.
//!
//! Namespace configuration and authorization decisions belong to the service
//! layer. The core authorization input is `access::AccessContext`.

pub const NAMESPACE: &str = "default";

/// A namespace set in canonical order, so two spellings of one set share a
/// cache key.
#[must_use]
pub fn namespace_set(namespaces: &[String]) -> Vec<String> {
    let mut set = namespaces.to_vec();
    set.sort();
    set.dedup();
    set
}

/// The index key for a namespace set: NUL-joined, as `namespaceSetKey` writes
/// it.
#[must_use]
pub fn namespace_set_key(set: &[String]) -> String {
    set.join("\u{0}")
}

/// Reversible on-disk encoding. A lossy sanitiser would let two distinct
/// namespaces collide onto one marker, which silently merges their state.
#[must_use]
pub fn encode_namespace(namespace: &str) -> String {
    let mut encoded = String::with_capacity(namespace.len());
    for character in namespace.chars() {
        if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
            encoded.push(character);
        } else {
            encoded.push_str(&format!("~{:04x}", u32::from(character)));
        }
    }
    encoded
}

/// The reader of `encode_namespace`.
///
/// Two properties are carried over from the Node implementation deliberately:
/// an astral character encodes to five hex digits and the decoder consumes
/// four, so it does not round-trip (the recorded case is `"🎈"`); and a
/// `~d800`-style surrogate decodes to U+FFFD here because a Rust `String`
/// cannot hold a lone surrogate. Both are defects preserved for file
/// format compatibility rather than silently corrected.
#[must_use]
pub fn decode_namespace(encoded: &str) -> String {
    let mut decoded = String::with_capacity(encoded.len());
    let mut rest = encoded;
    while let Some(index) = rest.find('~') {
        let candidate = &rest[index + 1..];
        if candidate.len() >= 4 {
            let hex = &candidate[..4];
            if hex
                .chars()
                .all(|character| matches!(character, '0'..='9' | 'a'..='f'))
            {
                decoded.push_str(&rest[..index]);
                let code_point = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32);
                decoded.push(code_point.unwrap_or('\u{fffd}'));
                rest = &candidate[4..];
                continue;
            }
        }
        decoded.push_str(&rest[..=index]);
        rest = &rest[index + 1..];
    }
    decoded.push_str(rest);
    decoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespace_set_is_sorted_and_deduplicated() {
        let namespaces = vec!["beta".to_owned(), "alpha".to_owned(), "beta".to_owned()];
        assert_eq!(namespace_set(&namespaces), ["alpha", "beta"]);
        assert_eq!(
            namespace_set_key(&namespace_set(&namespaces)),
            "alpha\u{0}beta"
        );
    }

    #[test]
    fn namespace_encoding_is_reversible_and_collision_free() {
        for namespace in ["team", "team/eu", "team eu", "team.eu", "équipe", "a~b"] {
            assert_eq!(
                decode_namespace(&encode_namespace(namespace)),
                namespace,
                "round trip failed for {namespace}"
            );
        }
        assert_ne!(encode_namespace("team/eu"), encode_namespace("team eu"));
        assert_ne!(encode_namespace("a-b"), encode_namespace("a.b"));
        assert_ne!(encode_namespace("a-b"), encode_namespace("a_b"));
        assert_eq!(encode_namespace("team/eu"), "team~002feu");
        assert_eq!(encode_namespace("équipe"), "~00e9quipe");
    }

    #[test]
    fn astral_namespaces_keep_the_legacy_lossy_round_trip() {
        // Preserved defect (see `decode_namespace`): the encoder must write
        // the same directory markers existing stores use.
        assert_eq!(encode_namespace("🎈"), "~1f388");
        assert_eq!(decode_namespace("~1f388"), "Ἰ8");
        assert_eq!(decode_namespace("~d800"), "\u{fffd}");
    }

    #[test]
    fn an_encoded_namespace_is_filesystem_safe() {
        let encoded = encode_namespace("team/eu prod.1");
        assert!(
            encoded
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "~_-".contains(character))
        );
    }
}

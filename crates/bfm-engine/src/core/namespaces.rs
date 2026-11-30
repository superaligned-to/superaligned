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
    let mut units = [0_u16; 2];
    for character in namespace.chars() {
        if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
            encoded.push(character);
        } else {
            for unit in character.encode_utf16(&mut units) {
                encoded.push_str(&format!("~{unit:04x}"));
            }
        }
    }
    encoded
}

/// The reader of `encode_namespace`.
#[must_use]
pub fn decode_namespace(encoded: &str) -> String {
    let mut decoded = String::with_capacity(encoded.len());
    let mut units: Vec<u16> = Vec::new();
    let mut rest = encoded;
    loop {
        let unit = rest
            .strip_prefix('~')
            .and_then(|tail| tail.get(..4))
            .filter(|hex| hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            .and_then(|hex| u16::from_str_radix(hex, 16).ok());
        if let Some(unit) = unit {
            units.push(unit);
            rest = &rest[5..];
            continue;
        }
        decoded.extend(
            char::decode_utf16(units.drain(..)).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)),
        );
        let Some(character) = rest.chars().next() else {
            break;
        };
        decoded.push(character);
        rest = &rest[character.len_utf8()..];
    }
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
        for namespace in [
            "team", "team/eu", "team eu", "team.eu", "équipe", "a~b", "🎈",
        ] {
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
    fn an_encoded_namespace_is_filesystem_safe() {
        let encoded = encode_namespace("team/eu prod.1");
        assert!(
            encoded
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "~_-".contains(character))
        );
    }
}

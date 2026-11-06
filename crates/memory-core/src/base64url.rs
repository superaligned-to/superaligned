//! base64url as the wire uses it: RFC 4648 §5, unpadded.
//!
//! The cursor format (`pagination.rs`) and the JOSE segments the auth surface
//! signs all use the same unpadded URL-safe alphabet. The encoder is the
//! vetted `base64` crate rather than a hand-rolled one, because of its padding
//! and alphabet variants, so it sits behind these two wrappers.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

#[must_use]
pub fn base64_url_encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Decoding refuses anything the unpadded URL-safe alphabet cannot carry,
/// including standard-alphabet `+`/`/` and padded input — which is what
/// JavaScript's `Buffer.from(text, "base64url")` accepts leniently, so callers
/// that need Node's tolerance must say so.
pub fn base64_url_decode(text: &str) -> Result<String, Base64UrlError> {
    let bytes = URL_SAFE_NO_PAD.decode(text).map_err(|_| Base64UrlError)?;
    String::from_utf8(bytes).map_err(|_| Base64UrlError)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Base64UrlError;

impl std::fmt::Display for Base64UrlError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("not unpadded base64url")
    }
}

impl std::error::Error for Base64UrlError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_alphabet_is_url_safe_and_unpadded() {
        // The recorded cursor: JSON {"key":"c","scope":"709c…"} base64url-coded.
        assert_eq!(
            base64_url_encode(br#"{"key":"c","scope":"709c79973db54bacfb5ef686"}"#),
            "eyJrZXkiOiJjIiwic2NvcGUiOiI3MDljNzk5NzNkYjU0YmFjZmI1ZWY2ODYifQ"
        );
        assert_eq!(
            base64_url_decode("eyJrZXkiOiJjIiwic2NvcGUiOiI3MDljNzk5NzNkYjU0YmFjZmI1ZWY2ODYifQ")
                .unwrap_or_default(),
            r#"{"key":"c","scope":"709c79973db54bacfb5ef686"}"#
        );
        assert!(!base64_url_encode(&[0xfb, 0xff]).contains('+'));
        assert!(!base64_url_encode(&[0xfb, 0xff]).contains('/'));
        assert!(!base64_url_encode(&[1]).contains('='), "no padding");
    }

    #[test]
    fn decoding_refuses_standard_alphabet_padding_and_non_utf8() {
        assert_eq!(base64_url_decode("++++"), Err(Base64UrlError));
        assert_eq!(
            base64_url_decode("QQ=="),
            Err(Base64UrlError),
            "padding is refused"
        );
        assert_eq!(base64_url_decode("not-base64!!"), Err(Base64UrlError));
        // A single byte 0x80 is valid base64url but not UTF-8.
        assert_eq!(base64_url_decode("gA"), Err(Base64UrlError));
    }
}

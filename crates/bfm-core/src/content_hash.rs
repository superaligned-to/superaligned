//! Content hashing: one content form, used on write, on read, and on the
//! dedup check. Mixing raw and rendered forms is how dedup silently stops
//! matching, so every caller goes through here and hashes the raw body.
//!
//! `normalize_content` trims trailing whitespace off each line, trims the whole
//! text and collapses runs of three or more newlines to two, because dedup and
//! the cache keys depend on the digest this produces.

use sha2::{Digest, Sha256};

#[must_use]
pub fn normalize_content(content: &str) -> String {
    let lines: Vec<&str> = content.split('\n').map(str::trim_end).collect();
    let joined = lines.join("\n");
    collapse_newline_runs(joined.trim())
}

#[must_use]
pub fn compute_hash(content: &str) -> String {
    let digest = Sha256::digest(normalize_content(content).as_bytes());
    const HEX: [u8; 16] = *b"0123456789abcdef";
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push(char::from(HEX[usize::from(byte >> 4)]));
        hex.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    hex
}

/// `text.replace(/\n{3,}/gu, "\n\n")`: a run of three or more newlines becomes
/// exactly two, a run of one or two is left alone.
fn collapse_newline_runs(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = 0;
    for character in text.chars() {
        if character == '\n' {
            run += 1;
            if run <= 2 {
                out.push('\n');
            }
        } else {
            run = 0;
            out.push(character);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailing_whitespace_and_blank_line_runs_normalise_away() {
        assert_eq!(normalize_content("a   \n\n\n\nb  "), "a\n\nb");
        assert_eq!(normalize_content("a\n\nb"), "a\n\nb");
        assert_eq!(normalize_content("a\n\n\nb"), "a\n\nb");
        assert_eq!(normalize_content(""), "");
        assert_eq!(normalize_content("\n\n\n"), "");
    }

    #[test]
    fn trims_unicode_whitespace() {
        assert_eq!(normalize_content("x\u{2028}\n\n\nEND  "), "x\n\nEND");
        assert_eq!(
            normalize_content("\u{feff}body\u{feff}"),
            "\u{feff}body\u{feff}"
        );
        assert_eq!(normalize_content("\u{85}bad\u{85}"), "bad");
    }

    #[test]
    fn the_empty_content_digest_is_the_sha256_of_nothing() {
        assert_eq!(
            compute_hash(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn the_same_content_hashes_identically_across_calls() {
        assert_eq!(compute_hash("port 3000"), compute_hash("port 3000"));
    }

    #[test]
    fn different_content_hashes_differently() {
        assert_ne!(compute_hash("port 3000"), compute_hash("port 4000"));
    }

    #[test]
    fn content_differing_only_in_trailing_whitespace_hashes_the_same() {
        assert_eq!(compute_hash("port 3000"), compute_hash("port 3000   \n"));
    }
}

//! Content hashing: one content form, used on write, on read, and on the
//! dedup check. Mixing raw and rendered forms is how dedup silently stops
//! matching, so every caller goes through here and hashes the raw body.
//!
//! `normalize_content` is the exact Node chain — trailing whitespace off each
//! line, the whole text trimmed, runs of three or more newlines collapsed to
//! two — with ECMAScript whitespace (`crate::js_text`), because dedup and the
//! cache keys depend on the digest this produces.

use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};

use crate::js_text::{js_trim, js_trim_end};

#[must_use]
pub fn normalize_content(content: &str) -> String {
    let lines: Vec<&str> = content.split('\n').map(js_trim_end).collect();
    let joined = lines.join("\n");
    collapse_newline_runs(js_trim(&joined))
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

#[derive(Clone, Debug, Default)]
pub struct ContentHashIndex {
    by_hash: BTreeMap<String, BTreeSet<String>>,
    by_id: BTreeMap<String, String>,
}

impl ContentHashIndex {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, id: &str, content: &str) -> String {
        let hash = compute_hash(content);
        self.remove(id);
        self.by_id.insert(id.to_owned(), hash.clone());
        self.by_hash
            .entry(hash.clone())
            .or_default()
            .insert(id.to_owned());
        hash
    }

    /// Takes an id, never a hash — hashing an already-hashed value never
    /// matches.
    pub fn remove(&mut self, id: &str) {
        let Some(hash) = self.by_id.remove(id) else {
            return;
        };
        if let Some(ids) = self.by_hash.get_mut(&hash) {
            ids.remove(id);
            if ids.is_empty() {
                self.by_hash.remove(&hash);
            }
        }
    }

    /// The ids holding this content, sorted.
    #[must_use]
    pub fn ids_for(&self, content: &str) -> Vec<&str> {
        self.by_hash
            .get(&compute_hash(content))
            .map(|ids| ids.iter().map(String::as_str).collect())
            .unwrap_or_default()
    }

    #[must_use]
    pub fn hash_of(&self, id: &str) -> Option<&str> {
        self.by_id.get(id).map(String::as_str)
    }

    #[must_use]
    pub fn size(&self) -> usize {
        self.by_id.len()
    }

    pub fn clear(&mut self) {
        self.by_hash.clear();
        self.by_id.clear();
    }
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
    fn the_javascript_whitespace_set_is_what_gets_trimmed() {
        // U+2028 is a JS LineTerminator, so it goes with the trailing run.
        assert_eq!(normalize_content("x\u{2028}\n\n\nEND  "), "x\n\nEND");
        // The BOM is JS whitespace even though it is not Unicode White_Space.
        assert_eq!(normalize_content("\u{feff}body\u{feff}"), "body");
        // NEL is Unicode White_Space but not JS whitespace, so it stays.
        assert_eq!(normalize_content("\u{85}bad\u{85}"), "\u{85}bad\u{85}");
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

    #[test]
    fn remove_takes_an_id_so_a_re_added_id_leaves_no_phantom_entry() {
        let mut index = ContentHashIndex::new();
        index.add("mem-1", "alpha");
        index.add("mem-1", "beta");
        assert_eq!(index.size(), 1);
        assert!(index.ids_for("alpha").is_empty());
        assert_eq!(index.ids_for("beta"), ["mem-1"]);
    }

    #[test]
    fn two_ids_with_identical_content_are_both_found_sorted() {
        let mut index = ContentHashIndex::new();
        index.add("mem-2", "same");
        index.add("mem-1", "same");
        assert_eq!(index.ids_for("same"), ["mem-1", "mem-2"]);
        assert_eq!(index.hash_of("mem-1"), index.hash_of("mem-2"));
        assert!(index.hash_of("mem-1").is_some());
    }

    #[test]
    fn removing_one_of_two_colliding_ids_leaves_the_other() {
        let mut index = ContentHashIndex::new();
        index.add("mem-1", "same");
        index.add("mem-2", "same");
        index.remove("mem-1");
        assert_eq!(index.ids_for("same"), ["mem-2"]);
    }

    #[test]
    fn removing_an_unknown_id_is_a_no_op_and_clear_empties_the_index() {
        let mut index = ContentHashIndex::new();
        index.add("mem-1", "x");
        index.remove("nope");
        assert_eq!(index.size(), 1);
        index.clear();
        assert_eq!(index.size(), 0);
        assert!(index.ids_for("x").is_empty());
        assert_eq!(index.hash_of("mem-1"), None);
    }
}

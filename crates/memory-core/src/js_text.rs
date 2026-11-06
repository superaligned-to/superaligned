//! ECMAScript `String.prototype.trim`/`trimStart`/`trimEnd` semantics.
//!
//! The ported modules trim user text with JS `trim()`, and JS's whitespace set
//! is not Unicode White_Space: it includes the BOM (U+FEFF) and excludes NEL
//! (U+0085). Rust's `str::trim` is the Unicode set, so all of the frontmatter
//! reader, the memory-name trims and the content normalizer share this helper
//! rather than approximating the boundary each in their own way.

/// The set ES2015+ defines as `WhiteSpace` plus `LineTerminator`. U+180E left
/// the set in ES2016 and is not here. Public since U9: the operator-pattern
/// matcher's `\s` and the credential shapes' `\S` share this exact set rather
/// than approximating it.
pub fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{0009}'..='\u{000d}'
            | '\u{0020}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// ECMAScript `String.prototype.trim`: Unicode WhiteSpace plus the line
/// terminators, minus the Rust-only additions (`str::trim` is close, but the
/// port must not guess where the two differ).
#[must_use]
pub fn js_trim(text: &str) -> &str {
    js_trim_end(js_trim_start(text))
}

pub(crate) fn js_trim_start(text: &str) -> &str {
    text.trim_start_matches(is_js_whitespace)
}

pub(crate) fn js_trim_end(text: &str) -> &str {
    text.trim_end_matches(is_js_whitespace)
}

/// `String.prototype.length`: the number of UTF-16 code units. Every budget the
/// recall assembly enforces is expressed in these, not in `str::len` bytes and
/// not in code points, so the two disagree on any non-BMP character (an emoji
/// counts two). Public since U9: the buffer's character trigger counts the
/// turns the same way.
pub fn js_length(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// `[...text].slice(0, cut).join("")`: the first `cut` *code points*. Note the
/// Node call site mixes the units on purpose — `cut` is derived from UTF-16
/// lengths while the slice counts code points — and a faithful port keeps the
/// mixture rather than tidying it into one unit.
pub(crate) fn js_code_point_prefix(text: &str, cut: i64) -> String {
    if cut <= 0 {
        return String::new();
    }
    text.chars().take(cut as usize).collect()
}

/// `text.slice(start, end)` in UTF-16 code units.
///
/// A cut that would split a surrogate pair keeps the pair out and writes U+FFFD
/// in its place: JavaScript would produce a lone surrogate there, which a Rust
/// `String` cannot hold. The divergence is confined to a cut landing inside an
/// astral character (the recorded case is the 120-code-unit correction hint).
#[must_use]
pub fn js_utf16_slice(text: &str, start: usize, end: usize) -> String {
    let mut out = String::new();
    let mut units = 0usize;
    for character in text.chars() {
        let width = character.len_utf16();
        let character_start = units;
        units += width;
        if units <= start {
            continue;
        }
        if character_start >= end {
            break;
        }
        if character_start < start || units > end {
            out.push('\u{fffd}');
            continue;
        }
        out.push(character);
    }
    out
}

/// `text.toLowerCase()`: the Unicode default case conversion, which is what
/// both languages implement. A locale-aware fold (Turkish dotted `İ`) is not
/// what JavaScript does here and is not done here either.
pub fn js_to_lowercase(text: &str) -> String {
    text.to_lowercase()
}

/// The ECMAScript `\p{L}` or `\p{N}` test, as it is used for token splitting.
///
/// JS `\p{L}` is the Unicode general category `L`; Rust's `is_alphabetic` is
/// the `Alphabetic` property, which adds `Nl` and `Other_Alphabetic` (some
/// combining marks). JS `\p{N}` is categories `Nd`/`Nl`/`No`, which is
/// `char::is_numeric`. The divergence is confined to scripts whose combining
/// marks split differently; the recorded corpora and every identifier the
/// store writes are ASCII, where the two agree exactly.
pub(crate) fn is_js_letter_or_number(character: char) -> bool {
    character.is_alphabetic() || character.is_numeric()
}

/// `text.split(/[^\p{L}\p{N}]+/u)`: the runs of letters and numbers between
/// separators, in order, with no empty strings (a run cannot be empty) and no
/// case folding unless the caller asked for it.
pub(crate) fn split_on_non_word(text: &str) -> Vec<&str> {
    text.split(|character: char| !is_js_letter_or_number(character))
        .filter(|token| !token.is_empty())
        .collect()
}

/// ECMAScript's `\w` (and therefore `\b`): ASCII word characters only, even
/// under the `u` flag. Exposed for the modules that match word boundaries the
/// way JavaScript's regex engine does.
#[allow(dead_code)]
pub(crate) fn is_ecma_word(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_the_javascript_whitespace_set() {
        assert_eq!(js_trim("\t\r\n space \r\n\t"), "space");
        assert_eq!(js_trim("\u{a0}nbsp\u{a0}"), "nbsp");
        assert_eq!(js_trim("\u{2028}line\u{2029}"), "line");
        assert_eq!(js_trim("\u{feff}bom\u{feff}"), "bom");
    }

    #[test]
    fn does_not_trim_what_javascript_does_not_trim() {
        // NEL is Unicode White_Space but not JS whitespace.
        assert_eq!(js_trim("\u{85}nel\u{85}"), "\u{85}nel\u{85}");
        assert_eq!(
            js_trim("\u{200b}zero-width\u{200b}"),
            "\u{200b}zero-width\u{200b}"
        );
    }

    #[test]
    fn trim_end_only_touches_the_tail() {
        assert_eq!(js_trim_end("  x \t"), "  x");
        assert_eq!(js_trim_start(" \t x  "), "x  ");
    }

    #[test]
    fn length_counts_utf16_code_units_not_bytes_or_code_points() {
        assert_eq!(js_length(""), 0);
        assert_eq!(js_length("abc"), 3);
        assert_eq!(js_length("日本語"), 3, "BMP wide characters are one unit");
        assert_eq!(
            js_length("😀"),
            2,
            "an astral character is a surrogate pair"
        );
        assert_eq!(js_length("a😀b"), 4);
        assert_ne!(js_length("日本語"), "日本語".len(), "bytes disagree");
    }

    #[test]
    fn the_code_point_prefix_cuts_in_code_points_whatever_the_unit_of_cut() {
        assert_eq!(js_code_point_prefix("abcdef", 3), "abc");
        assert_eq!(js_code_point_prefix("abcdef", 0), "");
        assert_eq!(js_code_point_prefix("abcdef", -4), "");
        assert_eq!(js_code_point_prefix("abcdef", 40), "abcdef");
        assert_eq!(js_code_point_prefix("a😀b", 2), "a😀");
        assert_eq!(js_code_point_prefix("a😀b", 1), "a");
    }

    #[test]
    fn case_folding_is_the_default_unicode_mapping() {
        assert_eq!(js_to_lowercase("STAGING Port"), "staging port");
        assert_eq!(js_to_lowercase("İSTANBUL"), "i̇stanbul");
    }

    #[test]
    fn the_word_split_keeps_letters_and_numbers_runs_in_order() {
        assert_eq!(
            split_on_non_word("the-staging.port_3000"),
            ["the", "staging", "port", "3000"]
        );
        assert_eq!(split_on_non_word("--x--"), ["x"]);
        assert!(split_on_non_word("").is_empty());
        assert_eq!(split_on_non_word("日本語 text"), ["日本語", "text"]);
    }

    #[test]
    fn the_utf16_slice_cuts_in_code_units_and_replaces_a_split_surrogate() {
        assert_eq!(js_utf16_slice("abcdef", 0, 3), "abc");
        assert_eq!(js_utf16_slice("abcdef", 3, 6), "def");
        assert_eq!(js_utf16_slice("abcdef", 3, 40), "def");
        assert_eq!(
            js_utf16_slice("a\u{1f600}b", 0, 3),
            "a\u{1f600}",
            "a cut that keeps both halves keeps the pair, as JS does"
        );
        assert_eq!(js_utf16_slice("a\u{1f600}b", 0, 4), "a\u{1f600}b");
        assert_eq!(
            js_utf16_slice("a\u{1f600}b", 1, 2),
            "\u{fffd}",
            "a cut inside the pair is a lone surrogate in JS and U+FFFD here"
        );
        assert_eq!(js_length(&js_utf16_slice("\u{1f600}\u{1f600}", 0, 3)), 3);
    }

    #[test]
    fn the_ecma_word_set_is_ascii_only() {
        assert!(is_ecma_word('a') && is_ecma_word('9') && is_ecma_word('_'));
        assert!(!is_ecma_word('-') && !is_ecma_word('é'));
    }
}

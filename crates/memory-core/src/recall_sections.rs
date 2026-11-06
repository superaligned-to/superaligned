//! Five sections, fixed in code (ported from `apps/server/src/recall-sections.ts`).
//!
//! Upstream declares thirty-one and populates three or four on a stock request;
//! the rest are dark code carrying config keys. The set is a frozen constant so
//! the derived union stays narrow and an unlisted section name is a compile
//! error rather than a silent no-op.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SectionId {
    Profile,
    Entities,
    Transcript,
    Summaries,
    Memories,
}

impl SectionId {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            SectionId::Profile => "profile",
            SectionId::Entities => "entities",
            SectionId::Transcript => "transcript",
            SectionId::Summaries => "summaries",
            SectionId::Memories => "memories",
        }
    }
}

/// One entry of the frozen section table: its id, the heading it renders under
/// and its own character cap (`None` is uncapped).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Section {
    pub id: SectionId,
    pub title: &'static str,
    pub max_chars: Option<usize>,
}

pub const SECTIONS: [Section; 5] = [
    Section {
        id: SectionId::Profile,
        title: "User profile",
        max_chars: Some(1200),
    },
    Section {
        id: SectionId::Entities,
        title: "Related entities",
        max_chars: Some(2400),
    },
    Section {
        id: SectionId::Transcript,
        title: "Recent turns",
        max_chars: Some(1600),
    },
    Section {
        id: SectionId::Summaries,
        title: "Recent summaries",
        max_chars: Some(1200),
    },
    // Uncapped per section: bounded only by the running global budget, and
    // always last so the anti-starvation reserve has somewhere to spend.
    Section {
        id: SectionId::Memories,
        title: "Relevant memories",
        max_chars: None,
    },
];

pub const MEMORIES_SECTION: SectionId = SectionId::Memories;

#[must_use]
pub fn section_max_chars(id: SectionId) -> Option<usize> {
    SECTIONS
        .iter()
        .find(|section| section.id == id)
        .and_then(|section| section.max_chars)
}

#[must_use]
pub fn section_title(id: SectionId) -> &'static str {
    SECTIONS
        .iter()
        .find(|section| section.id == id)
        .map_or(id.as_str(), |section| section.title)
}

#[must_use]
pub fn section_order() -> [SectionId; 5] {
    SECTIONS.map(|s| s.id)
}

/// Four characters per token for Latin text, closer to one for CJK. Exact
/// counting would need the model's tokenizer, which is not available offline;
/// over-estimating CJK is the safe direction for a budget.
///
/// `for (const ch of text)` iterates code points in JavaScript and `chars()`
/// does the same here; a lone astral character is one token either way.
#[must_use]
pub fn estimate_tokens(text: &str) -> i64 {
    if text.is_empty() {
        return 0;
    }
    let mut latin: i64 = 0;
    let mut wide: i64 = 0;
    for character in text.chars() {
        if is_wide(character) {
            wide += 1;
        } else {
            latin += 1;
        }
    }
    // Math.ceil(latin / 4) + wide.
    (latin as f64 / 4.0).ceil() as i64 + wide
}

/// The `/[　-鿿가-힯＀-￯]/u` ranges, verbatim: U+3000–U+9FFF, U+AC00–U+D7AF
/// and U+FF00–U+FFEF.
fn is_wide(character: char) -> bool {
    matches!(
        character,
        '\u{3000}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}' | '\u{ff00}'..='\u{ffef}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_section_set_is_five_long_and_ordered() {
        assert_eq!(SECTIONS.len(), 5);
        assert_eq!(
            section_order(),
            [
                SectionId::Profile,
                SectionId::Entities,
                SectionId::Transcript,
                SectionId::Summaries,
                SectionId::Memories,
            ]
        );
        assert_eq!(
            section_order().map(SectionId::as_str),
            ["profile", "entities", "transcript", "summaries", "memories"]
        );
    }

    #[test]
    fn memories_are_ordered_last_so_the_reserve_has_somewhere_to_spend() {
        assert_eq!(section_order().last(), Some(&SectionId::Memories));
    }

    #[test]
    fn the_declared_caps_are_the_node_table() {
        assert_eq!(section_max_chars(SectionId::Profile), Some(1200));
        assert_eq!(section_max_chars(SectionId::Entities), Some(2400));
        assert_eq!(section_max_chars(SectionId::Transcript), Some(1600));
        assert_eq!(section_max_chars(SectionId::Summaries), Some(1200));
        assert_eq!(section_max_chars(SectionId::Memories), None);
        assert_eq!(section_title(SectionId::Memories), "Relevant memories");
        assert_eq!(section_title(SectionId::Profile), "User profile");
        assert_eq!(section_title(SectionId::Entities), "Related entities");
        assert_eq!(section_title(SectionId::Transcript), "Recent turns");
        assert_eq!(section_title(SectionId::Summaries), "Recent summaries");
    }

    #[test]
    fn token_estimation_charges_wide_scripts_more_than_latin() {
        assert!(estimate_tokens("日本語のテキスト") > estimate_tokens("latin text here"));
        assert_eq!(estimate_tokens(""), 0);
    }

    #[test]
    fn token_estimation_is_four_latin_characters_per_token_and_one_per_wide_char() {
        assert_eq!(estimate_tokens("a"), 1);
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
        assert_eq!(estimate_tokens("日"), 1);
        assert_eq!(estimate_tokens("日本語"), 3);
        // The U+FF00 block is wide by the recorded range, not by any script
        // property; a fullwidth form is one token.
        assert_eq!(estimate_tokens("\u{ff21}"), 1);
    }
}

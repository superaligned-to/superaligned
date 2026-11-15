//! Four sections, fixed in code.
//!
//! Earlier designs declared thirty-one and populated three or four on a stock
//! request; the rest were dark code carrying config keys. The set is a frozen constant so
//! the derived union stays narrow and an unlisted section name is a compile
//! error rather than a silent no-op.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SectionId {
    Profile,
    Entities,
    Transcript,
    Memories,
}

impl SectionId {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            SectionId::Profile => "profile",
            SectionId::Entities => "entities",
            SectionId::Transcript => "transcript",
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

pub const SECTIONS: [Section; 4] = [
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
        title: "Source turns",
        max_chars: None,
    },
    // Uncapped per section: bounded only by the running global budget, and
    // always last so the anti-starvation reserve has somewhere to spend.
    Section {
        id: SectionId::Memories,
        title: "Relevant memories",
        max_chars: None,
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    fn caps() -> [Option<usize>; 4] {
        SECTIONS.map(|s| s.max_chars)
    }

    #[test]
    fn the_section_set_is_four_long_and_ordered() {
        assert_eq!(
            SECTIONS.map(|s| s.id),
            [
                SectionId::Profile,
                SectionId::Entities,
                SectionId::Transcript,
                SectionId::Memories,
            ]
        );
        assert_eq!(
            SECTIONS.map(|s| s.id.as_str()),
            ["profile", "entities", "transcript", "memories"]
        );
    }

    #[test]
    fn memories_are_ordered_last_so_the_reserve_has_somewhere_to_spend() {
        assert_eq!(SECTIONS.last().map(|s| s.id), Some(SectionId::Memories));
    }

    #[test]
    fn the_declared_caps_and_titles_are_the_section_table() {
        assert_eq!(caps(), [Some(1200), Some(2400), None, None]);
        assert_eq!(
            SECTIONS.map(|s| s.title),
            [
                "User profile",
                "Related entities",
                "Source turns",
                "Relevant memories"
            ]
        );
    }
}

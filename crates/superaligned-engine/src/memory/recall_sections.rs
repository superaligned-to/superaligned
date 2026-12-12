#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SectionId {
    Ontology,
    Entities,
    Transcript,
    Memories,
}

impl SectionId {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            SectionId::Ontology => "ontology",
            SectionId::Entities => "entities",
            SectionId::Transcript => "transcript",
            SectionId::Memories => "memories",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Section {
    pub id: SectionId,
    pub title: &'static str,
    pub max_chars: Option<usize>,
}

pub const SECTIONS: [Section; 4] = [
    Section {
        id: SectionId::Ontology,
        title: "Active ontology",
        max_chars: Some(400),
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
    Section {
        id: SectionId::Memories,
        title: "Relevant memories",
        max_chars: None,
    },
];

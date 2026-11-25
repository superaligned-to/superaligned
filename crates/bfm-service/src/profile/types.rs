//! The profile data types: entity types, edge types, categories and reserved names.

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Instructions {
    pub extract: Option<String>,
    pub judge: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntityType {
    pub prefix: String,
    pub desc: String,
    pub actor: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Category {
    pub name: String,
    pub desc: String,
    pub base_importance: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EdgeType {
    pub name: String,
    pub desc: String,
    pub from: Vec<String>,
    pub to: Vec<String>,
    pub weight: f64,
    pub timeless: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Profile {
    pub id: String,
    pub instructions: Instructions,
    pub entity_types: Vec<EntityType>,
    pub categories: Vec<Category>,
    pub edge_types: Vec<EdgeType>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Vocabulary {
    pub instructions: Instructions,
    pub entity_types: Vec<EntityType>,
    pub categories: Vec<Category>,
    pub edge_types: Vec<EdgeType>,
}

pub struct Reserved<'a> {
    pub categories: &'a [&'a str],
    pub prefixes: &'a [&'a str],
    pub edges: &'a [&'a str],
}

pub const DEFAULT_RESERVED: Reserved<'static> = Reserved {
    categories: &[
        "fact",
        "decision",
        "preference",
        "commitment",
        "relationship",
        "principle",
        "moment",
        "skill",
        "procedure",
        "correction",
    ],
    prefixes: &["person", "project", "company", "agent"],
    edges: &[
        "supersedes",
        "corrects",
        "contradicts",
        "about",
        "co_occurs",
        "supports",
        "elaborates",
    ],
};

pub struct Preset {
    pub id: &'static str,
    pub text: &'static str,
}

pub(crate) const FALLBACK_CATEGORY: &str = "fact";

pub(crate) const DEFAULT_CATEGORIES: [(&str, f64); 10] = [
    ("fact", 0.4),
    ("decision", 0.75),
    ("preference", 0.6),
    ("commitment", 0.7),
    ("relationship", 0.5),
    ("principle", 0.75),
    ("moment", 0.35),
    ("skill", 0.45),
    ("procedure", 0.6),
    ("correction", 0.6),
];

pub(crate) const DEFAULT_ENTITIES: [(&str, bool); 4] = [
    ("person", true),
    ("agent", true),
    ("project", false),
    ("company", false),
];

pub(crate) struct SeedEdge {
    pub name: &'static str,
    pub weight: f64,
    pub timeless: bool,
    pub link: bool,
}

pub(crate) const DEFAULT_EDGES: [SeedEdge; 8] = [
    SeedEdge {
        name: "about",
        weight: 0.7,
        timeless: true,
        link: false,
    },
    SeedEdge {
        name: "supports",
        weight: 0.8,
        timeless: true,
        link: true,
    },
    SeedEdge {
        name: "contradicts",
        weight: 0.85,
        timeless: true,
        link: true,
    },
    SeedEdge {
        name: "elaborates",
        weight: 0.75,
        timeless: true,
        link: true,
    },
    SeedEdge {
        name: "corrects",
        weight: 0.9,
        timeless: true,
        link: true,
    },
    SeedEdge {
        name: "co_occurs",
        weight: 0.35,
        timeless: true,
        link: false,
    },
    SeedEdge {
        name: "supersedes",
        weight: 0.6,
        timeless: true,
        link: false,
    },
    SeedEdge {
        name: "relation",
        weight: 0.5,
        timeless: false,
        link: true,
    },
];

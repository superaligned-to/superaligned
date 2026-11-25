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

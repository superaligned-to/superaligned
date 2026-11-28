use crate::core::vocab::EdgeRole;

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
    pub dashed: bool,
    pub extract: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Category {
    pub name: String,
    pub desc: String,
    pub base_importance: f64,
    pub extract: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EdgeType {
    pub name: String,
    pub desc: String,
    pub from: Vec<String>,
    pub to: Vec<String>,
    pub weight: f64,
    pub timeless: bool,
    pub role: Option<EdgeRole>,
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

#[derive(Clone, Copy)]
pub(crate) struct Preset {
    pub id: &'static str,
    pub text: &'static str,
}

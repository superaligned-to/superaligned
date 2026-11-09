mod parse;
mod resolve;
mod types;

pub use parse::parse_profile;
pub use resolve::resolve;
pub use types::{
    Category, DEFAULT_RESERVED, EdgeType, EntityType, Instructions, Preset, Profile, Reserved,
    Vocabulary,
};

pub const PRESETS: &[Preset] = &[];

pub const EXTRACT_MAX: usize = 2000;
pub const JUDGE_MAX: usize = 600;
pub const RERANK_MAX: usize = 400;
pub const DESC_MAX: usize = 300;
pub const FILE_MAX_BYTES: u64 = 65_536;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileError {
    message: String,
}

impl ProfileError {
    #[must_use]
    pub fn message(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for ProfileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ProfileError {}

#[must_use]
pub fn valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    let Some(first) = chars.next() else {
        return false;
    };

    (first.is_ascii_lowercase() || first.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c))
        && !id.contains("..")
}

#[must_use]
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };

    first.is_ascii_lowercase()
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

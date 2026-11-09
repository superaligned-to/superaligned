mod parse;
mod resolve;
mod types;

pub use parse::parse_profile;
pub use resolve::resolve;
pub use types::{
    Category, DEFAULT_RESERVED, EdgeType, EntityType, Instructions, Preset, Profile, Reserved,
    Vocabulary,
};

pub const PRESETS: &[Preset] = &[
    Preset {
        id: "coding",
        text: include_str!("../../profiles/coding.toml"),
    },
    Preset {
        id: "product",
        text: include_str!("../../profiles/product.toml"),
    },
    Preset {
        id: "org",
        text: include_str!("../../profiles/org.toml"),
    },
];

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

#[cfg(test)]
mod preset_tests {
    use super::*;

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    fn vocab(list: &[&str]) -> Vocabulary {
        match resolve(&ids(list), &DEFAULT_RESERVED, PRESETS, None) {
            Ok(v) => v,
            Err(e) => panic!("{e}"),
        }
    }

    #[test]
    fn every_preset_parses_with_its_own_id() {
        for p in PRESETS {
            match parse_profile(p.text, Some(p.id)) {
                Ok(profile) => assert_eq!(profile.id, p.id),
                Err(e) => panic!("{}: {e}", p.id),
            }
        }
    }

    #[test]
    fn each_preset_resolves_alone_with_its_documented_counts() {
        let coding = vocab(&["coding"]);
        assert_eq!(
            (
                coding.entity_types.len(),
                coding.categories.len(),
                coding.edge_types.len()
            ),
            (5, 2, 3)
        );

        let product = vocab(&["product"]);
        assert_eq!(
            (
                product.entity_types.len(),
                product.categories.len(),
                product.edge_types.len()
            ),
            (5, 2, 3)
        );

        let org = vocab(&["org"]);
        assert_eq!(
            (
                org.entity_types.len(),
                org.categories.len(),
                org.edge_types.len()
            ),
            (3, 1, 3)
        );
    }

    #[test]
    fn the_three_presets_resolve_together_without_a_clash() {
        let all = vocab(&["coding", "product", "org"]);

        assert_eq!(all.entity_types.len(), 13);
        assert_eq!(all.categories.len(), 5);
        assert_eq!(all.edge_types.len(), 9);
    }

    #[test]
    fn preset_order_does_not_change_the_union() {
        let a = vocab(&["coding", "product", "org"]);
        let b = vocab(&["org", "product", "coding"]);

        let key = |v: &Vocabulary| {
            let mut e: Vec<String> = v.entity_types.iter().map(|t| t.prefix.clone()).collect();
            let mut c: Vec<String> = v.categories.iter().map(|t| t.name.clone()).collect();
            let mut g: Vec<String> = v.edge_types.iter().map(|t| t.name.clone()).collect();
            e.sort();
            c.sort();
            g.sort();
            (e, c, g)
        };

        assert_eq!(key(&a), key(&b));
    }

    #[test]
    fn every_preset_carries_all_three_step_fragments_within_the_caps() {
        for id in ["coding", "product"] {
            let v = vocab(&[id]);
            let i = &v.instructions;

            assert!(
                i.extract
                    .as_deref()
                    .is_some_and(|t| t.chars().count() <= EXTRACT_MAX)
            );
            assert!(
                i.judge
                    .as_deref()
                    .is_some_and(|t| t.chars().count() <= JUDGE_MAX)
            );
            assert!(
                i.rerank
                    .as_deref()
                    .is_some_and(|t| t.chars().count() <= RERANK_MAX)
            );
        }

        let org = vocab(&["org"]);
        assert!(org.instructions.extract.is_some());
        assert!(org.instructions.judge.is_none());
        assert!(org.instructions.rerank.is_some());
    }
}

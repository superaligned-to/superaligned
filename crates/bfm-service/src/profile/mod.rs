//! Extraction profiles: presets, bounds and the public profile types.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use crate::config::Config;

mod compile;
pub mod ontology;
mod parse;
mod resolve;
mod types;

pub use compile::compile;
pub use ontology::{
    OntologyFormat, document_to_batch_ops, document_to_profile_toml, parse_ontology_payload,
    parse_profile_toml_to_document, profile_to_document, render_ontology_payload,
    validate_ontology_document,
};
pub(crate) use parse::parse_profile;
use resolve::resolve;
pub use types::{Category, EdgeType, EntityType, Instructions, Vocabulary};
pub(crate) use types::{Preset, Profile};

pub(crate) const PRESETS: &[Preset] = &[
    Preset {
        id: "default",
        text: include_str!("../../profiles/default.toml"),
    },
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

#[must_use]
pub fn directory(home: &str) -> PathBuf {
    PathBuf::from(bfm_core::compat::state_dir(home)).join("profiles")
}

pub fn load_configured(
    cfg: &Config,
    dir: Option<&Path>,
) -> Result<(Vocabulary, bfm_core::vocab::Vocabulary), String> {
    let profile =
        resolve(&cfg.profile_ids(), PRESETS, dir).map_err(|err| format!("profiles: {err}"))?;
    let vocab = compile(&profile).map_err(|err| format!("profiles: {err}"))?;
    Ok((profile, vocab))
}

#[must_use]
pub fn default_profile() -> &'static Vocabulary {
    static DEFAULT: LazyLock<Vocabulary> = LazyLock::new(|| {
        resolve(&["default".to_owned()], PRESETS, None).unwrap_or_else(|err| panic!("{err}"))
    });
    &DEFAULT
}

pub const EXTRACT_MAX: usize = 2000;
pub const JUDGE_MAX: usize = 600;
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

#[cfg(test)]
mod preset_tests {
    use super::*;

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    fn vocab(list: &[&str]) -> Vocabulary {
        match resolve(&ids(list), PRESETS, None) {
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
    fn default_profile_has_its_documented_types() {
        let v = vocab(&["default"]);
        assert_eq!(
            (v.categories.len(), v.entity_types.len(), v.edge_types.len()),
            (10, 4, 7)
        );
    }

    #[test]
    fn presets_resolve_on_top_of_the_default() {
        let all = vocab(&["default", "coding", "product", "org"]);
        assert_eq!(
            (
                all.entity_types.len(),
                all.categories.len(),
                all.edge_types.len()
            ),
            (17, 15, 16)
        );
        assert!(resolve(&ids(&["coding"]), PRESETS, None).is_err());
        assert!(resolve(&ids(&["org"]), PRESETS, None).is_err());
        assert_eq!(vocab(&["product"]).categories.len(), 2);
    }

    #[test]
    fn preset_order_does_not_change_the_union() {
        let a = vocab(&["default", "coding", "product", "org"]);
        let b = vocab(&["default", "org", "product", "coding"]);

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
            let v = vocab(&["default", id]);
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
        }

        let org = vocab(&["default", "org"]);
        assert!(org.instructions.extract.is_some());
        assert!(org.instructions.judge.is_none());
    }
}

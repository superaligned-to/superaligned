use std::collections::HashSet;

use crate::importance::CATEGORY_WEIGHTS;
use crate::types::MemoryCategory;

pub const BUILTIN: [&str; 10] = [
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
];

const NAME_MAX: usize = 40;

#[derive(Clone, Debug, PartialEq)]
pub struct CategoryDef {
    pub name: String,
    pub desc: String,
    pub base_importance: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CategoryVocab {
    extras: Vec<CategoryDef>,
}

impl CategoryVocab {
    #[must_use]
    pub fn builtin() -> Self {
        Self::default()
    }

    pub fn extended(extras: Vec<CategoryDef>) -> Result<Self, String> {
        let mut seen: HashSet<&str> = HashSet::new();

        for def in &extras {
            check_name(&def.name)?;

            if BUILTIN.contains(&def.name.as_str()) {
                return Err(format!("category {} is built in", def.name));
            }

            if !seen.insert(def.name.as_str()) {
                return Err(format!("category {} is defined twice", def.name));
            }

            if !(0.0..=1.0).contains(&def.base_importance) {
                return Err(format!(
                    "category {} base_importance must be between 0 and 1",
                    def.name
                ));
            }
        }

        Ok(Self { extras })
    }

    #[must_use]
    pub fn extras(&self) -> &[CategoryDef] {
        &self.extras
    }

    #[must_use]
    pub fn knows(&self, name: &str) -> bool {
        MemoryCategory::parse(name).is_some() || self.extras.iter().any(|def| def.name == name)
    }

    #[must_use]
    pub fn names(&self) -> Vec<String> {
        BUILTIN
            .iter()
            .map(|name| (*name).to_owned())
            .chain(self.extras.iter().map(|def| def.name.clone()))
            .collect()
    }

    #[must_use]
    pub fn base_importance(&self, name: &str) -> f64 {
        if let Some(def) = self.extras.iter().find(|def| def.name == name) {
            return def.base_importance;
        }

        weight_of(MemoryCategory::parse(name).unwrap_or(MemoryCategory::Fact))
    }
}

fn weight_of(category: MemoryCategory) -> f64 {
    CATEGORY_WEIGHTS
        .iter()
        .find(|(known, _)| *known == category)
        .map_or(0.4, |(_, weight)| *weight)
}

fn check_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let head_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase());
    let rest_ok = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');

    if head_ok && rest_ok && name.len() <= NAME_MAX {
        return Ok(());
    }

    Err(format!(
        "category name {name:?} must be lowercase letters, digits and underscores, start with a letter and be at most {NAME_MAX} characters"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(name: &str, base_importance: f64) -> CategoryDef {
        CategoryDef {
            name: name.to_owned(),
            desc: String::new(),
            base_importance,
        }
    }

    #[test]
    fn the_builtin_vocabulary_knows_exactly_the_builtins() {
        let vocab = CategoryVocab::builtin();

        for name in BUILTIN {
            assert!(vocab.knows(name));
        }

        assert!(!vocab.knows("fix_pattern"));
        assert_eq!(vocab.names().len(), 10);
    }

    #[test]
    fn builtin_names_match_the_enum() {
        for name in BUILTIN {
            assert_eq!(
                MemoryCategory::parse(name).map(MemoryCategory::as_str),
                Some(name)
            );
        }
    }

    #[test]
    fn an_extra_category_is_known_and_carries_its_own_base_importance() {
        let vocab = CategoryVocab::extended(vec![def("fix_pattern", 0.7)]).unwrap_or_default();

        assert!(vocab.knows("fix_pattern"));
        assert_eq!(vocab.base_importance("fix_pattern"), 0.7);
        assert_eq!(vocab.base_importance("decision"), 0.75);
        assert_eq!(
            vocab.names().last().map(String::as_str),
            Some("fix_pattern")
        );
    }

    #[test]
    fn an_unknown_category_scores_as_fact() {
        let vocab = CategoryVocab::builtin();

        assert_eq!(
            vocab.base_importance("widget"),
            vocab.base_importance("fact")
        );
    }

    #[test]
    fn a_clash_with_a_builtin_is_refused() {
        let Err(err) = CategoryVocab::extended(vec![def("decision", 0.5)]) else {
            panic!("a clash with a built-in must be refused");
        };

        assert!(err.contains("built in"));
    }

    #[test]
    fn a_duplicate_is_refused() {
        let Err(err) = CategoryVocab::extended(vec![def("gotcha", 0.5), def("gotcha", 0.6)]) else {
            panic!("a duplicate must be refused");
        };

        assert!(err.contains("twice"));
    }

    #[test]
    fn an_out_of_range_base_importance_is_refused() {
        for bad in [-0.1, 1.1, f64::NAN] {
            assert!(CategoryVocab::extended(vec![def("gotcha", bad)]).is_err());
        }
    }

    #[test]
    fn a_malformed_name_is_refused() {
        for bad in [
            "",
            "Fix",
            "1gotcha",
            "fix pattern",
            "fix-pattern",
            &"a".repeat(41),
        ] {
            assert!(
                CategoryVocab::extended(vec![def(bad, 0.5)]).is_err(),
                "{bad}"
            );
        }
    }
}

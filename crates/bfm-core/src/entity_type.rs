//! The kinds an entity node can be.
//!
//! A node's subtype is derived, never stored: it comes from the `entityRef`
//! spellings the memories already carry, so the graph cannot disagree with the
//! records it describes. The four built-in kinds and their conventions are
//! code-owned. A namespace's vocabulary can add more, recognised only by an
//! explicit `prefix:` qualifier.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::de::Deserializer;
use serde::ser::Serializer;

use crate::entity_alias::normalize_entity;

/// In tie-break order.
pub const ENTITY_SUBTYPES: [EntitySubtype; 4] = [
    EntitySubtype::Person,
    EntitySubtype::Agent,
    EntitySubtype::Project,
    EntitySubtype::Company,
];

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EntitySubtype {
    Person,
    Agent,
    Project,
    Company,
    Custom { id: Arc<str>, actor: bool },
}

impl EntitySubtype {
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            EntitySubtype::Person => "person",
            EntitySubtype::Agent => "agent",
            EntitySubtype::Project => "project",
            EntitySubtype::Company => "company",
            EntitySubtype::Custom { id, .. } => id,
        }
    }

    #[must_use]
    pub fn is_actor(&self) -> bool {
        match self {
            EntitySubtype::Person | EntitySubtype::Agent => true,
            EntitySubtype::Custom { actor, .. } => *actor,
            EntitySubtype::Project | EntitySubtype::Company => false,
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "person" => EntitySubtype::Person,
            "agent" => EntitySubtype::Agent,
            "project" => EntitySubtype::Project,
            "company" => EntitySubtype::Company,
            _ => return None,
        })
    }
}

impl serde::Serialize for EntitySubtype {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> serde::Deserialize<'de> for EntitySubtype {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let id = <String as serde::Deserialize>::deserialize(deserializer)?;
        Ok(
            EntitySubtype::parse(&id).unwrap_or_else(|| EntitySubtype::Custom {
                id: id.into(),
                actor: false,
            }),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntityTypeDef {
    pub prefix: String,
    pub desc: String,
    pub actor: bool,
    pub color: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EntityVocab {
    extra: Vec<EntityTypeDef>,
}

fn valid_prefix(prefix: &str) -> bool {
    !prefix.is_empty()
        && !prefix.starts_with('-')
        && prefix
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

impl EntityVocab {
    pub fn new(extra: Vec<EntityTypeDef>) -> Result<Self, String> {
        for (i, def) in extra.iter().enumerate() {
            if !valid_prefix(&def.prefix) {
                return Err(format!("invalid entity prefix {:?}", def.prefix));
            }
            if EntitySubtype::parse(&def.prefix).is_some() {
                return Err(format!("entity prefix {:?} is built in", def.prefix));
            }
            if extra[..i].iter().any(|prior| prior.prefix == def.prefix) {
                return Err(format!("entity prefix {:?} is defined twice", def.prefix));
            }
        }
        Ok(Self { extra })
    }

    #[must_use]
    pub fn extra(&self) -> &[EntityTypeDef] {
        &self.extra
    }

    #[must_use]
    pub fn lookup(&self, prefix: &str) -> Option<EntitySubtype> {
        EntitySubtype::parse(prefix).or_else(|| {
            self.extra
                .iter()
                .find(|def| def.prefix == prefix)
                .map(|def| EntitySubtype::Custom {
                    id: def.prefix.as_str().into(),
                    actor: def.actor,
                })
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EntityVocabs {
    builtin: EntityVocab,
    by_namespace: BTreeMap<String, EntityVocab>,
}

impl EntityVocabs {
    #[must_use]
    pub fn new(by_namespace: BTreeMap<String, EntityVocab>) -> Self {
        Self {
            builtin: EntityVocab::default(),
            by_namespace,
        }
    }

    #[must_use]
    pub fn for_namespace(&self, namespace: &str) -> &EntityVocab {
        self.by_namespace.get(namespace).unwrap_or(&self.builtin)
    }

    #[must_use]
    pub fn merged(&self) -> EntityVocab {
        let mut extra: Vec<EntityTypeDef> = Vec::new();
        for vocab in self.by_namespace.values() {
            for def in &vocab.extra {
                if !extra.iter().any(|prior| prior.prefix == def.prefix) {
                    extra.push(def.clone());
                }
            }
        }
        EntityVocab { extra }
    }
}

/// The kind a single `entityRef` spelling declares, if any.
///
/// Three conventions, most explicit first: a colon qualifier
/// (`project:orbit`), a dash prefix (`project-atlas`), and a dash suffix
/// (`superaligned-company`). A qualifier outside the vocabulary (`system:codex`,
/// `repo:…`) declares nothing but does not block the other forms, so
/// `repo:acme-company` still reads as a company. Everything else is untyped.
/// The dash forms apply to the built-in kinds only.
#[must_use]
pub fn classify_entity_subtype_in(vocab: &EntityVocab, entity_ref: &str) -> Option<EntitySubtype> {
    let normalized = normalize_entity(entity_ref);
    if normalized.is_empty() {
        return None;
    }
    if let Some(colon) = normalized.find(':').filter(|colon| *colon > 0) {
        let qualifier = &normalized[..colon];
        if let Some(subtype) = vocab.lookup(qualifier) {
            return Some(subtype);
        }
    }
    for subtype in ENTITY_SUBTYPES {
        if normalized.starts_with(&format!("{}-", subtype.as_str())) {
            return Some(subtype);
        }
    }
    for subtype in ENTITY_SUBTYPES {
        if normalized.ends_with(&format!("-{}", subtype.as_str())) {
            return Some(subtype);
        }
    }
    None
}

#[must_use]
pub fn bare_entity_name_in<'a>(vocab: &EntityVocab, name: &'a str) -> &'a str {
    let name = name.trim();
    match name.split_once(':') {
        Some((qualifier, rest))
            if vocab.lookup(&normalize_entity(qualifier)).is_some() && !rest.trim().is_empty() =>
        {
            rest.trim()
        }
        _ => name,
    }
}

/// The subtype a node's contributing refs agree on: the most frequent
/// declaration, with vocabulary order breaking ties (built-in kinds first, then
/// custom ones by id). Refs that declare nothing abstain rather than voting
/// untyped, so one declaration is enough to type a node.
#[must_use]
pub fn majority_subtype(declared: &[EntitySubtype]) -> Option<EntitySubtype> {
    if declared.is_empty() {
        return None;
    }
    let mut customs: Vec<&EntitySubtype> = declared
        .iter()
        .filter(|entry| matches!(entry, EntitySubtype::Custom { .. }))
        .collect();
    customs.sort();
    customs.dedup();
    let mut best: Option<EntitySubtype> = None;
    let mut best_count = 0usize;
    for subtype in ENTITY_SUBTYPES
        .into_iter()
        .chain(customs.into_iter().cloned())
    {
        let count = declared.iter().filter(|entry| **entry == subtype).count();
        if count > best_count {
            best = Some(subtype);
            best_count = count;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(prefix: &str, actor: bool) -> EntityTypeDef {
        EntityTypeDef {
            prefix: prefix.to_owned(),
            desc: String::new(),
            actor,
            color: None,
        }
    }

    fn vocab_of(defs: Vec<EntityTypeDef>) -> EntityVocab {
        match EntityVocab::new(defs) {
            Ok(v) => v,
            Err(e) => panic!("{e}"),
        }
    }

    fn vocab(defs: &[(&str, bool)]) -> EntityVocab {
        vocab_of(defs.iter().map(|(p, a)| def(p, *a)).collect())
    }

    fn custom(id: &str, actor: bool) -> EntitySubtype {
        EntitySubtype::Custom {
            id: id.into(),
            actor,
        }
    }

    #[test]
    fn the_vocabulary_is_four_long_and_in_tie_break_order() {
        assert_eq!(
            ENTITY_SUBTYPES
                .iter()
                .map(EntitySubtype::as_str)
                .collect::<Vec<_>>(),
            ["person", "agent", "project", "company"]
        );
        for subtype in ENTITY_SUBTYPES {
            assert_eq!(EntitySubtype::parse(subtype.as_str()), Some(subtype));
        }
        assert_eq!(EntitySubtype::parse("team"), None);
    }

    #[test]
    fn bare_entity_name_strips_only_vocabulary_qualifiers() {
        assert_eq!(
            bare_entity_name_in(&EntityVocab::default(), "project:orbit"),
            "orbit"
        );
        assert_eq!(
            bare_entity_name_in(&EntityVocab::default(), "PROJECT:Orbit"),
            "Orbit"
        );
        assert_eq!(
            bare_entity_name_in(&EntityVocab::default(), " person: ada "),
            "ada"
        );
        assert_eq!(
            bare_entity_name_in(&EntityVocab::default(), "system:codex"),
            "system:codex"
        );
        assert_eq!(
            bare_entity_name_in(&EntityVocab::default(), "project:"),
            "project:"
        );
        assert_eq!(
            bare_entity_name_in(&EntityVocab::default(), "  orbit "),
            "orbit"
        );
    }

    #[test]
    fn people_and_agents_are_actors() {
        assert!(EntitySubtype::Person.is_actor());
        assert!(EntitySubtype::Agent.is_actor());
        assert!(!EntitySubtype::Project.is_actor());
        assert!(!EntitySubtype::Company.is_actor());
        assert_eq!(
            classify_entity_subtype_in(&EntityVocab::default(), "agent:codex"),
            Some(EntitySubtype::Agent)
        );
        assert_eq!(
            classify_entity_subtype_in(&EntityVocab::default(), "review-agent"),
            Some(EntitySubtype::Agent)
        );
    }

    #[test]
    fn a_colon_qualifier_is_most_explicit() {
        assert_eq!(
            classify_entity_subtype_in(&EntityVocab::default(), "project:orbit"),
            Some(EntitySubtype::Project)
        );
        assert_eq!(
            classify_entity_subtype_in(&EntityVocab::default(), "Person:Ana"),
            Some(EntitySubtype::Person)
        );
        assert_eq!(
            classify_entity_subtype_in(&EntityVocab::default(), "ACME-company"),
            Some(EntitySubtype::Company)
        );
    }

    #[test]
    fn a_qualifier_outside_the_vocabulary_does_not_block_the_other_forms() {
        assert_eq!(
            classify_entity_subtype_in(&EntityVocab::default(), "system:codex"),
            None
        );
        assert_eq!(
            classify_entity_subtype_in(&EntityVocab::default(), "repo:acme-company"),
            Some(EntitySubtype::Company)
        );
        assert_eq!(
            classify_entity_subtype_in(&EntityVocab::default(), "repo:project-acme"),
            None,
            "a prefix after a colon is not a prefix, and nothing else declares a kind"
        );
        assert_eq!(
            classify_entity_subtype_in(&EntityVocab::default(), "project-acme"),
            Some(EntitySubtype::Project)
        );
    }

    #[test]
    fn a_dash_prefix_beats_a_dash_suffix() {
        assert_eq!(
            classify_entity_subtype_in(&EntityVocab::default(), "project-atlas"),
            Some(EntitySubtype::Project)
        );
        assert_eq!(
            classify_entity_subtype_in(&EntityVocab::default(), "project-atlas-company"),
            Some(EntitySubtype::Project),
            "the prefix loop runs first"
        );
        assert_eq!(
            classify_entity_subtype_in(&EntityVocab::default(), "superaligned-company"),
            Some(EntitySubtype::Company)
        );
        assert_eq!(
            classify_entity_subtype_in(&EntityVocab::default(), "person-a"),
            Some(EntitySubtype::Person)
        );
    }

    #[test]
    fn everything_else_is_untyped_including_a_leading_colon() {
        assert_eq!(
            classify_entity_subtype_in(&EntityVocab::default(), "orbit"),
            None
        );
        assert_eq!(
            classify_entity_subtype_in(&EntityVocab::default(), ""),
            None
        );
        assert_eq!(
            classify_entity_subtype_in(&EntityVocab::default(), "   "),
            None
        );
        assert_eq!(
            classify_entity_subtype_in(&EntityVocab::default(), ":project"),
            None
        );
        assert_eq!(
            classify_entity_subtype_in(&EntityVocab::default(), "company"),
            None,
            "the bare word declares nothing"
        );
    }

    #[test]
    fn majority_then_vocabulary_order_breaks_ties() {
        assert_eq!(majority_subtype(&[]), None);
        assert_eq!(
            majority_subtype(&[
                EntitySubtype::Company,
                EntitySubtype::Company,
                EntitySubtype::Project
            ]),
            Some(EntitySubtype::Company)
        );
        assert_eq!(
            majority_subtype(&[EntitySubtype::Company, EntitySubtype::Project]),
            Some(EntitySubtype::Project),
            "one each falls to vocabulary order"
        );
        assert_eq!(
            majority_subtype(&[EntitySubtype::Company, EntitySubtype::Person]),
            Some(EntitySubtype::Person)
        );
        assert_eq!(
            majority_subtype(&[EntitySubtype::Project]),
            Some(EntitySubtype::Project),
            "one declaration is enough to type a node"
        );
    }

    #[test]
    fn a_custom_prefix_is_recognised_only_with_an_explicit_qualifier() {
        let v = vocab(&[("module", false)]);
        assert_eq!(
            classify_entity_subtype_in(&v, "module:auth"),
            Some(custom("module", false))
        );
        assert_eq!(
            classify_entity_subtype_in(&v, "Module:Auth"),
            Some(custom("module", false))
        );
        assert_eq!(
            classify_entity_subtype_in(&EntityVocab::default(), "module:auth"),
            None
        );
    }

    #[test]
    fn the_dash_heuristics_never_fire_for_custom_types() {
        let v = vocab(&[("service", false), ("module", false)]);
        assert_eq!(classify_entity_subtype_in(&v, "api-service"), None);
        assert_eq!(classify_entity_subtype_in(&v, "service-api"), None);
        assert_eq!(classify_entity_subtype_in(&v, "auth-module"), None);
        assert_eq!(
            classify_entity_subtype_in(&v, "project-acme"),
            Some(EntitySubtype::Project)
        );
    }

    #[test]
    fn a_prefix_outside_the_vocabulary_is_untyped_and_keeps_its_slug() {
        let v = vocab(&[("module", false)]);
        assert_eq!(classify_entity_subtype_in(&v, "ticket:482"), None);
        assert_eq!(bare_entity_name_in(&v, "ticket:482"), "ticket:482");
        assert_eq!(bare_entity_name_in(&v, "module:auth"), "auth");
        assert_eq!(
            bare_entity_name_in(&EntityVocab::default(), "module:auth"),
            "module:auth"
        );
    }

    #[test]
    fn a_custom_actor_type_ranks_as_an_actor() {
        let v = vocab(&[("bot", true), ("module", false)]);
        let bot = classify_entity_subtype_in(&v, "bot:triage");
        assert!(bot.as_ref().is_some_and(EntitySubtype::is_actor));
        let module = classify_entity_subtype_in(&v, "module:auth");
        assert!(!module.as_ref().is_some_and(EntitySubtype::is_actor));
    }

    #[test]
    fn custom_types_break_majority_ties_after_the_built_ins_and_by_id() {
        assert_eq!(
            majority_subtype(&[custom("module", false), EntitySubtype::Project]),
            Some(EntitySubtype::Project)
        );
        assert_eq!(
            majority_subtype(&[custom("module", false), custom("file", false)]),
            Some(custom("file", false))
        );
        assert_eq!(
            majority_subtype(&[custom("file", false), custom("module", false)]),
            Some(custom("file", false))
        );
        assert_eq!(
            majority_subtype(&[
                custom("module", false),
                custom("module", false),
                custom("file", false)
            ]),
            Some(custom("module", false))
        );
    }

    #[test]
    fn a_vocabulary_refuses_a_built_in_a_duplicate_or_a_bad_prefix() {
        assert!(EntityVocab::new(vec![def("person", false)]).is_err());
        assert!(EntityVocab::new(vec![def("module", false), def("module", false)]).is_err());
        assert!(EntityVocab::new(vec![def("", false)]).is_err());
        assert!(EntityVocab::new(vec![def("Module", false)]).is_err());
        assert!(EntityVocab::new(vec![def("a:b", false)]).is_err());
        assert!(EntityVocab::new(vec![def("-x", false)]).is_err());
        assert!(EntityVocab::new(vec![def("my_type-2", false)]).is_ok());
    }

    #[test]
    fn a_namespace_without_a_vocabulary_gets_the_built_ins() {
        let mut by_namespace = BTreeMap::new();
        by_namespace.insert("work".to_owned(), vocab(&[("module", false)]));
        let vocabs = EntityVocabs::new(by_namespace);
        assert_eq!(vocabs.for_namespace("work").extra().len(), 1);
        assert!(vocabs.for_namespace("home").extra().is_empty());
        assert_eq!(
            vocabs.for_namespace("home").lookup("person"),
            Some(EntitySubtype::Person)
        );
    }

    #[test]
    fn merged_vocabularies_keep_the_first_definition_of_a_prefix() {
        let mut by_namespace = BTreeMap::new();
        by_namespace.insert("a".to_owned(), vocab(&[("module", false)]));
        by_namespace.insert("b".to_owned(), vocab(&[("module", true), ("file", false)]));
        let merged = EntityVocabs::new(by_namespace).merged();
        assert_eq!(merged.extra().len(), 2);
        assert_eq!(merged.lookup("module"), Some(custom("module", false)));
        assert_eq!(merged.lookup("file"), Some(custom("file", false)));
    }

    #[test]
    fn a_subtype_serialises_as_its_id_and_reads_back() {
        let json = serde_json::to_string(&custom("module", false)).unwrap_or_default();
        assert_eq!(json, "\"module\"");
        let back: Option<EntitySubtype> = serde_json::from_str("\"module\"").ok();
        assert_eq!(back, Some(custom("module", false)));
        let built_in: Option<EntitySubtype> = serde_json::from_str("\"agent\"").ok();
        assert_eq!(built_in, Some(EntitySubtype::Agent));
    }
}

//! The kinds an entity node can be, matching `apps/server/src/entity-type.ts`.
//!
//! A node's subtype is derived, never stored: it comes from the `entityRef`
//! spellings the memories already carry, so the graph cannot disagree with the
//! records it describes. The vocabulary is closed and code-owned; adding a
//! member means adding its convention, not a config key.

use crate::entity_alias::normalize_entity;

/// In tie-break order.
pub const ENTITY_SUBTYPES: [EntitySubtype; 4] = [
    EntitySubtype::Person,
    EntitySubtype::Agent,
    EntitySubtype::Project,
    EntitySubtype::Company,
];

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum EntitySubtype {
    Person,
    Agent,
    Project,
    Company,
}

impl EntitySubtype {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            EntitySubtype::Person => "person",
            EntitySubtype::Agent => "agent",
            EntitySubtype::Project => "project",
            EntitySubtype::Company => "company",
        }
    }

    #[must_use]
    pub const fn is_actor(self) -> bool {
        matches!(self, EntitySubtype::Person | EntitySubtype::Agent)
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

#[must_use]
pub fn is_entity_subtype(value: &str) -> bool {
    EntitySubtype::parse(value).is_some()
}

/// The kind a single `entityRef` spelling declares, if any.
///
/// Three conventions, most explicit first: a colon qualifier
/// (`project:nevermem`), a dash prefix (`project-endurance`), and a dash suffix
/// (`superaligned-company`). A qualifier outside the vocabulary (`system:codex`,
/// `repo:…`) declares nothing but does not block the other forms, so
/// `repo:acme-company` still reads as a company. Everything else is untyped.
#[must_use]
pub fn classify_entity_subtype(entity_ref: &str) -> Option<EntitySubtype> {
    let normalized = normalize_entity(entity_ref);
    if normalized.is_empty() {
        return None;
    }
    if let Some(colon) = normalized.find(':').filter(|colon| *colon > 0) {
        let qualifier = &normalized[..colon];
        if let Some(subtype) = EntitySubtype::parse(qualifier) {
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
pub fn bare_entity_name(name: &str) -> &str {
    let name = name.trim();
    match name.split_once(':') {
        Some((qualifier, rest))
            if is_entity_subtype(&normalize_entity(qualifier)) && !rest.trim().is_empty() =>
        {
            rest.trim()
        }
        _ => name,
    }
}

/// The subtype a node's contributing refs agree on: the most frequent
/// declaration, with vocabulary order breaking ties. Refs that declare nothing
/// abstain rather than voting untyped, so one declaration is enough to type a
/// node.
#[must_use]
pub fn majority_subtype(declared: &[EntitySubtype]) -> Option<EntitySubtype> {
    if declared.is_empty() {
        return None;
    }
    let mut best: Option<EntitySubtype> = None;
    let mut best_count = 0usize;
    for subtype in ENTITY_SUBTYPES {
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

    #[test]
    fn the_vocabulary_is_four_long_and_in_tie_break_order() {
        assert_eq!(
            ENTITY_SUBTYPES.map(EntitySubtype::as_str),
            ["person", "agent", "project", "company"]
        );
        for subtype in ENTITY_SUBTYPES {
            assert_eq!(EntitySubtype::parse(subtype.as_str()), Some(subtype));
        }
        assert_eq!(EntitySubtype::parse("team"), None);
        assert!(!is_entity_subtype("team"));
        assert!(is_entity_subtype("company"));
    }

    #[test]
    fn bare_entity_name_strips_only_vocabulary_qualifiers() {
        assert_eq!(bare_entity_name("project:nevermem"), "nevermem");
        assert_eq!(bare_entity_name("PROJECT:Nevermem"), "Nevermem");
        assert_eq!(bare_entity_name(" person: ada "), "ada");
        assert_eq!(bare_entity_name("system:codex"), "system:codex");
        assert_eq!(bare_entity_name("project:"), "project:");
        assert_eq!(bare_entity_name("  nevermem "), "nevermem");
    }

    #[test]
    fn people_and_agents_are_actors() {
        assert!(EntitySubtype::Person.is_actor());
        assert!(EntitySubtype::Agent.is_actor());
        assert!(!EntitySubtype::Project.is_actor());
        assert!(!EntitySubtype::Company.is_actor());
        assert_eq!(
            classify_entity_subtype("agent:codex"),
            Some(EntitySubtype::Agent)
        );
        assert_eq!(
            classify_entity_subtype("review-agent"),
            Some(EntitySubtype::Agent)
        );
    }

    #[test]
    fn a_colon_qualifier_is_most_explicit() {
        assert_eq!(
            classify_entity_subtype("project:nevermem"),
            Some(EntitySubtype::Project)
        );
        assert_eq!(
            classify_entity_subtype("Person:Ana"),
            Some(EntitySubtype::Person)
        );
        assert_eq!(
            classify_entity_subtype("ACME-company"),
            Some(EntitySubtype::Company)
        );
    }

    #[test]
    fn a_qualifier_outside_the_vocabulary_does_not_block_the_other_forms() {
        assert_eq!(classify_entity_subtype("system:codex"), None);
        assert_eq!(
            classify_entity_subtype("repo:acme-company"),
            Some(EntitySubtype::Company)
        );
        assert_eq!(
            classify_entity_subtype("repo:project-acme"),
            None,
            "a prefix after a colon is not a prefix, and nothing else declares a kind"
        );
        assert_eq!(
            classify_entity_subtype("project-acme"),
            Some(EntitySubtype::Project)
        );
    }

    #[test]
    fn a_dash_prefix_beats_a_dash_suffix() {
        assert_eq!(
            classify_entity_subtype("project-endurance"),
            Some(EntitySubtype::Project)
        );
        assert_eq!(
            classify_entity_subtype("project-endurance-company"),
            Some(EntitySubtype::Project),
            "the prefix loop runs first"
        );
        assert_eq!(
            classify_entity_subtype("superaligned-company"),
            Some(EntitySubtype::Company)
        );
        assert_eq!(
            classify_entity_subtype("person-a"),
            Some(EntitySubtype::Person)
        );
    }

    #[test]
    fn everything_else_is_untyped_including_a_leading_colon() {
        assert_eq!(classify_entity_subtype("nevermem"), None);
        assert_eq!(classify_entity_subtype(""), None);
        assert_eq!(classify_entity_subtype("   "), None);
        assert_eq!(classify_entity_subtype(":project"), None);
        assert_eq!(
            classify_entity_subtype("company"),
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
}

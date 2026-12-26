use crate::core::entity_alias::normalize_entity;
use crate::core::vocab::Vocabulary;

#[must_use]
pub fn classify_entity_subtype_in(vocab: &Vocabulary, entity_ref: &str) -> Option<String> {
    let normalized = normalize_entity(entity_ref);
    if normalized.is_empty() {
        return None;
    }
    if let Some(colon) = normalized.find(':').filter(|colon| *colon > 0)
        && let Some(def) = vocab.entity(&normalized[..colon])
    {
        return Some(def.prefix.clone());
    }
    let dashed = || vocab.entities().iter().filter(|def| def.dashed);
    for def in dashed() {
        if normalized.starts_with(&format!("{}-", def.prefix)) {
            return Some(def.prefix.clone());
        }
    }
    for def in dashed() {
        if normalized.ends_with(&format!("-{}", def.prefix)) {
            return Some(def.prefix.clone());
        }
    }
    None
}

#[must_use]
pub fn bare_entity_name_in<'a>(vocab: &Vocabulary, name: &'a str) -> &'a str {
    let name = name.trim();
    match name.split_once(':') {
        Some((qualifier, rest))
            if vocab.entity(&normalize_entity(qualifier)).is_some() && !rest.trim().is_empty() =>
        {
            rest.trim()
        }
        _ => name,
    }
}

#[must_use]
pub fn normalize_entity_name_for_type<'a>(
    vocab: &Vocabulary,
    kind: &str,
    name: &'a str,
) -> &'a str {
    let name = name.trim();
    let norm_kind = normalize_entity(kind);
    if vocab.entity(&norm_kind).is_none() {
        return name;
    }
    match name.split_once(':') {
        Some((qualifier, rest))
            if normalize_entity(qualifier) == norm_kind && !rest.trim().is_empty() =>
        {
            rest.trim()
        }
        _ => name,
    }
}

#[must_use]
pub fn majority_subtype(vocab: &Vocabulary, declared: &[String]) -> Option<String> {
    majority_of(vocab, |prefix| {
        declared.iter().filter(|d| **d == prefix).count()
    })
}

#[must_use]
pub fn majority_of(vocab: &Vocabulary, votes: impl Fn(&str) -> usize) -> Option<String> {
    let mut best: Option<&str> = None;
    let mut best_count = 0usize;
    for def in vocab.entities() {
        let count = votes(&def.prefix);
        if count > best_count {
            best = Some(&def.prefix);
            best_count = count;
        }
    }
    best.map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::vocab::{defaults, extended};

    fn some_name(name: &str) -> Option<String> {
        Some(name.to_owned())
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    #[test]
    fn bare_entity_name_strips_only_vocabulary_qualifiers() {
        let d = defaults();
        assert_eq!(bare_entity_name_in(&d, "project:orbit"), "orbit");
        assert_eq!(bare_entity_name_in(&d, "PROJECT:Orbit"), "Orbit");
        assert_eq!(bare_entity_name_in(&d, " person: ada "), "ada");
        assert_eq!(bare_entity_name_in(&d, "system:codex"), "system:codex");
        assert_eq!(bare_entity_name_in(&d, "project:"), "project:");
        assert_eq!(bare_entity_name_in(&d, "  orbit "), "orbit");
    }

    #[test]
    fn the_colon_and_dash_forms_name_actors() {
        let d = defaults();
        assert_eq!(
            classify_entity_subtype_in(&d, "agent:codex"),
            some_name("agent")
        );
        assert_eq!(
            classify_entity_subtype_in(&d, "review-agent"),
            some_name("agent")
        );
    }

    #[test]
    fn a_colon_qualifier_is_most_explicit() {
        let d = defaults();
        assert_eq!(
            classify_entity_subtype_in(&d, "project:orbit"),
            some_name("project")
        );
        assert_eq!(
            classify_entity_subtype_in(&d, "Person:Ana"),
            some_name("person")
        );
        assert_eq!(
            classify_entity_subtype_in(&d, "ACME-company"),
            some_name("company")
        );
    }

    #[test]
    fn a_qualifier_outside_the_vocabulary_does_not_block_the_other_forms() {
        let d = defaults();
        assert_eq!(classify_entity_subtype_in(&d, "system:codex"), None);
        assert_eq!(
            classify_entity_subtype_in(&d, "repo:acme-company"),
            some_name("company")
        );
        assert_eq!(
            classify_entity_subtype_in(&d, "repo:project-acme"),
            None,
            "a prefix after a colon is not a prefix, and nothing else declares a kind"
        );
        assert_eq!(
            classify_entity_subtype_in(&d, "project-acme"),
            some_name("project")
        );
    }

    #[test]
    fn a_dash_prefix_beats_a_dash_suffix() {
        let d = defaults();
        assert_eq!(
            classify_entity_subtype_in(&d, "project-atlas"),
            some_name("project")
        );
        assert_eq!(
            classify_entity_subtype_in(&d, "project-atlas-company"),
            some_name("project"),
            "the prefix loop runs first"
        );
        assert_eq!(
            classify_entity_subtype_in(&d, "superaligned-company"),
            some_name("company")
        );
        assert_eq!(
            classify_entity_subtype_in(&d, "person-a"),
            some_name("person")
        );
    }

    #[test]
    fn everything_else_is_untyped_including_a_leading_colon() {
        let d = defaults();
        assert_eq!(classify_entity_subtype_in(&d, "orbit"), None);
        assert_eq!(classify_entity_subtype_in(&d, ""), None);
        assert_eq!(classify_entity_subtype_in(&d, "   "), None);
        assert_eq!(classify_entity_subtype_in(&d, ":project"), None);
        assert_eq!(
            classify_entity_subtype_in(&d, "company"),
            None,
            "the bare word declares nothing"
        );
    }

    #[test]
    fn majority_then_vocabulary_order_breaks_ties() {
        let d = defaults();
        assert_eq!(majority_subtype(&d, &[]), None);
        assert_eq!(
            majority_subtype(&d, &names(&["company", "company", "project"])),
            some_name("company")
        );
        assert_eq!(
            majority_subtype(&d, &names(&["company", "project"])),
            some_name("project"),
            "one each falls to vocabulary order"
        );
        assert_eq!(
            majority_subtype(&d, &names(&["company", "person"])),
            some_name("person")
        );
        assert_eq!(
            majority_subtype(&d, &names(&["project"])),
            some_name("project"),
            "one declaration is enough to type a node"
        );
    }

    #[test]
    fn a_custom_prefix_is_recognised_only_with_an_explicit_qualifier() {
        let x = extended(&[], &[("module", false)], &[]);
        assert_eq!(
            classify_entity_subtype_in(&x, "module:auth"),
            some_name("module")
        );
        assert_eq!(
            classify_entity_subtype_in(&x, "Module:Auth"),
            some_name("module")
        );
        assert_eq!(classify_entity_subtype_in(&defaults(), "module:auth"), None);
    }

    #[test]
    fn the_dash_heuristics_never_fire_for_custom_types() {
        let x = extended(&[], &[("service", false), ("module", false)], &[]);
        assert_eq!(classify_entity_subtype_in(&x, "api-service"), None);
        assert_eq!(classify_entity_subtype_in(&x, "service-api"), None);
        assert_eq!(classify_entity_subtype_in(&x, "auth-module"), None);
        assert_eq!(
            classify_entity_subtype_in(&x, "project-acme"),
            some_name("project")
        );
    }

    #[test]
    fn a_prefix_outside_the_vocabulary_is_untyped_and_keeps_its_slug() {
        let x = extended(&[], &[("module", false)], &[]);
        assert_eq!(classify_entity_subtype_in(&x, "ticket:482"), None);
        assert_eq!(bare_entity_name_in(&x, "ticket:482"), "ticket:482");
        assert_eq!(bare_entity_name_in(&x, "module:auth"), "auth");
        assert_eq!(
            bare_entity_name_in(&defaults(), "module:auth"),
            "module:auth"
        );
    }

    #[test]
    fn a_custom_actor_type_ranks_as_an_actor() {
        let x = extended(&[], &[("bot", true), ("module", false)], &[]);
        let bot = classify_entity_subtype_in(&x, "bot:triage");
        assert!(bot.as_deref().is_some_and(|b| x.is_actor(b)));
        let module = classify_entity_subtype_in(&x, "module:auth");
        assert!(!module.as_deref().is_some_and(|m| x.is_actor(m)));
    }

    #[test]
    fn custom_ties_follow_vocab_order() {
        let x = extended(&[], &[("module", false), ("file", false)], &[]);
        assert_eq!(
            majority_subtype(&x, &names(&["module", "project"])),
            some_name("project")
        );
        assert_eq!(
            majority_subtype(&x, &names(&["module", "file"])),
            some_name("module")
        );
        assert_eq!(
            majority_subtype(&x, &names(&["file", "module"])),
            some_name("module")
        );
        assert_eq!(
            majority_subtype(&x, &names(&["module", "module", "file"])),
            some_name("module")
        );
    }

    #[test]
    fn normalize_entity_name_for_type_strips_only_matching_entity_prefix() {
        let d = defaults();
        assert_eq!(
            normalize_entity_name_for_type(&d, "project", "project:superaligned"),
            "superaligned"
        );
        assert_eq!(
            normalize_entity_name_for_type(&d, "project", "  PROJECT: superaligned  "),
            "superaligned"
        );
        assert_eq!(
            normalize_entity_name_for_type(&d, "project", "superaligned"),
            "superaligned"
        );
        assert_eq!(
            normalize_entity_name_for_type(&d, "project", "person:superaligned"),
            "person:superaligned"
        );
        assert_eq!(
            normalize_entity_name_for_type(&d, "project", "project:"),
            "project:"
        );
        assert_eq!(
            normalize_entity_name_for_type(&d, "project", "project:   "),
            "project:"
        );
        assert_eq!(
            normalize_entity_name_for_type(&d, "unknown", "unknown:superaligned"),
            "unknown:superaligned"
        );
    }
}

//! Association by entity reference, not by edge store.
//!
//! Related entities come from what the memories themselves declare, so this
//! does not depend on the edge store: it never consulted it to begin with.

use std::collections::{BTreeSet, HashMap};

use crate::entity_type::{
    EntitySubtype, EntityVocab, bare_entity_name_in, classify_entity_subtype_in,
};
use crate::js_text::js_trim;
use crate::source::MemorySource;
use crate::temporal::{is_current, is_derived};
use crate::types::MemoryFile;

const MAX_ENTITIES: usize = 5;
const MAX_SUPPORTING: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntityCard {
    pub entity_ref: String,
    pub supporting: Vec<String>,
}

/// The resolved name a reference maps to: the caller's alias resolver, or the
/// trimmed lowercase spelling without one.
#[must_use]
pub fn default_resolve(entity_ref: &str) -> String {
    entity_ref.trim().to_lowercase()
}

/// Collects the cards a set of seeds implies.
///
/// Cards are keyed on resolved identity, so two spellings of one entity produce
/// one card rather than two half-populated ones. The card carries the resolved
/// name too: labelling it with whichever spelling came first put
/// `project:orbit` in the assembled context long after the merge.
///
/// `corpus` is the read set's memories, in read order — the caller reads them
/// exactly as `buildEntitySection` did in Node, and passing them in keeps this
/// function pure.
#[must_use]
pub fn collect_entity_cards(
    corpus: &[&MemoryFile],
    seeds: &[MemoryFile],
    as_of_ms: f64,
    resolve: Option<&dyn Fn(&str) -> String>,
    excluded: &BTreeSet<String>,
) -> Vec<EntityCard> {
    collect_entity_cards_in(
        &EntityVocab::default(),
        corpus,
        seeds,
        as_of_ms,
        resolve,
        excluded,
    )
}

#[must_use]
pub fn collect_entity_cards_in(
    vocab: &EntityVocab,
    corpus: &[&MemoryFile],
    seeds: &[MemoryFile],
    as_of_ms: f64,
    resolve: Option<&dyn Fn(&str) -> String>,
    excluded: &BTreeSet<String>,
) -> Vec<EntityCard> {
    let resolve_ref = |entity_ref: &str| match resolve {
        Some(resolve) => resolve(entity_ref),
        None => default_resolve(entity_ref),
    };
    let refs = seed_identities(vocab, seeds, &resolve_ref);
    if refs.is_empty() {
        return Vec::new();
    }

    let seed_ids: BTreeSet<&str> = seeds
        .iter()
        .filter_map(|seed| seed.frontmatter.id())
        .collect();

    // Conclusions never appear as supporting text: the entities section is a
    // read path like any other, and a card is exactly the back door a caller
    // who asked for observations only would not think to close. `excluded`
    // carries the inputs a conclusion displaced, so they do not walk back in
    // here either.
    let mut about: Vec<Vec<&MemoryFile>> = vec![Vec::new(); refs.len()];
    for memory in corpus {
        let Some(reference) = memory
            .frontmatter
            .get("entityRef")
            .and_then(crate::js_json::JsonValue::as_str)
            .map(js_trim)
        else {
            continue;
        };
        let identity = resolve_ref(reference);
        let Some(slot) = refs.iter().position(|r| *r == identity) else {
            continue;
        };
        if is_current(&memory.frontmatter, as_of_ms)
            && !is_derived(&memory.frontmatter)
            && !memory
                .frontmatter
                .id()
                .is_some_and(|id| excluded.contains(id))
        {
            about[slot].push(memory);
        }
    }

    refs.into_iter()
        .zip(about)
        .map(|(identity, live)| {
            let mut supporting: Vec<(String, String)> = live
                .iter()
                .filter_map(|memory| {
                    let id = memory.frontmatter.id()?;
                    if seed_ids.contains(id) {
                        return None;
                    }
                    Some((id.to_owned(), memory.content.clone()))
                })
                .collect();
            supporting.sort_by(|a, b| a.0.cmp(&b.0));
            EntityCard {
                entity_ref: identity,
                supporting: supporting
                    .into_iter()
                    .take(MAX_SUPPORTING)
                    .map(|(_, content)| content)
                    .collect(),
            }
        })
        .collect()
}

/// The rendered `entities` section: `### <entity>` plus up to three supporting
/// bullets, cards separated by a blank line. Empty when no card has text.
#[must_use]
pub fn build_entity_section(
    corpus: &[&MemoryFile],
    seeds: &[MemoryFile],
    as_of_ms: f64,
    resolve: Option<&dyn Fn(&str) -> String>,
    excluded: &BTreeSet<String>,
) -> String {
    build_entity_section_in(
        &EntityVocab::default(),
        corpus,
        seeds,
        as_of_ms,
        resolve,
        excluded,
    )
}

#[must_use]
pub fn build_entity_section_in(
    vocab: &EntityVocab,
    corpus: &[&MemoryFile],
    seeds: &[MemoryFile],
    as_of_ms: f64,
    resolve: Option<&dyn Fn(&str) -> String>,
    excluded: &BTreeSet<String>,
) -> String {
    render_cards(
        vocab,
        collect_entity_cards_in(vocab, corpus, seeds, as_of_ms, resolve, excluded),
    )
}

fn seed_identities(
    vocab: &EntityVocab,
    seeds: &[MemoryFile],
    resolve_ref: &dyn Fn(&str) -> String,
) -> Vec<String> {
    let mut found: Vec<(String, bool)> = Vec::new();
    for seed in seeds {
        let Some(reference) = seed
            .frontmatter
            .get("entityRef")
            .and_then(crate::js_json::JsonValue::as_str)
            .map(js_trim)
            .filter(|reference| !reference.is_empty())
        else {
            continue;
        };
        let identity = resolve_ref(reference);
        if found.iter().any(|(known, _)| *known == identity) {
            continue;
        }
        let actor = classify_entity_subtype_in(vocab, reference)
            .or_else(|| classify_entity_subtype_in(vocab, &identity))
            .as_ref()
            .is_some_and(EntitySubtype::is_actor);
        found.push((identity, actor));
    }
    found.sort_by_key(|(_, actor)| !*actor);
    found
        .into_iter()
        .take(MAX_ENTITIES)
        .map(|(identity, _)| identity)
        .collect()
}

#[derive(Clone, Debug, Default)]
pub struct EntityIndex {
    members: HashMap<String, Vec<String>>,
}

impl EntityIndex {
    #[must_use]
    pub fn build<'a>(
        files: impl Iterator<Item = &'a MemoryFile>,
        resolve: &dyn Fn(&str) -> String,
    ) -> Self {
        let mut members: HashMap<String, Vec<String>> = HashMap::new();
        for file in files {
            let Some(reference) = file
                .frontmatter
                .get("entityRef")
                .and_then(crate::js_json::JsonValue::as_str)
                .map(js_trim)
            else {
                continue;
            };
            let Some(id) = file.frontmatter.id() else {
                continue;
            };
            members
                .entry(resolve(reference))
                .or_default()
                .push(id.to_owned());
        }
        for ids in members.values_mut() {
            ids.sort_unstable();
            ids.dedup();
        }
        Self { members }
    }

    fn of(&self, identity: &str) -> &[String] {
        self.members.get(identity).map_or(&[], Vec::as_slice)
    }
}

#[must_use]
pub fn build_entity_section_indexed(
    index: &EntityIndex,
    source: &dyn MemorySource,
    seeds: &[MemoryFile],
    as_of_ms: f64,
    resolve: Option<&dyn Fn(&str) -> String>,
    excluded: &BTreeSet<String>,
) -> String {
    let vocab = EntityVocab::default();
    let resolve_ref = |entity_ref: &str| match resolve {
        Some(resolve) => resolve(entity_ref),
        None => default_resolve(entity_ref),
    };
    let refs = seed_identities(&vocab, seeds, &resolve_ref);
    let seed_ids: BTreeSet<&str> = seeds
        .iter()
        .filter_map(|seed| seed.frontmatter.id())
        .collect();
    let cards: Vec<EntityCard> = refs
        .into_iter()
        .map(|identity| {
            let supporting: Vec<String> = index
                .of(&identity)
                .iter()
                .filter(|id| !seed_ids.contains(id.as_str()) && !excluded.contains(*id))
                .filter_map(|id| source.get_memory_by_id(id))
                .filter(|memory| {
                    is_current(&memory.frontmatter, as_of_ms) && !is_derived(&memory.frontmatter)
                })
                .take(MAX_SUPPORTING)
                .map(|memory| memory.content)
                .collect();
            EntityCard {
                entity_ref: identity,
                supporting,
            }
        })
        .collect();
    render_cards(&vocab, cards)
}

fn render_cards(vocab: &EntityVocab, cards: Vec<EntityCard>) -> String {
    let with_content: Vec<EntityCard> = cards
        .into_iter()
        .filter(|card| !card.supporting.is_empty())
        .collect();
    if with_content.is_empty() {
        return String::new();
    }
    with_content
        .iter()
        .map(|card| {
            let mut lines = vec![format!(
                "### {}",
                bare_entity_name_in(vocab, &card.entity_ref)
            )];
            lines.extend(card.supporting.iter().map(|text| format!("- {text}")));
            lines.join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{MemoryCategory, MemoryFrontmatter};

    fn mem(id: &str, content: &str, namespace: &str, over: &[(&str, &str)]) -> MemoryFile {
        let mut frontmatter = MemoryFrontmatter::new(
            id,
            MemoryCategory::Fact,
            "2026-03-01T00:00:00.000Z",
            "2026-03-01T00:00:00.000Z",
            "test",
            namespace,
        );
        for (key, value) in over {
            frontmatter.set(*key, *value);
        }
        MemoryFile {
            locator: format!("{namespace}/memories/2026-03-01/{id}.md"),
            frontmatter,
            content: content.to_owned(),
        }
    }

    const JUL: f64 = 1_783_814_400_000.0; // 2026-07-09

    #[test]
    fn a_card_carries_the_canonical_name_and_the_other_memories_about_it() {
        let corpus = [
            mem(
                "seed1",
                "the staging cluster runs on port 3000",
                "team",
                &[("entityRef", "svc-staging")],
            ),
            mem(
                "seed2",
                "staging is owned by the platform team",
                "team",
                &[("entityRef", "svc-staging")],
            ),
            mem(
                "other",
                "staging has a maintenance window",
                "team",
                &[("entityRef", "svc-staging")],
            ),
        ];
        let seeds = vec![corpus[0].clone()];
        let cards = collect_entity_cards(
            &corpus.iter().collect::<Vec<_>>(),
            &seeds,
            JUL,
            None,
            &BTreeSet::new(),
        );
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].entity_ref, "svc-staging");
        assert_eq!(
            cards[0].supporting,
            [
                "staging has a maintenance window",
                "staging is owned by the platform team"
            ],
            "supporting text is sorted by id and excludes the seed"
        );
    }

    #[test]
    fn supporting_text_is_capped_at_three_oldest_ids() {
        let mut corpus = vec![mem("seed", "the seed", "team", &[("entityRef", "acme")])];
        for index in 0..6 {
            corpus.push(mem(
                &format!("m{index}"),
                &format!("fact number {index} about acme"),
                "team",
                &[("entityRef", "acme")],
            ));
        }
        let seeds = vec![corpus[0].clone()];
        let cards = collect_entity_cards(
            &corpus.iter().collect::<Vec<_>>(),
            &seeds,
            JUL,
            None,
            &BTreeSet::new(),
        );
        assert_eq!(cards[0].supporting.len(), 3);
        assert_eq!(cards[0].supporting[0], "fact number 0 about acme");
    }

    #[test]
    fn cards_are_capped_at_five_entities_in_seed_order() {
        let mut seeds = Vec::new();
        for index in 0..8 {
            seeds.push(mem(
                &format!("s{index}"),
                "seed",
                "team",
                &[("entityRef", &format!("ent-{index}"))],
            ));
        }
        let cards = collect_entity_cards(
            &seeds.iter().collect::<Vec<_>>(),
            &seeds,
            JUL,
            None,
            &BTreeSet::new(),
        );
        assert_eq!(cards.len(), 5);
        assert_eq!(cards[4].entity_ref, "ent-4");
    }

    #[test]
    fn a_conclusion_never_leaks_into_a_card_and_neither_does_displaced_evidence() {
        let corpus = [
            mem(
                "obs1",
                "the office is in Lisbon",
                "team",
                &[("entityRef", "office")],
            ),
            mem(
                "obs2",
                "the office has forty desks",
                "team",
                &[("entityRef", "office")],
            ),
            mem(
                "concluded",
                "the office grew steadily in Lisbon",
                "team",
                &[
                    ("entityRef", "office"),
                    ("derivedFrom", "[\"obs1\",\"obs2\"]"),
                ],
            ),
        ];
        let seeds = vec![corpus[0].clone()];
        let excluded: BTreeSet<String> = ["obs1".to_owned()].into_iter().collect();
        let cards = collect_entity_cards(
            &corpus.iter().collect::<Vec<_>>(),
            &seeds,
            JUL,
            None,
            &excluded,
        );
        assert_eq!(
            cards[0].supporting,
            ["the office has forty desks"],
            "the conclusion stays out and the displaced observation stays out"
        );
    }

    #[test]
    fn a_superseded_neighbour_is_not_supporting_text() {
        let mut superseded = mem(
            "old",
            "escalations went to Priya",
            "team",
            &[("entityRef", "svc")],
        );
        superseded.frontmatter.set("status", "superseded");
        superseded
            .frontmatter
            .set("invalid_at", "2026-06-01T00:00:00.000Z");
        let corpus = [
            mem("seed", "the seed", "team", &[("entityRef", "svc")]),
            superseded,
        ];
        let seeds = vec![corpus[0].clone()];
        let cards = collect_entity_cards(
            &corpus.iter().collect::<Vec<_>>(),
            &seeds,
            JUL,
            None,
            &BTreeSet::new(),
        );
        assert!(
            cards[0].supporting.is_empty(),
            "an expired record supports nothing"
        );
    }

    #[test]
    fn an_alias_resolver_folds_two_spellings_into_one_card() {
        let corpus = [
            mem(
                "m1",
                "orbit stores atomic claims",
                "team",
                &[("entityRef", "orbit")],
            ),
            mem(
                "m2",
                "the project ships an mcp surface",
                "team",
                &[("entityRef", "project:orbit")],
            ),
            mem(
                "m3",
                "the project runs a nightly pass",
                "team",
                &[("entityRef", "project:orbit")],
            ),
        ];
        let table = crate::entity_alias::build_alias_table(&[crate::entity_alias::AliasEntry {
            from: "project:orbit".to_owned(),
            to: "orbit".to_owned(),
            verdict: crate::entity_alias::Verdict::Same,
            at: String::new(),
            reason: None,
        }]);
        let resolve = |reference: &str| table.resolve(reference);
        let seeds = vec![corpus[1].clone()];
        let cards = collect_entity_cards(
            &corpus.iter().collect::<Vec<_>>(),
            &seeds,
            JUL,
            Some(&resolve),
            &BTreeSet::new(),
        );
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].entity_ref, "orbit");
        assert_eq!(cards[0].supporting.len(), 2);
    }

    #[test]
    fn the_rendered_section_is_the_recorded_shape() {
        let corpus = [
            mem("seed", "the seed", "team", &[("entityRef", "svc-staging")]),
            mem(
                "other",
                "staging is owned by the platform team",
                "team",
                &[("entityRef", "svc-staging")],
            ),
        ];
        let seeds = vec![corpus[0].clone()];
        assert_eq!(
            build_entity_section(
                &corpus.iter().collect::<Vec<_>>(),
                &seeds,
                JUL,
                None,
                &BTreeSet::new()
            ),
            "### svc-staging\n- staging is owned by the platform team"
        );
    }

    #[test]
    fn a_qualified_entity_renders_its_bare_heading() {
        let corpus = [
            mem(
                "seed",
                "the seed",
                "team",
                &[("entityRef", "project:orbit")],
            ),
            mem(
                "other",
                "orbit ships weekly",
                "team",
                &[("entityRef", "project:orbit")],
            ),
        ];
        let seeds = vec![corpus[0].clone()];
        assert_eq!(
            build_entity_section(
                &corpus.iter().collect::<Vec<_>>(),
                &seeds,
                JUL,
                None,
                &BTreeSet::new()
            ),
            "### orbit\n- orbit ships weekly"
        );
    }

    #[test]
    fn a_seed_without_an_entity_ref_produces_no_card() {
        let corpus = [mem("seed", "no entity here", "team", &[])];
        let seeds = vec![corpus[0].clone()];
        assert!(
            collect_entity_cards(
                &corpus.iter().collect::<Vec<_>>(),
                &seeds,
                JUL,
                None,
                &BTreeSet::new()
            )
            .is_empty()
        );
        assert_eq!(
            build_entity_section(
                &corpus.iter().collect::<Vec<_>>(),
                &seeds,
                JUL,
                None,
                &BTreeSet::new()
            ),
            ""
        );
    }

    #[test]
    fn an_entity_with_no_supporting_text_produces_no_card_section() {
        let corpus = [mem("seed", "the seed", "team", &[("entityRef", "lonely")])];
        let seeds = vec![corpus[0].clone()];
        let cards = collect_entity_cards(
            &corpus.iter().collect::<Vec<_>>(),
            &seeds,
            JUL,
            None,
            &BTreeSet::new(),
        );
        assert_eq!(cards.len(), 1);
        assert!(cards[0].supporting.is_empty());
        assert_eq!(
            build_entity_section(
                &corpus.iter().collect::<Vec<_>>(),
                &seeds,
                JUL,
                None,
                &BTreeSet::new()
            ),
            ""
        );
    }

    #[test]
    fn people_and_agents_lead_the_cards_and_survive_the_cap() {
        let names = [
            "svc-a",
            "svc-b",
            "svc-c",
            "svc-d",
            "svc-e",
            "person:ana",
            "agent:codex",
        ];
        let corpus: Vec<MemoryFile> = names
            .iter()
            .enumerate()
            .map(|(i, name)| mem(&format!("m{i}"), "fact", "team", &[("entityRef", *name)]))
            .collect();
        let refs: Vec<&MemoryFile> = corpus.iter().collect();
        let cards = collect_entity_cards(&refs, &corpus, JUL, None, &BTreeSet::new());
        let order: Vec<&str> = cards.iter().map(|card| card.entity_ref.as_str()).collect();
        assert_eq!(order.len(), MAX_ENTITIES);
        assert_eq!(order[..2], ["person:ana", "agent:codex"]);
    }

    #[test]
    fn the_indexed_section_reads_the_same_as_the_corpus_scan() {
        let mut corpus = vec![
            mem("seed", "the seed", "team", &[("entityRef", "Acme")]),
            mem(
                "p1",
                "acme pays on friday",
                "team",
                &[("entityRef", " acme ")],
            ),
            mem(
                "p2",
                "acme renews in june",
                "team",
                &[("entityRef", "ACME")],
            ),
            mem(
                "p3",
                "acme has two offices",
                "team",
                &[("entityRef", "acme")],
            ),
            mem("p4", "acme hired a CTO", "team", &[("entityRef", "acme")]),
            mem(
                "other",
                "orbit ships weekly",
                "team",
                &[("entityRef", "orbit")],
            ),
        ];
        let mut old = mem("old", "acme used Basalt", "team", &[("entityRef", "acme")]);
        old.frontmatter.set("status", "superseded");
        old.frontmatter
            .set("invalid_at", "2026-06-01T00:00:00.000Z");
        corpus.push(old);
        corpus.push(mem(
            "concluded",
            "acme is steady",
            "team",
            &[("entityRef", "acme"), ("derivedFrom", "[\"p1\"]")],
        ));
        let seeds = vec![corpus[0].clone()];
        let refs: Vec<&MemoryFile> = corpus.iter().collect();
        let mut source = crate::source::MapSource::new();
        for file in &corpus {
            source.push(file.clone());
        }
        let index = EntityIndex::build(corpus.iter(), &default_resolve);
        for excluded in [BTreeSet::new(), ["p2".to_owned()].into_iter().collect()] {
            let want = build_entity_section(&refs, &seeds, JUL, None, &excluded);
            let got = build_entity_section_indexed(&index, &source, &seeds, JUL, None, &excluded);
            assert_eq!(got, want);
            assert!(got.contains("### acme"), "{got}");
        }
    }
}

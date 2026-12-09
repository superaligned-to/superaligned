use std::cmp::Ordering;
use std::collections::BTreeSet;

use crate::core::entity_index::{EntityIndex, supporting_sort_key};
use crate::core::entity_type::classify_entity_subtype_in;
use crate::core::source::MemorySource;
use crate::core::temporal::{is_archived_or_retired, is_current, is_derived};
use crate::core::types::MemoryFile;
use crate::core::vocab::Vocabulary;

const MAX_ENTITIES: usize = 5;
const MAX_SUPPORTING: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntityCard {
    pub entity_ref: String,
    pub supporting: Vec<String>,
}

#[must_use]
pub fn default_resolve(entity_ref: &str) -> String {
    entity_ref.trim().to_lowercase()
}

fn supporting_rank(file: &MemoryFile) -> (f64, f64, &str) {
    let (importance, time_ms) = supporting_sort_key(file);
    let id = file.frontmatter.id().unwrap_or_default();
    (importance, time_ms, id)
}

fn cmp_rank_key(a: &(f64, f64, &str), b: &(f64, f64, &str)) -> Ordering {
    b.0.total_cmp(&a.0)
        .then_with(|| b.1.total_cmp(&a.1))
        .then_with(|| a.2.cmp(b.2))
}

fn collect_entity_cards_with_roles(
    vocab: &Vocabulary,
    corpus: &[&MemoryFile],
    seeds: &[MemoryFile],
    as_of_ms: f64,
    resolve: Option<&dyn Fn(&str) -> String>,
    excluded: &BTreeSet<String>,
    admit: Option<&dyn Fn(&MemoryFile) -> bool>,
) -> Vec<(EntityCard, bool)> {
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

    let mut about: Vec<Vec<&MemoryFile>> = vec![Vec::new(); refs.len()];
    for memory in corpus {
        let Some(reference) = memory
            .frontmatter
            .get("entityRef")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
        else {
            continue;
        };
        let identity = resolve_ref(reference);
        let Some(slot) = refs.iter().position(|(r, _)| *r == identity) else {
            continue;
        };
        let admitted = match admit {
            Some(pred) => pred(memory),
            None => {
                is_current(&memory.frontmatter, as_of_ms)
                    && !is_archived_or_retired(&memory.frontmatter)
            }
        };
        if admitted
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
        .map(|((identity, actor), live)| {
            let mut top: Vec<((f64, f64, &str), &MemoryFile)> =
                Vec::with_capacity(MAX_SUPPORTING + 1);
            for memory in live {
                if !memory
                    .frontmatter
                    .id()
                    .is_some_and(|id| !seed_ids.contains(id))
                {
                    continue;
                }
                let key = supporting_rank(memory);
                let pos = top
                    .iter()
                    .position(|(held, _)| cmp_rank_key(&key, held) == Ordering::Less)
                    .unwrap_or(top.len());
                if pos < MAX_SUPPORTING {
                    top.insert(pos, (key, memory));
                    if top.len() > MAX_SUPPORTING {
                        top.pop();
                    }
                }
            }
            (
                EntityCard {
                    entity_ref: identity,
                    supporting: top
                        .into_iter()
                        .map(|(_, memory)| memory.content.clone())
                        .collect(),
                },
                actor,
            )
        })
        .collect()
}

#[cfg(test)]
#[must_use]
fn collect_entity_cards_in(
    vocab: &Vocabulary,
    corpus: &[&MemoryFile],
    seeds: &[MemoryFile],
    as_of_ms: f64,
    resolve: Option<&dyn Fn(&str) -> String>,
    excluded: &BTreeSet<String>,
) -> Vec<EntityCard> {
    collect_entity_cards_with_roles(vocab, corpus, seeds, as_of_ms, resolve, excluded, None)
        .into_iter()
        .map(|(card, _)| card)
        .collect()
}

#[cfg(test)]
#[must_use]
fn build_entity_section(
    vocab: &Vocabulary,
    corpus: &[&MemoryFile],
    seeds: &[MemoryFile],
    as_of_ms: f64,
    resolve: Option<&dyn Fn(&str) -> String>,
    excluded: &BTreeSet<String>,
) -> String {
    build_entity_section_where(vocab, corpus, seeds, as_of_ms, resolve, excluded, None)
}

#[must_use]
pub fn build_entity_section_where(
    vocab: &Vocabulary,
    corpus: &[&MemoryFile],
    seeds: &[MemoryFile],
    as_of_ms: f64,
    resolve: Option<&dyn Fn(&str) -> String>,
    excluded: &BTreeSet<String>,
    admit: Option<&dyn Fn(&MemoryFile) -> bool>,
) -> String {
    render_cards(
        vocab,
        collect_entity_cards_with_roles(vocab, corpus, seeds, as_of_ms, resolve, excluded, admit),
    )
}

fn seed_identities(
    vocab: &Vocabulary,
    seeds: &[MemoryFile],
    resolve_ref: &dyn Fn(&str) -> String,
) -> Vec<(String, bool)> {
    let mut found: Vec<(String, bool)> = Vec::new();
    for seed in seeds {
        let Some(reference) = seed
            .frontmatter
            .get("entityRef")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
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
            .as_deref()
            .is_some_and(|s| vocab.is_actor(s));
        found.push((identity, actor));
    }
    found.sort_by_key(|(_, actor)| !*actor);
    found.into_iter().take(MAX_ENTITIES).collect()
}

#[cfg(test)]
#[must_use]
fn build_entity_section_indexed(
    vocab: &Vocabulary,
    index: &EntityIndex,
    source: &dyn MemorySource,
    seeds: &[MemoryFile],
    as_of_ms: f64,
    resolve: Option<&dyn Fn(&str) -> String>,
    excluded: &BTreeSet<String>,
) -> String {
    build_entity_section_indexed_where(
        vocab, index, source, seeds, as_of_ms, resolve, excluded, None,
    )
}

#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn build_entity_section_indexed_where(
    vocab: &Vocabulary,
    index: &EntityIndex,
    source: &dyn MemorySource,
    seeds: &[MemoryFile],
    as_of_ms: f64,
    resolve: Option<&dyn Fn(&str) -> String>,
    excluded: &BTreeSet<String>,
    admit: Option<&dyn Fn(&MemoryFile) -> bool>,
) -> String {
    let resolve_ref = |entity_ref: &str| match resolve {
        Some(resolve) => resolve(entity_ref),
        None => default_resolve(entity_ref),
    };
    let refs = seed_identities(vocab, seeds, &resolve_ref);
    if refs.is_empty() {
        return String::new();
    }
    let seed_ids: BTreeSet<&str> = seeds
        .iter()
        .filter_map(|seed| seed.frontmatter.id())
        .collect();
    let cards: Vec<(EntityCard, bool)> = refs
        .into_iter()
        .map(|(identity, actor)| {
            let mut supporting: Vec<String> = Vec::with_capacity(MAX_SUPPORTING);
            for id in index.supporting_ids(&identity, as_of_ms) {
                if seed_ids.contains(id) || excluded.contains(id) {
                    continue;
                }
                let Some(memory) = source.get_memory_by_id(id) else {
                    continue;
                };
                let admitted = match admit {
                    Some(pred) => pred(&memory),
                    None => {
                        is_current(&memory.frontmatter, as_of_ms)
                            && !is_archived_or_retired(&memory.frontmatter)
                    }
                };
                if admitted && !is_derived(&memory.frontmatter) {
                    supporting.push(memory.content);
                    if supporting.len() == MAX_SUPPORTING {
                        break;
                    }
                }
            }
            (
                EntityCard {
                    entity_ref: identity,
                    supporting,
                },
                actor,
            )
        })
        .collect();
    render_cards(vocab, cards)
}

fn entity_heading(vocab: &Vocabulary, entity_ref: &str, actor_hint: bool) -> String {
    let name = entity_ref.trim();
    let actor = actor_hint
        || classify_entity_subtype_in(vocab, name)
            .as_deref()
            .is_some_and(|s| vocab.is_actor(s));
    if actor {
        format!("### {name} (actor)")
    } else {
        format!("### {name}")
    }
}

fn render_cards(vocab: &Vocabulary, cards: Vec<(EntityCard, bool)>) -> String {
    let with_content: Vec<(EntityCard, bool)> = cards
        .into_iter()
        .filter(|(card, _)| !card.supporting.is_empty())
        .collect();
    if with_content.is_empty() {
        return String::new();
    }
    with_content
        .iter()
        .map(|(card, actor)| {
            let mut lines = vec![entity_heading(vocab, &card.entity_ref, *actor)];
            lines.extend(card.supporting.iter().map(|text| format!("- {text}")));
            lines.join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::MemoryFrontmatter;
    use crate::memory::FIXTURE;

    fn mem(id: &str, content: &str, namespace: &str, over: &[(&str, &str)]) -> MemoryFile {
        let mut frontmatter = MemoryFrontmatter::new(
            id,
            "fact",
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

    const JUL: f64 = 1_783_814_400_000.0;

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
        let cards = collect_entity_cards_in(
            &FIXTURE,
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
        let cards = collect_entity_cards_in(
            &FIXTURE,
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
        let cards = collect_entity_cards_in(
            &FIXTURE,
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
        let cards = collect_entity_cards_in(
            &FIXTURE,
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
        let cards = collect_entity_cards_in(
            &FIXTURE,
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
        let table = crate::core::entity_alias::build_alias_table(&[
            crate::core::entity_alias::AliasEntry {
                from: "project:orbit".to_owned(),
                to: "orbit".to_owned(),
                verdict: crate::core::entity_alias::Verdict::Same,
                at: String::new(),
                reason: None,
            },
        ]);
        let resolve = |reference: &str| table.resolve(reference);
        let seeds = vec![corpus[1].clone()];
        let cards = collect_entity_cards_in(
            &FIXTURE,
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
                &FIXTURE,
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
    fn a_qualified_entity_preserves_its_prefix_and_marks_actors() {
        let corpus = [
            mem(
                "seed-actor",
                "alice leads the release",
                "team",
                &[("entityRef", "person:alice")],
            ),
            mem(
                "actor-support",
                "alice reviews every migration",
                "team",
                &[("entityRef", "person:alice")],
            ),
            mem(
                "seed-repo",
                "orbit builds with cargo",
                "team",
                &[("entityRef", "repository:orbit")],
            ),
            mem(
                "repo-support",
                "orbit ships weekly",
                "team",
                &[("entityRef", "repository:orbit")],
            ),
        ];
        let seeds = vec![corpus[0].clone(), corpus[2].clone()];
        assert_eq!(
            build_entity_section(
                &FIXTURE,
                &corpus.iter().collect::<Vec<_>>(),
                &seeds,
                JUL,
                None,
                &BTreeSet::new()
            ),
            "### person:alice (actor)\n- alice reviews every migration\n\n### repository:orbit\n- orbit ships weekly"
        );
    }

    #[test]
    fn supporting_memories_sort_by_importance_then_recency_then_id() {
        let mut high_old = mem(
            "z-high",
            "critical migration rule",
            "team",
            &[("entityRef", "repository:orbit")],
        );
        high_old
            .frontmatter
            .set("importance", serde_json::json!({"score": 0.9}));
        high_old
            .frontmatter
            .set("observedAt", "2026-01-01T00:00:00.000Z");

        let mut mid_new = mem(
            "m-new",
            "recent deployment note",
            "team",
            &[("entityRef", "repository:orbit")],
        );
        mid_new
            .frontmatter
            .set("importance", serde_json::json!({"score": 0.6}));
        mid_new
            .frontmatter
            .set("observedAt", "2026-05-15T00:00:00.000Z");

        let mut mid_old = mem(
            "a-old",
            "older deployment note",
            "team",
            &[("entityRef", "repository:orbit")],
        );
        mid_old
            .frontmatter
            .set("importance", serde_json::json!({"score": 0.6}));
        mid_old
            .frontmatter
            .set("observedAt", "2026-02-01T00:00:00.000Z");

        let low = mem(
            "0-low",
            "low priority trivia",
            "team",
            &[("entityRef", "repository:orbit")],
        );

        let corpus = vec![
            mem(
                "seed",
                "the seed",
                "team",
                &[("entityRef", "repository:orbit")],
            ),
            low,
            mid_old,
            mid_new,
            high_old,
        ];
        let seeds = vec![corpus[0].clone()];
        let refs: Vec<&MemoryFile> = corpus.iter().collect();
        let cards = collect_entity_cards_in(&FIXTURE, &refs, &seeds, JUL, None, &BTreeSet::new());
        assert_eq!(
            cards[0].supporting,
            [
                "critical migration rule",
                "recent deployment note",
                "older deployment note",
            ]
        );

        let mut source = crate::core::source::MapSource::new();
        for file in &corpus {
            source.push(file.clone());
        }
        let index = EntityIndex::build(corpus.iter(), &default_resolve);
        assert_eq!(
            build_entity_section_indexed(
                &FIXTURE,
                &index,
                &source,
                &seeds,
                JUL,
                None,
                &BTreeSet::new(),
            ),
            build_entity_section(&FIXTURE, &refs, &seeds, JUL, None, &BTreeSet::new()),
        );
    }

    #[test]
    fn a_seed_without_an_entity_ref_produces_no_card() {
        let corpus = [mem("seed", "no entity here", "team", &[])];
        let seeds = vec![corpus[0].clone()];
        assert!(
            collect_entity_cards_in(
                &FIXTURE,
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
                &FIXTURE,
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
        let cards = collect_entity_cards_in(
            &FIXTURE,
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
                &FIXTURE,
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
        let cards = collect_entity_cards_in(&FIXTURE, &refs, &corpus, JUL, None, &BTreeSet::new());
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
        let mut source = crate::core::source::MapSource::new();
        for file in &corpus {
            source.push(file.clone());
        }
        let index = EntityIndex::build(corpus.iter(), &default_resolve);
        for excluded in [BTreeSet::new(), ["p2".to_owned()].into_iter().collect()] {
            let want = build_entity_section(&FIXTURE, &refs, &seeds, JUL, None, &excluded);
            let got = build_entity_section_indexed(
                &FIXTURE, &index, &source, &seeds, JUL, None, &excluded,
            );
            assert_eq!(got, want);
            assert!(got.contains("### acme"), "{got}");
        }
    }

    #[test]
    fn hub_entity_indexed_recall_matches_scan_and_clones_only_winners() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Instant;

        struct CountingSource {
            inner: crate::core::source::MapSource,
            lookups: AtomicUsize,
        }

        impl MemorySource for CountingSource {
            fn get_memory_by_id(&self, id: &str) -> Option<MemoryFile> {
                self.lookups.fetch_add(1, Ordering::Relaxed);
                self.inner.get_memory_by_id(id)
            }

            fn read_all_memories(&self, namespace: &str) -> Vec<MemoryFile> {
                self.inner.read_all_memories(namespace)
            }

            fn memories(&self, namespace: &str) -> std::borrow::Cow<'_, [MemoryFile]> {
                self.inner.memories(namespace)
            }
        }

        let total = 2_500usize;
        let mut corpus = Vec::with_capacity(total + 5);
        corpus.push(mem(
            "seed",
            "superaligned hub seed",
            "team",
            &[("entityRef", "superaligned")],
        ));
        for i in 0..total {
            let mut file = mem(
                &format!("m-{i:04}"),
                &format!("hub fact number {i} about superaligned"),
                "team",
                &[("entityRef", "superaligned")],
            );
            let score = ((i % 7) as f64) * 0.1 + 0.1;
            file.frontmatter
                .set("importance", serde_json::json!({"score": score}));
            let day = (i % 28) + 1;
            let month = (i % 5) + 1;
            file.frontmatter.set(
                "observedAt",
                format!("2026-{month:02}-{day:02}T12:00:00.000Z"),
            );
            if i % 11 == 0 {
                file.frontmatter.set("status", "superseded");
                file.frontmatter
                    .set("invalid_at", "2026-06-01T00:00:00.000Z");
            } else if i % 13 == 0 {
                file.frontmatter.set("status", "archived");
            } else if i % 17 == 0 {
                file.frontmatter
                    .set("derivedFrom", serde_json::json!(["seed"]));
            }
            corpus.push(file);
        }
        let mut top_expired = mem(
            "aaa-expired-top",
            "top importance but expired before july",
            "team",
            &[("entityRef", "superaligned")],
        );
        top_expired
            .frontmatter
            .set("importance", serde_json::json!({"score": 1.0}));
        top_expired
            .frontmatter
            .set("valid_at", "2026-03-01T00:00:00.000Z");
        top_expired
            .frontmatter
            .set("invalid_at", "2026-06-01T00:00:00.000Z");
        top_expired.frontmatter.set("status", "superseded");
        corpus.push(top_expired);

        let seeds = vec![corpus[0].clone()];
        let refs: Vec<&MemoryFile> = corpus.iter().collect();
        let mut inner = crate::core::source::MapSource::new();
        for file in &corpus {
            inner.push(file.clone());
        }
        let source = CountingSource {
            inner,
            lookups: AtomicUsize::new(0),
        };
        let index = EntityIndex::build(corpus.iter(), &default_resolve);

        let apr = 1_775_001_600_000.0;
        let excluded: BTreeSet<String> = ["m-2498".to_owned()].into_iter().collect();
        for as_of in [JUL, apr, f64::NAN] {
            source.lookups.store(0, Ordering::Relaxed);
            let started = Instant::now();
            let got = build_entity_section_indexed(
                &FIXTURE, &index, &source, &seeds, as_of, None, &excluded,
            );
            let elapsed = started.elapsed();
            let lookups = source.lookups.load(Ordering::Relaxed);
            let want = build_entity_section(&FIXTURE, &refs, &seeds, as_of, None, &excluded);
            assert_eq!(got, want, "parity mismatch at as_of={as_of}");
            assert!(
                lookups <= MAX_SUPPORTING,
                "expected at most {MAX_SUPPORTING} memory clones on 2500-item hub, got {lookups}"
            );
            assert!(
                elapsed.as_millis() < 200,
                "hub entity indexed recall took {elapsed:?}"
            );
        }
    }

    #[test]
    fn entity_cards_honor_workspace_and_retired_admission_filters_in_scan_and_index() {
        let corpus = vec![
            mem(
                "seed",
                "alice works on superaligned",
                "team",
                &[("entityRef", "person:alice"), ("workspace", "superaligned")],
            ),
            mem(
                "same-ws",
                "alice maintains the superaligned recall engine",
                "team",
                &[("entityRef", "person:alice"), ("workspace", "superaligned")],
            ),
            mem(
                "other-ws",
                "alice manages orbit billing keys",
                "team",
                &[("entityRef", "person:alice"), ("workspace", "orbit")],
            ),
            mem(
                "retired-same-ws",
                "alice ran deprecated cron job",
                "team",
                &[
                    ("entityRef", "person:alice"),
                    ("workspace", "superaligned"),
                    ("status", "retired"),
                ],
            ),
        ];
        let seeds = vec![corpus[0].clone()];
        let refs: Vec<&MemoryFile> = corpus.iter().collect();
        let mut source = crate::core::source::MapSource::new();
        for file in &corpus {
            source.push(file.clone());
        }
        let index = EntityIndex::build(corpus.iter(), &default_resolve);
        let admit = |file: &MemoryFile| {
            file.frontmatter
                .get("workspace")
                .and_then(serde_json::Value::as_str)
                == Some("superaligned")
                && !is_archived_or_retired(&file.frontmatter)
        };
        let scanned = build_entity_section_where(
            &FIXTURE,
            &refs,
            &seeds,
            JUL,
            None,
            &BTreeSet::new(),
            Some(&admit),
        );
        let indexed = build_entity_section_indexed_where(
            &FIXTURE,
            &index,
            &source,
            &seeds,
            JUL,
            None,
            &BTreeSet::new(),
            Some(&admit),
        );
        assert_eq!(scanned, indexed);
        assert!(scanned.contains("superaligned recall engine"), "{scanned}");
        assert!(!scanned.contains("orbit billing keys"), "{scanned}");
        assert!(!scanned.contains("deprecated cron job"), "{scanned}");
    }

    #[test]
    fn entity_cards_scan_and_index_agree_on_archived_status_and_retired_memories() {
        let mut archived_flag = mem(
            "flagged-archived",
            "alice archived flag note",
            "team",
            &[("entityRef", "person:alice")],
        );
        archived_flag
            .frontmatter
            .set("archived", serde_json::Value::Bool(true));

        let corpus = vec![
            mem(
                "seed",
                "alice leads release engineering",
                "team",
                &[("entityRef", "person:alice")],
            ),
            mem(
                "live",
                "alice reviews every migration",
                "team",
                &[("entityRef", "person:alice")],
            ),
            mem(
                "admin-archived",
                "alice administratively archived secret",
                "team",
                &[("entityRef", "person:alice"), ("status", "archived")],
            ),
            mem(
                "forgotten",
                "alice forgotten secret",
                "team",
                &[("entityRef", "person:alice"), ("status", "forgotten")],
            ),
            mem(
                "retired",
                "alice ran retired legacy pipeline",
                "team",
                &[("entityRef", "person:alice"), ("status", "retired")],
            ),
            archived_flag,
        ];
        let seeds = vec![corpus[0].clone()];
        let refs: Vec<&MemoryFile> = corpus.iter().collect();
        let mut source = crate::core::source::MapSource::new();
        for file in &corpus {
            source.push(file.clone());
        }
        let index = EntityIndex::build(corpus.iter(), &default_resolve);
        let scope = crate::core::rank::ScopeIndex::from_corpus(&source, "team", None, None);

        for include_archived in [false, true] {
            let admit = |file: &MemoryFile| {
                crate::core::rank::rejection_with_scope(
                    file,
                    "team",
                    JUL,
                    false,
                    None,
                    true,
                    include_archived,
                    Some(&scope),
                    None,
                )
                .is_none()
            };
            let scanned = build_entity_section_where(
                &FIXTURE,
                &refs,
                &seeds,
                JUL,
                None,
                &BTreeSet::new(),
                Some(&admit),
            );
            let indexed = build_entity_section_indexed_where(
                &FIXTURE,
                &index,
                &source,
                &seeds,
                JUL,
                None,
                &BTreeSet::new(),
                Some(&admit),
            );
            assert_eq!(scanned, indexed, "include_archived={include_archived}");
            assert!(
                scanned.contains("alice reviews every migration"),
                "{scanned}"
            );
            assert!(!scanned.contains("administratively archived"), "{scanned}");
            assert!(!scanned.contains("forgotten secret"), "{scanned}");
            assert_eq!(
                scanned.contains("retired legacy pipeline"),
                include_archived,
                "{scanned}"
            );
            assert_eq!(
                scanned.contains("archived flag note"),
                include_archived,
                "{scanned}"
            );
        }
    }
}

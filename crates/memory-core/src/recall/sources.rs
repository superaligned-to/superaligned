use std::collections::{BTreeMap, BTreeSet};

use crate::js_json::JsonValue;
use crate::recall::{Ranked, day, day_label, merge_hits};
use crate::recall_budget::SectionChunk;
use crate::recall_sections::estimate_tokens;
use crate::search::port::SearchHit;
use crate::source_turn::{SourceTurn, SourceTurns};

pub const SOURCE_RADIUS: u32 = 1;
pub const SOURCE_SHARE: f64 = 0.5;

pub struct TurnSeeds<'a> {
    pub turns: &'a SourceTurns,
    pub lexical: Vec<SearchHit>,
    pub vector: Vec<SearchHit>,
}

fn linked(r: &Ranked) -> Vec<String> {
    match r.file.frontmatter.get("sourceTurnIds") {
        Some(JsonValue::Array(items)) => items
            .iter()
            .filter_map(|i| i.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

fn line(t: &SourceTurn) -> String {
    if t.role == "user" {
        format!("- {}", t.text)
    } else {
        format!("- {}: {}", t.role, t.text)
    }
}

pub(super) fn source_chunks(
    selected: &[Ranked],
    seeds: &TurnSeeds<'_>,
    budget_tokens: i64,
) -> Vec<SectionChunk> {
    let cap = (budget_tokens as f64 * SOURCE_SHARE) as i64;
    let mut best: BTreeMap<String, f64> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut offer = |id: &str, score: f64| match best.get_mut(id) {
        Some(prev) => *prev = prev.max(score),
        None => {
            best.insert(id.to_owned(), score);
            order.push(id.to_owned());
        }
    };
    for r in selected {
        for id in linked(r) {
            offer(&id, r.score);
        }
    }
    for hit in merge_hits(&seeds.lexical, &seeds.vector) {
        offer(&hit.id, hit.score);
    }
    order.sort_by(|a, b| {
        best[b]
            .partial_cmp(&best[a])
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut taken: BTreeSet<String> = BTreeSet::new();
    let mut used = 0;
    for id in &order {
        let Some(core) = seeds.turns.get(id) else {
            continue;
        };
        let fresh: Vec<&SourceTurn> = seeds
            .turns
            .window(id, SOURCE_RADIUS)
            .into_iter()
            .filter(|t| !taken.contains(&t.id))
            .collect();
        let cost = |ts: &[&SourceTurn]| {
            ts.iter()
                .map(|t| estimate_tokens(&line(t)) + 1)
                .sum::<i64>()
        };
        let whole = cost(&fresh);
        if used + whole <= cap {
            used += whole;
            taken.extend(fresh.iter().map(|t| t.id.clone()));
        } else if !taken.contains(&core.id) && used + cost(&[core]) <= cap {
            used += cost(&[core]);
            taken.insert(core.id.clone());
        }
    }

    let mut picked: Vec<&SourceTurn> = taken.iter().filter_map(|id| seeds.turns.get(id)).collect();
    picked.sort_by(|a, b| (&a.at, &a.session_key, a.pos).cmp(&(&b.at, &b.session_key, b.pos)));
    picked
        .into_iter()
        .map(|t| {
            let chunk = SectionChunk {
                text: line(t),
                atomic: true,
                id: None,
                locator: None,
                day: None,
            };
            match day(Some(&t.at)) {
                Some(key) => {
                    let label = day_label(&key);
                    chunk.on_day(key, label)
                }
                None => chunk,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::fixtures::*;
    use super::super::*;
    use crate::search::local::LocalSearchBackend;
    use crate::source_turn::{SourceTurn, SourceTurns};

    fn turn(id: &str, session: &str, pos: u32, day: &str, text: &str) -> SourceTurn {
        SourceTurn {
            id: id.to_owned(),
            namespace: "team".to_owned(),
            session_key: session.to_owned(),
            pos,
            role: "user".to_owned(),
            at: format!("{day}T10:00:00.000Z"),
            text: text.to_owned(),
        }
    }

    fn recalled(
        turns: Vec<SourceTurn>,
        hits: &[&str],
        facts: &[MemoryFile],
        budget: i64,
    ) -> String {
        let source = source_of(facts);
        let mut search = LocalSearchBackend::new(&source);
        let all = SourceTurns::new(turns);
        let mut deps = RecallDeps {
            source: &source,
            search: &mut search,
            mmr_lambda: 0.7,
            now_ms: JUL_MS,
            graph: None,
            graph_options: None,
            profile: None,
            aliases: None,
        };
        let req = request("team").with_budget(budget * 4, budget);
        let seeded = seed_stage(&mut deps, &req).unwrap_or_else(|e| panic!("{e}"));
        let seeds = TurnSeeds {
            turns: &all,
            lexical: hits
                .iter()
                .map(|id| SearchHit {
                    id: (*id).to_owned(),
                    score: 1.0,
                })
                .collect(),
            vector: Vec::new(),
        };
        assembly_sourced(&deps, &req, &seeded, None, Some(&seeds))
            .unwrap_or_else(|e| panic!("{e}"))
            .context
    }

    fn at(ctx: &str, needle: &str) -> usize {
        ctx.find(needle)
            .unwrap_or_else(|| panic!("{needle:?} is not in {ctx:?}"))
    }

    fn fixture() -> (Vec<SourceTurn>, Vec<MemoryFile>) {
        let turns = vec![
            turn("turn-a", "s1", 0, "2026-03-01", "ok starting"),
            turn(
                "turn-b",
                "s1",
                1,
                "2026-03-01",
                "staging runs on port 3000 since monday",
            ),
            turn("turn-c", "s1", 2, "2026-03-01", "thanks"),
            turn("turn-d", "s1", 3, "2026-03-01", "unrelated chatter"),
            turn(
                "turn-x",
                "s2",
                0,
                "2026-03-05",
                "port forwarding for staging is blocked",
            ),
        ];
        let linked = JsonValue::Array(vec![JsonValue::String("turn-b".to_owned())]);
        let facts = vec![mem(
            "m1",
            "staging runs on port 3000",
            "team",
            &[("sourceTurnIds", linked)],
        )];
        (turns, facts)
    }

    #[test]
    fn a_fact_brings_its_turn_and_neighbours_and_a_matching_turn_comes_alone_with_its_own() {
        let (turns, facts) = fixture();
        let ctx = recalled(turns, &["turn-x"], &facts, 1000);
        assert!(at(&ctx, "## Source turns") < at(&ctx, "## Relevant memories"));
        let (a, b, c) = (
            at(&ctx, "- ok starting"),
            at(&ctx, "- staging runs on port 3000 since monday"),
            at(&ctx, "- thanks"),
        );
        assert!(a < b && b < c);
        assert!(!ctx.contains("unrelated chatter"));
        assert!(ctx.contains("- port forwarding for staging is blocked"));
        assert!(ctx.contains("### Sunday 1 March 2026"));
        assert!(ctx.contains("### Thursday 5 March 2026"));
        assert!(
            ctx.contains("- staging runs on port 3000\n")
                || ctx.ends_with("- staging runs on port 3000")
        );
    }

    #[test]
    fn the_sources_never_take_more_than_their_share_of_the_budget() {
        let (turns, facts) = fixture();
        let ctx = recalled(turns, &["turn-x"], &facts, 40);
        assert!(crate::recall_sections::estimate_tokens(&ctx) <= 40);
        assert!(ctx.contains("staging runs on port 3000"));
    }
}

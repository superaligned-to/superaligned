use std::collections::{BTreeMap, BTreeSet};

use crate::core::rank::Ranked;
use crate::core::types::SourceNode;
use crate::memory::ctxpack::estimate_tokens;

use crate::memory::recall::{day, day_label};
use crate::memory::recall_budget::SectionChunk;

pub const SOURCE_RADIUS: i64 = 1;
pub(super) const SOURCE_SHARE: f64 = 0.5;

fn line(n: &SourceNode) -> String {
    match n.role.as_deref() {
        None | Some("user") => format!("- {}", n.content),
        Some(role) => format!("- {role}: {}", n.content),
    }
}

fn near(core: &SourceNode, n: &SourceNode) -> bool {
    n.id == core.id
        || (core.session.is_some()
            && n.session == core.session
            && (n.pos - core.pos).abs() <= SOURCE_RADIUS)
}

pub(super) fn source_chunks(
    selected: &[Ranked],
    nodes: &[SourceNode],
    budget_tokens: usize,
) -> Vec<SectionChunk> {
    let cap = (budget_tokens as f64 * SOURCE_SHARE) as usize;
    let scores: BTreeMap<&str, f64> = selected
        .iter()
        .filter_map(|r| Some((r.file.frontmatter.id()?, r.score)))
        .collect();
    let mut cores: Vec<(&SourceNode, f64)> = nodes
        .iter()
        .filter_map(|n| {
            let best = n
                .cites
                .iter()
                .filter_map(|id| scores.get(id.as_str()).copied())
                .reduce(f64::max)?;
            Some((n, best))
        })
        .collect();
    cores.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    let cost = |ns: &[&SourceNode]| {
        ns.iter()
            .map(|n| estimate_tokens(&line(n)) + 1)
            .sum::<usize>()
    };
    let mut taken: BTreeSet<&str> = BTreeSet::new();
    let mut used: usize = 0;
    for (core, _) in cores {
        let fresh: Vec<&SourceNode> = nodes
            .iter()
            .filter(|n| near(core, n) && !taken.contains(n.id.as_str()))
            .collect();
        let whole = cost(&fresh);
        if used + whole <= cap {
            used += whole;
            taken.extend(fresh.iter().map(|n| n.id.as_str()));
        } else if !taken.contains(core.id.as_str()) && used + cost(&[core]) <= cap {
            used += cost(&[core]);
            taken.insert(core.id.as_str());
        }
    }

    let mut picked: Vec<&SourceNode> = nodes
        .iter()
        .filter(|n| taken.remove(n.id.as_str()))
        .collect();
    picked.sort_by(|a, b| (&a.at, &a.session, a.pos).cmp(&(&b.at, &b.session, b.pos)));
    picked
        .into_iter()
        .map(|n| {
            let chunk = SectionChunk {
                text: line(n),
                id: None,
                locator: None,
                day: None,
            };
            match day(n.at.as_deref()) {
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
    use crate::core::search::local::LocalSearchBackend;

    fn node(
        id: &str,
        session: &str,
        pos: i64,
        day: &str,
        text: &str,
        cites: &[&str],
    ) -> SourceNode {
        SourceNode {
            id: id.to_owned(),
            session: Some(session.to_owned()),
            pos,
            role: Some("user".to_owned()),
            at: Some(format!("{day}T10:00:00.000Z")),
            content: text.to_owned(),
            cites: cites.iter().map(|c| (*c).to_owned()).collect(),
        }
    }

    fn recalled(nodes: &[SourceNode], facts: &[MemoryFile], budget: i64) -> String {
        let source = source_of(facts);
        let mut search = LocalSearchBackend::new(&source);
        let deps = RecallDeps {
            source: &source,
            search: &mut search,
            mmr_lambda: 0.7,
            now_ms: JUL_MS,
            graph: None,
            graph_options: None,
            profile: None,
            aliases: None,
            entities: None,
            vocab: &crate::memory::FIXTURE,
        };
        let req = request("team").with_budget(budget * 4, budget);
        recall(deps, &req, Some(nodes))
            .unwrap_or_else(|e| panic!("{e}"))
            .context
    }

    fn at(ctx: &str, needle: &str) -> usize {
        ctx.find(needle)
            .unwrap_or_else(|| panic!("{needle:?} is not in {ctx:?}"))
    }

    fn fixture() -> (Vec<SourceNode>, Vec<MemoryFile>) {
        let nodes = vec![
            node("turn-a", "s1", 1, "2026-03-01", "ok starting", &[]),
            node(
                "turn-b",
                "s1",
                2,
                "2026-03-01",
                "staging runs on port 3000 since monday",
                &["m1"],
            ),
            node("turn-c", "s1", 3, "2026-03-01", "thanks", &[]),
            node("turn-d", "s1", 4, "2026-03-01", "unrelated chatter", &[]),
            node(
                "turn-x",
                "s2",
                1,
                "2026-03-05",
                "port forwarding is blocked",
                &["m9"],
            ),
        ];
        let facts = vec![mem("m1", "staging runs on port 3000", "team", &[])];
        (nodes, facts)
    }

    #[test]
    fn a_fact_brings_its_source_and_neighbours() {
        let (nodes, facts) = fixture();
        let ctx = recalled(&nodes, &facts, 1000);
        assert!(at(&ctx, "## Source turns") < at(&ctx, "## Relevant memories"));
        let (a, b, c) = (
            at(&ctx, "- ok starting"),
            at(&ctx, "- staging runs on port 3000 since monday"),
            at(&ctx, "- thanks"),
        );
        assert!(a < b && b < c);
        assert!(!ctx.contains("unrelated chatter"));
        assert!(!ctx.contains("port forwarding"));
        assert!(ctx.contains("### Sunday 1 March 2026"));
    }

    #[test]
    fn the_sources_never_take_more_than_their_share_of_the_budget() {
        let (nodes, facts) = fixture();
        let ctx = recalled(&nodes, &facts, 40);
        assert!(crate::memory::ctxpack::estimate_tokens(&ctx) <= 40);
        assert!(ctx.contains("staging runs on port 3000"));
    }
}

use super::*;
use crate::graph::store::{facts_view, live_facts};

struct Rng(u64);

impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % n
    }
}

const KINDS: [MemoryLinkKind; 4] = [
    MemoryLinkKind::Supports,
    MemoryLinkKind::Contradicts,
    MemoryLinkKind::Elaborates,
    MemoryLinkKind::Corrects,
];
const ENTITIES: [&str; 6] = [
    "person:ann",
    "agent:bot",
    "project:x",
    "company:y",
    "svc",
    "person:ann ",
];
const NAMESPACES: [&str; 3] = ["team", "private:me", "other"];

fn fact(r: &mut Rng, id: &str) -> GraphFacts {
    let pick = |r: &mut Rng, n: usize| format!("mem-{:03}", r.next(n));
    GraphFacts {
        id: id.to_owned(),
        namespace: NAMESPACES[r.next(3)].to_owned(),
        created_ms: [None, Some(1.0), Some(2.0), Some(3.0)][r.next(4)],
        indexable: r.next(5) != 0,
        valid_at: None,
        invalid_at: None,
        importance: 0.4,
        confidence: [0.5, 0.9, 1.0][r.next(3)],
        entity: (r.next(4) != 0).then(|| ENTITIES[r.next(ENTITIES.len())].trim().to_owned()),
        thread: (r.next(2) == 0).then(|| format!("t{}", r.next(3))),
        superseded_by: (r.next(5) == 0).then(|| pick(r, 40)),
        links: (0..r.next(3))
            .map(|_| (KINDS[r.next(4)], pick(r, 40)))
            .collect(),
    }
}

fn full(all: &BTreeMap<String, GraphFacts>, key: &[String]) -> GraphView {
    let facts: Vec<GraphFacts> = all.values().cloned().collect();
    facts_view(&live_facts(&facts, key), None)
}

fn live(all: &BTreeMap<String, GraphFacts>, key: &[String]) -> Vec<GraphFacts> {
    let facts: Vec<GraphFacts> = all.values().cloned().collect();
    live_facts(&facts, key).into_iter().cloned().collect()
}

#[test]
fn patched_views_equal_a_full_build_after_every_change() {
    for seed in [1u64, 7, 42, 1234] {
        let mut r = Rng(seed);
        let key = vec!["private:me".to_owned(), "team".to_owned()];
        let mut all: BTreeMap<String, GraphFacts> = BTreeMap::new();
        for i in 0..30 {
            let id = format!("mem-{i:03}");
            all.insert(id.clone(), fact(&mut r, &id));
        }
        let mut g = LiveGraph::build(live(&all, &key).iter(), &key, None);
        assert_eq!(*g.view(), full(&all, &key), "seed {seed} build");
        for step in 0..150 {
            let mut changed = Vec::new();
            for _ in 0..1 + r.next(3) {
                let id = format!("mem-{:03}", r.next(40));
                if r.next(4) == 0 {
                    all.remove(&id);
                } else {
                    let f = fact(&mut r, &id);
                    all.insert(id.clone(), f);
                }
                changed.push(id);
            }
            changed.sort();
            changed.dedup();
            let lives = live(&all, &key);
            let fresh: Vec<GraphFacts> = lives
                .iter()
                .filter(|f| changed.contains(&f.id))
                .cloned()
                .collect();
            if !g.patch(&changed, fresh) {
                g = LiveGraph::build(lives.iter(), &key, None);
            }
            assert_eq!(*g.view(), full(&all, &key), "seed {seed} step {step}");
        }
    }
}

use super::*;
use crate::graph::store::{facts_view_with, live_facts};
use crate::graph::types::RelationDef;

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
const NAMESPACES: [&str; 3] = ["team", "scratch:me", "other"];
const RELATIONS: [&str; 3] = ["depends_on", "owned_by", "unmapped"];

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
        relations: Vec::new(),
    }
}

fn with_relations(r: &mut Rng, mut f: GraphFacts) -> GraphFacts {
    f.relations = (0..r.next(3))
        .map(|_| {
            (
                RELATIONS[r.next(RELATIONS.len())].to_owned(),
                ENTITIES[r.next(ENTITIES.len())].trim().to_owned(),
            )
        })
        .collect();
    f
}

fn defs() -> RelationDefs {
    RelationDefs::from([
        (
            "depends_on".to_owned(),
            RelationDef {
                weight: 0.6,
                timeless: false,
            },
        ),
        (
            "owned_by".to_owned(),
            RelationDef {
                weight: 0.5,
                timeless: true,
            },
        ),
    ])
}

fn full(all: &BTreeMap<String, GraphFacts>, key: &[String], defs: &RelationDefs) -> GraphView {
    let facts: Vec<GraphFacts> = all.values().cloned().collect();
    facts_view_with(
        &live_facts(&facts, key),
        None,
        &EntityVocabs::default(),
        defs,
    )
}

fn live(all: &BTreeMap<String, GraphFacts>, key: &[String]) -> Vec<GraphFacts> {
    let facts: Vec<GraphFacts> = all.values().cloned().collect();
    live_facts(&facts, key).into_iter().cloned().collect()
}

fn make(r: &mut Rng, id: &str, rel: bool) -> GraphFacts {
    let f = fact(r, id);
    if rel { with_relations(r, f) } else { f }
}

fn check(rel: bool, defs: &RelationDefs) {
    for seed in [1u64, 7, 42, 1234] {
        let mut r = Rng(seed);
        let key = vec!["scratch:me".to_owned(), "team".to_owned()];
        let mut all: BTreeMap<String, GraphFacts> = BTreeMap::new();
        for i in 0..30 {
            let id = format!("mem-{i:03}");
            all.insert(id.clone(), make(&mut r, &id, rel));
        }
        let mut g = LiveGraph::build_with(
            live(&all, &key).iter(),
            &key,
            None,
            &EntityVocabs::default(),
            defs,
        );
        assert_eq!(*g.view(), full(&all, &key, defs), "seed {seed} build");
        for step in 0..150 {
            let mut changed = Vec::new();
            for _ in 0..1 + r.next(3) {
                let id = format!("mem-{:03}", r.next(40));
                if r.next(4) == 0 {
                    all.remove(&id);
                } else {
                    let f = make(&mut r, &id, rel);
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
                g = LiveGraph::build_with(lives.iter(), &key, None, &EntityVocabs::default(), defs);
            }
            assert_eq!(*g.view(), full(&all, &key, defs), "seed {seed} step {step}");
        }
    }
}

#[test]
fn patched_views_equal_a_full_build_after_every_change() {
    check(false, &RelationDefs::new());
}

#[test]
fn patched_views_with_relations_equal_a_full_build_after_every_change() {
    check(true, &defs());
}

#[test]
fn patched_views_with_unmapped_relations_equal_a_full_build() {
    check(true, &RelationDefs::new());
}

#[test]
fn a_custom_vocabulary_types_entity_nodes_in_the_live_view_as_in_a_full_build() {
    let f = GraphFacts {
        id: "m1".to_owned(),
        namespace: "team".to_owned(),
        created_ms: Some(1.0),
        indexable: true,
        valid_at: None,
        invalid_at: None,
        importance: 0.4,
        confidence: 0.9,
        entity: Some("module:auth".to_owned()),
        thread: None,
        superseded_by: None,
        links: Vec::new(),
        relations: Vec::new(),
    };
    let vocab =
        match crate::entity_type::EntityVocab::new(vec![crate::entity_type::EntityTypeDef {
            prefix: "module".to_owned(),
            desc: String::new(),
            actor: false,
            color: None,
        }]) {
            Ok(vocab) => vocab,
            Err(e) => panic!("{e}"),
        };
    let vocabs = EntityVocabs::new(BTreeMap::from([("team".to_owned(), vocab)]));
    let id = entity_node_id("module:auth", None);
    let key = vec!["team".to_owned()];
    let live = LiveGraph::build_with([&f], &key, None, &vocabs, &RelationDefs::new());
    let built = crate::graph::build::assemble_with(
        std::slice::from_ref(&f),
        None,
        &vocabs,
        &RelationDefs::new(),
    );
    let want = Some(EntitySubtype::Custom {
        id: "module".into(),
        actor: false,
    });
    assert_eq!(live.view().nodes[&id].subtype, want);
    assert_eq!(built.nodes[&id].subtype, want);
    assert_eq!(
        LiveGraph::build([&f], &key, None).view().nodes[&id].subtype,
        None
    );
}

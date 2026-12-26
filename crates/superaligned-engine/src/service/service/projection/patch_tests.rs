use std::collections::BTreeMap;

use serde_json::json;

use super::admission_tests::{Dice, NS, aliases, projection, random_file, vocab};
use super::*;
use crate::core::rank::workspace_admits;

const RELATED: [&str; 7] = [
    "project-comet",
    "comet-project",
    "project:orbit",
    "me",
    "ada",
    "old-atlas",
    "topic:ports",
];

pub(super) fn same_indexes(p: &Projection, want: &Projection, at: &str) {
    assert!(p.snap == want.snap, "ids and threads, {at}");
    assert!(p.admission == want.admission, "admission, {at}");
    assert!(p.entity_index() == want.entity_index(), "entities, {at}");
    assert_eq!(p.scope_index(), want.scope_index(), "scope, {at}");
    assert_eq!(p.graph(), want.graph(), "graph, {at}");
    assert_eq!(p.bm25.size(), want.bm25.size(), "keywords, {at}");
    for q in ["note", "rewritten", "mem-007"] {
        let (got, want) = (p.bm25.search(q, 500), want.bm25.search(q, 500));
        assert_eq!(got, want, "keywords {q}, {at}");
    }
}

struct World {
    files: BTreeMap<String, MemoryFile>,
    aliases: AliasTable,
    made: usize,
}

impl World {
    fn rebuilt(&self) -> Projection {
        let mut snap = MapSource::new();
        for file in self.files.values() {
            snap.push(file.clone());
        }
        projection(snap, self.aliases.clone())
    }

    fn random(&self, dice: &mut Dice, id: &str) -> MemoryFile {
        let mut file = random_file(dice, id);
        let fm = &mut file.frontmatter;
        if dice.one_in(3) {
            fm.set("threadId", format!("thread-{}", dice.below(4)));
        } else if dice.one_in(3) {
            fm.set("sessionKey", format!("thread-{}", dice.below(4)));
        }
        if dice.one_in(3) {
            let score = [0.2, 0.5, 0.9][dice.below(3)];
            fm.set("importance", json!({ "score": score }));
        }
        if dice.one_in(6) {
            fm.set("derivedFrom", json!(["mem-000"]));
        }
        if dice.one_in(4) {
            let target = dice.pick(&RELATED);
            fm.set(
                "relations",
                json!([{ "type": "depends_on", "target": target }]),
            );
        }
        if dice.one_in(6)
            && let Some(target) = self.held(dice)
        {
            fm.set("links", json!([{ "kind": "supports", "targetId": target }]));
        }
        file
    }

    fn held(&self, dice: &mut Dice) -> Option<String> {
        let at = dice.below(self.files.len().max(1));
        self.files.keys().nth(at).cloned()
    }

    fn save(&mut self, dice: &mut Dice) -> String {
        self.made += 1;
        let id = format!("mem-{:03}-{}", dice.below(1000), self.made);
        let file = self.random(dice, &id);
        self.files.insert(id.clone(), file);
        id
    }

    fn set(&mut self, id: &str, fields: &[(&str, &str)]) {
        if let Some(file) = self.files.get_mut(id) {
            for (key, val) in fields {
                file.frontmatter.set(*key, *val);
            }
        }
    }

    fn step(&mut self, dice: &mut Dice) -> (&'static str, Vec<String>) {
        let id = self.held(dice).unwrap_or_default();
        match dice.below(200) {
            0 => {
                let ids = (0..=self.files.len()).map(|_| self.save(dice)).collect();
                return ("import", ids);
            }
            1..=30 => {
                let new = self.save(dice);
                self.set(
                    &id,
                    &[
                        ("status", "superseded"),
                        ("supersededBy", &new),
                        ("supersededAt", "2026-03-20T00:00:00.000Z"),
                    ],
                );
                return ("correct", vec![id, new]);
            }
            31..=50 => self.set(&id, &[("status", "forgotten")]),
            51..=95 => {
                self.files.remove(&id);
                return ("erase", vec![id]);
            }
            pick @ 96..=115 => {
                let before = self.files.get(&id).cloned();
                if pick > 110 {
                    self.set(&id, &[("entityStatus", "archived"), ("status", "active")]);
                } else {
                    self.set(&id, &[("status", "archived")]);
                }
                let changed = self.files.get(&id) != before.as_ref();
                return (if changed { "archive" } else { "use" }, vec![id]);
            }
            116..=150 => {
                let file = self.random(dice, &id);
                self.files.insert(id.clone(), file);
                return ("edit", vec![id]);
            }
            151..=155 => {
                if let Some(file) = self.files.get_mut(&id) {
                    file.frontmatter.set("accessCount", dice.below(9));
                }
                return ("use", vec![id]);
            }
            _ => {
                let mut ids: Vec<String> = (0..=dice.below(3)).map(|_| self.save(dice)).collect();
                ids.sort();
                return ("save", ids);
            }
        }
        ("forget", vec![id])
    }

    fn apply(&self, p: &mut Projection, ids: &[String]) {
        let fresh: Vec<MemoryFile> = ids
            .iter()
            .filter_map(|id| self.files.get(id).cloned())
            .collect();
        let facts = fresh.iter().filter_map(graph_facts).map(Arc::new).collect();
        patch(p, ids, fresh, facts, &vocab());
    }
}

#[test]
fn after_every_random_change_each_index_equals_a_full_rebuild() {
    let tables = [
        aliases(&[]),
        aliases(&[("old-atlas", "project:atlas"), ("me", "user")]),
        aliases(&[("comet-project", "orbit"), ("ada", "person:ada")]),
        aliases(&[("atlas", "nebula"), ("project-comet", "atlas")]),
    ];
    let mut in_place: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for seed in [0x5eed, 7, 42, 1234] {
        let mut dice = Dice(seed);
        let mut world = World {
            files: BTreeMap::new(),
            aliases: tables[0].clone(),
            made: 0,
        };
        for _ in 0..40 {
            world.save(&mut dice);
        }
        let mut p = world.rebuilt();
        let mut want = world.rebuilt();
        same_indexes(&p, &want, "at the start");
        for step in 0..600 {
            if dice.one_in(40) {
                world.aliases = tables[dice.below(tables.len())].clone();
                p = world.rebuilt();
                want = world.rebuilt();
            }
            let (kind, ids) = world.step(&mut dice);
            let at = format!("seed {seed} step {step}: {kind} {ids:?}");
            let reader = dice.one_in(10).then(|| p.copy());
            let held = (Arc::as_ptr(&p.entities), Arc::as_ptr(&p.scope));
            world.apply(&mut p, &ids);
            let kept = held == (Arc::as_ptr(&p.entities), Arc::as_ptr(&p.scope));
            let fresh = world.rebuilt();
            same_indexes(&p, &fresh, &at);
            if let Some(reader) = &reader {
                same_indexes(reader, &want, &format!("a reader during {at}"));
            } else {
                let seen = in_place.entry(kind).or_default();
                seen.0 += usize::from(kept);
                seen.1 += 1;
            }
            want = fresh;
        }
    }
    for kind in ["save", "correct", "forget", "erase", "edit", "use"] {
        let (kept, all) = in_place[kind];
        assert!(kept * 2 > all, "{kind} is made in place: {in_place:?}");
    }
    for kind in ["import", "archive"] {
        assert_eq!(in_place[kind].0, 0, "{kind} rebuilds: {in_place:?}");
    }
}

#[test]
fn a_project_known_only_by_the_name_of_its_entity_keeps_its_rules_to_itself_after_a_save() {
    for project in ["acme-project", "project-acme"] {
        let mut dice = Dice(7);
        let mut world = World {
            files: BTreeMap::new(),
            aliases: aliases(&[]),
            made: 0,
        };
        for _ in 0..10 {
            world.save(&mut dice);
        }
        let mut p = world.rebuilt();
        same_indexes(&p, &world.rebuilt(), "before");
        let mut rule = random_file(&mut dice, "mem-rule");
        rule.frontmatter = crate::core::types::MemoryFrontmatter::new(
            "mem-rule",
            "preference",
            "2026-03-01T00:00:00.000Z",
            "2026-03-01T00:00:00.000Z",
            "test",
            NS,
        );
        rule.frontmatter.set("entityRef", project);
        world.files.insert("mem-rule".to_owned(), rule.clone());
        let held = Arc::as_ptr(&p.scope);
        world.apply(&mut p, &["mem-rule".to_owned()]);
        assert_eq!(held, Arc::as_ptr(&p.scope), "made in place");
        let admits = |p: &Projection, ws: &str| {
            workspace_admits(&rule, ws, p.scope_index(), Some(&p.aliases))
        };
        assert!(admits(&p, project), "{project}");
        assert!(!admits(&p, "orbit"), "{project}");

        world.files.remove("mem-rule");
        world.apply(&mut p, &["mem-rule".to_owned()]);
        same_indexes(&p, &world.rebuilt(), "after");
    }
}

#[test]
fn a_copy_shares_its_records_and_facts() {
    let mut snap = MapSource::new();
    snap.push(random_file(&mut Dice(1), "mem-1"));
    let p = projection(snap, aliases(&[]));
    let copy = p.copy();
    let (Some(held), Some(shared)) = (p.snap.get("mem-1"), copy.snap.get("mem-1")) else {
        panic!("both hold the record");
    };
    assert!(std::ptr::eq(held, shared));
    assert!(Arc::ptr_eq(&p.facts[0], &copy.facts[0]));
}

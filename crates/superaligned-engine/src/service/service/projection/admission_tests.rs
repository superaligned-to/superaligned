use std::collections::BTreeSet;

use serde_json::json;

use crate::core::entity_alias::{AliasEntry, Verdict, build_alias_table};
use crate::core::graph::store::source_facts;
use crate::core::rank::{Admission, RankRequest, Weights, seed_rejection, vector_seed_rejection};
use crate::core::temporal::parse_instant;
use crate::core::types::MemoryFrontmatter;

use super::*;

pub(super) const NS: &str = "team";
const DAYS: [&str; 8] = [
    "2026-03-01T00:00:00.000Z",
    "2026-03-05",
    "2026-03-10T12:00:00+02:00",
    " 2026-03-15T00:00:00.000Z ",
    "2026-03-20T00:00:00.000Z",
    "2026-04-01T00:00:00.000Z",
    "not a date",
    "",
];
const STATUSES: [&str; 9] = [
    "active",
    "candidate",
    "dormant",
    "superseded",
    "retired",
    "archived",
    "forgotten",
    " Archived ",
    "bogus",
];
const SCOPES: [&str; 4] = ["user", "org", "task", "workspace"];
const CATEGORIES: [&str; 6] = [
    "fact",
    "decision",
    "principle",
    "preference",
    "correction",
    "procedure",
];
const PLACES: [&str; 18] = [
    "atlas",
    " Atlas ",
    "project:atlas",
    "atlas-web",
    "atlas_api",
    "/home/me/atlas",
    "C:\\work\\atlas",
    "~/work/orbit",
    "orbit",
    "old-atlas",
    "nebula",
    "openclaw:group:ops",
    " OpenClaw:Group:Ops ",
    "openclaw:group:ops-private",
    "openclaw:group:",
    "openclaw:dm:1",
    "project:",
    "   ",
];
pub(super) const ENTITIES: [&str; 20] = [
    "user",
    "User",
    "me",
    "person:ada",
    "ada",
    "workflow:ship",
    "project:atlas",
    " Project:Atlas ",
    "atlas",
    "atlas-web",
    "old-atlas",
    "orbit",
    "project:orbit",
    "project-comet",
    "comet-project",
    "topic:ports",
    "nebula",
    "project:openclaw:group:ops",
    "project:",
    "  ",
];

pub(super) struct Dice(pub(super) u64);

impl Dice {
    pub(super) fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(self.0 >> 33).unwrap_or(0) % n
    }

    pub(super) fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }

    pub(super) fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
}

pub(super) fn random_file(dice: &mut Dice, id: &str) -> MemoryFile {
    let created = if dice.one_in(8) {
        dice.pick(&DAYS)
    } else {
        DAYS[0]
    };
    let mut fm = MemoryFrontmatter::new(id, dice.pick(&CATEGORIES), created, DAYS[0], "test", NS);
    if dice.one_in(2) {
        fm.set("status", dice.pick(&STATUSES));
    }
    if dice.one_in(10) {
        fm.set(
            "archived",
            [json!(true), json!(false), json!("true")][dice.below(3)].clone(),
        );
    }
    if dice.one_in(3) {
        fm.set("scope", dice.pick(&SCOPES));
    }
    if !dice.one_in(4) {
        fm.set("workspace", dice.pick(&PLACES));
    }
    if !dice.one_in(5) {
        fm.set("entityRef", dice.pick(&ENTITIES));
    }
    for key in ["workspace", "entityRef", "category"] {
        if dice.one_in(40) {
            fm.set(key, 42);
        }
    }
    for key in ["valid_at", "invalid_at", "supersededAt"] {
        if dice.one_in(4) {
            fm.set(key, dice.pick(&DAYS));
        }
    }
    if dice.one_in(30) {
        fm.set("entityStatus", "archived");
    }
    MemoryFile {
        locator: format!("{NS}/{id}.md"),
        frontmatter: fm,
        content: format!("note {id}"),
    }
}

pub(super) fn aliases(pairs: &[(&str, &str)]) -> AliasTable {
    let entries: Vec<AliasEntry> = pairs
        .iter()
        .map(|(from, to)| AliasEntry {
            from: (*from).to_owned(),
            to: (*to).to_owned(),
            verdict: Verdict::Same,
            at: DAYS[0].to_owned(),
            reason: None,
        })
        .collect();
    build_alias_table(&entries)
}

pub(super) fn vocab() -> Vocabulary {
    crate::service::ontology::default_ontology().vocab.clone()
}

pub(super) fn projection(snap: MapSource, aliases: AliasTable) -> Projection {
    let facts = source_facts(&snap, NS).into_iter().map(Arc::new).collect();
    let (snap, aliases, bm25, admission, facts, live) = build(snap, aliases, facts, NS, &vocab());
    Projection {
        rev: None,
        channel_rev: None,
        ns: NS.to_owned(),
        snap,
        versions: None,
        aliases,
        principal: None,
        bm25: Arc::new(bm25),
        admission: Arc::new(admission),
        facts,
        live,
        channels: None,
        bytes: 0,
        entities: Arc::new(OnceLock::new()),
        scope: Arc::new(OnceLock::new()),
    }
}

fn request(
    workspace: Option<&str>,
    strict_workspace: bool,
    include_archived: bool,
    filter_candidates: bool,
    as_of_ms: Option<f64>,
) -> RankRequest {
    RankRequest {
        prompt: "note".to_owned(),
        namespace: NS.to_owned(),
        as_of_ms,
        width: 30,
        depth: 10,
        include_derived: false,
        include_archived,
        filter_candidates,
        suppress_contradictions: false,
        workspace: workspace.map(str::to_owned),
        strict_workspace,
        min_relevance: 0.0,
        principal: None,
        saved_turns: crate::core::rank::SavedTurns::Keep,
        graph: None,
        weights: Weights {
            importance: 0.5,
            unscored: 0.4,
            recency: 0.3,
            recency_days: 30.0,
            undated: 0.5,
            mmr_lambda: 0.7,
            boosts: Vec::new(),
            type_decay: false,
        },
    }
}

pub(super) type Seen = BTreeSet<(Option<&'static str>, bool)>;

pub(super) fn agrees_with_the_rules(p: &Projection, seen: &mut Seen) {
    let now_ms = parse_instant(DAYS[4]).unwrap_or_else(|| panic!("a date"));
    let instants = [
        None,
        parse_instant(DAYS[1]),
        parse_instant(DAYS[3]),
        Some(f64::NAN),
        Some(f64::INFINITY),
    ];
    let targets: Vec<(Option<&str>, bool)> = PLACES
        .iter()
        .map(|ws| (Some(*ws), true))
        .chain([(None, true), (Some("atlas"), false)])
        .collect();
    let files = p.snap.memories(NS);
    for (workspace, strict) in targets {
        let target = workspace
            .map(str::trim)
            .filter(|ws| strict && !ws.is_empty());
        for flags in 0..4 {
            let (include_archived, filter_candidates) = (flags & 1 == 0, flags & 2 == 0);
            for as_of in instants {
                let at = as_of.unwrap_or(now_ms);
                let req = request(
                    workspace,
                    strict,
                    include_archived,
                    filter_candidates,
                    as_of,
                );
                let admission = Admission::new(
                    &p.admission,
                    &req,
                    now_ms,
                    p.scope_index(),
                    Some(&p.aliases),
                );
                let ids: BTreeSet<String> = admission.vector_ids().into_iter().collect();
                let mut admitted = 0;
                for file in files.iter() {
                    let id = file.frontmatter.id().unwrap_or_default();
                    let case = || {
                        format!(
                            "{workspace:?} strict {strict} archived {include_archived} \
                             candidates {filter_candidates} as of {as_of:?}: {:?}",
                            file.frontmatter
                        )
                    };
                    let want = seed_rejection(
                        file,
                        at,
                        include_archived,
                        filter_candidates,
                        target,
                        p.scope_index(),
                        Some(&p.aliases),
                    );
                    let vector = vector_seed_rejection(
                        file,
                        at,
                        include_archived,
                        filter_candidates,
                        target,
                        p.scope_index(),
                        Some(&p.aliases),
                    )
                    .is_none();
                    assert_eq!(admission.seed_rejection(id), want, "{}", case());
                    assert_eq!(ids.contains(id), vector, "vector, {}", case());
                    admitted += usize::from(vector);
                    seen.insert((want, vector));
                }
                assert_eq!(ids.len(), admitted, "only held memories are listed");
            }
        }
    }
}

fn edit(p: &mut Projection, dice: &mut Dice) {
    let held = p.snap.read_all_memories(NS);
    let mut ids: BTreeSet<String> = BTreeSet::new();
    let mut fresh: Vec<MemoryFile> = Vec::new();
    for _ in 0..12 {
        let mut file = held[dice.below(held.len())].clone();
        let id = match dice.below(6) {
            0 => format!("new-{:03}", dice.below(200)),
            _ => file.frontmatter.id().unwrap_or_default().to_owned(),
        };
        if !ids.insert(id.clone()) {
            continue;
        }
        match dice.below(5) {
            0 => continue,
            1 => file.frontmatter.set("status", "archived"),
            2 => file.frontmatter.set("status", "forgotten"),
            _ => file = random_file(dice, &id),
        }
        file.frontmatter.set("id", id);
        fresh.push(file);
    }
    let ids: Vec<String> = ids.into_iter().collect();
    let facts = fresh.iter().filter_map(graph_facts).map(Arc::new).collect();
    patch(p, &ids, fresh, facts, &vocab());
}

#[test]
fn the_admission_table_answers_what_the_rules_answer_for_every_memory_also_after_edits() {
    let mut dice = Dice(0x5eed);
    let mut snap = MapSource::new();
    for i in 0..160 {
        snap.push(random_file(&mut dice, &format!("mem-{i:03}")));
    }
    let tables = [
        aliases(&[]),
        aliases(&[("old-atlas", "project:atlas"), ("me", "user")]),
        aliases(&[("old-atlas", "orbit"), ("ada", "person:ada")]),
        aliases(&[("atlas", "nebula"), ("project-comet", "atlas")]),
    ];
    let mut seen = Seen::new();
    for table in tables {
        let mut p = projection(snap, table);
        agrees_with_the_rules(&p, &mut seen);
        for _ in 0..3 {
            edit(&mut p, &mut dice);
            agrees_with_the_rules(&p, &mut seen);
        }
        snap = p.snap;
    }
    let want = [
        (None, false),
        (None, true),
        (Some("archived"), false),
        (Some("candidate_uncorroborated"), false),
        (Some("dormant"), false),
        (Some("forgotten"), false),
        (Some("not current as of instant"), false),
        (Some("workspace_scope"), false),
    ];
    assert_eq!(seen, Seen::from(want), "the corpus reaches every answer");
}

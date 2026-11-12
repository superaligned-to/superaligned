use bfm_core::js_json::JsonValue;
use bfm_core::recall::{RecallDeps, RecallRequest, TurnSeeds, assembly_sourced, seed_stage};
use bfm_core::search::local::LocalSearchBackend;
use bfm_core::search::port::SearchHit;
use bfm_core::source::MapSource;
use bfm_core::source_turn::{SourceTurn, SourceTurns};
use bfm_core::types::{MemoryCategory, MemoryFile, MemoryFrontmatter};
use serde_json::Value;

const CASE: &str = include_str!("../../../../fixtures/recall/source-turns.json");
const NOW_MS: f64 = 1_783_814_400_000.0;

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str()
        .unwrap_or_else(|| panic!("{k} is not a string"))
}

fn fact(v: &Value, ns: &str) -> MemoryFile {
    let at = text(v, "observedAt");
    let mut fm = MemoryFrontmatter::new(text(v, "id"), MemoryCategory::Fact, at, at, "test", ns);
    fm.set("observedAt", at);
    if let Some(ids) = v["sourceTurnIds"].as_array() {
        let ids = ids
            .iter()
            .map(|i| JsonValue::String(i.as_str().unwrap_or_default().to_owned()))
            .collect();
        fm.set("sourceTurnIds", JsonValue::Array(ids));
    }
    MemoryFile {
        locator: format!("{ns}/memories/2026-03-02/{}.md", text(v, "id")),
        frontmatter: fm,
        content: text(v, "content").to_owned(),
    }
}

fn turn(v: &Value, ns: &str) -> SourceTurn {
    SourceTurn {
        id: text(v, "id").to_owned(),
        namespace: ns.to_owned(),
        session_key: text(v, "session").to_owned(),
        pos: v["pos"].as_u64().unwrap_or_default() as u32,
        role: text(v, "role").to_owned(),
        at: text(v, "at").to_owned(),
        text: text(v, "text").to_owned(),
    }
}

#[test]
fn source_turns_pack_beside_the_memories_that_cite_them() {
    let case: Value = serde_json::from_str(CASE).unwrap_or_else(|e| panic!("{e}"));
    let ns = text(&case, "namespace");
    let mut source = MapSource::new();
    for f in case["facts"].as_array().unwrap_or(&Vec::new()) {
        source.push(fact(f, ns));
    }
    let turns = SourceTurns::new(
        case["turns"]
            .as_array()
            .unwrap_or(&Vec::new())
            .iter()
            .map(|t| turn(t, ns))
            .collect(),
    );
    let budget = case["budgetTokens"].as_i64().unwrap_or(1000);
    let request = RecallRequest::new(text(&case, "prompt"), ns).with_budget(budget * 4, budget);
    let mut search = LocalSearchBackend::new(&source);
    let mut deps = RecallDeps {
        source: &source,
        search: &mut search,
        mmr_lambda: 0.7,
        now_ms: NOW_MS,
        graph: None,
        graph_options: None,
        profile: None,
        aliases: None,
        entities: None,
    };
    let seeded = seed_stage(&mut deps, &request).unwrap_or_else(|e| panic!("{e}"));
    let seeds = TurnSeeds {
        turns: &turns,
        lexical: case["turnHits"]
            .as_array()
            .unwrap_or(&Vec::new())
            .iter()
            .map(|id| SearchHit {
                id: id.as_str().unwrap_or_default().to_owned(),
                score: 1.0,
            })
            .collect(),
        vector: Vec::new(),
    };
    let got = assembly_sourced(&deps, &request, &seeded, None, Some(&seeds))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(got.context, text(&case, "context"));
}

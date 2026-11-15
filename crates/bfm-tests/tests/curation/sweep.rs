//! The parameter-sweep golden lane (part of `tests/curation/*`).
//!
//! `fixtures/curation/memory-ops-cases.json`'s `sweep` section is recorded
//! from the reference implementation: a linked corpus, one
//! search at the widest K and sixteen combinations that each take a prefix.
//! The lane replays the packed context, the included ids, the clamping flag
//! and the per-knob influence, and asserts the single-search property.

#[path = "memory_ops_common.rs"]
mod common;

use bfm_core::graph::store::{build_view, live_corpus};
use bfm_core::json::num;
use bfm_core::recall::{GraphRecallOptions, RecallDeps};
use bfm_core::search::local::LocalSearchBackend;
use bfm_core::source::MapSource;
use bfm_service::sweep::{Combination, SweepReport, SweepRequest, run_sweep};
use bfm_store::port::StorageLike as _;
use common::{array, canonical, field, fixture, num_of, open_store, seed_all, text};
use serde_json::Value;

fn options_of(val: &Value, as_of_ms: f64) -> GraphRecallOptions {
    GraphRecallOptions {
        max_hops: num_of(val, "maxHops") as i64,
        beam_width: num_of(val, "beamWidth") as usize,
        min_score: num_of(val, "minScore"),
        max_nodes: num_of(val, "maxNodes") as usize,
        hop_decay: num_of(val, "hopDecay"),
        as_of_ms,
    }
}

fn combination_of(val: &Value, as_of_ms: f64) -> Combination {
    Combination {
        id: text(val, "id").to_owned(),
        limit: num_of(val, "limit") as i64,
        budget_tokens: num_of(val, "budgetTokens") as i64,
        graph_options: options_of(field(val, "graphOptions"), as_of_ms),
        mmr_lambda: num_of(val, "mmrLambda"),
    }
}

fn slim(rep: &SweepReport) -> Value {
    let str_val = |text: &str| Value::String(text.to_owned());
    let combos = rep
        .combinations
        .iter()
        .map(|combo| {
            let res = &combo.result;
            Value::Object(
                vec![
                    ("id".to_owned(), str_val(&combo.id)),
                    ("clamped".to_owned(), Value::Bool(combo.clamped)),
                    ("context".to_owned(), str_val(&res.context)),
                    ("truncated".to_owned(), Value::Bool(res.truncated)),
                    ("degraded".to_owned(), Value::Bool(res.degraded)),
                    ("seedCount".to_owned(), num(res.seed_count as f64)),
                    ("expandedCount".to_owned(), num(res.expanded_count as f64)),
                    (
                        "includedIds".to_owned(),
                        Value::Array(
                            res.included_memories
                                .iter()
                                .map(|mem| str_val(&mem.id))
                                .collect(),
                        ),
                    ),
                ]
                .into_iter()
                .collect(),
            )
        })
        .collect();
    let influence = rep
        .influence
        .iter()
        .map(|inf| {
            Value::Object(
                vec![
                    ("knob".to_owned(), str_val(&inf.knob)),
                    ("influential".to_owned(), Value::Bool(inf.influential)),
                    ("comparisons".to_owned(), num(inf.comparisons as f64)),
                    ("detail".to_owned(), str_val(&inf.detail)),
                ]
                .into_iter()
                .collect(),
            )
        })
        .collect();
    Value::Object(
        vec![
            ("searches".to_owned(), num(rep.searches as f64)),
            ("influence".to_owned(), Value::Array(influence)),
            ("combinations".to_owned(), Value::Array(combos)),
        ]
        .into_iter()
        .collect(),
    )
}

#[tokio::test]
async fn the_recorded_sweep_replays() {
    let fixture = fixture();
    let fx = field(&fixture, "sweep");
    let namespace = text(fx, "namespace");
    let as_of_ms = num_of(fx, "asOfMs");
    let (_dir, storage) = open_store("memory-sweep-").await;
    seed_all(&storage, array(fx, "seeds")).await;
    let mut source = MapSource::new();
    for file in common::ok(storage.read_all_memories(Some(namespace)).await, "read_all") {
        source.push(file);
    }
    let view = build_view(&live_corpus(&source, &[namespace.to_owned()]), None);
    let base = options_of(field(fx, "baseGraph"), as_of_ms);
    let combos: Vec<Combination> = array(fx, "combinations")
        .iter()
        .map(|val| combination_of(val, as_of_ms))
        .collect();
    let req = SweepRequest {
        prompt: text(fx, "prompt").to_owned(),
        namespace: namespace.to_owned(),
        as_of_ms: Some(as_of_ms),
    };

    let mut search = LocalSearchBackend::new(&source);
    let mut deps = RecallDeps {
        source: &source,
        search: &mut search,
        mmr_lambda: 0.7,
        now_ms: as_of_ms,
        graph: Some(&view),
        graph_options: Some(base),
        profile: None,
        aliases: None,
        entities: None,
    };

    let mut calls = 0;
    let mut hook = || calls += 1;
    let report =
        run_sweep(&mut deps, &req, &combos, Some(&mut hook)).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(calls, 1, "the sweep re-searched per combination");
    assert_eq!(
        canonical(&slim(&report)),
        canonical(field(fx, "report")),
        "report"
    );
    assert_eq!(deps.mmr_lambda, 0.7);
    assert_eq!(deps.graph_options, Some(base));

    let empty = run_sweep(&mut deps, &req, &[], None).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(canonical(&slim(&empty)), canonical(field(fx, "empty")));

    let clamped_combo = combination_of(field(fx, "clampedCombination"), as_of_ms);
    let miss = SweepRequest {
        prompt: "zzzz nothing matches".to_owned(),
        ..req
    };
    let clamped =
        run_sweep(&mut deps, &miss, &[clamped_combo], None).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(canonical(&slim(&clamped)), canonical(field(fx, "clamped")));
}

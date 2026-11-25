//! The recall-pipeline unit vectors: the Node suite re-expressed over an
//! in-memory corpus and an injected clock.
//!
//! Each test names the Node test it ports; the ones that read a temp
//! filesystem there read a `MapSource` here, which is the same corpus through
//! the storage port.

use super::fixtures::*;
use super::*;
use crate::json::num;
use crate::search::local::LocalSearchBackend;

#[test]
fn empty_prompts_and_task_notifications_are_skipped() {
    assert!(skipped("  "));
    assert!(skipped("<task-notification>done</task-notification>"));
    assert!(!skipped("deploy staging"));
}

fn trace_of(vector: &[f64]) -> RecallTrace {
    RecallTrace {
        lexical: Vec::new(),
        vector: vector
            .iter()
            .enumerate()
            .map(|(i, score)| SearchHit {
                id: format!("m{i}"),
                score: *score,
            })
            .collect(),
        merged: Vec::new(),
        walk: Vec::new(),
        dropped: Vec::new(),
        ranked: Vec::new(),
        selected: Vec::new(),
    }
}

#[test]
fn a_prompt_whose_closest_memory_is_under_the_floor_abstains() {
    assert_eq!(
        abstain_below(&trace_of(&[0.56, 0.49, 0.31]), &[], 0.65),
        Some(0.56)
    );
    assert_eq!(abstain_below(&trace_of(&[0.31, 0.74]), &[], 0.65), None);
    assert_eq!(abstain_below(&trace_of(&[0.65]), &[], 0.65), None);
}

#[test]
fn a_close_source_turn_keeps_a_prompt_from_abstaining() {
    let turns = trace_of(&[0.7]).vector;
    assert_eq!(abstain_below(&trace_of(&[0.5]), &turns, 0.65), None);
    assert_eq!(abstain_below(&trace_of(&[0.5]), &[], 0.65), Some(0.5));
    assert_eq!(abstain_below(&trace_of(&[]), &turns, 0.65), None);
}

#[test]
fn no_vector_evidence_or_a_zero_floor_never_abstains() {
    assert_eq!(abstain_below(&trace_of(&[]), &[], 0.65), None);
    assert_eq!(abstain_below(&trace_of(&[0.01]), &[], 0.0), None);
}

#[test]
fn a_superseded_memory_is_hidden_now_and_visible_as_of_its_own_window() {
    let source = source_of(&[
        mem(
            "old",
            "staging runs on port 3000",
            "team",
            &[
                ("status", "superseded".into()),
                ("valid_at", MAR.into()),
                ("invalid_at", JUN.into()),
            ],
        ),
        mem(
            "new",
            "staging runs on port 4000",
            "team",
            &[("valid_at", JUN.into())],
        ),
    ]);

    let now = match run_full(&source, &request("team"), None, None, None, None) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(now.context.contains("4000"));
    assert!(
        !now.context.contains("3000"),
        "a superseded fact is not current truth"
    );

    let pinned = match run_full(
        &source,
        &RecallRequest {
            as_of_ms: Some(APR_MS),
            ..request("team")
        },
        None,
        None,
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(
        pinned.context.contains("3000"),
        "history must remain queryable"
    );
    assert!(
        !pinned.context.contains("4000"),
        "a fact is not current before its window opens"
    );
}

#[test]
fn a_query_in_one_namespace_never_returns_another_namespaces_memories() {
    let source = source_of(&[
        mem("a", "staging runs on port 3000", "alpha", &[]),
        mem("b", "staging runs on port 3000", "beta", &[]),
    ]);
    let result = match run_full(&source, &request("alpha"), None, None, None, None) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(ids(&result), ["a"]);
}

#[test]
fn an_artifact_path_never_appears_in_generic_results() {
    let source = source_of(&[mem("plain", "staging runs on port 3000", "team", &[])]);
    let result = match run_full(&source, &request("team"), None, None, None, None) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(result.included_memories.len(), 1);
    assert!(is_generic_recall_excluded("/data/team/artifacts/x.md"));
    assert!(!is_generic_recall_excluded(
        "/data/team/memories/2026-03-01/x.md"
    ));
}

#[test]
fn an_all_superseded_corpus_returns_empty_context_and_says_so() {
    // Edge case: every record is closed history, so the filter
    // stage empties the seed set and the answer is empty context — not a
    // failure, and not a degraded read.
    let source = source_of(&[
        mem(
            "old-1",
            "staging runs on port 3000",
            "team",
            &[
                ("status", "superseded".into()),
                ("valid_at", MAR.into()),
                ("invalid_at", JUN.into()),
            ],
        ),
        mem(
            "old-2",
            "staging runs on port 4000",
            "team",
            &[
                ("status", "superseded".into()),
                ("valid_at", MAR.into()),
                ("invalid_at", JUN.into()),
            ],
        ),
    ]);
    let result = match run(
        &source,
        &RecallRequest {
            trace: true,
            ..request("team")
        },
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(result.context, "");
    assert!(!result.degraded);
    assert!(result.included_memories.is_empty());
    let trace = match result.trace {
        Some(trace) => trace,
        None => panic!("trace missing"),
    };
    assert!(
        !trace.merged.is_empty(),
        "the seeds were found; policy is what dropped them"
    );
    assert_eq!(
        trace.dropped.len(),
        trace.merged.len(),
        "every seed is dropped with a named reason"
    );
    assert!(
        trace
            .dropped
            .iter()
            .all(|dropped| dropped.reason == "not current as of instant")
    );
    assert!(trace.ranked.is_empty(), "nothing survives to be ranked");
}

#[test]
fn results_are_capped_only_after_policy_filtering() {
    let mut files = Vec::new();
    for index in 0..6 {
        let superseded = index < 4;
        files.push(mem(
            &format!("s{index}"),
            &format!("staging deployment note number {index}"),
            "team",
            &if superseded {
                vec![("status", "superseded".into()), ("invalid_at", MAR.into())]
            } else {
                Vec::new()
            },
        ));
    }
    let source = source_of(&files);
    let result = match run_full(
        &source,
        &request("team").with_limit(2),
        None,
        None,
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(result.included_memories.len(), 2);
    for id in ids(&result) {
        assert!(id == "s4" || id == "s5", "got {id}");
    }
}

struct FailingBackend;

impl SearchBackend for FailingBackend {
    fn search(&mut self, _query: &SearchQuery) -> SearchOutcome {
        SearchOutcome::Err {
            error: "index unavailable".to_owned(),
        }
    }
    fn reindex(&mut self, _namespace: &str) -> usize {
        0
    }
}

struct DegradingBackend;

impl SearchBackend for DegradingBackend {
    fn search(&mut self, _query: &SearchQuery) -> SearchOutcome {
        SearchOutcome::Ok(crate::search::port::SearchOk {
            lexical: vec![SearchHit {
                id: "a".to_owned(),
                score: 1.0,
            }],
            vector: Vec::new(),
            degraded: true,
            degraded_reason: Some("unreachable: down".to_owned()),
        })
    }
    fn reindex(&mut self, _namespace: &str) -> usize {
        1
    }
}

#[test]
fn a_total_search_failure_is_an_error_not_empty_context() {
    let source = source_of(&[]);
    let mut search = FailingBackend;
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
        vocab: &crate::vocab::FIXTURE,
    };
    match recall(deps, &request("team")) {
        Err(error) => assert_eq!(error.message, "index unavailable"),
        Ok(_) => panic!("expected a failure"),
    }
}

#[test]
fn a_vector_outage_returns_lexical_results_flagged_degraded() {
    let source = source_of(&[mem("a", "staging runs on port 3000", "team", &[])]);
    let mut search = DegradingBackend;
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
        vocab: &crate::vocab::FIXTURE,
    };
    let result = match recall(deps, &request("team")) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(result.degraded);
    assert!(
        result
            .degraded_reason
            .as_deref()
            .unwrap_or_default()
            .contains("unreachable")
    );
    assert_eq!(result.included_memories.len(), 1);
}

#[test]
fn an_empty_corpus_returns_empty_context_without_the_degraded_flag() {
    let source = source_of(&[]);
    let result = match run_full(&source, &request("team"), None, None, None, None) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(result.context, "");
    assert!(!result.degraded);
}

#[test]
fn entity_association_returns_related_facts_with_no_edge_store_present() {
    let source = source_of(&[
        mem(
            "seed",
            "staging runs on port 3000",
            "team",
            &[("entityRef", "svc-staging".into())],
        ),
        mem(
            "related",
            "staging is owned by the platform team",
            "team",
            &[("entityRef", "svc-staging".into())],
        ),
    ]);
    let result = match run_full(
        &source,
        &request("team").with_limit(1),
        None,
        None,
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(result.context.contains("svc-staging"));
    assert!(
        result.context.contains("owned by the platform team"),
        "the related fact rides along"
    );
}

#[test]
fn recall_without_a_graph_returns_the_seeds_unchanged() {
    let seeds = vec![
        SearchHit {
            id: "a".to_owned(),
            score: 1.0,
        },
        SearchHit {
            id: "b".to_owned(),
            score: 0.5,
        },
    ];
    assert_eq!(
        expand_via_graph(None, None, &seeds, JUL_MS, None, None),
        seeds
    );
}

fn hit(id: &str, score: f64) -> SearchHit {
    SearchHit {
        id: id.to_owned(),
        score,
    }
}

#[test]
fn merging_scales_bm25_into_the_cosine_range() {
    let merged = merge_hits(&[hit("a", 40.0)], &[hit("b", 0.9)]);
    assert_eq!(merged, [hit("a", 1.0), hit("b", 0.9)]);
}

#[test]
fn merging_rewards_agreement_and_scales_the_top_hit_to_one() {
    let merged = merge_hits(
        &[hit("a", 40.0), hit("b", 30.0)],
        &[hit("b", 0.9), hit("c", 0.8)],
    );
    let order: Vec<&str> = merged.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(order, ["b", "a", "c"]);
    let top = 0.75 + 0.9;
    assert!((merged[0].score - 1.0).abs() < 1e-12);
    assert!((merged[1].score - 1.0 / top).abs() < 1e-12);
    assert!((merged[2].score - 0.8 / top).abs() < 1e-12);
}

#[test]
fn merging_counts_an_id_once_per_side_at_its_best_score() {
    let merged = merge_hits(&[hit("a", 10.0), hit("a", 2.0), hit("b", 1.0)], &[]);
    assert_eq!(merged, [hit("a", 1.0), hit("b", 0.1)]);
}

#[test]
fn merge_order_is_deterministic_including_ties() {
    let a = merge_hits(
        &[
            SearchHit {
                id: "zulu".to_owned(),
                score: 1.0,
            },
            SearchHit {
                id: "alpha".to_owned(),
                score: 1.0,
            },
        ],
        &[],
    );
    assert_eq!(
        a.iter().map(|hit| hit.id.as_str()).collect::<Vec<_>>(),
        ["alpha", "zulu"]
    );
    let b = merge_hits(
        &[
            SearchHit {
                id: "alpha".to_owned(),
                score: 1.0,
            },
            SearchHit {
                id: "zulu".to_owned(),
                score: 1.0,
            },
        ],
        &[],
    );
    assert_eq!(a, b);
}

#[test]
fn boost_lifts_important_and_recent_memories() {
    let plain_file = mem("x", "x", "team", &[]);
    let plain = boost(&plain_file, 1.0, APR_MS);
    let important = boost(
        &mem(
            "x",
            "x",
            "team",
            &[(
                "importance",
                serde_json::from_str::<Value>(
                    "{\"score\":1,\"level\":\"critical\",\"reasons\":[]}",
                )
                .unwrap_or(Value::Null),
            )],
        ),
        1.0,
        APR_MS,
    );
    assert!(important > plain);
    assert_eq!(
        boost(
            &mem("x", "x", "team", &[("accessCount", num(20.0))]),
            1.0,
            APR_MS
        ),
        plain
    );
    // The recency term falls with age: March is closer to April than to
    // July.
    assert!(boost(&plain_file, 1.0, APR_MS) > boost(&plain_file, 1.0, JUL_MS));
}

#[test]
fn counting_an_access_does_not_change_the_next_recall() {
    let build = |counts: [f64; 3]| {
        let files: Vec<MemoryFile> = ["a", "b", "c"]
            .iter()
            .zip(counts)
            .map(|(id, n)| {
                mem(
                    id,
                    "staging runs on port 3000",
                    "team",
                    &[("accessCount", num(n))],
                )
            })
            .collect();
        source_of(&files)
    };
    let first = match run(&build([0.0, 0.0, 0.0]), &request("team")) {
        Ok(result) => result,
        Err(err) => panic!("{err}"),
    };
    let later = match run(&build([0.0, 3.0, 9.0]), &request("team")) {
        Ok(result) => result,
        Err(err) => panic!("{err}"),
    };
    assert_eq!(ids(&first), ["a", "b", "c"]);
    assert_eq!(ids(&first), ids(&later));
    assert_eq!(first.context, later.context);
}

#[test]
fn diversification_prefers_a_different_memory_over_a_near_duplicate() {
    let ranked = vec![
        Ranked {
            file: mem(
                "a",
                "the staging cluster runs on port three thousand",
                "team",
                &[],
            ),
            score: 1.0,
        },
        Ranked {
            file: mem(
                "b",
                "the staging cluster runs on port three thousand also",
                "team",
                &[],
            ),
            score: 0.99,
        },
        Ranked {
            file: mem(
                "c",
                "the billing service uses a completely different stack",
                "team",
                &[],
            ),
            score: 0.8,
        },
    ];
    let picked = diversify(&ranked, 0.5, 2);
    assert_eq!(
        picked
            .iter()
            .map(|entry| entry.file.frontmatter.id().unwrap_or_default())
            .collect::<Vec<_>>(),
        ["a", "c"],
        "the near-duplicate is skipped for the diverse one"
    );
}

#[test]
fn a_zero_limit_diversifies_to_nothing() {
    assert!(diversify(&[], 0.7, 0).is_empty());
}

#[test]
fn the_trace_shape_is_stable_across_every_stage() {
    let mut files: Vec<MemoryFile> = (0..5)
        .map(|index| {
            mem(
                &format!("m{index}"),
                &format!("staging runs on port {}", 3000 + index),
                "team",
                &[],
            )
        })
        .collect();
    files.push(mem(
        "stale",
        "staging ran on port 1000",
        "team",
        &[("status", "superseded".into()), ("invalid_at", MAR.into())],
    ));
    let source = source_of(&files);
    let result = match run(
        &source,
        &RecallRequest {
            trace: true,
            ..request("team")
        },
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    let trace = match result.trace {
        Some(trace) => trace,
        None => panic!("trace was requested and not returned"),
    };
    assert!(trace.lexical.iter().all(|hit| !hit.id.is_empty()));
    assert!(trace.ranked.len() <= trace.merged.len());
    assert!(trace.selected.len() <= trace.ranked.len());
    assert!(
        trace
            .dropped
            .iter()
            .any(|dropped| dropped.reason == "not current as of instant")
    );
}

#[test]
fn omitting_trace_returns_no_trace_at_all() {
    let source = source_of(&[mem("m", "staging runs on port 3000", "team", &[])]);
    let result = match run_full(&source, &request("team"), None, None, None, None) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(result.trace.is_none());
}

#[test]
fn a_budget_too_small_to_fit_one_memory_still_traces_the_stages_that_ran() {
    let mut files: Vec<MemoryFile> = Vec::new();
    for index in 0..4 {
        files.push(mem(
            &format!("m{index}"),
            &format!("staging runs on port {}", 3000 + index),
            "team",
            &[],
        ));
    }
    let source = source_of(&files);
    let result = match run_full(
        &source,
        &RecallRequest {
            trace: true,
            ..request("team").with_limit(4).with_budget(20, 5)
        },
        None,
        None,
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    let trace = match result.trace {
        Some(trace) => trace,
        None => panic!("trace missing"),
    };
    assert!(
        !trace.ranked.is_empty(),
        "ranking ran even though nothing fit"
    );
    assert!(result.included_memories.len() < trace.selected.len() || result.truncated);
}

#[test]
fn the_bind_verdict_names_a_ceiling_and_is_independent_of_trace() {
    let mut files: Vec<MemoryFile> = Vec::new();
    for index in 0..8 {
        files.push(mem(
            &format!("m{index}"),
            &format!("staging runs on port {}", 3000 + index),
            "team",
            &[],
        ));
    }
    let source = source_of(&files);
    let capped = match run_full(
        &source,
        &RecallRequest {
            bind: true,
            ..request("team").with_limit(2).with_budget(9999, 9999)
        },
        None,
        None,
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    let bind = match capped.bind {
        Some(bind) => bind,
        None => panic!("bind was requested and not returned"),
    };
    assert_eq!(bind.binding, crate::recall_bind::Ceiling::Limit);
    assert!(capped.trace.is_none(), "bind must not drag trace along");

    let both = match run_full(
        &source,
        &RecallRequest {
            bind: true,
            trace: true,
            ..request("team")
        },
        None,
        None,
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(both.bind.is_some() && both.trace.is_some());
}

#[test]
fn omitting_bind_leaves_the_response_as_it_was() {
    let source = source_of(&[mem("m", "staging runs on port 3000", "team", &[])]);
    let result = match run_full(&source, &request("team"), None, None, None, None) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(result.bind.is_none());
}

#[test]
fn a_derived_memory_is_out_of_recall_by_default_and_marked_when_asked_for() {
    let source = source_of(&[
        mem(
            "obs1",
            "the office is in Lisbon",
            "team",
            &[("entityRef", "office".into())],
        ),
        mem(
            "concluded",
            "the office relocated to Lisbon over time",
            "team",
            &[
                ("entityRef", "office".into()),
                (
                    "derivedFrom",
                    serde_json::from_str::<Value>("[\"nonexistent-input\"]").unwrap_or(Value::Null),
                ),
            ],
        ),
    ]);
    let ask = RecallRequest::new("office location", "team")
        .with_limit(10)
        .with_budget(4000, 1000);
    let quiet = match run(&source, &ask) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(!ids(&quiet).contains(&"concluded".to_owned()));

    let loud = match run(
        &source,
        &RecallRequest {
            include_derived: true,
            ..ask
        },
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(ids(&loud).contains(&"concluded".to_owned()));
    assert!(
        loud.context.contains("(concluded)"),
        "the marking is in the text a writing agent would read back"
    );
}

#[test]
fn ae5_a_conclusion_replaces_its_evidence_in_the_context_never_joins_it() {
    let source = source_of(&[
        mem(
            "obs1",
            "shipping goes out on friday",
            "team",
            &[("entityRef", "ship".into())],
        ),
        mem(
            "obs2",
            "shipping is weekly",
            "team",
            &[("entityRef", "ship".into())],
        ),
        mem(
            "concluded",
            "shipping happens weekly on friday",
            "team",
            &[
                ("entityRef", "ship".into()),
                (
                    "derivedFrom",
                    serde_json::from_str::<Value>("[\"obs1\",\"obs2\"]").unwrap_or(Value::Null),
                ),
            ],
        ),
    ]);
    let ask = RecallRequest::new("shipping schedule", "team")
        .with_limit(10)
        .with_budget(4000, 1000);
    let with_derived = match run_full(
        &source,
        &RecallRequest {
            include_derived: true,
            ..ask.clone()
        },
        None,
        None,
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    let packed = ids(&with_derived);
    assert!(packed.contains(&"concluded".to_owned()));
    assert!(
        !packed.contains(&"obs1".to_owned()),
        "its evidence stepped aside"
    );
    assert!(!packed.contains(&"obs2".to_owned()));

    let without = match run_full(&source, &ask, None, None, None, None) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(
        ids(&without).contains(&"obs1".to_owned()),
        "the evidence competes normally"
    );
}

#[test]
fn a_conclusion_citing_a_memory_that_did_not_rank_is_admitted_anyway() {
    let source = source_of(&[mem(
        "concluded",
        "the deploy cadence settled down",
        "team",
        &[
            ("entityRef", "deploys".into()),
            (
                "derivedFrom",
                serde_json::from_str::<Value>("[\"never-retrieved\"]").unwrap_or(Value::Null),
            ),
        ],
    )]);
    let result = match run_full(
        &source,
        &RecallRequest {
            include_derived: true,
            ..RecallRequest::new("deploy cadence", "team")
        },
        None,
        None,
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(ids(&result).contains(&"concluded".to_owned()));
}

#[test]
fn a_conclusion_never_leaks_into_the_context_through_an_entity_card() {
    let source = source_of(&[
        mem(
            "obs1",
            "the office is in Lisbon",
            "team",
            &[("entityRef", "office".into())],
        ),
        mem(
            "obs2",
            "the office has forty desks",
            "team",
            &[("entityRef", "office".into())],
        ),
        mem(
            "concluded",
            "the office grew steadily in Lisbon",
            "team",
            &[
                ("entityRef", "office".into()),
                (
                    "derivedFrom",
                    serde_json::from_str::<Value>("[\"obs1\",\"obs2\"]").unwrap_or(Value::Null),
                ),
            ],
        ),
    ]);
    let result = match run_full(&source, &request("office"), None, None, None, None) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(
        !result.context.contains("grew steadily"),
        "the entities section is a read path and obeys the same check"
    );
}

#[test]
fn evidence_a_conclusion_displaced_does_not_come_back_as_supporting_text() {
    let source = source_of(&[
        mem(
            "obs1",
            "shipping goes out on friday",
            "team",
            &[("entityRef", "ship".into())],
        ),
        mem(
            "obs2",
            "shipping is weekly",
            "team",
            &[("entityRef", "ship".into())],
        ),
        mem(
            "obs3",
            "shipping uses the north dock",
            "team",
            &[("entityRef", "ship".into())],
        ),
        mem(
            "concluded",
            "shipping happens weekly on friday",
            "team",
            &[
                ("entityRef", "ship".into()),
                (
                    "derivedFrom",
                    serde_json::from_str::<Value>("[\"obs1\",\"obs2\"]").unwrap_or(Value::Null),
                ),
            ],
        ),
    ]);
    let result = match run_full(
        &source,
        &RecallRequest {
            include_derived: true,
            ..RecallRequest::new("shipping schedule", "team")
                .with_limit(10)
                .with_budget(4000, 1000)
        },
        None,
        None,
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    if ids(&result).contains(&"concluded".to_owned()) {
        assert!(
            !result.context.contains("goes out on friday"),
            "obs1 stepped aside everywhere"
        );
        assert!(!result.context.contains("shipping is weekly\n"), "obs2 too");
    }
}

#[test]
fn a_keep_set_narrows_the_pack_and_leaves_the_trace_whole() {
    let files: Vec<MemoryFile> = (0..5)
        .map(|i| {
            mem(
                &format!("m{i}"),
                &format!("staging runs on port {}", 3000 + i),
                "team",
                &[],
            )
        })
        .collect();
    let source = source_of(&files);
    let req = RecallRequest {
        trace: true,
        ..request("team")
    };
    let mut search = LocalSearchBackend::new(&source);
    let mut deps = RecallDeps {
        source: &source,
        search: &mut search,
        mmr_lambda: 0.7,
        now_ms: JUL_MS,
        graph: None,
        graph_options: None,
        profile: None,
        aliases: None,
        entities: None,
        vocab: &crate::vocab::FIXTURE,
    };
    let seeded = seed_stage(&mut deps, &req).unwrap_or_else(|e| panic!("{e}"));
    let full = assembly_stage(&deps, &req, &seeded).unwrap_or_else(|e| panic!("{e}"));
    let ranked: Vec<String> = full
        .trace
        .as_ref()
        .map(|t| t.ranked.iter().map(|s| s.id.clone()).collect())
        .unwrap_or_default();
    let all: BTreeSet<String> = ranked.iter().cloned().collect();
    let same = assembly_kept(&deps, &req, &seeded, Some(&all)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(same, full);
    let one: BTreeSet<String> = [ranked[1].clone()].into();
    let cut = assembly_kept(&deps, &req, &seeded, Some(&one)).unwrap_or_else(|e| panic!("{e}"));
    let ids: Vec<&str> = cut
        .included_memories
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(ids, [ranked[1].as_str()]);
    assert_eq!(cut.trace.map(|t| t.ranked.len()), Some(ranked.len()));
}

#[test]
fn without_a_cap_the_token_budget_decides_how_many_memories_pack() {
    let files: Vec<MemoryFile> = (0..30)
        .map(|i| {
            mem(
                &format!("m{i:02}"),
                &format!("staging port {} serves shard {i}", 4000 + i),
                "team",
                &[],
            )
        })
        .collect();
    let source = source_of(&files);
    let open = RecallRequest::new("staging port", "team").with_budget(40_000, 10_000);
    let filled = run(&source, &open).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ids(&filled).len(), 30);
    assert!(!filled.truncated);

    let capped = run(&source, &open.clone().with_limit(10)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ids(&capped).len(), 10);

    let tight = RecallRequest::new("staging port", "team").with_budget(400, 100);
    let packed = run(&source, &tight).unwrap_or_else(|e| panic!("{e}"));
    assert!(packed.truncated);
    assert!(ids(&packed).len() > 1 && ids(&packed).len() < 30);
}

#[test]
fn the_search_width_follows_the_cap_or_else_the_budget() {
    assert_eq!(seed_width(Some(10), 2000), 30);
    assert_eq!(seed_width(None, 2000), 125);
    assert_eq!(seed_width(None, 100), 30);
    assert_eq!(seed_width(None, 100_000), 300);
    assert_eq!(cap_of(0), None);
    assert_eq!(cap_of(8), Some(8));
}

#[test]
fn a_memory_from_the_callers_workspace_wins_a_tie_and_others_still_recall() {
    let files = vec![
        mem(
            "mem-elsewhere",
            "The staging port is 8080.",
            "team",
            &[("workspace", Value::String("harbor".into()))],
        ),
        mem(
            "mem-here",
            "The staging port is 8080.",
            "team",
            &[("workspace", Value::String("atlas".into()))],
        ),
    ];
    let source = source_of(&files);
    let ids = |workspace: Option<&str>| -> Result<Vec<String>, RecallError> {
        let mut req = request("team");
        req.workspace = workspace.map(str::to_owned);
        Ok(run(&source, &req)?
            .included_memories
            .iter()
            .map(|m| m.id.clone())
            .collect())
    };

    assert_eq!(
        ids(Some("atlas"))
            .ok()
            .and_then(|v| v.first().cloned())
            .as_deref(),
        Some("mem-here")
    );
    assert_eq!(
        ids(Some("harbor"))
            .ok()
            .and_then(|v| v.first().cloned())
            .as_deref(),
        Some("mem-elsewhere")
    );
    assert!(
        ids(Some("other")).is_ok_and(|v| v.len() == 2),
        "a boost, never a filter"
    );
}

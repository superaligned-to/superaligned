use super::fixtures::*;
use super::*;
use crate::core::json::num;
use crate::core::rank::is_generic_recall_excluded;
use crate::core::search::port::{SearchOutcome, SearchQuery};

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

    let now = match run_full(&source, &request("team"), None, None, None) {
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
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(
        pinned.context.contains("3000"),
        "history must remain queryable"
    );
    assert!(
        pinned.context.contains("(ended Monday 1 June 2026)"),
        "historical recall marks ended facts: {}",
        pinned.context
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
    let result = match run_full(&source, &request("alpha"), None, None, None) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(ids(&result), ["a"]);
}

#[test]
fn an_artifact_path_never_appears_in_generic_results() {
    let mut artifact = mem("artifact", "staging runs on port 3000", "team", &[]);
    artifact.locator = "team/artifacts/x.md".to_owned();
    let source = source_of(&[
        mem("plain", "staging runs on port 3000", "team", &[]),
        artifact,
    ]);
    let result = match run_full(&source, &request("team"), None, None, None) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(ids(&result), ["plain"]);
    assert!(is_generic_recall_excluded("/data/team/artifacts/x.md"));
    assert!(!is_generic_recall_excluded(
        "/data/team/memories/2026-03-01/x.md"
    ));
}

#[test]
fn an_all_superseded_corpus_returns_empty_context_and_says_so() {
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
    let result = match run_full(&source, &request("team").with_limit(2), None, None, None) {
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
        aliases: None,
        entities: None,
        vocab: &crate::memory::FIXTURE,
    };
    match recall(deps, &request("team"), None) {
        Err(error) => assert_eq!(error.message, "index unavailable"),
        Ok(_) => panic!("expected a failure"),
    }
}

#[test]
fn an_empty_corpus_returns_empty_context() {
    let source = source_of(&[]);
    let result = match run_full(&source, &request("team"), None, None, None) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(result.context, "");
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
    let result = match run_full(&source, &request("team").with_limit(1), None, None, None) {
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
    assert!(!trace.lexical.is_empty());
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
    let result = match run_full(&source, &request("team"), None, None, None) {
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

    let without = match run_full(&source, &ask, None, None, None) {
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
            "forty desks sit on the third floor",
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
    let result = match run_full(
        &source,
        &RecallRequest::new("office", "team"),
        None,
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(result.context.contains("Lisbon"));
    assert!(result.context.contains("Related entities"));
    assert!(result.context.contains("forty desks"));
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
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(ids(&result).contains(&"concluded".to_owned()));
    assert!(
        !result.context.contains("goes out on friday"),
        "obs1 stepped aside everywhere"
    );
    assert!(!result.context.contains("shipping is weekly\n"), "obs2 too");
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
fn a_memory_from_the_callers_workspace_scopes_strictly_by_default_and_soft_boosts_when_disabled() {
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
        mem(
            "mem-global",
            "The staging port is 8080.",
            "team",
            &[("entityRef", Value::String("person:alice".into()))],
        ),
    ];
    let source = source_of(&files);
    let ids = |workspace: Option<&str>, strict: bool| -> Result<Vec<String>, RankError> {
        let mut req = request("team").with_strict_workspace(strict);
        req.workspace = workspace.map(str::to_owned);
        Ok(run(&source, &req)?
            .included_memories
            .iter()
            .map(|m| m.id.clone())
            .collect())
    };

    let atlas_strict = ids(Some("atlas"), true).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(atlas_strict, ["mem-here", "mem-global"]);

    let harbor_strict = ids(Some("harbor"), true).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(harbor_strict, ["mem-elsewhere", "mem-global"]);

    let other_strict = ids(Some("other"), true).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(other_strict, ["mem-global"]);

    let atlas_soft = ids(Some("atlas"), false).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(atlas_soft.first().map(String::as_str), Some("mem-here"));
    assert_eq!(atlas_soft.len(), 3);

    let other_soft = ids(Some("other"), false).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(other_soft.len(), 3);
}

#[test]
fn scoped_lexical_seeding_prevents_other_workspace_starvation_and_tracks_telemetry() {
    let mut files: Vec<MemoryFile> = (0..35)
        .map(|i| {
            mem(
                &format!("other-{i:02}"),
                "deploy staging cluster port 3000 deploy staging",
                "team",
                &[("workspace", Value::String("other-app".into()))],
            )
        })
        .collect();
    files.push(mem(
        "target-1",
        "deploy staging cluster port 4000",
        "team",
        &[("workspace", Value::String("superaligned".into()))],
    ));
    files.push(mem(
        "target-2",
        "deploy staging cluster port 4001",
        "team",
        &[("workspace", Value::String("superaligned".into()))],
    ));
    let source = source_of(&files);
    let mut req = RecallRequest::new("deploy staging port", "team")
        .with_limit(5)
        .with_workspace("superaligned");
    req.trace = true;
    let res = run(&source, &req).unwrap_or_else(|e| panic!("{e}"));
    let mut got = ids(&res);
    got.sort();
    assert_eq!(got, ["target-1", "target-2"]);
    assert_eq!(res.telemetry.filtered_by_workspace, 35);
    assert!(res.telemetry.tokens_injected > 0);
    let trace = res.trace.unwrap_or_else(|| panic!("expected trace"));
    assert_eq!(
        trace
            .dropped
            .iter()
            .filter(|d| d.reason == "workspace_scope")
            .count(),
        35
    );
}

#[test]
fn archived_retired_and_forgotten_records_respect_include_archived_flag() {
    let source = source_of(&[
        mem("live", "staging port is 4000", "team", &[]),
        mem(
            "retired-status",
            "staging port is 4001",
            "team",
            &[("status", Value::String("RETIRED".into()))],
        ),
        mem(
            "archived-flag",
            "staging port is 4002",
            "team",
            &[("archived", Value::Bool(true))],
        ),
        mem(
            "entity-retired-marker",
            "legacy service metadata",
            "team",
            &[
                ("entityRef", Value::String("project:legacy".into())),
                (
                    "structuredAttributes",
                    serde_json::json!({"entityStatus": "retired"}),
                ),
            ],
        ),
        mem(
            "entity-retired-fact",
            "staging port is 4003 for legacy",
            "team",
            &[("entityRef", Value::String("project:legacy".into()))],
        ),
        mem(
            "admin-archived",
            "staging port is 4005",
            "team",
            &[("status", Value::String("archived".into()))],
        ),
        mem(
            "forgotten",
            "staging port is 4004",
            "team",
            &[("status", Value::String("forgotten".into()))],
        ),
    ]);

    let mut default_req = request("team");
    default_req.trace = true;
    let excluded = run(&source, &default_req).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ids(&excluded), ["live"]);
    assert_eq!(excluded.telemetry.filtered_by_archived, 3);
    let trace = excluded.trace.unwrap_or_else(|| panic!("expected trace"));
    assert!(
        trace
            .dropped
            .iter()
            .filter(|d| d.reason == "archived")
            .count()
            == 3,
        "{:?}",
        trace.dropped
    );

    let included = run(&source, &request("team").with_include_archived(true))
        .unwrap_or_else(|e| panic!("{e}"));
    let got = ids(&included);
    assert!(got.contains(&"live".to_owned()), "{got:?}");
    assert!(got.contains(&"retired-status".to_owned()), "{got:?}");
    assert!(got.contains(&"archived-flag".to_owned()), "{got:?}");
    assert!(got.contains(&"entity-retired-fact".to_owned()), "{got:?}");
    assert!(!got.contains(&"admin-archived".to_owned()), "{got:?}");
    assert!(!got.contains(&"forgotten".to_owned()), "{got:?}");
    assert_eq!(included.telemetry.filtered_by_archived, 0);
}

#[test]
fn conversational_acknowledgements_and_off_topic_prompts_return_empty_under_min_relevance() {
    let source = source_of(&[
        mem(
            "a",
            "postgres database connection pool runs on port 5432",
            "team",
            &[],
        ),
        mem(
            "b",
            "superaligned engine compiles with cargo clippy",
            "team",
            &[],
        ),
        mem(
            "c",
            "staging deployment uses systemd unit files",
            "team",
            &[],
        ),
        mem("d", "nginx reverse proxy routes api traffic", "team", &[]),
        mem(
            "e",
            "redis caches session tokens with short ttl",
            "team",
            &[],
        ),
        mem(
            "f",
            "metrics collector exports prometheus histograms",
            "team",
            &[],
        ),
    ]);

    for ack in ["ok thanks", "yep", "looks good", "keep going"] {
        let res = run(
            &source,
            &RecallRequest::new(ack, "team")
                .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(res.context, "", "prompt={ack}");
        assert!(res.included_memories.is_empty(), "prompt={ack}");
        assert_eq!(res.telemetry.tokens_injected, 0);
    }

    let off = run(
        &source,
        &RecallRequest::new(
            "kubernetes helm chart ingress controller database autoscaling",
            "team",
        )
        .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(off.context, "");
    assert!(off.included_memories.is_empty());
    assert!(off.telemetry.filtered_by_threshold > 0);
    assert_eq!(off.telemetry.tokens_injected, 0);

    let budget_test = run(
        &source,
        &RecallRequest::new("postgres database connection pool", "team")
            .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE)
            .with_budget(20, 5),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(budget_test.truncated);
    assert!(budget_test.telemetry.filtered_by_budget >= 1);
}

#[test]
fn proper_names_and_technical_nouns_recall_while_acknowledgements_and_zero_threshold_work() {
    let source = source_of(&[
        mem(
            "roger",
            "Roger leads the payments team in Berlin",
            "team",
            &[],
        ),
        mem(
            "go-lang",
            "Go services compile to single static binaries",
            "team",
            &[],
        ),
        mem(
            "next-js",
            "Next app router renders React server components",
            "team",
            &[],
        ),
        mem(
            "make-tool",
            "Make targets automate workspace builds and releases",
            "team",
            &[],
        ),
        mem(
            "ack-text",
            "ok thanks confirmed release checklist",
            "team",
            &[],
        ),
    ]);

    for (prompt, expected) in [
        ("Who is Roger?", "roger"),
        ("Explain Go", "go-lang"),
        ("What is Next?", "next-js"),
        ("How to use Make?", "make-tool"),
    ] {
        let res = run(
            &source,
            &RecallRequest::new(prompt, "team")
                .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(ids(&res), [expected], "prompt={prompt}");
    }

    for ack in [
        "ok thanks",
        "sounds good, proceed",
        "alright next",
        "keep going",
        "sure, go ahead",
        "roger that",
        "copy that",
        "lgtm",
        "got it, thanks!",
        "nice, continue",
    ] {
        let res = run(
            &source,
            &RecallRequest::new(ack, "team")
                .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(res.included_memories.is_empty(), "prompt={ack}");
    }

    let raw = run(
        &source,
        &RecallRequest::new("ok thanks", "team").with_min_relevance(0.0),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ids(&raw), ["ack-text"]);
}

#[test]
fn entity_archival_honors_retraction_and_historical_as_of_instants() {
    let base_fact = mem(
        "legacy-fact",
        "staging port is 4000 for legacy",
        "team",
        &[
            ("entityRef", Value::String("project:legacy".into())),
            ("valid_at", Value::String(MAR.into())),
        ],
    );
    let retire_marker = mem(
        "legacy-retire",
        "legacy service retired in June",
        "team",
        &[
            ("entityRef", Value::String("project:legacy".into())),
            ("valid_at", Value::String(JUN.into())),
            (
                "structuredAttributes",
                serde_json::json!({"entityStatus": "retired"}),
            ),
        ],
    );
    let active_source = source_of(&[base_fact.clone(), retire_marker.clone()]);

    let mut before_req = request("team");
    before_req.as_of_ms = Some(APR_MS);
    let before = run(&active_source, &before_req).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ids(&before), ["legacy-fact"]);

    let mut after_req = request("team");
    after_req.as_of_ms = Some(JUL_MS);
    let after = run(&active_source, &after_req).unwrap_or_else(|e| panic!("{e}"));
    assert!(after.included_memories.is_empty(), "{:?}", ids(&after));
    assert_eq!(after.telemetry.filtered_by_archived, 1);

    let mut retracted_marker = retire_marker;
    retracted_marker
        .frontmatter
        .set("invalid_at", Value::String(JUN.into()));
    let retracted_source = source_of(&[base_fact, retracted_marker]);
    let after_retract = run(&retracted_source, &after_req).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ids(&after_retract), ["legacy-fact"]);
    assert_eq!(after_retract.telemetry.filtered_by_archived, 0);
}

#[test]
fn subcomponent_retired_attribute_does_not_archive_entire_project_entity() {
    let source = source_of(&[
        mem(
            "active-fact",
            "staging port is 4000 for superaligned",
            "team",
            &[("entityRef", Value::String("superaligned".into()))],
        ),
        mem(
            "retired-subfeature",
            "the slides app has been retired from superaligned infrastructure",
            "team",
            &[
                ("entityRef", Value::String("superaligned".into())),
                (
                    "structuredAttributes",
                    serde_json::json!({"app": "slides", "status": "retired"}),
                ),
            ],
        ),
    ]);
    let res = run(&source, &request("team")).unwrap_or_else(|e| panic!("{e}"));
    assert!(
        ids(&res).contains(&"active-fact".to_owned()),
        "{:?}",
        ids(&res)
    );
    assert_eq!(res.telemetry.filtered_by_archived, 0);
}

#[test]
fn recall_drops_expired_and_ended_task_memories_while_keeping_live_task_and_durable_preference() {
    use crate::core::temporal::parse_instant;
    use crate::core::write_envelope::{
        EnvelopeContext, MemoryWriteInput, compose_memory_envelope_in,
    };

    let seal = |id: &str,
                content: &str,
                category: &str,
                created: &str,
                scope: Option<&str>,
                tags: Option<Vec<&str>>,
                invalid_at: Option<&str>| {
        let env = compose_memory_envelope_in(
            &MemoryWriteInput {
                id: Some(id.to_owned()),
                content: content.to_owned(),
                category: category.to_owned(),
                source: "write".to_owned(),
                namespace: "team".to_owned(),
                scope: scope.map(str::to_owned),
                tags: tags.map(|list| list.into_iter().map(str::to_owned).collect()),
                invalid_at: invalid_at.map(str::to_owned),
                ..MemoryWriteInput::default()
            },
            &EnvelopeContext {
                now: created.to_owned(),
                session_key: "sess-1".to_owned(),
            },
            &crate::memory::FIXTURE,
        )
        .unwrap_or_else(|err| panic!("{err}"));
        MemoryFile {
            locator: format!("team/memories/{id}.md"),
            frontmatter: env.frontmatter,
            content: env.content,
        }
    };

    let expired_task = seal(
        "task-expired",
        "Merge ORB-785 PR and push the release branch after CI passes",
        "fact",
        "2026-06-01T00:00:00.000Z",
        Some("task"),
        Some(vec!["task:orb-785"]),
        None,
    );
    let mut ended_early = seal(
        "task-ended",
        "Merge PR #84 and push the release branch v0.6.14",
        "fact",
        "2026-06-04T00:00:00.000Z",
        Some("task"),
        Some(vec!["task:pr#84"]),
        None,
    );
    ended_early.frontmatter.set(
        "invalid_at",
        Value::String("2026-06-04T12:00:00.000Z".into()),
    );
    let live_task = seal(
        "task-live",
        "Merge PR #92 and push the release branch once staging turns green",
        "fact",
        "2026-06-04T00:00:00.000Z",
        Some("task"),
        Some(vec!["task:pr#92"]),
        None,
    );
    let durable_pref = seal(
        "durable-pref",
        "The user wants completed PR work merged to main before pushing the release branch",
        "preference",
        "2026-06-01T00:00:00.000Z",
        Some("user"),
        None,
        None,
    );

    let source = source_of(&[expired_task, ended_early, live_task, durable_pref]);
    let as_of_ms =
        parse_instant("2026-06-05T00:00:00.000Z").unwrap_or_else(|| panic!("invalid test instant"));
    let req = RecallRequest {
        as_of_ms: Some(as_of_ms),
        ..RecallRequest::new("merge the PR and push the release branch", "team")
            .with_limit(10)
            .with_budget(4000, 1000)
    };
    let res = run(&source, &req).unwrap_or_else(|e| panic!("{e}"));
    let got = ids(&res);
    assert!(
        !got.iter().any(|id| id == "task-expired"),
        "expired task memory must be dropped: {got:?}"
    );
    assert!(
        !got.iter().any(|id| id == "task-ended"),
        "early-ended task memory must be dropped: {got:?}"
    );
    assert!(
        got.iter().any(|id| id == "task-live"),
        "in-TTL task memory must be returned: {got:?}"
    );
    assert!(
        got.iter().any(|id| id == "durable-pref"),
        "durable preference must be returned: {got:?}"
    );
}

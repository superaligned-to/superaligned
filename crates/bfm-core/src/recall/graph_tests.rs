//! The graph, namespace and alias vectors for the recall pipeline.
//!
//! Each asserts the same result with and without the graph where the claim is
//! about traversal, and namespace cases assert selection across namespaces.

use super::fixtures::*;
use super::*;
use crate::graph::store::GraphStore;
use crate::source::MapSource;

#[test]
fn traversal_reaches_a_record_sharing_no_words_with_the_question() {
    let source = source_of(&[
        mem(
            "seed",
            "the checkout service listens on port 4000",
            "team",
            &[("entityRef", "svc-checkout".into())],
        ),
        mem(
            "far",
            "escalations go to Priya between 09:00 and 17:00",
            "team",
            &[("entityRef", "svc-checkout".into())],
        ),
    ]);
    let namespaces = vec!["team".to_owned()];
    let ask = RecallRequest::new("which port does checkout listen on", "team")
        .with_limit(10)
        .with_budget(6000, 1500);

    let without = match run_full(&source, &ask, None, None, None, None) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(
        !ids(&without).contains(&"far".to_owned()),
        "search found it unaided, so this proves nothing about traversal"
    );

    let view = graph_view_for(&source, &namespaces);
    let with_graph = match run_full(
        &source,
        &ask,
        Some(&view),
        Some(&graph_options()),
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(
        ids(&with_graph).contains(&"far".to_owned()),
        "traversal did not reach the record behind the shared entity"
    );
    assert!(with_graph.expanded_count > 0);
}

#[test]
fn a_superseded_neighbour_is_hidden_now_and_reachable_as_of_its_own_window() {
    let source = source_of(&[
        mem(
            "current",
            "the checkout service listens on port 4000",
            "team",
            &[("entityRef", "svc-checkout".into())],
        ),
        mem(
            "history",
            "escalations went to Priya on the old rota",
            "team",
            &[
                ("entityRef", "svc-checkout".into()),
                ("status", "superseded".into()),
                ("valid_at", MAR.into()),
                ("invalid_at", JUN.into()),
            ],
        ),
    ]);
    let namespaces = vec!["team".to_owned()];
    let view = graph_view_for(&source, &namespaces);
    let ask = RecallRequest::new("which port does checkout listen on", "team")
        .with_limit(10)
        .with_budget(6000, 1500);

    let now = match run_full(
        &source,
        &ask,
        Some(&view),
        Some(&graph_options()),
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(!ids(&now).contains(&"history".to_owned()));

    let then = match run_full(
        &source,
        &RecallRequest {
            as_of_ms: Some(APR_MS),
            ..ask
        },
        Some(&view),
        Some(&graph_options()),
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(
        ids(&then).contains(&"history".to_owned()),
        "a historical query could not reach the record that was true then"
    );
}

#[test]
fn zero_hops_or_a_zero_beam_turns_expansion_off_entirely() {
    let source = source_of(&[
        mem(
            "seed",
            "the checkout service listens on port 4000",
            "team",
            &[("entityRef", "svc-checkout".into())],
        ),
        mem(
            "far",
            "escalations go to Priya between 09:00 and 17:00",
            "team",
            &[("entityRef", "svc-checkout".into())],
        ),
    ]);
    let namespaces = vec!["team".to_owned()];
    let view = graph_view_for(&source, &namespaces);
    let ask = RecallRequest::new("which port does checkout listen on", "team")
        .with_limit(10)
        .with_budget(6000, 1500);

    for off in [
        GraphRecallOptions {
            max_hops: 0,
            ..graph_options()
        },
        GraphRecallOptions {
            beam_width: 0,
            ..graph_options()
        },
    ] {
        let result = match run_full(&source, &ask, Some(&view), Some(&off), None, None) {
            Ok(result) => result,
            Err(error) => panic!("{error}"),
        };
        assert_eq!(result.expanded_count, 0);
        assert!(!ids(&result).contains(&"far".to_owned()));
    }
}

#[test]
fn expansion_is_deterministic_against_an_unchanged_corpus() {
    let mut files: Vec<MemoryFile> = Vec::new();
    for index in 0..6 {
        files.push(mem(
            &format!("m{index}"),
            &format!("fact number {index} about the checkout service"),
            "team",
            &[
                (
                    "entityRef",
                    if index % 2 == 0 {
                        "svc-checkout"
                    } else {
                        "svc-billing"
                    }
                    .into(),
                ),
                ("threadId", "s-1".into()),
            ],
        ));
    }
    let source = source_of(&files);
    let namespaces = vec!["team".to_owned()];
    let view = graph_view_for(&source, &namespaces);
    let ask = RecallRequest::new("checkout service", "team")
        .with_limit(10)
        .with_budget(6000, 1500);
    let a = match run_full(
        &source,
        &ask,
        Some(&view),
        Some(&graph_options()),
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    let b = match run_full(
        &source,
        &ask,
        Some(&view),
        Some(&graph_options()),
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(a.included_memories, b.included_memories);
    assert_eq!(a.context, b.context);
}

#[test]
fn expansion_respects_the_token_budget_rather_than_overflowing_it() {
    let mut files: Vec<MemoryFile> = Vec::new();
    for index in 0..30 {
        files.push(mem(
            &format!("m{index:02}"),
            &format!("{} record {index}", "padding ".repeat(20)),
            "team",
            &[("entityRef", "svc-checkout".into())],
        ));
    }
    let source = source_of(&files);
    let namespaces = vec!["team".to_owned()];
    let view = graph_view_for(&source, &namespaces);
    let result = match run_full(
        &source,
        &RecallRequest::new("checkout", "team")
            .with_limit(10)
            .with_budget(900, 220),
        Some(&view),
        Some(&graph_options()),
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(
        result.context.chars().count() <= 900,
        "context ran to {} chars",
        result.context.chars().count()
    );
}

#[test]
fn an_archived_record_leaves_the_graph_and_the_read_path_backstops_a_stale_one() {
    let files = vec![
        mem(
            "keep",
            "the checkout service listens on port 4000",
            "team",
            &[("entityRef", "svc-checkout".into())],
        ),
        mem(
            "doomed",
            "escalations go to Priya between 09:00 and 17:00",
            "team",
            &[("entityRef", "svc-checkout".into())],
        ),
    ];
    let source = source_of(&files);
    let namespaces = vec!["team".to_owned()];
    let ask = RecallRequest::new("which port does checkout listen on", "team")
        .with_limit(10)
        .with_budget(6000, 1500);
    let view = graph_view_for(&source, &namespaces);
    let before = match run_full(
        &source,
        &ask,
        Some(&view),
        Some(&graph_options()),
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(ids(&before).contains(&"doomed".to_owned()));

    // What archiving does to a record, with
    // the graph deliberately left stale: the read-path filter is the
    // second line of defence.
    let mut archived = files.clone();
    archived[1].frontmatter.set("status", "archived");
    archived[1].frontmatter.set("archivedAt", JUN);
    let archived_source = source_of(&archived);
    let stale = match run_full(
        &archived_source,
        &ask,
        Some(&view),
        Some(&graph_options()),
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(
        !ids(&stale).contains(&"doomed".to_owned()),
        "an archived record reached the caller, so the read-path filter is broken too"
    );
}

#[test]
fn a_namespace_set_recall_reads_selected_namespaces_and_excludes_others() {
    let source = source_of(&[
        mem(
            "project-notes",
            "acme signed the enterprise contract in march",
            "project-notes",
            &[("entityRef", "acme".into())],
        ),
        mem(
            "mine",
            "acme contract renewal notes are in my drafts folder",
            "alpha",
            &[("entityRef", "acme".into())],
        ),
        mem(
            "hers",
            "acme contract draft two lives on alice's laptop",
            "gamma",
            &[("entityRef", "acme".into())],
        ),
    ]);
    let ask = RecallRequest {
        namespaces: Some(vec!["alpha".to_owned(), "project-notes".to_owned()]),
        trace: true,
        ..RecallRequest::new("acme contract", "alpha")
    };
    let result = match run_full(&source, &ask, None, None, None, None) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    let mut gotten = ids(&result);
    gotten.sort();
    assert_eq!(
        gotten,
        ["mine", "project-notes"],
        "selected namespaces share a budget"
    );
    let trace = match result.trace {
        Some(trace) => trace,
        None => panic!("trace missing"),
    };
    assert!(
        !trace
            .dropped
            .iter()
            .any(|dropped| dropped.reason == "other namespace"),
        "hits from the read set are kept"
    );
    assert!(!trace.merged.iter().any(|hit| hit.id == "hers"));
}

#[test]
fn a_namespace_recall_excludes_records_in_other_namespaces() {
    let source = source_of(&[
        mem(
            "shared",
            "acme signed the enterprise contract in march",
            "project-notes",
            &[("entityRef", "acme".into())],
        ),
        mem(
            "mine",
            "acme contract renewal notes are in my drafts folder",
            "alpha",
            &[("entityRef", "acme".into())],
        ),
    ]);
    let result = match run_full(
        &source,
        &RecallRequest {
            trace: true,
            ..RecallRequest::new("acme contract", "project-notes")
        },
        None,
        None,
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    let gotten = ids(&result);
    assert!(gotten.contains(&"shared".to_owned()));
    assert!(!gotten.contains(&"mine".to_owned()));
    let trace = match result.trace {
        Some(trace) => trace,
        None => panic!("trace missing"),
    };
    let mut seeds: Vec<&SearchHit> = Vec::new();
    seeds.extend(trace.lexical.iter());
    seeds.extend(trace.vector.iter());
    seeds.extend(trace.merged.iter());
    assert!(
        seeds.iter().all(|hit| hit.id == "shared"),
        "seeds come only from the selected namespace"
    );
}

#[test]
fn a_seed_reaches_a_relevant_memory_in_another_namespace_through_the_entity() {
    let source = source_of(&[
        mem(
            "mine",
            "quokka rollout checklist for my laptop",
            "alpha",
            &[("entityRef", "quokka".into())],
        ),
        mem(
            "shared",
            "the service ships behind the blue gateway",
            "project-notes",
            &[("entityRef", "quokka".into())],
        ),
    ]);
    let namespaces = vec!["alpha".to_owned(), "project-notes".to_owned()];
    let ask = RecallRequest {
        namespaces: Some(namespaces.clone()),
        ..RecallRequest::new("quokka rollout checklist", "alpha")
    };
    let without = match run_full(&source, &ask, None, None, None, None) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(
        ids(&without),
        ["mine"],
        "no words in common, so seeds alone miss it"
    );

    let view = graph_view_for(&source, &namespaces);
    let with_graph = match run_full(
        &source,
        &ask,
        Some(&view),
        Some(&graph_options()),
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    let mut gotten = ids(&with_graph);
    gotten.sort();
    assert_eq!(gotten, ["mine", "shared"]);

    let shared_view = graph_view_for(&source, &["team".to_owned()]);
    let shared_only = match run_full(
        &source,
        &RecallRequest::new("quokka rollout checklist", "team"),
        Some(&shared_view),
        Some(&graph_options()),
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(
        ids(&shared_only).is_empty(),
        "a namespace-set walk does not reach an unselected seed"
    );
}

#[test]
fn with_namespaces_unset_a_recall_behaves_exactly_as_a_single_namespace_one() {
    let source = source_of(&[
        mem(
            "shared",
            "acme signed the enterprise contract in march",
            "team",
            &[("entityRef", "acme".into())],
        ),
        mem(
            "mine",
            "acme contract renewal notes are in my drafts folder",
            "alpha",
            &[("entityRef", "acme".into())],
        ),
    ]);
    let ask = RecallRequest {
        trace: true,
        count_access: Some(false),
        ..RecallRequest::new("acme contract", "team")
    };
    let unset = match run_full(&source, &ask, None, None, None, None) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    let single = match run_full(
        &source,
        &RecallRequest {
            namespaces: Some(vec!["team".to_owned()]),
            ..ask
        },
        None,
        None,
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(unset.context, single.context);
    assert_eq!(unset.trace, single.trace);
}

#[test]
fn the_profile_rides_ahead_of_the_memories() {
    let source = source_of(&[mem("m", "the release train leaves on tuesday", "team", &[])]);
    let result = match run_full(
        &source,
        &RecallRequest::new("release train", "team"),
        None,
        None,
        Some("  prefers terse answers  "),
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(result.context.starts_with("## User profile"));
    assert!(result.context.contains("prefers terse answers"));
    assert!(ok(&result));
}

#[test]
fn an_alias_merge_reaches_the_entity_card_and_the_graph() {
    let source = source_of(&[
        mem(
            "shared",
            "orbit ships a single binary",
            "team",
            &[("entityRef", "orbit".into())],
        ),
        mem(
            "mine",
            "my kettle notes for the project",
            "alpha",
            &[("entityRef", "project:orbit".into())],
        ),
    ]);
    let table = crate::entity_alias::build_alias_table(&[crate::entity_alias::AliasEntry {
        from: "project:orbit".to_owned(),
        to: "orbit".to_owned(),
        verdict: crate::entity_alias::Verdict::Same,
        at: String::new(),
        reason: None,
    }]);
    let ask = RecallRequest {
        namespaces: Some(vec!["alpha".to_owned(), "team".to_owned()]),
        ..RecallRequest::new("kettle notes", "alpha")
    };
    let result = match run_full(&source, &ask, None, None, None, Some(&table)) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(ids(&result), ["mine"]);
    assert!(
        result.context.contains("single binary"),
        "the entity alias folds the two spellings onto the same entity"
    );
}

#[test]
fn the_graph_store_builds_the_view_a_recall_walks() {
    let mut source = MapSource::new();
    source.push(mem(
        "m1",
        "the staging cluster",
        "team",
        &[("entityRef", "svc".into())],
    ));
    source.push(mem(
        "m2",
        "the other fact",
        "team",
        &[("entityRef", "svc".into())],
    ));
    let mut store = GraphStore::new(&source, None, &crate::vocab::FIXTURE);
    let view = store.view(&["team".to_owned()]);
    assert!(view.nodes.contains_key("m1"));
    assert!(view.nodes.contains_key("entity:svc"));
}

fn priya_corpus() -> MapSource {
    source_of(&[
        mem(
            "rota",
            "she runs the on-call rota",
            "team",
            &[("entityRef", "person:priya".into())],
        ),
        mem("lunch", "lunch is at noon", "team", &[]),
    ])
}

#[test]
fn an_entity_named_in_the_prompt_seeds_the_walk_to_its_memories() {
    let source = priya_corpus();
    let view = graph_view_for(&source, &["team".to_owned()]);
    let ask = RecallRequest {
        trace: true,
        ..RecallRequest::new("what does Priya handle", "team").with_budget(6000, 1500)
    };

    let blind = run_full(&source, &ask, None, None, None, None).unwrap_or_else(|e| panic!("{e}"));
    assert!(!ids(&blind).contains(&"rota".to_owned()));

    let seen = run_full(
        &source,
        &ask,
        Some(&view),
        Some(&graph_options()),
        None,
        None,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ids(&seen), ["rota"]);
    let trace = seen.trace.unwrap_or_else(|| panic!("no trace"));
    assert!(
        trace
            .walk
            .iter()
            .any(|h| h.id == "entity:person:priya" && h.hops == 0)
    );
    assert!(!trace.dropped.iter().any(|d| d.id.starts_with("entity:")));
}

#[test]
fn an_alias_in_the_prompt_seeds_the_entity_it_resolves_to() {
    let source = priya_corpus();
    let view = graph_view_for(&source, &["team".to_owned()]);
    let aliases = crate::entity_alias::build_alias_table(&[crate::entity_alias::AliasEntry {
        from: "Priyanka Rao".to_owned(),
        to: "person:priya".to_owned(),
        verdict: crate::entity_alias::Verdict::Same,
        at: MAR.to_owned(),
        reason: None,
    }]);
    let ask = RecallRequest::new("what does priyanka rao handle", "team").with_budget(6000, 1500);
    let seen = run_full(
        &source,
        &ask,
        Some(&view),
        Some(&graph_options()),
        None,
        Some(&aliases),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ids(&seen), ["rota"]);
}

#[test]
fn a_short_or_unnamed_entity_never_seeds() {
    let source = source_of(&[mem(
        "x",
        "unrelated words",
        "team",
        &[("entityRef", "ui".into())],
    )]);
    let view = graph_view_for(&source, &["team".to_owned()]);
    assert!(entity_seeds(&view, "fix the ui", None).is_empty());
    assert!(entity_seeds(&view, "nothing named here", None).is_empty());
}

#[test]
fn a_winner_packs_with_its_adjacent_turns_in_time_order_and_dated() {
    let turn = |id: &str, content: &str, created: &str, over: &[(&str, Value)]| {
        let mut fields = vec![("threadId", "t1".into()), ("created", created.into())];
        fields.extend(over.iter().cloned());
        mem(id, content, "team", &fields)
    };
    let source = source_of(&[
        turn(
            "before",
            "we met at the harbour cafe",
            "2026-03-02T10:00:00.000Z",
            &[],
        ),
        turn(
            "hit",
            "the staging port is 4000",
            "2026-03-02T10:01:00.000Z",
            &[],
        ),
        turn(
            "after",
            "bring the badge",
            "2026-03-02T10:02:00.000Z",
            &[("valid_at", JUN.into())],
        ),
        turn(
            "far",
            "far away in the thread",
            "2026-03-02T10:09:00.000Z",
            &[],
        ),
    ]);
    let view = graph_view_for(&source, &["team".to_owned()]);
    let ask = RecallRequest::new("staging port", "team")
        .with_limit(1)
        .with_budget(6000, 1500);
    let got = run_full(
        &source,
        &ask,
        Some(&view),
        Some(&graph_options()),
        None,
        None,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ids(&got), ["before", "hit", "after"]);
    assert!(got.context.contains(
        "### Monday 2 March 2026\n\n- we met at the harbour cafe\n\n- the staging port is 4000"
    ));
    assert!(
        got.context
            .contains("### Monday 1 June 2026\n\n- (said Monday 2 March 2026) bring the badge")
    );
}

#[test]
fn a_line_dates_what_happened_then_when_it_was_said() {
    let backfilled = |id: &str, content: &str, over: &[(&str, Value)]| {
        let mut fields = vec![("created", "2026-06-07T16:42:03.238Z".into())];
        fields.extend(over.iter().cloned());
        mem(id, content, "team", &fields)
    };
    let source = source_of(&[
        backfilled(
            "both",
            "caroline went to the support group",
            &[
                ("valid_at", "2023-05-07T00:00:00.000Z".into()),
                ("observedAt", "2023-05-08T13:56:00.000Z".into()),
            ],
        ),
        backfilled(
            "same",
            "caroline painted a sunrise",
            &[
                ("valid_at", "2023-05-08T00:00:00.000Z".into()),
                ("observedAt", "2023-05-08T13:56:00.000Z".into()),
            ],
        ),
        backfilled(
            "said",
            "caroline researched adoption agencies",
            &[("observedAt", "2023-05-08T13:56:00.000Z".into())],
        ),
        backfilled("bare", "caroline likes the beach", &[]),
    ]);
    let ask = RecallRequest::new("caroline", "team").with_budget(6000, 1500);
    let got = run_full(&source, &ask, None, None, None, None).unwrap_or_else(|e| panic!("{e}"));
    let order: Vec<usize> = [
        "### Sunday 7 May 2023",
        "- (said Monday 8 May 2023) caroline went to the support group",
        "### Monday 8 May 2023",
        "### Sunday 7 June 2026",
        "- caroline likes the beach",
    ]
    .iter()
    .map(|line| {
        got.context
            .find(line)
            .unwrap_or_else(|| panic!("{line} missing from {}", got.context))
    })
    .collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{}", got.context);
    for line in [
        "- caroline painted a sunrise",
        "- caroline researched adoption agencies",
    ] {
        assert!(
            got.context.contains(line),
            "{line} missing from {}",
            got.context
        );
    }
}

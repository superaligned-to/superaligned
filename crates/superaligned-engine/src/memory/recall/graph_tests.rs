use super::fixtures::*;
use super::*;
use crate::core::graph::store::GraphStore;
use crate::core::source::MapSource;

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
    let ask = RecallRequest::new("which port does checkout listen on", "team")
        .with_limit(10)
        .with_budget(6000, 1500);

    let without = match run_full(&source, &ask, None, None, None) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(
        !ids(&without).contains(&"far".to_owned()),
        "search found it unaided, so this proves nothing about traversal"
    );

    let view = graph_view_for(&source, "team");
    let with_graph = match run_full(&source, &ask, Some(&view), Some(&graph_options()), None) {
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
    let view = graph_view_for(&source, "team");
    let ask = RecallRequest::new("which port does checkout listen on", "team")
        .with_limit(10)
        .with_budget(6000, 1500);

    let now = match run_full(&source, &ask, Some(&view), Some(&graph_options()), None) {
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
    let view = graph_view_for(&source, "team");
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
        let result = match run_full(&source, &ask, Some(&view), Some(&off), None) {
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
    let view = graph_view_for(&source, "team");
    let ask = RecallRequest::new("checkout service", "team")
        .with_limit(10)
        .with_budget(6000, 1500);
    let a = match run_full(&source, &ask, Some(&view), Some(&graph_options()), None) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    let b = match run_full(&source, &ask, Some(&view), Some(&graph_options()), None) {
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
    let view = graph_view_for(&source, "team");
    let result = match run_full(
        &source,
        &RecallRequest::new("checkout", "team")
            .with_limit(10)
            .with_budget(900, 220),
        Some(&view),
        Some(&graph_options()),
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
    let ask = RecallRequest::new("which port does checkout listen on", "team")
        .with_limit(10)
        .with_budget(6000, 1500);
    let view = graph_view_for(&source, "team");
    let before = match run_full(&source, &ask, Some(&view), Some(&graph_options()), None) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(ids(&before).contains(&"doomed".to_owned()));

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
    seeds.extend(trace.merged.iter());
    assert!(!seeds.is_empty());
    assert!(
        seeds.iter().all(|hit| hit.id == "shared"),
        "seeds come only from the selected namespace"
    );
}

#[test]
fn active_ontology_rides_ahead_of_memories_and_omits_when_empty() {
    let source = source_of(&[mem("m", "the release train leaves on tuesday", "team", &[])]);
    let result = match run_full(
        &source,
        &RecallRequest::new("release train", "team"),
        None,
        None,
        None,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(
        result.context.starts_with("## Active schema"),
        "{}",
        result.context
    );
    assert!(result.context.contains("Categories:"), "{}", result.context);
    assert!(
        result.context.contains("person (actor)"),
        "{}",
        result.context
    );
    assert!(result.context.contains("Edges:"), "{}", result.context);
    assert!(result.context.contains("contradicts"), "{}", result.context);
    assert!(ok(&result));

    let empty_vocab = Vocabulary::default();
    let schemaless = match run_with_vocab(
        &source,
        &RecallRequest::new("release train", "team"),
        None,
        None,
        None,
        &empty_vocab,
    ) {
        Ok(result) => result,
        Err(error) => panic!("{error}"),
    };
    assert!(
        !schemaless.context.contains("## Active schema"),
        "{}",
        schemaless.context
    );
    assert!(schemaless.context.starts_with("## Relevant memories"));
}

#[test]
fn traversed_relations_and_entity_roles_appear_in_context_and_result() {
    let links_m1 = serde_json::json!([
        {"kind": "contradicts", "targetId": "m2"},
        {"kind": "supports", "targetId": "m3"}
    ]);
    let rels_m4 = serde_json::json!([
        {"type": "depends_on", "target": "repository:orbit"}
    ]);
    let source = source_of(&[
        mem(
            "m1",
            "checkout service uses synchronous retries",
            "team",
            &[
                ("category", "decision".into()),
                ("entityRef", "person:alice".into()),
                ("threadId", "t-rel".into()),
                ("links", links_m1),
            ],
        ),
        mem(
            "m2",
            "checkout service uses async dead letter queue",
            "team",
            &[
                ("entityRef", "person:alice".into()),
                ("threadId", "t-rel".into()),
            ],
        ),
        mem(
            "m3",
            "alice confirmed retry limits in staging",
            "team",
            &[("entityRef", "person:alice".into())],
        ),
        mem(
            "m4",
            "checkout worker builds from orbit",
            "team",
            &[
                ("entityRef", "repository:checkout".into()),
                ("relations", rels_m4),
            ],
        ),
        mem(
            "m5",
            "checkout repo deploys on friday",
            "team",
            &[("entityRef", "repository:checkout".into())],
        ),
        mem(
            "m6",
            "alice owns staging credentials",
            "team",
            &[("entityRef", "person:alice".into())],
        ),
    ]);
    let view = graph_view_for(&source, "team");
    let ask = RecallRequest::new("checkout service retries orbit", "team")
        .with_limit(4)
        .with_budget(6000, 1500);
    let got = run_full(&source, &ask, Some(&view), Some(&graph_options()), None)
        .unwrap_or_else(|e| panic!("{e}"));

    assert!(got.context.contains("## Active schema"), "{}", got.context);
    assert!(
        got.context.contains("### person:alice (actor)"),
        "{}",
        got.context
    );
    assert!(
        got.context.contains("### repository:checkout"),
        "{}",
        got.context
    );
    assert!(
        got.context
            .contains("[decision | id:m1 | about person:alice]"),
        "{}",
        got.context
    );
    assert!(
        got.context.contains("  -> contradicts m2"),
        "{}",
        got.context
    );
    assert!(got.context.contains("  -> supports m3"), "{}", got.context);
    assert!(
        got.context.contains("  -> depends_on repository:orbit"),
        "{}",
        got.context
    );
    assert!(!got.context.contains("  -> co_occurs"), "{}", got.context);
    assert!(!got.context.contains("  -> about"), "{}", got.context);

    let m1_rels = got
        .relations
        .get("m1")
        .unwrap_or_else(|| panic!("m1 relations missing: {:?}", got.relations));
    assert_eq!(m1_rels.len(), 2);
    assert!(m1_rels.contains(&RecalledRelation {
        edge: "contradicts".to_owned(),
        target: "m2".to_owned(),
        target_label: None,
    }));
    assert!(m1_rels.contains(&RecalledRelation {
        edge: "supports".to_owned(),
        target: "m3".to_owned(),
        target_label: None,
    }));

    let m4_rels = got
        .relations
        .get("m4")
        .unwrap_or_else(|| panic!("m4 relations missing: {:?}", got.relations));
    assert_eq!(
        m4_rels,
        &[RecalledRelation {
            edge: "depends_on".to_owned(),
            target: "entity:repository:orbit".to_owned(),
            target_label: Some("repository:orbit".to_owned()),
        }]
    );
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
            "team",
            &[("entityRef", "project:orbit".into())],
        ),
    ]);
    let table =
        crate::core::entity_alias::build_alias_table(&[crate::core::entity_alias::AliasEntry {
            from: "project:orbit".to_owned(),
            to: "orbit".to_owned(),
            verdict: crate::core::entity_alias::Verdict::Same,
            at: String::new(),
            reason: None,
        }]);
    let ask = RecallRequest::new("kettle notes", "team");
    let result = match run_full(&source, &ask, None, None, Some(&table)) {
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
    let mut store = GraphStore::new(&source, None, &crate::memory::FIXTURE);
    let view = store.view("team");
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
    let view = graph_view_for(&source, "team");
    let ask = RecallRequest {
        trace: true,
        ..RecallRequest::new("what does Priya handle", "team").with_budget(6000, 1500)
    };

    let blind = run_full(&source, &ask, None, None, None).unwrap_or_else(|e| panic!("{e}"));
    assert!(!ids(&blind).contains(&"rota".to_owned()));

    let seen = run_full(&source, &ask, Some(&view), Some(&graph_options()), None)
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
    let view = graph_view_for(&source, "team");
    let aliases =
        crate::core::entity_alias::build_alias_table(&[crate::core::entity_alias::AliasEntry {
            from: "Priyanka Rao".to_owned(),
            to: "person:priya".to_owned(),
            verdict: crate::core::entity_alias::Verdict::Same,
            at: MAR.to_owned(),
            reason: None,
        }]);
    let ask = RecallRequest::new("what does priyanka rao handle", "team").with_budget(6000, 1500);
    let seen = run_full(
        &source,
        &ask,
        Some(&view),
        Some(&graph_options()),
        Some(&aliases),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ids(&seen), ["rota"]);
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
    let view = graph_view_for(&source, "team");
    let ask = RecallRequest::new("staging port", "team")
        .with_limit(3)
        .with_budget(6000, 1500);
    let got = run_full(&source, &ask, Some(&view), Some(&graph_options()), None)
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ids(&got), ["before", "hit", "after"]);
    assert!(got.context.contains(
        "### Monday 2 March 2026\n\n- [fact | id:before] we met at the harbour cafe\n\n- [fact | id:hit] the staging port is 4000"
    ));
    assert!(got.context.contains(
        "### Monday 1 June 2026\n\n- [fact | id:after] (said Monday 2 March 2026) bring the badge"
    ));
    let one = run_full(
        &source,
        &ask.with_limit(1),
        Some(&view),
        Some(&graph_options()),
        None,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ids(&one), ["hit"]);
}

#[test]
fn a_session_sibling_or_walked_neighbour_must_match_the_query_under_the_floor() {
    let turn = |id: &str, content: &str, minute: u32| {
        mem(
            id,
            content,
            "team",
            &[
                ("sessionKey", "s-1".into()),
                (
                    "created",
                    format!("2026-03-02T10:{minute:02}:00.000Z").into(),
                ),
            ],
        )
    };
    let source = source_of(&[
        turn(
            "push",
            "Never force push to main; open a pull request instead.",
            0,
        ),
        turn(
            "lint",
            "Run the linter with deny warnings before every commit.",
            1,
        ),
        turn(
            "push-why",
            "Force push to main rewrote shared history last March.",
            2,
        ),
    ]);
    let view = graph_view_for(&source, "team");
    let ask = RecallRequest::new("can I force push to main", "team").with_budget(6000, 1500);
    let open = run_full(&source, &ask, Some(&view), Some(&graph_options()), None)
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(ids(&open).contains(&"lint".to_owned()), "{:?}", ids(&open));

    let floored = run_full(
        &source,
        &ask.clone()
            .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE),
        Some(&view),
        Some(&graph_options()),
        None,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let got = ids(&floored);
    assert!(got.contains(&"push".to_owned()), "{got:?}");
    assert!(got.contains(&"push-why".to_owned()), "{got:?}");
    assert!(!got.contains(&"lint".to_owned()), "{got:?}");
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
    let got = run_full(&source, &ask, None, None, None).unwrap_or_else(|e| panic!("{e}"));
    let order: Vec<usize> = [
        "### Sunday 7 May 2023",
        "- [fact | id:both] (said Monday 8 May 2023) caroline went to the support group",
        "### Monday 8 May 2023",
        "### Sunday 7 June 2026",
        "- [fact | id:bare] caroline likes the beach",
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
        "- [fact | id:same] caroline painted a sunrise",
        "- [fact | id:said] caroline researched adoption agencies",
    ] {
        assert!(
            got.context.contains(line),
            "{line} missing from {}",
            got.context
        );
    }
}

#[test]
fn workspace_scope_blocks_graph_walk_thread_neighbours_and_entity_card_leaks() {
    let files = vec![
        mem(
            "in-ws",
            "alice manages staging deployments for superaligned",
            "team",
            &[
                ("entityRef", "person:alice".into()),
                ("workspace", "superaligned".into()),
                ("threadId", "shared-thread".into()),
                ("created", "2026-03-02T10:00:00.000Z".into()),
            ],
        ),
        mem(
            "other-ws-graph-and-thread",
            "alice rotates secret keys for orbit billing",
            "team",
            &[
                ("entityRef", "person:alice".into()),
                ("workspace", "orbit".into()),
                ("threadId", "shared-thread".into()),
                ("created", "2026-03-02T10:01:00.000Z".into()),
            ],
        ),
        mem(
            "other-project-entity",
            "orbit dashboard runs on port 9090",
            "team",
            &[("entityRef", "project:orbit".into())],
        ),
        mem(
            "same-ws-card",
            "alice reviews superaligned migrations on monday",
            "team",
            &[
                ("entityRef", "person:alice".into()),
                ("workspace", "superaligned".into()),
            ],
        ),
    ];
    let source = source_of(&files);
    let view = graph_view_for(&source, "team");
    let mut ask = RecallRequest::new("staging deployments orbit", "team")
        .with_limit(10)
        .with_budget(6000, 1500)
        .with_workspace("superaligned");
    ask.trace = true;

    let res = run_full(&source, &ask, Some(&view), Some(&graph_options()), None)
        .unwrap_or_else(|e| panic!("{e}"));
    let got = ids(&res);
    assert!(got.contains(&"in-ws".to_owned()), "{got:?}");
    assert!(
        !got.contains(&"other-ws-graph-and-thread".to_owned()),
        "other workspace memory leaked via graph or thread: {got:?}"
    );
    assert!(
        !got.contains(&"other-project-entity".to_owned()),
        "other project entity leaked via entity_seeds: {got:?}"
    );
    assert!(
        !res.context.contains("secret keys for orbit billing"),
        "other workspace memory leaked into entity card: {}",
        res.context
    );
    assert!(
        res.context.contains("reviews superaligned migrations"),
        "same workspace supporting memory missing: {}",
        res.context
    );
    assert!(res.telemetry.filtered_by_workspace >= 2);
}

#[test]
fn entity_seed_fallback_allows_explicit_entity_lookup_but_blocks_generic_hub_bypass() {
    let mut files = vec![
        mem(
            "coolify-fact",
            "deployment dashboard runs on port 8000",
            "team",
            &[("entityRef", "tool:coolify".into())],
        ),
        mem(
            "git-fact",
            "commit messages follow conventional commits",
            "team",
            &[("entityRef", "tool:git".into())],
        ),
    ];
    for i in 0..205 {
        files.push(mem(
            &format!("hub-{i:03}"),
            &format!("generic workflow note {i}"),
            "team",
            &[("entityRef", "tool:bash".into())],
        ));
    }
    let source = source_of(&files);
    let view = graph_view_for(&source, "team");

    let explicit = run_full(
        &source,
        &RecallRequest::new("Tell me about Coolify", "team")
            .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE)
            .with_budget(6000, 1500),
        Some(&view),
        Some(&graph_options()),
        None,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ids(&explicit), ["coolify-fact"]);

    let off_topic_git = run_full(
        &source,
        &RecallRequest::new(
            "how to rebase git feature branch onto origin main without merge",
            "team",
        )
        .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE)
        .with_budget(6000, 1500),
        Some(&view),
        Some(&graph_options()),
        None,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        off_topic_git.included_memories.is_empty(),
        "low-coverage entity must not bypass threshold: {:?}",
        ids(&off_topic_git)
    );

    let mega_hub_bash = run_full(
        &source,
        &RecallRequest::new("bash", "team")
            .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE)
            .with_budget(6000, 1500),
        Some(&view),
        Some(&graph_options()),
        None,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        mega_hub_bash.included_memories.is_empty(),
        "mega-hub entity (degree > 200) must not bypass threshold"
    );
}

#[test]
fn relations_on_shared_entity_never_leak_cross_workspace_or_retired_relations() {
    let files = vec![
        mem(
            "m-sa",
            "rhighs owns superaligned staging orchestration",
            "team",
            &[
                ("entityRef", "person:rhighs".into()),
                ("workspace", "superaligned".into()),
                (
                    "relations",
                    serde_json::json!([
                        {"type": "owns", "target": "project:superaligned"}
                    ]),
                ),
                (
                    "links",
                    serde_json::json!([
                        {"kind": "supports", "targetId": "m-orbit-link"},
                        {"kind": "supports", "targetId": "m-retired-link"}
                    ]),
                ),
            ],
        ),
        mem(
            "m-orbit-rel",
            "rhighs builds orbit billing tooling",
            "team",
            &[
                ("entityRef", "person:rhighs".into()),
                ("workspace", "orbit".into()),
                (
                    "relations",
                    serde_json::json!([
                        {"type": "owns", "target": "project:orbit"},
                        {"type": "uses", "target": "tool:orbit-cli"}
                    ]),
                ),
            ],
        ),
        mem(
            "m-retired-rel",
            "rhighs operated legacy cron tool",
            "team",
            &[
                ("entityRef", "person:rhighs".into()),
                ("workspace", "superaligned".into()),
                ("status", "retired".into()),
                (
                    "relations",
                    serde_json::json!([
                        {"type": "uses", "target": "tool:legacy-cli"}
                    ]),
                ),
            ],
        ),
        mem(
            "m-global-other-proj",
            "rhighs sketched designkit tokens",
            "team",
            &[
                ("entityRef", "person:rhighs".into()),
                (
                    "relations",
                    serde_json::json!([
                        {"type": "maintains", "target": "project:designkit"}
                    ]),
                ),
            ],
        ),
        mem(
            "m-orbit-link",
            "orbit secret cluster",
            "team",
            &[("workspace", "orbit".into())],
        ),
        mem(
            "m-retired-link",
            "retired superaligned cluster",
            "team",
            &[
                ("workspace", "superaligned".into()),
                ("status", "retired".into()),
            ],
        ),
        mem(
            "m-dead-tool-marker",
            "dead tool retired",
            "team",
            &[
                ("entityRef", "tool:dead-tool".into()),
                (
                    "structuredAttributes",
                    serde_json::json!({"entityStatus": "retired"}),
                ),
            ],
        ),
        mem(
            "m-sa-legacy-usage",
            "rhighs previously used an internal utility",
            "team",
            &[
                ("entityRef", "person:rhighs".into()),
                ("workspace", "superaligned".into()),
                (
                    "relations",
                    serde_json::json!([
                        {"type": "uses", "target": "tool:dead-tool"}
                    ]),
                ),
            ],
        ),
    ];
    let source = source_of(&files);
    let view = graph_view_for(&source, "team");
    let ask = RecallRequest::new("superaligned staging orchestration", "team")
        .with_limit(5)
        .with_budget(6000, 1500)
        .with_workspace("superaligned")
        .with_strict_workspace(true);

    let res = run_full(&source, &ask, Some(&view), Some(&graph_options()), None)
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(ids(&res).contains(&"m-sa".to_owned()), "{:?}", ids(&res));
    let rels = res
        .relations
        .get("m-sa")
        .unwrap_or_else(|| panic!("expected relations for m-sa: {:?}", res.relations));
    assert_eq!(rels.len(), 1, "{rels:?}");
    assert_eq!(rels[0].edge, "owns");
    assert_eq!(rels[0].target, "entity:project:superaligned");
    let all_targets: Vec<&str> = res
        .relations
        .values()
        .flatten()
        .map(|r| r.target.as_str())
        .collect();
    for forbidden_target in [
        "entity:project:orbit",
        "entity:tool:orbit-cli",
        "entity:tool:legacy-cli",
        "entity:project:designkit",
        "m-orbit-link",
        "m-retired-link",
        "entity:tool:dead-tool",
    ] {
        assert!(
            !all_targets.contains(&forbidden_target),
            "forbidden relation target {forbidden_target} leaked into relations: {:?}",
            res.relations
        );
    }
    for forbidden_line in [
        "orbit",
        "orbit-cli",
        "legacy-cli",
        "-> maintains project:designkit",
        "-> uses tool:dead-tool",
        "m-orbit-link",
        "m-retired-link",
        "dead-tool",
    ] {
        assert!(
            !res.context.contains(forbidden_line),
            "forbidden content {forbidden_line} leaked into context:\n{}",
            res.context
        );
    }

    let relaxed = run_full(
        &source,
        &ask.with_strict_workspace(false).with_include_archived(true),
        Some(&view),
        Some(&graph_options()),
        None,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let relaxed_rels = relaxed
        .relations
        .get("m-sa")
        .unwrap_or_else(|| panic!("expected relaxed relations for m-sa"));
    assert!(
        relaxed_rels
            .iter()
            .any(|r| r.target == "m-orbit-link" || r.target == "m-retired-link"),
        "expected links to appear when strict_workspace=false & include_archived=true: {relaxed_rels:?}"
    );
}

#[test]
fn entity_seed_fallback_surfaces_memories_for_medium_degree_entity() {
    let files: Vec<MemoryFile> = (0..30)
        .map(|i| {
            mem(
                &format!("cool-{i:02}"),
                &format!("deployment cluster note number {i} on port {}", 8000 + i),
                "team",
                &[("entityRef", "tool:coolify".into())],
            )
        })
        .collect();
    let source = source_of(&files);
    let view = graph_view_for(&source, "team");
    let prod_graph = GraphRecallOptions {
        max_hops: 2,
        beam_width: 16,
        min_score: 0.08,
        max_nodes: 200,
        hop_decay: 0.75,
        as_of_ms: JUL_MS,
    };
    let ask = RecallRequest::new("Tell me about Coolify", "team")
        .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE)
        .with_limit(5)
        .with_budget(6000, 1500);
    let res = run_full(&source, &ask, Some(&view), Some(&prod_graph), None)
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        !res.included_memories.is_empty(),
        "degree-30 entity lookup must still surface memories under production min_score=0.08"
    );
}

#[test]
fn stopword_named_entity_still_recalls_via_exact_entity_match() {
    let files = vec![
        mem(
            "will-fact",
            "leads the infrastructure platform engineering team",
            "team",
            &[("entityRef", "person:will".into())],
        ),
        mem(
            "other",
            "billing webhooks use exponential backoff",
            "team",
            &[("entityRef", "service:billing".into())],
        ),
    ];
    let source = source_of(&files);
    let view = graph_view_for(&source, "team");
    let ask = RecallRequest::new("Who is Will?", "team")
        .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE)
        .with_limit(5)
        .with_budget(6000, 1500);
    let res = run_full(&source, &ask, Some(&view), Some(&graph_options()), None)
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ids(&res), ["will-fact"]);
}

#[test]
fn a_linked_memory_below_the_floor_is_not_rescued_by_the_walk_and_is_reported_once() {
    let files = vec![
        mem(
            "m-strong",
            "postgres connection pooler pgbouncer transaction mode port 6432",
            "team",
            &[(
                "links",
                serde_json::json!([{"kind": "supports", "targetId": "m-rescued"}]),
            )],
        ),
        mem(
            "m-rescued",
            "mentions pooler once among unrelated paragraphs about snacks travel hotels flights budgets schedules",
            "team",
            &[],
        ),
        mem(
            "off-1",
            "kubernetes ingress controller tls certificate rotation",
            "team",
            &[],
        ),
        mem(
            "off-2",
            "frontend design tokens typography color scale",
            "team",
            &[],
        ),
        mem(
            "off-3",
            "billing invoice webhook retry backoff policy",
            "team",
            &[],
        ),
        mem(
            "off-4",
            "redis session cache eviction metrics dashboard",
            "team",
            &[],
        ),
    ];
    let source = source_of(&files);
    let view = graph_view_for(&source, "team");
    let mut ask = RecallRequest::new(
        "postgres connection pooler pgbouncer transaction mode",
        "team",
    )
    .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE)
    .with_limit(5)
    .with_budget(6000, 1500);
    ask.trace = true;

    let res = run_full(&source, &ask, Some(&view), Some(&graph_options()), None)
        .unwrap_or_else(|e| panic!("{e}"));
    let included = ids(&res);
    assert!(included.contains(&"m-strong".to_owned()), "{included:?}");
    assert!(!included.contains(&"m-rescued".to_owned()), "{included:?}");
    let trace = res.trace.unwrap_or_else(|| panic!("expected trace"));
    for id in &included {
        assert!(
            !trace.dropped.iter().any(|d| d.id == *id),
            "included memory {id} also appeared in trace.dropped: {:?}",
            trace.dropped
        );
    }
    assert_eq!(
        trace
            .dropped
            .iter()
            .filter(|d| d.id == "m-rescued" && d.reason == "below_relevance_threshold")
            .count(),
        1,
        "{:?}",
        trace.dropped
    );
}

#[test]
fn first_person_principal_anchoring_resolves_cofounders_without_naming_them_and_isolates_groups() {
    let files = vec![
        mem(
            "m-alice",
            "Alice leads product and strategy.",
            "team",
            &[
                ("entityRef", "person:alice".into()),
                ("workspace", "openclaw:dm:main".into()),
                (
                    "relations",
                    serde_json::json!([{"type": "cofounder_of", "target": "company:acme"}]),
                ),
            ],
        ),
        mem(
            "m-bob",
            "Bob leads backend infrastructure and systems architecture.",
            "team",
            &[
                ("entityRef", "person:bob".into()),
                ("workspace", "openclaw:dm:main".into()),
                (
                    "relations",
                    serde_json::json!([{"type": "cofounder_of", "target": "company:acme"}]),
                ),
            ],
        ),
        mem(
            "m-carol",
            "Carol runs design systems and growth experiments.",
            "team",
            &[
                ("entityRef", "person:carol".into()),
                ("workspace", "openclaw:dm:main".into()),
                (
                    "relations",
                    serde_json::json!([{"type": "cofounder_of", "target": "company:acme"}]),
                ),
            ],
        ),
        mem(
            "m-former",
            "Dan stepped down in February and no longer works on Acme.",
            "team",
            &[
                ("entityRef", "person:dan".into()),
                ("workspace", "openclaw:dm:main".into()),
                ("invalid_at", "2026-03-01T00:00:00.000Z".into()),
                (
                    "relations",
                    serde_json::json!([{"type": "cofounder_of", "target": "company:acme"}]),
                ),
            ],
        ),
        mem(
            "m-acme",
            "Acme builds local-first memory tools for engineering teams.",
            "team",
            &[
                ("entityRef", "company:acme".into()),
                ("workspace", "openclaw:dm:main".into()),
            ],
        ),
        mem(
            "m-stranger",
            "Eve is an unrelated founder at Globex Corp.",
            "team",
            &[
                ("entityRef", "person:eve".into()),
                ("workspace", "openclaw:dm:main".into()),
                (
                    "relations",
                    serde_json::json!([{"type": "cofounder_of", "target": "company:globex"}]),
                ),
            ],
        ),
    ];
    let source = source_of(&files);
    let view = graph_view_for(&source, "team");

    let ask = RecallRequest::new("who are my co-founders", "team")
        .with_workspace("openclaw:dm:main")
        .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE)
        .with_principal("person:alice")
        .with_limit(6)
        .with_budget(6000, 1500);
    let got = run_full(&source, &ask, Some(&view), Some(&graph_options()), None)
        .unwrap_or_else(|e| panic!("{e}"));
    let included = ids(&got);
    assert!(
        included.contains(&"m-bob".to_owned()),
        "expected co-founder Bob: {included:?}"
    );
    assert!(
        included.contains(&"m-carol".to_owned()),
        "expected co-founder Carol: {included:?}"
    );
    assert!(
        !included.contains(&"m-former".to_owned()),
        "retired co-founder must not surface: {included:?}"
    );
    assert!(
        !included.contains(&"m-stranger".to_owned()),
        "unrelated founder must not surface: {included:?}"
    );

    let company_ask = RecallRequest::new("what is my company working on", "team")
        .with_workspace("openclaw:dm:main")
        .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE)
        .with_principal("alice")
        .with_limit(6)
        .with_budget(6000, 1500);
    let company_got = run_full(
        &source,
        &company_ask,
        Some(&view),
        Some(&graph_options()),
        None,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        ids(&company_got).contains(&"m-acme".to_owned()),
        "expected Acme from bare principal 'alice': {:?}",
        ids(&company_got)
    );

    let no_principal = RecallRequest::new("who are my co-founders", "team")
        .with_workspace("openclaw:dm:main")
        .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE)
        .with_limit(6)
        .with_budget(6000, 1500);
    let without = run_full(
        &source,
        &no_principal,
        Some(&view),
        Some(&graph_options()),
        None,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        without.included_memories.is_empty(),
        "without principal configured, first-person seeding must not fire: {:?}",
        ids(&without)
    );

    let group_ask = RecallRequest::new("who are my co-founders", "team")
        .with_workspace("openclaw:group:whatsapp:999")
        .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE)
        .with_principal("person:alice")
        .with_limit(6)
        .with_budget(6000, 1500);
    let group_got = run_full(
        &source,
        &group_ask,
        Some(&view),
        Some(&graph_options()),
        None,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        group_got.included_memories.is_empty(),
        "DM memories must never leak into group scope via principal anchoring: {:?}",
        ids(&group_got)
    );
}

#[test]
fn unrelated_first_person_query_returns_zero_memories_under_default_min_relevance() {
    let files = vec![
        mem(
            "m-alice",
            "Alice prefers black coffee and lives in Berlin.",
            "team",
            &[
                ("entityRef", "person:alice".into()),
                ("workspace", "openclaw:dm:main".into()),
            ],
        ),
        mem(
            "m-global",
            "Alice keeps notes in markdown.",
            "team",
            &[("entityRef", "person:alice".into())],
        ),
    ];
    let source = source_of(&files);
    let view = graph_view_for(&source, "team");

    let csv_ask = RecallRequest::new("How do I sort a CSV in bash?", "team")
        .with_workspace("openclaw:dm:main")
        .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE)
        .with_principal("person:alice")
        .with_limit(6)
        .with_budget(6000, 1500);
    let csv_got = run_full(&source, &csv_ask, Some(&view), Some(&graph_options()), None)
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        csv_got.included_memories.is_empty(),
        "unrelated first-person prompt must return 0 memories: {:?}",
        ids(&csv_got)
    );

    let unmatched_role_ask = RecallRequest::new("who are my co-founders", "team")
        .with_workspace("openclaw:dm:main")
        .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE)
        .with_principal("person:alice")
        .with_limit(6)
        .with_budget(6000, 1500);
    let unmatched_role_got = run_full(
        &source,
        &unmatched_role_ask,
        Some(&view),
        Some(&graph_options()),
        None,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        unmatched_role_got.included_memories.is_empty(),
        "unmatched role query must not dump principal memories: {:?}",
        ids(&unmatched_role_got)
    );
}

#[test]
fn principal_cofounders_survive_raw_seed_hub_damping_affiliation_bridge_and_candidate_filtering() {
    let mut files = vec![
        mem(
            "m-alice-works",
            "Alice is an engineer on the platform team.",
            "team",
            &[
                ("entityRef", "person:alice".into()),
                ("workspace", "openclaw:dm:main".into()),
                (
                    "relations",
                    serde_json::json!([{"type": "works_at", "target": "company:acme"}]),
                ),
            ],
        ),
        mem(
            "m-bob",
            "Bob leads backend infrastructure.",
            "team",
            &[
                ("entityRef", "person:bob".into()),
                ("workspace", "openclaw:dm:main".into()),
                (
                    "relations",
                    serde_json::json!([{"type": "cofounder_of", "target": "company:acme"}]),
                ),
            ],
        ),
        mem(
            "m-mallory-cand",
            "Mallory is rumored to be co-founder.",
            "team",
            &[
                ("entityRef", "person:mallory".into()),
                ("workspace", "openclaw:dm:main".into()),
                ("status", "candidate".into()),
                (
                    "relations",
                    serde_json::json!([{"type": "cofounder_of", "target": "company:acme"}]),
                ),
            ],
        ),
        mem(
            "m-mallory-bio",
            "Mallory manages compliance.",
            "team",
            &[
                ("entityRef", "person:mallory".into()),
                ("workspace", "openclaw:dm:main".into()),
            ],
        ),
        mem(
            "m-agenda",
            "Co-founders agenda weekly sync notes.",
            "team",
            &[
                ("workspace", "openclaw:dm:main".into()),
                ("importance", serde_json::json!({"score": 0.9})),
            ],
        ),
    ];
    for idx in 0..13 {
        files.push(mem(
            &format!("m-bob-extra-{idx:02}"),
            &format!("Bob wrote design note {idx}."),
            "team",
            &[
                ("entityRef", "person:bob".into()),
                ("workspace", "openclaw:dm:main".into()),
            ],
        ));
    }
    for idx in 0..16 {
        files.push(mem(
            &format!("m-acme-noise-{idx:02}"),
            &format!("Acme quarterly operational metric {idx}."),
            "team",
            &[
                ("entityRef", "company:acme".into()),
                ("workspace", "openclaw:dm:main".into()),
            ],
        ));
    }

    let aliases =
        crate::core::entity_alias::build_alias_table(&[crate::core::entity_alias::AliasEntry {
            from: "person:ali".to_owned(),
            to: "person:alice".to_owned(),
            verdict: crate::core::entity_alias::Verdict::Same,
            at: MAR.to_owned(),
            reason: None,
        }]);
    let source = source_of(&files);
    let view = crate::core::graph::store::build_view(
        &crate::core::graph::store::live_corpus(&source, "team"),
        Some(&aliases),
        &crate::memory::FIXTURE,
    );

    let prod_graph = GraphRecallOptions {
        max_hops: 2,
        beam_width: 16,
        min_score: 0.08,
        max_nodes: 200,
        hop_decay: 0.75,
        as_of_ms: JUL_MS,
    };

    for principal in ["Entity:person:Alice", "person:ali"] {
        let ask = RecallRequest::new("who are my co-founders", "team")
            .with_workspace("openclaw:dm:main")
            .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE)
            .with_principal(principal)
            .with_limit(6)
            .with_budget(6000, 1500);
        let got = run_full(
            &source,
            &ask,
            Some(&view),
            Some(&prod_graph),
            Some(&aliases),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let included = ids(&got);
        assert!(
            included.contains(&"m-bob".to_owned()),
            "principal={principal}: expected co-founder Bob even with raw_seed & bridge company & hub damping: {included:?}"
        );
        assert!(
            !included.contains(&"m-mallory-cand".to_owned()),
            "principal={principal}: candidate edge must be excluded: {included:?}"
        );
        assert!(
            !included.contains(&"m-mallory-bio".to_owned()),
            "principal={principal}: candidate role edge must not surface Mallory's active bio: {included:?}"
        );
    }
}

#[test]
fn relations_and_openclaw_group_scoping_exclude_candidate_and_untagged_leaks() {
    let files = vec![
        mem(
            "m-active",
            "Alice leads platform architecture.",
            "team",
            &[
                ("entityRef", "person:alice".into()),
                (
                    "links",
                    serde_json::json!([{"kind": "supports", "targetId": "m-cand"}]),
                ),
            ],
        ),
        mem(
            "m-cand",
            "Alice plans major reorganization.",
            "team",
            &[
                ("entityRef", "person:alice".into()),
                ("status", "candidate".into()),
                (
                    "relations",
                    serde_json::json!([{"type": "plans", "target": "topic:layoffs"}]),
                ),
            ],
        ),
        mem(
            "m-group",
            "Alice prefers dark mode in the group project.",
            "team",
            &[
                ("entityRef", "person:alice".into()),
                ("workspace", "openclaw:group:whatsapp:999".into()),
            ],
        ),
        mem(
            "m-untagged",
            "Alice global preference for espresso.",
            "team",
            &[
                ("category", "preference".into()),
                ("entityRef", "person:alice".into()),
            ],
        ),
    ];
    let source = source_of(&files);
    let view = graph_view_for(&source, "team");

    let ask = RecallRequest::new("platform architecture", "team")
        .with_limit(5)
        .with_budget(6000, 1500);
    let with_ctx = run_full(&source, &ask, Some(&view), Some(&graph_options()), None)
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(ids(&with_ctx).contains(&"m-active".to_owned()));
    assert!(!ids(&with_ctx).contains(&"m-cand".to_owned()));
    let all_targets: Vec<&str> = with_ctx
        .relations
        .values()
        .flatten()
        .map(|r| r.target.as_str())
        .collect();
    assert!(
        !all_targets.contains(&"m-cand") && !all_targets.contains(&"entity:topic:layoffs"),
        "candidate relation leaked: {:?}",
        with_ctx.relations
    );
    assert!(!with_ctx.context.contains("topic:layoffs"));

    let scope_index =
        crate::core::rank::ScopeIndex::from_corpus(&source, "team", Some(&view), None);
    let mut search = crate::core::search::local::LocalSearchBackend::new(&source);
    let ranking = crate::core::rank::rank(
        crate::core::rank::RankDeps {
            source: &source,
            search: &mut search,
            now_ms: JUL_MS,
            graph: Some(&view),
            aliases: None,
            scope_index: Some(&scope_index),
        },
        &crate::core::rank::RankRequest {
            prompt: ask.prompt.clone(),
            namespace: ask.namespace.clone(),
            as_of_ms: ask.as_of_ms,
            width: 10,
            depth: 5,
            include_derived: false,
            include_archived: false,
            filter_candidates: true,
            suppress_contradictions: false,
            workspace: None,
            strict_workspace: true,
            min_relevance: 0.0,
            principal: None,
            saved_turns: crate::core::rank::SavedTurns::Keep,
            graph: Some(graph_options()),
            weights: crate::memory::recall::weights(0.7, None),
        },
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let no_ctx = pack_without_context(
        &PackDeps {
            source: &source,
            graph: Some(&view),
            aliases: None,
            entities: None,
            scope_index: Some(&scope_index),
            vocab: &crate::memory::FIXTURE,
            admit: None,
        },
        &ask,
        ranking,
    );
    let no_ctx_targets: Vec<&str> = no_ctx
        .relations
        .values()
        .flatten()
        .map(|r| r.target.as_str())
        .collect();
    assert!(
        !no_ctx_targets.contains(&"m-cand") && !no_ctx_targets.contains(&"entity:topic:layoffs"),
        "pack_without_context leaked candidate relation: {:?}",
        no_ctx.relations
    );

    let group_ask = RecallRequest::new("Alice preference espresso", "team")
        .with_workspace("openclaw:group:whatsapp:999")
        .with_strict_workspace(true)
        .with_limit(5)
        .with_budget(6000, 1500);
    let group_got = run_full(
        &source,
        &group_ask,
        Some(&view),
        Some(&graph_options()),
        None,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        !ids(&group_got).contains(&"m-untagged".to_owned()),
        "untagged personal preference leaked into openclaw:group: {:?}",
        ids(&group_got)
    );
}

#[test]
fn the_trace_counts_shared_words_unless_the_prompt_names_a_linked_entity() {
    let source = source_of(&[
        mem(
            "rule",
            "Dana reconciles the ledger",
            "team",
            &[("entityRef", "service:billing".into())],
        ),
        mem("paper", "printers take blue paper", "team", &[]),
        mem("lunch", "lunch is at noon", "team", &[]),
    ]);
    let view = graph_view_for(&source, "team");
    let ask = RecallRequest {
        trace: true,
        ..RecallRequest::new("billing ledger", "team")
            .with_min_relevance(crate::core::rank::DEFAULT_MIN_RELEVANCE)
            .with_budget(6000, 1500)
    };
    for (graph, matched_words) in [(None, Some(1)), (Some(&view), None)] {
        let got = run_full(&source, &ask, graph, Some(&graph_options()), None)
            .unwrap_or_else(|e| panic!("{e}"));
        let trace = got.trace.unwrap_or_else(|| panic!("no trace"));
        assert_eq!(trace.query_words, 2);
        let selected = trace.selected;
        assert_eq!(selected.len(), 1, "{selected:?}");
        assert_eq!(selected[0].id, "rule");
        assert_eq!(selected[0].matched_words, matched_words);
    }
}

use bfm_engine::memory::service::RecallIn;
use bfm_engine::service::service::{
    BatchAddEdgeOp, BatchAddNodeOp, BatchMutation, BatchOpResult, BatchWriteOp, Clock,
    MutationBatchRequest,
};
use bfm_tests::recall_bench::{Bench, open_bench};
use bfm_tests::temp_dir;
use serde_json::{Map, Value, json};

const NOW_MS: f64 = 1_790_000_000_000.0;
const NS: &str = "default";

async fn open(dir: &std::path::Path) -> Bench {
    let iso = bfm_engine::core::temporal::iso_instant(NOW_MS).unwrap_or_default();
    open_bench(dir, NS, "hash", 8, Clock::fixed(&iso, NOW_MS))
        .await
        .unwrap_or_else(|e| panic!("{e}"))
}

fn turn(i: usize, text: &str) -> BatchMutation {
    let props = json!({
        "session": "s1",
        "role": "user",
        "content": text,
        "at": format!("2026-03-02T10:00:0{i}.000Z"),
    });
    let Value::Object(properties) = props else {
        unreachable!()
    };
    BatchMutation::AddNode(BatchAddNodeOp {
        ref_id: Some(format!("t{i}")),
        kind: "turn".to_owned(),
        properties,
        ..Default::default()
    })
}

fn source(from: &str, to: &str) -> BatchMutation {
    BatchMutation::AddEdge(BatchAddEdgeOp {
        kind: "source".to_owned(),
        from: from.to_owned(),
        to: to.to_owned(),
        properties: Map::new(),
        ..Default::default()
    })
}

async fn mutate(bench: &Bench, operations: Vec<BatchMutation>) -> Vec<BatchOpResult> {
    let access = bench.access();
    let graph = bench.graph();
    bench
        .svc
        .mutate_batch(
            Some(access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))),
            None,
            &MutationBatchRequest {
                operations,
                ..Default::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()))
        .results
}

async fn recall(bench: &Bench, prompt: &str, source: Option<bool>) -> String {
    let mut req = RecallIn::new(prompt);
    req.overrides.include_source = source;
    let access = bench.access();
    let graph = bench.graph();
    bfm_engine::memory::service::recall(
        &bench.svc,
        access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
        &req,
    )
    .await
    .unwrap_or_else(|e| panic!("{}", e.message()))
    .result
    .context
}

async fn seed(bench: &Bench) -> String {
    let mut w = BatchWriteOp::new("The zeppelin hangar opens at nine", "fact");
    w.ref_id = Some("m".to_owned());
    let results = mutate(
        bench,
        vec![
            turn(0, "Dana: did the deploy go out?"),
            turn(1, "Raj: yes the zeppelin hangar opens at nine"),
            turn(2, "Dana: great, thanks"),
            turn(3, "Dana: lunch at noon?"),
            BatchMutation::Write(w),
            source("m", "t1"),
        ],
    )
    .await;
    match &results[4] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    }
}

#[tokio::test]
async fn a_recalled_memory_brings_its_source_turn_and_neighbours() {
    let dir = temp_dir("memory-source-turns-");
    let bench = open(dir.path()).await;
    seed(&bench).await;

    let off = recall(&bench, "zeppelin hangar", Some(false)).await;
    assert!(!off.contains("Source turns"), "{off:?}");

    let on = recall(&bench, "zeppelin hangar", None).await;
    let pos = |needle: &str| {
        on.find(needle)
            .unwrap_or_else(|| panic!("{needle:?} is not in {on:?}"))
    };
    let (a, b, c) = (
        pos("- Dana: did the deploy go out?"),
        pos("- Raj: yes the zeppelin hangar opens at nine"),
        pos("- Dana: great, thanks"),
    );
    assert!(a < b && b < c);
    assert!(!on.contains("lunch at noon"), "{on:?}");
    assert!(on.contains("### Monday 2 March 2026"));
}

#[tokio::test]
async fn erasing_a_memory_drops_its_sources_from_recall() {
    let dir = temp_dir("memory-source-erase-");
    let bench = open(dir.path()).await;
    let id = seed(&bench).await;
    assert!(
        recall(&bench, "zeppelin hangar", None)
            .await
            .contains("Source turns")
    );

    let access = bench.access();
    let graph = bench.graph();
    let erased = bench
        .svc
        .erase_node(access.permit(&graph).unwrap_or_else(|e| panic!("{e}")), &id)
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
    assert!(erased);
    let after = recall(&bench, "zeppelin hangar", None).await;
    assert!(!after.contains("Source turns"), "{after:?}");
}

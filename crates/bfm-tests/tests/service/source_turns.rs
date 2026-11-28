#![recursion_limit = "256"]

use bfm_memory::service::RecallIn;
use bfm_service::service::Clock;
use bfm_store::port::StorageLike;
use bfm_tests::recall_bench::{Bench, open_bench};
use bfm_tests::temp_dir;
use bfm_worker::buffer::Role;
use bfm_worker::service::ObserveRequest;
use serde_json::Value;

const NOW_MS: f64 = 1_790_000_000_000.0;
const NS: &str = "team";

async fn open(dir: &std::path::Path) -> Bench {
    let iso = bfm_core::temporal::iso_instant(NOW_MS).unwrap_or_default();
    open_bench(dir, NS, "hash", 8, Clock::fixed(&iso, NOW_MS))
        .await
        .unwrap_or_else(|e| panic!("{e}"))
}

async fn say(bench: &Bench, session: &str, text: &str, at: &str) {
    let req = ObserveRequest {
        session_key: session.to_owned(),
        role: Role::User,
        content: text.to_owned(),
        flush: false,
        agent: None,
        observed_at: Some(at.to_owned()),
        turn_id: None,
        workspace: None,
    };
    let access = bench.access();
    let graph = bench.graph();
    bench
        .svc
        .observe(
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &req,
        )
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
}

async fn recall(bench: &Bench, prompt: &str, source: Option<bool>) -> String {
    let mut req = RecallIn::new(prompt);
    req.overrides.include_source = source;
    let access = bench.access();
    let graph = bench.graph();
    bfm_memory::service::recall(
        &bench.svc,
        access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
        &req,
    )
    .await
    .unwrap_or_else(|e| panic!("{}", e.message()))
    .result
    .context
}

#[tokio::test]
async fn every_observed_turn_is_kept_and_recalled_with_its_neighbours_on_request() {
    let dir = temp_dir("memory-source-turns-");
    let bench = open(dir.path()).await;
    let at = "2026-03-02T10:00:00.000Z";
    say(&bench, "s1", "Dana: did the deploy go out?", at).await;
    say(
        &bench,
        "s1",
        "Raj: yes the zeppelin hangar opens at nine",
        at,
    )
    .await;
    say(&bench, "s1", "Dana: great, thanks", at).await;
    say(&bench, "s1", "Raj: key AKIAIOSFODNN7EXAMPLE leaked", at).await;
    say(&bench, "s1", "Dana: lunch at noon?", at).await;

    let off = recall(&bench, "zeppelin hangar", Some(false)).await;
    assert!(!off.contains("Source turns"));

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
    assert!(on.contains("### Monday 2 March 2026"));
    assert!(!on.contains("AKIA"));

    drop(bench);
    let again = open(dir.path()).await;
    say(&again, "s1", "Raj: the zeppelin hangar moved to ten", at).await;
    let on = recall(&again, "zeppelin hangar", Some(true)).await;
    assert!(on.contains("- Raj: yes the zeppelin hangar opens at nine"));
    assert!(on.contains("- Raj: the zeppelin hangar moved to ten"));
}

async fn turn_id_of(bench: &Bench, needle: &str) -> String {
    bfm_service::sources::read(&bench.data_dir, NS)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .into_iter()
        .find(|t| t.text.contains(needle))
        .unwrap_or_else(|| panic!("no source turn contains {needle:?}"))
        .id
}

async fn cite(bench: &Bench, content: &str, turns: &[&str]) -> String {
    let access = bench.access();
    let graph = bench.graph();
    let id = bench
        .svc
        .write(
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &bfm_service::service::WriteRequest::new(content, "fact"),
        )
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()))
        .id;
    let mut patch = bfm_store::port::MemoryPatch::new();
    patch.set(
        "sourceTurnIds",
        Value::Array(
            turns
                .iter()
                .map(|t| Value::String((*t).to_owned()))
                .collect(),
        ),
    );
    bench
        .storage
        .update_memory(&id, &patch, &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    id
}

async fn forget(bench: &Bench, id: &str) {
    let access = bench.access();
    let graph = bench.graph();
    bench
        .svc
        .forget(
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &Value::String(id.to_owned()),
        )
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
}

async fn say_all(bench: &Bench) {
    let at = "2026-03-02T10:00:00.000Z";
    say(bench, "s1", "Dana: did the deploy go out?", at).await;
    say(
        bench,
        "s1",
        "Raj: yes the zeppelin hangar opens at nine",
        at,
    )
    .await;
    say(bench, "s1", "Dana: lunch at the quokka cafe?", at).await;
}

#[tokio::test]
async fn forgetting_the_only_memory_that_cites_a_turn_removes_the_turn() {
    let dir = temp_dir("memory-source-forget-");
    let bench = open(dir.path()).await;
    say_all(&bench).await;
    let hangar = turn_id_of(&bench, "zeppelin hangar").await;
    let id = cite(&bench, "The zeppelin hangar opens at nine", &[&hangar]).await;
    assert!(
        recall(&bench, "zeppelin hangar", None)
            .await
            .contains("zeppelin hangar opens at nine")
    );

    forget(&bench, &id).await;
    let after = recall(&bench, "zeppelin hangar", None).await;
    assert!(!after.contains("zeppelin hangar"), "{after:?}");
    let kept = recall(&bench, "quokka cafe", None).await;
    assert!(kept.contains("quokka cafe"), "{kept:?}");

    drop(bench);
    let again = open(dir.path()).await;
    let after = recall(&again, "zeppelin hangar", None).await;
    assert!(!after.contains("zeppelin hangar"), "{after:?}");
    let on_disk = bfm_service::sources::read(dir.path(), NS)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(on_disk.iter().all(|t| !t.text.contains("zeppelin")));
}

#[tokio::test]
async fn a_turn_cited_by_two_memories_stays_until_both_are_forgotten() {
    let dir = temp_dir("memory-source-shared-");
    let bench = open(dir.path()).await;
    say_all(&bench).await;
    let hangar = turn_id_of(&bench, "zeppelin hangar").await;
    let a = cite(&bench, "The zeppelin hangar opens at nine", &[&hangar]).await;
    let b = cite(&bench, "Raj confirmed the hangar schedule", &[&hangar]).await;

    forget(&bench, &a).await;
    assert!(
        recall(&bench, "zeppelin hangar", None)
            .await
            .contains("zeppelin hangar opens at nine")
    );
    forget(&bench, &b).await;
    let after = recall(&bench, "zeppelin hangar", None).await;
    assert!(!after.contains("zeppelin hangar"), "{after:?}");
}

#[tokio::test]
async fn purging_a_removed_memory_removes_the_turn_only_it_cited() {
    let dir = temp_dir("memory-source-purge-");
    let bench = open(dir.path()).await;
    say_all(&bench).await;
    let hangar = turn_id_of(&bench, "zeppelin hangar").await;
    let id = cite(&bench, "The zeppelin hangar opens at nine", &[&hangar]).await;
    let mut patch = bfm_store::port::MemoryPatch::new();
    patch.set("status", "forgotten");
    patch.set("forgottenAt", "2025-01-01T00:00:00.000Z");
    patch.set("confirmedAt", "2025-01-02T00:00:00.000Z");
    bench
        .storage
        .update_memory(&id, &patch, &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        recall(&bench, "zeppelin hangar", None)
            .await
            .contains("zeppelin hangar")
    );

    let access = bench.access();
    let graph = bench.graph();
    let erase = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));
    for (expect, want) in [
        (None, "apply needs expect"),
        (Some(2.0), "expect does not match"),
    ] {
        let refused = bench
            .svc
            .purge(
                erase,
                &bfm_service::service::PurgeRequest {
                    window_days: Some(30.0),
                    apply: true,
                    expect,
                },
            )
            .await
            .err()
            .unwrap_or_else(|| panic!("an apply with expect {expect:?} must be refused"));
        assert!(refused.message().starts_with(want), "{}", refused.message());
    }
    assert!(
        bench
            .storage
            .get_memory_by_id(&id, None)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .is_some()
    );
    let report = bench
        .svc
        .purge(
            erase,
            &bfm_service::service::PurgeRequest {
                window_days: Some(30.0),
                apply: true,
                expect: Some(1.0),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
    assert_eq!(report.purged.len(), 1);
    let after = recall(&bench, "zeppelin hangar", None).await;
    assert!(!after.contains("zeppelin hangar"), "{after:?}");
    assert!(
        recall(&bench, "quokka cafe", None)
            .await
            .contains("quokka cafe")
    );
}

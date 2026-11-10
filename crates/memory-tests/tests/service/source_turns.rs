use memory_service::buffer::Role;
use memory_service::service::Clock;
use memory_service::service::{ObserveRequest, RecallIn};
use memory_tests::recall_bench::{Bench, open_bench};
use memory_tests::temp_dir;

const NOW_MS: f64 = 1_790_000_000_000.0;
const NS: &str = "team";

async fn open(dir: &std::path::Path) -> Bench {
    let iso = memory_core::temporal::iso_instant(NOW_MS).unwrap_or_default();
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
    };
    bench
        .svc
        .observe(&bench.access_context(), &req)
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
}

async fn recall(bench: &Bench, prompt: &str, source: Option<bool>) -> String {
    let mut req = RecallIn::new(prompt);
    req.overrides.include_source = source;
    bench
        .svc
        .recall(&bench.access_context(), &req)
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

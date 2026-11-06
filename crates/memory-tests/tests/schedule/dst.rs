//! The janitor clock's DST/cron lane.
//!
//! `fixtures/curation/janitor-clock-cases.json` is recorded from the running
//! Node implementation by `apps/server/scripts/generate-janitor-clock-fixture.mjs`
//! (needs `pnpm install`; the schedule imports the persistence registry). The
//! zone-dependent vectors were recorded in a child process per zone with `TZ`
//! set, because Node's clock reads the process time zone; the Rust port takes
//! the zone as a parameter, so the rows carry the zone they were recorded
//! under and the lane replays each row in exactly that zone.
//!
//! What this lane asserts:
//!
//! - `cronSlot` and `nextCronRuns` over both hemispheres' DST transitions
//!   (spring forward, fall back), a leap day and edge instants at, before and
//!   after a fire minute — second-level offsets included;
//! - `scheduleDue`/`nextScheduledAt`/`localDay` over the same instants;
//! - the pass driver: fires once per local day, catches up on a window missed
//!   while the process was down, honours the cron slot and its marker file,
//!   seeds from the ledger after a restart, and respects
//!   `maintenanceProposalOnly` — the recorded call sequences and marker bytes.
//!
//! The two `cron-parser` extensions `L` and `#` are refused by the workspace's
//! `cron` crate; the lane asserts the refusal is a refusal
//! (no slot, no runs) rather than a misfire, so a Node-written expression this
//! port cannot evaluate never fires silently.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use chrono_tz::Tz;
use memory_core::js_json::JsonValue;
use memory_service::janitor::schedule::{
    JanitorPass, JanitorPassDeps, JanitorRun, local_day, next_scheduled_at, parse_ms, schedule_due,
};
use memory_service::janitor_cron::{cron_slot, next_cron_runs, valid_cron};
use memory_tests::temp_dir;

const FIXTURE: &str = include_str!("../../../../fixtures/curation/janitor-clock-cases.json");

fn fixture() -> JsonValue {
    JsonValue::from_json_str(FIXTURE).unwrap_or_else(|error| panic!("fixture is not JSON: {error}"))
}

fn field<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
    value
        .get(key)
        .unwrap_or_else(|| panic!("fixture has no {key}"))
}

fn array<'a>(value: &'a JsonValue, key: &str) -> &'a [JsonValue] {
    field(value, key)
        .as_array()
        .unwrap_or_else(|| panic!("{key} is not an array"))
}

fn text<'a>(value: &'a JsonValue, key: &str) -> &'a str {
    field(value, key)
        .as_str()
        .unwrap_or_else(|| panic!("{key} is not a string"))
}

fn zone_of(value: &JsonValue) -> Tz {
    text(value, "zone")
        .parse::<Tz>()
        .unwrap_or_else(|error| panic!("bad zone: {error}"))
}

fn ms_of(value: &JsonValue, key: &str) -> f64 {
    parse_ms(text(value, key)).unwrap_or_else(|| panic!("{key} is not an instant"))
}

fn optional_text<'a>(value: &'a JsonValue, key: &str) -> Option<&'a str> {
    value.get(key).and_then(JsonValue::as_str)
}

fn optional_strings(value: &JsonValue, key: &str) -> Vec<String> {
    match value.get(key) {
        Some(JsonValue::Array(items)) => items
            .iter()
            .map(|item| item.as_str().unwrap_or_default().to_owned())
            .collect(),
        _ => Vec::new(),
    }
}

#[test]
fn the_recorded_cron_slots_replay_in_their_zone() {
    let fixture = fixture();
    let mut rows = 0usize;
    let mut in_window = 0usize;
    for case in array(&fixture, "cron") {
        let zone = zone_of(case);
        let expression = text(case, "expression");
        let now_ms = ms_of(case, "nowMs");
        let window = field(case, "windowMinutes")
            .as_f64()
            .unwrap_or_else(|| panic!("windowMinutes is not a number"));
        let expected = optional_text(case, "slot").map(str::to_owned);
        let actual = cron_slot(expression, now_ms, window, zone);
        assert_eq!(
            actual,
            expected,
            "{expression} w{window} @ {now_ms} in {}",
            text(case, "zone")
        );
        rows += 1;
        if expected.is_some() {
            in_window += 1;
        }
    }
    assert!(rows > 5000, "the corpus is the DST spread: {rows}");
    assert!(in_window > 0, "some samples must fire inside the window");
}

#[test]
fn the_recorded_next_runs_replay_in_their_zone() {
    let fixture = fixture();
    let mut rows = 0usize;
    for case in array(&fixture, "cron") {
        let Some(expected) = case.get("next") else {
            continue;
        };
        let zone = zone_of(case);
        let expression = text(case, "expression");
        let now_ms = ms_of(case, "nowMs");
        let actual = next_cron_runs(expression, now_ms, 3, zone);
        let expected: Vec<String> = expected
            .as_array()
            .unwrap_or_default()
            .iter()
            .map(|item| item.as_str().unwrap_or_default().to_owned())
            .collect();
        assert_eq!(
            actual,
            expected,
            "{expression} @ {now_ms} in {}",
            text(case, "zone")
        );
        rows += 1;
    }
    assert!(rows >= 120, "the next-run corpus is the spread: {rows}");
}

#[test]
fn the_refused_cron_extensions_never_fire() {
    // The two `cron-parser` extensions `L` and `#`: validity is refused, and
    // the scheduler must refuse to slot them rather than fire at an invented
    // instant.
    for expression in ["0 3 L * *", "0 3 * * 5#2"] {
        assert!(!valid_cron(expression), "{expression}");
        let zone = chrono_tz::UTC;
        let now = parse_ms("2026-06-15T03:00:00.000Z").unwrap_or_default();
        assert_eq!(cron_slot(expression, now, 1.0, zone), None, "{expression}");
        assert!(
            next_cron_runs(expression, now, 3, zone).is_empty(),
            "{expression}"
        );
    }
}

#[test]
fn the_recorded_due_checks_replay() {
    let fixture = fixture();
    for case in array(&fixture, "scheduleDue") {
        let zone = zone_of(case);
        let schedule = field(case, "schedule");
        let now_ms = ms_of(case, "nowMs");
        let expected = field(case, "due").as_bool().unwrap_or(false);
        assert_eq!(
            schedule_due(schedule, now_ms, zone),
            expected,
            "{} @ {now_ms} in {}",
            text(case, "name"),
            text(case, "zone")
        );
    }
    assert!(array(&fixture, "scheduleDue").len() >= 1000);
}

#[test]
fn the_recorded_next_scheduled_instants_replay() {
    let fixture = fixture();
    for case in array(&fixture, "nextScheduledAt") {
        let zone = zone_of(case);
        let schedule = field(case, "schedule");
        let now_ms = ms_of(case, "nowMs");
        let last_day = optional_text(case, "lastDay");
        let expected = optional_text(case, "next").map(str::to_owned);
        assert_eq!(
            next_scheduled_at(schedule, now_ms, last_day, zone),
            expected,
            "{} @ {now_ms} lastDay={last_day:?} in {}",
            text(case, "name"),
            text(case, "zone")
        );
    }
}

#[test]
fn the_recorded_local_days_replay() {
    let fixture = fixture();
    for case in array(&fixture, "localDay") {
        let zone = zone_of(case);
        let now_ms = ms_of(case, "ms");
        assert_eq!(
            local_day(now_ms, zone).as_deref(),
            Some(text(case, "day")),
            "{} in {}",
            text(case, "ms"),
            text(case, "zone")
        );
    }
}

#[test]
fn the_recorded_next_divergences_are_confined_to_the_fold() {
    // `cron-parser`'s forward walk can skip an occurrence inside the repeated
    // hour; the instant model returns it. Each probe records the oracle's
    // answer and the fold instant it was taken around. The assertions: outside
    // the fold window the two agree exactly, and where they differ the Rust
    // answer is an earlier matching instant inside the fold — never a fire the
    // oracle reported that Rust misses.
    let fixture = fixture();
    let mut divergences = 0usize;
    let mut agreements = 0usize;
    for case in array(&fixture, "nextDivergence") {
        let zone = zone_of(case);
        let expression = text(case, "expression");
        let now_ms = ms_of(case, "nowMs");
        let transition_ms = ms_of(case, "transitionMs");
        let oracle = text(case, "oracleNext");
        let runs = next_cron_runs(expression, now_ms, 3, zone);
        let ours = runs.first().map(String::as_str);
        if ours == Some(oracle) {
            agreements += 1;
            continue;
        }
        divergences += 1;
        let ours = ours.unwrap_or_else(|| panic!("{expression} @ {now_ms}: no run"));
        assert!(
            ours < oracle,
            "{expression} @ {now_ms}: Rust must never skip ahead of the oracle"
        );
        let fold_end = transition_ms + 2.0 * 3_600_000.0;
        assert!(
            now_ms >= transition_ms && now_ms <= fold_end,
            "{expression} @ {now_ms}: a divergence outside the fold window"
        );
        assert!(
            parse_ms(ours).unwrap_or(f64::MAX) > now_ms,
            "{expression} @ {now_ms}: the returned run must be in the future"
        );
    }
    assert!(agreements > 0, "the probes must cover agreeing rows");
    assert!(
        divergences >= 2,
        "the probes must cover the documented divergence rows: {divergences}"
    );
}

/// One recorded run call.
#[derive(Clone, Debug, PartialEq)]
struct RunCall {
    namespace: String,
    apply: bool,
    trigger: String,
}

fn recorded_runs(value: &JsonValue) -> Vec<RunCall> {
    value
        .as_array()
        .unwrap_or_default()
        .iter()
        .map(|run| RunCall {
            namespace: text(run, "namespace").to_owned(),
            apply: field(run, "apply").as_bool().unwrap_or(false),
            trigger: text(run, "trigger").to_owned(),
        })
        .collect()
}

#[tokio::test]
async fn the_recorded_pass_sequences_replay() {
    let fixture = fixture();
    for scenario in array(&fixture, "pass") {
        let name = text(scenario, "name");
        let dir = temp_dir(&format!("memory-janitor-pass-{name}-"));
        let data_dir = dir.path().to_path_buf();
        std::fs::create_dir_all(data_dir.join("state")).unwrap_or_else(|e| panic!("{e}"));
        let lines: Vec<String> = optional_strings(scenario, "ledgerLines");
        if !lines.is_empty() {
            let body = format!("{}\n", lines.join("\n"));
            std::fs::write(data_dir.join("state").join("janitor-ledger.jsonl"), body)
                .unwrap_or_else(|e| panic!("{e}"));
        }

        let proposal_only = field(scenario, "proposalOnly").as_bool().unwrap_or(false);
        let schedule = field(scenario, "schedule").clone();
        let settings = JsonValue::Object(vec![
            ("janitorSchedule".to_owned(), schedule),
            (
                "maintenanceProposalOnly".to_owned(),
                JsonValue::Bool(proposal_only),
            ),
            (
                "defaultNamespace".to_owned(),
                JsonValue::String("main".to_owned()),
            ),
            (
                "namespaces".to_owned(),
                JsonValue::Array(vec![
                    JsonValue::Object(vec![(
                        "name".to_owned(),
                        JsonValue::String("main".to_owned()),
                    )]),
                    JsonValue::Object(vec![(
                        "name".to_owned(),
                        JsonValue::String("team".to_owned()),
                    )]),
                ]),
            ),
        ]);
        let first = array(scenario, "ticks")
            .first()
            .and_then(JsonValue::as_str)
            .and_then(parse_ms)
            .unwrap_or_default();
        let now = Arc::new(Mutex::new(first));
        let runs: Arc<Mutex<Vec<RunCall>>> = Arc::new(Mutex::new(Vec::new()));
        let run_collector = Arc::clone(&runs);
        let deps = JanitorPassDeps {
            busy: Arc::new(|| false),
            data_dir: data_dir.clone(),
            zone: chrono_tz::UTC,
            settings: Arc::new(move || settings.clone()),
            refresh: None,
            run: Arc::new(move |namespace: String, opts: JanitorRun| {
                let collected = Arc::clone(&run_collector);
                Box::pin(async move {
                    if let Ok(mut held) = collected.lock() {
                        held.push(RunCall {
                            namespace,
                            apply: opts.apply,
                            trigger: opts.trigger.to_owned(),
                        });
                    }
                }) as Pin<Box<dyn Future<Output = ()> + Send>>
            }),
            now: {
                let now = Arc::clone(&now);
                Arc::new(move || now.lock().map(|held| *held).unwrap_or_default())
            },
            marker_store_is_filesystem: true,
        };
        let mut pass = JanitorPass::new(&data_dir, chrono_tz::UTC).await;
        for tick in array(scenario, "observed") {
            let at_ms = parse_ms(text(tick, "at")).unwrap_or_default();
            if let Ok(mut held) = now.lock() {
                *held = at_ms;
            }
            let before = runs.lock().map(|held| held.len()).unwrap_or(0);
            pass.tick(&deps).await;
            let after = runs.lock().map(|held| held.clone()).unwrap_or_default();
            let observed = recorded_runs(field(tick, "runs"));
            assert_eq!(
                &after[before..],
                observed.as_slice(),
                "{name} @ {}",
                text(tick, "at")
            );
        }
        let marker = std::fs::read_to_string(data_dir.join("state").join("scheduled-day"))
            .unwrap_or_default();
        assert_eq!(marker, text(scenario, "marker"), "{name}: marker");
    }
    assert!(array(&fixture, "pass").len() >= 6, "the scenario spread");
}

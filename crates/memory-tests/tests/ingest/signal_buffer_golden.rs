//! The signal/buffer golden lane (END-1099 U9; KTD-9).
//!
//! `fixtures/ingest/signal-buffer.json` is recorded from the running Node
//! implementation by `apps/server/scripts/generate-signal-buffer-fixture.mjs`
//! (its modules import nothing, so no `node_modules` is needed to regenerate).
//! This lane replays it through the Rust port:
//!
//! - the built-in and operator word scans, level and matched words in order;
//! - the pattern contract: accepted patterns answer the recorded samples
//!   identically, refused patterns refuse with Node's own message;
//! - the documented subset boundary (`knownUnsupported`): constructs Node
//!   accepts that this port refuses, asserted as refusals rather than ignored;
//! - the keyed turn-buffer sequences with the recorded injected clock: the
//!   below-floor hold, the high-signal trigger, the turn-count and elapsed
//!   triggers, fingerprints and the dedupe suppression after a drain.

use std::sync::{Arc, Mutex};

use memory_core::js_json::JsonValue;
use memory_core::pattern::{Flags, Pattern};
use memory_service::buffer::{AddReason, BufferPolicy, Role, TriggerDecision, Turn, TurnBuffer};
use memory_service::signal::{SignalLevel, SignalWords, scan_signals, signal_pattern_source};

const FIXTURE: &str = include_str!("../../../../fixtures/ingest/signal-buffer.json");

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

fn level_of(value: &JsonValue) -> SignalLevel {
    match text(value, "level") {
        "high" => SignalLevel::High,
        "medium" => SignalLevel::Medium,
        "low" => SignalLevel::Low,
        "none" => SignalLevel::None,
        other => panic!("unknown level {other}"),
    }
}

fn matched_of(value: &JsonValue) -> Vec<String> {
    array(value, "matched")
        .iter()
        .map(|item| item.as_str().unwrap_or_else(|| panic!("word")).to_owned())
        .collect()
}

#[test]
fn the_recorded_scans_replay_with_the_builtin_words() {
    let fixture = fixture();
    assert_eq!(
        SignalWords::from_json(field(&fixture, "defaultWords")),
        SignalWords::builtin(),
        "the built-in lists are the port's own"
    );
    for case in array(&fixture, "scan") {
        let text = text(case, "text");
        let scan = scan_signals(text, &SignalWords::builtin());
        assert_eq!(scan.level, level_of(case), "{text}");
        assert_eq!(scan.matched, matched_of(case), "{text}");
    }
}

#[test]
fn the_recorded_operator_word_scans_replay() {
    let fixture = fixture();
    for case in array(&fixture, "scanWithWords") {
        let text = text(case, "text");
        let words = SignalWords::from_json(field(case, "words"));
        let scan = scan_signals(text, &words);
        assert_eq!(scan.level, level_of(case), "{text}");
        assert_eq!(scan.matched, matched_of(case), "{text}");
    }
}

#[test]
fn the_recorded_patterns_answer_their_samples_identically() {
    let fixture = fixture();
    for case in array(&fixture, "patterns") {
        let source = text(case, "pattern");
        let accepted = field(case, "accepted").as_bool().unwrap_or(false);
        match Pattern::compile(&signal_pattern_source(source), Flags::iu()) {
            Ok(pattern) => {
                assert!(accepted, "{source}: Node refused this pattern");
                for sample in array(case, "samples") {
                    let sample_text = text(sample, "text");
                    let expected = field(sample, "matches").as_bool().unwrap_or(false);
                    assert_eq!(
                        pattern.test(sample_text),
                        expected,
                        "{source} on {sample_text:?}"
                    );
                }
            }
            Err(error) => {
                assert!(!accepted, "{source}: the port must accept this pattern");
                assert_eq!(error.message(), text(case, "message"), "{source}");
            }
        }
    }
}

#[test]
fn the_recorded_unsupported_constructs_are_refused_not_ignored() {
    let fixture = fixture();
    let cases = array(&fixture, "knownUnsupported");
    assert!(!cases.is_empty());
    for case in cases {
        let source = text(case, "pattern");
        // The fixture records the difference: Node accepts these, the port's
        // documented subset refuses them. A store carrying one is refused by
        // the settings write rather than silently unmatched.
        assert!(
            field(case, "nodeAccepts").as_bool().unwrap_or(false),
            "{source}: Node accepts it, which is why it is listed"
        );
        assert!(
            Pattern::compile(source, Flags::iu()).is_err(),
            "{source}: the documented subset refuses it"
        );
    }
}

fn policy_of(value: &JsonValue) -> BufferPolicy {
    BufferPolicy {
        buffer_max_turns: field(value, "bufferMaxTurns")
            .as_f64()
            .unwrap_or_else(|| panic!("bufferMaxTurns")) as u32,
        buffer_max_minutes: field(value, "bufferMaxMinutes")
            .as_f64()
            .unwrap_or_else(|| panic!("bufferMaxMinutes")),
        extraction_min_chars: field(value, "extractionMinChars")
            .as_f64()
            .unwrap_or_else(|| panic!("extractionMinChars")),
        signal_words: None,
    }
}

fn turn_of(value: &JsonValue) -> Turn {
    Turn {
        role: Role::parse(text(value, "role")).unwrap_or_else(|| panic!("role")),
        content: text(value, "content").to_owned(),
        at: text(value, "at").to_owned(),
        token_id: value
            .get("tokenId")
            .and_then(JsonValue::as_str)
            .map(str::to_owned),
    }
}

fn decision_of(value: &JsonValue) -> TriggerDecision {
    match text(value, "decision") {
        "extract_now" => TriggerDecision::ExtractNow,
        "keep_buffering" => TriggerDecision::KeepBuffering,
        other => panic!("unknown decision {other}"),
    }
}

fn reason_of(value: &JsonValue) -> AddReason {
    match text(value, "reason") {
        "below_min_chars" => AddReason::BelowMinChars,
        "held" => AddReason::Held,
        "triggered" => AddReason::Triggered,
        other => panic!("unknown reason {other}"),
    }
}

#[test]
fn the_recorded_buffer_sequences_replay_under_the_injected_clock() {
    let fixture = fixture();
    for vector in array(&fixture, "buffers") {
        let name = text(vector, "name");
        let policy = policy_of(field(vector, "policy"));
        let clock = Arc::new(Mutex::new(0.0_f64));
        let clock_for_buffer = Arc::clone(&clock);
        let mut buffer = TurnBuffer::new(move || match clock_for_buffer.lock() {
            Ok(guard) => *guard,
            Err(error) => panic!("clock lock: {error}"),
        });
        for step in array(vector, "steps") {
            let at = field(step, "clockMs")
                .as_f64()
                .unwrap_or_else(|| panic!("{name}: clockMs"));
            *clock
                .lock()
                .unwrap_or_else(|error| panic!("clock lock: {error}")) = at;
            match text(step, "kind") {
                "add" => {
                    let key = text(step, "key");
                    let observation_id = step
                        .get("observationId")
                        .and_then(JsonValue::as_str)
                        .map(str::to_owned);
                    let result = buffer
                        .add(
                            key,
                            turn_of(field(step, "turn")),
                            &policy,
                            observation_id.as_deref(),
                        )
                        .unwrap_or_else(|error| panic!("{name}: {error}"));
                    let recorded = field(step, "result");
                    assert_eq!(result.decision, decision_of(recorded), "{name}: decision");
                    assert_eq!(result.reason, reason_of(recorded), "{name}: reason");
                    assert_eq!(result.level, level_of(recorded), "{name}: level");
                    assert_eq!(
                        result.buffered,
                        field(recorded, "buffered").as_f64().unwrap_or(0.0) as usize,
                        "{name}: buffered"
                    );
                    assert_eq!(
                        buffer.size(key),
                        field(step, "size").as_f64().unwrap_or(0.0) as usize,
                        "{name}: size"
                    );
                    let ids: Vec<String> = array(step, "observationIds")
                        .iter()
                        .map(|id| id.as_str().unwrap_or_default().to_owned())
                        .collect();
                    assert_eq!(buffer.observation_ids(key), ids.as_slice(), "{name}: ids");
                }
                "take" => {
                    let key = text(step, "key");
                    let turns = buffer.take(key);
                    let recorded_turns: Vec<Turn> =
                        array(step, "turns").iter().map(turn_of).collect();
                    assert_eq!(turns, recorded_turns, "{name}: drained turns");
                    assert_eq!(
                        memory_service::buffer::fingerprint(key, &turns),
                        text(step, "fingerprint"),
                        "{name}: fingerprint"
                    );
                    assert_eq!(
                        buffer.size(key),
                        field(step, "sizeAfter").as_f64().unwrap_or(0.0) as usize,
                        "{name}: size after"
                    );
                    assert_eq!(
                        buffer.should_queue(key, false),
                        field(step, "shouldQueueAfter").as_bool().unwrap_or(false),
                        "{name}: shouldQueue"
                    );
                    assert_eq!(
                        buffer.should_queue(key, true),
                        field(step, "shouldQueueExplicitAfter")
                            .as_bool()
                            .unwrap_or(false),
                        "{name}: shouldQueue explicit"
                    );
                }
                "keys" => {
                    let expected: Vec<String> = array(step, "keys")
                        .iter()
                        .map(|key| key.as_str().unwrap_or_default().to_owned())
                        .collect();
                    assert_eq!(buffer.keys(), expected, "{name}: keys");
                }
                other => panic!("{name}: unknown step {other}"),
            }
        }
    }
}

struct Script {
    events: std::collections::VecDeque<memory_service::agent::Event>,
    prompts: Arc<Mutex<Vec<String>>>,
}

impl memory_service::agent::Session for Script {
    fn send<'a>(
        &'a mut self,
        prompt: String,
    ) -> memory_service::llm::TransportFuture<'a, Result<(), memory_service::llm::LlmError>> {
        self.prompts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(prompt);

        Box::pin(async { Ok(()) })
    }

    fn next<'a>(
        &'a mut self,
    ) -> memory_service::llm::TransportFuture<
        'a,
        Result<memory_service::agent::Event, memory_service::llm::LlmError>,
    > {
        let ev = self
            .events
            .pop_front()
            .unwrap_or(memory_service::agent::Event::Done);

        Box::pin(async move { Ok(ev) })
    }

    fn reply<'a>(
        &'a mut self,
        _id: &'a str,
        _res: memory_service::agent::ToolReply,
    ) -> memory_service::llm::TransportFuture<'a, Result<(), memory_service::llm::LlmError>> {
        Box::pin(async { Ok(()) })
    }

    fn interrupt<'a>(&'a mut self) -> memory_service::llm::TransportFuture<'a, ()> {
        Box::pin(async {})
    }
}

fn open_script(
    events: Vec<memory_service::agent::Event>,
    prompts: Arc<Mutex<Vec<String>>>,
) -> memory_service::llm::TransportFuture<
    'static,
    Result<Box<dyn memory_service::agent::Session>, memory_service::llm::LlmError>,
> {
    Box::pin(async move {
        Ok(Box::new(Script {
            events: events.into(),
            prompts,
        }) as Box<dyn memory_service::agent::Session>)
    })
}

struct NoFacts;

impl memory_service::llm::Transport for NoFacts {
    fn complete<'a>(
        &'a self,
        _request: memory_service::llm::TransportRequest,
    ) -> memory_service::llm::TransportFuture<
        'a,
        Result<memory_service::llm::CompletionResult, memory_service::llm::LlmError>,
    > {
        Box::pin(async {
            Ok(memory_service::llm::CompletionResult {
                content: "{\"facts\":[],\"corrections\":[]}".to_owned(),
                usage: None,
            })
        })
    }

    fn session<'a>(
        &'a self,
        _request: memory_service::llm::SessionRequest,
    ) -> memory_service::llm::TransportFuture<
        'a,
        Result<Box<dyn memory_service::agent::Session>, memory_service::llm::LlmError>,
    > {
        open_script(Vec::new(), Arc::default())
    }
}

const AT_MS: f64 = 1_772_323_200_000.0;
const MAX_MS: f64 = 15.0 * 60_000.0;

type Svc = memory_service::service::MemoryService<memory_store::filesystem::FsStorage>;

async fn idle_service(
    dir: &std::path::Path,
) -> (
    Svc,
    Arc<Mutex<Vec<memory_service::ingest_queue::JournalEntry>>>,
) {
    service_with(dir, Arc::new(NoFacts)).await
}

async fn service_with(
    dir: &std::path::Path,
    transport: Arc<dyn memory_service::llm::Transport>,
) -> (
    Svc,
    Arc<Mutex<Vec<memory_service::ingest_queue::JournalEntry>>>,
) {
    use memory_store::port::{StorageFactory as _, StorageLike as _};
    let raw = JsonValue::from_json_str(&format!(
        r#"{{"data_dir":"{}","embedding_api_key":"sk-test","namespaces":[{{"name":"alpha"}}],"buffer_max_minutes":15}}"#,
        dir.display()
    ))
    .unwrap_or_else(|e| panic!("{e}"));
    let cfg = memory_service::config::parse_config(
        &raw,
        &memory_service::env_compat::Env::new(),
        "/nonexistent-home",
    )
    .unwrap_or_else(|e| panic!("{e:?}"));
    let storage = Arc::new(memory_store::filesystem::FS_STORAGE_FACTORY.create(dir));
    storage
        .ensure_directories()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let client = memory_service::llm::create_llm_client(memory_service::llm::LlmOptions {
        transport,
        max_in_flight: 4,
        max_queue: 16,
        models: Box::new(|| ("stub-fast".to_owned(), "stub-deep".to_owned())),
    });
    let journal = Arc::new(Mutex::new(Vec::new()));
    let held = journal.clone();
    let mut deps = memory_service::service::ServiceDeps::new(cfg, storage, Arc::new(client));
    deps.clock = memory_service::service::Clock::fixed("2026-03-01T00:00:00.000Z", AT_MS);
    deps.journal = Some(Arc::new(move |entry| {
        let held = held.clone();
        Box::pin(async move {
            held.lock().unwrap_or_else(|e| e.into_inner()).push(entry);
            Ok(())
        })
    }));
    let svc = memory_service::service::MemoryService::open(deps)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    (svc, journal)
}

fn idle_turn(content: &str, role: Role, flush: bool) -> memory_service::service::ObserveRequest {
    memory_service::service::ObserveRequest {
        workspace: None,
        session_key: "s1".to_owned(),
        role,
        content: content.to_owned(),
        flush,
        agent: None,
        observed_at: None,
        turn_id: None,
    }
}

fn extractions(journal: &Mutex<Vec<memory_service::ingest_queue::JournalEntry>>) -> usize {
    journal
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|e| e.stage == "extraction")
        .count()
}

async fn hold_two_turns(svc: &Svc, who: &memory_core::access::AccessContext<'_>) {
    for (content, role) in [
        ("the release is planned for some day", Role::User),
        ("noted, it is planned for some day", Role::Assistant),
    ] {
        svc.observe(who, &idle_turn(content, role, false))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
}

fn idle_agent() -> memory_core::access::AccessContext<'static> {
    static NAMESPACES: std::sync::LazyLock<Vec<String>> =
        std::sync::LazyLock::new(|| vec!["alpha".to_owned()]);
    memory_core::access::AccessContext {
        token_id: "tok-a",
        read_namespaces: &NAMESPACES,
        write_namespace: "alpha",
        capabilities: memory_core::access::Capabilities::default(),
    }
}

fn on_worker(fut: impl std::future::Future<Output = ()> + Send + 'static) {
    let rt = memory_server::boot::runtime().unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(rt.spawn(fut))
        .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()));
}

#[test]
fn a_quiet_buffer_is_extracted_once_after_buffer_max_minutes() {
    on_worker(async {
        let dir = memory_tests::temp_dir("memory-idle-flush-");
        let (svc, journal) = idle_service(dir.path()).await;
        let who = idle_agent();
        hold_two_turns(&svc, &who).await;
        assert_eq!(extractions(&journal), 0);
        assert_eq!(svc.flush_idle(AT_MS + MAX_MS - 1000.0).await, 0);
        assert_eq!(extractions(&journal), 0);
        assert_eq!(svc.flush_idle(AT_MS + MAX_MS).await, 1);
        assert_eq!(extractions(&journal), 1);
        assert_eq!(svc.flush_idle(AT_MS + MAX_MS + 60_000.0).await, 0);
        assert_eq!(extractions(&journal), 1);
    });
}

#[test]
fn a_buffer_flushed_by_session_ended_is_not_extracted_again() {
    on_worker(async {
        let dir = memory_tests::temp_dir("memory-idle-flush-");
        let (svc, journal) = idle_service(dir.path()).await;
        let who = idle_agent();
        hold_two_turns(&svc, &who).await;
        svc.observe(&who, &idle_turn("", Role::User, true))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(extractions(&journal), 1);
        assert_eq!(svc.flush_idle(AT_MS + MAX_MS).await, 0);
        assert_eq!(extractions(&journal), 1);
    });
}

#[derive(Default)]
struct OneDatedFact {
    prompts: Arc<Mutex<Vec<String>>>,
}

impl memory_service::llm::Transport for OneDatedFact {
    fn complete<'a>(
        &'a self,
        _request: memory_service::llm::TransportRequest,
    ) -> memory_service::llm::TransportFuture<
        'a,
        Result<memory_service::llm::CompletionResult, memory_service::llm::LlmError>,
    > {
        Box::pin(async {
            Ok(memory_service::llm::CompletionResult {
                content: r#"{"facts":[],"corrections":[]}"#.to_owned(),
                usage: None,
            })
        })
    }

    fn session<'a>(
        &'a self,
        _request: memory_service::llm::SessionRequest,
    ) -> memory_service::llm::TransportFuture<
        'a,
        Result<Box<dyn memory_service::agent::Session>, memory_service::llm::LlmError>,
    > {
        let args = r#"{"text":"Caroline went to the LGBTQ support group on 7 May 2023","kind":"moment","quote":"I went to the LGBTQ support group yesterday","valid_at":"the day before"}"#;

        open_script(
            vec![
                memory_service::agent::Event::ToolCall {
                    id: "c1".to_owned(),
                    name: "add_note".to_owned(),
                    args: JsonValue::from_json_str(args).unwrap_or(JsonValue::Null),
                },
                memory_service::agent::Event::Done,
            ],
            Arc::clone(&self.prompts),
        )
    }
}

#[test]
fn a_backfilled_turn_keeps_the_instant_it_was_said() {
    on_worker(async {
        use memory_store::port::{StorageFactory as _, StorageLike as _};
        let dir = memory_tests::temp_dir("memory-observed-at-");
        let llm = Arc::new(OneDatedFact::default());
        let (svc, _) = service_with(dir.path(), llm.clone()).await;
        let who = idle_agent();
        let said = "2023-05-08T13:56:00.000Z";
        let turn = memory_service::service::ObserveRequest {
            observed_at: Some(said.to_owned()),
            turn_id: None,
            ..idle_turn(
                "I went to the LGBTQ support group yesterday",
                Role::User,
                true,
            )
        };
        assert_eq!(
            svc.observe(&who, &turn)
                .await
                .unwrap_or_else(|e| panic!("{e}")),
            1
        );
        let prompts = llm
            .prompts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert!(
            prompts[0].starts_with("[2023-05-08 13:56 UTC] USER: I went to the LGBTQ"),
            "{}",
            prompts[0]
        );
        let stored = memory_store::filesystem::FS_STORAGE_FACTORY
            .create(dir.path())
            .read_all_memories(Some("alpha"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(stored.len(), 1);
        let fm = &stored[0].frontmatter;
        assert_eq!(fm.get("observedAt").and_then(JsonValue::as_str), Some(said));
        assert_eq!(fm.valid_at(), None);
        let source = fm
            .get("sources")
            .and_then(JsonValue::as_array)
            .and_then(|s| s.first())
            .and_then(|s| s.get("observedAt"))
            .and_then(JsonValue::as_str);
        assert_eq!(source, Some(said));
    });
}

struct NoteAndAlias;

impl memory_service::llm::Transport for NoteAndAlias {
    fn complete<'a>(
        &'a self,
        _request: memory_service::llm::TransportRequest,
    ) -> memory_service::llm::TransportFuture<
        'a,
        Result<memory_service::llm::CompletionResult, memory_service::llm::LlmError>,
    > {
        Box::pin(async {
            Err(memory_service::llm::LlmError::message(
                "completions are not used",
            ))
        })
    }

    fn session<'a>(
        &'a self,
        _request: memory_service::llm::SessionRequest,
    ) -> memory_service::llm::TransportFuture<
        'a,
        Result<Box<dyn memory_service::agent::Session>, memory_service::llm::LlmError>,
    > {
        let call = |id: &str, name: &str, args: &str| memory_service::agent::Event::ToolCall {
            id: id.to_owned(),
            name: name.to_owned(),
            args: JsonValue::from_json_str(args).unwrap_or(JsonValue::Null),
        };

        open_script(
            vec![
                call(
                    "c1",
                    "add_note",
                    r#"{"text":"Billing refunds fail when the auth token expires mid-request","kind":"fact","about":"project:billing"}"#,
                ),
                call(
                    "c2",
                    "alias",
                    r#"{"name":"the billing app","entity":"project:billing"}"#,
                ),
                memory_service::agent::Event::Done,
            ],
            Arc::default(),
        )
    }
}

#[test]
fn a_tool_run_stores_its_note_and_commits_its_aliases() {
    on_worker(async {
        use memory_store::port::{StorageFactory as _, StorageLike as _};
        let dir = memory_tests::temp_dir("memory-tool-run-");
        let (svc, _) = service_with(dir.path(), Arc::new(NoteAndAlias)).await;
        let who = idle_agent();
        let turn = idle_turn(
            "Billing refunds fail when auth tokens expire",
            Role::User,
            true,
        );

        assert_eq!(
            svc.observe(&who, &turn)
                .await
                .unwrap_or_else(|e| panic!("{e}")),
            1
        );

        let stored = memory_store::filesystem::FS_STORAGE_FACTORY
            .create(dir.path())
            .read_all_memories(Some("alpha"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let log = memory_service::entity_alias::read_alias_log(dir.path(), "alpha")
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(
            stored[0]
                .frontmatter
                .get("entityRef")
                .and_then(JsonValue::as_str),
            Some("project:billing")
        );
        assert_eq!(log.len(), 1);
    });
}

#[test]
fn a_turn_with_an_unparseable_observed_at_is_refused() {
    on_worker(async {
        let dir = memory_tests::temp_dir("memory-observed-at-");
        let (svc, journal) = idle_service(dir.path()).await;
        let turn = memory_service::service::ObserveRequest {
            observed_at: Some("8 May, 2023".to_owned()),
            turn_id: None,
            ..idle_turn("hello there", Role::User, true)
        };
        let err = svc
            .observe(&idle_agent(), &turn)
            .await
            .err()
            .unwrap_or_else(|| panic!("an unparseable observedAt is refused"));
        assert!(err.to_string().contains("observedAt"), "{err}");
        assert_eq!(extractions(&journal), 0);
    });
}

struct CountingSessions {
    opened: Arc<std::sync::atomic::AtomicUsize>,
    fail: bool,
}

impl memory_service::llm::Transport for CountingSessions {
    fn complete<'a>(
        &'a self,
        _request: memory_service::llm::TransportRequest,
    ) -> memory_service::llm::TransportFuture<
        'a,
        Result<memory_service::llm::CompletionResult, memory_service::llm::LlmError>,
    > {
        Box::pin(async {
            Err(memory_service::llm::LlmError::message(
                "completions are not used",
            ))
        })
    }

    fn session<'a>(
        &'a self,
        _request: memory_service::llm::SessionRequest,
    ) -> memory_service::llm::TransportFuture<
        'a,
        Result<Box<dyn memory_service::agent::Session>, memory_service::llm::LlmError>,
    > {
        self.opened
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        if self.fail {
            return Box::pin(async {
                Err(memory_service::llm::LlmError::message("model is down"))
            });
        }

        open_script(Vec::new(), Arc::default())
    }
}

async fn service_on_disk(
    dir: &std::path::Path,
    transport: Arc<dyn memory_service::llm::Transport>,
) -> Svc {
    use memory_store::port::{StorageFactory as _, StorageLike as _};
    let raw = JsonValue::from_json_str(&format!(
        r#"{{"data_dir":"{}","embedding_api_key":"sk-test","namespaces":[{{"name":"alpha"}}],"buffer_max_minutes":15}}"#,
        dir.display()
    ))
    .unwrap_or_else(|e| panic!("{e}"));
    let cfg = memory_service::config::parse_config(
        &raw,
        &memory_service::env_compat::Env::new(),
        "/nonexistent-home",
    )
    .unwrap_or_else(|e| panic!("{e:?}"));
    let storage = Arc::new(memory_store::filesystem::FS_STORAGE_FACTORY.create(dir));
    storage
        .ensure_directories()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let client = memory_service::llm::create_llm_client(memory_service::llm::LlmOptions {
        transport,
        max_in_flight: 4,
        max_queue: 16,
        models: Box::new(|| ("stub-fast".to_owned(), "stub-deep".to_owned())),
    });
    let mut deps = memory_service::service::ServiceDeps::new(cfg, storage, Arc::new(client));
    deps.clock = memory_service::service::Clock::fixed("2026-03-01T00:00:00.000Z", AT_MS);
    memory_service::service::MemoryService::open(deps)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
}

fn opened(counter: &std::sync::atomic::AtomicUsize) -> usize {
    counter.load(std::sync::atomic::Ordering::SeqCst)
}

#[test]
fn a_failing_extractor_is_retried_with_growing_gaps_then_parked() {
    on_worker(async {
        let dir = memory_tests::temp_dir("memory-idle-backoff-");
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let svc = service_on_disk(
            dir.path(),
            Arc::new(CountingSessions {
                opened: count.clone(),
                fail: true,
            }),
        )
        .await;
        let who = idle_agent();
        hold_two_turns(&svc, &who).await;

        let t0 = AT_MS + MAX_MS;
        assert_eq!(svc.flush_idle(t0).await, 0);
        assert_eq!(opened(&count), 1);
        assert_eq!(svc.flush_idle(t0 + 30_000.0).await, 0);
        assert_eq!(opened(&count), 1, "inside the first gap");
        assert_eq!(svc.flush_idle(t0 + 80_000.0).await, 0);
        assert_eq!(opened(&count), 2, "past the first gap");
        assert_eq!(svc.flush_idle(t0 + 80_000.0 + 90_000.0).await, 0);
        assert_eq!(opened(&count), 2, "inside the doubled gap");
        assert_eq!(svc.flush_idle(t0 + 80_000.0 + 150_000.0).await, 0);
        assert_eq!(opened(&count), 3, "past the doubled gap");

        for hour in 1..=12 {
            svc.flush_idle(t0 + f64::from(hour) * 3_600_000.0).await;
        }

        let parked = opened(&count);
        assert_eq!(parked, memory_service::service::MAX_ATTEMPTS as usize);
        svc.flush_idle(t0 + 40.0 * 3_600_000.0).await;
        assert_eq!(opened(&count), parked, "a parked key is not retried");

        svc.observe(
            &who,
            &idle_turn("another turn about the release", Role::User, false),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        svc.flush_idle(t0 + 41.0 * 3_600_000.0).await;
        assert_eq!(opened(&count), parked + 1, "a new observe unparks the key");
    });
}

#[test]
fn a_pending_batch_without_a_writer_is_flushed_after_a_restart() {
    on_worker(async {
        let dir = memory_tests::temp_dir("memory-pending-recovery-");
        let first = service_on_disk(
            dir.path(),
            Arc::new(CountingSessions {
                opened: Arc::default(),
                fail: false,
            }),
        )
        .await;
        hold_two_turns(&first, &idle_agent()).await;
        drop(first);

        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let second = service_on_disk(
            dir.path(),
            Arc::new(CountingSessions {
                opened: count.clone(),
                fail: false,
            }),
        )
        .await;

        assert_eq!(second.flush_idle(AT_MS + MAX_MS).await, 0);
        assert_eq!(opened(&count), 0, "nothing registers the stranded key");

        let found = second.recover_pending(AT_MS + MAX_MS).await;
        assert_eq!((found.registered, found.stale, found.unmatched), (1, 0, 0));
        assert_eq!(second.flush_idle(AT_MS + MAX_MS).await, 1);
        assert_eq!(opened(&count), 1);
        assert_eq!(second.flush_idle(AT_MS + MAX_MS + 60_000.0).await, 0);
        assert_eq!(opened(&count), 1, "the flushed batch is gone");
    });
}

#[test]
fn a_pending_batch_older_than_the_cap_is_left_alone() {
    on_worker(async {
        let dir = memory_tests::temp_dir("memory-pending-stale-");
        let first = service_on_disk(
            dir.path(),
            Arc::new(CountingSessions {
                opened: Arc::default(),
                fail: false,
            }),
        )
        .await;
        hold_two_turns(&first, &idle_agent()).await;
        drop(first);

        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let second = service_on_disk(
            dir.path(),
            Arc::new(CountingSessions {
                opened: count.clone(),
                fail: false,
            }),
        )
        .await;
        let late = AT_MS + memory_service::service::RECOVER_MAX_AGE_MS + 1_000.0;
        let found = second.recover_pending(late).await;

        assert_eq!((found.registered, found.stale), (0, 1));
        assert_eq!(second.flush_idle(late + MAX_MS).await, 0);
        assert_eq!(opened(&count), 0);
    });
}

struct Say<'a> {
    session: &'a str,
    text: &'a str,
    at: Option<&'a str>,
    id: Option<&'a str>,
    flush: bool,
}

fn say<'a>(session: &'a str, text: &'a str) -> Say<'a> {
    Say {
        session,
        text,
        at: None,
        id: None,
        flush: false,
    }
}

async fn send(svc: &Svc, s: &Say<'_>) {
    let turn = memory_service::service::ObserveRequest {
        session_key: s.session.to_owned(),
        observed_at: s.at.map(str::to_owned),
        turn_id: s.id.map(str::to_owned),
        ..idle_turn(s.text, Role::User, s.flush)
    };
    svc.observe(&idle_agent(), &turn)
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
}

async fn stored(dir: &std::path::Path) -> usize {
    memory_service::sources::read(dir, "alpha")
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .len()
}

fn observed(journal: &Mutex<Vec<memory_service::ingest_queue::JournalEntry>>) -> usize {
    journal
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|e| e.stage == "observed")
        .count()
}

const D1: &str = "2026-03-01T10:00:00.000Z";
const D2: &str = "2026-03-02T10:00:00.000Z";

#[test]
fn a_turn_is_kept_once_per_identity() {
    let table: Vec<(&str, Vec<Say<'static>>, usize)> = vec![
        (
            "same turn twice with the same observedAt",
            vec![
                Say {
                    at: Some(D1),
                    ..say("s1", "ok sounds good")
                },
                Say {
                    at: Some(D1),
                    ..say("s1", "ok sounds good")
                },
            ],
            1,
        ),
        (
            "same text at different observedAt",
            vec![
                Say {
                    at: Some(D1),
                    ..say("s1", "ok sounds good")
                },
                Say {
                    at: Some(D2),
                    ..say("s1", "ok sounds good")
                },
            ],
            2,
        ),
        (
            "same text in different sessions",
            vec![
                Say {
                    at: Some(D1),
                    ..say("s1", "ok sounds good")
                },
                Say {
                    at: Some(D1),
                    ..say("s2", "ok sounds good")
                },
            ],
            2,
        ),
        (
            "explicit turnId repeated",
            vec![
                Say {
                    id: Some("t-1"),
                    ..say("s1", "ok sounds good")
                },
                Say {
                    id: Some("t-1"),
                    ..say("s1", "changed text")
                },
            ],
            1,
        ),
        (
            "different turnIds with the same text",
            vec![
                Say {
                    id: Some("t-1"),
                    ..say("s1", "ok sounds good")
                },
                Say {
                    id: Some("t-2"),
                    ..say("s1", "ok sounds good")
                },
            ],
            2,
        ),
    ];
    for (name, turns, want) in table {
        on_worker(async move {
            let dir = memory_tests::temp_dir("memory-turn-identity-");
            let (svc, journal) = idle_service(dir.path()).await;
            for t in &turns {
                send(&svc, t).await;
            }
            assert_eq!(stored(dir.path()).await, want, "{name}");
            assert_eq!(observed(&journal), want, "{name}");
        });
    }
}

#[test]
fn a_session_sent_twice_adds_nothing_the_second_time() {
    on_worker(async {
        let dir = memory_tests::temp_dir("memory-turn-resend-");
        let (svc, journal) = idle_service(dir.path()).await;
        let texts: Vec<String> = (0..30)
            .map(|i| format!("turn number {i} of the talk"))
            .collect();
        let at: Vec<String> = (0..30)
            .map(|i| format!("2026-03-01T10:{i:02}:00.000Z"))
            .collect();
        let pass = async |svc: &Svc| {
            for (i, text) in texts.iter().enumerate() {
                let s = Say {
                    at: Some(&at[i]),
                    flush: i == 29,
                    ..say("s1", text)
                };
                send(svc, &s).await;
            }
        };
        pass(&svc).await;
        assert_eq!(observed(&journal), 30);
        assert_eq!(stored(dir.path()).await, 30);
        let ran = extractions(&journal);
        assert!(ran >= 1);
        pass(&svc).await;
        assert_eq!(observed(&journal), 30);
        assert_eq!(stored(dir.path()).await, 30);
        assert_eq!(extractions(&journal), ran);
    });
}

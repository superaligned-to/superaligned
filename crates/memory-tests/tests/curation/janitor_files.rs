//! The janitor's on-disk files lane.
//!
//! `fixtures/curation/janitor-clock-cases.json` carries the ledger and
//! proposal sections recorded from the running Node implementation by
//! `apps/server/scripts/generate-janitor-clock-fixture.mjs`. This lane asserts:
//!
//! - the ledger: the exact bytes the Rust writer appends for the recorded
//!   entries (the Node reader is what a rollback runs), the
//!   read/limit/namespace slicing, and `findLedgerEntry`;
//! - the proposals: every change builder's action object (ids, targets,
//!   detail strings), `contentHashOf` vectors, and the
//!   `writeProposal`/`readProposal`/`markApplied` file bytes — the format the
//!   Node proposal and apply endpoints read back.

use std::path::Path;

use memory_core::js_json::JsonValue;
use memory_core::types::{MemoryCategory, MemoryFile, MemoryFrontmatter};
use memory_service::janitor::ledger::{
    LedgerEntry, append_ledger_entry, find_ledger_entry, read_ledger,
};
use memory_service::janitor::proposals::{
    ProposedChange, action_id, content_hash_of, contradiction_change, derivation_change,
    duplicate_change, governance_change, mark_applied, merge_change, read_proposal, write_proposal,
};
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

/// Key order is not part of the contract: canonicalize before comparing.
fn canonical(value: &JsonValue) -> JsonValue {
    match value {
        JsonValue::Array(items) => JsonValue::Array(items.iter().map(canonical).collect()),
        JsonValue::Object(entries) => {
            let mut sorted: Vec<(String, JsonValue)> = entries
                .iter()
                .map(|(key, value)| (key.clone(), canonical(value)))
                .collect();
            sorted.sort_by(|left, right| left.0.cmp(&right.0));
            JsonValue::Object(sorted)
        }
        other => other.clone(),
    }
}

fn entry_of(value: &JsonValue) -> LedgerEntry {
    let line = value.to_json_string();
    serde_json::from_str(&line).unwrap_or_else(|error| panic!("{error}"))
}

fn change_of(change: &ProposedChange) -> JsonValue {
    to_json(change)
}

fn to_json<T: serde::Serialize>(value: &T) -> JsonValue {
    let line = serde_json::to_string(value).unwrap_or_else(|error| panic!("{error}"));
    JsonValue::from_json_str(&line).unwrap_or_else(|error| panic!("{error}"))
}

fn memory(id: &str, status: Option<&str>, content: &str) -> MemoryFile {
    let mut frontmatter = MemoryFrontmatter::new(
        id,
        MemoryCategory::Fact,
        "2026-01-01T00:00:00.000Z",
        "2026-01-01T00:00:00.000Z",
        "test",
        "main",
    );
    if let Some(status) = status {
        frontmatter.set("status", JsonValue::String(status.to_owned()));
    }
    MemoryFile {
        locator: format!("/data/main/{id}.md"),
        frontmatter,
        content: content.to_owned(),
    }
}

fn corpus() -> Vec<MemoryFile> {
    vec![
        memory("mem-1", Some("active"), "the port is 4000\n"),
        memory("mem-2", None, "the port is 4000\n\n"),
        memory("mem-3", Some("archived"), "we use redis\n"),
    ]
}

fn recorded_actions(corpus: &[MemoryFile]) -> Vec<ProposedChange> {
    let lookup = |id: &str| -> Option<MemoryFile> {
        corpus
            .iter()
            .find(|file| file.frontmatter.id() == Some(id))
            .cloned()
    };
    let derived_from = vec!["mem-1".to_owned(), "mem-3".to_owned()];
    vec![
        duplicate_change("mem-1", "mem-2", 0.9384, &lookup),
        duplicate_change("mem-1", "missing", 1.0, &lookup),
        contradiction_change("mem-3", "mem-1", &lookup),
        merge_change("project:nevermem", "nevermem", 0.8),
        derivation_change(
            "abcdef0123456789",
            "Nevermem stores memories as markdown",
            &derived_from,
            Some("nevermem"),
            &lookup,
        ),
        derivation_change("ffff", "no entity", &["mem-2".to_owned()], None, &lookup),
        governance_change(
            "mem-2",
            "archived",
            "decayed_unused",
            "90 days, never read",
            &lookup,
        ),
    ]
}

#[tokio::test]
async fn the_recorded_ledger_round_trips_byte_for_byte() {
    let fixture = fixture();
    let recorded = field(&fixture, "ledger");
    let dir = temp_dir("memory-janitor-ledger-");

    // The entries the lane appends are the fixture's parsed `all` rows, in the
    // order the file holds them (oldest first).
    let all = array(recorded, "all");
    let mut ordered: Vec<LedgerEntry> = all.iter().map(entry_of).collect();
    ordered.sort_by(|left, right| left.at.cmp(&right.at));
    for entry in &ordered {
        append_ledger_entry(dir.path(), entry)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
    }
    let bytes = std::fs::read_to_string(dir.path().join("state").join("janitor-ledger.jsonl"))
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(bytes, text(recorded, "bytes"), "the file bytes");

    let read = read_ledger(dir.path(), 50, None)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(read.len(), all.len());
    assert_eq!(
        canonical(&JsonValue::Array(read.iter().map(to_json).collect())),
        canonical(&JsonValue::Array(all.to_vec())),
        "readLedger returns the recorded rows"
    );
    let recent = read_ledger(dir.path(), 2, None)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0].run_id, "gov-ccc", "newest first");
    let team = read_ledger(dir.path(), 50, Some("team"))
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(team.len(), 1);
    assert_eq!(team[0].run_id, "gov-bbb");
    let found = find_ledger_entry(dir.path(), "gov-bbb")
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(found.map(|entry| entry.run_id), Some("gov-bbb".to_owned()));
    let missing = find_ledger_entry(dir.path(), "gov-none")
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert!(missing.is_none());
}

#[tokio::test]
async fn an_unparseable_ledger_line_is_skipped_rather_than_fatal() {
    let dir = temp_dir("memory-janitor-ledger-torn-");
    std::fs::create_dir_all(dir.path().join("state")).unwrap_or_else(|e| panic!("{e}"));
    let body = "not json\n";
    std::fs::write(dir.path().join("state").join("janitor-ledger.jsonl"), body)
        .unwrap_or_else(|e| panic!("{e}"));
    let read = read_ledger(dir.path(), 50, None)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert!(read.is_empty());
}

#[test]
fn the_recorded_action_ids_and_content_hashes_replay() {
    let fixture = fixture();
    let recorded = field(&fixture, "proposals");
    for case in array(recorded, "actionIds") {
        let kind = text(case, "kind");
        let members: Vec<String> = array(case, "memberIds")
            .iter()
            .map(|item| item.as_str().unwrap_or_default().to_owned())
            .collect();
        assert_eq!(action_id(kind, &members), text(case, "id"), "{kind}");
    }
    for case in array(recorded, "contentHashes") {
        assert_eq!(
            content_hash_of(text(case, "content")),
            text(case, "hash"),
            "{}",
            text(case, "content")
        );
    }
}

#[test]
fn every_recorded_action_builder_matches() {
    let fixture = fixture();
    let recorded = field(&fixture, "proposals");
    let actions = recorded_actions(&corpus());
    let expected = array(recorded, "actions");
    assert_eq!(actions.len(), expected.len());
    for (action, expected) in actions.iter().zip(expected) {
        assert_eq!(
            canonical(&change_of(action)),
            canonical(expected),
            "{}: the action object",
            action.id
        );
    }
}

#[tokio::test]
async fn the_recorded_proposal_bytes_round_trip() {
    let fixture = fixture();
    let recorded = field(&fixture, "proposals");
    let dir = temp_dir("memory-janitor-proposal-");
    let actions = recorded_actions(&corpus());
    let proposal = memory_service::janitor::proposals::JanitorProposal {
        run_id: "gov-0123456789abcdef".to_owned(),
        namespace: "main".to_owned(),
        at: "2026-06-15T03:00:00.000Z".to_owned(),
        mode: "apply".to_owned(),
        actions,
        applied: vec![
            text(&array(recorded, "actions")[0], "id").to_owned(),
            text(&array(recorded, "actions")[3], "id").to_owned(),
        ],
    };
    let path = write_proposal(dir.path(), &proposal)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some("gov-0123456789abcdef.json")
    );
    assert!(path.starts_with(dir.path().join("state").join("janitor-proposals")));
    let bytes = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(bytes, text(recorded, "proposalBytes"), "the proposal bytes");

    let read_back = read_proposal(dir.path(), "gov-0123456789abcdef")
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let read_back = read_back.unwrap_or_else(|| panic!("the proposal reads back"));
    let recorded_back = field(recorded, "readBack");
    assert_eq!(
        canonical(&change_of_proposal(&read_back)),
        canonical(recorded_back),
        "readProposal"
    );

    let marked = mark_applied(
        dir.path(),
        "gov-0123456789abcdef",
        &[
            text(&array(recorded, "actions")[1], "id").to_owned(),
            text(&array(recorded, "actions")[3], "id").to_owned(),
        ],
        true,
    )
    .await
    .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        canonical(&change_of_proposal(&marked)),
        canonical(field(recorded, "marked"))
    );
    let bytes = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(bytes, text(recorded, "markedBytes"), "markApplied bytes");

    let unmarked = mark_applied(
        dir.path(),
        "gov-0123456789abcdef",
        &[
            text(&array(recorded, "actions")[0], "id").to_owned(),
            text(&array(recorded, "actions")[4], "id").to_owned(),
            "act-none".to_owned(),
        ],
        false,
    )
    .await
    .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        canonical(&change_of_proposal(&unmarked)),
        canonical(field(recorded, "unmarked"))
    );
    let bytes = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(bytes, text(recorded, "unmarkedBytes"), "unmark bytes");

    // A missing proposal refuses with the Node message.
    let missing = mark_applied(dir.path(), "gov-none", &[], true).await;
    assert_eq!(
        missing.err(),
        Some("no such janitor proposal: gov-none".to_owned())
    );
    let absent = read_proposal(dir.path(), "gov-none")
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert!(absent.is_none());
    assert!(Path::new("/").exists());
}

fn change_of_proposal(proposal: &memory_service::janitor::proposals::JanitorProposal) -> JsonValue {
    let line = serde_json::to_string(proposal).unwrap_or_else(|error| panic!("{error}"));
    JsonValue::from_json_str(&line).unwrap_or_else(|error| panic!("{error}"))
}

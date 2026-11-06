//! The correction apply/undo golden lane, part of `tests/curation/*`.
//!
//! `fixtures/curation/memory-ops-cases.json`'s `corrections` section is
//! recorded from the running Node implementation by
//! `apps/server/scripts/generate-memory-ops-fixture.mjs`. Every scenario is a
//! seeded store, a table-driven search stub and an ordered list of steps
//! (`apply`, `detected`, `undo`, `patch`, `remove`). The lane replays each
//! step and compares its outcome or refusal text, then the alarms raised, the
//! audit lines, the bytes of the corrections ledger and the memories after.

#![recursion_limit = "256"]

#[path = "memory_ops_common.rs"]
mod common;

use std::path::Path;
use std::sync::{Arc, Mutex};

use common::{
    array, canonical, entries_of, field, file_bytes, fixture, flag, num, ok, open_store, opt_text,
    put_file, seed_all, snapshot_namespaces, text, to_json,
};
use memory_core::correction::{CorrectionOutcome, DetectedCorrection, Polarity};
use memory_core::js_json::JsonValue;
use memory_core::search::port::{SearchBackend, SearchHit, SearchOk, SearchOutcome, SearchQuery};
use memory_core::types::{MemoryCategory, MemoryFile, MemoryFrontmatter, MemoryWrite};
use memory_service::correction::{ApplyRequest, CorrectionDeps, apply_correction};
use memory_service::correction_apply::{
    CorrectionApplyDeps, CorrectionSuccessorFact, CorrectionUndoDeps, CorrectionUndoOutcome,
    CorrectionUndoRequest, DetectedBatchCorrection, UndoAudit, UndoError,
    apply_detected_correction, undo_correction,
};
use memory_service::correction_ledger::{CorrectionSnapshot, read_corrections};
use memory_service::extraction::ExtractedCorrection;
use memory_service::llm::TransportFuture;
use memory_service::telegram::Alarm;
use memory_store::port::{MemoryPatch, StorageLike, StoreError};

const T0: &str = "2026-01-01T00:00:00.000Z";

struct TableSearch {
    table: Vec<(String, JsonValue)>,
}

fn hits_of(val: Option<&JsonValue>) -> Vec<SearchHit> {
    val.and_then(JsonValue::as_array)
        .unwrap_or(&[])
        .iter()
        .map(|hit| SearchHit {
            id: text(hit, "id").to_owned(),
            score: num(hit, "score"),
        })
        .collect()
}

impl SearchBackend for TableSearch {
    fn search(&mut self, query: &SearchQuery) -> SearchOutcome {
        let entry = self
            .table
            .iter()
            .find(|(hint, _)| *hint == query.text)
            .map(|(_, val)| val);
        let Some(entry) = entry else {
            return SearchOutcome::Ok(SearchOk {
                lexical: Vec::new(),
                vector: Vec::new(),
                degraded: false,
                degraded_reason: None,
            });
        };
        if let Some(error) = opt_text(entry, "error") {
            return SearchOutcome::Err {
                error: error.to_owned(),
            };
        }
        SearchOutcome::Ok(SearchOk {
            lexical: hits_of(entry.get("lexical")),
            vector: hits_of(entry.get("vector")),
            degraded: false,
            degraded_reason: None,
        })
    }

    fn reindex(&mut self, _namespace: &str) -> usize {
        0
    }
}

fn detected_of(val: &JsonValue) -> DetectedCorrection {
    DetectedCorrection {
        target_hint: text(val, "targetHint").to_owned(),
        polarity: if text(val, "polarity") == "retract" {
            Polarity::Retract
        } else {
            Polarity::Update
        },
        confidence: num(val, "confidence"),
        trigger: text(val, "trigger").to_owned(),
    }
}

fn emitted_of(val: Option<&JsonValue>) -> Option<ExtractedCorrection> {
    val.map(|val| ExtractedCorrection {
        target_hint: text(val, "targetHint").to_owned(),
        corrected_assertion: text(val, "correctedAssertion").to_owned(),
        polarity: text(val, "polarity").to_owned(),
    })
}

fn strings_of(val: Option<&JsonValue>) -> Option<Vec<String>> {
    val.and_then(JsonValue::as_array).map(|items| {
        items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect()
    })
}

fn outcome_json(out: &CorrectionOutcome) -> JsonValue {
    match out {
        CorrectionOutcome::Applied {
            superseded_id,
            reason,
        } => JsonValue::Object(vec![
            ("applied".to_owned(), JsonValue::Bool(true)),
            ("supersededId".to_owned(), superseded_id.as_str().into()),
            ("reason".to_owned(), reason.as_str().into()),
        ]),
        CorrectionOutcome::Refused { reason, candidates } => JsonValue::Object(vec![
            ("applied".to_owned(), JsonValue::Bool(false)),
            ("reason".to_owned(), reason.as_str().into()),
            (
                "candidates".to_owned(),
                JsonValue::Number(*candidates as f64),
            ),
        ]),
    }
}

fn snapshot_json(snap: &CorrectionSnapshot) -> JsonValue {
    to_json(snap)
}

fn undo_json(out: &CorrectionUndoOutcome) -> JsonValue {
    let mut entries: Vec<(String, JsonValue)> = vec![
        ("undone".to_owned(), JsonValue::Bool(out.undone)),
        ("noop".to_owned(), JsonValue::Bool(out.noop)),
    ];
    let mut push = |key: &str, val: &Option<String>| {
        if let Some(val) = val {
            entries.push((key.to_owned(), val.as_str().into()));
        }
    };
    push("reason", &out.reason);
    push("namespace", &out.namespace);
    push("supersededId", &out.superseded_id);
    push("successorId", &out.successor_id);
    if let Some(restored) = &out.restored {
        entries.push(("restored".to_owned(), snapshot_json(restored)));
    }
    if out.ledger_dropped {
        entries.push(("ledgerDropped".to_owned(), JsonValue::Bool(true)));
    }
    JsonValue::Object(entries)
}

fn error_json(name: &str, code: Option<&str>, message: String) -> JsonValue {
    JsonValue::Object(vec![
        (
            "code".to_owned(),
            code.map_or(JsonValue::Null, JsonValue::from),
        ),
        ("message".to_owned(), JsonValue::String(message)),
        ("name".to_owned(), name.into()),
    ])
}

fn undo_error_json(err: &UndoError) -> JsonValue {
    match err {
        UndoError::NotFound(_) => error_json("undo", Some("not_found"), err.to_string()),
        UndoError::Conflict(_) => error_json("undo", Some("conflict"), err.to_string()),
        UndoError::Store(_) | UndoError::Audit(_) => error_json("other", None, err.to_string()),
    }
}

fn store_error_json(err: &StoreError) -> JsonValue {
    error_json("other", None, err.to_string())
}

fn persist_fn<'a, S: StorageLike>(
    storage: &'a S,
    mode: String,
    successor_id: String,
    closes: String,
) -> impl Fn(CorrectionSuccessorFact) -> TransportFuture<'a, Result<Option<MemoryFile>, StoreError>>
+ Send
+ Sync
+ 'a {
    move |fact: CorrectionSuccessorFact| {
        let (mode, successor_id, closes) = (mode.clone(), successor_id.clone(), closes.clone());
        let fut: TransportFuture<'a, Result<Option<MemoryFile>, StoreError>> =
            Box::pin(async move {
                if mode == "none" {
                    return Ok(None);
                }
                let mut fm = MemoryFrontmatter::new(
                    successor_id.clone(),
                    MemoryCategory::Fact,
                    T0,
                    T0,
                    "fixture",
                    "main",
                );
                fm.set("category", fact.category.as_str().to_owned());
                if let Some(entity) = fact.entity_ref {
                    fm.set("entityRef", entity);
                }
                if let Some(attrs) = fact.structured_attributes {
                    fm.set("structuredAttributes", attrs);
                }
                fm.set(
                    "sources",
                    JsonValue::Array(vec![JsonValue::Object(vec![
                        ("sessionKey".to_owned(), "sess-1".into()),
                        ("observedAt".to_owned(), T0.into()),
                        ("quote".to_owned(), "q".into()),
                    ])]),
                );
                storage
                    .write_memory(MemoryWrite {
                        frontmatter: fm,
                        content: fact.content,
                    })
                    .await?;
                if mode == "write-direct" {
                    let mut patch = MemoryPatch::new();
                    patch.set("status", "superseded");
                    patch.set("supersededBy", successor_id.clone());
                    patch.set("supersededAt", "2026-06-15T12:00:00.000Z");
                    patch.set("invalid_at", "2026-06-15T12:00:00.000Z");
                    patch.set("supersessionCause", "direct");
                    patch.set("updated", T0);
                    storage.update_memory(&closes, &patch, &[]).await?;
                }
                storage.get_memory_by_id(&successor_id, None).await
            });
        fut
    }
}

fn lines_json(body: &JsonValue) -> JsonValue {
    JsonValue::Array(
        body.as_str()
            .unwrap_or_default()
            .split('\n')
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                canonical(
                    &JsonValue::from_json_str(line.trim()).unwrap_or_else(|err| panic!("{err}")),
                )
            })
            .collect(),
    )
}

fn alarm_fn<'a>(
    sink: Arc<Mutex<Vec<Alarm>>>,
) -> impl Fn(Alarm) -> TransportFuture<'a, ()> + Send + Sync + 'a {
    move |alarm: Alarm| {
        let sink = Arc::clone(&sink);
        let fut: TransportFuture<'a, ()> = Box::pin(async move {
            if let Ok(mut held) = sink.lock() {
                held.push(alarm);
            }
        });
        fut
    }
}

fn audit_fn<'a>(
    sink: Arc<Mutex<Vec<UndoAudit>>>,
    fails: bool,
) -> impl Fn(UndoAudit) -> TransportFuture<'a, Result<(), String>> + Send + Sync + 'a {
    move |entry: UndoAudit| {
        let sink = Arc::clone(&sink);
        let fut: TransportFuture<'a, Result<(), String>> = Box::pin(async move {
            if fails {
                return Err("audit disk full".to_owned());
            }
            if let Ok(mut held) = sink.lock() {
                held.push(entry);
            }
            Ok(())
        });
        fut
    }
}

async fn replay(sc: &JsonValue) {
    let name = text(sc, "name");
    let now = text(sc, "now").to_owned();
    let (dir, storage) = open_store("memory-correction-").await;
    seed_all(&storage, array(sc, "seeds")).await;
    let ledger_rel = text(sc, "ledgerRel");
    if let Some(bytes) = opt_text(sc, "ledgerSeedBytes") {
        put_file(dir.path(), ledger_rel, bytes);
    }
    let mut search = TableSearch {
        table: field(sc, "search")
            .as_object()
            .unwrap_or(&[])
            .iter()
            .map(|(hint, val)| (hint.clone(), val.clone()))
            .collect(),
    };
    let floor = num(sc, "floor");
    let clock = {
        let now = now.clone();
        move || now.clone()
    };
    let alarms: Arc<Mutex<Vec<Alarm>>> = Arc::new(Mutex::new(Vec::new()));
    let alarm_sink = alarm_fn(Arc::clone(&alarms));
    let audits: Arc<Mutex<Vec<UndoAudit>>> = Arc::new(Mutex::new(Vec::new()));

    for step in array(sc, "steps") {
        let op = text(step, "op");
        let label = format!("{name}/{op}");
        let mut got: Vec<(String, JsonValue)> = Vec::new();
        match op {
            "apply" => {
                let mut req = ApplyRequest::new(
                    opt_text(step, "namespace").unwrap_or("main"),
                    detected_of(field(step, "detected")),
                );
                req.emitted = emitted_of(step.get("emitted"));
                if let Some(id) = opt_text(step, "replacementId") {
                    req.replacement = ok(storage.get_memory_by_id(id, None).await, "replacement");
                }
                req.token_id = opt_text(step, "tokenId").map(str::to_owned);
                req.session_key = opt_text(step, "sessionKey").map(str::to_owned);
                req.exclude_ids = strings_of(step.get("excludeIds")).unwrap_or_default();
                req.allowed_session_keys = strings_of(step.get("allowedSessionKeys"));
                req.require_successor = flag(step, "requireSuccessor");
                let mut deps = CorrectionDeps {
                    storage: &storage,
                    search: &mut search,
                    data_dir: dir.path(),
                    confidence_floor: floor,
                    now: &clock,
                };
                match apply_correction(&mut deps, &req).await {
                    Ok(out) => got.push(("outcome".to_owned(), outcome_json(&out))),
                    Err(err) => got.push(("error".to_owned(), store_error_json(&err))),
                }
            }
            "detected" => {
                let mut written: Vec<MemoryFile> = Vec::new();
                for id in strings_of(step.get("writtenIds")).unwrap_or_default() {
                    if let Some(file) = ok(storage.get_memory_by_id(&id, None).await, "written") {
                        written.push(file);
                    }
                }
                let persist = persist_fn(
                    &storage,
                    opt_text(step, "persist").unwrap_or("none").to_owned(),
                    opt_text(step, "successorId").unwrap_or_default().to_owned(),
                    opt_text(step, "closes").unwrap_or_default().to_owned(),
                );
                let mut deps = CorrectionApplyDeps {
                    data_dir: dir.path(),
                    storage: &storage,
                    search: &mut search,
                    now: &clock,
                    confidence_floor: floor,
                    persist_successor: &persist,
                    alarm: Some(&alarm_sink),
                };
                let input = DetectedBatchCorrection {
                    namespace: opt_text(step, "namespace").unwrap_or("main").to_owned(),
                    session_key: opt_text(step, "sessionKey").unwrap_or("sess-1").to_owned(),
                    token_id: opt_text(step, "tokenId").unwrap_or("google:abc").to_owned(),
                    detected: detected_of(field(step, "detected")),
                    emitted: emitted_of(step.get("emitted")),
                    written,
                };
                match apply_detected_correction(&mut deps, &input).await {
                    Ok(res) => {
                        got.push(("outcome".to_owned(), res.outcome.as_str().into()));
                        got.push((
                            "successorId".to_owned(),
                            res.successor
                                .and_then(|file| file.frontmatter.id().map(str::to_owned))
                                .map_or(JsonValue::Null, JsonValue::from),
                        ));
                    }
                    Err(err) => got.push(("error".to_owned(), store_error_json(&err))),
                }
            }
            "undo" => {
                let records = ok(read_corrections(dir.path()).await, "read_corrections");
                let id = match step.get("nth").and_then(JsonValue::as_f64) {
                    Some(nth) => {
                        let kind = opt_text(step, "kind").unwrap_or("applied");
                        records
                            .iter()
                            .filter(|rec| rec.kind == kind)
                            .nth(nth as usize)
                            .map(|rec| rec.id.clone())
                            .unwrap_or_else(|| "undefined".to_owned())
                    }
                    None => text(step, "id").to_owned(),
                };
                got.push(("resolvedId".to_owned(), id.as_str().into()));
                let fails = flag(step, "auditFails");
                let audit = audit_fn(Arc::clone(&audits), fails);
                let deps = CorrectionUndoDeps {
                    data_dir: dir.path(),
                    storage: &storage,
                    now: &clock,
                    audit: Some(&audit),
                };
                let req = CorrectionUndoRequest {
                    id,
                    actor: opt_text(step, "actor").map(str::to_owned),
                };
                match undo_correction(&deps, &req).await {
                    Ok(out) => got.push(("outcome".to_owned(), undo_json(&out))),
                    Err(err) => got.push(("error".to_owned(), undo_error_json(&err))),
                }
            }
            "patch" => {
                let mut patch = MemoryPatch::new();
                for (key, val) in entries_of(field(step, "patch")) {
                    patch.set(key, val);
                }
                ok(
                    storage.update_memory(text(step, "id"), &patch, &[]).await,
                    "patch",
                );
            }
            "remove" => {
                let file = ok(
                    storage.get_memory_by_id(text(step, "id"), None).await,
                    "get",
                )
                .unwrap_or_else(|| panic!("{label}: nothing to remove"));
                ok(
                    storage.remove_memory_file(Path::new(&file.locator)).await,
                    "remove",
                );
            }
            other => panic!("{label}: unknown op {other}"),
        }
        for (key, val) in &got {
            assert_eq!(
                canonical(val),
                canonical(step.get(key).unwrap_or(&JsonValue::Null)),
                "{label}: {key}"
            );
        }
        for key in ["outcome", "error", "successorId", "resolvedId"] {
            let recorded = step.get(key).is_some();
            let ours = got.iter().any(|(held, _)| held == key);
            assert_eq!(ours, recorded, "{label}: {key} present");
        }
    }

    let alarms_json = alarms.lock().map_or(Vec::new(), |held| {
        held.iter().map(to_json).collect::<Vec<JsonValue>>()
    });
    assert_eq!(
        canonical(&JsonValue::Array(alarms_json)),
        canonical(field(sc, "alarms")),
        "{name}: alarms"
    );
    let audits_json: Vec<JsonValue> = audits.lock().map_or(Vec::new(), |held| {
        held.iter()
            .map(|entry| {
                JsonValue::Object(vec![
                    ("id".to_owned(), entry.id.as_str().into()),
                    ("namespace".to_owned(), entry.namespace.as_str().into()),
                    (
                        "supersededId".to_owned(),
                        entry.superseded_id.as_str().into(),
                    ),
                    ("successorId".to_owned(), entry.successor_id.as_str().into()),
                    ("restored".to_owned(), snapshot_json(&entry.restored)),
                ])
            })
            .collect()
    });
    assert_eq!(
        canonical(&JsonValue::Array(audits_json)),
        canonical(field(sc, "audits")),
        "{name}: audits"
    );
    assert_eq!(
        lines_json(&file_bytes(dir.path(), ledger_rel)),
        lines_json(field(sc, "ledger")),
        "{name}: ledger lines"
    );
    assert_eq!(
        snapshot_namespaces(&storage, &["main"]).await,
        canonical(field(sc, "memories")),
        "{name}: memories"
    );
}

#[tokio::test]
async fn the_recorded_correction_scenarios_replay() {
    let fixture = fixture();
    let scenarios = array(field(&fixture, "corrections"), "scenarios");
    assert!(scenarios.len() >= 10);
    for sc in scenarios {
        replay(sc).await;
    }
}

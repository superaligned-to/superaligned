use std::collections::BTreeSet;
use std::path::Path;

use memory_core::correction::{DetectedCorrection, Polarity};
use memory_core::js_json::JsonValue;
use memory_core::supersession::supersession_key;
use memory_core::supersession::supersession_patch;
use memory_core::temporal::{is_current, parse_instant};
use memory_core::types::{MemoryFile, MemoryFrontmatter, SupersessionCause};
use memory_store::port::{MemoryPatch, StorageLike, StoreError};

use crate::correction::{
    ApplyRequest, CorrectionDeps, CorrectionMatch, NowFn, SearchRef, apply_correction,
    correction_snapshot, match_correction_candidates, patch_of, refuse_correction,
};
use crate::correction_ledger::{
    CorrectionEvent, CorrectionRecord, CorrectionSnapshot, correction_id, read_corrections,
    with_corrections_lock, write_correction,
};
use crate::extraction::ExtractedCorrection;
use crate::llm::TransportFuture;
use crate::telegram::{Alarm, correction_burst_alarm};

pub const CORRECTION_BURST_LIMIT: usize = 10;
pub const CORRECTION_BURST_WINDOW_MS: f64 = 3_600_000.0;

#[derive(Clone, Debug, PartialEq)]
pub struct CorrectionSuccessorFact {
    pub content: String,
    pub category: String,
    pub entity_ref: Option<String>,
    pub structured_attributes: Option<JsonValue>,
}

pub type PersistSuccessor<'a, 'f> = &'a (
        dyn Fn(
    CorrectionSuccessorFact,
) -> TransportFuture<'f, Result<Option<MemoryFile>, StoreError>>
            + Send
            + Sync
            + 'f
    );
pub type AlarmFn<'a, 'f> = &'a (dyn Fn(Alarm) -> TransportFuture<'f, ()> + Send + Sync + 'f);

pub struct CorrectionApplyDeps<'a, 'f, S: StorageLike> {
    pub data_dir: &'a Path,
    pub storage: &'a S,
    pub search: SearchRef<'a>,
    pub now: NowFn<'a>,
    pub confidence_floor: f64,
    pub persist_successor: PersistSuccessor<'a, 'f>,
    pub alarm: Option<AlarmFn<'a, 'f>>,
}

#[derive(Clone, Debug)]
pub struct DetectedBatchCorrection {
    pub namespace: String,
    pub session_key: String,
    pub token_id: String,
    pub detected: DetectedCorrection,
    pub emitted: Option<ExtractedCorrection>,
    pub written: Vec<MemoryFile>,
}

impl DetectedBatchCorrection {
    fn hint(&self) -> &str {
        match &self.emitted {
            Some(emitted) => &emitted.target_hint,
            None => &self.detected.target_hint,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CorrectionApplyOutcome {
    Applied,
    Relabelled,
    Skipped,
    Unresolved,
    Burst,
}

impl CorrectionApplyOutcome {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            CorrectionApplyOutcome::Applied => "applied",
            CorrectionApplyOutcome::Relabelled => "relabelled",
            CorrectionApplyOutcome::Skipped => "skipped",
            CorrectionApplyOutcome::Unresolved => "unresolved",
            CorrectionApplyOutcome::Burst => "burst",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CorrectionApplyResult {
    pub outcome: CorrectionApplyOutcome,
    pub successor: Option<MemoryFile>,
    pub target: Option<MemoryFile>,
}

fn result_of(outcome: CorrectionApplyOutcome) -> CorrectionApplyResult {
    CorrectionApplyResult {
        outcome,
        successor: None,
        target: None,
    }
}

struct DirectRelabel {
    target: MemoryFile,
    successor: MemoryFile,
    key: String,
}

enum Relabel {
    Relabelled,
    Replay,
    Burst(usize),
}

fn count_applied_in(records: &[CorrectionRecord], namespace: &str, at: &str) -> usize {
    let now_ms = parse_instant(at).unwrap_or(f64::NAN);
    let since = now_ms - CORRECTION_BURST_WINDOW_MS;
    records
        .iter()
        .filter(|rec| rec.namespace == namespace && rec.kind == "applied")
        .filter(|rec| parse_instant(&rec.at).is_some_and(|seen| seen >= since && seen <= now_ms))
        .count()
}

async fn raise_burst_alarm(
    alarm: Option<AlarmFn<'_, '_>>,
    now: NowFn<'_>,
    namespace: &str,
    applied: usize,
) {
    if let Some(alarm) = alarm {
        alarm(correction_burst_alarm(
            &now(),
            Some(namespace),
            applied as f64,
            CORRECTION_BURST_WINDOW_MS / 3_600_000.0,
        ))
        .await;
    }
}

const STOPWORDS: [&str; 19] = [
    "about", "after", "again", "against", "before", "being", "between", "could", "should", "these",
    "those", "through", "under", "until", "where", "which", "while", "would", "your",
];

fn tokens_of(text: &str) -> BTreeSet<String> {
    text.to_lowercase()
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()))
        .filter(|tok| tok.chars().count() >= 4 && !STOPWORDS.contains(tok))
        .map(str::to_owned)
        .collect()
}

fn names_target(hint: &str, content: &str) -> bool {
    let stored = tokens_of(content);
    tokens_of(hint).iter().any(|tok| stored.contains(tok))
}

fn sessions_of(file: &MemoryFile) -> Vec<&str> {
    file.frontmatter
        .get("sources")
        .and_then(JsonValue::as_array)
        .map(|sources| {
            sources
                .iter()
                .filter_map(|src| src.get("sessionKey").and_then(JsonValue::as_str))
                .collect()
        })
        .unwrap_or_default()
}

async fn find_direct_relabel<S: StorageLike>(
    storage: &S,
    input: &DetectedBatchCorrection,
    now_ms: f64,
) -> Result<Option<DirectRelabel>, StoreError> {
    if input.written.is_empty() {
        return Ok(None);
    }
    let corpus = storage.read_all_memories(Some(&input.namespace)).await?;
    let mut found: Vec<DirectRelabel> = Vec::new();
    for successor in &input.written {
        let Some(key) = supersession_key(&successor.frontmatter, None) else {
            continue;
        };
        for target in &corpus {
            let fm = &target.frontmatter;
            if fm.id() == successor.frontmatter.id() {
                continue;
            }
            if is_current(fm, now_ms) {
                continue;
            }
            if fm.get("supersededBy").and_then(JsonValue::as_str) != successor.frontmatter.id() {
                continue;
            }
            if fm.get("supersessionCause").and_then(JsonValue::as_str) != Some("direct") {
                continue;
            }
            if supersession_key(fm, None).as_deref() != Some(key.as_str()) {
                continue;
            }
            found.push(DirectRelabel {
                target: target.clone(),
                successor: successor.clone(),
                key: key.clone(),
            });
        }
    }
    if found.len() != 1 {
        return Ok(None);
    }
    let Some(direct) = found.pop() else {
        return Ok(None);
    };
    if !sessions_of(&direct.target).contains(&input.session_key.as_str()) {
        return Ok(None);
    }
    if !names_target(input.hint(), &direct.target.content) {
        return Ok(None);
    }
    Ok(Some(direct))
}

async fn direct_closure<S: StorageLike>(
    storage: &S,
    target_id: &str,
    successor: &MemoryFile,
) -> Result<Option<DirectRelabel>, StoreError> {
    let Some(target) = storage.get_memory_by_id(target_id, None).await? else {
        return Ok(None);
    };
    let fm = &target.frontmatter;
    if fm.get("supersededBy").and_then(JsonValue::as_str) != successor.frontmatter.id() {
        return Ok(None);
    }
    if fm.get("supersessionCause").and_then(JsonValue::as_str) != Some("direct") {
        return Ok(None);
    }
    let Some(key) = supersession_key(&successor.frontmatter, None) else {
        return Ok(None);
    };
    if supersession_key(fm, None).as_deref() != Some(key.as_str()) {
        return Ok(None);
    }
    Ok(Some(DirectRelabel {
        target,
        successor: successor.clone(),
        key,
    }))
}

async fn relabel_direct<S: StorageLike>(
    storage: &S,
    data_dir: &Path,
    now: NowFn<'_>,
    input: &DetectedBatchCorrection,
    direct: &DirectRelabel,
) -> Result<Relabel, StoreError> {
    let at = now();
    let target_id = direct
        .target
        .frontmatter
        .id()
        .unwrap_or_default()
        .to_owned();
    let event = CorrectionEvent {
        at: at.clone(),
        namespace: input.namespace.clone(),
        kind: "applied".to_owned(),
        trigger: input.detected.trigger.clone(),
        polarity: Some("update".to_owned()),
        confidence: Some(input.detected.confidence),
        target_hint: Some(input.hint().to_owned()),
        superseded_id: Some(target_id.clone()),
        successor_id: direct.successor.frontmatter.id().map(str::to_owned),
        target_key: Some(direct.key.clone()),
        previous_status: Some(
            direct
                .target
                .frontmatter
                .get("status")
                .and_then(JsonValue::as_str)
                .unwrap_or("active")
                .to_owned(),
        ),
        previous: correction_snapshot(&direct.target.frontmatter),
        token_id: Some(input.token_id.clone()),
        session_key: Some(input.session_key.clone()),
        proposal: input
            .emitted
            .as_ref()
            .filter(|emitted| !emitted.corrected_assertion.is_empty())
            .map(|emitted| emitted.corrected_assertion.clone()),
        ..CorrectionEvent::default()
    };
    let event_id = correction_id(&event);
    let namespace = input.namespace.as_str();
    let mut patch = MemoryPatch::new();
    patch.set("supersessionCause", "correction");
    patch.set(
        "updated",
        direct
            .target
            .frontmatter
            .get("updated")
            .cloned()
            .unwrap_or(JsonValue::Null),
    );
    let (event, patch, target_id, event_id, at) = (&event, &patch, &target_id, &event_id, &at);
    with_corrections_lock(data_dir, |held| async move {
        if held
            .iter()
            .any(|entry| &entry.id == event_id && entry.kind == "applied")
        {
            return Ok(Relabel::Replay);
        }
        let applied = count_applied_in(&held, namespace, at);
        if applied >= CORRECTION_BURST_LIMIT {
            return Ok(Relabel::Burst(applied));
        }
        storage.update_memory(target_id, patch, &[]).await?;
        write_correction(data_dir, event).await;
        Ok(Relabel::Relabelled)
    })
    .await
}

pub async fn apply_detected_correction<S: StorageLike>(
    deps: &mut CorrectionApplyDeps<'_, '_, S>,
    input: &DetectedBatchCorrection,
) -> Result<CorrectionApplyResult, StoreError> {
    if input.detected.polarity.as_str() != "update" {
        return Ok(result_of(CorrectionApplyOutcome::Skipped));
    }
    let proposal = input
        .emitted
        .as_ref()
        .map(|emitted| memory_core::js_text::js_trim(&emitted.corrected_assertion))
        .unwrap_or_default();
    if proposal.is_empty() {
        return Ok(result_of(CorrectionApplyOutcome::Skipped));
    }

    let data_dir = deps.data_dir;
    let storage = deps.storage;
    let now = deps.now;
    let alarm = deps.alarm;
    let at = now();
    let now_ms = parse_instant(&at).unwrap_or(f64::NAN);

    let in_window = count_applied_in(&read_corrections(data_dir).await?, &input.namespace, &at);
    if in_window >= CORRECTION_BURST_LIMIT {
        raise_burst_alarm(alarm, now, &input.namespace, in_window).await;
        return Ok(result_of(CorrectionApplyOutcome::Burst));
    }

    let mut req = ApplyRequest::new(input.namespace.clone(), input.detected.clone());
    req.emitted = input.emitted.clone();
    req.token_id = Some(input.token_id.clone());
    req.session_key = Some(input.session_key.clone());
    req.exclude_ids = input
        .written
        .iter()
        .filter_map(|file| file.frontmatter.id().map(str::to_owned))
        .collect();
    req.allowed_session_keys = Some(vec![input.session_key.clone()]);

    if let Some(direct) = find_direct_relabel(storage, input, now_ms).await? {
        return match relabel_direct(storage, data_dir, now, input, &direct).await? {
            Relabel::Burst(applied) => {
                raise_burst_alarm(alarm, now, &input.namespace, applied).await;
                Ok(result_of(CorrectionApplyOutcome::Burst))
            }
            Relabel::Relabelled => Ok(CorrectionApplyResult {
                outcome: CorrectionApplyOutcome::Relabelled,
                successor: None,
                target: Some(direct.target.clone()),
            }),
            Relabel::Replay => Ok(result_of(CorrectionApplyOutcome::Unresolved)),
        };
    }

    let mut cdeps = CorrectionDeps {
        storage,
        search: &mut *deps.search,
        data_dir,
        confidence_floor: deps.confidence_floor,
        now,
    };
    let cands = match match_correction_candidates(&mut cdeps, &req).await? {
        CorrectionMatch::Unavailable(reason) => {
            let reason = format!("search unavailable: {reason}");
            refuse_correction(data_dir, now, &req, reason, 0).await;
            return Ok(result_of(CorrectionApplyOutcome::Unresolved));
        }
        CorrectionMatch::Found(cands) => cands,
    };
    if cands.len() != 1 {
        let reason = if cands.is_empty() {
            "no memory matched the correction target"
        } else {
            "the correction target was ambiguous"
        };
        refuse_correction(data_dir, now, &req, reason.to_owned(), cands.len()).await;
        return Ok(result_of(CorrectionApplyOutcome::Unresolved));
    }

    let target = &cands[0].file;
    if supersession_key(&target.frontmatter, None).is_none() {
        let reason = "the correction target has no supersession key".to_owned();
        refuse_correction(data_dir, now, &req, reason, 1).await;
        return Ok(result_of(CorrectionApplyOutcome::Unresolved));
    }

    let fm = &target.frontmatter;
    let category = successor_category(fm);
    let successor = (deps.persist_successor)(CorrectionSuccessorFact {
        content: proposal.to_owned(),
        category,
        entity_ref: fm
            .get("entityRef")
            .and_then(JsonValue::as_str)
            .map(str::to_owned),
        structured_attributes: fm.get("structuredAttributes").cloned(),
    })
    .await?;
    let Some(successor) = successor else {
        let reason = "no replacement was written for the correction".to_owned();
        refuse_correction(data_dir, now, &req, reason, 1).await;
        return Ok(result_of(CorrectionApplyOutcome::Unresolved));
    };

    let target_id = fm.id().unwrap_or_default().to_owned();
    if let Some(closed) = direct_closure(storage, &target_id, &successor).await? {
        let outcome = match relabel_direct(storage, data_dir, now, input, &closed).await? {
            Relabel::Burst(applied) => {
                raise_burst_alarm(alarm, now, &input.namespace, applied).await;
                CorrectionApplyOutcome::Burst
            }
            Relabel::Relabelled => CorrectionApplyOutcome::Relabelled,
            Relabel::Replay => CorrectionApplyOutcome::Unresolved,
        };
        return Ok(CorrectionApplyResult {
            outcome,
            successor: Some(successor),
            target: Some(target.clone()),
        });
    }

    req.replacement = Some(successor.clone());
    req.require_successor = true;
    let namespace = input.namespace.as_str();
    let cdeps = &mut cdeps;
    let req = &req;
    let guarded = with_corrections_lock(data_dir, |held| async move {
        let applied = count_applied_in(&held, namespace, &now());
        if applied >= CORRECTION_BURST_LIMIT {
            return Ok::<_, StoreError>(Err(applied));
        }
        apply_correction(cdeps, req).await.map(Ok)
    })
    .await?;
    let outcome = match guarded {
        Err(applied) => {
            raise_burst_alarm(alarm, now, &input.namespace, applied).await;
            CorrectionApplyOutcome::Burst
        }
        Ok(memory_core::correction::CorrectionOutcome::Applied { .. }) => {
            CorrectionApplyOutcome::Applied
        }
        Ok(_) => CorrectionApplyOutcome::Unresolved,
    };
    Ok(CorrectionApplyResult {
        outcome,
        successor: Some(successor),
        target: Some(target.clone()),
    })
}

#[derive(Clone, Debug)]
pub struct NoteCorrectionInput {
    pub namespace: String,
    pub session_key: String,
    pub token_id: String,
    pub id: String,
    pub text: Option<String>,
}

fn id_event(
    input: &NoteCorrectionInput,
    target: &MemoryFile,
    at: &str,
    text: Option<&str>,
) -> CorrectionEvent {
    let fm = &target.frontmatter;

    CorrectionEvent {
        at: at.to_owned(),
        namespace: input.namespace.clone(),
        kind: "applied".to_owned(),
        trigger: "tool".to_owned(),
        polarity: Some(if text.is_some() { "update" } else { "retract" }.to_owned()),
        confidence: Some(1.0),
        target_hint: Some(input.id.clone()),
        superseded_id: Some(input.id.clone()),
        target_key: supersession_key(fm, None),
        previous_status: Some(
            fm.get("status")
                .and_then(JsonValue::as_str)
                .unwrap_or("active")
                .to_owned(),
        ),
        previous: correction_snapshot(fm),
        token_id: Some(input.token_id.clone()),
        session_key: Some(input.session_key.clone()),
        proposal: text.map(str::to_owned),
        ..CorrectionEvent::default()
    }
}

async fn close_by_id<S: StorageLike>(
    storage: &S,
    data_dir: &Path,
    event: &CorrectionEvent,
    patch: &MemoryPatch,
    id: &str,
) -> Result<Relabel, StoreError> {
    let event_id = correction_id(event);
    let (event_id, namespace, at) = (&event_id, event.namespace.as_str(), event.at.as_str());

    with_corrections_lock(data_dir, |held| async move {
        if held
            .iter()
            .any(|entry| &entry.id == event_id && entry.kind == "applied")
        {
            return Ok(Relabel::Replay);
        }

        let applied = count_applied_in(&held, namespace, at);

        if applied >= CORRECTION_BURST_LIMIT {
            return Ok(Relabel::Burst(applied));
        }

        storage.update_memory(id, patch, &[]).await?;
        write_correction(data_dir, event).await;

        Ok(Relabel::Relabelled)
    })
    .await
}

pub async fn apply_note_correction<S: StorageLike>(
    deps: &mut CorrectionApplyDeps<'_, '_, S>,
    input: &NoteCorrectionInput,
) -> Result<CorrectionApplyResult, StoreError> {
    let data_dir = deps.data_dir;
    let storage = deps.storage;
    let now = deps.now;
    let alarm = deps.alarm;
    let at = now();
    let now_ms = parse_instant(&at).unwrap_or(f64::NAN);
    let text = input
        .text
        .as_deref()
        .map(memory_core::js_text::js_trim)
        .filter(|t| !t.is_empty());

    let Some(target) = storage
        .get_memory_by_id(&input.id, Some(&input.namespace))
        .await?
    else {
        return Ok(result_of(CorrectionApplyOutcome::Unresolved));
    };
    let fm = &target.frontmatter;
    let in_namespace =
        fm.get("namespace").and_then(JsonValue::as_str) == Some(input.namespace.as_str());

    if !in_namespace || !is_current(fm, now_ms) {
        return Ok(result_of(CorrectionApplyOutcome::Unresolved));
    }

    let in_window = count_applied_in(&read_corrections(data_dir).await?, &input.namespace, &at);

    if in_window >= CORRECTION_BURST_LIMIT {
        raise_burst_alarm(alarm, now, &input.namespace, in_window).await;
        return Ok(result_of(CorrectionApplyOutcome::Burst));
    }

    let mut event = id_event(input, &target, &at, text);
    let mut patch = MemoryPatch::new();
    let mut successor: Option<MemoryFile> = None;

    if let Some(t) = text {
        let written = (deps.persist_successor)(CorrectionSuccessorFact {
            content: t.to_owned(),
            category: successor_category(fm),
            entity_ref: fm
                .get("entityRef")
                .and_then(JsonValue::as_str)
                .map(str::to_owned),
            structured_attributes: fm.get("structuredAttributes").cloned(),
        })
        .await?;
        let Some(written) = written else {
            return Ok(result_of(CorrectionApplyOutcome::Unresolved));
        };
        let successor_id = written.frontmatter.id().unwrap_or_default().to_owned();

        event.successor_id = Some(successor_id.clone());

        if let Some(closed) = direct_closure(storage, &input.id, &written).await? {
            let batch = DetectedBatchCorrection {
                namespace: input.namespace.clone(),
                session_key: input.session_key.clone(),
                token_id: input.token_id.clone(),
                detected: DetectedCorrection {
                    target_hint: input.id.clone(),
                    polarity: Polarity::Update,
                    confidence: 1.0,
                    trigger: "tool".to_owned(),
                },
                emitted: Some(ExtractedCorrection {
                    target_hint: input.id.clone(),
                    corrected_assertion: t.to_owned(),
                    polarity: "update".to_owned(),
                }),
                written: Vec::new(),
            };
            let outcome = match relabel_direct(storage, data_dir, now, &batch, &closed).await? {
                Relabel::Burst(applied) => {
                    raise_burst_alarm(alarm, now, &input.namespace, applied).await;
                    CorrectionApplyOutcome::Burst
                }
                Relabel::Relabelled => CorrectionApplyOutcome::Relabelled,
                Relabel::Replay => CorrectionApplyOutcome::Unresolved,
            };

            return Ok(CorrectionApplyResult {
                outcome,
                successor: Some(written),
                target: Some(target.clone()),
            });
        }

        patch = patch_of(&supersession_patch(
            successor_id,
            at.clone(),
            SupersessionCause::Correction,
        ));
        successor = Some(written);
    } else {
        patch.set("invalid_at", at.clone());
    }

    let outcome = match close_by_id(storage, data_dir, &event, &patch, &input.id).await? {
        Relabel::Burst(applied) => {
            raise_burst_alarm(alarm, now, &input.namespace, applied).await;
            CorrectionApplyOutcome::Burst
        }
        Relabel::Relabelled => CorrectionApplyOutcome::Applied,
        Relabel::Replay => CorrectionApplyOutcome::Unresolved,
    };

    Ok(CorrectionApplyResult {
        outcome,
        successor,
        target: Some(target.clone()),
    })
}

#[derive(Debug)]
pub enum UndoError {
    NotFound(String),
    Conflict(String),
    Store(StoreError),
    Audit(String),
}

impl UndoError {
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            UndoError::NotFound(_) => "not_found",
            UndoError::Conflict(_) => "conflict",
            UndoError::Store(_) | UndoError::Audit(_) => "internal",
        }
    }
}

impl std::fmt::Display for UndoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UndoError::NotFound(msg) | UndoError::Conflict(msg) | UndoError::Audit(msg) => {
                f.write_str(msg)
            }
            UndoError::Store(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for UndoError {}

impl From<StoreError> for UndoError {
    fn from(err: StoreError) -> Self {
        UndoError::Store(err)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct UndoAudit {
    pub id: String,
    pub namespace: String,
    pub superseded_id: String,
    pub successor_id: String,
    pub restored: CorrectionSnapshot,
}

pub type UndoAuditFn<'a, 'f> =
    &'a (dyn Fn(UndoAudit) -> TransportFuture<'f, Result<(), String>> + Send + Sync + 'f);

pub struct CorrectionUndoDeps<'a, 'f, S: StorageLike> {
    pub data_dir: &'a Path,
    pub storage: &'a S,
    pub now: NowFn<'a>,
    pub audit: Option<UndoAuditFn<'a, 'f>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CorrectionUndoRequest {
    pub id: String,
    pub actor: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CorrectionUndoOutcome {
    pub undone: bool,
    pub noop: bool,
    pub reason: Option<String>,
    pub namespace: Option<String>,
    pub superseded_id: Option<String>,
    pub successor_id: Option<String>,
    pub restored: Option<CorrectionSnapshot>,
    pub ledger_dropped: bool,
}

const CLEARED: [&str; 4] = [
    "supersededBy",
    "supersededAt",
    "invalid_at",
    "supersessionCause",
];

pub async fn undo_correction<S: StorageLike>(
    deps: &CorrectionUndoDeps<'_, '_, S>,
    req: &CorrectionUndoRequest,
) -> Result<CorrectionUndoOutcome, UndoError> {
    let records = read_corrections(deps.data_dir).await?;
    if !records.iter().any(|rec| rec.id == req.id) {
        return Err(UndoError::NotFound(format!(
            "no correction ledger record: {}",
            req.id
        )));
    }
    let applied = records.iter().find(|rec| {
        rec.id == req.id
            && rec.kind == "applied"
            && rec.superseded_id.is_some()
            && rec.successor_id.is_some()
    });
    let Some(applied) = applied.cloned() else {
        return Err(UndoError::Conflict(
            "only an applied correction with a successor can be undone".to_owned(),
        ));
    };
    let superseded_id = applied.superseded_id.clone().unwrap_or_default();
    let successor_id = applied.successor_id.clone().unwrap_or_default();

    let (applied, superseded_id, successor_id) = (&applied, &superseded_id, &successor_id);
    with_corrections_lock(deps.data_dir, |held| async move {
        let undone = held.iter().any(|rec| {
            rec.kind == "undone"
                && rec.superseded_id.as_ref() == Some(superseded_id)
                && rec.successor_id.as_ref() == Some(successor_id)
        });
        if undone {
            return Ok(CorrectionUndoOutcome {
                undone: false,
                noop: true,
                reason: Some("this correction was already undone".to_owned()),
                namespace: Some(applied.namespace.clone()),
                superseded_id: Some(superseded_id.clone()),
                successor_id: Some(successor_id.clone()),
                ..CorrectionUndoOutcome::default()
            });
        }
        let Some(target) = deps.storage.get_memory_by_id(superseded_id, None).await? else {
            return Err(UndoError::Conflict(
                "the corrected memory was purged; there is nothing to restore".to_owned(),
            ));
        };
        if target
            .frontmatter
            .get("supersededBy")
            .and_then(JsonValue::as_str)
            != Some(successor_id.as_str())
        {
            return Err(UndoError::Conflict(
                "the corrected memory is no longer closed by the recorded successor".to_owned(),
            ));
        }
        let previous = applied.previous.as_ref().filter(|prev| !prev.is_empty());
        let restored = match previous {
            Some(prev) => prev.clone(),
            None => CorrectionSnapshot {
                status: Some(
                    applied
                        .previous_status
                        .clone()
                        .unwrap_or_else(|| "active".to_owned()),
                ),
                ..CorrectionSnapshot::default()
            },
        };
        if let Some(audit) = deps.audit {
            audit(UndoAudit {
                id: req.id.clone(),
                namespace: applied.namespace.clone(),
                superseded_id: superseded_id.clone(),
                successor_id: successor_id.clone(),
                restored: restored.clone(),
            })
            .await
            .map_err(UndoError::Audit)?;
        }
        let updated = target
            .frontmatter
            .get("updated")
            .cloned()
            .unwrap_or(JsonValue::Null);
        let mut patch = MemoryPatch::new();
        patch.set("updated", updated);
        match previous {
            Some(prev) => {
                let fields = [
                    ("status", &prev.status),
                    ("supersededBy", &prev.superseded_by),
                    ("supersededAt", &prev.superseded_at),
                    ("invalid_at", &prev.invalid_at),
                    ("supersessionCause", &prev.supersession_cause),
                ];
                for (key, val) in fields {
                    if let Some(val) = val {
                        patch.set(key, val.clone());
                    }
                }
                let clear: Vec<&str> = CLEARED
                    .iter()
                    .copied()
                    .filter(|key| patch.get(key).is_none())
                    .collect();
                deps.storage
                    .update_memory(superseded_id, &patch, &clear)
                    .await?;
            }
            None => {
                patch.set("status", restored.status.clone().unwrap_or_default());
                deps.storage
                    .update_memory(superseded_id, &patch, &CLEARED)
                    .await?;
            }
        }
        let event = CorrectionEvent {
            at: (deps.now)(),
            namespace: applied.namespace.clone(),
            kind: "undone".to_owned(),
            trigger: applied.trigger.clone(),
            polarity: applied.polarity.clone(),
            target_hint: applied.target_hint.clone(),
            superseded_id: Some(superseded_id.clone()),
            successor_id: Some(successor_id.clone()),
            previous_status: applied.previous_status.clone(),
            previous: applied.previous.clone(),
            token_id: req.actor.clone(),
            ..CorrectionEvent::default()
        };
        let written = write_correction(deps.data_dir, &event).await;
        Ok(CorrectionUndoOutcome {
            undone: true,
            noop: false,
            namespace: Some(applied.namespace.clone()),
            superseded_id: Some(superseded_id.clone()),
            successor_id: Some(successor_id.clone()),
            restored: Some(restored),
            ledger_dropped: written.reason
                == crate::correction_ledger::CorrectionWriteReason::Failed,
            reason: None,
        })
    })
    .await
}

fn successor_category(fm: &MemoryFrontmatter) -> String {
    fm.category_name().unwrap_or("fact").to_owned()
}

#[cfg(test)]
mod category_tests {
    use memory_core::types::MemoryCategory;

    use super::*;

    fn frontmatter(category: &str) -> MemoryFrontmatter {
        MemoryFrontmatter::new_named("mem-a", category, "t", "t", "write", "main")
    }

    #[test]
    fn the_successor_keeps_a_custom_predecessor_category() {
        assert_eq!(
            successor_category(&frontmatter("fix_pattern")),
            "fix_pattern"
        );
    }

    #[test]
    fn the_successor_keeps_a_builtin_predecessor_category() {
        let fm =
            MemoryFrontmatter::new("mem-a", MemoryCategory::Decision, "t", "t", "write", "main");

        assert_eq!(successor_category(&fm), "decision");
    }

    #[test]
    fn a_predecessor_with_no_category_yields_a_fact() {
        let mut fm = frontmatter("fix_pattern");
        fm.set("category", JsonValue::Null);

        assert_eq!(successor_category(&fm), "fact");
    }
}

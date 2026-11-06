use std::path::Path;

use memory_core::correction::{
    CorrectionCandidate, CorrectionOutcome, DetectedCorrection, pick_keyed_target, pick_target,
};
use memory_core::js_json::JsonValue;
use memory_core::search::port::{SearchBackend, SearchOutcome, SearchQuery};
use memory_core::supersession::{SupersessionPatch, supersession_key, supersession_patch};
use memory_core::temporal::{is_current, parse_instant};
use memory_core::types::{MemoryFile, MemoryFrontmatter, SupersessionCause};
use memory_store::port::{MemoryPatch, StorageLike, StoreError};

use crate::correction_ledger::{
    CorrectionEvent, CorrectionSnapshot, correction_id, record_correction, with_corrections_lock,
    write_correction,
};
use crate::extraction::ExtractedCorrection;

pub type NowFn<'a> = &'a (dyn Fn() -> String + Send + Sync);
pub type SearchRef<'a> = &'a mut (dyn SearchBackend + Send);

pub struct CorrectionDeps<'a, S: StorageLike> {
    pub storage: &'a S,
    pub search: SearchRef<'a>,
    pub data_dir: &'a Path,
    pub confidence_floor: f64,
    pub now: NowFn<'a>,
}

#[derive(Clone, Debug)]
pub struct ApplyRequest {
    pub namespace: String,
    pub detected: DetectedCorrection,
    pub emitted: Option<ExtractedCorrection>,
    pub replacement: Option<MemoryFile>,
    pub token_id: Option<String>,
    pub session_key: Option<String>,
    pub exclude_ids: Vec<String>,
    pub allowed_session_keys: Option<Vec<String>>,
    pub require_successor: bool,
}

impl ApplyRequest {
    #[must_use]
    pub fn new(namespace: impl Into<String>, detected: DetectedCorrection) -> Self {
        Self {
            namespace: namespace.into(),
            detected,
            emitted: None,
            replacement: None,
            token_id: None,
            session_key: None,
            exclude_ids: Vec::new(),
            allowed_session_keys: None,
            require_successor: false,
        }
    }

    #[must_use]
    pub fn hint(&self) -> &str {
        match &self.emitted {
            Some(emitted) => &emitted.target_hint,
            None => &self.detected.target_hint,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CorrectionMatch {
    Found(Vec<CorrectionCandidate>),
    Unavailable(String),
}

fn provenance_matches(file: &MemoryFile, sessions: &[String]) -> bool {
    file.frontmatter
        .get("sources")
        .and_then(JsonValue::as_array)
        .is_some_and(|sources| {
            sources.iter().any(|src| {
                src.get("sessionKey")
                    .and_then(JsonValue::as_str)
                    .is_some_and(|key| sessions.iter().any(|held| held == key))
            })
        })
}

pub async fn match_correction_candidates<S: StorageLike>(
    deps: &mut CorrectionDeps<'_, S>,
    req: &ApplyRequest,
) -> Result<CorrectionMatch, StoreError> {
    let query = SearchQuery::new(req.hint(), req.namespace.clone(), 5);
    let found = match deps.search.search(&query) {
        SearchOutcome::Ok(found) => found,
        SearchOutcome::Err { error } => return Ok(CorrectionMatch::Unavailable(error)),
    };
    let now = parse_instant(&(deps.now)()).unwrap_or(f64::NAN);
    let mut cands: Vec<CorrectionCandidate> = Vec::new();
    for hit in found.lexical.iter().chain(found.vector.iter()) {
        let Some(file) = deps.storage.get_memory_by_id(&hit.id, None).await? else {
            continue;
        };
        let fm = &file.frontmatter;
        let id = fm.id().unwrap_or_default();
        if fm.get("namespace").and_then(JsonValue::as_str) != Some(req.namespace.as_str()) {
            continue;
        }
        if req
            .replacement
            .as_ref()
            .is_some_and(|rep| rep.frontmatter.id() == fm.id())
        {
            continue;
        }
        if req.exclude_ids.iter().any(|held| held == id) {
            continue;
        }
        if let Some(sessions) = &req.allowed_session_keys
            && !provenance_matches(&file, sessions)
        {
            continue;
        }
        if !is_current(fm, now) {
            continue;
        }
        if !cands
            .iter()
            .any(|cand| cand.file.frontmatter.id() == fm.id())
        {
            cands.push(CorrectionCandidate {
                file,
                score: hit.score,
            });
        }
    }
    Ok(CorrectionMatch::Found(cands))
}

#[must_use]
pub fn patch_of(plan: &SupersessionPatch) -> MemoryPatch {
    let mut patch = MemoryPatch::new();
    for (key, val) in plan.fields() {
        patch.set(key, val);
    }
    patch
}

#[must_use]
pub fn correction_snapshot(fm: &MemoryFrontmatter) -> Option<CorrectionSnapshot> {
    let text = |key: &str| fm.get(key).and_then(JsonValue::as_str).map(str::to_owned);
    let snap = CorrectionSnapshot {
        status: text("status"),
        superseded_by: text("supersededBy"),
        superseded_at: text("supersededAt"),
        invalid_at: text("invalid_at"),
        supersession_cause: text("supersessionCause"),
    };
    if snap.is_empty() { None } else { Some(snap) }
}

fn render_number(val: f64) -> String {
    JsonValue::Number(val).to_display_string()
}

pub async fn apply_correction<S: StorageLike>(
    deps: &mut CorrectionDeps<'_, S>,
    req: &ApplyRequest,
) -> Result<CorrectionOutcome, StoreError> {
    let detected = &req.detected;
    if detected.confidence < deps.confidence_floor {
        let reason = format!(
            "below the confidence floor ({} < {})",
            render_number(detected.confidence),
            render_number(deps.confidence_floor)
        );
        return Ok(refuse_correction(deps.data_dir, deps.now, req, reason, 0).await);
    }

    let cands = match match_correction_candidates(deps, req).await? {
        CorrectionMatch::Found(cands) => cands,
        CorrectionMatch::Unavailable(reason) => {
            let reason = format!("search unavailable: {reason}");
            return Ok(refuse_correction(deps.data_dir, deps.now, req, reason, 0).await);
        }
    };
    if cands.is_empty() {
        let reason = "no memory matched the correction target".to_owned();
        return Ok(refuse_correction(deps.data_dir, deps.now, req, reason, 0).await);
    }

    let picked = if req.require_successor {
        pick_keyed_target(&cands, req.replacement.as_ref())
    } else {
        pick_target(&cands, req.replacement.as_ref())
    };
    let Some(target) = picked else {
        let reason = if req.require_successor {
            "the correction has no keyed replacement to resolve against"
        } else {
            "the correction target was ambiguous"
        };
        return Ok(
            refuse_correction(deps.data_dir, deps.now, req, reason.to_owned(), cands.len()).await,
        );
    };

    let invalid_at = (deps.now)();
    let replacement_id = req
        .replacement
        .as_ref()
        .and_then(|rep| rep.frontmatter.id())
        .unwrap_or_default()
        .to_owned();
    let target_id = target.frontmatter.id().unwrap_or_default().to_owned();
    let event = CorrectionEvent {
        at: invalid_at.clone(),
        namespace: req.namespace.clone(),
        kind: "applied".to_owned(),
        trigger: detected.trigger.clone(),
        polarity: Some(detected.polarity.as_str().to_owned()),
        confidence: Some(detected.confidence),
        target_hint: Some(req.hint().to_owned()),
        superseded_id: Some(target_id.clone()),
        previous_status: Some(
            target
                .frontmatter
                .get("status")
                .and_then(JsonValue::as_str)
                .unwrap_or("active")
                .to_owned(),
        ),
        previous: correction_snapshot(&target.frontmatter),
        successor_id: req.replacement.as_ref().map(|_| replacement_id.clone()),
        target_key: supersession_key(&target.frontmatter, None),
        token_id: req.token_id.clone(),
        session_key: req.session_key.clone(),
        proposal: req
            .emitted
            .as_ref()
            .filter(|emitted| !emitted.corrected_assertion.is_empty())
            .map(|emitted| emitted.corrected_assertion.clone()),
        ..CorrectionEvent::default()
    };

    let patch = patch_of(&supersession_patch(
        replacement_id,
        invalid_at,
        SupersessionCause::Correction,
    ));
    let event_id = correction_id(&event);
    let storage = deps.storage;
    let data_dir = deps.data_dir;
    let (event, patch, target_id, event_id) = (&event, &patch, &target_id, &event_id);
    let replay = with_corrections_lock(data_dir, |held| async move {
        if held
            .iter()
            .any(|entry| &entry.id == event_id && entry.kind == "applied")
        {
            return Ok::<bool, StoreError>(true);
        }
        storage.update_memory(target_id, patch, &[]).await?;
        write_correction(data_dir, event).await;
        Ok(false)
    })
    .await?;
    if replay {
        return Ok(CorrectionOutcome::Refused {
            reason: "already applied".to_owned(),
            candidates: cands.len(),
        });
    }
    Ok(CorrectionOutcome::Applied {
        superseded_id: target_id.clone(),
        reason: detected.trigger.clone(),
    })
}

pub async fn refuse_correction(
    data_dir: &Path,
    now: NowFn<'_>,
    req: &ApplyRequest,
    reason: String,
    candidates: usize,
) -> CorrectionOutcome {
    record_correction(
        data_dir,
        &CorrectionEvent {
            at: now(),
            namespace: req.namespace.clone(),
            kind: "unresolved".to_owned(),
            trigger: req.detected.trigger.clone(),
            polarity: Some(req.detected.polarity.as_str().to_owned()),
            confidence: Some(req.detected.confidence),
            target_hint: Some(req.hint().to_owned()),
            reason: Some(reason.clone()),
            candidates: Some(candidates as f64),
            token_id: req.token_id.clone(),
            session_key: req.session_key.clone(),
            ..CorrectionEvent::default()
        },
    )
    .await;
    CorrectionOutcome::Refused { reason, candidates }
}

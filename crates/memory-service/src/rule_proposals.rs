//! A proposal-only rule suggestion: the corrections ledger reduced to "this
//! target keeps coming back" (ported from
//! `apps/server/src/rule-proposals.ts`, END-1099 U10).
//!
//! Nothing here writes an instruction or a memory — the file is advice an
//! operator may read and act on by hand, and a proposal that is wrong costs a
//! line, not a mutation. Grouping follows the ledger's own resolution: a line
//! that resolved its target groups by the supersession key; a line that never
//! resolved groups by what the user's words said (hint plus trigger).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use memory_core::base64url::{base64_url_decode, base64_url_encode};
use memory_core::js_json::JsonValue;
use memory_store::atomic::atomic_write_file;
use memory_store::ledger::one_per_file;
use memory_store::port::{LockFailed, StoreError, skipped_round};
use memory_store::registry::{append_state_file, read_state};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::correction_ledger::{CorrectionRecord, read_corrections};
use crate::ingest_queue::record_dropped;
use crate::random::hex_lower;

/// Distinct sightings a target needs before a proposal is worth emitting.
pub const RULE_PROPOSAL_THRESHOLD: usize = 3;
/// How far back the evidence reaches.
pub const RULE_PROPOSAL_WINDOW_MS: f64 = 30.0 * 86_400_000.0;
pub const RULE_PROPOSAL_PAGE_DEFAULT: f64 = 50.0;
pub const RULE_PROPOSAL_PAGE_MAX: f64 = 200.0;

/// Session keys retained per proposal; the provenance, not the full history.
const SESSION_CAP: usize = 10;
/// Mirrors the corrections ledger's replay window.
const REPLAY_MS: f64 = 30_000.0;

/// One proposal as the file and the read model carry it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleProposal {
    pub id: String,
    pub at: String,
    pub namespace: String,
    pub occurrence_count: u64,
    /// Always `proposed`; the field order matches the Node writer's.
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggested_rule: Option<String>,
}

#[must_use]
pub fn rule_proposals_path(data_dir: &Path) -> PathBuf {
    data_dir.join("state").join("rule-proposals.jsonl")
}

#[must_use]
pub fn rule_proposals_dropped_path(data_dir: &Path) -> PathBuf {
    data_dir.join("state").join("rule-proposals-dropped.json")
}

/// The proposals the writer could not land, so the loss is countable.
pub async fn read_rule_proposals_dropped(
    data_dir: &Path,
) -> Result<u64, memory_store::port::StoreError> {
    Ok(
        memory_store::ledger::read_dropped_count(&rule_proposals_dropped_path(data_dir))
            .await?
            .count,
    )
}

fn text(value: Option<&JsonValue>) -> Option<String> {
    match value {
        Some(JsonValue::String(text)) if !text.is_empty() => Some(text.clone()),
        _ => None,
    }
}

fn sessions_of(value: Option<&JsonValue>) -> Option<Vec<String>> {
    let Some(JsonValue::Array(items)) = value else {
        return None;
    };
    let mut out: Vec<String> = Vec::new();
    for item in items {
        if let Some(session) = text(Some(item))
            && !out.contains(&session)
        {
            out.push(session);
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// A line without a timestamp or namespace is one nothing downstream can
/// place, so it reads as absent.
#[must_use]
pub fn parse_rule_proposal_line(line: &str) -> Option<RuleProposal> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let Ok(JsonValue::Object(fields)) = JsonValue::from_json_str(trimmed) else {
        return None;
    };
    let field = |key: &str| -> Option<&JsonValue> {
        fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    };
    let id = text(field("id"))?;
    let at = text(field("at"))?;
    let namespace = text(field("namespace"))?;
    let occurrence_count = match field("occurrenceCount") {
        Some(JsonValue::Number(number)) if number.is_finite() && *number >= 1.0 => *number,
        _ => return None,
    };
    Some(RuleProposal {
        id,
        at,
        namespace,
        target_key: text(field("targetKey")),
        target_hint: text(field("targetHint")),
        occurrence_count: occurrence_count.floor() as u64,
        sessions: sessions_of(field("sessions")),
        suggested_rule: text(field("suggestedRule")),
        state: "proposed".to_owned(),
    })
}

/// `readRuleProposals`.
pub async fn read_rule_proposals(
    data_dir: &Path,
) -> Result<Vec<RuleProposal>, memory_store::port::StoreError> {
    let raw = read_state(&rule_proposals_path(data_dir)).await?;
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    Ok(raw
        .split('\n')
        .filter_map(parse_rule_proposal_line)
        .collect())
}

/// The hint and the derived rule are retained text; the account is everything
/// else.
#[must_use]
pub fn redact_rule_proposal(proposal: &RuleProposal) -> RuleProposal {
    RuleProposal {
        target_hint: None,
        suggested_rule: None,
        sessions: None,
        ..proposal.clone()
    }
}

fn sightings_of(record: &CorrectionRecord) -> Vec<(f64, Option<String>)> {
    let entries: Vec<(String, Option<String>)> = match &record.occurrences {
        Some(occurrences) if !occurrences.is_empty() => occurrences
            .iter()
            .map(|entry| (entry.at.clone(), entry.session_key.clone()))
            .collect(),
        _ => vec![(record.at.clone(), record.session_key.clone())],
    };
    let mut out = Vec::new();
    for (at, session) in entries {
        if let Some(ms) = crate::parse_instant(&at) {
            out.push((ms, session));
        }
    }
    out
}

/// One correction is one observation even when the ledger holds a detection
/// line and an outcome line for it.
fn distinct_sightings(sightings: &[(f64, Option<String>)]) -> Vec<(f64, Option<String>)> {
    let mut sorted = sightings.to_vec();
    sorted.sort_by(|left, right| {
        left.0
            .partial_cmp(&right.0)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut kept: Vec<(f64, Option<String>)> = Vec::new();
    for (at, session) in sorted {
        if let Some(session) = session.as_deref()
            && kept.iter().any(|(held_at, held_session)| {
                held_session.as_deref() == Some(session) && (held_at - at).abs() <= REPLAY_MS
            })
        {
            continue;
        }
        kept.push((at, session));
    }
    kept
}

fn association_key(namespace: &str, hint: &str, trigger: &str) -> String {
    format!("{namespace}\u{0}{hint}\u{0}{trigger}")
}

fn proposal_id(namespace: &str, target: &str, bucket: f64) -> String {
    let key = format!(
        "{namespace}\u{0}{target}\u{0}bucket:{}",
        bucket.floor() as i64
    );
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    format!("rul_{}", &hex_lower(&hasher.finalize())[..24])
}

/// The build input.
#[derive(Clone, Debug, Default)]
pub struct RuleProposalBuild<'a> {
    pub corrections: &'a [CorrectionRecord],
    /// Reduces one namespace; absent reduces every namespace in the ledger.
    pub namespace: Option<&'a str>,
    pub now_ms: Option<f64>,
}

/// The pure reduction.
#[must_use]
pub fn build_rule_proposals(input: &RuleProposalBuild<'_>) -> Vec<RuleProposal> {
    let now_ms = input.now_ms.unwrap_or_else(crate::settings::now_epoch_ms);
    let from_ms = now_ms - RULE_PROPOSAL_WINDOW_MS;
    let bucket = (now_ms / RULE_PROPOSAL_WINDOW_MS).floor();

    let groupable: Vec<&CorrectionRecord> = input
        .corrections
        .iter()
        .filter(|record| {
            input
                .namespace
                .is_none_or(|namespace| record.namespace == namespace)
        })
        .collect();

    // A detection carries only the hint; the resolution it produced carries
    // the key. The hint is the bridge, so the resolved identity wins for both.
    let mut resolved: BTreeMap<String, String> = BTreeMap::new();
    for record in &groupable {
        if let (Some(key), Some(hint)) = (&record.target_key, &record.target_hint) {
            resolved.insert(
                association_key(&record.namespace, hint, &record.trigger),
                key.clone(),
            );
        }
    }

    struct Group {
        namespace: String,
        key: String,
        target_key: Option<String>,
        hint: Option<String>,
        sightings: Vec<(f64, Option<String>)>,
        session_keys: Vec<String>,
        proposal: Option<String>,
    }
    let mut groups: Vec<Group> = Vec::new();
    let mut index: BTreeMap<String, usize> = BTreeMap::new();
    for record in &groupable {
        if record.kind == "undone" {
            continue;
        }
        let associated = record.target_hint.as_deref().and_then(|hint| {
            resolved
                .get(&association_key(&record.namespace, hint, &record.trigger))
                .cloned()
        });
        let target_key = record.target_key.clone().or(associated);
        if target_key.is_none() && record.target_hint.is_none() {
            continue;
        }
        let key = match &target_key {
            Some(key) => format!("{}\u{0}key\u{0}{key}", record.namespace),
            None => format!(
                "{}\u{0}hint\u{0}{}\u{0}{}",
                record.namespace,
                record.target_hint.as_deref().unwrap_or_default(),
                record.trigger
            ),
        };
        let slot = *index.entry(key.clone()).or_insert_with(|| {
            groups.push(Group {
                namespace: record.namespace.clone(),
                key: key.clone(),
                target_key: None,
                hint: None,
                sightings: Vec::new(),
                session_keys: Vec::new(),
                proposal: None,
            });
            groups.len() - 1
        });
        let group = &mut groups[slot];
        if target_key.is_some() {
            group.target_key = target_key;
        }
        if record.target_hint.is_some() {
            group.hint = record.target_hint.clone();
        }
        if record.proposal.is_some() {
            group.proposal = record.proposal.clone();
        }
        for (at, session) in sightings_of(record) {
            if at < from_ms || at > now_ms {
                continue;
            }
            if let Some(session) = session.as_deref()
                && !group.session_keys.iter().any(|held| held == session)
            {
                group.session_keys.push(session.to_owned());
            }
            group.sightings.push((at, session));
        }
    }

    let mut proposals: Vec<RuleProposal> = Vec::new();
    for group in &groups {
        let distinct = distinct_sightings(&group.sightings);
        if distinct.len() < RULE_PROPOSAL_THRESHOLD {
            continue;
        }
        let label = group.hint.as_deref().or(group.target_key.as_deref());
        let suggested_rule = match (&group.proposal, label) {
            (Some(proposal), Some(label)) if !proposal.is_empty() => {
                Some(format!("When {label}, prefer: {proposal}"))
            }
            _ => None,
        };
        let target = group
            .target_key
            .clone()
            .or_else(|| label.map(str::to_owned))
            .unwrap_or_else(|| group.key.clone());
        proposals.push(RuleProposal {
            id: proposal_id(&group.namespace, &target, bucket),
            at: crate::iso_instant(now_ms).unwrap_or_default(),
            namespace: group.namespace.clone(),
            target_key: group.target_key.clone(),
            target_hint: group.hint.clone(),
            occurrence_count: distinct.len() as u64,
            sessions: if group.session_keys.is_empty() {
                None
            } else {
                Some(group.session_keys[..group.session_keys.len().min(SESSION_CAP)].to_vec())
            },
            suggested_rule,
            state: "proposed".to_owned(),
        });
    }
    proposals.sort_by(|left, right| left.id.cmp(&right.id));
    proposals
}

/// `appendRuleProposals`: the id is the replay guard.
pub async fn append_rule_proposals(
    data_dir: &Path,
    proposals: &[RuleProposal],
) -> Result<Vec<RuleProposal>, memory_store::port::StoreError> {
    if proposals.is_empty() {
        return Ok(Vec::new());
    }
    let target = rule_proposals_path(data_dir);
    let proposals = proposals.to_vec();
    one_per_file(&target, || async {
        let raw = read_state(&target).await?;
        let mut held: Vec<String> = Vec::new();
        for line in raw.as_deref().unwrap_or_default().split('\n') {
            if let Some(proposal) = parse_rule_proposal_line(line) {
                held.push(proposal.id);
            }
        }
        let fresh: Vec<RuleProposal> = proposals
            .into_iter()
            .filter(|proposal| !held.contains(&proposal.id))
            .collect();
        if fresh.is_empty() {
            return Ok(Vec::new());
        }
        let body: String = fresh
            .iter()
            .map(|proposal| format!("{}\n", serde_json::to_string(proposal).unwrap_or_default()))
            .collect();
        append_state_file(&target, &body).await?;
        Ok(fresh)
    })
    .await
}

/// The triggering-observation entry point. Never throws: a proposal is advice,
/// so losing one must not fail the correction that produced it.
pub async fn emit_rule_proposals(
    data_dir: &Path,
    namespace: Option<&str>,
    now_ms: Option<f64>,
) -> Vec<RuleProposal> {
    let corrections = match read_corrections(data_dir).await {
        Ok(corrections) => corrections,
        Err(_) => {
            let _ = dropped(data_dir, namespace.unwrap_or("all")).await;
            return Vec::new();
        }
    };
    let candidates = build_rule_proposals(&RuleProposalBuild {
        corrections: &corrections,
        namespace,
        now_ms,
    });
    if candidates.is_empty() {
        return Vec::new();
    }
    match append_rule_proposals(data_dir, &candidates).await {
        Ok(fresh) => fresh,
        Err(_) => {
            let fallback = candidates
                .first()
                .map(|proposal| proposal.namespace.clone())
                .unwrap_or_else(|| "all".to_owned());
            let _ = dropped(data_dir, namespace.unwrap_or(&fallback)).await;
            Vec::new()
        }
    }
}

async fn dropped(data_dir: &Path, namespace: &str) -> Result<(), memory_store::port::StoreError> {
    record_dropped(
        &rule_proposals_dropped_path(data_dir),
        "rule proposals",
        namespace,
    )
    .await
}

/// The retention policy the sweep reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RuleProposalRetention {
    pub journal_retention_days: f64,
    pub journal_max_age_days: f64,
}

/// The sweep's counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RuleProposalSweep {
    pub stripped: u64,
    pub removed: u64,
}

impl LockFailed for RuleProposalSweep {
    fn lock_failed(err: StoreError) -> Self {
        skipped_round(&err);
        Self::default()
    }
}

/// `sweepRuleProposals`.
pub async fn sweep_rule_proposals(
    data_dir: &Path,
    retention: RuleProposalRetention,
    now_ms: f64,
) -> RuleProposalSweep {
    const DAY_MS: f64 = 86_400_000.0;
    let target = rule_proposals_path(data_dir);
    one_per_file(&target, || async {
        let Ok(Some(raw)) = read_state(&target).await else {
            return RuleProposalSweep::default();
        };
        let text_cutoff_ms = now_ms - retention.journal_retention_days * DAY_MS;
        let drop_cutoff_ms = now_ms - retention.journal_max_age_days * DAY_MS;
        let mut kept: Vec<String> = Vec::new();
        let mut stripped = 0u64;
        let mut removed = 0u64;
        for line in raw.split('\n') {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Some(proposal) = parse_rule_proposal_line(trimmed) else {
                removed += 1;
                continue;
            };
            let Some(at) = crate::parse_instant(&proposal.at) else {
                removed += 1;
                continue;
            };
            if at < drop_cutoff_ms {
                removed += 1;
                continue;
            }
            if at < text_cutoff_ms
                && (proposal.target_hint.is_some() || proposal.suggested_rule.is_some())
            {
                kept.push(
                    serde_json::to_string(&redact_rule_proposal(&proposal)).unwrap_or_default(),
                );
                stripped += 1;
                continue;
            }
            kept.push(trimmed.to_owned());
        }
        if stripped == 0 && removed == 0 {
            return RuleProposalSweep::default();
        }
        let body = if kept.is_empty() {
            String::new()
        } else {
            format!("{}\n", kept.join("\n"))
        };
        let _ = atomic_write_file(&target, &body).await;
        RuleProposalSweep { stripped, removed }
    })
    .await
}

/// `eraseRuleProposalsFor`: a purged record's proposal loses its text.
pub async fn erase_rule_proposals_for(data_dir: &Path, target_keys: &[String]) -> u64 {
    if target_keys.is_empty() {
        return 0;
    }
    let target = rule_proposals_path(data_dir);
    let purged: Vec<&str> = target_keys.iter().map(String::as_str).collect();
    one_per_file(&target, || async {
        let Ok(Some(raw)) = read_state(&target).await else {
            return 0;
        };
        let mut kept: Vec<String> = Vec::new();
        let mut erased = 0u64;
        for line in raw.split('\n') {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let proposal = parse_rule_proposal_line(trimmed);
            let named = proposal
                .as_ref()
                .and_then(|proposal| proposal.target_key.as_deref())
                .is_some_and(|key| purged.contains(&key));
            match proposal {
                Some(proposal)
                    if named
                        && (proposal.target_hint.is_some()
                            || proposal.suggested_rule.is_some()) =>
                {
                    kept.push(
                        serde_json::to_string(&redact_rule_proposal(&proposal)).unwrap_or_default(),
                    );
                    erased += 1;
                }
                _ => kept.push(trimmed.to_owned()),
            }
        }
        if erased == 0 {
            return 0;
        }
        let body = if kept.is_empty() {
            String::new()
        } else {
            format!("{}\n", kept.join("\n"))
        };
        let _ = atomic_write_file(&target, &body).await;
        erased
    })
    .await
}

// ---------------------------------------------------------------------------
// The read model.
// ---------------------------------------------------------------------------

/// A request the read model refuses; the caller maps it to a 400.
#[derive(Clone, Debug, PartialEq)]
pub struct RuleProposalsError {
    pub message: String,
}

impl std::fmt::Display for RuleProposalsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// The request fields the page model reads; each is the raw wire value.
#[derive(Clone, Debug, Default)]
pub struct RuleProposalsRequest {
    pub namespace: Option<String>,
    pub since: Option<JsonValue>,
    pub until: Option<JsonValue>,
    pub limit: Option<JsonValue>,
    pub cursor: Option<JsonValue>,
}

/// The response shape.
#[derive(Clone, Debug, PartialEq)]
pub struct RuleProposalsResponse {
    pub namespaces: Vec<String>,
    pub proposals: Vec<RuleProposal>,
    pub total: u64,
    pub limit: u64,
    pub next_cursor: Option<String>,
    /// Whether retained text travelled: `admin` or `redacted`.
    pub text: &'static str,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct RuleProposalsCursor {
    key: String,
    scope: String,
}

fn digest24(value: &JsonValue) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.to_json_string().as_bytes());
    hex_lower(&hasher.finalize())[..24].to_owned()
}

fn invalid(message: impl Into<String>) -> RuleProposalsError {
    RuleProposalsError {
        message: message.into(),
    }
}

fn decode_cursor(
    raw: Option<&JsonValue>,
) -> Result<Option<RuleProposalsCursor>, RuleProposalsError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    match raw {
        JsonValue::String(text) if text.is_empty() => Ok(None),
        JsonValue::String(text) if text.len() <= 4096 => {
            let decoded = base64_url_decode(text)
                .ok()
                .and_then(|json| serde_json::from_str::<RuleProposalsCursor>(&json).ok());
            match decoded {
                Some(cursor) if !cursor.key.is_empty() && !cursor.scope.is_empty() => {
                    Ok(Some(cursor))
                }
                _ => Err(invalid("Invalid page cursor for these filters")),
            }
        }
        _ => Err(invalid("Invalid page cursor")),
    }
}

fn instant_of(name: &str, value: &JsonValue) -> Result<f64, RuleProposalsError> {
    if let JsonValue::String(text) = value
        && let Some(ms) = crate::parse_instant(text)
    {
        return Ok(ms);
    }
    Err(invalid(format!("{name} takes an ISO instant")))
}

fn proposal_key(proposal: &RuleProposal) -> String {
    format!("{}\u{0}{}", proposal.at, proposal.id)
}

/// The read model: scope filtering, time bounds, keyset paging and redaction.
pub fn page_rule_proposals(
    proposals: &[RuleProposal],
    request: &RuleProposalsRequest,
    namespaces: &[String],
    admin: bool,
) -> Result<RuleProposalsResponse, RuleProposalsError> {
    let namespace = request
        .namespace
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty());
    if let Some(namespace) = request.namespace.as_deref().map(str::trim)
        && (namespace.is_empty() || !namespaces.iter().any(|held| held == namespace))
    {
        return Err(invalid("Requested namespace is outside this read scope"));
    }
    let since = request
        .since
        .as_ref()
        .map(|value| instant_of("since", value))
        .transpose()?;
    let until = request
        .until
        .as_ref()
        .map(|value| instant_of("until", value))
        .transpose()?;
    if let (Some(since), Some(until)) = (since, until)
        && until < since
    {
        return Err(invalid("since must not be after until"));
    }

    let wanted: Vec<&str> = match namespace {
        Some(namespace) => vec![namespace],
        None => namespaces.iter().map(String::as_str).collect(),
    };
    let filtered: Vec<&RuleProposal> = proposals
        .iter()
        .filter(|proposal| {
            if !wanted.contains(&proposal.namespace.as_str()) {
                return false;
            }
            let Some(at) = crate::parse_instant(&proposal.at) else {
                return false;
            };
            if since.is_some_and(|since| at < since) {
                return false;
            }
            if until.is_some_and(|until| at > until) {
                return false;
            }
            true
        })
        .collect();

    let limit = match &request.limit {
        None => RULE_PROPOSAL_PAGE_DEFAULT,
        Some(value) => value.to_number(),
    };
    if !limit.is_finite() || limit.fract() != 0.0 || limit < 1.0 || limit > RULE_PROPOSAL_PAGE_MAX {
        return Err(invalid(format!(
            "limit must be an integer from 1 to {}",
            RULE_PROPOSAL_PAGE_MAX as u64
        )));
    }
    let limit = limit as u64;

    let scope = digest24(&JsonValue::Array(vec![
        JsonValue::Array(
            namespaces
                .iter()
                .map(|name| JsonValue::String(name.clone()))
                .collect(),
        ),
        namespace
            .map(|name| JsonValue::String(name.to_owned()))
            .unwrap_or(JsonValue::Null),
        since.map(JsonValue::Number).unwrap_or(JsonValue::Null),
        until.map(JsonValue::Number).unwrap_or(JsonValue::Null),
    ]));
    let cursor = decode_cursor(request.cursor.as_ref())?;
    if let Some(cursor) = &cursor
        && cursor.scope != scope
    {
        return Err(invalid("cursor does not match filters"));
    }

    let mut sorted: Vec<&RuleProposal> = filtered;
    sorted.sort_by(|left, right| {
        let left = proposal_key(left);
        let right = proposal_key(right);
        right.cmp(&left)
    });
    let remaining: Vec<&RuleProposal> = match &cursor {
        None => sorted.clone(),
        Some(cursor) => sorted
            .iter()
            .copied()
            .filter(|proposal| proposal_key(proposal) < cursor.key)
            .collect(),
    };
    let page: Vec<&RuleProposal> = remaining.iter().take(limit as usize).copied().collect();
    let next_cursor = match page.last() {
        Some(last) if remaining.len() > limit as usize => {
            let cursor = RuleProposalsCursor {
                key: proposal_key(last),
                scope: scope.clone(),
            };
            let json = serde_json::to_string(&cursor).unwrap_or_default();
            Some(base64_url_encode(json.as_bytes()))
        }
        _ => None,
    };
    Ok(RuleProposalsResponse {
        namespaces: namespaces.to_vec(),
        proposals: if admin {
            page.into_iter().cloned().collect()
        } else {
            page.iter()
                .map(|proposal| redact_rule_proposal(proposal))
                .collect()
        },
        total: sorted.len() as u64,
        limit,
        next_cursor,
        text: if admin { "admin" } else { "redacted" },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::correction_ledger::{CorrectionRecord, correction_id};

    fn detection(namespace: &str, hint: &str, at: &str, session: Option<&str>) -> CorrectionRecord {
        let mut event = crate::correction_ledger::CorrectionEvent {
            at: at.to_owned(),
            namespace: namespace.to_owned(),
            kind: "detected".to_owned(),
            trigger: "explicit-correction".to_owned(),
            polarity: Some("update".to_owned()),
            confidence: Some(0.85),
            token_id: None,
            session_key: session.map(str::to_owned),
            target_hint: Some(hint.to_owned()),
            superseded_id: None,
            successor_id: None,
            target_key: None,
            previous_status: None,
            previous: None,
            occurrences: None,
            proposal: None,
            reason: None,
            candidates: None,
        };
        let id = correction_id(&event);
        event.occurrences = Some(vec![]);
        let mut record = crate::correction_ledger::CorrectionRecord {
            id,
            at: event.at,
            namespace: event.namespace,
            kind: event.kind,
            trigger: event.trigger,
            polarity: event.polarity,
            confidence: event.confidence,
            token_id: None,
            session_key: event.session_key,
            target_hint: event.target_hint,
            superseded_id: None,
            successor_id: None,
            target_key: None,
            previous_status: None,
            previous: None,
            occurrences: None,
            proposal: None,
            reason: None,
            candidates: None,
        };
        record.occurrences = Some(vec![]);
        record
    }

    #[test]
    fn three_distinct_sightings_emit_one_stable_proposal() {
        let at = "2026-06-15T03:00:00.000Z";
        let now = crate::parse_instant(at).unwrap_or_default();
        let corrections = vec![
            detection("main", "the port", "2026-06-01T00:00:00.000Z", Some("s1")),
            detection("main", "the port", "2026-06-08T00:00:00.000Z", Some("s2")),
            detection("main", "the port", "2026-06-15T00:00:00.000Z", Some("s3")),
        ];
        let proposals = build_rule_proposals(&RuleProposalBuild {
            corrections: &corrections,
            namespace: None,
            now_ms: Some(now),
        });
        assert_eq!(proposals.len(), 1);
        assert_eq!(proposals[0].occurrence_count, 3);
        assert_eq!(proposals[0].target_hint.as_deref(), Some("the port"));
        // The id is stable for the same bucket.
        let again = build_rule_proposals(&RuleProposalBuild {
            corrections: &corrections,
            namespace: None,
            now_ms: Some(now),
        });
        assert_eq!(again[0].id, proposals[0].id);
    }

    #[test]
    fn a_same_session_replay_inside_the_window_is_not_a_second_sighting() {
        let now = crate::parse_instant("2026-06-15T00:00:00.000Z").unwrap_or_default();
        let corrections = vec![
            detection("main", "the port", "2026-06-14T23:59:50.000Z", Some("s1")),
            detection("main", "the port", "2026-06-14T23:59:55.000Z", Some("s1")),
        ];
        let proposals = build_rule_proposals(&RuleProposalBuild {
            corrections: &corrections,
            namespace: None,
            now_ms: Some(now),
        });
        assert!(
            proposals.is_empty(),
            "two sightings are below the threshold"
        );
    }

    #[test]
    fn the_read_model_pages_by_keyset_and_redacts() {
        let proposals = vec![
            RuleProposal {
                id: "rul_a".to_owned(),
                at: "2026-06-15T00:00:00.000Z".to_owned(),
                namespace: "main".to_owned(),
                target_key: Some("key".to_owned()),
                target_hint: Some("hint".to_owned()),
                occurrence_count: 3,
                sessions: Some(vec!["s1".to_owned()]),
                suggested_rule: Some("When hint, prefer: x".to_owned()),
                state: "proposed".to_owned(),
            },
            RuleProposal {
                id: "rul_b".to_owned(),
                at: "2026-06-14T00:00:00.000Z".to_owned(),
                namespace: "main".to_owned(),
                target_key: None,
                target_hint: None,
                occurrence_count: 4,
                sessions: None,
                suggested_rule: None,
                state: "proposed".to_owned(),
            },
        ];
        let request = RuleProposalsRequest {
            limit: Some(JsonValue::Number(1.0)),
            ..RuleProposalsRequest::default()
        };
        let namespaces = vec!["main".to_owned()];
        let page = page_rule_proposals(&proposals, &request, &namespaces, false)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(page.total, 2);
        assert_eq!(page.proposals.len(), 1);
        assert!(page.proposals[0].target_hint.is_none(), "redacted");
        assert_eq!(page.text, "redacted");
        let cursor = page.next_cursor.unwrap_or_else(|| panic!("a cursor"));
        let next = page_rule_proposals(
            &proposals,
            &RuleProposalsRequest {
                limit: Some(JsonValue::Number(10.0)),
                cursor: Some(JsonValue::String(cursor)),
                ..RuleProposalsRequest::default()
            },
            &namespaces,
            true,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(next.proposals.len(), 1);
        assert_eq!(next.proposals[0].id, "rul_b");
        assert_eq!(next.text, "admin");
        // The same cursor against other filters is refused.
        let refused = page_rule_proposals(
            &proposals,
            &RuleProposalsRequest {
                limit: Some(JsonValue::Number(10.0)),
                cursor: Some(JsonValue::String(base64_url_encode(
                    br#"{"key":"a","scope":"b"}"#,
                ))),
                ..RuleProposalsRequest::default()
            },
            &namespaces,
            false,
        );
        assert!(refused.is_err());
    }

    #[test]
    fn a_query_string_limit_pages_like_a_number() {
        let proposals = vec![RuleProposal {
            id: "rul_a".to_owned(),
            at: "2026-06-14T00:00:00.000Z".to_owned(),
            namespace: "main".to_owned(),
            target_key: None,
            target_hint: None,
            occurrence_count: 3,
            sessions: None,
            suggested_rule: None,
            state: "proposed".to_owned(),
        }];
        let namespaces = vec!["main".to_owned()];
        let page_with = |limit: &str| {
            page_rule_proposals(
                &proposals,
                &RuleProposalsRequest {
                    limit: Some(JsonValue::String(limit.to_owned())),
                    ..RuleProposalsRequest::default()
                },
                &namespaces,
                true,
            )
        };

        let page = page_with("5").unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(page.limit, 5);
        assert_eq!(page.proposals.len(), 1);

        assert!(page_with("0").is_err());
        assert!(page_with("abc").is_err());
    }
}

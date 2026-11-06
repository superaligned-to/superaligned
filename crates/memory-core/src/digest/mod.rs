//! The weekly review: one pure reduction over read models that already exist
//! (ported from `apps/server/src/digest.ts`).
//!
//! The service resolves the scope, reads the corpus, the journals and the three
//! ledgers, and runs the retained-text gate; this module classifies, counts and
//! caps, and performs no I/O. Nothing here is a second store: every number is a
//! projection of the same files the dedicated routes read.
//!
//! Windows are inclusive at both ends, matching `changes.ts`. `summarizeIngest`
//! wants a half-open window, so its `to` is shifted by one millisecond to name
//! the same range; the funnel and the corpus sections therefore describe one
//! window even though the two helpers spell its edge differently.
//!
//! The baseline is the equal-length stretch immediately before the window — the
//! previous week for the default window. It is not invented: every section that
//! says "this week" needs a "last week" to compare against, and the journal is
//! read unbounded, so both sides come from one read. An empty window therefore
//! reports a real quiet, not a missing denominator.
//!
//! Text: correction hints, model replacements and proposal rules are retained
//! text. They are selected here (so the service knows what it would expose and
//! can run the gate and its audit before any text is returned) and are emitted
//! only when the gate allowed them. Ledger and proposal text is administrative:
//! an admin sees it, and nobody else does — a scoped caller gets counts, ids and
//! outcomes while the text stays absent. A gate refusal redacts every text
//! field, including for admins.
//!
//! The input structs mirror the TypeScript type-only imports from five read
//! models. Each carries exactly the fields its section reads. The two value
//! imports it needs, the ingest funnel and the feedback aggregate, live beside it.

pub mod ingest_summary;
pub mod recall_feedback;

use crate::js_json::JsonValue;
use crate::types::MemoryFile;

use ingest_summary::{JournalEntry, TimeWindow, summarize_ingest};
use recall_feedback::{RecallFeedbackEntry, aggregate_recall_feedback};

pub const DIGEST_DEFAULT_WINDOW_MS: f64 = 7.0 * 86_400_000.0;
/// Items kept per ranked section; the totals are always full-window.
pub const DIGEST_ITEM_CAP: usize = 20;
/// Change events sampled into the digest; `changes.total` still covers the window.
pub const DIGEST_CHANGE_SAMPLE: u64 = 20;

/// Shared by the recurrence section and the coverage object, so both quote the same population.
pub const RECURRENCE_POPULATION: &str = "times a later extracted fact restated this claim; buffer dedupes and import re-runs are not counted";

const SUBJECT_KEYS: [&str; 4] = ["user", "agent", "world", "unknown"];
const CORRECTION_KINDS: [&str; 4] = ["detected", "applied", "unresolved", "undone"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DigestError {
    pub message: String,
}

impl DigestError {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for DigestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for DigestError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DigestPrincipal {
    pub token_id: String,
    pub admin: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DigestWindow {
    pub from: String,
    pub to: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DigestBounds {
    pub from: String,
    pub to: String,
    pub from_ms: f64,
    pub to_ms: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DigestLedgerDroppedAppends {
    pub corrections: u64,
    pub proposals: u64,
    pub feedback: u64,
}

/// The changes ledger as the digest forwards it: the window, the totals, the
/// sample events and the coverage object, all shaped by `changes.ts`. The
/// digest removes two members from a redacted sample and rewrites one coverage
/// member; it interprets nothing else.
#[derive(Clone, Debug, PartialEq)]
pub struct DigestChanges {
    pub window: DigestWindow,
    pub total: u64,
    pub totals: JsonValue,
    pub changes: Vec<JsonValue>,
    pub limit: u64,
    pub coverage: JsonValue,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CorrectionRecord {
    pub id: String,
    pub at: String,
    pub namespace: String,
    pub kind: String,
    pub token_id: Option<String>,
    pub polarity: Option<String>,
    pub superseded_id: Option<String>,
    pub successor_id: Option<String>,
    pub target_hint: Option<String>,
    pub proposal: Option<String>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RuleProposal {
    pub id: String,
    pub at: String,
    pub namespace: String,
    pub occurrence_count: u64,
    pub target_key: Option<String>,
    pub target_hint: Option<String>,
    pub suggested_rule: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DigestInput {
    pub principal: DigestPrincipal,
    /// The read scope's namespaces; the digest reduces exactly these.
    pub namespaces: Vec<String>,
    /// Absent means every namespace in `namespaces`.
    pub namespace: Option<String>,
    pub window: DigestWindow,
    pub memories: Vec<MemoryFile>,
    pub changes: DigestChanges,
    pub corrections: Vec<CorrectionRecord>,
    pub proposals: Vec<RuleProposal>,
    pub feedback: Vec<RecallFeedbackEntry>,
    pub journal: Vec<JournalEntry>,
    pub dropped_appends: u64,
    pub ledger_dropped_appends: DigestLedgerDroppedAppends,
    /// The gate allowed the selected text; false redacts every text field.
    pub text_allowed: bool,
}

/// One retained-text record the service must gate and audit before serving.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DigestTextExposure {
    pub id: String,
    /// The token that owns the text; absent for administrative reads.
    pub owner: Option<String>,
}

fn iso(ms: f64) -> Result<String, DigestError> {
    crate::iso_instant(ms).ok_or_else(|| DigestError::new("Invalid time value"))
}

fn parse_instant(at: &str) -> Option<f64> {
    crate::temporal::parse_instant(at)
}

fn instant_of(name: &str, value: Option<&str>) -> Result<f64, DigestError> {
    let Some(value) = value else {
        return Err(DigestError::new(format!("{name} takes an ISO instant")));
    };
    parse_instant(value).ok_or_else(|| DigestError::new(format!("{name} takes an ISO instant")))
}

/// The digest window: `since` defaults to seven days before `until`, `until` to
/// the caller's now. Both ends inclusive; a reversed pair is a bad request.
pub fn digest_window(
    now_ms: f64,
    since: Option<&str>,
    until: Option<&str>,
) -> Result<DigestBounds, DigestError> {
    if !now_ms.is_finite() {
        return Err(DigestError::new("now takes an ISO instant"));
    }
    let to_ms = match until {
        None => now_ms,
        Some(until) => instant_of("until", Some(until))?,
    };
    let from_ms = match since {
        None => to_ms - DIGEST_DEFAULT_WINDOW_MS,
        Some(since) => instant_of("since", Some(since))?,
    };
    if from_ms > to_ms {
        return Err(DigestError::new("since must not be after until"));
    }
    Ok(DigestBounds {
        from: iso(from_ms)?,
        to: iso(to_ms)?,
        from_ms,
        to_ms,
    })
}

/// The equal-length stretch abutting the window's start.
pub fn digest_baseline(from_ms: f64, to_ms: f64) -> Result<TimeWindow, DigestError> {
    Ok(TimeWindow {
        from: iso(from_ms - (to_ms - from_ms))?,
        to: iso(from_ms)?,
    })
}

fn parse_window(window: &DigestWindow) -> Result<DigestBounds, DigestError> {
    let from_ms = parse_instant(&window.from);
    let to_ms = parse_instant(&window.to);
    let (Some(from_ms), Some(to_ms)) = (from_ms, to_ms) else {
        return Err(DigestError::new("since must not be after until"));
    };
    if from_ms > to_ms {
        return Err(DigestError::new("since must not be after until"));
    }
    Ok(DigestBounds {
        from: window.from.clone(),
        to: window.to.clone(),
        from_ms,
        to_ms,
    })
}

fn wanted_namespaces(input: &DigestInput) -> Vec<String> {
    match &input.namespace {
        None => input.namespaces.clone(),
        Some(namespace) => vec![namespace.clone()],
    }
}

fn in_window(bounds: &DigestBounds, at: &str) -> bool {
    parse_instant(at).is_some_and(|ms| ms >= bounds.from_ms && ms <= bounds.to_ms)
}

/// The records that would carry text if the gate allows it. Ledger hints,
/// replacements and proposal rules are administrative, so a scoped caller
/// selects nothing; the service runs its budget and audit over an admin's list
/// before `build_digest` is called, and the reducer then emits exactly what this
/// selected.
pub fn digest_text_exposures(input: &DigestInput) -> Result<Vec<DigestTextExposure>, DigestError> {
    let bounds = parse_window(&input.window)?;
    let wanted = wanted_namespaces(input);
    let mut exposures: Vec<DigestTextExposure> = Vec::new();
    if !input.principal.admin {
        return Ok(exposures);
    }
    for record in &input.corrections {
        if !wanted.contains(&record.namespace) || !in_window(&bounds, &record.at) {
            continue;
        }
        if record.target_hint.is_none() && record.proposal.is_none() {
            continue;
        }
        exposures.push(DigestTextExposure {
            id: record.id.clone(),
            owner: record.token_id.clone(),
        });
    }
    for proposal in &input.proposals {
        // A proposal aggregates a namespace, so it has no single owner to
        // expose it to; its hint and derived rule are administrative text only.
        if !wanted.contains(&proposal.namespace) || !in_window(&bounds, &proposal.at) {
            continue;
        }
        if proposal.target_hint.is_none() && proposal.suggested_rule.is_none() {
            continue;
        }
        exposures.push(DigestTextExposure {
            id: proposal.id.clone(),
            owner: None,
        });
    }
    Ok(exposures)
}

/// `at` descending, then `id` ascending.
fn by_at_desc(a_at: &str, a_id: &str, b_at: &str, b_id: &str) -> std::cmp::Ordering {
    b_at.cmp(a_at).then_with(|| a_id.cmp(b_id))
}

fn without_change_text(event: &JsonValue) -> JsonValue {
    let mut out = JsonValue::Object(Vec::new());
    if let Some(entries) = event.as_object() {
        for (key, value) in entries {
            if key == "hint" || key == "reason" {
                continue;
            }
            out.object_insert(key.clone(), value.clone());
        }
    }
    out
}

fn new_memories_of(created: &[&MemoryFile]) -> JsonValue {
    let mut categories: Vec<(String, f64)> = Vec::new();
    let mut subjects: Vec<(String, f64)> = SUBJECT_KEYS
        .iter()
        .map(|key| ((*key).to_owned(), 0.0))
        .collect();
    let mut with_subject = 0.0f64;
    for file in created {
        let category = file
            .frontmatter
            .get("category")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_owned();
        match categories.iter_mut().find(|(name, _)| *name == category) {
            Some((_, count)) => *count += 1.0,
            None => categories.push((category, 1.0)),
        }
        match file.frontmatter.get("subject").and_then(JsonValue::as_str) {
            None | Some("unknown") => {
                if let Some((_, count)) = subjects.iter_mut().find(|(name, _)| name == "unknown") {
                    *count += 1.0;
                }
            }
            Some(subject) => {
                if let Some((_, count)) = subjects.iter_mut().find(|(name, _)| name == subject) {
                    *count += 1.0;
                } else {
                    subjects.push((subject.to_owned(), 1.0));
                }
                with_subject += 1.0;
            }
        }
    }
    let total = created.len() as f64;
    let mut by_category: Vec<(String, f64)> = categories;
    by_category.sort_by(|(a_category, a_count), (b_category, b_count)| {
        b_count
            .partial_cmp(a_count)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a_category.cmp(b_category))
    });

    let mut out = JsonValue::Object(Vec::new());
    out.object_insert("total", JsonValue::Number(total));
    out.object_insert(
        "byCategory",
        JsonValue::Array(
            by_category
                .into_iter()
                .map(|(category, count)| {
                    let mut entry = JsonValue::Object(Vec::new());
                    entry.object_insert("category", JsonValue::String(category));
                    entry.object_insert("count", JsonValue::Number(count));
                    entry
                })
                .collect(),
        ),
    );
    out.object_insert(
        "bySubject",
        JsonValue::Array(
            subjects
                .into_iter()
                .map(|(subject, count)| {
                    let mut entry = JsonValue::Object(Vec::new());
                    entry.object_insert("subject", JsonValue::String(subject));
                    entry.object_insert("count", JsonValue::Number(count));
                    entry
                })
                .collect(),
        ),
    );
    let mut fill = JsonValue::Object(Vec::new());
    fill.object_insert("withSubject", JsonValue::Number(with_subject));
    fill.object_insert("total", JsonValue::Number(total));
    fill.object_insert(
        "pct",
        JsonValue::Number(if total == 0.0 {
            0.0
        } else {
            (with_subject / total) * 100.0
        }),
    );
    out.object_insert("subjectFillRate", fill);
    out
}

fn recurrence_of(input: &DigestInput, wanted: &[String]) -> JsonValue {
    let mut items: Vec<(String, String, String, f64, String, String)> = Vec::new();
    for file in &input.memories {
        let namespace = file
            .frontmatter
            .get("namespace")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        if !wanted.iter().any(|name| name == namespace) {
            continue;
        }
        let Some(recurrence) = file.frontmatter.get("recurrence") else {
            continue;
        };
        let count = recurrence
            .get("count")
            .and_then(JsonValue::as_f64)
            .unwrap_or(f64::NAN);
        items.push((
            file.frontmatter.id().unwrap_or_default().to_owned(),
            namespace.to_owned(),
            file.frontmatter
                .get("category")
                .and_then(JsonValue::as_str)
                .unwrap_or_default()
                .to_owned(),
            count,
            recurrence
                .get("firstSeen")
                .and_then(JsonValue::as_str)
                .unwrap_or_default()
                .to_owned(),
            recurrence
                .get("lastSeen")
                .and_then(JsonValue::as_str)
                .unwrap_or_default()
                .to_owned(),
        ));
    }
    items.retain(|(_, _, _, count, _, _)| count.is_finite() && *count > 0.0);
    items.sort_by(|a, b| {
        b.3.partial_cmp(&a.3)
            .unwrap_or(std::cmp::Ordering::Equal)
            // A later lastSeen sorts first.
            .then_with(|| b.5.cmp(&a.5))
            .then_with(|| a.0.cmp(&b.0))
    });
    items.truncate(DIGEST_ITEM_CAP);

    let mut out = JsonValue::Object(Vec::new());
    out.object_insert(
        "population",
        JsonValue::String(RECURRENCE_POPULATION.to_owned()),
    );
    out.object_insert("lifetime", JsonValue::Bool(true));
    out.object_insert(
        "items",
        JsonValue::Array(
            items
                .into_iter()
                .map(|(id, namespace, category, count, first_seen, last_seen)| {
                    let mut entry = JsonValue::Object(Vec::new());
                    entry.object_insert("id", JsonValue::String(id));
                    entry.object_insert("namespace", JsonValue::String(namespace));
                    entry.object_insert("category", JsonValue::String(category));
                    entry.object_insert("count", JsonValue::Number(count));
                    entry.object_insert("firstSeen", JsonValue::String(first_seen));
                    entry.object_insert("lastSeen", JsonValue::String(last_seen));
                    entry
                })
                .collect(),
        ),
    );
    out
}

fn corrections_of(input: &DigestInput, wanted: &[String], bounds: &DigestBounds) -> JsonValue {
    let records: Vec<&CorrectionRecord> = input
        .corrections
        .iter()
        .filter(|record| wanted.contains(&record.namespace) && in_window(bounds, &record.at))
        .collect();
    let mut counts: Vec<(String, f64)> = CORRECTION_KINDS
        .iter()
        .map(|kind| ((*kind).to_owned(), 0.0))
        .collect();
    for record in &records {
        if let Some((_, count)) = counts.iter_mut().find(|(kind, _)| *kind == record.kind) {
            *count += 1.0;
        }
    }
    let visible = input.text_allowed && input.principal.admin;
    let mut sorted: Vec<&CorrectionRecord> = records.clone();
    sorted.sort_by(|a, b| by_at_desc(&a.at, &a.id, &b.at, &b.id));
    let items: Vec<JsonValue> = sorted
        .into_iter()
        .take(DIGEST_ITEM_CAP)
        .map(|record| {
            let mut entry = JsonValue::Object(Vec::new());
            entry.object_insert("id", JsonValue::String(record.id.clone()));
            entry.object_insert("kind", JsonValue::String(record.kind.clone()));
            entry.object_insert("at", JsonValue::String(record.at.clone()));
            entry.object_insert(
                "owned",
                JsonValue::Bool(
                    record.token_id.as_deref() == Some(input.principal.token_id.as_str()),
                ),
            );
            if let Some(polarity) = &record.polarity {
                entry.object_insert("polarity", JsonValue::String(polarity.clone()));
            }
            if let Some(memory_id) = &record.superseded_id {
                entry.object_insert("memoryId", JsonValue::String(memory_id.clone()));
            }
            if let Some(successor_id) = &record.successor_id {
                entry.object_insert("successorId", JsonValue::String(successor_id.clone()));
            }
            if visible {
                if let Some(hint) = &record.target_hint {
                    entry.object_insert("hint", JsonValue::String(hint.clone()));
                }
                if let Some(proposal) = &record.proposal {
                    entry.object_insert("proposal", JsonValue::String(proposal.clone()));
                }
                if let Some(reason) = &record.reason {
                    entry.object_insert("reason", JsonValue::String(reason.clone()));
                }
            }
            entry
        })
        .collect();

    let mut out = JsonValue::Object(Vec::new());
    for (kind, count) in &counts {
        out.object_insert(kind.clone(), JsonValue::Number(*count));
    }
    out.object_insert("total", JsonValue::Number(records.len() as f64));
    out.object_insert("items", JsonValue::Array(items));
    out
}

fn proposals_of(input: &DigestInput, wanted: &[String], bounds: &DigestBounds) -> JsonValue {
    let proposals: Vec<&RuleProposal> = input
        .proposals
        .iter()
        .filter(|proposal| wanted.contains(&proposal.namespace) && in_window(bounds, &proposal.at))
        .collect();
    let visible = input.text_allowed && input.principal.admin;
    let mut sorted: Vec<&RuleProposal> = proposals.clone();
    sorted.sort_by(|a, b| by_at_desc(&a.at, &a.id, &b.at, &b.id));
    let items: Vec<JsonValue> = sorted
        .into_iter()
        .take(DIGEST_ITEM_CAP)
        .map(|proposal| {
            let mut entry = JsonValue::Object(Vec::new());
            entry.object_insert("id", JsonValue::String(proposal.id.clone()));
            entry.object_insert("at", JsonValue::String(proposal.at.clone()));
            entry.object_insert(
                "occurrenceCount",
                JsonValue::Number(proposal.occurrence_count as f64),
            );
            if let Some(target_key) = &proposal.target_key {
                entry.object_insert("targetKey", JsonValue::String(target_key.clone()));
            }
            if visible {
                if let Some(hint) = &proposal.target_hint {
                    entry.object_insert("targetHint", JsonValue::String(hint.clone()));
                }
                if let Some(rule) = &proposal.suggested_rule {
                    entry.object_insert("suggestedRule", JsonValue::String(rule.clone()));
                }
            }
            entry
        })
        .collect();

    let mut out = JsonValue::Object(Vec::new());
    out.object_insert("total", JsonValue::Number(proposals.len() as f64));
    out.object_insert(
        "occurrences",
        JsonValue::Number(
            proposals
                .iter()
                .map(|proposal| proposal.occurrence_count as f64)
                .sum(),
        ),
    );
    out.object_insert("items", JsonValue::Array(items));
    out
}

fn coverage_of(input: &DigestInput, baseline: &TimeWindow, changes: &JsonValue) -> JsonValue {
    let mut out = JsonValue::Object(Vec::new());
    out.object_insert("journalWindowBounded", JsonValue::Bool(false));
    out.object_insert("expiredLinesExcluded", JsonValue::Bool(true));
    out.object_insert("purgedMemoriesExcluded", JsonValue::Bool(true));
    out.object_insert("historicalRecordsReadAsNew", JsonValue::Bool(true));
    out.object_insert("recurrenceStartsAtDeploy", JsonValue::Bool(true));
    out.object_insert(
        "recurrencePopulation",
        JsonValue::String(RECURRENCE_POPULATION.to_owned()),
    );
    let mut baseline_value = JsonValue::Object(Vec::new());
    baseline_value.object_insert("from", JsonValue::String(baseline.from.clone()));
    baseline_value.object_insert("to", JsonValue::String(baseline.to.clone()));
    out.object_insert("baseline", baseline_value);
    out.object_insert("changes", changes.clone());
    let mut dropped = JsonValue::Object(Vec::new());
    dropped.object_insert(
        "corrections",
        JsonValue::Number(input.ledger_dropped_appends.corrections as f64),
    );
    dropped.object_insert(
        "proposals",
        JsonValue::Number(input.ledger_dropped_appends.proposals as f64),
    );
    dropped.object_insert(
        "feedback",
        JsonValue::Number(input.ledger_dropped_appends.feedback as f64),
    );
    out.object_insert("ledgerDroppedAppends", dropped);
    out
}

/// The whole reduction. Fails only where `parse_window` fails: a window the
/// caller could not have parsed.
pub fn build_digest(input: &DigestInput) -> Result<JsonValue, DigestError> {
    let bounds = parse_window(&input.window)?;
    let wanted = wanted_namespaces(input);
    let in_scope = |namespace: &str| wanted.iter().any(|name| name == namespace);

    let fresh: Vec<&MemoryFile> = input
        .memories
        .iter()
        .filter(|file| {
            in_scope(
                file.frontmatter
                    .get("namespace")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default(),
            ) && in_window(
                &bounds,
                file.frontmatter
                    .get("created")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default(),
            )
        })
        .collect();

    let scoped: Vec<&MemoryFile> = input
        .memories
        .iter()
        .filter(|file| {
            in_scope(
                file.frontmatter
                    .get("namespace")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default(),
            )
        })
        .collect();
    let feedback_entries: Vec<RecallFeedbackEntry> = input
        .feedback
        .iter()
        .filter(|entry| in_scope(&entry.namespace) && in_window(&bounds, &entry.at))
        .cloned()
        .collect();
    let scope_ids: std::collections::BTreeSet<String> = scoped
        .iter()
        .filter_map(|file| file.frontmatter.id().map(str::to_owned))
        .collect();
    let aggregate = aggregate_recall_feedback(&feedback_entries, &scope_ids);

    let baseline = digest_baseline(bounds.from_ms, bounds.to_ms)?;
    let ingest = summarize_ingest(&ingest_summary::SummaryInput {
        entries: input.journal.clone(),
        // +1ms: the digest's window is inclusive at both ends, the summary's is
        // not.
        window: TimeWindow {
            from: bounds.from.clone(),
            to: iso(bounds.to_ms + 1.0)?,
        },
        baseline: baseline.clone(),
        dropped_appends: input.dropped_appends as f64,
    });
    let refusals: Vec<(&str, f64)> = ingest_summary::REJECT_REASONS
        .iter()
        .map(|reason| {
            let count = ingest
                .rejected
                .iter()
                .find(|(name, _)| name == reason)
                .map_or(0.0, |(_, count)| *count);
            (*reason, count)
        })
        .filter(|(_, count)| *count > 0.0)
        .collect();

    let text = if input.text_allowed && input.principal.admin {
        "admin"
    } else {
        "redacted"
    };
    // Hints were stripped from the sample when the gate refused, so the
    // coverage must not claim an admin saw them.
    let changes_coverage = if input.text_allowed {
        input.changes.coverage.clone()
    } else {
        let mut redacted = input.changes.coverage.clone();
        redacted.object_insert("ledgerHints", JsonValue::String("redacted".to_owned()));
        redacted
    };
    let sample: Vec<JsonValue> = if input.text_allowed {
        input.changes.changes.clone()
    } else {
        input
            .changes
            .changes
            .iter()
            .map(without_change_text)
            .collect()
    };

    let mut out = JsonValue::Object(Vec::new());
    out.object_insert(
        "namespace",
        JsonValue::String(
            input
                .namespace
                .clone()
                .unwrap_or_else(|| input.namespaces.first().cloned().unwrap_or_default()),
        ),
    );
    out.object_insert(
        "namespaces",
        JsonValue::Array(
            input
                .namespaces
                .iter()
                .map(|namespace| JsonValue::String(namespace.clone()))
                .collect(),
        ),
    );
    let mut window = JsonValue::Object(Vec::new());
    window.object_insert("from", JsonValue::String(bounds.from.clone()));
    window.object_insert("to", JsonValue::String(bounds.to.clone()));
    out.object_insert("window", window);
    let mut scope = JsonValue::Object(Vec::new());
    scope.object_insert("counts", JsonValue::String("namespace".to_owned()));
    scope.object_insert("text", JsonValue::String(text.to_owned()));
    out.object_insert("scope", scope);
    out.object_insert("newMemories", new_memories_of(&fresh));
    let mut changes = JsonValue::Object(Vec::new());
    let mut changes_window = JsonValue::Object(Vec::new());
    changes_window.object_insert("from", JsonValue::String(input.changes.window.from.clone()));
    changes_window.object_insert("to", JsonValue::String(input.changes.window.to.clone()));
    changes.object_insert("window", changes_window);
    changes.object_insert("total", JsonValue::Number(input.changes.total as f64));
    changes.object_insert("totals", input.changes.totals.clone());
    changes.object_insert("sample", JsonValue::Array(sample));
    changes.object_insert(
        "truncated",
        JsonValue::Bool(input.changes.total as usize > input.changes.changes.len()),
    );
    changes.object_insert("limit", JsonValue::Number(input.changes.limit as f64));
    changes.object_insert("coverage", changes_coverage.clone());
    out.object_insert("changes", changes);
    out.object_insert("recurrence", recurrence_of(input, &wanted));
    out.object_insert("corrections", corrections_of(input, &wanted, &bounds));
    out.object_insert("proposals", proposals_of(input, &wanted, &bounds));
    let mut feedback = JsonValue::Object(Vec::new());
    feedback.object_insert("used", JsonValue::Number(aggregate.used as f64));
    feedback.object_insert("irrelevant", JsonValue::Number(aggregate.irrelevant as f64));
    feedback.object_insert("wrong", JsonValue::Number(aggregate.wrong as f64));
    feedback.object_insert("total", JsonValue::Number(aggregate.total as f64));
    feedback.object_insert("records", JsonValue::Number(aggregate.records as f64));
    feedback.object_insert("memories", JsonValue::Number(aggregate.memories as f64));
    out.object_insert("feedback", feedback);
    out.object_insert(
        "bufferDedupes",
        JsonValue::Number(
            ingest
                .buffer_verdicts
                .iter()
                .find(|(verdict, _)| verdict == "deduped")
                .map_or(0.0, |(_, count)| *count),
        ),
    );
    out.object_insert(
        "refusals",
        JsonValue::Array(
            refusals
                .iter()
                .map(|(reason, count)| {
                    let mut entry = JsonValue::Object(Vec::new());
                    entry.object_insert("reason", JsonValue::String((*reason).to_owned()));
                    entry.object_insert("count", JsonValue::Number(*count));
                    entry
                })
                .collect(),
        ),
    );
    out.object_insert(
        "refusalsTotal",
        JsonValue::Number(refusals.iter().map(|(_, count)| *count).sum()),
    );
    out.object_insert("ingest", ingest.to_json());
    out.object_insert("coverage", coverage_of(input, &baseline, &changes_coverage));
    Ok(out)
}

#[cfg(test)]
mod tests;

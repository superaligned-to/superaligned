use memory_core::access::AccessContext;
use memory_core::digest::ingest_summary::JournalEntry as SummaryEntry;
use memory_core::digest::recall_feedback::{RecallFeedbackEntry as CoreFeedback, RecallVerdict};
use memory_core::digest::{
    CorrectionRecord as DigestCorrection, DigestChanges, DigestInput, DigestLedgerDroppedAppends,
    DigestPrincipal, DigestWindow, RuleProposal as DigestProposal, build_digest, digest_window,
};
use memory_core::js_json::JsonValue;
use memory_core::temporal::parse_instant;
use memory_store::port::StorageLike;

use crate::admin::changes::{ChangesInput, ChangesRequest, build_changes};
use crate::correction_ledger::{read_corrections, read_dropped_correction_appends};
use crate::fault::Fault;
use crate::ingest_journal::{read_dropped_appends, read_journal};
use crate::recall_feedback::{read_recall_feedback, read_recall_feedback_dropped};
use crate::request_filters::request_text;
use crate::rule_proposals::{read_rule_proposals, read_rule_proposals_dropped};

use super::MemoryService;

const DIGEST_CHANGE_SAMPLE: f64 = 20.0;

fn parts_of(changes: &JsonValue) -> Option<DigestChanges> {
    let window = changes.get("window")?;
    Some(DigestChanges {
        window: DigestWindow {
            from: window.get("from")?.as_str()?.to_owned(),
            to: window.get("to")?.as_str()?.to_owned(),
        },
        total: changes.get("total")?.as_f64()? as u64,
        totals: changes.get("totals")?.clone(),
        changes: changes.get("changes")?.as_array()?.to_vec(),
        limit: changes.get("limit")?.as_f64()? as u64,
        coverage: changes.get("coverage")?.clone(),
    })
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn digest(
        &self,
        access: &AccessContext<'_>,
        namespace: Option<&JsonValue>,
        since: Option<&str>,
        until: Option<&str>,
    ) -> Result<JsonValue, Fault> {
        let namespace = request_text("namespace", namespace)?;
        if let Some(ns) = &namespace
            && !access.can_read(ns)
        {
            return Err(Fault::range(
                "Requested namespace is outside this read scope",
            ));
        }
        let now = self.now();
        let now_ms = parse_instant(&now).unwrap_or(f64::NAN);
        let bounds = digest_window(now_ms, since, until).map_err(|e| Fault::range(e.message))?;
        let scan: Vec<String> = match &namespace {
            Some(ns) => vec![ns.clone()],
            None => access.read_namespaces.to_vec(),
        };
        let mut memories = Vec::new();
        for ns in &scan {
            memories.extend(self.storage.read_all_memories(Some(ns)).await?);
        }
        let corrections = read_corrections(&self.data_dir).await?;
        let proposals = read_rule_proposals(&self.data_dir).await?;
        let feedback = read_recall_feedback(&self.data_dir).await?;
        let ledger_dropped = DigestLedgerDroppedAppends {
            corrections: read_dropped_correction_appends(&self.data_dir).await as u64,
            proposals: read_rule_proposals_dropped(&self.data_dir).await?,
            feedback: read_recall_feedback_dropped(&self.data_dir).await?,
        };
        let mut journal: Vec<SummaryEntry> = Vec::new();
        let mut dropped = 0.0;
        for ns in &scan {
            for entry in read_journal(&self.data_dir, ns, usize::MAX).await? {
                journal.push(SummaryEntry {
                    at: entry.at,
                    stage: entry.stage,
                    verdict: entry.verdict,
                    facts: entry.facts.map(|n| n as f64),
                    error: entry.error.map(JsonValue::String),
                });
            }
            dropped += read_dropped_appends(&self.data_dir, ns).await?;
        }
        let changes_json = build_changes(
            &ChangesInput {
                memories: &memories,
                corrections: &corrections,
                namespaces: access.read_namespaces,
                namespace: namespace.as_deref(),
                token_id: access.token_id,
                admin: access.capabilities.admin,
                now: &now,
            },
            &ChangesRequest {
                since: Some(bounds.from.clone()),
                until: Some(bounds.to.clone()),
                limit: Some(JsonValue::Number(DIGEST_CHANGE_SAMPLE)),
                cursor: None,
            },
        )
        .map_err(|e| Fault::range(e.message()))?;
        let changes = parts_of(&changes_json)
            .ok_or_else(|| Fault::internal("the changes ledger has an unexpected shape"))?;
        let input = DigestInput {
            principal: DigestPrincipal {
                token_id: access.token_id.to_owned(),
                admin: access.capabilities.admin,
            },
            namespaces: access.read_namespaces.to_vec(),
            namespace: namespace.clone(),
            window: DigestWindow {
                from: bounds.from.clone(),
                to: bounds.to.clone(),
            },
            memories,
            changes,
            corrections: corrections
                .iter()
                .map(|c| DigestCorrection {
                    id: c.id.clone(),
                    at: c.at.clone(),
                    namespace: c.namespace.clone(),
                    kind: c.kind.clone(),
                    token_id: c.token_id.clone(),
                    polarity: c.polarity.clone(),
                    superseded_id: c.superseded_id.clone(),
                    successor_id: c.successor_id.clone(),
                    target_hint: c.target_hint.clone(),
                    proposal: c.proposal.clone(),
                    reason: c.reason.clone(),
                })
                .collect(),
            proposals: proposals
                .iter()
                .map(|p| DigestProposal {
                    id: p.id.clone(),
                    at: p.at.clone(),
                    namespace: p.namespace.clone(),
                    occurrence_count: p.occurrence_count,
                    target_key: p.target_key.clone(),
                    target_hint: p.target_hint.clone(),
                    suggested_rule: p.suggested_rule.clone(),
                })
                .collect(),
            feedback: feedback
                .into_iter()
                .filter_map(|e| {
                    Some(CoreFeedback {
                        at: e.at,
                        namespace: e.namespace,
                        memory_ids: e.memory_ids,
                        verdict: RecallVerdict::parse(&e.verdict)?,
                    })
                })
                .collect(),
            journal,
            dropped_appends: dropped as u64,
            ledger_dropped_appends: ledger_dropped,
            text_allowed: true,
        };
        build_digest(&input).map_err(|e| Fault::range(e.message))
    }
}

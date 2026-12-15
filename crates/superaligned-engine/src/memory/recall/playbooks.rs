use std::collections::HashSet;

use crate::core::entity_alias::AliasTable;
use crate::core::rank::canonical_workspace;
use crate::core::search::bm25::{is_acknowledgement_prompt, query_terms};
use crate::memory::ctxpack::estimate_tokens;
use crate::memory::recall::RecallRequest;
use crate::service::service::playbooks::{CompositeIndex, IndexedPlaybook, is_playbook_noise};

const MAX_RECALL_PLAYBOOKS: usize = 2;
const SECOND_SLOT_MIN_RATIO: f64 = 0.78;
const BLOCK_SEPARATOR: &str = "\n\n---\n\n";

struct ScoredPlaybook<'a> {
    pb: &'a IndexedPlaybook,
    score: f64,
}

#[derive(Default)]
pub(crate) struct PlannedPlaybooks<'a> {
    pub selected: Vec<&'a IndexedPlaybook>,
    pub context_block: String,
    pub reserved_chars: usize,
    pub reserved_tokens: usize,
    pub truncated: bool,
}

fn term_idf(active_docs: usize, df: usize) -> f64 {
    let n_eff = active_docs.max(3) as f64;
    let df_eff = df as f64;
    (1.0 + (n_eff + 1.0) / (df_eff + 1.0)).ln()
}

fn score_indexed_playbook(
    index: &CompositeIndex,
    pb: &IndexedPlaybook,
    prompt_trimmed_lower: &str,
    raw_q_terms: &[String],
    target_ws: Option<&str>,
    aliases: Option<&AliasTable>,
) -> Option<f64> {
    let exact_name = !pb.name_lower.is_empty() && prompt_trimmed_lower == pb.name_lower;
    if raw_q_terms.len() < 2 && !exact_name {
        return None;
    }

    let alias_ws_terms: Option<HashSet<String>> = aliases.and_then(|table| {
        let raw_ws = pb.workspace.as_deref()?;
        let norm = canonical_workspace(raw_ws, Some(table));
        if norm.is_empty() {
            return None;
        }
        Some(query_terms(&norm).into_iter().collect())
    });
    let is_ws_term = |term: &str| {
        pb.workspace_terms.contains(term)
            || alias_ws_terms
                .as_ref()
                .is_some_and(|terms| terms.contains(term))
    };

    let mut meaningful_non_ws = 0usize;
    let mut total_meaningful_idf = 0.0_f64;
    let mut header_hits = 0usize;
    let mut step_only_hits = 0usize;
    let mut header_idf = 0.0_f64;
    let mut step_only_idf = 0.0_f64;

    for term in raw_q_terms {
        if is_ws_term(term) || is_playbook_noise(term) {
            continue;
        }
        meaningful_non_ws += 1;
        let df = index.doc_freq.get(term).copied().unwrap_or(0);
        let idf = term_idf(index.active_doc_count, df);
        total_meaningful_idf += idf;
        if pb.header_terms.contains(term) {
            header_hits += 1;
            header_idf += idf;
        } else if pb.step_terms.contains(term) {
            step_only_hits += 1;
            step_only_idf += idf;
        }
    }

    let domain_hits = header_hits + step_only_hits;
    let coverage = if meaningful_non_ws > 0 {
        domain_hits as f64 / meaningful_non_ws as f64
    } else {
        0.0
    };
    let idf_coverage = if total_meaningful_idf > 0.0 {
        (header_idf + step_only_idf) / total_meaningful_idf
    } else {
        0.0
    };

    let passed = exact_name
        || (header_hits >= 1
            && domain_hits >= 2
            && ((coverage >= 0.35 && idf_coverage >= 0.35)
                || (header_hits >= 2 && coverage >= 0.25 && idf_coverage >= 0.25)));
    if !passed {
        return None;
    }

    let mut score = if total_meaningful_idf > 0.0 {
        (header_idf * 2.5 + step_only_idf) / total_meaningful_idf
    } else {
        0.0
    };
    if exact_name {
        score = score.max(3.0);
    }

    if let (Some(target), Some(pb_ws)) = (target_ws, pb.workspace.as_deref()) {
        let norm_ws = canonical_workspace(pb_ws, aliases);
        if !norm_ws.is_empty() && norm_ws == target {
            score *= 1.3;
        }
    }

    if pb.lifecycle == "stale" {
        score *= 0.65;
    } else {
        let boost = 1.0 + 0.15 * ((pb.success_count.max(0) as f64) + 1.0).ln();
        score *= boost;
    }

    Some(score)
}

pub(crate) fn plan_playbooks<'a>(
    index: Option<&'a CompositeIndex>,
    rreq: &RecallRequest,
    aliases: Option<&AliasTable>,
    include_playbooks: Option<bool>,
    has_flat_memories: bool,
) -> PlannedPlaybooks<'a> {
    if include_playbooks == Some(false) {
        return PlannedPlaybooks::default();
    }
    let Some(index) = index else {
        return PlannedPlaybooks::default();
    };
    if index.playbooks.is_empty() || is_acknowledgement_prompt(&rreq.prompt) {
        return PlannedPlaybooks::default();
    }
    let raw_q_terms = query_terms(&rreq.prompt);
    if raw_q_terms.is_empty() {
        return PlannedPlaybooks::default();
    }
    let prompt_trimmed_lower = rreq.prompt.trim().to_ascii_lowercase();

    let target_ws = rreq
        .workspace
        .as_deref()
        .map(|w| canonical_workspace(w, aliases))
        .filter(|s| !s.is_empty());

    let mut scored: Vec<ScoredPlaybook<'a>> = Vec::new();
    for pb in &index.playbooks {
        if pb.lifecycle == "dormant" {
            continue;
        }
        if rreq.strict_workspace
            && let Some(target) = target_ws.as_deref()
            && let Some(pb_ws) = pb.workspace.as_deref()
        {
            let norm = canonical_workspace(pb_ws, aliases);
            if !norm.is_empty() && norm != target {
                continue;
            }
        }
        if let Some(score) = score_indexed_playbook(
            index,
            pb,
            &prompt_trimmed_lower,
            &raw_q_terms,
            target_ws.as_deref(),
            aliases,
        ) {
            scored.push(ScoredPlaybook { pb, score });
        }
    }
    if scored.is_empty() {
        return PlannedPlaybooks::default();
    }

    scored.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| (a.pb.lifecycle != "active").cmp(&(b.pb.lifecycle != "active")))
            .then_with(|| b.pb.success_count.cmp(&a.pb.success_count))
            .then_with(|| a.pb.root.id.cmp(&b.pb.root.id))
    });

    let mut winners: Vec<&'a IndexedPlaybook> = Vec::with_capacity(MAX_RECALL_PLAYBOOKS);
    let mut iter = scored.into_iter();
    if let Some(first) = iter.next() {
        let top_score = first.score;
        winners.push(first.pb);
        for candidate in iter {
            if winners.len() >= MAX_RECALL_PLAYBOOKS {
                break;
            }
            if candidate.score >= top_score * SECOND_SLOT_MIN_RATIO {
                winners.push(candidate.pb);
            }
        }
    }

    let total_budget_chars = usize::try_from(rreq.budget_chars.max(0)).unwrap_or(0);
    let total_budget_tokens = usize::try_from(rreq.budget_tokens.max(0)).unwrap_or(0);
    let (cap_chars, cap_tokens) = if has_flat_memories {
        let half_chars = total_budget_chars / 2;
        let small_floor_chars = total_budget_chars.saturating_mul(4) / 5;
        let half_tokens = total_budget_tokens / 2;
        let small_floor_tokens = total_budget_tokens.saturating_mul(4) / 5;
        (
            half_chars.max(small_floor_chars.min(2_000)),
            half_tokens.max(small_floor_tokens.min(500)),
        )
    } else {
        (total_budget_chars, total_budget_tokens)
    };

    let mut selected: Vec<&'a IndexedPlaybook> = Vec::with_capacity(winners.len());
    let mut context_block = String::new();
    let mut truncated = false;

    for pb in winners {
        let candidate = if context_block.is_empty() {
            pb.rendered_block.clone()
        } else {
            format!("{context_block}{BLOCK_SEPARATOR}{}", pb.rendered_block)
        };
        let chars_ok = candidate.chars().count() <= cap_chars;
        let tokens_ok = estimate_tokens(&candidate) <= cap_tokens;
        if chars_ok && tokens_ok {
            context_block = candidate;
            selected.push(pb);
        } else {
            truncated = true;
        }
    }

    if selected.is_empty() {
        return PlannedPlaybooks {
            selected,
            context_block,
            reserved_chars: 0,
            reserved_tokens: 0,
            truncated,
        };
    }

    let sep_chars = if has_flat_memories {
        BLOCK_SEPARATOR.chars().count()
    } else {
        0
    };
    let sep_tokens = if has_flat_memories {
        estimate_tokens(BLOCK_SEPARATOR)
    } else {
        0
    };
    let reserved_chars = context_block.chars().count().saturating_add(sep_chars);
    let reserved_tokens = estimate_tokens(&context_block).saturating_add(sep_tokens);

    PlannedPlaybooks {
        selected,
        context_block,
        reserved_chars,
        reserved_tokens,
        truncated,
    }
}

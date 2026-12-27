use std::collections::{BTreeMap, HashSet};

use crate::core::entity_alias::AliasTable;
use crate::core::ontology::ChannelMode;
use crate::core::rank::canonical_workspace;
use crate::core::search::bm25::{is_acknowledgement_prompt, query_terms};
use crate::memory::ctxpack::estimate_tokens;
use crate::memory::recall::RecallRequest;
use crate::service::service::channels::{ChannelIndex, CompiledChannel, IndexedChannelItem};
use crate::service::service::playbooks::{is_playbook_noise, playbook_domain_terms};

const SECOND_SLOT_MIN_RATIO: f64 = 0.78;
const BLOCK_SEPARATOR: &str = "\n\n---\n\n";

struct ScoredItem<'a> {
    item: &'a IndexedChannelItem,
    score: f64,
}

pub(crate) struct SelectedChannelItem<'a> {
    pub item: &'a IndexedChannelItem,
    pub is_composite: bool,
    pub block: String,
}

#[derive(Default)]
pub(crate) struct PlannedChannels<'a> {
    pub selected: Vec<SelectedChannelItem<'a>>,
    pub context_block: String,
    pub reserved_chars: usize,
    pub reserved_tokens: usize,
    pub truncated: bool,
    pub ratio_gated: usize,
}

fn term_idf(active_docs: usize, df: usize) -> f64 {
    let n_eff = active_docs.max(3) as f64;
    let df_eff = df as f64;
    (1.0 + (n_eff + 1.0) / (df_eff + 1.0)).ln()
}

fn compact_block(id: &str, rendered: &str) -> String {
    let mut lines = Vec::new();
    for (idx, line) in rendered.lines().enumerate() {
        if idx == 0 || line.starts_with("Intent: ") || line.starts_with('⚠') {
            lines.push(line.to_owned());
            continue;
        }
        let Some((num, rest)) = line.split_once(". ") else {
            continue;
        };
        if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let title = rest.split_once(": ").map_or(rest, |(t, _)| t);
        lines.push(format!("{num}. {title}"));
    }
    lines.push(format!(
        "Steps abbreviated: before running, read actions, verify checks and guards with `get` id `{id}` or `superaligned playbooks show {id}`."
    ));
    lines.join("\n")
}

fn is_private_workspace(ws: &str) -> bool {
    ws.to_ascii_lowercase().starts_with("openclaw:")
}

fn item_in_scope(
    channel: &CompiledChannel,
    item: &IndexedChannelItem,
    rreq: &RecallRequest,
    target_ws: Option<&str>,
    aliases: Option<&AliasTable>,
    context_tags: Option<&BTreeMap<String, String>>,
) -> bool {
    if item.excluded {
        return false;
    }
    if channel.spec.scope_fields.iter().any(|f| f == "workspace")
        && rreq.strict_workspace
        && let Some(target) = target_ws
        && let Some(item_ws) = item.workspace.as_deref()
    {
        let norm = canonical_workspace(item_ws, aliases);
        let shared_playbook = channel.is_composite_channel
            && !is_private_workspace(target)
            && !is_private_workspace(item_ws);
        if !norm.is_empty() && norm != target && !shared_playbook {
            return false;
        }
    }
    if let Some(tags) = context_tags {
        for sf in &channel.spec.scope_fields {
            if sf == "workspace" {
                continue;
            }
            if let (Some(want), Some(have)) = (tags.get(sf), item.scope_values.get(sf)) {
                let want_norm = want.trim().to_ascii_lowercase();
                if !want_norm.is_empty() && have != &want_norm {
                    return false;
                }
            }
        }
    }
    true
}

fn match_context_fields(
    channel: &CompiledChannel,
    item: &IndexedChannelItem,
    context_tags: Option<&BTreeMap<String, String>>,
) -> Option<usize> {
    let mut exact_matches = 0usize;
    for cf in &channel.spec.context_fields {
        let Some(item_vals) = item.context_values.get(cf) else {
            continue;
        };
        if item_vals.iter().any(|v| v == "*" || v == "all") {
            continue;
        }
        let tag_val = context_tags
            .and_then(|tags| tags.get(cf))
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())?;
        if item_vals.iter().any(|v| v == &tag_val) {
            exact_matches += 1;
        } else {
            return None;
        }
    }
    Some(exact_matches)
}

fn score_lexical_item(
    channel: &CompiledChannel,
    item: &IndexedChannelItem,
    prompt_trimmed_lower: &str,
    raw_q_terms: &[String],
    target_ws: Option<&str>,
    aliases: Option<&AliasTable>,
) -> Option<f64> {
    let exact_name = !item.name_lower.is_empty() && prompt_trimmed_lower == item.name_lower;
    if raw_q_terms.len() < 2 && !exact_name {
        return None;
    }

    let alias_ws_terms: Option<HashSet<String>> = aliases.and_then(|table| {
        let raw_ws = item.workspace.as_deref()?;
        let norm = canonical_workspace(raw_ws, Some(table));
        if norm.is_empty() {
            return None;
        }
        Some(query_terms(&norm).into_iter().collect())
    });
    let is_ws_term = |term: &str| {
        item.workspace_terms.contains(term)
            || alias_ws_terms
                .as_ref()
                .is_some_and(|terms| terms.contains(term))
    };

    let mut meaningful_non_ws = 0usize;
    let mut total_meaningful_idf = 0.0_f64;
    let mut header_hits = 0usize;
    let mut item_only_hits = 0usize;
    let mut header_idf = 0.0_f64;
    let mut item_only_idf = 0.0_f64;

    for term in raw_q_terms {
        if is_ws_term(term) || is_playbook_noise(term) {
            continue;
        }
        meaningful_non_ws += 1;
        let df = channel.doc_freq.get(term).copied().unwrap_or(0);
        let idf = term_idf(channel.active_doc_count, df);
        total_meaningful_idf += idf;
        if item.header_terms.contains(term) {
            header_hits += 1;
            header_idf += idf;
        } else if item.item_terms.contains(term) {
            item_only_hits += 1;
            item_only_idf += idf;
        }
    }

    let domain_hits = header_hits + item_only_hits;
    let coverage = if meaningful_non_ws > 0 {
        domain_hits as f64 / meaningful_non_ws as f64
    } else {
        0.0
    };
    let idf_coverage = if total_meaningful_idf > 0.0 {
        (header_idf + item_only_idf) / total_meaningful_idf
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
        (header_idf * 2.5 + item_only_idf) / total_meaningful_idf
    } else {
        0.0
    };
    let mut name_idf = 0.0_f64;
    let mut name_hit_idf = 0.0_f64;
    for term in playbook_domain_terms(&item.name) {
        if is_ws_term(&term) {
            continue;
        }
        let idf = term_idf(
            channel.active_doc_count,
            channel.doc_freq.get(&term).copied().unwrap_or(0),
        );
        name_idf += idf;
        if raw_q_terms.contains(&term) {
            name_hit_idf += idf;
        }
    }
    if name_idf > 0.0 {
        score *= (name_hit_idf / name_idf).max(0.25);
    }
    if exact_name {
        score = score.max(3.0);
    }

    if let (Some(target), Some(item_ws)) = (target_ws, item.workspace.as_deref()) {
        let norm_ws = canonical_workspace(item_ws, aliases);
        if !norm_ws.is_empty() && norm_ws == target {
            score *= 1.3;
        }
    }

    if item.penalized {
        score *= 0.65;
    } else {
        let boost = 1.0 + 0.15 * (item.boost_value.max(0.0) + 1.0).ln();
        score *= boost;
    }

    Some(score)
}

fn select_channel_winners<'a>(
    channel: &'a CompiledChannel,
    rreq: &RecallRequest,
    prompt_trimmed_lower: &str,
    raw_q_terms: &[String],
    target_ws: Option<&str>,
    aliases: Option<&AliasTable>,
    context_tags: Option<&BTreeMap<String, String>>,
) -> (Vec<&'a IndexedChannelItem>, usize) {
    if channel.items.is_empty() {
        return (Vec::new(), 0);
    }
    let max_items = channel.spec.max_items.max(1);

    match channel.spec.mode {
        ChannelMode::SubgraphChain | ChannelMode::SubgraphBag => {
            if raw_q_terms.is_empty() {
                return (Vec::new(), 0);
            }
            let mut scored: Vec<ScoredItem<'a>> = Vec::new();
            for item in &channel.items {
                if !item_in_scope(channel, item, rreq, target_ws, aliases, context_tags) {
                    continue;
                }
                if match_context_fields(channel, item, context_tags).is_none() {
                    continue;
                }
                if let Some(score) = score_lexical_item(
                    channel,
                    item,
                    prompt_trimmed_lower,
                    raw_q_terms,
                    target_ws,
                    aliases,
                ) {
                    scored.push(ScoredItem { item, score });
                }
            }
            if scored.is_empty() {
                return (Vec::new(), 0);
            }
            scored.sort_by(|a, b| {
                b.score
                    .total_cmp(&a.score)
                    .then_with(|| a.item.penalized.cmp(&b.item.penalized))
                    .then_with(|| b.item.boost_value.total_cmp(&a.item.boost_value))
                    .then_with(|| a.item.root.id.cmp(&b.item.root.id))
            });
            let mut winners = Vec::with_capacity(max_items);
            let mut gated = 0usize;
            let mut iter = scored.into_iter();
            if let Some(first) = iter.next() {
                let top_score = first.score;
                winners.push(first.item);
                for candidate in iter {
                    if winners.len() >= max_items {
                        break;
                    }
                    if candidate.score >= top_score * SECOND_SLOT_MIN_RATIO {
                        winners.push(candidate.item);
                    } else {
                        gated += 1;
                    }
                }
            }
            (winners, gated)
        }
        ChannelMode::Pinned => {
            let mut scored: Vec<ScoredItem<'a>> = Vec::new();
            for item in &channel.items {
                if !item_in_scope(channel, item, rreq, target_ws, aliases, context_tags) {
                    continue;
                }
                let Some(exact_ctx) = match_context_fields(channel, item, context_tags) else {
                    continue;
                };
                let mut score = 1.0 + (exact_ctx as f64) * 0.5;
                if let (Some(target), Some(item_ws)) = (target_ws, item.workspace.as_deref()) {
                    let norm_ws = canonical_workspace(item_ws, aliases);
                    if !norm_ws.is_empty() && norm_ws == target {
                        score *= 1.3;
                    }
                }
                if item.penalized {
                    score *= 0.65;
                } else {
                    score *= 1.0 + item.boost_value.max(0.0);
                }
                scored.push(ScoredItem { item, score });
            }
            scored.sort_by(|a, b| {
                b.score
                    .total_cmp(&a.score)
                    .then_with(|| b.item.boost_value.total_cmp(&a.item.boost_value))
                    .then_with(|| a.item.penalized.cmp(&b.item.penalized))
                    .then_with(|| a.item.root.id.cmp(&b.item.root.id))
            });
            (
                scored.into_iter().take(max_items).map(|s| s.item).collect(),
                0,
            )
        }
        ChannelMode::Alerts => {
            let mut scored: Vec<ScoredItem<'a>> = Vec::new();
            for item in &channel.items {
                if !item_in_scope(channel, item, rreq, target_ws, aliases, context_tags) {
                    continue;
                }
                if match_context_fields(channel, item, context_tags).is_none() {
                    continue;
                }
                if item.alert_text.is_none() && !item.penalized {
                    continue;
                }
                let overlap = raw_q_terms
                    .iter()
                    .filter(|t| !is_playbook_noise(t))
                    .filter(|t| item.header_terms.contains(*t) || item.item_terms.contains(*t))
                    .count();
                let mut score = 1.0 + (overlap as f64) * 0.5 + item.boost_value.max(0.0) * 0.1;
                if let (Some(target), Some(item_ws)) = (target_ws, item.workspace.as_deref()) {
                    let norm_ws = canonical_workspace(item_ws, aliases);
                    if !norm_ws.is_empty() && norm_ws == target {
                        score *= 1.3;
                    }
                }
                scored.push(ScoredItem { item, score });
            }
            scored.sort_by(|a, b| {
                b.score
                    .total_cmp(&a.score)
                    .then_with(|| b.item.boost_value.total_cmp(&a.item.boost_value))
                    .then_with(|| a.item.root.id.cmp(&b.item.root.id))
            });
            (
                scored.into_iter().take(max_items).map(|s| s.item).collect(),
                0,
            )
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "channel planning takes the index, both prompts, aliases, and the caller's channel filters"
)]
pub(crate) fn plan_channels<'a>(
    index: Option<&'a ChannelIndex>,
    rreq: &RecallRequest,
    task_prompt: Option<&str>,
    aliases: Option<&AliasTable>,
    include_playbooks: Option<bool>,
    channels_filter: Option<&[String]>,
    context_tags: Option<&BTreeMap<String, String>>,
    has_flat_memories: bool,
) -> PlannedChannels<'a> {
    let Some(index) = index else {
        return PlannedChannels::default();
    };
    let asks: Vec<(String, Vec<String>)> = std::iter::once(rreq.prompt.as_str())
        .chain(task_prompt)
        .filter(|prompt| !is_acknowledgement_prompt(prompt))
        .map(|prompt| (prompt.trim().to_ascii_lowercase(), query_terms(prompt)))
        .collect();
    if index.channels.is_empty() || asks.is_empty() {
        return PlannedChannels::default();
    }

    let target_ws = rreq
        .workspace
        .as_deref()
        .map(|w| canonical_workspace(w, aliases))
        .filter(|s| !s.is_empty());

    let total_budget_chars = usize::try_from(rreq.budget_chars.max(0)).unwrap_or(0);
    let total_budget_tokens = usize::try_from(rreq.budget_tokens.max(0)).unwrap_or(0);
    let overall_cap_chars = if has_flat_memories {
        (total_budget_chars.saturating_mul(4) / 5).min(total_budget_chars)
    } else {
        total_budget_chars
    };
    let overall_cap_tokens = if has_flat_memories {
        (total_budget_tokens.saturating_mul(4) / 5).min(total_budget_tokens)
    } else {
        total_budget_tokens
    };

    let mut selected: Vec<SelectedChannelItem<'a>> = Vec::new();
    let mut emitted_ids: HashSet<&str> = HashSet::new();
    let mut context_block = String::new();
    let mut truncated = false;
    let mut ratio_gated = 0usize;

    for channel in &index.channels {
        if let Some(allow) = channels_filter {
            if !allow.iter().any(|name| name == &channel.spec.name) {
                continue;
            }
        } else if include_playbooks == Some(false) && channel.is_composite_channel {
            continue;
        }

        let mut winners = Vec::new();
        for (prompt_trimmed_lower, raw_q_terms) in &asks {
            let (found, gated) = select_channel_winners(
                channel,
                rreq,
                prompt_trimmed_lower,
                raw_q_terms,
                target_ws.as_deref(),
                aliases,
                context_tags,
            );
            ratio_gated += gated;
            winners = found;
            if !winners.is_empty() {
                break;
            }
        }
        if winners.is_empty() {
            continue;
        }

        let (ch_cap_chars, ch_cap_tokens) = if has_flat_memories {
            let share_chars =
                ((total_budget_chars as f64) * channel.spec.max_share).floor() as usize;
            let small_floor_chars = (total_budget_chars.saturating_mul(4) / 5)
                .min(channel.spec.small_budget_floor_tokens.saturating_mul(4));
            let share_tokens =
                ((total_budget_tokens as f64) * channel.spec.max_share).floor() as usize;
            let small_floor_tokens = (total_budget_tokens.saturating_mul(4) / 5)
                .min(channel.spec.small_budget_floor_tokens);
            (
                share_chars.max(small_floor_chars),
                share_tokens.max(small_floor_tokens),
            )
        } else {
            (total_budget_chars, total_budget_tokens)
        };
        let eff_overall_chars = overall_cap_chars.max(ch_cap_chars).min(total_budget_chars);
        let eff_overall_tokens = overall_cap_tokens
            .max(ch_cap_tokens)
            .min(total_budget_tokens);

        let mut channel_block = String::new();
        for item in winners {
            if !emitted_ids.insert(item.root.id.as_str()) {
                continue;
            }
            let compact = channel
                .is_composite_channel
                .then(|| compact_block(&item.root.id, &item.rendered_block));
            for block in std::iter::once(item.rendered_block.as_str()).chain(compact.as_deref()) {
                let cand_channel = if channel_block.is_empty() {
                    block.to_owned()
                } else {
                    format!("{channel_block}{BLOCK_SEPARATOR}{block}")
                };
                let cand_total = if context_block.is_empty() {
                    block.to_owned()
                } else {
                    format!("{context_block}{BLOCK_SEPARATOR}{block}")
                };
                let ch_ok = cand_channel.chars().count() <= ch_cap_chars
                    && estimate_tokens(&cand_channel) <= ch_cap_tokens;
                let total_ok = cand_total.chars().count() <= eff_overall_chars
                    && estimate_tokens(&cand_total) <= eff_overall_tokens;
                if !(ch_ok && total_ok) {
                    truncated = true;
                    continue;
                }
                channel_block = cand_channel;
                context_block = cand_total;
                selected.push(SelectedChannelItem {
                    item,
                    is_composite: channel.is_composite_channel,
                    block: block.to_owned(),
                });
                break;
            }
        }
    }

    if selected.is_empty() {
        return PlannedChannels {
            selected,
            context_block,
            reserved_chars: 0,
            reserved_tokens: 0,
            truncated,
            ratio_gated,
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

    PlannedChannels {
        selected,
        context_block,
        reserved_chars,
        reserved_tokens,
        truncated,
        ratio_gated,
    }
}

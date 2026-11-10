//! The one place a token budget is enforced (ported from
//! `apps/server/src/recall-budget.ts`).
//!
//! Two budgets — characters and estimated tokens — run in the same loop,
//! because enforcing them in different places is how one silently stops
//! applying. Memories are never rendered partially: a half-quoted memory reads
//! as a complete one and the agent has no way to know it was cut.
//!
//! Units: every character count here is a JavaScript string length (UTF-16 code
//! units), and the one code-point cut inside `render_truncatable` is the
//! recorded mixture rather than a tidy-up. The budgets arrive as `i64` so the
//! running arithmetic can go negative the way a JS number does.

use std::collections::BTreeMap;

use crate::js_text::{js_code_point_prefix, js_length, js_trim};
use crate::recall_sections::{
    MEMORIES_SECTION, SectionId, estimate_tokens, section_max_chars, section_order, section_title,
};

pub const SEPARATOR: &str = "\n\n---\n\n";
const SEPARATOR_CHARS: i64 = SEPARATOR.len() as i64; // 7 ASCII characters

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionChunk {
    pub text: String,
    /// Atomic chunks are included whole or not at all.
    pub atomic: bool,
    pub id: Option<String>,
    pub locator: Option<String>,
    /// The day a memory chunk is listed under: a sortable key and the heading text.
    pub day: Option<(String, String)>,
}

impl SectionChunk {
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            atomic: false,
            id: None,
            locator: None,
            day: None,
        }
    }

    /// A memory chunk: atomic, and carrying the id and locator the result
    /// reports back.
    #[must_use]
    pub fn memory(
        text: impl Into<String>,
        id: impl Into<String>,
        locator: impl Into<String>,
    ) -> Self {
        Self {
            text: text.into(),
            atomic: true,
            id: Some(id.into()),
            locator: Some(locator.into()),
            day: None,
        }
    }

    #[must_use]
    pub fn on_day(mut self, key: impl Into<String>, label: impl Into<String>) -> Self {
        self.day = Some((key.into(), label.into()));
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionBucket {
    pub id: SectionId,
    pub chunks: Vec<SectionChunk>,
}

impl SectionBucket {
    #[must_use]
    pub fn new(id: SectionId, chunks: Vec<SectionChunk>) -> Self {
        Self { id, chunks }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncludedMemory {
    pub id: String,
    pub locator: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssembleResult {
    pub context: String,
    pub truncated: bool,
    pub included_memories: Vec<IncludedMemory>,
    pub omitted: Vec<SectionId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub chars: i64,
    pub tokens: i64,
}

#[must_use]
pub fn assemble_sections(buckets: &[SectionBucket], budget: Budget) -> AssembleResult {
    // A zero budget omits everything and says so. Coercing it upward would
    // break the documented contract that zero disables injection.
    if budget.chars <= 0 || budget.tokens <= 0 {
        return AssembleResult {
            context: String::new(),
            truncated: true,
            included_memories: Vec::new(),
            omitted: buckets
                .iter()
                .filter(|bucket| !bucket.chunks.is_empty())
                .map(|bucket| bucket.id)
                .collect(),
        };
    }

    // `new Map(buckets.map(...))`: a duplicate section id keeps the last
    // bucket, as a Map construction does.
    let mut by_id: BTreeMap<SectionId, &SectionBucket> = BTreeMap::new();
    for bucket in buckets {
        by_id.insert(bucket.id, bucket);
    }
    let order: Vec<SectionId> = section_order()
        .into_iter()
        .filter(|id| {
            by_id
                .get(id)
                .is_some_and(|bucket| !bucket.chunks.is_empty())
        })
        .collect();
    let memory_index = order
        .iter()
        .position(|id| *id == MEMORIES_SECTION)
        .map(|index| index as i64);

    // The reserve covers the memory, its separator AND the memories heading —
    // holding back only the memory leaves the heading to eat it.
    let memories_heading = format!("## {}\n\n", section_title(MEMORIES_SECTION));
    let reserve = match memory_index {
        None => None,
        Some(_) => first_atomic_reserve(by_id.get(&MEMORIES_SECTION).copied(), budget),
    };

    let mut rendered: Vec<String> = Vec::new();
    let mut included_memories: Vec<IncludedMemory> = Vec::new();
    let mut omitted: Vec<SectionId> = Vec::new();
    let mut used_chars: i64 = 0;
    let mut used_tokens: i64 = 0;
    let mut truncated = false;

    for (position, id) in order.iter().enumerate() {
        let position = position as i64;
        let Some(bucket) = by_id.get(id).copied() else {
            continue;
        };

        let separator_chars = if rendered.is_empty() {
            0
        } else {
            SEPARATOR_CHARS
        };
        let separator_tokens = if rendered.is_empty() {
            0
        } else {
            estimate_tokens(SEPARATOR)
        };

        // Sections ordered before memories must leave the reserve on the table,
        // so at least one whole memory survives however fat they are.
        let hold_back = reserve.is_some() && memory_index.is_some_and(|index| position < index);
        let hold_back_chars = if hold_back {
            reserve.map_or(0, |reserve| reserve.chars)
                + SEPARATOR_CHARS
                + js_length(&memories_heading) as i64
        } else {
            0
        };
        let hold_back_tokens = if hold_back {
            reserve.map_or(0, |reserve| reserve.tokens)
                + estimate_tokens(SEPARATOR)
                + estimate_tokens(&memories_heading)
        } else {
            0
        };

        // The heading is part of what this section costs, so it comes out of
        // the section's own allocation rather than out of the reserve held for
        // memories.
        let heading = format!("## {}\n\n", section_title(*id));
        let cap = section_max_chars(*id).map_or(i64::MAX, |cap| cap as i64);
        let available_chars = (budget.chars
            - used_chars
            - separator_chars
            - hold_back_chars
            - js_length(&heading) as i64)
            .min(cap);
        let available_tokens = budget.tokens
            - used_tokens
            - separator_tokens
            - hold_back_tokens
            - estimate_tokens(&heading);
        if available_chars <= 0 || available_tokens <= 0 {
            truncated = true;
            omitted.push(*id);
            continue;
        }

        let body = match *id {
            MEMORIES_SECTION | SectionId::Transcript => render_memories(
                bucket,
                available_chars,
                available_tokens,
                &mut included_memories,
            ),
            _ => render_truncatable(bucket, available_chars, available_tokens),
        };

        if body.text.is_empty() {
            if body.truncated {
                truncated = true;
            }
            omitted.push(*id);
            continue;
        }
        if body.truncated {
            truncated = true;
        }

        let block = format!("{heading}{}", body.text);
        used_chars += js_length(&block) as i64 + separator_chars;
        used_tokens += estimate_tokens(&block) + separator_tokens;
        rendered.push(block);
    }

    AssembleResult {
        context: rendered.join(SEPARATOR),
        truncated,
        included_memories,
        omitted,
    }
}

fn first_atomic_reserve(bucket: Option<&SectionBucket>, budget: Budget) -> Option<Reserve> {
    for chunk in bucket.map_or(&[][..], |bucket| bucket.chunks.as_slice()) {
        if !chunk.atomic {
            continue;
        }
        let chars = js_length(&chunk.text) as i64;
        let tokens = estimate_tokens(&chunk.text);
        if chars <= budget.chars && tokens <= budget.tokens {
            return Some(Reserve { chars, tokens });
        }
    }
    None
}

#[derive(Clone, Copy)]
struct Reserve {
    chars: i64,
    tokens: i64,
}

struct Body {
    text: String,
    truncated: bool,
}

const UNDATED: &str = "Undated";

/// Admits memories in rank order, then lists them by day under a heading per day, oldest
/// first, with undated memories last. Headings count against the budget when first used.
fn render_by_day(
    bucket: &SectionBucket,
    available_chars: i64,
    available_tokens: i64,
    included: &mut Vec<IncludedMemory>,
) -> Body {
    let mut groups: BTreeMap<String, (String, Vec<&str>)> = BTreeMap::new();
    let mut chars: i64 = 0;
    let mut tokens: i64 = 0;
    let mut truncated = false;
    for chunk in &bucket.chunks {
        let (key, label) = chunk.day.as_ref().map_or_else(
            || ("~".to_owned(), UNDATED.to_owned()),
            |(k, l)| (k.clone(), l.clone()),
        );
        let heading = format!("### {label}");
        let new_group = !groups.contains_key(&key);
        let cost = js_length(&chunk.text) as i64
            + 2
            + if new_group {
                js_length(&heading) as i64 + 2
            } else {
                0
            };
        let cost_tokens = estimate_tokens(&chunk.text)
            + if new_group {
                estimate_tokens(&heading)
            } else {
                0
            };
        if chars + cost > available_chars || tokens + cost_tokens > available_tokens {
            truncated = true;
            continue;
        }
        chars += cost;
        tokens += cost_tokens;
        groups
            .entry(key)
            .or_insert_with(|| (heading, Vec::new()))
            .1
            .push(&chunk.text);
        if let (Some(id), Some(locator)) = (&chunk.id, &chunk.locator) {
            included.push(IncludedMemory {
                id: id.clone(),
                locator: locator.clone(),
            });
        }
    }
    let text = groups
        .into_values()
        .map(|(heading, lines)| format!("{heading}\n\n{}", lines.join("\n\n")))
        .collect::<Vec<_>>()
        .join("\n\n");
    Body { text, truncated }
}

fn render_memories(
    bucket: &SectionBucket,
    available_chars: i64,
    available_tokens: i64,
    included: &mut Vec<IncludedMemory>,
) -> Body {
    if bucket.chunks.iter().any(|c| c.day.is_some()) {
        return render_by_day(bucket, available_chars, available_tokens, included);
    }
    let mut parts: Vec<&str> = Vec::new();
    let mut chars: i64 = 0;
    let mut tokens: i64 = 0;
    let mut truncated = false;

    for chunk in &bucket.chunks {
        let join_chars = if parts.is_empty() { 0 } else { 2 };
        let cost = js_length(&chunk.text) as i64 + join_chars;
        let cost_tokens = estimate_tokens(&chunk.text);
        if chars + cost > available_chars || tokens + cost_tokens > available_tokens {
            // A later, smaller memory may still fit; keep going rather than
            // stopping.
            truncated = true;
            continue;
        }
        parts.push(&chunk.text);
        chars += cost;
        tokens += cost_tokens;
        if let (Some(id), Some(locator)) = (&chunk.id, &chunk.locator) {
            included.push(IncludedMemory {
                id: id.clone(),
                locator: locator.clone(),
            });
        }
    }
    Body {
        text: parts.join("\n\n"),
        truncated,
    }
}

fn render_truncatable(bucket: &SectionBucket, available_chars: i64, available_tokens: i64) -> Body {
    let joined = bucket
        .chunks
        .iter()
        .map(|chunk| chunk.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    if js_length(&joined) as i64 <= available_chars && estimate_tokens(&joined) <= available_tokens
    {
        return Body {
            text: joined,
            truncated: false,
        };
    }
    let marker = "\n\n…(trimmed)";
    let mut cut = (available_chars - js_length(marker) as i64).max(0);
    let mut text = js_code_point_prefix(&joined, cut);
    while !text.is_empty() && estimate_tokens(&text) + estimate_tokens(marker) > available_tokens {
        cut = (cut as f64 * 0.9).floor() as i64;
        text = js_code_point_prefix(&joined, cut);
    }
    if js_trim(&text).is_empty() {
        return Body {
            text: String::new(),
            truncated: true,
        };
    }
    Body {
        text: format!("{text}{marker}"),
        truncated: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory(id: &str, text: &str) -> SectionChunk {
        SectionChunk::memory(text, id, format!("ns/memories/2026-03-01/{id}.md"))
    }

    fn included(ids: &[&str]) -> Vec<IncludedMemory> {
        ids.iter()
            .map(|id| IncludedMemory {
                id: (*id).to_owned(),
                locator: format!("ns/memories/2026-03-01/{id}.md"),
            })
            .collect()
    }

    #[test]
    fn dated_memories_list_by_day_while_admission_and_ids_keep_rank_order() {
        let chunks = vec![
            memory("late", "- late").on_day("2023-06-01", "Thursday 1 June 2023"),
            memory("none", "- undated"),
            memory("early", "- early").on_day("2023-05-08", "Monday 8 May 2023"),
            memory("late2", "- late two").on_day("2023-06-01", "Thursday 1 June 2023"),
        ];
        let r = assemble_sections(
            &[SectionBucket::new(SectionId::Memories, chunks)],
            Budget {
                chars: 4000,
                tokens: 1000,
            },
        );
        assert_eq!(
            r.included_memories,
            included(&["late", "none", "early", "late2"])
        );
        assert!(r.context.ends_with(
            "### Monday 8 May 2023\n\n- early\n\n### Thursday 1 June 2023\n\n- late\n\n- late two\n\n### Undated\n\n- undated"
        ));
        assert!(estimate_tokens(&r.context) <= 1000);
    }

    #[test]
    fn a_heading_counts_against_the_budget_when_its_day_is_first_used() {
        let chunks = vec![
            memory("a", &"a".repeat(40)).on_day("2023-05-08", "Monday 8 May 2023"),
            memory("b", &"b".repeat(40)).on_day("2023-05-09", "Tuesday 9 May 2023"),
        ];
        let heading = js_length("## Relevant memories\n\n") as i64;
        let one = heading + 40 + 2 + js_length("### Monday 8 May 2023") as i64 + 2;
        let r = assemble_sections(
            &[SectionBucket::new(SectionId::Memories, chunks)],
            Budget {
                chars: one + 10,
                tokens: 1000,
            },
        );
        assert_eq!(r.included_memories, included(&["a"]));
        assert!(r.truncated);
        assert!(js_length(&r.context) as i64 <= one + 10);
    }

    #[test]
    fn output_stays_under_both_budgets() {
        let buckets = vec![
            SectionBucket::new(
                SectionId::Profile,
                vec![SectionChunk::text("p".repeat(5000))],
            ),
            SectionBucket::new(
                SectionId::Memories,
                vec![memory("a", &"a".repeat(400)), memory("b", &"b".repeat(400))],
            ),
        ];
        let r = assemble_sections(
            &buckets,
            Budget {
                chars: 900,
                tokens: 200,
            },
        );
        assert!(
            js_length(&r.context) as i64 <= 900,
            "chars {}",
            js_length(&r.context)
        );
        assert!(estimate_tokens(&r.context) <= 200);
    }

    #[test]
    fn a_zero_budget_omits_everything_and_reports_truncation() {
        let r = assemble_sections(
            &[SectionBucket::new(
                SectionId::Memories,
                vec![memory("a", "x")],
            )],
            Budget {
                chars: 0,
                tokens: 100,
            },
        );
        assert_eq!(r.context, "");
        assert!(r.truncated);
        assert_eq!(r.omitted, [SectionId::Memories]);
    }

    #[test]
    fn a_zero_token_budget_also_omits_everything() {
        let r = assemble_sections(
            &[SectionBucket::new(
                SectionId::Memories,
                vec![memory("a", "x")],
            )],
            Budget {
                chars: 500,
                tokens: 0,
            },
        );
        assert_eq!(r.context, "");
        assert!(r.truncated);
    }

    #[test]
    fn a_fat_profile_ordered_before_memories_still_leaves_one_whole_memory() {
        let text = "the staging cluster runs on port 3000";
        let buckets = vec![
            SectionBucket::new(
                SectionId::Profile,
                vec![SectionChunk::text("p".repeat(10000))],
            ),
            SectionBucket::new(SectionId::Memories, vec![memory("a", text)]),
        ];
        let r = assemble_sections(
            &buckets,
            Budget {
                chars: 400,
                tokens: 120,
            },
        );
        assert!(
            r.context.contains(text),
            "at least one whole memory must survive"
        );
        assert_eq!(r.included_memories, included(&["a"]));
    }

    #[test]
    fn no_memory_is_rendered_partially() {
        let long = "z".repeat(300);
        let r = assemble_sections(
            &[SectionBucket::new(
                SectionId::Memories,
                vec![memory("a", &long)],
            )],
            Budget {
                chars: 120,
                tokens: 100,
            },
        );
        assert!(
            !r.context.contains(&"z".repeat(50)),
            "a partial memory must not appear"
        );
        assert!(r.truncated);
    }

    #[test]
    fn an_oversized_memory_is_skipped_and_a_smaller_later_one_is_included() {
        let r = assemble_sections(
            &[SectionBucket::new(
                SectionId::Memories,
                vec![
                    memory("big", &"z".repeat(500)),
                    memory("small", "fits fine"),
                ],
            )],
            Budget {
                chars: 200,
                tokens: 100,
            },
        );
        assert!(r.context.contains("fits fine"));
        assert!(!r.context.contains("zzz"));
        assert!(r.truncated);
        assert_eq!(
            r.included_memories
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            ["small"]
        );
    }

    #[test]
    fn an_empty_section_costs_nothing_not_even_a_separator() {
        let with_empty = assemble_sections(
            &[
                SectionBucket::new(SectionId::Profile, Vec::new()),
                SectionBucket::new(SectionId::Memories, vec![memory("a", "only this")]),
            ],
            Budget {
                chars: 500,
                tokens: 200,
            },
        );
        let without = assemble_sections(
            &[SectionBucket::new(
                SectionId::Memories,
                vec![memory("a", "only this")],
            )],
            Budget {
                chars: 500,
                tokens: 200,
            },
        );
        assert_eq!(with_empty.context, without.context);
        assert!(!with_empty.context.contains("---"));
    }

    #[test]
    fn sections_render_in_the_fixed_order_not_insertion_order() {
        let r = assemble_sections(
            &[
                SectionBucket::new(SectionId::Memories, vec![memory("a", "the memory")]),
                SectionBucket::new(SectionId::Profile, vec![SectionChunk::text("the profile")]),
            ],
            Budget {
                chars: 500,
                tokens: 200,
            },
        );
        let profile = r.context.find("the profile").unwrap_or(usize::MAX);
        let memory = r.context.find("the memory").unwrap_or(0);
        assert!(profile < memory);
    }

    #[test]
    fn a_truncatable_section_is_cut_with_a_marker_rather_than_dropped() {
        let r = assemble_sections(
            &[SectionBucket::new(
                SectionId::Profile,
                vec![SectionChunk::text("p".repeat(400))],
            )],
            Budget {
                chars: 200,
                tokens: 100,
            },
        );
        assert!(r.context.contains("…(trimmed)"));
        assert!(r.truncated);
    }

    #[test]
    fn a_section_over_its_own_cap_is_trimmed_even_when_the_global_budget_is_large() {
        let r = assemble_sections(
            &[SectionBucket::new(
                SectionId::Profile,
                vec![SectionChunk::text("p".repeat(5000))],
            )],
            Budget {
                chars: 100000,
                tokens: 100000,
            },
        );
        assert!(
            js_length(&r.context) < 2000,
            "the profile cap is 1200 chars"
        );
    }

    #[test]
    fn assembly_is_deterministic_across_repeated_identical_calls() {
        let buckets = vec![
            SectionBucket::new(SectionId::Profile, vec![SectionChunk::text("the profile")]),
            SectionBucket::new(
                SectionId::Entities,
                vec![SectionChunk::text("### svc\n- a fact")],
            ),
            SectionBucket::new(
                SectionId::Memories,
                vec![memory("a", "first"), memory("b", "second")],
            ),
        ];
        let budget = Budget {
            chars: 2000,
            tokens: 500,
        };
        let a = assemble_sections(&buckets, budget);
        assert_eq!(a, assemble_sections(&buckets, budget));
    }

    #[test]
    fn the_golden_shape_is_stable() {
        let r = assemble_sections(
            &[
                SectionBucket::new(
                    SectionId::Profile,
                    vec![SectionChunk::text("prefers terse answers")],
                ),
                SectionBucket::new(
                    SectionId::Memories,
                    vec![memory("m1", "- staging runs on port 3000")],
                ),
            ],
            Budget {
                chars: 2000,
                tokens: 500,
            },
        );
        assert_eq!(
            r.context,
            "## User profile\n\nprefers terse answers\n\n---\n\n## Relevant memories\n\n- staging runs on port 3000"
        );
        assert!(!r.truncated);
    }
}

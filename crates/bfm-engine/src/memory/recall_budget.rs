//! The one place a token budget is enforced.
//!
//! Two budgets — characters and estimated tokens — run in the same loop,
//! because enforcing them in different places is how one silently stops
//! applying. Memories are never rendered partially: a half-quoted memory reads
//! as a complete one and the agent has no way to know it was cut.

use std::collections::BTreeMap;

pub use crate::ctxpack::{Budget, SEPARATOR};
use crate::ctxpack::{Fill, Group, Heuristic, Item, Section, pack};

use crate::memory::recall_sections::{SECTIONS, SectionId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionChunk {
    pub text: String,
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
            id: None,
            locator: None,
            day: None,
        }
    }

    /// A memory chunk: carrying the id and locator the result reports back.
    #[must_use]
    pub fn memory(
        text: impl Into<String>,
        id: impl Into<String>,
        locator: impl Into<String>,
    ) -> Self {
        Self {
            text: text.into(),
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

#[must_use]
pub fn assemble_sections(buckets: &[SectionBucket], budget: Budget) -> AssembleResult {
    let by_id: BTreeMap<SectionId, &SectionBucket> = buckets.iter().map(|b| (b.id, b)).collect();
    let sections: Vec<Section<SectionId>> = SECTIONS
        .iter()
        .filter_map(|s| {
            let bucket = by_id.get(&s.id)?;
            let dated = bucket.chunks.iter().any(|c| c.day.is_some());
            let items = bucket
                .chunks
                .iter()
                .map(|c| {
                    let item = Item::new(c.text.as_str());
                    match &c.day {
                        Some((k, l)) => item.grouped(Group::new(k.as_str(), l.as_str())),
                        None if dated => item.grouped(Group::new("~", "Undated")),
                        None => item,
                    }
                })
                .collect();
            let atomic = matches!(s.id, SectionId::Memories | SectionId::Transcript);
            Some(Section {
                key: s.id,
                title: s.title.to_owned(),
                fill: if atomic { Fill::Atomic } else { Fill::Truncate },
                cap: s.max_chars,
                reserve: s.id == SectionId::Memories,
                items,
            })
        })
        .collect();

    let packed = pack(&sections, budget, &Heuristic);
    let included_memories = packed
        .included
        .iter()
        .filter_map(|(id, n)| {
            let chunk = by_id.get(id)?.chunks.get(*n)?;
            Some(IncludedMemory {
                id: chunk.id.clone()?,
                locator: chunk.locator.clone()?,
            })
        })
        .collect();
    AssembleResult {
        context: packed.text,
        truncated: packed.truncated,
        included_memories,
        omitted: packed.omitted,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctxpack::estimate_tokens;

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
        let heading = "## Relevant memories\n\n".chars().count();
        let one = heading + 40 + 2 + "### Monday 8 May 2023".chars().count() + 2;
        let r = assemble_sections(
            &[SectionBucket::new(SectionId::Memories, chunks)],
            Budget {
                chars: one + 10,
                tokens: 1000,
            },
        );
        assert_eq!(r.included_memories, included(&["a"]));
        assert!(r.truncated);
        assert!(r.context.chars().count() <= one + 10);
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
            r.context.chars().count() <= 900,
            "chars {}",
            r.context.chars().count()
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
            r.context.chars().count() < 2000,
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

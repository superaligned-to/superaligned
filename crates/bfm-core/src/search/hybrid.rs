//! Hybrid merge: reciprocal-rank fusion of a lexical and a vector ranking.
//!
//! Rank fusion needs no score calibration between BM25 and cosine, so the two
//! arms combine without a tuning knob beyond the weights a caller chooses.

use std::collections::HashMap;

use super::port::SearchHit;

/// The damping constant of reciprocal-rank fusion.
pub const RRF_K: f64 = 60.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Fused {
    pub id: String,
    pub score: f64,
    /// One-based rank in the lexical arm, when the arm returned the id.
    pub lexical_rank: Option<usize>,
    /// One-based rank in the vector arm, when the arm returned the id.
    pub vector_rank: Option<usize>,
}

/// Merges two best-first rankings. The result is best first, ties broken by id
/// so the same inputs always answer in the same order.
#[must_use]
pub fn fuse(
    lexical: &[SearchHit],
    vector: &[SearchHit],
    lexical_weight: f64,
    vector_weight: f64,
    limit: usize,
) -> Vec<Fused> {
    if limit == 0 {
        return Vec::new();
    }
    let mut by_id: HashMap<&str, Fused> = HashMap::new();
    for (arm, hits, weight) in [(0_u8, lexical, lexical_weight), (1, vector, vector_weight)] {
        if !weight.is_finite() || weight <= 0.0 {
            continue;
        }
        for (index, hit) in hits.iter().enumerate() {
            let rank = index + 1;
            let entry = by_id.entry(hit.id.as_str()).or_insert_with(|| Fused {
                id: hit.id.clone(),
                score: 0.0,
                lexical_rank: None,
                vector_rank: None,
            });
            if arm == 0 {
                if entry.lexical_rank.is_some() {
                    continue;
                }
                entry.lexical_rank = Some(rank);
            } else {
                if entry.vector_rank.is_some() {
                    continue;
                }
                entry.vector_rank = Some(rank);
            }
            entry.score += weight / (RRF_K + rank as f64);
        }
    }
    let mut out: Vec<Fused> = by_id.into_values().collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    out.truncate(limit);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits(ids: &[&str]) -> Vec<SearchHit> {
        ids.iter()
            .enumerate()
            .map(|(i, id)| SearchHit {
                id: (*id).to_owned(),
                score: 10.0 - i as f64,
            })
            .collect()
    }

    #[test]
    fn an_id_in_both_arms_outranks_ids_in_one() {
        let out = fuse(&hits(&["a", "b"]), &hits(&["c", "b"]), 1.0, 1.0, 10);
        assert_eq!(out[0].id, "b");
        assert_eq!(out[0].lexical_rank, Some(2));
        assert_eq!(out[0].vector_rank, Some(2));
        assert_eq!(out.len(), 3);
    }

    #[test]
    fn weights_and_limit_apply() {
        let out = fuse(&hits(&["a"]), &hits(&["z"]), 1.0, 3.0, 1);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "z");
    }

    #[test]
    fn ties_break_by_id() {
        let out = fuse(&hits(&["b"]), &hits(&["a"]), 1.0, 1.0, 10);
        assert_eq!(out[0].id, "a");
    }

    #[test]
    fn an_empty_arm_leaves_the_other_ranking() {
        let out = fuse(&[], &hits(&["x", "y"]), 1.0, 1.0, 10);
        assert_eq!(
            out.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(),
            ["x", "y"]
        );
        assert!(out.iter().all(|f| f.lexical_rank.is_none()));
    }

    #[test]
    fn a_zero_weight_arm_is_ignored() {
        let out = fuse(&hits(&["a"]), &hits(&["b"]), 0.0, 1.0, 10);
        assert_eq!(out.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["b"]);
        assert!(fuse(&hits(&["a"]), &hits(&["b"]), 1.0, 1.0, 0).is_empty());
    }
}

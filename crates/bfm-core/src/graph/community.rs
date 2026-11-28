//! Derived community run keys and evolution comparison between two runs.
//!
//! Pure functions with no I/O: a run key is a deterministic SHA-256 digest of
//! `(graph, revision, projection, parameters, seed)`, and evolution compares
//! two partitions by node overlap without mutating any graph data.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::leiden::LeidenOptions;

/// Normalized Leiden parameters stored with a community run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CommunityParameters {
    pub resolution: f64,
    pub max_iterations: usize,
    pub max_nodes: usize,
    pub max_edges: usize,
}

impl Default for CommunityParameters {
    fn default() -> Self {
        let d = LeidenOptions::default();
        Self {
            resolution: d.resolution,
            max_iterations: d.max_iterations,
            max_nodes: d.max_nodes,
            max_edges: d.max_edges,
        }
    }
}

impl CommunityParameters {
    /// Normalizes `-0.0` to `0.0` so equivalent floating-point parameters hash
    /// identically.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        if self.resolution == 0.0 {
            self.resolution = 0.0;
        }
        self
    }

    #[must_use]
    pub fn to_leiden_options(self, seed: u64) -> LeidenOptions {
        let norm = self.normalized();
        LeidenOptions {
            resolution: norm.resolution,
            seed,
            max_iterations: norm.max_iterations,
            max_nodes: norm.max_nodes,
            max_edges: norm.max_edges,
        }
    }

    #[must_use]
    pub fn to_value(self) -> Value {
        let norm = self.normalized();
        json!({
            "resolution": norm.resolution,
            "max_iterations": norm.max_iterations,
            "max_nodes": norm.max_nodes,
            "max_edges": norm.max_edges,
        })
    }
}

/// Deterministic SHA-256 key for a community detection run over
/// `(graph, revision, projection, parameters, seed)`.
#[must_use]
pub fn community_run_key(
    graph: &str,
    revision: i64,
    projection: Option<(&str, i64)>,
    params: &CommunityParameters,
    seed: u64,
) -> String {
    let norm = params.normalized();
    let mut hasher = Sha256::new();
    hasher.update(b"bfm-community-run-v1\n");
    hasher.update(graph.as_bytes());
    hasher.update(b"\n");
    hasher.update(revision.to_le_bytes());
    match projection {
        Some((name, version)) => {
            hasher.update(b"\x01");
            hasher.update(name.as_bytes());
            hasher.update(b"\n");
            hasher.update(version.to_le_bytes());
        }
        None => {
            hasher.update(b"\x00");
        }
    }
    hasher.update(norm.resolution.to_bits().to_le_bytes());
    hasher.update((norm.max_iterations as u64).to_le_bytes());
    hasher.update((norm.max_nodes as u64).to_le_bytes());
    hasher.update((norm.max_edges as u64).to_le_bytes());
    hasher.update(seed.to_le_bytes());
    hex_lower(&hasher.finalize())
}

/// Short stable run identifier derived from its canonical `run_key`.
#[must_use]
pub fn community_run_id(run_key: &str) -> String {
    let prefix: String = run_key.chars().take(24).collect();
    format!("cmr_{prefix}")
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Node overlap between one community in the baseline run and one in the
/// target run.
#[derive(Clone, Debug, PartialEq)]
pub struct CommunityOverlap {
    pub from_community: usize,
    pub to_community: usize,
    pub shared_nodes: usize,
    pub from_size: usize,
    pub to_size: usize,
    pub jaccard: f64,
}

/// Classification of how communities changed between two runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommunityEventKind {
    Continued,
    Split,
    Merged,
    Born,
    Dissolved,
}

impl CommunityEventKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Continued => "continued",
            Self::Split => "split",
            Self::Merged => "merged",
            Self::Born => "born",
            Self::Dissolved => "dissolved",
        }
    }
}

/// One structural change event between two community partitions.
#[derive(Clone, Debug, PartialEq)]
pub struct CommunityEvent {
    pub kind: CommunityEventKind,
    pub from_communities: Vec<usize>,
    pub to_communities: Vec<usize>,
    pub shared_nodes: usize,
    pub jaccard: f64,
}

/// Complete comparison of two community partitions.
#[derive(Clone, Debug, PartialEq)]
pub struct CommunityEvolution {
    pub shared_node_count: usize,
    pub added_nodes: Vec<String>,
    pub removed_nodes: Vec<String>,
    pub overlaps: Vec<CommunityOverlap>,
    pub events: Vec<CommunityEvent>,
}

/// Compares two partitions `(node_id, community_id)` and computes node diffs,
/// community overlaps, and structural evolution events.
#[must_use]
pub fn evolve_communities(
    from_members: &[(String, usize)],
    to_members: &[(String, usize)],
) -> CommunityEvolution {
    let mut from_map: BTreeMap<&str, usize> = BTreeMap::new();
    let mut from_sizes: BTreeMap<usize, usize> = BTreeMap::new();
    for (node, comm) in from_members {
        if from_map.insert(node.as_str(), *comm).is_none() {
            *from_sizes.entry(*comm).or_insert(0) += 1;
        }
    }

    let mut to_map: BTreeMap<&str, usize> = BTreeMap::new();
    let mut to_sizes: BTreeMap<usize, usize> = BTreeMap::new();
    for (node, comm) in to_members {
        if to_map.insert(node.as_str(), *comm).is_none() {
            *to_sizes.entry(*comm).or_insert(0) += 1;
        }
    }

    let mut shared_node_count = 0usize;
    let mut added_nodes = Vec::new();
    let mut removed_nodes = Vec::new();
    let mut pair_counts: BTreeMap<(usize, usize), usize> = BTreeMap::new();

    for (&node, &from_c) in &from_map {
        if let Some(&to_c) = to_map.get(node) {
            shared_node_count += 1;
            *pair_counts.entry((from_c, to_c)).or_insert(0) += 1;
        } else {
            removed_nodes.push(node.to_owned());
        }
    }
    for &node in to_map.keys() {
        if !from_map.contains_key(node) {
            added_nodes.push(node.to_owned());
        }
    }

    let mut overlaps = Vec::with_capacity(pair_counts.len());
    let mut from_links: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut to_links: BTreeMap<usize, Vec<usize>> = BTreeMap::new();

    for (&(fc, tc), &shared) in &pair_counts {
        let from_size = from_sizes[&fc];
        let to_size = to_sizes[&tc];
        let union = from_size + to_size - shared;
        let jaccard = if union == 0 {
            0.0
        } else {
            shared as f64 / union as f64
        };
        overlaps.push(CommunityOverlap {
            from_community: fc,
            to_community: tc,
            shared_nodes: shared,
            from_size,
            to_size,
            jaccard,
        });
        from_links.entry(fc).or_default().push(tc);
        to_links.entry(tc).or_default().push(fc);
    }

    let mut events = Vec::new();
    let mut handled_to: BTreeSet<usize> = BTreeSet::new();

    // 1. Dissolved communities (present in `from`, zero overlap with `to`).
    for &fc in from_sizes.keys() {
        if !from_links.contains_key(&fc) {
            events.push(CommunityEvent {
                kind: CommunityEventKind::Dissolved,
                from_communities: vec![fc],
                to_communities: Vec::new(),
                shared_nodes: 0,
                jaccard: 0.0,
            });
        }
    }

    // 2. Born communities (present in `to`, zero overlap with `from`).
    for &tc in to_sizes.keys() {
        if !to_links.contains_key(&tc) {
            handled_to.insert(tc);
            events.push(CommunityEvent {
                kind: CommunityEventKind::Born,
                from_communities: Vec::new(),
                to_communities: vec![tc],
                shared_nodes: 0,
                jaccard: 0.0,
            });
        }
    }

    // 3. Continued (1-to-1) and Split (1-to-many from `fc`).
    let mut handled_from: BTreeSet<usize> = BTreeSet::new();
    for (&fc, targets) in &from_links {
        if targets.len() > 1 {
            let shared: usize = targets.iter().map(|tc| pair_counts[&(fc, *tc)]).sum();
            let to_total: usize = targets.iter().map(|tc| to_sizes[tc]).sum();
            let union = from_sizes[&fc] + to_total - shared;
            let jaccard = if union == 0 {
                0.0
            } else {
                shared as f64 / union as f64
            };
            events.push(CommunityEvent {
                kind: CommunityEventKind::Split,
                from_communities: vec![fc],
                to_communities: targets.clone(),
                shared_nodes: shared,
                jaccard,
            });
            handled_from.insert(fc);
            for &tc in targets {
                handled_to.insert(tc);
            }
        } else if targets.len() == 1 {
            let tc = targets[0];
            let sources = &to_links[&tc];
            if sources.len() == 1 {
                let shared = pair_counts[&(fc, tc)];
                let union = from_sizes[&fc] + to_sizes[&tc] - shared;
                let jaccard = if union == 0 {
                    0.0
                } else {
                    shared as f64 / union as f64
                };
                events.push(CommunityEvent {
                    kind: CommunityEventKind::Continued,
                    from_communities: vec![fc],
                    to_communities: vec![tc],
                    shared_nodes: shared,
                    jaccard,
                });
                handled_from.insert(fc);
                handled_to.insert(tc);
            }
        }
    }

    // 4. Merged (many-to-1 into `tc`).
    for (&tc, sources) in &to_links {
        if handled_to.contains(&tc) {
            continue;
        }
        let shared: usize = sources.iter().map(|fc| pair_counts[&(*fc, tc)]).sum();
        let from_total: usize = sources.iter().map(|fc| from_sizes[fc]).sum();
        let union = from_total + to_sizes[&tc] - shared;
        let jaccard = if union == 0 {
            0.0
        } else {
            shared as f64 / union as f64
        };
        let kind = if sources.len() > 1 {
            CommunityEventKind::Merged
        } else {
            CommunityEventKind::Continued
        };
        events.push(CommunityEvent {
            kind,
            from_communities: sources.clone(),
            to_communities: vec![tc],
            shared_nodes: shared,
            jaccard,
        });
    }

    CommunityEvolution {
        shared_node_count,
        added_nodes,
        removed_nodes,
        overlaps,
        events,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_key_is_deterministic_and_sensitive_to_every_component() {
        let p = CommunityParameters::default();
        let k1 = community_run_key("default", 3, Some(("social", 1)), &p, 42);
        let k2 = community_run_key("default", 3, Some(("social", 1)), &p, 42);
        assert_eq!(k1, k2);
        assert_eq!(k1.len(), 64);
        assert!(community_run_id(&k1).starts_with("cmr_"));
        assert_eq!(community_run_id(&k1).len(), 28);

        assert_ne!(
            k1,
            community_run_key("other", 3, Some(("social", 1)), &p, 42)
        );
        assert_ne!(
            k1,
            community_run_key("default", 4, Some(("social", 1)), &p, 42)
        );
        assert_ne!(
            k1,
            community_run_key("default", 3, Some(("social", 2)), &p, 42)
        );
        assert_ne!(k1, community_run_key("default", 3, None, &p, 42));
        assert_ne!(
            k1,
            community_run_key("default", 3, Some(("social", 1)), &p, 43)
        );
        let p2 = CommunityParameters {
            resolution: 1.5,
            ..p
        };
        assert_ne!(
            k1,
            community_run_key("default", 3, Some(("social", 1)), &p2, 42)
        );

        // -0.0 and +0.0 normalize identically.
        let p_pos = CommunityParameters {
            resolution: 0.0,
            ..p
        };
        let p_neg = CommunityParameters {
            resolution: -0.0,
            ..p
        };
        assert_eq!(
            community_run_key("default", 1, None, &p_pos, 0),
            community_run_key("default", 1, None, &p_neg, 0)
        );
    }

    #[test]
    fn evolution_detects_continued_split_merged_born_and_dissolved() {
        // c0 (a,b) -> continues as c0 (a,b)
        // c1 (c,d) -> splits into c1 (c) and c2 (d)
        // c2 (e) + c3 (f) -> merge into c3 (e,f)
        // c4 (g) -> dissolved (g removed)
        // c4 (h) in `to` -> born (h added)
        let from = vec![
            ("a".into(), 0),
            ("b".into(), 0),
            ("c".into(), 1),
            ("d".into(), 1),
            ("e".into(), 2),
            ("f".into(), 3),
            ("g".into(), 4),
        ];
        let to = vec![
            ("a".into(), 0),
            ("b".into(), 0),
            ("c".into(), 1),
            ("d".into(), 2),
            ("e".into(), 3),
            ("f".into(), 3),
            ("h".into(), 4),
        ];
        let ev = evolve_communities(&from, &to);
        assert_eq!(ev.shared_node_count, 6);
        assert_eq!(ev.added_nodes, vec!["h"]);
        assert_eq!(ev.removed_nodes, vec!["g"]);

        let has = |kind: CommunityEventKind, f: &[usize], t: &[usize]| {
            ev.events
                .iter()
                .any(|e| e.kind == kind && e.from_communities == f && e.to_communities == t)
        };
        assert!(has(CommunityEventKind::Continued, &[0], &[0]));
        assert!(has(CommunityEventKind::Split, &[1], &[1, 2]));
        assert!(has(CommunityEventKind::Merged, &[2, 3], &[3]));
        assert!(has(CommunityEventKind::Dissolved, &[4], &[]));
        assert!(has(CommunityEventKind::Born, &[], &[4]));
    }
}

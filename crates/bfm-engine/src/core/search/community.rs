//! Community-aware retrieval primitives: filtering, seed expansion, and
//! community-weighted scoring over a derived community partition.
//!
//! Pure and synchronous over an injected membership map for one `(run_id, level)`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::port::SearchHit;

/// Default multiplier applied to a community's top seed score when scoring
/// community-expanded hits and the caller did not supply an explicit weight.
pub const DEFAULT_COMMUNITY_EXPAND_WEIGHT: f64 = 0.5;

/// Bidirectional index of `(node_id <-> community_id)` for one `(run_id, level)`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommunityMap {
    node_to_community: HashMap<String, i32>,
    community_to_nodes: BTreeMap<i32, Vec<String>>,
}

impl CommunityMap {
    /// Builds a deterministic lookup map from `(node_id, community_id)` pairs.
    #[must_use]
    pub fn from_members<I>(members: I) -> Self
    where
        I: IntoIterator<Item = (String, i32)>,
    {
        let mut node_to_community: HashMap<String, i32> = HashMap::new();
        let mut by_community: BTreeMap<i32, BTreeSet<String>> = BTreeMap::new();
        for (node_id, community_id) in members {
            if let Some(prev) = node_to_community.insert(node_id.clone(), community_id)
                && prev != community_id
                && let Some(set) = by_community.get_mut(&prev)
            {
                set.remove(&node_id);
            }
            by_community
                .entry(community_id)
                .or_default()
                .insert(node_id);
        }
        let community_to_nodes = by_community
            .into_iter()
            .map(|(cid, set)| (cid, set.into_iter().collect()))
            .collect();
        Self {
            node_to_community,
            community_to_nodes,
        }
    }

    #[must_use]
    pub fn community_of(&self, node_id: &str) -> Option<i32> {
        self.node_to_community.get(node_id).copied()
    }

    #[must_use]
    pub fn members_of(&self, community_id: i32) -> &[String] {
        self.community_to_nodes
            .get(&community_id)
            .map_or(&[], Vec::as_slice)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.node_to_community.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.node_to_community.len()
    }
}

/// Community provenance attached to a search hit when community retrieval is active.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommunityHitMeta {
    pub run_id: String,
    pub level: i32,
    pub community_id: i32,
    pub expanded: bool,
    pub seed_node_id: Option<String>,
}

/// How community membership shapes a retrieval call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommunityMode {
    /// Keep the seed set as-is, annotating hits (and optionally boosting by `community_weight`).
    Annotate,
    /// Restrict results to nodes belonging to one of the listed communities.
    Filter(BTreeSet<i32>),
    /// Expand seeds to all visible nodes sharing a community with any seed.
    Expand,
}

/// One hit produced by [`apply_community_retrieval`].
#[derive(Clone, Debug, PartialEq)]
pub struct CommunityScoredHit {
    pub id: String,
    pub score: f64,
    pub community_id: Option<i32>,
    pub expanded: bool,
    pub seed_node_id: Option<String>,
}

/// Per-community seed statistics used to boost peers and score expanded nodes.
#[derive(Clone, Debug, PartialEq)]
pub struct CommunitySeedStat {
    pub top_score: f64,
    pub top_id: String,
    pub second_score: Option<f64>,
}

impl CommunitySeedStat {
    /// Best seed score in this community excluding `node_id` itself.
    /// For a non-seed node (or any node other than `top_id`), this is `top_score`.
    /// For `top_id`, this is `second_score.unwrap_or(0.0)`.
    #[must_use]
    pub fn peer_best(&self, node_id: &str) -> f64 {
        if self.top_id == node_id {
            self.second_score.unwrap_or(0.0)
        } else {
            self.top_score
        }
    }
}

/// Computes the top (and second-best) seed score per community represented in `seeds`.
#[must_use]
pub fn community_seed_stats(
    seeds: &[SearchHit],
    map: &CommunityMap,
) -> HashMap<i32, CommunitySeedStat> {
    let mut stats: HashMap<i32, CommunitySeedStat> = HashMap::new();
    for hit in seeds {
        if !hit.score.is_finite() || hit.score <= 0.0 {
            continue;
        }
        let Some(cid) = map.community_of(&hit.id) else {
            continue;
        };
        match stats.get_mut(&cid) {
            None => {
                stats.insert(
                    cid,
                    CommunitySeedStat {
                        top_score: hit.score,
                        top_id: hit.id.clone(),
                        second_score: None,
                    },
                );
            }
            Some(entry) => {
                let beats_top = hit.score > entry.top_score
                    || (hit.score == entry.top_score && hit.id < entry.top_id);
                if beats_top {
                    entry.second_score = Some(entry.top_score);
                    entry.top_score = hit.score;
                    entry.top_id = hit.id.clone();
                } else if entry.second_score.is_none_or(|prev| hit.score > prev) {
                    entry.second_score = Some(hit.score);
                }
            }
        }
    }
    stats
}

/// Boosts `candidates` that share a community with top `seeds` at the given
/// `community_weight`, returning candidates ordered best-first (ties by id).
///
/// Scale-invariant: each boosted candidate gains `community_weight * peer_best`,
/// where `peer_best` is the highest score among seeds in the same community
/// (excluding the candidate itself).
#[must_use]
pub fn boost_by_community(
    candidates: &[SearchHit],
    seeds: &[SearchHit],
    map: &CommunityMap,
    community_weight: f64,
) -> Vec<SearchHit> {
    if !community_weight.is_finite() || community_weight <= 0.0 || map.is_empty() {
        return candidates.to_vec();
    }
    let stats = community_seed_stats(seeds, map);
    if stats.is_empty() {
        return candidates.to_vec();
    }
    let mut out: Vec<SearchHit> = candidates
        .iter()
        .map(|hit| {
            let bonus = map
                .community_of(&hit.id)
                .and_then(|cid| stats.get(&cid))
                .map_or(0.0, |st| community_weight * st.peer_best(&hit.id));
            SearchHit {
                id: hit.id.clone(),
                score: hit.score + bonus,
            }
        })
        .collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    out
}

/// Applies community filtering, expansion, and optional `community_weight`
/// scoring to `seeds` against `visible_ids` and `map`.
///
/// Results are sorted best-first (ties broken by node id) and truncated to `limit`.
#[must_use]
pub fn apply_community_retrieval(
    seeds: &[SearchHit],
    visible_ids: &HashSet<&str>,
    map: &CommunityMap,
    mode: &CommunityMode,
    community_weight: Option<f64>,
    limit: usize,
) -> Vec<CommunityScoredHit> {
    if limit == 0 {
        return Vec::new();
    }
    let boost_weight = community_weight
        .filter(|w| w.is_finite() && *w > 0.0)
        .unwrap_or(0.0);

    // Filter seeds first when in Filter mode so seed stats reflect only allowed communities.
    let filtered_seeds: Vec<SearchHit> = match mode {
        CommunityMode::Filter(allowed) => seeds
            .iter()
            .filter(|h| {
                map.community_of(&h.id)
                    .is_some_and(|cid| allowed.contains(&cid))
            })
            .cloned()
            .collect(),
        CommunityMode::Annotate | CommunityMode::Expand => seeds.to_vec(),
    };

    let stats = community_seed_stats(&filtered_seeds, map);
    let mut seen: HashSet<String> = HashSet::with_capacity(filtered_seeds.len());
    let mut out: Vec<CommunityScoredHit> = Vec::with_capacity(filtered_seeds.len());

    for hit in &filtered_seeds {
        if !seen.insert(hit.id.clone()) {
            continue;
        }
        let community_id = map.community_of(&hit.id);
        let bonus = if boost_weight > 0.0 {
            community_id
                .and_then(|cid| stats.get(&cid))
                .map_or(0.0, |st| boost_weight * st.peer_best(&hit.id))
        } else {
            0.0
        };
        out.push(CommunityScoredHit {
            id: hit.id.clone(),
            score: hit.score + bonus,
            community_id,
            expanded: false,
            seed_node_id: None,
        });
    }

    if matches!(mode, CommunityMode::Expand) {
        let expand_weight = community_weight
            .filter(|w| w.is_finite() && *w >= 0.0)
            .unwrap_or(DEFAULT_COMMUNITY_EXPAND_WEIGHT);
        // Visit communities in deterministic order.
        let mut cids: Vec<i32> = stats.keys().copied().collect();
        cids.sort_unstable();
        for cid in cids {
            let Some(st) = stats.get(&cid) else {
                continue;
            };
            let expanded_score = expand_weight * st.top_score;
            for member_id in map.members_of(cid) {
                if !visible_ids.contains(member_id.as_str()) || !seen.insert(member_id.clone()) {
                    continue;
                }
                out.push(CommunityScoredHit {
                    id: member_id.clone(),
                    score: expanded_score,
                    community_id: Some(cid),
                    expanded: true,
                    seed_node_id: Some(st.top_id.clone()),
                });
            }
        }
    }

    out.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    out.truncate(limit);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(id: &str, score: f64) -> SearchHit {
        SearchHit {
            id: id.to_owned(),
            score,
        }
    }

    fn sample_map() -> CommunityMap {
        CommunityMap::from_members([
            ("a".into(), 0),
            ("b".into(), 0),
            ("c".into(), 0),
            ("d".into(), 1),
            ("e".into(), 1),
        ])
    }

    #[test]
    fn community_map_indexes_both_directions_deterministically() {
        let map = sample_map();
        assert_eq!(map.len(), 5);
        assert_eq!(map.community_of("a"), Some(0));
        assert_eq!(map.community_of("d"), Some(1));
        assert_eq!(map.community_of("missing"), None);
        assert_eq!(map.members_of(0), &["a", "b", "c"]);
        assert_eq!(map.members_of(1), &["d", "e"]);
        assert!(map.members_of(99).is_empty());
    }

    #[test]
    fn boost_by_community_lifts_nodes_sharing_community_with_top_seed() {
        let map = sample_map();
        // `a` (1.0) and `b` (0.4) share community 0; `d` (0.45) is alone in community 1.
        let seeds = vec![hit("a", 1.0), hit("d", 0.45), hit("b", 0.4)];
        let boosted = boost_by_community(&seeds, &seeds, &map, 0.25);
        // a: 1.0 + 0.25 * 0.4 = 1.1
        // b: 0.4 + 0.25 * 1.0 = 0.65 (overtakes d!)
        // d: 0.45 + 0 = 0.45
        let ids: Vec<&str> = boosted.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "b", "d"]);
        assert!((boosted[0].score - 1.1).abs() < 1e-12);
        assert!((boosted[1].score - 0.65).abs() < 1e-12);
        assert!((boosted[2].score - 0.45).abs() < 1e-12);
    }

    #[test]
    fn zero_or_negative_community_weight_is_a_noop() {
        let map = sample_map();
        let seeds = vec![hit("a", 1.0), hit("d", 0.45), hit("b", 0.4)];
        assert_eq!(boost_by_community(&seeds, &seeds, &map, 0.0), seeds);
        assert_eq!(boost_by_community(&seeds, &seeds, &map, -1.0), seeds);
        assert_eq!(boost_by_community(&seeds, &seeds, &map, f64::NAN), seeds);
    }

    #[test]
    fn expand_mode_brings_in_visible_community_peers_with_metadata() {
        let map = sample_map();
        let seeds = vec![hit("a", 2.0)];
        // "c" is not visible (e.g. retracted); only "a" and "b" are visible in community 0.
        let visible: HashSet<&str> = ["a", "b", "d", "e"].into_iter().collect();
        let out =
            apply_community_retrieval(&seeds, &visible, &map, &CommunityMode::Expand, None, 10);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].id, "a");
        assert!(!out[0].expanded);
        assert_eq!(out[0].community_id, Some(0));
        assert_eq!(out[0].seed_node_id, None);
        assert!((out[0].score - 2.0).abs() < 1e-12);

        assert_eq!(out[1].id, "b");
        assert!(out[1].expanded);
        assert_eq!(out[1].community_id, Some(0));
        assert_eq!(out[1].seed_node_id.as_deref(), Some("a"));
        assert!((out[1].score - 1.0).abs() < 1e-12);
    }

    #[test]
    fn filter_mode_keeps_only_allowed_communities() {
        let map = sample_map();
        let seeds = vec![hit("a", 2.0), hit("d", 1.5), hit("b", 1.0)];
        let visible: HashSet<&str> = ["a", "b", "c", "d", "e"].into_iter().collect();
        let allowed = BTreeSet::from([1]);
        let out = apply_community_retrieval(
            &seeds,
            &visible,
            &map,
            &CommunityMode::Filter(allowed),
            None,
            10,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "d");
        assert_eq!(out[0].community_id, Some(1));
        assert!(!out[0].expanded);
    }
}

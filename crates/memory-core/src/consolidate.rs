//! Reading a cluster of overlapping memories and writing what it means
//! (ported from `apps/server/src/consolidate.ts`).
//!
//! This is the only arm of the janitor that adds rather than subtracts, and it
//! is the one that breaks the store's rule that every memory carries the quote
//! it came from. The rule survives by making the distinction explicit instead
//! of refusing to derive: the record cites its inputs in `derivedFrom` rather
//! than a quote, and everything else in the system reads that field and treats
//! it as a conclusion.
//!
//! Rejections are durable. Reversing a derived memory archives it — nothing
//! here deletes — and records the cluster so the next run does not write the
//! same conclusion again. Without that, undoing a bad summary is a chore you
//! repeat every night.
//!
//! The model call and the embedding call are I/O and stay with the service; the
//! clustering arithmetic, the cluster identity and the answer parsing are here.

use crate::content_hash::compute_hash;
use crate::js_json::JsonValue;
use crate::js_text::js_trim;
use crate::namespaces::encode_namespace;
use crate::search::collapse::cosine;
use crate::types::MemoryFile;

pub const MIN_MEMBERS: usize = 3;
pub const MAX_MEMBERS: usize = 8;

/// How far below the duplicate threshold a cluster sits.
///
/// Clustering at the dedup threshold makes every cluster a duplicate set by
/// construction — the same run archives the members the conclusion just cited,
/// and the conclusion is left citing records nobody can read. Consolidation is
/// for memories that say *related* things, which is a looser relation than
/// saying the *same* thing. Derived rather than configured because the config
/// key ceiling is full and this is a fixed relationship, not a preference.
const CLUSTER_MARGIN: f64 = 0.15;

#[must_use]
pub fn cluster_threshold(dedup_threshold: f64) -> f64 {
    (dedup_threshold - CLUSTER_MARGIN).max(0.5)
}

/// A cluster's identity is its membership, so a changed cluster is a new one.
#[must_use]
pub fn cluster_key(ids: &[String]) -> String {
    let mut sorted: Vec<&str> = ids.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    compute_hash(&sorted.join("\u{0}"))
        .chars()
        .take(16)
        .collect()
}

#[must_use]
pub fn rejection_path_for(data_dir: &str, namespace: &str) -> String {
    format!(
        "{}/derivation-rejections.jsonl",
        data_dir.trim_end_matches('/').to_owned() + "/" + &encode_namespace(namespace)
    )
}

/// Every `key` a rejections file carries; one bad line loses one key.
#[must_use]
pub fn parse_rejection_keys(raw: &str) -> Vec<String> {
    raw.split('\n')
        .filter_map(|line| {
            let trimmed = js_trim(line);
            if trimmed.is_empty() {
                return None;
            }
            let parsed = JsonValue::from_json_str(trimmed).ok()?;
            parsed.get("key")?.as_str().map(str::to_owned)
        })
        .collect()
}

/// The `JSON.stringify({ key, at })` line `recordRejection` appends.
#[must_use]
pub fn rejection_line(key: &str, at: &str) -> String {
    let mut value = JsonValue::Object(Vec::new());
    value.object_insert("key", JsonValue::String(key.to_owned()));
    value.object_insert("at", JsonValue::String(at.to_owned()));
    format!("{}\n", value.to_json_string())
}

/// The caller's embedding call: text in, vectors out, or `None` when the
/// provider is unavailable (which skips the entity and degrades the run).
pub type EmbedCall<'a> = &'a dyn Fn(&[String]) -> Option<Vec<Vec<f64>>>;

#[derive(Clone, Debug, PartialEq)]
pub struct Cluster {
    pub key: String,
    pub members: Vec<MemoryFile>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Derivation {
    pub key: String,
    pub content: String,
    pub derived_from: Vec<String>,
    pub entity_ref: Option<String>,
}

/// The greedy embedding grouping for one entity's members. Seed order is the
/// vector order (the members' read order), and a member already taken by an
/// earlier cluster is skipped; the span cap stops a group at `MAX_MEMBERS`.
#[must_use]
pub fn group_members(vectors: &[Vec<f64>], threshold: f64) -> Vec<Vec<usize>> {
    let mut taken: Vec<bool> = vec![false; vectors.len()];
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (index, seed) in vectors.iter().enumerate() {
        if taken[index] {
            continue;
        }
        let mut group = vec![index];
        for (other_index, other) in vectors.iter().enumerate().skip(index + 1) {
            if taken[other_index] {
                continue;
            }
            if cosine(seed, other) < threshold {
                continue;
            }
            group.push(other_index);
            if group.len() >= MAX_MEMBERS {
                break;
            }
        }
        if group.len() < MIN_MEMBERS {
            continue;
        }
        for member in &group {
            taken[*member] = true;
        }
        groups.push(group);
    }
    groups
}

/// Groups memories that say overlapping things about the same entity.
///
/// Entity first, then embedding proximity within it. Clustering across entities
/// would produce summaries about nothing in particular, and the entity boundary
/// is one the store already maintains.
///
/// `embed` is the caller's embedding call: `None` stands for "unavailable or
/// failed", which skips that entity — losing clustering degrades the run, it
/// never fails one that has already archived and merged correctly.
#[must_use]
pub fn find_clusters(corpus: &[MemoryFile], embed: EmbedCall<'_>, threshold: f64) -> Vec<Cluster> {
    if corpus.len() < MIN_MEMBERS {
        return Vec::new();
    }

    let mut by_entity: std::collections::BTreeMap<String, Vec<&MemoryFile>> =
        std::collections::BTreeMap::new();
    for file in corpus {
        let Some(reference) = file
            .frontmatter
            .get("entityRef")
            .and_then(JsonValue::as_str)
            .map(js_trim)
            .filter(|reference| !reference.is_empty())
        else {
            continue;
        };
        by_entity
            .entry(reference.to_owned())
            .or_default()
            .push(file);
    }

    let mut clusters: Vec<Cluster> = Vec::new();
    for members in by_entity.values() {
        if members.len() < MIN_MEMBERS {
            continue;
        }
        let contents: Vec<String> = members.iter().map(|file| file.content.clone()).collect();
        let Some(vectors) = embed(&contents) else {
            continue;
        };
        if vectors.len() != members.len() {
            continue;
        }
        for group in group_members(&vectors, threshold) {
            let picked: Vec<MemoryFile> =
                group.iter().map(|index| members[*index].clone()).collect();
            let ids: Vec<String> = picked
                .iter()
                .map(|file| file.frontmatter.id().unwrap_or_default().to_owned())
                .collect();
            clusters.push(Cluster {
                key: cluster_key(&ids),
                members: picked,
            });
        }
    }
    clusters
}

/// The system prompt the derivation call sends, verbatim.
pub const SYSTEM: &str = "You state what a set of related memories means, taken together.\nReturn JSON only: {\"content\": \"<one sentence>\"}.\nThe sentence must be supported by the memories and add nothing they do not say.\nWrite it as a standalone claim; do not refer to 'these memories' or 'the above'.\nIf they do not share a single meaning, return {\"content\": \"\"}.";

/// The model's answer as a derivation body: a JSON object with a string
/// `content`, trimmed, or nothing usable.
#[must_use]
pub fn parse_derivation(answer: &str) -> Option<String> {
    let parsed = JsonValue::from_json_str(answer).ok()?;
    let content = parsed.get("content").and_then(JsonValue::as_str)?;
    let trimmed = js_trim(content);
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.to_owned())
}

/// The listed members the derivation call sends as its user message.
#[must_use]
pub fn listed_members(cluster: &Cluster) -> String {
    cluster
        .members
        .iter()
        .map(|member| format!("- {}", member.content))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The derivation for a cluster, given the model's answer.
#[must_use]
pub fn derivation_of(cluster: &Cluster, answer: &str) -> Option<Derivation> {
    let content = parse_derivation(answer)?;
    let entity_ref = cluster
        .members
        .first()
        .and_then(|member| member.frontmatter.get("entityRef"))
        .and_then(JsonValue::as_str)
        .map(str::to_owned);
    Some(Derivation {
        key: cluster.key.clone(),
        content,
        derived_from: cluster
            .members
            .iter()
            .map(|member| member.frontmatter.id().unwrap_or_default().to_owned())
            .collect(),
        entity_ref,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{MemoryCategory, MemoryFrontmatter};

    fn mem(id: &str, content: &str, over: &[(&str, JsonValue)]) -> MemoryFile {
        let mut frontmatter = MemoryFrontmatter::new(
            id,
            MemoryCategory::Fact,
            "2026-03-01T00:00:00.000Z",
            "2026-03-01T00:00:00.000Z",
            "test",
            "team",
        );
        for (key, value) in over {
            frontmatter.set(*key, value.clone());
        }
        MemoryFile {
            locator: format!("/{id}.md"),
            frontmatter,
            content: content.to_owned(),
        }
    }

    fn vector(x: f64, y: f64) -> Vec<f64> {
        vec![x, y]
    }

    #[test]
    fn a_clusters_identity_is_its_membership_so_a_changed_cluster_is_a_new_one() {
        let a = cluster_key(&["b".to_owned(), "a".to_owned()]);
        let b = cluster_key(&["a".to_owned(), "b".to_owned()]);
        assert_eq!(a, b, "order does not matter");
        assert_eq!(a.len(), 16, "the key is the first 16 hex characters");
        assert_ne!(a, cluster_key(&["a".to_owned(), "c".to_owned()]));
    }

    #[test]
    fn the_cluster_threshold_sits_below_the_dedup_threshold_and_above_a_floor() {
        assert!((cluster_threshold(0.92) - 0.77).abs() < 1e-12);
        assert!(
            (cluster_threshold(0.6) - 0.5).abs() < 1e-12,
            "the floor holds"
        );
    }

    #[test]
    fn three_close_memories_about_one_entity_form_a_cluster() {
        let corpus = vec![
            mem(
                "m1",
                "the api gateway runs on port 8080",
                &[("entityRef", "svc".into())],
            ),
            mem(
                "m2",
                "the api gateway listens on port 8080",
                &[("entityRef", "svc".into())],
            ),
            mem(
                "m3",
                "port 8080 is what the api gateway serves",
                &[("entityRef", "svc".into())],
            ),
        ];
        let embed = |_texts: &[String]| {
            Some(vec![
                vector(1.0, 0.0),
                vector(0.99, 0.01),
                vector(0.98, 0.02),
            ])
        };
        let clusters = find_clusters(&corpus, &embed, 0.9);
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].members.len(), 3);
        assert_eq!(
            clusters[0]
                .members
                .iter()
                .map(|member| member.frontmatter.id().unwrap_or_default())
                .collect::<Vec<_>>(),
            ["m1", "m2", "m3"]
        );
    }

    #[test]
    fn two_memories_are_not_a_cluster_and_neither_are_two_entities() {
        let two = vec![
            mem("m1", "one", &[("entityRef", "svc".into())]),
            mem("m2", "two", &[("entityRef", "svc".into())]),
        ];
        let embed = |_texts: &[String]| Some(vec![vector(1.0, 0.0), vector(1.0, 0.0)]);
        assert_eq!(find_clusters(&two, &embed, 0.7).len(), 0);

        let split = vec![
            mem("m1", "one", &[("entityRef", "a".into())]),
            mem("m2", "two", &[("entityRef", "a".into())]),
            mem("m3", "three", &[("entityRef", "b".into())]),
            mem("m4", "four", &[("entityRef", "b".into())]),
        ];
        assert_eq!(find_clusters(&split, &embed, 0.7).len(), 0);
    }

    #[test]
    fn without_embeddings_or_with_a_failing_call_nothing_is_clustered() {
        let corpus = vec![
            mem("m1", "one", &[("entityRef", "svc".into())]),
            mem("m2", "two", &[("entityRef", "svc".into())]),
            mem("m3", "three", &[("entityRef", "svc".into())]),
        ];
        let unavailable = |_texts: &[String]| None;
        assert_eq!(find_clusters(&corpus, &unavailable, 0.7).len(), 0);

        let mismatched = |_texts: &[String]| Some(vec![vector(1.0, 0.0)]);
        assert_eq!(find_clusters(&corpus, &mismatched, 0.7).len(), 0);
    }

    #[test]
    fn a_cluster_stops_at_the_membership_cap() {
        let mut corpus = Vec::new();
        for index in 0..12 {
            corpus.push(mem(
                &format!("m{index:02}"),
                &format!("fact {index}"),
                &[("entityRef", "svc".into())],
            ));
        }
        let embed = |texts: &[String]| {
            Some(
                texts
                    .iter()
                    .map(|_| vector(1.0, 0.0))
                    .collect::<Vec<Vec<f64>>>(),
            )
        };
        let clusters = find_clusters(&corpus, &embed, 0.9);
        assert_eq!(clusters.len(), 2, "eight then four");
        assert_eq!(clusters[0].members.len(), MAX_MEMBERS);
        assert_eq!(clusters[1].members.len(), 4);
    }

    #[test]
    fn a_derivation_cites_every_member_and_carries_the_entity() {
        let corpus = vec![
            mem(
                "m1",
                "the api gateway runs on port 8080",
                &[("entityRef", "svc".into())],
            ),
            mem(
                "m2",
                "the api gateway listens on port 8080",
                &[("entityRef", "svc".into())],
            ),
            mem(
                "m3",
                "port 8080 is what the api gateway serves",
                &[("entityRef", "svc".into())],
            ),
        ];
        let embed = |_texts: &[String]| {
            Some(vec![
                vector(1.0, 0.0),
                vector(0.99, 0.01),
                vector(0.98, 0.02),
            ])
        };
        let clusters = find_clusters(&corpus, &embed, 0.9);
        let cluster = &clusters[0];
        assert_eq!(
            listed_members(cluster),
            "- the api gateway runs on port 8080\n- the api gateway listens on port 8080\n- port 8080 is what the api gateway serves"
        );
        let derivation =
            match derivation_of(cluster, "{\"content\": \"the gateway serves on 8080\"}") {
                Some(derivation) => derivation,
                None => panic!("the recorded answer produced no derivation"),
            };
        assert_eq!(derivation.content, "the gateway serves on 8080");
        assert_eq!(derivation.derived_from, ["m1", "m2", "m3"]);
        assert_eq!(derivation.entity_ref.as_deref(), Some("svc"));
        assert_eq!(derivation.key, cluster.key);
    }

    #[test]
    fn a_model_that_finds_no_shared_meaning_writes_nothing() {
        let corpus = vec![
            mem("m1", "one", &[("entityRef", "svc".into())]),
            mem("m2", "two", &[("entityRef", "svc".into())]),
            mem("m3", "three", &[("entityRef", "svc".into())]),
        ];
        let embed = |_texts: &[String]| Some(vec![vector(1.0, 0.0); 3]);
        let clusters = find_clusters(&corpus, &embed, 0.9);
        assert_eq!(
            derivation_of(&clusters[0], "{\"content\": \"\"}"),
            None,
            "an empty sentence is not a derivation"
        );
        assert_eq!(derivation_of(&clusters[0], "not json"), None);
        assert_eq!(derivation_of(&clusters[0], "{\"other\": 1}"), None);
        assert_eq!(
            derivation_of(&clusters[0], "{\"content\": \"  spaced  \"}")
                .map(|derivation| derivation.content),
            Some("spaced".to_owned())
        );
    }

    #[test]
    fn the_rejection_file_round_trips_and_drops_bad_lines() {
        let line = rejection_line("abc123", "2026-06-01T00:00:00.000Z");
        assert_eq!(
            line,
            "{\"key\":\"abc123\",\"at\":\"2026-06-01T00:00:00.000Z\"}\n"
        );
        let raw = format!("{line}not json\n{{\"at\":\"t\"}}\n\n");
        assert_eq!(parse_rejection_keys(&raw), ["abc123"]);
        assert_eq!(
            rejection_path_for("/data", "team eu"),
            "/data/team~0020eu/derivation-rejections.jsonl"
        );
    }

    #[test]
    fn the_system_prompt_is_the_recorded_text() {
        assert_eq!(
            SYSTEM.lines().count(),
            5,
            "the prompt is the five recorded lines"
        );
        assert!(SYSTEM.contains("Return JSON only: {\"content\": \"<one sentence>\"}."));
        assert!(
            SYSTEM.ends_with("If they do not share a single meaning, return {\"content\": \"\"}.")
        );
    }

    #[test]
    fn grouping_skips_members_already_taken_and_keeps_the_seed_order() {
        // The first seed takes everything close to it (indices 2 and 3). The
        // second seed is orthogonal, seeds a group of one, and is dropped by
        // the membership floor.
        let vectors = vec![
            vector(1.0, 0.0),
            vector(0.0, 1.0),
            vector(0.99, 0.01),
            vector(0.98, 0.02),
        ];
        let groups = group_members(&vectors, 0.9);
        assert_eq!(groups, vec![vec![0, 2, 3]]);

        // A group under the ceiling is not taken: a later seed can still claim
        // the same members when the first group was too small to publish.
        let small = vec![vector(1.0, 0.0), vector(0.99, 0.01), vector(0.0, 1.0)];
        assert!(group_members(&small, 0.9).is_empty());
    }
}

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use crate::core::entity_alias::normalize_entity;
use crate::core::temporal::{
    effective_invalid_at, effective_valid_at, is_derived, is_indexable, parse_instant,
};
use crate::core::types::{MemoryFile, MemoryFrontmatter};
use crate::core::vocab::DEFAULT_BASE_IMPORTANCE;

#[derive(Clone, Copy, Debug)]
struct SupportingEntry {
    member_idx: usize,
    start_ms: f64,
    end_ms: f64,
}

impl SupportingEntry {
    fn is_valid_as_of(self, as_of_ms: f64) -> bool {
        !as_of_ms.is_finite() || (self.start_ms <= as_of_ms && self.end_ms > as_of_ms)
    }
}

#[must_use]
pub fn supporting_sort_key(file: &MemoryFile) -> (f64, f64) {
    let importance = file
        .frontmatter
        .get("importance")
        .and_then(|value| value.get("score"))
        .and_then(serde_json::Value::as_f64)
        .filter(|value| value.is_finite())
        .unwrap_or(DEFAULT_BASE_IMPORTANCE);
    let time_ms = file
        .frontmatter
        .get("observedAt")
        .and_then(serde_json::Value::as_str)
        .and_then(parse_instant)
        .or_else(|| file.frontmatter.created().and_then(parse_instant))
        .filter(|value| value.is_finite())
        .unwrap_or(f64::NEG_INFINITY);
    (importance, time_ms)
}

fn validity_bounds(frontmatter: &MemoryFrontmatter) -> (f64, f64) {
    let start_ms = match effective_valid_at(frontmatter) {
        Some(raw) => parse_instant(raw).unwrap_or(f64::NAN),
        None => f64::NEG_INFINITY,
    };
    let end_ms = effective_invalid_at(frontmatter)
        .and_then(parse_instant)
        .unwrap_or(f64::INFINITY);
    (start_ms, end_ms)
}

#[derive(Default)]
struct EntityBucket {
    ids: Vec<String>,
    seen: HashSet<String>,
    candidates: Vec<(f64, f64, String, f64, f64)>,
}

#[derive(Clone, Debug, Default)]
pub struct EntityIndex {
    members: HashMap<String, Vec<String>>,
    supporting: HashMap<String, Vec<SupportingEntry>>,
}

impl EntityIndex {
    #[must_use]
    pub fn build<'a>(
        files: impl Iterator<Item = &'a MemoryFile>,
        resolve: &dyn Fn(&str) -> String,
    ) -> Self {
        let mut buckets: HashMap<String, EntityBucket> = HashMap::new();
        for file in files {
            let Some(reference) = file
                .frontmatter
                .get("entityRef")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
            else {
                continue;
            };
            let Some(id) = file.frontmatter.id() else {
                continue;
            };
            let bucket = buckets
                .entry(normalize_entity(&resolve(reference)))
                .or_default();
            if !bucket.seen.insert(id.to_owned()) {
                continue;
            }
            bucket.ids.push(id.to_owned());
            if is_indexable(&file.frontmatter) && !is_derived(&file.frontmatter) {
                let (importance, time_ms) = supporting_sort_key(file);
                let (start_ms, end_ms) = validity_bounds(&file.frontmatter);
                bucket
                    .candidates
                    .push((importance, time_ms, id.to_owned(), start_ms, end_ms));
            }
        }
        let mut members: HashMap<String, Vec<String>> = HashMap::with_capacity(buckets.len());
        let mut supporting: HashMap<String, Vec<SupportingEntry>> =
            HashMap::with_capacity(buckets.len());
        for (identity, mut bucket) in buckets {
            bucket.ids.sort_unstable();
            bucket.candidates.sort_by(|a, b| {
                b.0.total_cmp(&a.0)
                    .then_with(|| b.1.total_cmp(&a.1))
                    .then_with(|| a.2.cmp(&b.2))
            });
            let entries: Vec<SupportingEntry> = bucket
                .candidates
                .into_iter()
                .filter_map(|(_, _, id, start_ms, end_ms)| {
                    let member_idx = bucket.ids.binary_search(&id).ok()?;
                    Some(SupportingEntry {
                        member_idx,
                        start_ms,
                        end_ms,
                    })
                })
                .collect();
            members.insert(identity.clone(), bucket.ids);
            if !entries.is_empty() {
                supporting.insert(identity, entries);
            }
        }
        Self {
            members,
            supporting,
        }
    }

    #[must_use]
    pub fn of(&self, identity: &str) -> &[String] {
        self.members
            .get(identity)
            .or_else(|| self.members.get(&normalize_entity(identity)))
            .map_or(&[], Vec::as_slice)
    }

    pub fn supporting_ids<'a>(
        &'a self,
        identity: &str,
        as_of_ms: f64,
    ) -> impl Iterator<Item = &'a str> + 'a {
        let key = if self.members.contains_key(identity) {
            Cow::Borrowed(identity)
        } else {
            Cow::Owned(normalize_entity(identity))
        };
        let members = self
            .members
            .get(key.as_ref())
            .map_or(&[][..], Vec::as_slice);
        let entries = self
            .supporting
            .get(key.as_ref())
            .map_or(&[][..], Vec::as_slice);
        entries
            .iter()
            .filter(move |entry| entry.is_valid_as_of(as_of_ms))
            .filter_map(move |entry| members.get(entry.member_idx).map(String::as_str))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::MemoryFrontmatter;

    fn mem(id: &str, entity: Option<&str>) -> MemoryFile {
        let at = "2026-03-01T00:00:00.000Z";
        let mut frontmatter = MemoryFrontmatter::new(id, "fact", at, at, "test", "team");
        if let Some(entity) = entity {
            frontmatter.set("entityRef", entity);
        }
        MemoryFile {
            locator: format!("team/memories/2026-03-01/{id}.md"),
            frontmatter,
            content: id.to_owned(),
        }
    }

    #[test]
    fn ids_group_under_the_resolved_identity_sorted_and_once() {
        let files = [
            mem("m2", Some(" Acme ")),
            mem("m1", Some("acme")),
            mem("m2", Some("ACME")),
            mem("m3", Some("orbit")),
            mem("m4", None),
        ];
        let resolve = |reference: &str| reference.trim().to_lowercase();
        let index = EntityIndex::build(files.iter(), &resolve);
        assert_eq!(index.of("acme"), ["m1", "m2"]);
        assert_eq!(index.of("orbit"), ["m3"]);
        assert!(index.of("nobody").is_empty());
    }

    #[test]
    fn supporting_ids_presort_and_filter_by_validity_window() {
        let mut high = mem("z-high", Some("acme"));
        high.frontmatter
            .set("importance", serde_json::json!({"score": 0.9}));

        let mut expired = mem("a-expired", Some("acme"));
        expired
            .frontmatter
            .set("importance", serde_json::json!({"score": 1.0}));
        expired.frontmatter.set("status", "superseded");
        expired
            .frontmatter
            .set("valid_at", "2026-03-01T00:00:00.000Z");
        expired
            .frontmatter
            .set("invalid_at", "2026-06-01T00:00:00.000Z");

        let mut archived = mem("b-archived", Some("acme"));
        archived
            .frontmatter
            .set("importance", serde_json::json!({"score": 1.0}));
        archived.frontmatter.set("status", "archived");

        let mut derived = mem("c-derived", Some("acme"));
        derived
            .frontmatter
            .set("importance", serde_json::json!({"score": 1.0}));
        derived
            .frontmatter
            .set("derivedFrom", serde_json::json!(["z-high"]));

        let low = mem("0-low", Some("acme"));

        let files = [low, derived, archived, expired, high];
        let resolve = |reference: &str| reference.trim().to_lowercase();
        let index = EntityIndex::build(files.iter(), &resolve);

        let apr = parse_instant("2026-04-01T00:00:00.000Z").unwrap_or(0.0);
        let jul = parse_instant("2026-07-01T00:00:00.000Z").unwrap_or(0.0);

        let in_apr: Vec<&str> = index.supporting_ids("acme", apr).collect();
        assert_eq!(in_apr, ["a-expired", "z-high", "0-low"]);

        let in_jul: Vec<&str> = index.supporting_ids("acme", jul).collect();
        assert_eq!(in_jul, ["z-high", "0-low"]);

        let timeless: Vec<&str> = index.supporting_ids("acme", f64::NAN).collect();
        assert_eq!(timeless, ["a-expired", "z-high", "0-low"]);
    }

    #[test]
    fn unscored_supporting_memory_does_not_outrank_scored_plain_fact() {
        let unscored = mem("b-unscored", Some("acme"));
        let mut scored_fact = mem("a-scored", Some("acme"));
        scored_fact
            .frontmatter
            .set("importance", serde_json::json!({"score": 0.35}));
        assert!(supporting_sort_key(&unscored).0 <= supporting_sort_key(&scored_fact).0);
        let files = [unscored, scored_fact];
        let resolve = |reference: &str| reference.trim().to_lowercase();
        let index = EntityIndex::build(files.iter(), &resolve);
        let ordered: Vec<&str> = index.supporting_ids("acme", f64::NAN).collect();
        assert_eq!(ordered, ["a-scored", "b-unscored"]);
    }
}

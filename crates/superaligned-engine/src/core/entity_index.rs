use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use crate::core::entity_alias::normalize_entity;
use crate::core::temporal::{
    effective_invalid_at, effective_valid_at, is_derived, is_indexable, parse_instant,
};
use crate::core::types::{MemoryFile, MemoryFrontmatter};
use crate::core::vocab::DEFAULT_BASE_IMPORTANCE;

#[derive(Clone, Copy, Debug, PartialEq)]
struct SupportingEntry {
    member_idx: usize,
    importance: f64,
    time_ms: f64,
    start_ms: f64,
    end_ms: f64,
}

impl SupportingEntry {
    fn of(file: &MemoryFile, member_idx: usize) -> Option<Self> {
        if !is_indexable(&file.frontmatter) || is_derived(&file.frontmatter) {
            return None;
        }
        let (importance, time_ms) = supporting_sort_key(file);
        let (start_ms, end_ms) = validity_bounds(&file.frontmatter);
        Some(Self {
            member_idx,
            importance,
            time_ms,
            start_ms,
            end_ms,
        })
    }

    fn order(&self, other: &Self) -> Ordering {
        other
            .importance
            .total_cmp(&self.importance)
            .then_with(|| other.time_ms.total_cmp(&self.time_ms))
            .then_with(|| self.member_idx.cmp(&other.member_idx))
    }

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
        Some(raw) => parse_instant(raw).unwrap_or(f64::INFINITY),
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
    candidates: Vec<(String, SupportingEntry)>,
}

fn membership<'a>(
    file: &'a MemoryFile,
    resolve: &dyn Fn(&str) -> String,
) -> Option<(String, &'a str)> {
    let reference = file.frontmatter.get("entityRef")?.as_str()?.trim();
    let id = file.frontmatter.id()?;
    Some((normalize_entity(&resolve(reference)), id))
}

#[derive(Clone, Debug, Default, PartialEq)]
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
            let Some((identity, id)) = membership(file, resolve) else {
                continue;
            };
            let bucket = buckets.entry(identity).or_default();
            if !bucket.seen.insert(id.to_owned()) {
                continue;
            }
            bucket.ids.push(id.to_owned());
            if let Some(entry) = SupportingEntry::of(file, 0) {
                bucket.candidates.push((id.to_owned(), entry));
            }
        }
        let mut members: HashMap<String, Vec<String>> = HashMap::with_capacity(buckets.len());
        let mut supporting: HashMap<String, Vec<SupportingEntry>> =
            HashMap::with_capacity(buckets.len());
        for (identity, mut bucket) in buckets {
            bucket.ids.sort_unstable();
            let mut entries: Vec<SupportingEntry> = bucket
                .candidates
                .into_iter()
                .filter_map(|(id, entry)| {
                    let member_idx = bucket.ids.binary_search(&id).ok()?;
                    Some(SupportingEntry {
                        member_idx,
                        ..entry
                    })
                })
                .collect();
            entries.sort_by(SupportingEntry::order);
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

    pub fn add(&mut self, file: &MemoryFile, resolve: &dyn Fn(&str) -> String) {
        let Some((identity, id)) = membership(file, resolve) else {
            return;
        };
        let ids = self.members.entry(identity.clone()).or_default();
        let Err(at) = ids.binary_search_by(|held| held.as_str().cmp(id)) else {
            return;
        };
        ids.insert(at, id.to_owned());
        if let Some(entries) = self.supporting.get_mut(&identity) {
            for entry in entries.iter_mut().filter(|entry| entry.member_idx >= at) {
                entry.member_idx += 1;
            }
        }
        if let Some(entry) = SupportingEntry::of(file, at) {
            let entries = self.supporting.entry(identity).or_default();
            let place = entries.partition_point(|held| held.order(&entry).is_lt());
            entries.insert(place, entry);
        }
    }

    pub fn remove(&mut self, file: &MemoryFile, resolve: &dyn Fn(&str) -> String) {
        let Some((identity, id)) = membership(file, resolve) else {
            return;
        };
        let Some(ids) = self.members.get_mut(&identity) else {
            return;
        };
        let Ok(at) = ids.binary_search_by(|held| held.as_str().cmp(id)) else {
            return;
        };
        ids.remove(at);
        if ids.is_empty() {
            self.members.remove(&identity);
        }
        if let Some(entries) = self.supporting.get_mut(&identity) {
            entries.retain_mut(|entry| {
                let kept = entry.member_idx != at;
                entry.member_idx -= usize::from(entry.member_idx > at);
                kept
            });
            if entries.is_empty() {
                self.supporting.remove(&identity);
            }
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

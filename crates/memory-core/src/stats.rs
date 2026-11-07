use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::js_text::is_js_whitespace;
use crate::temporal::{effective_invalid_at, effective_valid_at, is_current, parse_instant};
use crate::types::{MemoryFile, MemoryFrontmatter};

pub const DAY_MS: f64 = 86_400_000.0;
const EXTREMES: usize = 32;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StatsItem {
    pub id: String,
    pub preview: String,
    pub created: String,
    #[serde(default)]
    pub updated: String,
    pub access_count: f64,
    pub last_accessed: Option<f64>,
    pub subject: bool,
}

impl StatsItem {
    fn of(file: &MemoryFile) -> Self {
        let mut preview = String::new();
        let mut space = false;
        let mut units = 0;
        for c in file.content.chars() {
            if is_js_whitespace(c) {
                space = true;
                continue;
            }
            if space && units < 140 {
                preview.push(' ');
                units += 1;
            }
            space = false;
            if units + c.len_utf16() > 140 {
                break;
            }
            preview.push(c);
            units += c.len_utf16();
        }
        Self {
            id: file.frontmatter.id().unwrap_or_default().to_owned(),
            preview,
            created: file.frontmatter.created().unwrap_or_default().to_owned(),
            updated: file
                .frontmatter
                .get("updated")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_owned(),
            access_count: access_of(&file.frontmatter).0,
            last_accessed: access_of(&file.frontmatter).1,
            subject: file.frontmatter.get("subject").is_some(),
        }
    }
}

fn access_of(fm: &MemoryFrontmatter) -> (f64, Option<f64>) {
    let count = fm
        .get("accessCount")
        .and_then(|n| n.as_f64())
        .filter(|n| n.is_finite())
        .map_or(0.0, |n| n.max(0.0));
    let last = fm
        .get("lastAccessed")
        .and_then(|s| s.as_str())
        .and_then(parse_instant);
    (count, last)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transition {
    pub at: f64,
    pub add: bool,
    pub item: StatsItem,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UpdateCount {
    pub at: String,
    pub count: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MemoryStats {
    pub stored: u64,
    pub current: u64,
    pub accessed: u64,
    pub recorded_accesses: f64,
    pub subject_attributed: u64,
    pub dated: u64,
    pub created_sum: i128,
    pub created_days: BTreeMap<i64, u64>,
    pub accessed_days: BTreeMap<i64, u64>,
    #[serde(default)]
    pub created_instants: BTreeMap<i64, u64>,
    #[serde(default)]
    pub accessed_instants: BTreeMap<i64, u64>,
    pub oldest: Vec<StatsItem>,
    pub newest: Vec<StatsItem>,
    pub transitions: Vec<Transition>,
    pub last_write: Option<String>,
    #[serde(default)]
    pub updated_instants: BTreeMap<i64, UpdateCount>,
    pub at: f64,
    pub needs_rebuild: bool,
}

fn count(value: &mut u64, add: bool) {
    *value = if add {
        value.saturating_add(1)
    } else {
        value.saturating_sub(1)
    };
}

fn day_count(days: &mut BTreeMap<i64, u64>, at: f64, add: bool) {
    let day = (at / DAY_MS).floor() as i64;
    let n = days.entry(day).or_default();
    count(n, add);
    if *n == 0 {
        days.remove(&day);
    }
}

fn instant_count(counts: &mut BTreeMap<i64, u64>, at: f64, add: bool) {
    let stamp = at as i64;
    let n = counts.entry(stamp).or_default();
    count(n, add);
    if *n == 0 {
        counts.remove(&stamp);
    }
}

impl MemoryStats {
    fn contribution(&mut self, item: &StatsItem, add: bool) {
        count(&mut self.current, add);
        self.access_part(item.access_count, item.last_accessed, add);
        if item.subject {
            count(&mut self.subject_attributed, add);
        }
        if let Some(at) = parse_instant(&item.updated) {
            let stamp = at as i64;
            let bucket = self
                .updated_instants
                .entry(stamp)
                .or_insert_with(|| UpdateCount {
                    at: item.updated.clone(),
                    count: 0,
                });
            count(&mut bucket.count, add);
            if bucket.count == 0 {
                self.updated_instants.remove(&stamp);
            }
            self.last_write = self
                .updated_instants
                .last_key_value()
                .map(|(_, row)| row.at.clone());
        }
        if let Some(at) = parse_instant(&item.created).filter(|at| *at <= self.at) {
            count(&mut self.dated, add);
            self.created_sum += if add { at as i128 } else { -(at as i128) };
            day_count(&mut self.created_days, at, add);
            instant_count(&mut self.created_instants, at, add);
            self.oldest.retain(|old| old.id != item.id);
            self.newest.retain(|old| old.id != item.id);
            if add {
                self.oldest.push(item.clone());
                self.newest.push(item.clone());
            }
            let cmp = |a: &StatsItem, b: &StatsItem| {
                a.created.cmp(&b.created).then_with(|| a.id.cmp(&b.id))
            };
            self.oldest.sort_by(cmp);
            self.newest.sort_by(|a, b| cmp(b, a));
            self.oldest.truncate(EXTREMES);
            self.newest.truncate(EXTREMES);
            if !add
                && (self.oldest.len() < self.dated.min(5) as usize
                    || self.newest.len() < self.dated.min(5) as usize)
            {
                self.needs_rebuild = true;
            }
        }
    }

    fn access_part(&mut self, access_count: f64, last_accessed: Option<f64>, add: bool) {
        if access_count > 0.0 || last_accessed.is_some() {
            count(&mut self.accessed, add);
        }
        self.recorded_accesses += if add { access_count } else { -access_count };
        if let Some(at) = last_accessed {
            day_count(&mut self.accessed_days, at, add);
            instant_count(&mut self.accessed_instants, at, add);
        }
    }

    /// An access bump: the same deltas `apply` would make for a change that
    /// touched only `accessCount` and `lastAccessed`, without the content a
    /// full item needs.
    pub fn apply_access(
        &mut self,
        before: &MemoryFrontmatter,
        after: &MemoryFrontmatter,
        now: f64,
    ) {
        self.advance(now);
        let (old_count, old_last) = access_of(before);
        let (new_count, new_last) = access_of(after);
        if is_current(after, now) {
            self.access_part(old_count, old_last, false);
            self.access_part(new_count, new_last, true);
        }
        let id = after.id().unwrap_or_default();
        let items = self
            .oldest
            .iter_mut()
            .chain(self.newest.iter_mut())
            .chain(self.transitions.iter_mut().map(|t| &mut t.item));
        for item in items.filter(|item| item.id == id) {
            item.access_count = new_count;
            item.last_accessed = new_last;
        }
    }

    pub fn advance(&mut self, now: f64) {
        if self.at == now {
            return;
        }
        self.at = now;
        let transitions = std::mem::take(&mut self.transitions);
        for transition in transitions {
            if transition.at <= now {
                self.contribution(&transition.item, transition.add);
            } else {
                self.transitions.push(transition);
            }
        }
    }

    pub fn apply(&mut self, before: Option<&MemoryFile>, after: Option<&MemoryFile>, now: f64) {
        self.advance(now);
        if let Some(file) = before {
            count(&mut self.stored, false);
            let item = StatsItem::of(file);
            self.transitions.retain(|event| event.item.id != item.id);
            if is_current(&file.frontmatter, now) {
                self.contribution(&item, false);
            }
        }
        let Some(file) = after else {
            return;
        };
        count(&mut self.stored, true);
        let item = StatsItem::of(file);
        if is_current(&file.frontmatter, now) {
            self.contribution(&item, true);
        }
        if let Some(at) = effective_valid_at(&file.frontmatter)
            .and_then(parse_instant)
            .filter(|at| *at > now)
            && is_current(&file.frontmatter, at)
        {
            self.transitions.push(Transition {
                at,
                add: true,
                item: item.clone(),
            });
        }
        if let Some(at) = effective_invalid_at(&file.frontmatter)
            .and_then(parse_instant)
            .filter(|at| *at > now)
            && is_current(&file.frontmatter, at - 1.0)
        {
            self.transitions.push(Transition {
                at,
                add: false,
                item,
            });
        }
    }

    pub fn rebuild(files: &[MemoryFile], now: f64) -> Self {
        let mut row = Self::default();
        for file in files {
            row.apply(None, Some(file), now);
        }
        row.needs_rebuild = false;
        row
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{MemoryCategory, MemoryFrontmatter};

    fn file(id: &str) -> MemoryFile {
        MemoryFile {
            locator: id.to_owned(),
            frontmatter: MemoryFrontmatter::new(
                id,
                MemoryCategory::Fact,
                "2026-01-01T00:00:00.000Z",
                "2026-01-01T00:00:00.000Z",
                "test",
                "main",
            ),
            content: format!("memory {id}"),
        }
    }

    #[test]
    fn access_update_and_removal_match_a_rebuild() {
        let now = parse_instant("2026-01-03T12:00:00.000Z").unwrap_or_default();
        let a = file("a");
        let b = file("b");
        let mut row = MemoryStats::rebuild(&[a.clone(), b.clone()], now);
        let mut used = a.clone();
        used.frontmatter.set("accessCount", 2.0);
        used.frontmatter
            .set("lastAccessed", "2026-01-03T00:00:00.000Z");
        row.apply(Some(&a), Some(&used), now);
        assert_eq!(row, MemoryStats::rebuild(&[used.clone(), b.clone()], now));
        row.apply(Some(&b), None, now);
        assert_eq!(row, MemoryStats::rebuild(&[used], now));
    }

    #[test]
    fn scheduled_validity_changes_counts_without_a_write() {
        let start = parse_instant("2026-01-02T00:00:00.000Z").unwrap_or_default();
        let mut a = file("a");
        a.frontmatter.set("invalid_at", "2026-01-03T00:00:00.000Z");
        let mut b = file("b");
        b.frontmatter.set("valid_at", "2026-01-03T00:00:00.000Z");
        let mut row = MemoryStats::rebuild(&[a.clone(), b.clone()], start);
        assert_eq!(row.current, 1);
        row.advance(start + DAY_MS);
        let rebuilt = MemoryStats::rebuild(&[a, b], start + DAY_MS);
        assert_eq!(row.current, rebuilt.current);
        assert_eq!(row.created_days, rebuilt.created_days);
        assert_eq!(row.newest, rebuilt.newest);
        assert!(row.transitions.is_empty());
    }

    #[test]
    fn automatic_expiry_marks_an_exhausted_extrema_cache_for_repair() {
        let now = parse_instant("2026-01-02T00:00:00.000Z").unwrap_or_default();
        let mut files = Vec::new();
        for n in 0..40 {
            let mut memory = file(&format!("{n:02}"));
            if n < 35 {
                memory
                    .frontmatter
                    .set("invalid_at", "2026-01-03T00:00:00.000Z");
            }
            files.push(memory);
        }
        let mut row = MemoryStats::rebuild(&files, now);
        assert!(!row.needs_rebuild);
        row.advance(now + DAY_MS);
        assert_eq!(row.current, 5);
        assert!(row.oldest.is_empty());
        assert!(row.needs_rebuild);
        let rebuilt = MemoryStats::rebuild(&files, now + DAY_MS);
        assert_eq!(rebuilt.oldest.len(), 5);
    }

    #[test]
    fn last_write_tracks_current_records_through_removal_and_expiry() {
        let now = parse_instant("2026-01-03T00:00:00.000Z").unwrap_or_default();
        let mut a = file("a");
        a.frontmatter.set("updated", "2026-01-02T00:00:00.000Z");
        let mut inactive = file("inactive");
        inactive
            .frontmatter
            .set("valid_at", "2026-07-01T00:00:00.000Z");
        inactive
            .frontmatter
            .set("updated", "2026-07-01T09:00:00.000Z");
        let mut latest = file("latest");
        latest
            .frontmatter
            .set("updated", "2026-01-03T00:00:00.000Z");
        latest
            .frontmatter
            .set("invalid_at", "2026-01-04T00:00:00.000Z");
        let mut row = MemoryStats::rebuild(&[a.clone(), inactive.clone(), latest.clone()], now);
        assert_eq!(row.last_write.as_deref(), Some("2026-01-03T00:00:00.000Z"));
        row.apply(Some(&latest), None, now);
        assert_eq!(row.last_write.as_deref(), Some("2026-01-02T00:00:00.000Z"));
        assert_eq!(
            row,
            MemoryStats::rebuild(&[a.clone(), inactive.clone()], now)
        );
        row.apply(None, Some(&latest), now);
        row.advance(now + DAY_MS);
        assert_eq!(row.last_write.as_deref(), Some("2026-01-02T00:00:00.000Z"));
        let rebuilt = MemoryStats::rebuild(&[a, inactive, latest], now + DAY_MS);
        assert_eq!(row.last_write, rebuilt.last_write);
        assert_eq!(row.updated_instants, rebuilt.updated_instants);
    }

    #[test]
    fn an_access_bump_matches_the_full_apply_without_content() {
        let now = parse_instant("2026-01-05T00:00:00.000Z").unwrap_or(0.0);
        let files: Vec<MemoryFile> = ["a", "b", "c"].iter().map(|id| file(id)).collect();
        let mut bumped = files[1].clone();
        bumped.frontmatter.set("accessCount", 3.0);
        bumped
            .frontmatter
            .set("lastAccessed", "2026-01-04T00:00:00.000Z");
        let mut full = MemoryStats::rebuild(&files, now);
        let mut narrow = full.clone();
        full.apply(Some(&files[1]), Some(&bumped), now);
        narrow.apply_access(&files[1].frontmatter, &bumped.frontmatter, now);
        narrow.needs_rebuild = full.needs_rebuild;
        assert_eq!(full, narrow);
        assert_eq!(narrow.recorded_accesses, 3.0);
        assert_eq!(narrow.accessed, 1);
    }
}

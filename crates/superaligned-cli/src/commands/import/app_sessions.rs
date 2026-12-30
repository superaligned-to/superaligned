use std::collections::BTreeSet;
use std::path::Path;

use superaligned_engine::core::compat::state_dir;

use super::{ImportItem, ItemKind};

const MAX_ID_LEN: usize = 128;
const ROLLOUT_TIME_LEN: usize = "2026-12-29T20-19-53-".len();

fn is_plain_id(id: &str) -> bool {
    (1..=MAX_ID_LEN).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(super) fn load(home: &str) -> BTreeSet<String> {
    let raw = std::fs::read(Path::new(&state_dir(home)).join("app-sessions")).unwrap_or_default();
    String::from_utf8_lossy(&raw)
        .lines()
        .map(str::trim)
        .filter(|id| is_plain_id(id))
        .map(str::to_owned)
        .collect()
}

pub(super) fn owns(ids: &BTreeSet<String>, item: &ImportItem) -> bool {
    if item.kind != ItemKind::Session && !item.source_key.starts_with("file:") {
        return false;
    }
    item.source_key.rsplit(['/', '\\', ':', '#']).any(|part| {
        let stem = part.rsplit_once('.').map_or(part, |(stem, _)| stem);
        let rollout = stem
            .strip_prefix("rollout-")
            .and_then(|rest| rest.get(ROLLOUT_TIME_LEN..));
        ids.contains(part) || ids.contains(stem) || rollout.is_some_and(|id| ids.contains(id))
    })
}

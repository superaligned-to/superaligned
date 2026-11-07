//! Which memories each of this process's commits changed, keyed by the
//! projection revision the commit moved to. A reader that knows every
//! revision in a range knows exactly what changed in it; a gap means another
//! process wrote, and the reader must scan.

use std::collections::{BTreeSet, VecDeque};
use std::sync::Mutex;

const HELD: usize = 1024;

#[derive(Default)]
pub(crate) struct ChangeLog {
    entries: Mutex<VecDeque<(i64, Vec<String>)>>,
}

impl ChangeLog {
    pub(crate) fn record(&self, rev: i64, ids: Vec<String>) {
        let mut e = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        e.push_back((rev, ids));
        if e.len() > HELD {
            e.pop_front();
        }
    }

    /// The ids changed by revisions `from` (exclusive) to `to` (inclusive), when
    /// this process made every one of them.
    pub(crate) fn since(&self, from: &str, to: &str) -> Option<Vec<String>> {
        let (fp, from) = split(from)?;
        let (tp, to) = split(to)?;
        if fp != tp || to < from {
            return None;
        }
        let e = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        let mut ids = BTreeSet::new();
        let mut held = 0;
        for (rev, changed) in e.iter().filter(|(r, _)| *r > from && *r <= to) {
            let _ = rev;
            held += 1;
            ids.extend(changed.iter().cloned());
        }
        (held == to - from).then(|| ids.into_iter().collect())
    }
}

fn split(rev: &str) -> Option<(&str, i64)> {
    let (prefix, n) = rev.rsplit_once(':')?;
    Some((prefix, n.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_answers_only_when_every_revision_in_it_is_held() {
        let log = ChangeLog::default();
        log.record(4, vec!["a".into()]);
        log.record(5, vec!["b".into(), "a".into()]);
        log.record(7, vec!["c".into()]);
        assert_eq!(
            log.since("db:3", "db:5"),
            Some(vec!["a".into(), "b".into()])
        );
        assert_eq!(log.since("db:5", "db:5"), Some(Vec::new()));
        assert_eq!(log.since("db:5", "db:7"), None);
        assert_eq!(log.since("db:3", "other:5"), None);
        assert_eq!(log.since("db:5", "db:4"), None);
    }
}

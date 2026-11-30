//! Which entity names mean the same thing, and which deliberately do not
//!.
//!
//! An entity's identity used to be its lowercased name, so `orbit` and
//! `project:orbit` were unrelated with no way to say otherwise. Merging
//! resolves on read rather than rewriting records, which is what makes a wrong
//! merge correctable by editing one line instead of restoring a corpus.
//!
//! Decisions are `alias` nodes scoped by namespace; this module owns the
//! table they build.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::core::namespaces::namespace_set;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Same,
    Distinct,
}

impl Verdict {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Verdict::Same => "same",
            Verdict::Distinct => "distinct",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AliasEntry {
    /// The name that gives way. Compared after normalisation.
    pub from: String,
    /// The name it resolves to. For a `distinct` verdict, simply the other name.
    pub to: String,
    pub verdict: Verdict,
    #[serde(default)]
    pub at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[must_use]
pub fn normalize_entity(entity_ref: &str) -> String {
    entity_ref.trim().to_lowercase()
}

/// The pair key: the two normalised names in sorted order, NUL-joined. Sorting
/// is `Array.prototype.sort()` order in Node and `Ord` here; both are
/// code-unit/code-point order on the ASCII names the store writes.
fn pair_key(a: &str, b: &str) -> String {
    let mut parts = [normalize_entity(a), normalize_entity(b)];
    parts.sort();
    format!("{}\u{0}{}", parts[0], parts[1])
}

/// A decision for a pair, or the pair as it was first recorded.
#[derive(Clone, Debug, PartialEq)]
struct Decision {
    key: String,
    entry: AliasEntry,
}

/// The alias table: the read side of the file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AliasTable {
    /// Decision order preserved: a later entry for a pair supersedes an earlier
    /// one, so editing the table is appending to it and the file is its own
    /// history.
    decisions: Vec<Decision>,
    entries: Vec<AliasEntry>,
    canon: HashMap<String, String>,
}

impl AliasTable {
    /// The name a reference resolves to, or the reference itself. Chains are
    /// legal — a merged into b, b into c — but a cycle would spin, so the walk
    /// carries the names it has seen and stops on a repeat.
    #[must_use]
    pub fn resolve(&self, entity_ref: &str) -> String {
        let mut current = normalize_entity(entity_ref);
        let mut walked: Vec<String> = vec![current.clone()];
        loop {
            let next = self.canonical(&current);
            match next {
                Some(next) if !walked.contains(&next) => {
                    walked.push(next.clone());
                    current = next;
                }
                _ => return current,
            }
        }
    }

    fn canonical(&self, from: &str) -> Option<String> {
        self.canon.get(from).cloned()
    }

    #[must_use]
    pub fn direct_target(&self, name: &str) -> Option<String> {
        self.canon.get(&normalize_entity(name)).cloned()
    }

    /// Whether this pair has already been decided, in either direction.
    #[must_use]
    pub fn decided(&self, a: &str, b: &str) -> bool {
        let key = pair_key(a, b);
        self.decisions.iter().any(|decision| decision.key == key)
    }

    #[must_use]
    pub fn entries(&self) -> &[AliasEntry] {
        &self.entries
    }
}

/// Builds the table from entries: a later entry for a pair supersedes an
/// earlier one.
#[must_use]
pub fn build_alias_table(entries: &[AliasEntry]) -> AliasTable {
    let mut decisions: Vec<Decision> = Vec::new();
    for entry in entries {
        let key = pair_key(&entry.from, &entry.to);
        match decisions.iter_mut().find(|decision| decision.key == key) {
            Some(decision) => decision.entry = entry.clone(),
            None => decisions.push(Decision {
                key,
                entry: entry.clone(),
            }),
        }
    }
    let entries: Vec<AliasEntry> = decisions
        .iter()
        .map(|decision| decision.entry.clone())
        .collect();
    // The last `same` decision whose `from` is this name wins, matching the
    // Map write order in `buildAliasTable`.
    let canon = entries
        .iter()
        .filter(|entry| entry.verdict == Verdict::Same)
        .map(|entry| (normalize_entity(&entry.from), normalize_entity(&entry.to)))
        .collect();
    AliasTable {
        entries,
        decisions,
        canon,
    }
}

/// A deterministic order for merging alias tables from an authorized set.
#[must_use]
pub fn namespace_order(namespaces: &[String]) -> Vec<String> {
    namespace_set(namespaces)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same(from: &str, to: &str) -> AliasEntry {
        AliasEntry {
            from: from.to_owned(),
            to: to.to_owned(),
            verdict: Verdict::Same,
            at: "2026-03-01T00:00:00.000Z".to_owned(),
            reason: None,
        }
    }

    #[test]
    fn a_name_resolves_to_itself_without_a_table() {
        let table = build_alias_table(&[]);
        assert_eq!(table.resolve("Orbit"), "orbit");
        assert_eq!(table.resolve("  project:Orbit "), "project:orbit");
        assert!(!table.decided("a", "b"));
        assert!(table.entries().is_empty());
    }

    #[test]
    fn a_same_verdict_folds_two_names_and_a_distinct_verdict_does_not() {
        let table = build_alias_table(&[same("project:orbit", "orbit")]);
        assert_eq!(table.resolve("project:orbit"), "orbit");
        assert_eq!(table.resolve("Project:Orbit"), "orbit");
        assert_eq!(table.resolve("orbit"), "orbit");
        assert!(table.decided("orbit", "project:orbit"));
        assert!(table.decided("project:orbit", "orbit"), "either direction");
        assert_eq!(table.entries().len(), 1);

        let distinct = build_alias_table(&[AliasEntry {
            verdict: Verdict::Distinct,
            ..same("chris a", "chris b")
        }]);
        assert_eq!(distinct.resolve("chris a"), "chris a");
        assert_eq!(distinct.resolve("chris b"), "chris b");
        assert!(distinct.decided("chris a", "chris b"));
    }

    #[test]
    fn a_later_entry_for_a_pair_supersedes_an_earlier_one() {
        let table = build_alias_table(&[same("project:orbit", "orbit"), same("orbit", "core")]);
        assert_eq!(table.resolve("project:orbit"), "core", "the chain settles");
        let reversed = build_alias_table(&[
            same("orbit", "core"),
            AliasEntry {
                verdict: Verdict::Distinct,
                ..same("orbit", "core")
            },
        ]);
        assert_eq!(reversed.resolve("orbit"), "orbit", "the later verdict wins");
        assert!(reversed.decided("orbit", "core"));
    }

    #[test]
    fn a_cycle_terminates_rather_than_spinning() {
        let table = build_alias_table(&[same("a", "b"), same("b", "a")]);
        let resolved = table.resolve("a");
        assert!(resolved == "a" || resolved == "b", "got {resolved}");
        let long = build_alias_table(&[same("a", "b"), same("b", "c"), same("c", "a")]);
        let resolved = long.resolve("a");
        assert!(["a", "b", "c"].contains(&resolved.as_str()));
    }

    #[test]
    fn pair_decisions_ignore_order_and_case() {
        let table = build_alias_table(&[same("Orbit", "Project:Orbit")]);
        assert!(table.decided("project:orbit", "orbit"));
        assert!(table.decided("orbit", "PROJECT:ORBIT"));
        assert!(!table.decided("orbit", "atlas"));
    }

    #[test]
    fn namespace_order_is_canonical_and_policy_agnostic() {
        let namespaces = vec!["zeta".to_owned(), "alpha".to_owned(), "beta".to_owned()];
        assert_eq!(namespace_order(&namespaces), ["alpha", "beta", "zeta"]);
    }
}

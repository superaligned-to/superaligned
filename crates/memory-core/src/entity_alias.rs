//! Which entity names mean the same thing, and which deliberately do not
//! (ported from `apps/server/src/entity-alias.ts`).
//!
//! An entity's identity used to be its lowercased name, so `nevermem` and
//! `project:nevermem` were unrelated with no way to say otherwise. Merging
//! resolves on read rather than rewriting records, which is what makes a wrong
//! merge correctable by editing one line instead of restoring a corpus.
//!
//! One file per namespace (the store reads it); a merge decided for one tenant
//! cannot reach another because it is not physically in their file — the
//! invariant holds by layout rather than by a filter someone has to remember.
//! This module owns the table the file deserialises into.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::js_text::{js_to_lowercase, js_trim};
use crate::namespaces::{encode_namespace, namespace_set};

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
    pub at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[must_use]
pub fn normalize_entity(entity_ref: &str) -> String {
    js_to_lowercase(js_trim(entity_ref))
}

/// `<dataDir>/<encoded namespace>/aliases.jsonl`, the one file per namespace.
#[must_use]
pub fn alias_path_for(data_dir: &str, namespace: &str) -> String {
    format!(
        "{}/aliases.jsonl",
        join_path(data_dir, &encode_namespace(namespace))
    )
}

fn join_path(base: &str, name: &str) -> String {
    let base = base.trim_end_matches('/');
    format!("{base}/{name}")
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

/// One line of the aliases file as the reader accepts it: a JSON object with
/// string `from`/`to` and a `same`/`distinct` verdict. A malformed line, a
/// wrong shape or a bad verdict answers `None` and loses one decision, not
/// every decision — a hand-edited file is the point.
#[must_use]
pub fn parse_alias_line(line: &str) -> Option<AliasEntry> {
    let trimmed = js_trim(line);
    if trimmed.is_empty() {
        return None;
    }
    let parsed = crate::js_json::JsonValue::from_json_str(trimmed).ok()?;
    let from = parsed.get("from")?.as_str()?.to_owned();
    let to = parsed.get("to")?.as_str()?.to_owned();
    let verdict = match parsed.get("verdict")?.as_str()? {
        "same" => Verdict::Same,
        "distinct" => Verdict::Distinct,
        _ => return None,
    };
    Some(AliasEntry {
        from,
        to,
        verdict,
        at: parsed
            .get("at")
            .and_then(crate::js_json::JsonValue::as_str)
            .unwrap_or_default()
            .to_owned(),
        reason: parsed
            .get("reason")
            .and_then(crate::js_json::JsonValue::as_str)
            .map(str::to_owned),
    })
}

/// Every accepted entry of a whole aliases file.
#[must_use]
pub fn parse_alias_entries(raw: &str) -> Vec<AliasEntry> {
    raw.split('\n').filter_map(parse_alias_line).collect()
}

/// A deterministic order for merging alias tables from an authorized set.
#[must_use]
pub fn namespace_order(namespaces: &[String]) -> Vec<String> {
    namespace_set(namespaces)
}

/// The `JSON.stringify` line `appendAliasEntries` writes for one entry.
#[must_use]
pub fn alias_line(entry: &AliasEntry) -> String {
    let mut value = crate::js_json::JsonValue::Object(Vec::new());
    value.object_insert(
        "from",
        crate::js_json::JsonValue::String(entry.from.clone()),
    );
    value.object_insert("to", crate::js_json::JsonValue::String(entry.to.clone()));
    value.object_insert(
        "verdict",
        crate::js_json::JsonValue::String(entry.verdict.as_str().to_owned()),
    );
    value.object_insert("at", crate::js_json::JsonValue::String(entry.at.clone()));
    if let Some(reason) = &entry.reason {
        value.object_insert("reason", crate::js_json::JsonValue::String(reason.clone()));
    }
    format!("{}\n", value.to_json_string())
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
        assert_eq!(table.resolve("Nevermem"), "nevermem");
        assert_eq!(table.resolve("  project:Nevermem "), "project:nevermem");
        assert!(!table.decided("a", "b"));
        assert!(table.entries().is_empty());
    }

    #[test]
    fn a_same_verdict_folds_two_names_and_a_distinct_verdict_does_not() {
        let table = build_alias_table(&[same("project:nevermem", "nevermem")]);
        assert_eq!(table.resolve("project:nevermem"), "nevermem");
        assert_eq!(table.resolve("Project:Nevermem"), "nevermem");
        assert_eq!(table.resolve("nevermem"), "nevermem");
        assert!(table.decided("nevermem", "project:nevermem"));
        assert!(
            table.decided("project:nevermem", "nevermem"),
            "either direction"
        );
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
        let table = build_alias_table(&[
            same("project:nevermem", "nevermem"),
            same("nevermem", "core"),
        ]);
        assert_eq!(
            table.resolve("project:nevermem"),
            "core",
            "the chain settles"
        );
        let reversed = build_alias_table(&[
            same("nevermem", "core"),
            AliasEntry {
                verdict: Verdict::Distinct,
                ..same("nevermem", "core")
            },
        ]);
        assert_eq!(
            reversed.resolve("nevermem"),
            "nevermem",
            "the later verdict wins"
        );
        assert!(reversed.decided("nevermem", "core"));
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
        let table = build_alias_table(&[same("Nevermem", "Project:Nevermem")]);
        assert!(table.decided("project:nevermem", "nevermem"));
        assert!(table.decided("nevermem", "PROJECT:NEVERMEM"));
        assert!(!table.decided("nevermem", "endurance"));
    }

    #[test]
    fn the_reader_accepts_the_shape_and_drops_one_bad_line() {
        let raw = concat!(
            "{\"from\":\"project:nevermem\",\"to\":\"nevermem\",\"verdict\":\"same\",\"at\":\"t\"}\n",
            "not json\n",
            "{\"from\":\"a\",\"verdict\":\"same\"}\n",
            "{\"from\":\"a\",\"to\":\"b\",\"verdict\":\"maybe\"}\n",
            "\n",
            "{\"from\":\"chris a\",\"to\":\"chris b\",\"verdict\":\"distinct\",\"at\":\"t2\",\"reason\":\"two people\"}\n"
        );
        let entries = parse_alias_entries(raw);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].from, "project:nevermem");
        assert_eq!(entries[0].at, "t");
        assert_eq!(entries[0].reason, None);
        assert_eq!(entries[1].reason.as_deref(), Some("two people"));
    }

    #[test]
    fn an_entry_without_a_stamp_reads_its_at_as_empty() {
        let parsed = parse_alias_line("{\"from\":\"a\",\"to\":\"b\",\"verdict\":\"same\"}");
        assert_eq!(parsed.map(|entry| entry.at), Some(String::new()));
    }

    #[test]
    fn namespace_order_is_canonical_and_policy_agnostic() {
        let namespaces = vec!["zeta".to_owned(), "alpha".to_owned(), "beta".to_owned()];
        assert_eq!(namespace_order(&namespaces), ["alpha", "beta", "zeta"]);
    }

    #[test]
    fn an_alias_line_round_trips_through_the_reader() {
        let entry = AliasEntry {
            reason: Some("one person, two spellings".to_owned()),
            ..same("project:nevermem", "nevermem")
        };
        let line = alias_line(&entry);
        assert!(line.ends_with('\n'));
        assert_eq!(parse_alias_line(&line), Some(entry.clone()));
        assert_eq!(
            line,
            "{\"from\":\"project:nevermem\",\"to\":\"nevermem\",\"verdict\":\"same\",\"at\":\"2026-03-01T00:00:00.000Z\",\"reason\":\"one person, two spellings\"}\n"
        );
    }

    #[test]
    fn the_alias_path_encodes_the_namespace() {
        assert_eq!(alias_path_for("/data", "team"), "/data/team/aliases.jsonl");
        assert_eq!(
            alias_path_for("/data/", "team eu"),
            "/data/team~0020eu/aliases.jsonl"
        );
    }
}

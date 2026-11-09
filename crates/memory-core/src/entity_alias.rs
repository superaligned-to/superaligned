//! Which entity names mean the same thing, and which deliberately do not
//! (ported from `apps/server/src/entity-alias.ts`).
//!
//! An entity's identity used to be its lowercased name, so `orbit` and
//! `project:orbit` were unrelated with no way to say otherwise. Merging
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

/// `<data_dir>/<encoded namespace>/aliases.jsonl`, the one file per namespace.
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

pub const ALIAS_NAME_MAX: usize = 200;

const REPLACED: &str = "alias replaced";
const REMOVED: &str = "alias removed";
const RESTORED: &str = "alias restored";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AliasError {
    Empty,
    Loop(String),
    NotAliased(String),
    BadName,
    Canonical(String),
}

impl std::fmt::Display for AliasError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AliasError::Empty => f.write_str("an alias needs a name and an entity"),
            AliasError::Loop(name) => write!(f, "{name} cannot be an alias of itself"),
            AliasError::NotAliased(name) => write!(f, "{name} is not an alias"),
            AliasError::BadName => {
                f.write_str("an alias name must be plain text of at most 200 characters")
            }
            AliasError::Canonical(name) => {
                write!(f, "{name} is already the target of other aliases")
            }
        }
    }
}

impl std::error::Error for AliasError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub at: String,
    pub batch: String,
    pub note: String,
}

impl Stamp {
    fn entry(&self, from: &str, to: &str, verdict: Verdict, label: Option<&str>) -> AliasEntry {
        let origin = format!("batch {}; note {}", self.batch, self.note);
        let reason = match label {
            Some(label) => format!("{label}; {origin}"),
            None => origin,
        };

        AliasEntry {
            from: from.to_owned(),
            to: to.to_owned(),
            verdict,
            at: self.at.clone(),
            reason: Some(reason),
        }
    }
}

#[must_use]
pub fn normalize_alias_name(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();

    js_to_lowercase(&words.join(" "))
}

fn replay(entries: &[AliasEntry], from: &str) -> Vec<String> {
    let mut stack: Vec<String> = Vec::new();

    for e in entries
        .iter()
        .filter(|e| normalize_alias_name(&e.from) == from)
    {
        match (e.verdict, e.reason.as_deref()) {
            (Verdict::Same, _) => {
                let to = normalize_alias_name(&e.to);

                if stack.last() != Some(&to) {
                    stack.push(to);
                }
            }
            (Verdict::Distinct, Some(why)) if why.starts_with(REMOVED) => {
                stack.pop();
            }
            _ => {}
        }
    }

    stack
}

#[derive(Clone, Debug, Default)]
pub struct AliasBook {
    entries: Vec<AliasEntry>,
    staged: Vec<AliasEntry>,
    table: AliasTable,
}

impl AliasBook {
    #[must_use]
    pub fn new(entries: Vec<AliasEntry>) -> Self {
        let table = build_alias_table(&entries);

        Self {
            entries,
            staged: Vec::new(),
            table,
        }
    }

    #[must_use]
    pub fn resolve(&self, name: &str) -> Option<String> {
        let from = normalize_alias_name(name);
        let to = self.table.resolve(&from);

        (to != from).then_some(to)
    }

    #[must_use]
    pub fn history(&self, name: &str) -> Vec<String> {
        replay(&self.entries, &normalize_alias_name(name))
    }

    #[must_use]
    pub fn staged(&self) -> &[AliasEntry] {
        &self.staged
    }

    #[must_use]
    pub fn into_staged(self) -> Vec<AliasEntry> {
        self.staged
    }

    pub fn stage(&mut self, name: &str, entity: &str, stamp: &Stamp) -> Result<(), AliasError> {
        let from = normalize_alias_name(name);
        let wanted = normalize_alias_name(entity);

        if from.is_empty() || wanted.is_empty() {
            return Err(AliasError::Empty);
        }

        if from.chars().count() > ALIAS_NAME_MAX || from.chars().any(char::is_control) {
            return Err(AliasError::BadName);
        }

        let to = self.table.resolve(&wanted);

        if to != from
            && self.table.direct_target(&from).is_none()
            && self
                .entries
                .iter()
                .any(|e| e.verdict == Verdict::Same && normalize_alias_name(&e.to) == from)
        {
            return Err(AliasError::Canonical(from));
        }

        if to == from {
            return Err(AliasError::Loop(from));
        }

        let cur = self.table.direct_target(&from);

        if cur.as_deref() == Some(to.as_str()) {
            return Ok(());
        }

        let mut out: Vec<AliasEntry> = Vec::new();

        if let Some(cur) = cur {
            out.push(stamp.entry(&from, &cur, Verdict::Distinct, Some(REPLACED)));
        }

        out.push(stamp.entry(&from, &to, Verdict::Same, None));
        self.push(out);

        Ok(())
    }

    pub fn remove(&mut self, name: &str, stamp: &Stamp) -> Result<Option<String>, AliasError> {
        let from = normalize_alias_name(name);
        let cur = self
            .table
            .direct_target(&from)
            .ok_or_else(|| AliasError::NotAliased(from.clone()))?;

        let mut stack = replay(&self.entries, &from);

        stack.pop();

        let prev = stack.last().cloned();
        let mut out: Vec<AliasEntry> =
            vec![stamp.entry(&from, &cur, Verdict::Distinct, Some(REMOVED))];

        if let Some(prev) = &prev {
            out.push(stamp.entry(&from, prev, Verdict::Same, Some(RESTORED)));
        }

        self.push(out);

        Ok(prev)
    }

    fn push(&mut self, out: Vec<AliasEntry>) {
        self.entries.extend(out.iter().cloned());
        self.staged.extend(out);
        self.table = build_alias_table(&self.entries);
    }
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
    fn a_control_character_or_a_long_name_is_refused() {
        let mut book = AliasBook::new(Vec::new());
        assert_eq!(
            book.stage("a\u{1b}[2Jb", "x", &stamp("b1")),
            Err(AliasError::BadName)
        );
        assert_eq!(
            book.stage(&"n".repeat(201), "x", &stamp("b1")),
            Err(AliasError::BadName)
        );
        assert!(book.staged().is_empty());
    }

    #[test]
    fn a_canonical_name_cannot_become_an_alias() {
        let mut book = AliasBook::new(vec![same("orbit", "core")]);
        assert_eq!(
            book.stage("core", "other", &stamp("b1")),
            Err(AliasError::Canonical("core".to_owned()))
        );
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
        assert!(!table.decided("orbit", "endurance"));
    }

    #[test]
    fn the_reader_accepts_the_shape_and_drops_one_bad_line() {
        let raw = concat!(
            "{\"from\":\"project:orbit\",\"to\":\"orbit\",\"verdict\":\"same\",\"at\":\"t\"}\n",
            "not json\n",
            "{\"from\":\"a\",\"verdict\":\"same\"}\n",
            "{\"from\":\"a\",\"to\":\"b\",\"verdict\":\"maybe\"}\n",
            "\n",
            "{\"from\":\"chris a\",\"to\":\"chris b\",\"verdict\":\"distinct\",\"at\":\"t2\",\"reason\":\"two people\"}\n"
        );
        let entries = parse_alias_entries(raw);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].from, "project:orbit");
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
            ..same("project:orbit", "orbit")
        };
        let line = alias_line(&entry);
        assert!(line.ends_with('\n'));
        assert_eq!(parse_alias_line(&line), Some(entry.clone()));
        assert_eq!(
            line,
            "{\"from\":\"project:orbit\",\"to\":\"orbit\",\"verdict\":\"same\",\"at\":\"2026-03-01T00:00:00.000Z\",\"reason\":\"one person, two spellings\"}\n"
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

    fn stamp(batch: &str) -> Stamp {
        Stamp {
            at: "2026-11-09T12:00:00.000Z".to_owned(),
            batch: batch.to_owned(),
            note: "n1".to_owned(),
        }
    }

    #[test]
    fn an_unaliased_name_resolves_to_none() {
        let book = AliasBook::new(Vec::new());

        assert_eq!(book.resolve("auth"), None);
        assert!(book.staged().is_empty());
    }

    #[test]
    fn a_staged_alias_resolves_with_case_and_spacing_normalised() {
        let mut book = AliasBook::new(Vec::new());

        assert_eq!(
            book.stage("Auth  Service", "module:auth", &stamp("b1")),
            Ok(())
        );
        assert_eq!(book.resolve("auth service"), Some("module:auth".to_owned()));
        assert_eq!(
            book.resolve("  AUTH   service "),
            Some("module:auth".to_owned())
        );
        assert_eq!(book.staged().len(), 1);
        assert_eq!(book.staged()[0].from, "auth service");
        assert_eq!(
            book.staged()[0].reason.as_deref(),
            Some("batch b1; note n1")
        );
    }

    #[test]
    fn staging_follows_a_chain_so_aliases_never_chain() {
        let mut book = AliasBook::new(vec![same("a", "b")]);

        assert_eq!(book.stage("c", "a", &stamp("b1")), Ok(()));
        assert_eq!(book.staged().len(), 1);
        assert_eq!(book.staged()[0].to, "b");
        assert_eq!(book.resolve("c"), Some("b".to_owned()));
    }

    #[test]
    fn an_alias_of_itself_or_a_loop_is_refused_and_leaves_the_book_unchanged() {
        let mut fresh = AliasBook::new(Vec::new());

        assert_eq!(
            fresh.stage("a", "A", &stamp("b1")),
            Err(AliasError::Loop("a".to_owned()))
        );
        assert!(fresh.staged().is_empty());

        let mut book = AliasBook::new(vec![same("a", "b")]);

        assert_eq!(
            book.stage("b", "a", &stamp("b1")),
            Err(AliasError::Loop("b".to_owned()))
        );
        assert!(book.staged().is_empty());
        assert_eq!(book.resolve("b"), None);
    }

    #[test]
    fn an_empty_name_or_entity_is_refused() {
        let mut book = AliasBook::new(Vec::new());

        assert_eq!(book.stage("  ", "x", &stamp("b1")), Err(AliasError::Empty));
        assert_eq!(book.stage("x", "", &stamp("b1")), Err(AliasError::Empty));
        assert!(book.staged().is_empty());
    }

    #[test]
    fn staging_the_same_target_again_stages_nothing() {
        let mut book = AliasBook::new(Vec::new());

        assert_eq!(book.stage("auth", "module:auth", &stamp("b1")), Ok(()));
        assert_eq!(book.stage("AUTH", "module:auth", &stamp("b2")), Ok(()));
        assert_eq!(book.staged().len(), 1);
    }

    #[test]
    fn repointing_retires_the_old_target_and_keeps_it_in_history() {
        let mut book = AliasBook::new(Vec::new());

        assert_eq!(book.stage("auth", "module:auth", &stamp("b1")), Ok(()));
        assert_eq!(book.stage("auth", "library:auth0", &stamp("b2")), Ok(()));

        let verdicts: Vec<Verdict> = book.staged().iter().map(|e| e.verdict).collect();

        assert_eq!(verdicts, [Verdict::Same, Verdict::Distinct, Verdict::Same]);
        assert_eq!(book.resolve("auth"), Some("library:auth0".to_owned()));
        assert_eq!(book.history("auth"), ["module:auth", "library:auth0"]);
    }

    #[test]
    fn removing_restores_the_previous_target() {
        let mut book = AliasBook::new(Vec::new());

        assert_eq!(book.stage("auth", "module:auth", &stamp("b1")), Ok(()));
        assert_eq!(book.stage("auth", "library:auth0", &stamp("b2")), Ok(()));
        assert_eq!(
            book.remove("auth", &stamp("b3")),
            Ok(Some("module:auth".to_owned()))
        );
        assert_eq!(book.resolve("auth"), Some("module:auth".to_owned()));
        assert_eq!(book.history("auth"), ["module:auth"]);
    }

    #[test]
    fn removing_the_only_alias_makes_the_name_resolve_to_itself() {
        let mut book = AliasBook::new(Vec::new());

        assert_eq!(book.stage("auth", "module:auth", &stamp("b1")), Ok(()));
        assert_eq!(book.remove("auth", &stamp("b2")), Ok(None));
        assert_eq!(book.resolve("auth"), None);
        assert!(book.history("auth").is_empty());
    }

    #[test]
    fn removing_a_name_that_is_not_an_alias_is_refused() {
        let mut book = AliasBook::new(Vec::new());

        assert_eq!(
            book.remove("auth", &stamp("b1")),
            Err(AliasError::NotAliased("auth".to_owned()))
        );
        assert!(book.staged().is_empty());
    }

    #[test]
    fn repointing_back_makes_the_earlier_target_current_and_undo_goes_one_step() {
        let mut book = AliasBook::new(Vec::new());

        assert_eq!(book.stage("auth", "module:auth", &stamp("b1")), Ok(()));
        assert_eq!(book.stage("auth", "library:auth0", &stamp("b2")), Ok(()));
        assert_eq!(book.stage("auth", "module:auth", &stamp("b3")), Ok(()));
        assert_eq!(book.resolve("auth"), Some("module:auth".to_owned()));
        assert_eq!(
            book.history("auth"),
            ["module:auth", "library:auth0", "module:auth"]
        );
        assert_eq!(
            book.remove("auth", &stamp("b4")),
            Ok(Some("library:auth0".to_owned()))
        );
        assert_eq!(book.resolve("auth"), Some("library:auth0".to_owned()));
    }

    #[test]
    fn a_book_rebuilt_from_the_log_lines_agrees_with_the_one_that_wrote_them() {
        let mut book = AliasBook::new(Vec::new());

        assert_eq!(book.stage("auth", "module:auth", &stamp("b1")), Ok(()));
        assert_eq!(book.stage("auth", "library:auth0", &stamp("b2")), Ok(()));
        assert_eq!(
            book.remove("auth", &stamp("b3")),
            Ok(Some("module:auth".to_owned()))
        );

        let raw: String = book.staged().iter().map(alias_line).collect();
        let again = AliasBook::new(parse_alias_entries(&raw));

        assert_eq!(again.resolve("auth"), book.resolve("auth"));
        assert_eq!(again.history("auth"), book.history("auth"));
    }
}

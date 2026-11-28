//! A supersession key answers "which earlier fact is this one replacing?"
//!.
//!
//! The namespace is its first component, so a candidate in one namespace can
//! never match a predecessor in another — without that, one agent's correction
//! retires another agent's memory and the reversal hides the crossing rather
//! than surfacing it.
//!
//! A key needs an entity and at least one structured attribute. A fact with
//! neither is not addressable, so it supersedes nothing and is stored alongside
//! whatever came before.

use crate::core::temporal::effective_valid_at;
use crate::core::types::{MemoryFile, MemoryFrontmatter, SupersessionCause};
use serde_json::Value;

type Resolve<'a> = Option<&'a dyn Fn(&str) -> String>;

/// The key without its namespace, used to compare claims across namespaces.
#[must_use]
pub fn claim_key(fm: &MemoryFrontmatter, resolve: Resolve<'_>) -> Option<String> {
    let entity = fm
        .get("entityRef")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|entity| !entity.is_empty())?;
    let identity = match resolve {
        Some(resolve) => resolve(entity),
        None => entity.to_owned(),
    };
    let entries = fm.get("structuredAttributes").and_then(Value::as_object)?;
    if entries.is_empty() {
        return None;
    }
    let mut keys: Vec<&str> = entries.keys().map(String::as_str).collect();
    keys.sort();
    let rendered = keys
        .into_iter()
        .map(|key| {
            let value = entries.get(key);
            format!("{key}={}", render_attribute(value))
        })
        .collect::<Vec<_>>()
        .join("&");
    Some(format!("{identity}\u{0}{rendered}"))
}

/// `attrs[k] ?? ""` then `String(v)`: a null attribute renders empty, and
/// everything else renders the way a JS template literal would.
fn render_attribute(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(value) => value.to_string(),
    }
}

#[must_use]
pub fn supersession_key(fm: &MemoryFrontmatter, resolve: Resolve<'_>) -> Option<String> {
    let namespace = fm
        .get("namespace")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|namespace| !namespace.is_empty())?;
    let claim = claim_key(fm, resolve)?;
    Some(format!("{namespace}\u{0}{claim}"))
}

#[derive(Clone, Debug, PartialEq)]
pub struct SupersessionPlan {
    pub predecessor: MemoryFile,
    pub invalid_at: String,
}

/// Predecessors the candidate replaces: same key, already valid, and not
/// already closed. Ordering is by effective validity so a late-arriving older
/// fact does not retire a newer one.
#[must_use]
pub fn plan_supersession(
    candidate: &MemoryFrontmatter,
    corpus: &[MemoryFile],
) -> Vec<SupersessionPlan> {
    plan(candidate, corpus, &supersession_key)
}

/// Records with the same claim in another namespace are linked rather than
/// closed, because closing would modify a record outside the candidate's namespace.
#[must_use]
pub fn plan_contradictions(
    candidate: &MemoryFrontmatter,
    corpus: &[MemoryFile],
) -> Vec<SupersessionPlan> {
    plan(candidate, corpus, &claim_key)
}

fn plan(
    candidate: &MemoryFrontmatter,
    corpus: &[MemoryFile],
    key_of: &dyn Fn(&MemoryFrontmatter, Resolve<'_>) -> Option<String>,
) -> Vec<SupersessionPlan> {
    let Some(key) = key_of(candidate, None) else {
        return Vec::new();
    };
    let Some(candidate_valid_at) =
        effective_valid_at(candidate).and_then(crate::core::temporal::parse_instant)
    else {
        return Vec::new();
    };

    let mut plans: Vec<SupersessionPlan> = Vec::new();
    for existing in corpus {
        if existing.frontmatter.id() == candidate.id() {
            continue;
        }
        if key_of(&existing.frontmatter, None).as_deref() != Some(key.as_str()) {
            continue;
        }
        // `data.invalid_at !== undefined`: a null value counts as closed here,
        // which `invalid_at()` (a typed text read) would not see.
        if existing.frontmatter.get("invalid_at").is_some() {
            continue;
        }
        let Some(existing_valid_at) = effective_valid_at(&existing.frontmatter)
            .and_then(crate::core::temporal::parse_instant)
        else {
            continue;
        };
        if existing_valid_at >= candidate_valid_at {
            continue;
        }
        plans.push(SupersessionPlan {
            predecessor: existing.clone(),
            invalid_at: effective_valid_at(candidate).unwrap_or_default().to_owned(),
        });
    }
    // Deterministic across runs: same corpus, same order, same result.
    plans.sort_by(|a, b| {
        a.predecessor
            .frontmatter
            .id()
            .cmp(&b.predecessor.frontmatter.id())
    });
    plans
}

/// The lifecycle patch a supersession writes.
#[derive(Clone, Debug, PartialEq)]
pub struct SupersessionPatch {
    pub successor_id: String,
    pub invalid_at: String,
    pub cause: SupersessionCause,
}

#[must_use]
pub fn supersession_patch(
    successor_id: impl Into<String>,
    invalid_at: impl Into<String>,
    cause: SupersessionCause,
) -> SupersessionPatch {
    SupersessionPatch {
        successor_id: successor_id.into(),
        invalid_at: invalid_at.into(),
        cause,
    }
}

impl SupersessionPatch {
    /// The five fields, in the order the Node patch object carries them.
    #[must_use]
    pub fn fields(&self) -> [(&'static str, Value); 5] {
        [
            ("status", Value::String("superseded".to_owned())),
            ("supersededBy", Value::String(self.successor_id.clone())),
            ("supersededAt", Value::String(self.invalid_at.clone())),
            ("invalid_at", Value::String(self.invalid_at.clone())),
            (
                "supersessionCause",
                Value::String(self.cause.as_str().to_owned()),
            ),
        ]
    }

    pub fn apply(&self, fm: &mut MemoryFrontmatter) {
        for (key, value) in self.fields() {
            fm.set(key, value);
        }
    }
}

/// The lifecycle patch a retraction writes: `invalid_at` and `supersessionCause`
/// without a successor, plus an optional human/operator reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetractionPatch {
    pub invalid_at: String,
    pub cause: SupersessionCause,
    pub reason: Option<String>,
}

#[must_use]
pub fn retraction_patch(
    invalid_at: impl Into<String>,
    cause: SupersessionCause,
    reason: Option<String>,
) -> RetractionPatch {
    RetractionPatch {
        invalid_at: invalid_at.into(),
        cause,
        reason: reason
            .map(|r| r.trim().to_owned())
            .filter(|r| !r.is_empty()),
    }
}

impl RetractionPatch {
    #[must_use]
    pub fn fields(&self) -> Vec<(&'static str, Value)> {
        let mut fields = vec![
            ("invalid_at", Value::String(self.invalid_at.clone())),
            (
                "supersessionCause",
                Value::String(self.cause.as_str().to_owned()),
            ),
        ];
        if let Some(reason) = &self.reason {
            fields.push(("retractionReason", Value::String(reason.clone())));
        }
        fields
    }

    pub fn apply(&self, fm: &mut MemoryFrontmatter) {
        for (key, value) in self.fields() {
            fm.set(key, value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attrs(text: &str) -> Value {
        serde_json::from_str::<Value>(text).unwrap_or(Value::Null)
    }

    fn frontmatter(id: &str, over: &[(&str, Value)]) -> MemoryFrontmatter {
        let mut fm = MemoryFrontmatter::new(
            id,
            "fact",
            "2026-03-01T00:00:00.000Z",
            "2026-03-01T00:00:00.000Z",
            "t",
            "n",
        );
        for (key, value) in over {
            fm.set(*key, value.clone());
        }
        fm
    }

    fn file(fm: MemoryFrontmatter) -> MemoryFile {
        MemoryFile {
            locator: format!("/{}.md", fm.id().unwrap_or_default()),
            content: fm.id().unwrap_or_default().to_owned(),
            frontmatter: fm,
        }
    }

    #[test]
    fn supersession_keys_need_a_namespace_an_entity_and_an_attribute() {
        assert_eq!(
            supersession_key(
                &frontmatter(
                    "x",
                    &[
                        ("namespace", "a".into()),
                        ("entityRef", "e".into()),
                        ("structuredAttributes", attrs("{\"k\":\"v\"}")),
                    ],
                ),
                None,
            ),
            Some(["a", "e", "k=v"].join("\u{0}"))
        );
        assert_eq!(
            supersession_key(
                &frontmatter(
                    "x",
                    &[
                        ("namespace", "a".into()),
                        ("entityRef", "e".into()),
                        ("structuredAttributes", attrs("{}")),
                    ],
                ),
                None,
            ),
            None
        );
        assert_eq!(
            supersession_key(
                &frontmatter(
                    "x",
                    &[
                        ("namespace", "a".into()),
                        ("structuredAttributes", attrs("{\"k\":\"v\"}")),
                    ],
                ),
                None,
            ),
            None
        );
        assert_eq!(
            supersession_key(
                &frontmatter(
                    "x",
                    &[
                        ("namespace", "".into()),
                        ("entityRef", "e".into()),
                        ("structuredAttributes", attrs("{\"k\":\"v\"}")),
                    ],
                ),
                None,
            ),
            None
        );
    }

    #[test]
    fn attribute_order_does_not_change_the_key() {
        let a = supersession_key(
            &frontmatter(
                "x",
                &[
                    ("namespace", "n".into()),
                    ("entityRef", "e".into()),
                    ("structuredAttributes", attrs("{\"b\":\"2\",\"a\":\"1\"}")),
                ],
            ),
            None,
        );
        let b = supersession_key(
            &frontmatter(
                "x",
                &[
                    ("namespace", "n".into()),
                    ("entityRef", "e".into()),
                    ("structuredAttributes", attrs("{\"a\":\"1\",\"b\":\"2\"}")),
                ],
            ),
            None,
        );
        assert_eq!(a, b);
        assert_eq!(a, Some(["n", "e", "a=1&b=2"].join("\u{0}")));
    }

    #[test]
    fn a_non_string_attribute_renders_as_json() {
        assert_eq!(
            claim_key(
                &frontmatter(
                    "x",
                    &[
                        ("entityRef", "e".into()),
                        (
                            "structuredAttributes",
                            attrs("{\"n\":10,\"flag\":true,\"missing\":null,\"list\":[1,2]}"),
                        ),
                    ],
                ),
                None,
            ),
            Some("e\u{0}flag=true&list=[1,2]&missing=&n=10".to_owned())
        );
    }

    #[test]
    fn an_alias_resolver_folds_two_spellings_onto_one_key() {
        let resolve = |reference: &str| reference.trim_start_matches("project:").to_owned();
        let a = supersession_key(
            &frontmatter(
                "x",
                &[
                    ("namespace", "team".into()),
                    ("entityRef", "orbit".into()),
                    ("structuredAttributes", attrs("{\"field\":\"x\"}")),
                ],
            ),
            Some(&resolve),
        );
        let b = supersession_key(
            &frontmatter(
                "x",
                &[
                    ("namespace", "team".into()),
                    ("entityRef", "project:orbit".into()),
                    ("structuredAttributes", attrs("{\"field\":\"x\"}")),
                ],
            ),
            Some(&resolve),
        );
        assert_eq!(a, b, "a merge makes the two contradictable");
    }

    #[test]
    fn an_older_late_arriving_fact_does_not_retire_a_newer_one() {
        let mem = |id: &str, valid_at: &str, invalid: Option<&str>| {
            let mut over = vec![
                ("entityRef", Value::String("e".to_owned())),
                ("structuredAttributes", attrs("{\"k\":\"v\"}")),
                ("valid_at", Value::String(valid_at.to_owned())),
            ];
            if let Some(invalid) = invalid {
                over.push(("invalid_at", Value::String(invalid.to_owned())));
            }
            file(frontmatter(id, &over))
        };
        let older = mem("older", "2026-03-01T00:00:00.000Z", None);
        let newer = mem("newer", "2026-06-01T00:00:00.000Z", None);
        assert_eq!(
            plan_supersession(&older.frontmatter, &[newer]),
            Vec::new(),
            "a later valid_at must not be closed by an earlier one"
        );
        // The other direction closes exactly the older one.
        assert_eq!(
            plan_supersession(
                &file(frontmatter(
                    "newest",
                    &[
                        ("created", "2026-09-01T00:00:00.000Z".into()),
                        ("entityRef", "e".into()),
                        ("structuredAttributes", attrs("{\"k\":\"v\"}")),
                    ],
                ))
                .frontmatter,
                &[older],
            )
            .iter()
            .map(|plan| plan.predecessor.frontmatter.id().unwrap_or_default())
            .collect::<Vec<_>>(),
            ["older"]
        );
    }

    #[test]
    fn an_already_closed_predecessor_is_not_re_superseded() {
        let closed = file(frontmatter(
            "closed",
            &[
                ("created", "2026-01-01T00:00:00.000Z".into()),
                ("entityRef", "e".into()),
                ("structuredAttributes", attrs("{\"k\":\"v\"}")),
                ("invalid_at", "2026-02-01T00:00:00.000Z".into()),
            ],
        ));
        let candidate = frontmatter(
            "new",
            &[
                ("created", "2026-06-01T00:00:00.000Z".into()),
                ("entityRef", "e".into()),
                ("structuredAttributes", attrs("{\"k\":\"v\"}")),
            ],
        );
        assert_eq!(plan_supersession(&candidate, &[closed]), Vec::new());
    }

    #[test]
    fn contradictions_are_the_same_plan_without_the_namespace_component() {
        let record = |id: &str, over: &[(&str, Value)]| {
            let mut base = vec![
                ("entityRef", Value::String("e".to_owned())),
                ("structuredAttributes", attrs("{\"k\":\"v\"}")),
            ];
            base.extend(over.iter().cloned());
            file(frontmatter(id, &base))
        };
        let candidate = frontmatter(
            "mem-new",
            &[
                // The recorded candidate stamp: 2026-03-02, between `older`
                // and `newer`, so both ordering rules are exercised.
                ("created", "2026-03-02T00:00:00.000Z".into()),
                ("namespace", "alpha".into()),
                ("entityRef", "e".into()),
                ("structuredAttributes", attrs("{\"k\":\"v\"}")),
            ],
        );
        let older = record("mem-older", &[]);
        let closed = record(
            "mem-closed",
            &[("invalid_at", "2026-03-01T12:00:00.000Z".into())],
        );
        let newer = record(
            "mem-newer",
            &[("created", "2026-03-03T00:00:00.000Z".into())],
        );
        let other = record(
            "mem-other",
            &[("structuredAttributes", attrs("{\"k\":\"w\"}"))],
        );
        assert_eq!(
            plan_contradictions(&candidate, &[newer, other, closed, older.clone()])
                .iter()
                .map(|plan| plan.predecessor.frontmatter.id().unwrap_or_default())
                .collect::<Vec<_>>(),
            ["mem-older"]
        );
        assert_eq!(
            plan_supersession(&candidate, &[older]),
            Vec::new(),
            "the namespaced key never crosses namespaces"
        );
    }

    #[test]
    fn plans_are_ordered_by_predecessor_id_whatever_the_corpus_order() {
        let candidate = frontmatter(
            "new",
            &[
                ("created", "2026-06-01T00:00:00.000Z".into()),
                ("entityRef", "e".into()),
                ("structuredAttributes", attrs("{\"k\":\"v\"}")),
            ],
        );
        let mem = |id: &str| {
            file(frontmatter(
                id,
                &[
                    ("created", "2026-03-01T00:00:00.000Z".into()),
                    ("entityRef", "e".into()),
                    ("structuredAttributes", attrs("{\"k\":\"v\"}")),
                ],
            ))
        };
        let forward = plan_supersession(&candidate, &[mem("b"), mem("a")]);
        let backward = plan_supersession(&candidate, &[mem("a"), mem("b")]);
        assert_eq!(forward, backward);
        assert_eq!(
            forward
                .iter()
                .map(|plan| plan.predecessor.frontmatter.id().unwrap_or_default())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert_eq!(forward[0].invalid_at, "2026-06-01T00:00:00.000Z");
    }

    #[test]
    fn a_candidate_without_a_key_or_without_a_parseable_instant_plans_nothing() {
        let no_key = frontmatter("x", &[("created", "2026-06-01T00:00:00.000Z".into())]);
        assert!(plan_supersession(&no_key, &[]).is_empty());
        let bad_instant = frontmatter(
            "x",
            &[
                ("created", "not a date".into()),
                ("entityRef", "e".into()),
                ("structuredAttributes", attrs("{\"k\":\"v\"}")),
            ],
        );
        assert!(plan_supersession(&bad_instant, &[]).is_empty());
    }

    #[test]
    fn the_supersession_patch_sets_status_successor_and_both_time_fields() {
        let patch = supersession_patch(
            "mem-new",
            "2026-06-01T00:00:00.000Z",
            SupersessionCause::Correction,
        );
        let mut fm = frontmatter("mem-old", &[]);
        patch.apply(&mut fm);
        assert_eq!(
            fm.status(),
            Some(crate::core::types::MemoryStatus::Superseded)
        );
        assert_eq!(fm.superseded_by(), Some("mem-new"));
        assert_eq!(fm.invalid_at(), Some("2026-06-01T00:00:00.000Z"));
        assert_eq!(fm.superseded_at(), Some("2026-06-01T00:00:00.000Z"));
        assert_eq!(fm.supersession_cause(), Some(SupersessionCause::Correction));
        assert_eq!(
            patch.fields().map(|(key, _)| key),
            [
                "status",
                "supersededBy",
                "supersededAt",
                "invalid_at",
                "supersessionCause"
            ]
        );
    }

    #[test]
    fn the_retraction_patch_sets_invalid_at_cause_and_optional_reason_without_a_successor() {
        let patch = retraction_patch(
            "2026-06-01T00:00:00.000Z",
            SupersessionCause::Correction,
            Some("  no longer true  ".to_owned()),
        );
        let mut fm = frontmatter("mem-old", &[]);
        patch.apply(&mut fm);
        assert_eq!(fm.invalid_at(), Some("2026-06-01T00:00:00.000Z"));
        assert_eq!(fm.superseded_by(), None);
        assert_eq!(fm.supersession_cause(), Some(SupersessionCause::Correction));
        assert_eq!(
            fm.get("retractionReason").and_then(Value::as_str),
            Some("no longer true")
        );
        let lc = crate::core::temporal::lifecycle_of(&fm);
        assert_eq!(
            lc.map(|e| e.kind),
            Some(crate::core::temporal::LifecycleKind::Retracted)
        );
    }
}

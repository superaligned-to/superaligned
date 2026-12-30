use std::collections::BTreeSet;

use crate::core::entity_alias::normalize_entity;
use crate::core::rank::canonical_workspace;
use crate::core::search::bm25::words;
use crate::core::temporal::effective_valid_at;
use crate::core::types::{
    MemoryFile, MemoryFrontmatter, MemoryOrigin, MemoryStatus, SupersessionCause,
};
use serde_json::Value;

const REPLACEMENT_CUES: [&str; 12] = [
    "no longer",
    "instead of",
    "replaced",
    "replaces",
    "deprecated",
    "dropped",
    "gave up",
    "stopped using",
    "switched from",
    "moved from",
    "moved off",
    "migrated from",
];

#[must_use]
pub fn space_tags<'a>(tags: impl IntoIterator<Item = &'a str>) -> BTreeSet<&'a str> {
    tags.into_iter()
        .map(str::trim)
        .filter(|tag| tag.starts_with("space:"))
        .collect()
}

#[must_use]
pub fn spaces_of(fm: &MemoryFrontmatter) -> BTreeSet<&str> {
    let tags = fm.get("tags").and_then(Value::as_array);
    space_tags(tags.into_iter().flatten().filter_map(Value::as_str))
}

type Resolve<'a> = Option<&'a dyn Fn(&str) -> String>;

#[must_use]
pub fn claim_key(fm: &MemoryFrontmatter, resolve: Resolve<'_>) -> Option<String> {
    let entity = fm
        .get("entityRef")
        .and_then(Value::as_str)
        .map(normalize_entity)
        .filter(|entity| !entity.is_empty())?;
    let identity = match resolve {
        Some(resolve) => normalize_entity(&resolve(&entity)),
        None => entity,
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

#[derive(Debug, PartialEq, Eq)]
struct ReplacementIdentity<'a> {
    namespace: &'a str,
    entity: String,
    attribute_keys: BTreeSet<&'a str>,
    workspace: String,
    spaces: BTreeSet<&'a str>,
}

impl<'a> ReplacementIdentity<'a> {
    fn of(fm: &'a MemoryFrontmatter) -> Option<Self> {
        let text = |field: &str| fm.get(field).and_then(Value::as_str).unwrap_or_default();
        let namespace = text("namespace").trim();
        let entity = normalize_entity(text("entityRef"));
        let attribute_keys: BTreeSet<&str> = fm
            .get("structuredAttributes")
            .and_then(Value::as_object)?
            .keys()
            .map(String::as_str)
            .collect();
        if namespace.is_empty() || entity.is_empty() || attribute_keys.is_empty() {
            return None;
        }
        Some(Self {
            namespace,
            entity,
            attribute_keys,
            workspace: canonical_workspace(text("workspace"), None),
            spaces: spaces_of(fm),
        })
    }
}

fn declarations_conflict(a: &MemoryFrontmatter, b: &MemoryFrontmatter, field: &str) -> bool {
    let declared = |fm: &MemoryFrontmatter| {
        fm.get(field)
            .and_then(Value::as_str)
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
    };
    matches!((declared(a), declared(b)), (Some(a), Some(b)) if a != b)
}

#[must_use]
pub fn has_standing_to_replace(
    candidate: &MemoryFrontmatter,
    existing: &MemoryFrontmatter,
) -> bool {
    let active = |fm: &MemoryFrontmatter| {
        fm.status().unwrap_or(MemoryStatus::Active) == MemoryStatus::Active
    };
    let inferred = |fm: &MemoryFrontmatter| fm.origin() == Some(MemoryOrigin::Inferred);
    (active(candidate) || !active(existing)) && (!inferred(candidate) || inferred(existing))
}

fn describe_one_attribute(a: &MemoryFrontmatter, b: &MemoryFrontmatter) -> bool {
    ReplacementIdentity::of(a).is_some_and(|identity| ReplacementIdentity::of(b) == Some(identity))
        && !declarations_conflict(a, b, "subject")
        && !declarations_conflict(a, b, "scope")
}

pub const SINGLE_VALUE: &str = "singleValue";

#[must_use]
pub fn attribute_identity(fm: &MemoryFrontmatter) -> Option<String> {
    let identity = ReplacementIdentity::of(fm)?;
    let mut parts = vec![identity.namespace, &identity.entity, &identity.workspace];
    parts.extend(identity.attribute_keys);
    parts.extend(identity.spaces);
    Some(parts.join("\u{0}"))
}

#[must_use]
pub fn changes_value_of(newer: &MemoryFile, older: &MemoryFile) -> bool {
    let parse = crate::core::temporal::parse_instant;
    let valid = |file: &MemoryFile| effective_valid_at(&file.frontmatter).and_then(parse);
    let written = |file: &MemoryFile| file.frontmatter.created().and_then(parse);
    let attributes = |file: &MemoryFile| file.frontmatter.get("structuredAttributes").cloned();
    matches!((valid(newer), valid(older)), (Some(n), Some(o)) if n > o)
        && matches!((written(newer), written(older)), (Some(n), Some(o)) if n >= o)
        && newer.frontmatter.invalid_at().is_none()
        && describe_one_attribute(&newer.frontmatter, &older.frontmatter)
        && attributes(newer) != attributes(older)
}

#[must_use]
pub fn states_replacement_of(newer: &MemoryFile, older: &MemoryFile) -> bool {
    let text = newer.content.to_lowercase();
    if !changes_value_of(newer, older) || !REPLACEMENT_CUES.iter().any(|cue| text.contains(cue)) {
        return false;
    }
    let attributes = |file: &MemoryFile| {
        file.frontmatter
            .get("structuredAttributes")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    };
    let current = attributes(newer);
    let stated: BTreeSet<&str> = words(&text).into_iter().collect();
    attributes(older).iter().any(|(key, value)| {
        let text = render_attribute(Some(value)).to_lowercase();
        let named = words(&text);
        current.get(key) != Some(value)
            && !named.is_empty()
            && named.iter().all(|word| stated.contains(word))
    })
}

#[must_use]
pub fn plan_supersession(
    candidate: &MemoryFrontmatter,
    corpus: &[MemoryFile],
) -> Vec<SupersessionPlan> {
    plan_same_key(candidate, corpus, &supersession_key)
}

#[must_use]
pub fn plan_explicit_replacement(
    candidate: &MemoryFrontmatter,
    corpus: &[MemoryFile],
) -> Vec<SupersessionPlan> {
    if candidate.invalid_at().is_some() {
        return Vec::new();
    }
    plan(candidate, corpus, &|existing| {
        describe_one_attribute(candidate, existing) && has_standing_to_replace(candidate, existing)
    })
}

#[must_use]
pub fn plan_contradictions(
    candidate: &MemoryFrontmatter,
    corpus: &[MemoryFile],
) -> Vec<SupersessionPlan> {
    plan_same_key(candidate, corpus, &claim_key)
}

fn plan_same_key(
    candidate: &MemoryFrontmatter,
    corpus: &[MemoryFile],
    key_of: &dyn Fn(&MemoryFrontmatter, Resolve<'_>) -> Option<String>,
) -> Vec<SupersessionPlan> {
    let Some(key) = key_of(candidate, None) else {
        return Vec::new();
    };
    let spaces = spaces_of(candidate);
    plan(candidate, corpus, &|existing| {
        key_of(existing, None).as_deref() == Some(key.as_str()) && spaces_of(existing) == spaces
    })
}

fn plan(
    candidate: &MemoryFrontmatter,
    corpus: &[MemoryFile],
    is_predecessor: &dyn Fn(&MemoryFrontmatter) -> bool,
) -> Vec<SupersessionPlan> {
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
        if !is_predecessor(&existing.frontmatter) {
            continue;
        }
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
    plans.sort_by(|a, b| {
        a.predecessor
            .frontmatter
            .id()
            .cmp(&b.predecessor.frontmatter.id())
    });
    plans
}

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

    #[test]
    fn mixed_case_entity_refs_share_claim_key_and_supersede_predecessors() {
        let older = file(frontmatter(
            "mem-mixed",
            &[
                ("created", "2026-03-01T00:00:00.000Z".into()),
                ("entityRef", "Project:Orbit".into()),
                ("structuredAttributes", attrs("{\"port\":\"3000\"}")),
            ],
        ));
        let candidate = frontmatter(
            "mem-lower",
            &[
                ("created", "2026-06-01T00:00:00.000Z".into()),
                ("entityRef", "  project:orbit  ".into()),
                ("structuredAttributes", attrs("{\"port\":\"3000\"}")),
            ],
        );
        assert_eq!(
            claim_key(&older.frontmatter, None),
            claim_key(&candidate, None)
        );
        assert_eq!(
            supersession_key(&older.frontmatter, None),
            supersession_key(&candidate, None)
        );
        let plans = plan_supersession(&candidate, &[older]);
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].predecessor.frontmatter.id(), Some("mem-mixed"));
    }

    const REDIS: &str = "{\"session_store\":\"redis\"}";
    const COOKIES: &str = "{\"session_store\":\"signed_cookies\"}";
    const EARLIER: &str = "2026-03-01T00:00:00.000Z";
    const LATER: &str = "2026-06-01T00:00:00.000Z";

    fn stated(id: &str, valid_at: &str, over: &[(&str, Value)]) -> MemoryFrontmatter {
        let mut fm = frontmatter(
            id,
            &[
                ("entityRef", "service:checkout".into()),
                ("valid_at", valid_at.into()),
            ],
        );
        for (key, value) in over {
            fm.set(*key, value.clone());
        }
        fm
    }

    fn explicitly_replaces(older: &[(&str, Value)], newer: &[(&str, Value)]) -> bool {
        let mut old = stated("old", EARLIER, &[("structuredAttributes", attrs(REDIS))]);
        for (key, value) in older {
            old.set(*key, value.clone());
        }
        let mut new = stated("new", LATER, &[("structuredAttributes", attrs(COOKIES))]);
        for (key, value) in newer {
            new.set(*key, value.clone());
        }
        !plan_explicit_replacement(&new, &[file(old)]).is_empty()
    }

    #[test]
    fn an_explicit_replacement_matches_a_changed_value_that_plain_planning_ignores() {
        let old = file(stated(
            "old",
            EARLIER,
            &[("structuredAttributes", attrs(REDIS))],
        ));
        let new = stated("new", LATER, &[("structuredAttributes", attrs(COOKIES))]);
        assert_eq!(
            plan_explicit_replacement(&new, std::slice::from_ref(&old)),
            [SupersessionPlan {
                predecessor: old.clone(),
                invalid_at: LATER.to_owned(),
            }]
        );
        assert_eq!(plan_supersession(&new, std::slice::from_ref(&old)), []);
        assert_eq!(plan_contradictions(&new, &[old]), []);
    }

    #[test]
    fn an_explicit_replacement_needs_the_same_set_of_attribute_keys_in_any_order() {
        let keyed = |older: &str, newer: &str| {
            explicitly_replaces(
                &[("structuredAttributes", attrs(older))],
                &[("structuredAttributes", attrs(newer))],
            )
        };
        assert!(keyed(
            "{\"a\":\"1\",\"b\":\"2\"}",
            "{\"b\":\"3\",\"a\":\"4\"}"
        ));
        assert!(!keyed("{\"a\":\"1\"}", "{\"a\":\"1\",\"b\":\"2\"}"));
        assert!(!keyed("{\"a\":\"1\",\"b\":\"2\"}", "{\"a\":\"1\"}"));
        assert!(!keyed("{\"a&b\":\"1\"}", "{\"a\":\"1\",\"b\":\"2\"}"));
        assert!(!keyed("{}", "{}"));
    }

    #[test]
    fn an_explicit_replacement_stays_within_one_entity_and_namespace() {
        assert!(explicitly_replaces(
            &[("entityRef", " Service:Checkout ".into())],
            &[]
        ));
        assert!(!explicitly_replaces(
            &[("entityRef", "service:billing".into())],
            &[]
        ));
        assert!(!explicitly_replaces(&[("namespace", "other".into())], &[]));
        assert!(!explicitly_replaces(
            &[("namespace", "".into())],
            &[("namespace", "".into())]
        ));
    }

    #[test]
    fn an_explicit_replacement_stays_within_one_workspace() {
        let across = |older: &str, newer: &str| {
            explicitly_replaces(
                &[("workspace", older.into())],
                &[("workspace", newer.into())],
            )
        };
        assert!(across("project:orbit", "orbit"));
        assert!(across("Orbit", "orbit"));
        assert!(!across("orbit", "atlas"));
        assert!(!across("orbit", ""));
        assert!(!across("", "orbit"));
        assert!(!explicitly_replaces(&[("workspace", "orbit".into())], &[]));
        assert!(!explicitly_replaces(&[], &[("workspace", "orbit".into())]));
        assert!(explicitly_replaces(&[("workspace", "  ".into())], &[]));
        assert!(!explicitly_replaces(
            &[("workspace", "orbit".into())],
            &[
                ("workspace", "atlas".into()),
                ("structuredAttributes", attrs(REDIS))
            ]
        ));
    }

    #[test]
    fn an_explicit_replacement_ignores_category_and_respects_conflicting_subjects() {
        assert!(explicitly_replaces(
            &[("category", "decision".into())],
            &[("category", "fact".into())]
        ));
        assert!(!explicitly_replaces(
            &[("subject", "user".into())],
            &[("subject", "agent".into())]
        ));
        assert!(explicitly_replaces(
            &[("subject", "user".into())],
            &[("subject", "user".into())]
        ));
        assert!(explicitly_replaces(&[("subject", "user".into())], &[]));
        assert!(explicitly_replaces(&[], &[("subject", "user".into())]));
    }

    #[test]
    fn an_explicit_replacement_only_closes_open_and_strictly_older_facts() {
        assert!(!explicitly_replaces(&[("valid_at", LATER.into())], &[]));
        assert!(!explicitly_replaces(
            &[("valid_at", "2026-07-01T00:00:00.000Z".into())],
            &[]
        ));
        assert!(!explicitly_replaces(
            &[("invalid_at", "2026-04-01T00:00:00.000Z".into())],
            &[]
        ));
    }

    #[test]
    fn a_replacement_is_stated_only_when_the_newer_text_ends_the_old_value() {
        let stated_by = |attribute: &str, old: &str, new: &str, text: &str| {
            let value = |value: &str| serde_json::json!({ attribute: value });
            let older = file(stated(
                "old",
                EARLIER,
                &[("structuredAttributes", value(old))],
            ));
            let mut newer = file(stated(
                "new",
                LATER,
                &[("structuredAttributes", value(new))],
            ));
            newer.content = text.to_owned();
            assert!(!states_replacement_of(&older, &newer), "{text}");
            states_replacement_of(&newer, &older)
        };
        for (attribute, old, new, text) in [
            (
                "package_manager",
                "yarn",
                "pnpm",
                "Atlas no longer uses yarn; pnpm is used.",
            ),
            (
                "session_store",
                "shared_redis",
                "cookies",
                "Cookies replaced shared Redis.",
            ),
            (
                "lead",
                "nora",
                "oscar",
                "Oscar leads design instead of Nora.",
            ),
        ] {
            assert!(stated_by(attribute, old, new, text), "{text}");
        }
        for (attribute, old, new, text) in [
            (
                "language",
                "italian",
                "german",
                "The helpdesk now supports German.",
            ),
            (
                "language",
                "italian",
                "german",
                "It supports German instead of French.",
            ),
            (
                "member",
                "nora",
                "oscar",
                "Oscar joined Nora on the design team.",
            ),
            (
                "member",
                "nora",
                "oscar",
                "Oscar moved from infra to the design team.",
            ),
            (
                "price",
                "29-eur",
                "39-eur",
                "The plan no longer costs under 39 EUR.",
            ),
            (
                "owner",
                "marta_b",
                "marta_b",
                "Marta B no longer shares it.",
            ),
        ] {
            assert!(!stated_by(attribute, old, new, text), "{text}");
        }
    }

    #[test]
    fn a_memory_is_only_replaced_inside_its_own_space() {
        for (older, newer, same_space) in [
            (
                &["space:a", "deploy"][..],
                &["billing", "space:a"][..],
                true,
            ),
            (&["deploy"], &["billing"], true),
            (&["space:a"], &["space:b"], false),
            (&["space:a"], &["deploy"], false),
            (&["deploy"], &["space:b"], false),
            (&["space:a", "space:b"], &["space:a"], false),
        ] {
            let memory = |id: &str, valid_at: &str, value: &str, tags: &[&str]| {
                file(stated(
                    id,
                    valid_at,
                    &[
                        ("structuredAttributes", attrs(value)),
                        ("tags", serde_json::json!(tags)),
                    ],
                ))
            };
            let old = memory("old", EARLIER, REDIS, older);
            let repeated = memory("repeated", LATER, REDIS, newer).frontmatter;
            let changed = memory("changed", LATER, COOKIES, newer);
            let corpus = std::slice::from_ref(&old);
            let found = [
                !plan_supersession(&repeated, corpus).is_empty(),
                !plan_contradictions(&repeated, corpus).is_empty(),
                !plan_explicit_replacement(&changed.frontmatter, corpus).is_empty(),
                changes_value_of(&changed, &old),
                attribute_identity(&changed.frontmatter) == attribute_identity(&old.frontmatter),
            ];
            assert_eq!(found, [same_space; 5], "{older:?} {newer:?}");
        }
    }
}

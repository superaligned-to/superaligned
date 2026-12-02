use std::fmt;

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use crate::core::types::{MemoryFrontmatter, MemoryStatus, SupersessionCause};
use serde_json::Value;

pub fn effective_valid_at(frontmatter: &MemoryFrontmatter) -> Option<&str> {
    let explicit = frontmatter.valid_at().map(str::trim);
    match explicit {
        Some(explicit) if !explicit.is_empty() => Some(explicit),
        _ => frontmatter.created(),
    }
}

pub fn effective_invalid_at(frontmatter: &MemoryFrontmatter) -> Option<&str> {
    let explicit = frontmatter.invalid_at().map(str::trim);
    if let Some(explicit) = explicit.filter(|explicit| !explicit.is_empty()) {
        return Some(explicit);
    }
    if frontmatter.status() == Some(MemoryStatus::Superseded) {
        let fallback = frontmatter.superseded_at().map(str::trim);
        if let Some(fallback) = fallback.filter(|fallback| !fallback.is_empty()) {
            return Some(fallback);
        }
    }
    None
}

pub fn is_interval_valid_as_of(
    valid_at: Option<&str>,
    invalid_at: Option<&str>,
    as_of_ms: f64,
) -> bool {
    if !as_of_ms.is_finite() {
        return true;
    }

    if let Some(valid_at) = valid_at {
        let Some(valid_at_ms) = parse_instant(valid_at) else {
            return false;
        };
        if valid_at_ms > as_of_ms {
            return false;
        }
    }

    let Some(invalid_at) = invalid_at else {
        return true;
    };
    let Some(invalid_at_ms) = parse_instant(invalid_at) else {
        return true;
    };
    invalid_at_ms > as_of_ms
}

pub fn is_valid_as_of(frontmatter: &MemoryFrontmatter, as_of_ms: f64) -> bool {
    is_interval_valid_as_of(
        effective_valid_at(frontmatter),
        effective_invalid_at(frontmatter),
        as_of_ms,
    )
}

pub fn is_current(frontmatter: &MemoryFrontmatter, as_of_ms: f64) -> bool {
    match frontmatter.status() {
        Some(MemoryStatus::Archived) | Some(MemoryStatus::Forgotten) => false,
        _ => is_valid_as_of(frontmatter, as_of_ms),
    }
}

pub fn is_indexable(frontmatter: &MemoryFrontmatter) -> bool {
    !matches!(
        frontmatter.status(),
        Some(MemoryStatus::Archived) | Some(MemoryStatus::Forgotten)
    )
}

pub fn is_administratively_removed(frontmatter: &MemoryFrontmatter) -> bool {
    !is_indexable(frontmatter)
}

pub fn is_derived(frontmatter: &MemoryFrontmatter) -> bool {
    match frontmatter.get("derivedFrom") {
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::String(text)) => !text.is_empty(),
        _ => false,
    }
}

pub fn lifecycle_of(frontmatter: &MemoryFrontmatter) -> Option<LifecycleEvent> {
    if !is_indexable(frontmatter) {
        let at = first_text([frontmatter.archived_at(), frontmatter.forgotten_at()])?;
        return Some(LifecycleEvent {
            kind: LifecycleKind::Removed,
            at: at.to_owned(),
            successor_id: None,
        });
    }
    let closed_at = effective_invalid_at(frontmatter)?;
    if frontmatter.supersession_cause() == Some(SupersessionCause::Dependency) {
        return Some(LifecycleEvent {
            kind: LifecycleKind::RevisionRemoved,
            at: closed_at.to_owned(),
            successor_id: None,
        });
    }
    let successor = frontmatter
        .superseded_by()
        .map(str::trim)
        .filter(|successor| !successor.is_empty());
    Some(LifecycleEvent {
        kind: if successor.is_some() {
            LifecycleKind::Superseded
        } else {
            LifecycleKind::Retracted
        },
        at: closed_at.to_owned(),
        successor_id: successor.map(str::to_owned),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleKind {
    Superseded,
    Retracted,
    RevisionRemoved,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleEvent {
    pub kind: LifecycleKind,
    pub at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub successor_id: Option<String>,
}

pub fn parse_as_of_timestamp(raw: Option<&str>) -> Result<f64, AsOfError> {
    let Some(raw) = raw else {
        return Err(AsOfError::NotTimestamp {
            got: "undefined".to_owned(),
        });
    };
    if raw.trim().is_empty() {
        return Err(AsOfError::NotTimestamp {
            got: format!("\"{raw}\""),
        });
    }
    parse_instant(raw).ok_or_else(|| AsOfError::Unparsable {
        got: raw.to_owned(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AsOfError {
    NotTimestamp { got: String },
    Unparsable { got: String },
}

impl AsOfError {
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            AsOfError::NotTimestamp { got } => {
                format!("as_of must be a non-empty ISO 8601 timestamp string (got: {got})")
            }
            AsOfError::Unparsable { got } => {
                format!("as_of must be a parseable ISO 8601 timestamp (got: \"{got}\")")
            }
        }
    }
}

impl fmt::Display for AsOfError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for AsOfError {}

#[must_use]
pub fn iso_instant(ms: f64) -> Option<String> {
    if !ms.is_finite() {
        return None;
    }
    let millis = ms as i64;
    chrono::DateTime::from_timestamp_millis(millis)
        .map(|instant| instant.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

pub fn parse_instant(text: &str) -> Option<f64> {
    let text = text.trim();
    if let Ok(parsed) = DateTime::parse_from_rfc3339(text) {
        return Some(parsed.timestamp_millis() as f64);
    }
    let date = NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?;
    let midnight = date.and_hms_opt(0, 0, 0)?;
    Some(Utc.from_utc_datetime(&midnight).timestamp_millis() as f64)
}

fn first_text(values: [Option<&str>; 2]) -> Option<&str> {
    values
        .into_iter()
        .flatten()
        .find(|value| !value.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::json::num;

    const MAR: &str = "2026-03-01T00:00:00.000Z";
    const JUN: &str = "2026-06-01T00:00:00.000Z";

    fn ms(at: &str) -> f64 {
        match parse_instant(at) {
            Some(ms) => ms,
            None => panic!("test timestamp does not parse: {at}"),
        }
    }

    fn apr() -> f64 {
        ms("2026-04-01T00:00:00.000Z")
    }

    fn jul() -> f64 {
        ms("2026-07-01T00:00:00.000Z")
    }

    fn frontmatter() -> MemoryFrontmatter {
        MemoryFrontmatter::new("mem-1", "fact", MAR, MAR, "test", "default")
    }

    #[test]
    fn valid_at_falls_back_to_created() {
        assert_eq!(effective_valid_at(&frontmatter()), Some(MAR));
        let mut fm = frontmatter();
        fm.set("valid_at", JUN);
        assert_eq!(effective_valid_at(&fm), Some(JUN));
    }

    #[test]
    fn a_whitespace_only_valid_at_falls_back_rather_than_being_trusted() {
        let mut fm = frontmatter();
        fm.set("valid_at", "   ");
        assert_eq!(effective_valid_at(&fm), Some(MAR));
        fm.set("valid_at", " 2026-06-01T00:00:00.000Z ");
        assert_eq!(
            effective_valid_at(&fm),
            Some(JUN),
            "the trimmed value is used"
        );
    }

    #[test]
    fn a_superseded_record_with_no_invalid_at_resolves_its_bound_from_superseded_at() {
        let mut fm = frontmatter();
        fm.set("status", "superseded");
        fm.set("supersededAt", JUN);
        assert_eq!(
            effective_invalid_at(&fm),
            Some(JUN),
            "otherwise its interval never terminates and it reads as always-valid"
        );
    }

    #[test]
    fn an_active_record_with_no_invalid_at_has_no_upper_bound() {
        assert_eq!(effective_invalid_at(&frontmatter()), None);
    }

    #[test]
    fn an_explicit_invalid_at_beats_the_superseded_at_fallback() {
        let mut fm = frontmatter();
        fm.set("status", "superseded");
        fm.set("supersededAt", "2026-07-01T00:00:00.000Z");
        fm.set("invalid_at", JUN);
        assert_eq!(effective_invalid_at(&fm), Some(JUN));
    }

    #[test]
    fn the_interval_is_half_open_valid_at_the_lower_bound_not_at_the_upper() {
        let mut fm = frontmatter();
        fm.set("valid_at", MAR);
        fm.set("invalid_at", JUN);
        assert!(is_valid_as_of(&fm, ms(MAR)));
        assert!(!is_valid_as_of(&fm, ms(JUN)), "upper bound is exclusive");
        assert!(is_valid_as_of(&fm, apr()));
        assert!(!is_valid_as_of(&fm, jul()));
    }

    #[test]
    fn a_fact_is_not_valid_before_its_lower_bound() {
        let mut fm = frontmatter();
        fm.set("valid_at", JUN);
        assert!(!is_valid_as_of(&fm, apr()));
    }

    #[test]
    fn a_non_finite_instant_keeps_the_fact_rather_than_dropping_it() {
        assert!(is_valid_as_of(&frontmatter(), f64::NAN));
        assert!(is_valid_as_of(&frontmatter(), f64::INFINITY));
    }

    #[test]
    fn a_corrupt_lower_bound_drops_the_fact_because_it_was_never_true() {
        let mut fm = frontmatter();
        fm.set("created", "not-a-date");
        assert!(!is_valid_as_of(&fm, apr()));
    }

    #[test]
    fn a_corrupt_upper_bound_keeps_the_fact() {
        let mut fm = frontmatter();
        fm.set("invalid_at", "garbage");
        assert!(is_valid_as_of(&fm, apr()));
    }

    #[test]
    fn a_heuristic_date_javascript_would_parse_is_refused_here() {
        let mut fm = frontmatter();
        fm.set("valid_at", "March 1 2026");
        assert!(!is_valid_as_of(&fm, apr()));
    }

    #[test]
    fn is_current_a_superseded_record_is_current_inside_its_own_window() {
        let mut fm = frontmatter();
        fm.set("status", "superseded");
        fm.set("valid_at", MAR);
        fm.set("invalid_at", JUN);
        assert!(is_current(&fm, apr()), "historical queries depend on this");
        assert!(!is_current(&fm, jul()));
    }

    #[test]
    fn is_current_archived_and_forgotten_are_never_current_at_any_instant() {
        for status in ["archived", "forgotten"] {
            let mut fm = frontmatter();
            fm.set("status", status);
            assert!(!is_current(&fm, apr()));
            let mut bounded = frontmatter();
            bounded.set("status", status);
            bounded.set("valid_at", MAR);
            assert!(!is_current(&bounded, ms(MAR)));
        }
    }

    #[test]
    fn is_current_an_active_record_inside_its_window_is_current() {
        let mut fm = frontmatter();
        fm.set("status", "active");
        assert!(is_current(&fm, apr()));
        assert!(is_current(&frontmatter(), apr()), "absent status is active");
    }

    #[test]
    fn an_unknown_status_reads_as_none_and_therefore_as_current() {
        let mut fm = frontmatter();
        fm.set("status", "bogus");
        assert!(is_current(&fm, apr()));
        assert!(is_indexable(&fm));
        assert!(!is_administratively_removed(&fm));
    }

    #[test]
    fn indexable_and_administratively_removed_are_exact_complements() {
        for status in ["active", "superseded", "archived", "forgotten", "bogus"] {
            let mut fm = frontmatter();
            fm.set("status", status);
            assert_eq!(is_administratively_removed(&fm), !is_indexable(&fm));
        }
        assert!(is_indexable(&frontmatter()));
    }

    #[test]
    fn is_derived_follows_the_node_length_check() {
        assert!(!is_derived(&frontmatter()));
        let mut fm = frontmatter();
        fm.set("derivedFrom", Value::Array(Vec::new()));
        assert!(!is_derived(&fm));
        fm.set("derivedFrom", Value::Array(vec!["mem-2".into()]));
        assert!(is_derived(&fm));
        fm.set("derivedFrom", "mem-2");
        assert!(is_derived(&fm), "a non-empty string has length, as in Node");
        fm.set("derivedFrom", num(3.0));
        assert!(!is_derived(&fm));
    }

    #[test]
    fn parse_as_of_timestamp_rejects_missing_blanks_and_unparsable_values() {
        assert_eq!(
            parse_as_of_timestamp(None),
            Err(AsOfError::NotTimestamp {
                got: "undefined".to_owned()
            })
        );
        assert_eq!(
            parse_as_of_timestamp(Some("")),
            Err(AsOfError::NotTimestamp {
                got: "\"\"".to_owned()
            })
        );
        assert_eq!(
            parse_as_of_timestamp(Some("   ")),
            Err(AsOfError::NotTimestamp {
                got: "\"   \"".to_owned()
            })
        );
        assert_eq!(
            parse_as_of_timestamp(Some("yesterday")),
            Err(AsOfError::Unparsable {
                got: "yesterday".to_owned()
            })
        );
        assert_eq!(
            parse_as_of_timestamp(Some("yesterday")).map_err(|error| error.to_string()),
            Err("as_of must be a parseable ISO 8601 timestamp (got: \"yesterday\")".to_owned())
        );
        assert_eq!(
            parse_as_of_timestamp(None).map_err(|error| error.to_string()),
            Err("as_of must be a non-empty ISO 8601 timestamp string (got: undefined)".to_owned())
        );
        assert_eq!(parse_as_of_timestamp(Some(MAR)), Ok(ms(MAR)));
        assert_eq!(
            parse_as_of_timestamp(Some("2026-03-01")),
            Ok(ms("2026-03-01T00:00:00.000Z")),
            "a date-only value is UTC midnight, as JS reads it"
        );
    }

    #[test]
    fn lifecycle_of_an_open_record_has_no_lifecycle_event() {
        assert_eq!(lifecycle_of(&frontmatter()), None);
        let mut fm = frontmatter();
        fm.set("status", "active");
        assert_eq!(lifecycle_of(&fm), None);
    }

    #[test]
    fn lifecycle_of_a_closure_with_a_successor_is_superseded_at_its_effective_invalid_at() {
        let mut fm = frontmatter();
        fm.set("status", "superseded");
        fm.set("supersededBy", "mem-2");
        fm.set("invalid_at", JUN);
        assert_eq!(
            lifecycle_of(&fm),
            Some(LifecycleEvent {
                kind: LifecycleKind::Superseded,
                at: JUN.to_owned(),
                successor_id: Some("mem-2".to_owned()),
            })
        );

        let mut fallback = frontmatter();
        fallback.set("status", "superseded");
        fallback.set("supersededBy", "mem-2");
        fallback.set("supersededAt", JUN);
        assert_eq!(
            lifecycle_of(&fallback).map(|event| event.at),
            Some(JUN.to_owned()),
            "the supersededAt fallback terminates the window"
        );
    }

    #[test]
    fn lifecycle_of_an_empty_successor_is_a_retraction_not_a_replacement() {
        let mut fm = frontmatter();
        fm.set("status", "superseded");
        fm.set("supersededBy", "");
        fm.set("invalid_at", JUN);
        fm.set("supersessionCause", "correction");
        assert_eq!(
            lifecycle_of(&fm),
            Some(LifecycleEvent {
                kind: LifecycleKind::Retracted,
                at: JUN.to_owned(),
                successor_id: None,
            })
        );

        let mut direct = frontmatter();
        direct.set("status", "superseded");
        direct.set("invalid_at", JUN);
        direct.set("supersessionCause", "direct");
        assert_eq!(
            lifecycle_of(&direct).map(|event| event.kind),
            Some(LifecycleKind::Retracted)
        );
    }

    #[test]
    fn lifecycle_of_a_dependency_closure_is_a_revision_removal_never_a_retraction() {
        let mut open_status = frontmatter();
        open_status.set("invalid_at", JUN);
        open_status.set("supersessionCause", "dependency");
        assert_eq!(
            lifecycle_of(&open_status).map(|event| event.kind),
            Some(LifecycleKind::RevisionRemoved),
            "an import revision leaves status active and sets only the cause"
        );

        let mut named = frontmatter();
        named.set("status", "superseded");
        named.set("supersededBy", "mem-2");
        named.set("invalid_at", JUN);
        named.set("supersessionCause", "dependency");
        assert_eq!(
            lifecycle_of(&named).map(|event| event.kind),
            Some(LifecycleKind::RevisionRemoved),
            "cause wins over the named successor"
        );
    }

    #[test]
    fn lifecycle_of_a_closure_is_classified_by_whether_a_successor_is_named() {
        let mut replaced = frontmatter();
        replaced.set("status", "superseded");
        replaced.set("supersededBy", "mem-2");
        replaced.set("invalid_at", JUN);
        assert_eq!(
            lifecycle_of(&replaced),
            Some(LifecycleEvent {
                kind: LifecycleKind::Superseded,
                at: JUN.to_owned(),
                successor_id: Some("mem-2".to_owned()),
            })
        );

        let mut unnamed = frontmatter();
        unnamed.set("status", "superseded");
        unnamed.set("invalid_at", JUN);
        assert_eq!(
            lifecycle_of(&unnamed),
            Some(LifecycleEvent {
                kind: LifecycleKind::Retracted,
                at: JUN.to_owned(),
                successor_id: None,
            })
        );
    }

    #[test]
    fn lifecycle_of_archived_after_superseded_is_one_removal_event_with_precedence() {
        let mut fm = frontmatter();
        fm.set("status", "archived");
        fm.set("supersededBy", "mem-2");
        fm.set("invalid_at", MAR);
        fm.set("archivedAt", JUN);
        assert_eq!(
            lifecycle_of(&fm),
            Some(LifecycleEvent {
                kind: LifecycleKind::Removed,
                at: JUN.to_owned(),
                successor_id: None,
            }),
            "the removal, not the earlier closure"
        );
    }

    #[test]
    fn lifecycle_of_a_forgotten_record_is_removed_at_forgotten_at() {
        let mut fm = frontmatter();
        fm.set("status", "forgotten");
        fm.set("forgottenAt", JUN);
        assert_eq!(
            lifecycle_of(&fm).map(|event| event.at),
            Some(JUN.to_owned())
        );
    }

    #[test]
    fn the_lifecycle_wire_spellings_are_the_snake_case_names() {
        for kind in [
            LifecycleKind::Superseded,
            LifecycleKind::Retracted,
            LifecycleKind::RevisionRemoved,
            LifecycleKind::Removed,
        ] {
            let expected = match kind {
                LifecycleKind::Superseded => "\"superseded\"",
                LifecycleKind::Retracted => "\"retracted\"",
                LifecycleKind::RevisionRemoved => "\"revision_removed\"",
                LifecycleKind::Removed => "\"removed\"",
            };
            assert_eq!(
                serde_json::to_string(&kind).unwrap_or_else(|error| panic!("{error}")),
                expected
            );
        }
    }

    #[test]
    fn a_lifecycle_event_serialises_with_its_camel_case_successor() {
        let event = LifecycleEvent {
            kind: LifecycleKind::Superseded,
            at: JUN.to_owned(),
            successor_id: Some("mem-2".to_owned()),
        };
        assert_eq!(
            serde_json::to_string(&event).unwrap_or_else(|error| panic!("{error}")),
            format!("{{\"kind\":\"superseded\",\"at\":\"{JUN}\",\"successorId\":\"mem-2\"}}")
        );
        let retraction = LifecycleEvent {
            kind: LifecycleKind::Retracted,
            at: JUN.to_owned(),
            successor_id: None,
        };
        assert_eq!(
            serde_json::to_string(&retraction).unwrap_or_else(|error| panic!("{error}")),
            format!("{{\"kind\":\"retracted\",\"at\":\"{JUN}\"}}")
        );
    }
}

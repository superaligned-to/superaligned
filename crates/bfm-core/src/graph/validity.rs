//! When an edge is valid.
//!
//! A relationship can outlive neither of its ends, and it can end while both
//! ends carry on. "Alice works at Acme" stops being true when she leaves, but
//! Alice and Acme both continue, so deriving the edge from its endpoints alone
//! would keep answering that she works there. An edge that knows its own
//! interval uses it.
//!
//! An edge with no interval of its own is valid exactly while both endpoints
//! are: the intersection, which is the latest start and the earliest end. That
//! covers the timeless kinds, where a contradiction observed once does not
//! expire, and the entity kinds, where an entity node has no interval to
//! constrain anything with.

use crate::graph::types::{GraphEdge, NodeInterval};
use crate::temporal::is_interval_valid_as_of;

#[must_use]
pub fn intersect(a: &NodeInterval, b: &NodeInterval) -> NodeInterval {
    NodeInterval {
        valid_at: later_of(a.valid_at.as_deref(), b.valid_at.as_deref()),
        invalid_at: earlier_of(a.invalid_at.as_deref(), b.invalid_at.as_deref()),
    }
}

fn later_of(a: Option<&str>, b: Option<&str>) -> Option<String> {
    let (Some(a), Some(b)) = (a, b) else {
        return a.or(b).map(str::to_owned);
    };
    match (parse_instant(a), parse_instant(b)) {
        // An unparseable bound is not silently discarded. Keeping it makes the
        // interval test reject, which is the same answer a corrupt lower bound
        // gets on a record; dropping it would widen the window instead.
        (None, _) => Some(a.to_owned()),
        (_, None) => Some(b.to_owned()),
        (Some(a_ms), Some(b_ms)) => Some(if a_ms >= b_ms { a } else { b }.to_owned()),
    }
}

fn earlier_of(a: Option<&str>, b: Option<&str>) -> Option<String> {
    let (Some(a), Some(b)) = (a, b) else {
        return a.or(b).map(str::to_owned);
    };
    match (parse_instant(a), parse_instant(b)) {
        // Symmetrically, an unparseable upper bound is kept and the interval
        // test treats it as open, matching how a record with a corrupt
        // invalid_at reads.
        (None, _) => Some(b.to_owned()),
        (_, None) => Some(a.to_owned()),
        (Some(a_ms), Some(b_ms)) => Some(if a_ms <= b_ms { a } else { b }.to_owned()),
    }
}

/// `Date.parse` on the instants the store writes, through `temporal`'s one
/// reader so a corrupt bound means the same thing here as on a record.
fn parse_instant(text: &str) -> Option<f64> {
    crate::temporal::parse_instant(text)
}

/// The window an edge is valid in: its own interval when it declares one,
/// otherwise `{}` for a timeless kind and the endpoint intersection otherwise.
#[must_use]
pub fn edge_interval(edge: &GraphEdge, from: &NodeInterval, to: &NodeInterval) -> NodeInterval {
    // An explicit interval outranks both rules below: whoever wrote it knows
    // something the endpoints do not say.
    if edge.valid_at.is_some() || edge.invalid_at.is_some() {
        return NodeInterval {
            valid_at: edge.valid_at.clone(),
            invalid_at: edge.invalid_at.clone(),
        };
    }
    if edge.is_timeless() {
        return NodeInterval::default();
    }
    intersect(from, to)
}

#[must_use]
pub fn is_edge_valid_as_of(
    edge: &GraphEdge,
    from: &NodeInterval,
    to: &NodeInterval,
    as_of_ms: f64,
) -> bool {
    let interval = edge_interval(edge, from, to);
    is_interval_valid_as_of(
        interval.valid_at.as_deref(),
        interval.invalid_at.as_deref(),
        as_of_ms,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::types::{EDGE_KINDS, EdgeKind, edge_timeless};

    fn at(iso: &str) -> f64 {
        match crate::temporal::parse_instant(iso) {
            Some(ms) => ms,
            None => panic!("test instant does not parse: {iso}"),
        }
    }

    fn interval(valid_at: Option<&str>, invalid_at: Option<&str>) -> NodeInterval {
        NodeInterval {
            valid_at: valid_at.map(str::to_owned),
            invalid_at: invalid_at.map(str::to_owned),
        }
    }

    fn edge(kind: EdgeKind) -> GraphEdge {
        GraphEdge::new("a", "b", kind)
    }

    #[test]
    fn an_explicit_edge_interval_outranks_both_endpoints() {
        let edge = GraphEdge::new("a", "b", EdgeKind::About).between(
            Some("2020-03-01T00:00:00.000Z".to_owned()),
            Some("2023-11-01T00:00:00.000Z".to_owned()),
        );
        let wide = interval(Some("1990-01-01T00:00:00.000Z"), None);
        assert!(is_edge_valid_as_of(
            &edge,
            &wide,
            &wide,
            at("2022-06-01T00:00:00.000Z")
        ));
        assert!(!is_edge_valid_as_of(
            &edge,
            &wide,
            &wide,
            at("2024-06-01T00:00:00.000Z")
        ));
        assert!(!is_edge_valid_as_of(
            &edge,
            &wide,
            &wide,
            at("2019-06-01T00:00:00.000Z")
        ));
    }

    #[test]
    fn a_relationship_ends_while_both_of_its_ends_carry_on() {
        let employment = GraphEdge::new("alice", "acme", EdgeKind::About).between(
            Some("2020-03-01T00:00:00.000Z".to_owned()),
            Some("2023-11-01T00:00:00.000Z".to_owned()),
        );
        let open = NodeInterval::default();
        assert!(is_edge_valid_as_of(
            &employment,
            &open,
            &open,
            at("2021-01-01T00:00:00.000Z")
        ));
        assert!(!is_edge_valid_as_of(
            &employment,
            &open,
            &open,
            at("2025-01-01T00:00:00.000Z")
        ));
    }

    #[test]
    fn the_upper_bound_is_exclusive_at_the_exact_instant() {
        let edge = GraphEdge::new("a", "b", EdgeKind::About)
            .between(None, Some("2026-03-01T00:00:00.000Z".to_owned()));
        let open = NodeInterval::default();
        assert!(is_edge_valid_as_of(
            &edge,
            &open,
            &open,
            at("2026-02-28T23:59:59.999Z")
        ));
        assert!(!is_edge_valid_as_of(
            &edge,
            &open,
            &open,
            at("2026-03-01T00:00:00.000Z")
        ));
    }

    #[test]
    fn every_derived_kind_is_timeless_so_supersession_is_not_an_empty_window() {
        // A predecessor ends exactly where its successor begins. Intersecting
        // those two intervals is empty, which would make the edge unwalkable at
        // every instant and cut history off entirely.
        let successor = interval(Some("2026-03-01T00:00:00.000Z"), None);
        let predecessor = interval(None, Some("2026-03-01T00:00:00.000Z"));
        assert_eq!(
            intersect(&successor, &predecessor).valid_at.as_deref(),
            Some("2026-03-01T00:00:00.000Z")
        );
        assert_eq!(
            intersect(&successor, &predecessor).invalid_at.as_deref(),
            Some("2026-03-01T00:00:00.000Z")
        );

        let edge = edge(EdgeKind::Supersedes);
        assert!(is_edge_valid_as_of(
            &edge,
            &successor,
            &predecessor,
            at("2026-02-01T00:00:00.000Z")
        ));
        assert!(is_edge_valid_as_of(
            &edge,
            &successor,
            &predecessor,
            at("2026-06-01T00:00:00.000Z")
        ));
    }

    #[test]
    fn a_kind_marked_timeless_keeps_its_window_open() {
        let from = interval(Some("2026-01-01T00:00:00.000Z"), None);
        let to = interval(None, Some("2026-06-01T00:00:00.000Z"));
        let derived = edge_interval(&edge(EdgeKind::About), &from, &to);
        assert_eq!(derived, NodeInterval::default(), "about stays open");
        assert_eq!(
            intersect(&from, &to),
            interval(
                Some("2026-01-01T00:00:00.000Z"),
                Some("2026-06-01T00:00:00.000Z")
            )
        );
    }

    #[test]
    fn intersection_takes_the_later_start_and_the_earlier_end() {
        let a = interval(
            Some("2026-01-01T00:00:00.000Z"),
            Some("2026-09-01T00:00:00.000Z"),
        );
        let b = interval(
            Some("2026-03-01T00:00:00.000Z"),
            Some("2026-06-01T00:00:00.000Z"),
        );
        assert_eq!(
            intersect(&a, &b),
            interval(
                Some("2026-03-01T00:00:00.000Z"),
                Some("2026-06-01T00:00:00.000Z")
            )
        );
        assert_eq!(
            intersect(&a, &b),
            intersect(&b, &a),
            "intersection commutes"
        );
    }

    #[test]
    fn an_absent_bound_on_one_side_does_not_widen_the_other() {
        let bounded = interval(Some("2026-03-01T00:00:00.000Z"), None);
        let open = NodeInterval::default();
        assert_eq!(intersect(&bounded, &open), bounded);
        assert_eq!(intersect(&open, &bounded), bounded);
    }

    #[test]
    fn a_corrupt_lower_bound_rejects_and_a_corrupt_upper_bound_stays_open() {
        let open = NodeInterval::default();
        let bad_start =
            GraphEdge::new("a", "b", EdgeKind::About).between(Some("not a date".to_owned()), None);
        assert!(!is_edge_valid_as_of(
            &bad_start,
            &open,
            &open,
            at("2026-03-01T00:00:00.000Z")
        ));
        let bad_end =
            GraphEdge::new("a", "b", EdgeKind::About).between(None, Some("not a date".to_owned()));
        assert!(is_edge_valid_as_of(
            &bad_end,
            &open,
            &open,
            at("2026-03-01T00:00:00.000Z")
        ));
    }

    #[test]
    fn a_non_finite_instant_does_not_hide_an_edge() {
        let edge = GraphEdge::new("a", "b", EdgeKind::About)
            .between(Some("2026-01-01T00:00:00.000Z".to_owned()), None);
        let open = NodeInterval::default();
        assert!(is_edge_valid_as_of(&edge, &open, &open, f64::NAN));
        assert!(is_edge_valid_as_of(&edge, &open, &open, f64::INFINITY));
    }

    #[test]
    fn a_corrupt_bound_wins_the_intersection_instead_of_being_dropped() {
        let a = interval(Some("not a date"), None);
        let b = interval(Some("2026-01-01T00:00:00.000Z"), None);
        assert_eq!(
            intersect(&a, &b).valid_at.as_deref(),
            Some("not a date"),
            "an unparseable lower bound stays and rejects at the test"
        );
        let c = interval(None, Some("not a date"));
        let d = interval(None, Some("2026-01-01T00:00:00.000Z"));
        assert_eq!(
            intersect(&c, &d).invalid_at.as_deref(),
            Some("2026-01-01T00:00:00.000Z"),
            "a corrupt upper bound loses to a parseable one, then stays open alone"
        );
        assert_eq!(
            intersect(&c, &NodeInterval::default())
                .invalid_at
                .as_deref(),
            Some("not a date")
        );
    }

    #[test]
    fn the_interval_defaults_hold_for_every_declared_kind() {
        for kind in EDGE_KINDS {
            assert_eq!(
                edge_timeless()
                    .iter()
                    .find(|(k, _)| *k == kind)
                    .map(|(_, t)| *t),
                Some(true)
            );
        }
    }

    #[test]
    fn a_stamped_timeless_relation_has_no_window_and_an_unstamped_one_follows_its_ends() {
        let def = crate::graph::types::RelationDef {
            weight: 0.6,
            timeless: true,
        };
        let from = NodeInterval {
            valid_at: Some("2026-01-01T00:00:00.000Z".to_owned()),
            invalid_at: None,
        };
        let to = NodeInterval::default();
        let stamped = GraphEdge::relation("a", "b", "depends_on", "m1", Some(&def));
        assert_eq!(edge_interval(&stamped, &from, &to), NodeInterval::default());
        let unstamped = GraphEdge::relation("a", "b", "depends_on", "m1", None);
        assert_eq!(edge_interval(&unstamped, &from, &to), from);
    }
}

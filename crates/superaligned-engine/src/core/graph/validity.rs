use crate::core::graph::types::{GraphEdge, NodeInterval};
use crate::core::temporal::is_interval_valid_as_of;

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
        (None, _) => Some(b.to_owned()),
        (_, None) => Some(a.to_owned()),
        (Some(a_ms), Some(b_ms)) => Some(if a_ms <= b_ms { a } else { b }.to_owned()),
    }
}

fn parse_instant(text: &str) -> Option<f64> {
    crate::core::temporal::parse_instant(text)
}

#[must_use]
pub fn edge_interval(edge: &GraphEdge, from: &NodeInterval, to: &NodeInterval) -> NodeInterval {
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
    use crate::core::vocab::{defaults, extended};

    fn at(iso: &str) -> f64 {
        match crate::core::temporal::parse_instant(iso) {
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

    fn stamped_edge(from: &str, to: &str, kind: &str) -> GraphEdge {
        GraphEdge::new(from, to, kind).stamped(&defaults())
    }

    fn edge(kind: &str) -> GraphEdge {
        stamped_edge("a", "b", kind)
    }

    #[test]
    fn an_explicit_edge_interval_outranks_both_endpoints() {
        let edge = stamped_edge("a", "b", "about").between(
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
        let employment = stamped_edge("alice", "acme", "about").between(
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
        let edge = stamped_edge("a", "b", "about")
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

        let edge = edge("supersedes");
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
        let derived = edge_interval(&edge("about"), &from, &to);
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
            stamped_edge("a", "b", "about").between(Some("not a date".to_owned()), None);
        assert!(!is_edge_valid_as_of(
            &bad_start,
            &open,
            &open,
            at("2026-03-01T00:00:00.000Z")
        ));
        let bad_end = stamped_edge("a", "b", "about").between(None, Some("not a date".to_owned()));
        assert!(is_edge_valid_as_of(
            &bad_end,
            &open,
            &open,
            at("2026-03-01T00:00:00.000Z")
        ));
    }

    #[test]
    fn a_non_finite_instant_does_not_hide_an_edge() {
        let edge = stamped_edge("a", "b", "about")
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
            "an unparsable lower bound stays and rejects at the test"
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
    fn a_stamped_timeless_relation_has_no_window_and_an_unstamped_one_follows_its_ends() {
        let vocab = extended(&[], &[], &[("depends_on", 0.6, true)]);
        let from = NodeInterval {
            valid_at: Some("2026-01-01T00:00:00.000Z".to_owned()),
            invalid_at: None,
        };
        let to = NodeInterval::default();
        let stamped = GraphEdge::relation("a", "b", "depends_on", "m1").stamped(&vocab);
        assert_eq!(edge_interval(&stamped, &from, &to), NodeInterval::default());
        let unstamped = GraphEdge::relation("a", "b", "depends_on", "m1").stamped(&defaults());
        assert_eq!(edge_interval(&unstamped, &from, &to), from);
    }
}

pub const MAX_BODY: usize = 1_000_000;

pub const HEALTHZ_PRODUCT: &str = "bfm";
pub const OLD_HEALTHZ_PRODUCT: &str = "memory";

pub const ROUTES: [&str; 35] = [
    "GET /v1/capabilities",
    "GET /v1/health",
    "GET /v1/diagnostics",
    "GET /v1/settings",
    "PATCH /v1/settings",
    "POST /v1/settings/connection-tests",
    "GET /v1/namespaces",
    "GET /v1/memories",
    "POST /v1/memories",
    "GET /v1/memories/counts",
    "GET /v1/memories/changes",
    "POST /v1/memories/confirm",
    "GET /v1/memories/{id}",
    "DELETE /v1/memories/{id}",
    "GET /v1/graph",
    "POST /v1/recalls",
    "GET /v1/recalls",
    "POST /v1/recalls/feedback",
    "POST /v1/recalls/diagnoses",
    "GET /v1/recalls/diagnoses/{id}",
    "POST /v1/turns",
    "POST /v1/ingest",
    "POST /v1/ingest/stream",
    "GET /v1/ingest-log",
    "GET /v1/ingest-log/health",
    "GET /v1/ingest-queue",
    "GET /v1/ingest-queue/stats",
    "POST /v1/ingest-queue/retry",
    "GET /v1/activity",
    "GET /v1/overview",
    "POST /v1/imports",
    "GET /v1/imports/{id}",
    "GET /v1/documents",
    "POST /v1/corrections/{id}/undo",
    "POST /v1/purges",
];

/// Served only by the enterprise edition; this edition answers them with
/// `not_available_on_edition`.
pub const EE_ROUTES: [&str; 11] = [
    "GET /v1/namespaces/policy",
    "PATCH /v1/namespaces/policy",
    "POST /v1/memories/{id}/promote",
    "GET /v1/agents/settings",
    "PATCH /v1/agents/settings",
    "GET /v1/costs",
    "GET /v1/costs/calls",
    "POST /v1/costs/expenses",
    "DELETE /v1/costs/expenses/{id}",
    "GET /v1/credentials",
    "DELETE /v1/credentials/{id}",
];

fn bind<'k>(pattern: &str, key: &'k str) -> Option<Option<&'k str>> {
    let mut id = None;
    let mut want = pattern.split('/');
    let mut have = key.split('/');
    loop {
        match (want.next(), have.next()) {
            (None, None) => return Some(id),
            (Some("{id}"), Some(seg)) if !seg.is_empty() => id = Some(seg),
            (Some(w), Some(h)) if w == h => {}
            _ => return None,
        }
    }
}

/// The route pattern `key` (`METHOD /path`) hits and the `{id}` it carries.
/// A literal segment wins over `{id}`, so `/v1/memories/counts` is never an id.
#[must_use]
pub fn match_route<'p, 'k>(routes: &[&'p str], key: &'k str) -> Option<(&'p str, Option<&'k str>)> {
    if let Some(exact) = routes.iter().find(|r| **r == key) {
        return Some((exact, None));
    }
    routes
        .iter()
        .filter(|r| r.contains("{id}"))
        .find_map(|r| bind(r, key).map(|id| (*r, id)))
}

#[cfg(test)]
mod tests {
    use super::{EE_ROUTES, ROUTES, match_route};

    #[test]
    fn literal_segments_win_over_ids() {
        assert_eq!(
            match_route(&ROUTES, "GET /v1/memories/counts"),
            Some(("GET /v1/memories/counts", None))
        );
        assert_eq!(
            match_route(&ROUTES, "GET /v1/memories/m_1"),
            Some(("GET /v1/memories/{id}", Some("m_1")))
        );
        assert_eq!(
            match_route(&ROUTES, "POST /v1/corrections/c_9/undo"),
            Some(("POST /v1/corrections/{id}/undo", Some("c_9")))
        );
    }

    #[test]
    fn unknown_and_empty_ids_do_not_match() {
        assert_eq!(match_route(&ROUTES, "GET /v1/memories/"), None);
        assert_eq!(match_route(&ROUTES, "PUT /v1/memories/m_1"), None);
        assert_eq!(match_route(&ROUTES, "GET /v1/get"), None);
    }

    #[test]
    fn enterprise_routes_are_not_served_here() {
        for key in EE_ROUTES {
            assert!(!ROUTES.contains(&key), "{key} must not be registered");
        }
        assert_eq!(
            match_route(&EE_ROUTES, "POST /v1/memories/m_1/promote"),
            Some(("POST /v1/memories/{id}/promote", Some("m_1")))
        );
    }
}

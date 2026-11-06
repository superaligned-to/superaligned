pub const MAX_BODY: usize = 1_000_000;

pub const HEALTHZ_PRODUCT: &str = "memory";

pub const ROUTES: [&str; 51] = [
    "GET /v1/costs/calls",
    "GET /v1/costs",
    "POST /v1/costs/expenses",
    "POST /v1/costs/expenses/void",
    "POST /v1/observe",
    "POST /v1/write",
    "POST /v1/recall",
    "POST /v1/recall-feedback",
    "POST /v1/search",
    "GET /v1/agent-settings",
    "PUT /v1/agent-settings",
    "POST /v1/forget",
    "POST /v1/promote",
    "GET /v1/get",
    "GET /v1/health",
    "GET /v1/namespaces",
    "GET /v1/diagnostics",
    "GET /v1/alerts",
    "GET /v1/settings",
    "PUT /v1/settings",
    "POST /v1/connections/test",
    "GET /v1/mcp-info",
    "GET /v1/namespaces/config",
    "PUT /v1/namespaces/config",
    "GET /v1/graph",
    "GET /v1/memories",
    "GET /v1/count",
    "GET /v1/changes",
    "GET /v1/digest",
    "GET /v1/rule-proposals",
    "GET /v1/ingest-health",
    "GET /v1/overview",
    "GET /v1/ingest-journal",
    "POST /v1/ingest-journal/keep",
    "GET /v1/recall-journal",
    "GET /v1/activity",
    "GET /v1/traffic",
    "POST /v1/diagnose",
    "GET /v1/diagnose",
    "POST /v1/import",
    "GET /v1/import",
    "GET /v1/documents",
    "GET /v1/import-sources",
    "POST /v1/maintain",
    "POST /v1/restore",
    "GET /v1/janitor/runs",
    "GET /v1/janitor/run",
    "POST /v1/janitor/apply",
    "POST /v1/confirm",
    "POST /v1/purge",
    "POST /v1/corrections/undo",
];

#[must_use]
pub fn is_route(key: &str) -> bool {
    ROUTES.contains(&key)
}

#[cfg(test)]
mod tests {
    use super::is_route;

    #[test]
    fn hosted_auth_server_routes_are_not_registered() {
        for key in [
            "GET /v1/tokens",
            "POST /v1/tokens",
            "POST /v1/tokens/revoke",
            "POST /v1/tokens/update",
            "POST /v1/credentials/revoke",
        ] {
            assert!(!is_route(key), "{key} must not be registered");
        }
    }
}

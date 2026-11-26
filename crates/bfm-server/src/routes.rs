use bfm_core::access::{Access, CatalogScope, Denied, GraphName, Scope};

pub const MAX_BODY: usize = 1_000_000;

pub const HEALTHZ_PRODUCT: &str = "bfm";
pub const OLD_HEALTHZ_PRODUCT: &str = "memory";

/// What a caller must hold for a route or an MCP tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// A valid credential and no scope.
    Open,
    /// A scope on the graph the request names.
    Graph(Scope),
    Catalog(CatalogScope),
}

impl Need {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Graph(scope) => scope.as_str(),
            Self::Catalog(scope) => scope.as_str(),
        }
    }

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        if name == "open" {
            return Some(Self::Open);
        }
        Scope::parse(name)
            .map(Self::Graph)
            .or_else(|| CatalogScope::parse(name).map(Self::Catalog))
    }

    /// # Errors
    ///
    /// Names the scope `access` lacks, whether or not `graph` exists.
    pub fn check(self, access: &Access, graph: &GraphName) -> Result<(), Denied> {
        match self {
            Self::Open => Ok(()),
            Self::Graph(scope) => access.require(scope, graph),
            Self::Catalog(scope) => access.require_catalog(scope),
        }
    }
}

/// One served `METHOD /path` pattern and what a caller must hold to use it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Route {
    pub key: &'static str,
    pub need: Need,
}

const fn open(key: &'static str) -> Route {
    Route {
        key,
        need: Need::Open,
    }
}

const fn admin(key: &'static str) -> Route {
    Route {
        key,
        need: Need::Catalog(CatalogScope::Admin),
    }
}

const fn read(key: &'static str) -> Route {
    Route {
        key,
        need: Need::Graph(Scope::Read),
    }
}

const fn write(key: &'static str) -> Route {
    Route {
        key,
        need: Need::Graph(Scope::Write),
    }
}

const fn lifecycle(key: &'static str) -> Route {
    Route {
        key,
        need: Need::Graph(Scope::Lifecycle),
    }
}

const fn erase(key: &'static str) -> Route {
    Route {
        key,
        need: Need::Graph(Scope::Erase),
    }
}

pub const ROUTES: [Route; 30] = [
    open("GET /v1/health"),
    open("GET /v1/me"),
    admin("GET /v1/diagnostics"),
    admin("GET /v1/settings"),
    read("GET /v1/memories"),
    write("POST /v1/memories"),
    lifecycle("POST /v1/memories/confirm"),
    read("GET /v1/memories/{id}"),
    write("PATCH /v1/memories/{id}"),
    write("POST /v1/memories/{id}/links"),
    lifecycle("DELETE /v1/memories/{id}"),
    read("GET /v1/graph"),
    read("POST /v1/recalls"),
    read("GET /v1/recalls"),
    write("POST /v1/recalls/feedback"),
    read("POST /v1/recalls/diagnoses"),
    write("POST /v1/turns"),
    write("POST /v1/ingest"),
    write("POST /v1/ingest/stream"),
    read("GET /v1/ingest-log"),
    read("GET /v1/ingest-log/health"),
    read("GET /v1/ingest-queue"),
    read("GET /v1/ingest-queue/stats"),
    lifecycle("POST /v1/ingest-queue/retry"),
    read("GET /v1/activity"),
    write("POST /v1/imports"),
    read("GET /v1/imports/{id}"),
    read("GET /v1/documents"),
    lifecycle("POST /v1/corrections/{id}/undo"),
    erase("POST /v1/purges"),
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

/// The route `key` (`METHOD /path`) hits and the `{id}` it carries.
/// A literal segment wins over `{id}`.
#[must_use]
pub fn match_route<'r, 'k>(routes: &'r [Route], key: &'k str) -> Option<(&'r Route, Option<&'k str>)> {
    if let Some(exact) = routes.iter().find(|r| r.key == key) {
        return Some((exact, None));
    }
    routes
        .iter()
        .filter(|r| r.key.contains("{id}"))
        .find_map(|r| bind(r.key, key).map(|id| (r, id)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(key: &str) -> Option<(&'static str, Option<&str>)> {
        match_route(&ROUTES, key).map(|(route, id)| (route.key, id))
    }

    #[test]
    fn ids_bind_to_their_pattern() {
        assert_eq!(
            hit("GET /v1/memories/m_1"),
            Some(("GET /v1/memories/{id}", Some("m_1")))
        );
        assert_eq!(
            hit("POST /v1/memories/m_1/links"),
            Some(("POST /v1/memories/{id}/links", Some("m_1")))
        );
        assert_eq!(
            hit("POST /v1/corrections/c_9/undo"),
            Some(("POST /v1/corrections/{id}/undo", Some("c_9")))
        );
    }

    #[test]
    fn unknown_and_empty_ids_do_not_match() {
        assert_eq!(hit("GET /v1/memories/"), None);
        assert_eq!(hit("PUT /v1/memories/m_1"), None);
        assert_eq!(hit("GET /v1/get"), None);
    }

    #[test]
    fn a_need_is_checked_on_the_named_graph_only() {
        let graph = GraphName::default();
        let other = GraphName::parse("other").unwrap_or_else(|| panic!("a graph name"));
        let full = Access::full("local");
        let mut reader = Access::full("ada");
        reader.catalog = bfm_core::access::CatalogScopes::default();
        reader.grants = bfm_core::access::Grants::new(
            bfm_core::access::Scopes::default(),
            vec![(other.clone(), bfm_core::access::Scopes::ALL)],
        );
        for route in ROUTES {
            assert!(route.need.check(&full, &graph).is_ok(), "{}", route.key);
            assert_eq!(Need::parse(route.need.as_str()), Some(route.need));
            let refused = route.need.check(&reader, &graph).is_err();
            assert_eq!(refused, route.need != Need::Open, "{}", route.key);
            let held = route.need.check(&reader, &other).is_ok();
            assert_eq!(
                held,
                !matches!(route.need, Need::Catalog(_)),
                "{}",
                route.key
            );
        }
        assert_eq!(Need::parse("root"), None);
    }
}

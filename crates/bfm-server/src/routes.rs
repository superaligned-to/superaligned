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
            Self::Catalog(CatalogScope::GraphCreate) => {
                if access.catalog.has(CatalogScope::GraphCreate)
                    || access.catalog.has(CatalogScope::Admin)
                {
                    Ok(())
                } else {
                    access.require_catalog(CatalogScope::GraphCreate)
                }
            }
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

const fn graph_create(key: &'static str) -> Route {
    Route {
        key,
        need: Need::Catalog(CatalogScope::GraphCreate),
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

const fn ontology_admin(key: &'static str) -> Route {
    Route {
        key,
        need: Need::Graph(Scope::OntologyAdmin),
    }
}

pub const ROUTES: [Route; 72] = [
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
    admin("GET /v1/graphs"),
    graph_create("POST /v1/graphs"),
    read("GET /v1/graphs/{graph}"),
    admin("DELETE /v1/graphs/{graph}"),
    read("GET /v1/graphs/{graph}/nodes"),
    read("GET /v1/graphs/{graph}/nodes/{id}"),
    erase("DELETE /v1/graphs/{graph}/nodes/{id}"),
    read("GET /v1/graphs/{graph}/edges"),
    read("GET /v1/graphs/{graph}/edges/{id}"),
    write("POST /v1/graphs/{graph}/mutate"),
    write("PUT /v1/graphs/{graph}/nodes/{id}/vectors"),
    read("POST /v1/graphs/{graph}/vectors/search"),
    read("POST /v1/graphs/{graph}/search/lexical"),
    read("POST /v1/graphs/{graph}/search/hybrid"),
    read("POST /v1/graphs/{graph}/query"),
    read("GET /v1/graphs/{graph}/ontology"),
    ontology_admin("POST /v1/graphs/{graph}/ontology/import"),
    // Graph projections (END-3496)
    read("GET /v1/graphs/{graph}/projections"),
    ontology_admin("PUT /v1/graphs/{graph}/projections/{id}"),
    read("GET /v1/graphs/{graph}/projections/{id}"),
    ontology_admin("DELETE /v1/graphs/{graph}/projections/{id}"),
    read("GET /v1/graphs/{graph}/projections/{id}/versions"),
    read("GET /v1/graphs/{graph}/projections/{id}/resolve"),
    // Worker and CLI graph-scoped routes (END-3493).
    read("GET /v1/graphs/{graph}/aliases"),
    write("POST /v1/graphs/{graph}/aliases"),
    write("POST /v1/graphs/{graph}/source-turns"),
    read("GET /v1/graphs/{graph}/source-turns"),
    read("GET /v1/graphs/{graph}/source-turns/{id}"),
    write("POST /v1/graphs/{graph}/nodes/{id}/recurrence"),
    read("POST /v1/graphs/{graph}/corrections/candidates"),
    read("GET /v1/graphs/{graph}/extraction/snapshot"),
    // END-3492: traversal, path discovery, and PageRank
    read("POST /v1/graphs/{graph}/traverse"),
    read("POST /v1/graphs/{graph}/paths"),
    read("POST /v1/graphs/{graph}/pagerank"),
    // END-3500: derived community runs pinned to a graph revision
    read("POST /v1/graphs/{graph}/communities/runs"),
    read("GET /v1/graphs/{graph}/communities/runs"),
    read("GET /v1/graphs/{graph}/communities/runs/{id}"),
    write("DELETE /v1/graphs/{graph}/communities/runs/{id}"),
    read("POST /v1/graphs/{graph}/communities/runs/{id}/cancel"),
    read("GET /v1/graphs/{graph}/communities/runs/{id}/levels"),
    read("GET /v1/graphs/{graph}/communities/runs/{id}/members"),
    read("GET /v1/graphs/{graph}/communities/evolution"),
];

/// Bound path parameters extracted from a matched route pattern.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PathParams<'k> {
    pairs: Vec<(&'static str, &'k str)>,
}

impl<'k> PathParams<'k> {
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&'k str> {
        self.pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| *v)
    }

    #[must_use]
    pub fn id(&self) -> Option<&'k str> {
        self.get("id")
    }

    #[must_use]
    pub fn graph(&self) -> Option<&'k str> {
        self.get("graph")
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.pairs.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }
}

fn param_name(segment: &'static str) -> Option<&'static str> {
    segment
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
        .filter(|name| !name.is_empty())
}

fn bind<'k>(pattern: &'static str, key: &'k str) -> Option<PathParams<'k>> {
    let mut pairs = Vec::new();
    let mut want = pattern.split('/');
    let mut have = key.split('/');
    loop {
        match (want.next(), have.next()) {
            (None, None) => return Some(PathParams { pairs }),
            (Some(w), Some(seg)) if param_name(w).is_some() => {
                if seg.is_empty() {
                    return None;
                }
                if let Some(name) = param_name(w) {
                    pairs.push((name, seg));
                }
            }
            (Some(w), Some(h)) if w == h => {}
            _ => return None,
        }
    }
}

/// The route `key` (`METHOD /path`) hits and the path parameters it carries.
/// Literal segments always win over parameter segments.
#[must_use]
pub fn match_route<'r, 'k>(
    routes: &'r [Route],
    key: &'k str,
) -> Option<(&'r Route, PathParams<'k>)> {
    if let Some(exact) = routes.iter().find(|r| r.key == key) {
        return Some((exact, PathParams::default()));
    }
    routes
        .iter()
        .filter(|r| r.key.contains('{'))
        .filter_map(|r| bind(r.key, key).map(|params| (r, params)))
        .min_by_key(|(_, params)| params.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(key: &str) -> Option<(&'static str, PathParams<'_>)> {
        match_route(&ROUTES, key).map(|(route, params)| (route.key, params))
    }

    #[test]
    fn ids_bind_to_their_pattern() {
        let (k, p) = hit("GET /v1/memories/m_1").unwrap_or_else(|| panic!("match"));
        assert_eq!(k, "GET /v1/memories/{id}");
        assert_eq!(p.id(), Some("m_1"));

        let (k, p) = hit("POST /v1/memories/m_1/links").unwrap_or_else(|| panic!("match"));
        assert_eq!(k, "POST /v1/memories/{id}/links");
        assert_eq!(p.id(), Some("m_1"));

        let (k, p) = hit("POST /v1/corrections/c_9/undo").unwrap_or_else(|| panic!("match"));
        assert_eq!(k, "POST /v1/corrections/{id}/undo");
        assert_eq!(p.id(), Some("c_9"));
    }

    #[test]
    fn multiple_params_bind_graph_and_id() {
        let (k, p) = hit("GET /v1/graphs/alpha/nodes/n_42").unwrap_or_else(|| panic!("match"));
        assert_eq!(k, "GET /v1/graphs/{graph}/nodes/{id}");
        assert_eq!(p.graph(), Some("alpha"));
        assert_eq!(p.id(), Some("n_42"));
        assert_eq!(p.len(), 2);

        let (k, p) =
            hit("PUT /v1/graphs/alpha/nodes/n_42/vectors").unwrap_or_else(|| panic!("match"));
        assert_eq!(k, "PUT /v1/graphs/{graph}/nodes/{id}/vectors");
        assert_eq!(p.graph(), Some("alpha"));
        assert_eq!(p.id(), Some("n_42"));

        let (k, p) =
            hit("POST /v1/graphs/onto_team/ontology/import").unwrap_or_else(|| panic!("match"));
        assert_eq!(k, "POST /v1/graphs/{graph}/ontology/import");
        assert_eq!(p.graph(), Some("onto_team"));
        assert_eq!(p.id(), None);

        let (k, p) = hit("GET /v1/graphs/alpha/projections/social/resolve")
            .unwrap_or_else(|| panic!("match"));
        assert_eq!(k, "GET /v1/graphs/{graph}/projections/{id}/resolve");
        assert_eq!(p.graph(), Some("alpha"));
        assert_eq!(p.id(), Some("social"));
        assert_eq!(p.len(), 2);
    }

    #[test]
    fn unknown_and_empty_ids_do_not_match() {
        assert_eq!(hit("GET /v1/memories/"), None);
        assert_eq!(hit("PUT /v1/memories/m_1"), None);
        assert_eq!(hit("GET /v1/get"), None);
        assert_eq!(hit("GET /v1/graphs/"), None);
        assert_eq!(hit("GET /v1/graphs//nodes"), None);
        assert_eq!(hit("GET /v1/graphs/alpha/nodes/"), None);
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
        let creator = Access {
            catalog: bfm_core::access::CatalogScopes::default().with(CatalogScope::GraphCreate),
            ..reader.clone()
        };
        assert!(
            Need::Catalog(CatalogScope::GraphCreate)
                .check(&creator, &graph)
                .is_ok()
        );
        assert!(
            Need::Catalog(CatalogScope::GraphCreate)
                .check(&full, &graph)
                .is_ok()
        );
        assert!(
            Need::Catalog(CatalogScope::Admin)
                .check(&creator, &graph)
                .is_err()
        );
        assert_eq!(Need::parse("root"), None);
    }
}

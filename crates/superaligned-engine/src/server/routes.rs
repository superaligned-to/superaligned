use crate::core::access::{Access, CatalogScope, Denied, GraphName, Scope};

pub const MAX_BODY: usize = 1_000_000;

pub const HEALTHZ_PRODUCT: &str = "superaligned";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    Open,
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

const fn erase(key: &'static str) -> Route {
    Route {
        key,
        need: Need::Graph(Scope::Erase),
    }
}

const fn schema_admin(key: &'static str) -> Route {
    Route {
        key,
        need: Need::Graph(Scope::OntologyAdmin),
    }
}

pub const ROUTES: [Route; 27] = [
    open("GET /v1/health"),
    read("POST /v1/recalls"),
    admin("GET /v1/graphs"),
    graph_create("POST /v1/graphs"),
    read("GET /v1/graphs/{graph}"),
    admin("PATCH /v1/graphs/{graph}"),
    admin("DELETE /v1/graphs/{graph}"),
    read("GET /v1/graphs/{graph}/stats"),
    erase("POST /v1/graphs/{graph}/gc"),
    read("GET /v1/graphs/{graph}/nodes"),
    read("GET /v1/graphs/{graph}/nodes/{id}"),
    erase("DELETE /v1/graphs/{graph}/nodes/{id}"),
    read("GET /v1/graphs/{graph}/edges"),
    read("GET /v1/graphs/{graph}/edges/{id}"),
    write("POST /v1/graphs/{graph}/apply"),
    read("POST /v1/graphs/{graph}/search/lexical"),
    read("POST /v1/graphs/{graph}/query"),
    read("GET /v1/graphs/{graph}/schema"),
    schema_admin("PUT /v1/graphs/{graph}/schema"),
    schema_admin("POST /v1/graphs/{graph}/schema/import"),
    read("GET /v1/graphs/{graph}/ontology"),
    schema_admin("PUT /v1/graphs/{graph}/ontology"),
    schema_admin("POST /v1/graphs/{graph}/ontology/import"),
    read("POST /v1/graphs/{graph}/traverse"),
    read("POST /v1/graphs/{graph}/recalls"),
    write("POST /v1/graphs/{graph}/events"),
    read("GET /v1/graphs/{graph}/events"),
];

pub const INTERNAL_ROUTES: [Route; 13] = [
    admin("GET /v1/metrics"),
    read("GET /v1/internal/embeddings/status"),
    write("POST /v1/internal/embeddings/backfill"),
    erase("POST /v1/internal/embeddings/clear"),
    write("POST /v1/internal/graphs/{graph}/consolidate"),
    read("GET /v1/internal/graphs/{graph}/changes"),
    read("GET /v1/internal/graphs/{graph}/playbooks"),
    read("GET /v1/internal/graphs/{graph}/playbooks/duplicates"),
    write("POST /v1/internal/graphs/{graph}/playbooks/{id}/merge"),
    write("POST /v1/internal/graphs/{graph}/playbooks/{id}/report"),
    write("DELETE /v1/internal/graphs/{graph}/playbooks/{id}"),
    read("GET /v1/internal/graphs/{graph}/reuse"),
    read("GET /v1/internal/graphs/{graph}/structures"),
];

pub fn documented() -> impl Iterator<Item = &'static Route> {
    ROUTES.iter().filter(|r| !r.key.contains("/ontology"))
}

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
    fn multiple_params_bind_graph_and_id() {
        let (k, p) = hit("GET /v1/graphs/alpha/nodes/n_42").unwrap_or_else(|| panic!("match"));
        assert_eq!(k, "GET /v1/graphs/{graph}/nodes/{id}");
        assert_eq!(p.graph(), Some("alpha"));
        assert_eq!(p.id(), Some("n_42"));
        assert_eq!(p.len(), 2);

        let (k, p) =
            hit("POST /v1/graphs/onto_team/schema/import").unwrap_or_else(|| panic!("match"));
        assert_eq!(k, "POST /v1/graphs/{graph}/schema/import");
        assert_eq!(p.graph(), Some("onto_team"));
        assert_eq!(p.id(), None);

        let (k, p) = hit("GET /v1/graphs/alpha/stats").unwrap_or_else(|| panic!("match"));
        assert_eq!(k, "GET /v1/graphs/{graph}/stats");
        assert_eq!(p.graph(), Some("alpha"));
        assert_eq!(p.id(), None);

        let (k, p) = hit("POST /v1/graphs/alpha/gc").unwrap_or_else(|| panic!("match"));
        assert_eq!(k, "POST /v1/graphs/{graph}/gc");
        assert_eq!(p.graph(), Some("alpha"));
        assert_eq!(p.id(), None);
    }

    #[test]
    fn every_schema_route_keeps_its_old_ontology_path() {
        let schema: Vec<&Route> = ROUTES
            .iter()
            .filter(|r| r.key.contains("/schema"))
            .collect();
        assert_eq!(schema.len(), 3);
        for route in schema {
            let key = route.key.replace("/schema", "/ontology");
            let old = ROUTES
                .iter()
                .find(|r| r.key == key)
                .unwrap_or_else(|| panic!("{key}"));
            assert_eq!(old.need, route.need, "{key}");
            assert!(!documented().any(|r| r.key == key), "{key}");
        }
        assert_eq!(documented().count(), ROUTES.len() - 3);
    }

    #[test]
    fn unknown_and_empty_ids_do_not_match() {
        assert_eq!(hit("GET /v1/memories"), None);
        assert_eq!(hit("GET /v1/memories/"), None);
        assert_eq!(hit("GET /v1/memories/m_1"), None);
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
        reader.catalog = crate::core::access::CatalogScopes::default();
        reader.grants = crate::core::access::Grants::new(
            crate::core::access::Scopes::default(),
            vec![(other.clone(), crate::core::access::Scopes::ALL)],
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
            catalog: crate::core::access::CatalogScopes::default().with(CatalogScope::GraphCreate),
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

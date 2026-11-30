#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verb {
    Get,
    Post,
    Put,
    Delete,
}

impl Verb {
    pub(crate) fn method(self) -> reqwest::Method {
        match self {
            Self::Get => reqwest::Method::GET,
            Self::Post => reqwest::Method::POST,
            Self::Put => reqwest::Method::PUT,
            Self::Delete => reqwest::Method::DELETE,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Op {
    pub(crate) id: &'static str,
    pub(crate) verb: Verb,
    pub(crate) path: &'static str,
}

const fn op(id: &'static str, verb: Verb, path: &'static str) -> Op {
    Op { id, verb, path }
}

pub(crate) const HEALTH: Op = op("health", Verb::Get, "/v1/health");
pub(crate) const RECALLS_RUN: Op = op("recalls.run", Verb::Post, "/v1/recalls");
pub(crate) const GRAPHS_LIST: Op = op("graphs.list", Verb::Get, "/v1/graphs");
pub(crate) const GRAPHS_CREATE: Op = op("graphs.create", Verb::Post, "/v1/graphs");
pub(crate) const GRAPHS_GET: Op = op("graphs.get", Verb::Get, "/v1/graphs/{graph}");
pub(crate) const GRAPHS_DELETE: Op = op("graphs.delete", Verb::Delete, "/v1/graphs/{graph}");
pub(crate) const GRAPHS_NODES_LIST: Op =
    op("graphs.nodes.list", Verb::Get, "/v1/graphs/{graph}/nodes");
pub(crate) const GRAPHS_NODES_GET: Op = op(
    "graphs.nodes.get",
    Verb::Get,
    "/v1/graphs/{graph}/nodes/{id}",
);
pub(crate) const GRAPHS_NODES_ERASE: Op = op(
    "graphs.nodes.erase",
    Verb::Delete,
    "/v1/graphs/{graph}/nodes/{id}",
);
pub(crate) const GRAPHS_EDGES_LIST: Op =
    op("graphs.edges.list", Verb::Get, "/v1/graphs/{graph}/edges");
pub(crate) const GRAPHS_EDGES_GET: Op = op(
    "graphs.edges.get",
    Verb::Get,
    "/v1/graphs/{graph}/edges/{id}",
);
pub(crate) const GRAPHS_MUTATE: Op = op("graphs.mutate", Verb::Post, "/v1/graphs/{graph}/mutate");
pub(crate) const GRAPHS_NODES_PUT_VECTOR: Op = op(
    "graphs.nodes.putVector",
    Verb::Put,
    "/v1/graphs/{graph}/nodes/{id}/vectors",
);
pub(crate) const GRAPHS_VECTORS_SEARCH: Op = op(
    "graphs.vectors.search",
    Verb::Post,
    "/v1/graphs/{graph}/vectors/search",
);
pub(crate) const GRAPHS_SEARCH_LEXICAL: Op = op(
    "graphs.search.lexical",
    Verb::Post,
    "/v1/graphs/{graph}/search/lexical",
);
pub(crate) const GRAPHS_SEARCH_HYBRID: Op = op(
    "graphs.search.hybrid",
    Verb::Post,
    "/v1/graphs/{graph}/search/hybrid",
);
pub(crate) const GRAPHS_QUERY: Op = op("graphs.query", Verb::Post, "/v1/graphs/{graph}/query");
pub(crate) const GRAPHS_ONTOLOGY_EXPORT: Op = op(
    "graphs.ontology.export",
    Verb::Get,
    "/v1/graphs/{graph}/ontology",
);
pub(crate) const GRAPHS_ONTOLOGY_IMPORT: Op = op(
    "graphs.ontology.import",
    Verb::Post,
    "/v1/graphs/{graph}/ontology/import",
);
pub(crate) const GRAPHS_PROJECTIONS_LIST: Op = op(
    "graphs.projections.list",
    Verb::Get,
    "/v1/graphs/{graph}/projections",
);
pub(crate) const GRAPHS_PROJECTIONS_PUT: Op = op(
    "graphs.projections.put",
    Verb::Put,
    "/v1/graphs/{graph}/projections/{id}",
);
pub(crate) const GRAPHS_PROJECTIONS_GET: Op = op(
    "graphs.projections.get",
    Verb::Get,
    "/v1/graphs/{graph}/projections/{id}",
);
pub(crate) const GRAPHS_PROJECTIONS_DELETE: Op = op(
    "graphs.projections.delete",
    Verb::Delete,
    "/v1/graphs/{graph}/projections/{id}",
);
pub(crate) const GRAPHS_PROJECTIONS_VERSIONS: Op = op(
    "graphs.projections.versions",
    Verb::Get,
    "/v1/graphs/{graph}/projections/{id}/versions",
);
pub(crate) const GRAPHS_PROJECTIONS_RESOLVE: Op = op(
    "graphs.projections.resolve",
    Verb::Get,
    "/v1/graphs/{graph}/projections/{id}/resolve",
);
pub(crate) const GRAPHS_TRAVERSE: Op =
    op("graphs.traverse", Verb::Post, "/v1/graphs/{graph}/traverse");
pub(crate) const GRAPHS_PATHS: Op = op("graphs.paths", Verb::Post, "/v1/graphs/{graph}/paths");
pub(crate) const GRAPHS_PAGERANK: Op =
    op("graphs.pagerank", Verb::Post, "/v1/graphs/{graph}/pagerank");
pub(crate) const GRAPHS_COMMUNITIES_RUNS_CREATE: Op = op(
    "graphs.communities.runs.create",
    Verb::Post,
    "/v1/graphs/{graph}/communities/runs",
);
pub(crate) const GRAPHS_COMMUNITIES_RUNS_LIST: Op = op(
    "graphs.communities.runs.list",
    Verb::Get,
    "/v1/graphs/{graph}/communities/runs",
);
pub(crate) const GRAPHS_COMMUNITIES_RUNS_GET: Op = op(
    "graphs.communities.runs.get",
    Verb::Get,
    "/v1/graphs/{graph}/communities/runs/{id}",
);
pub(crate) const GRAPHS_COMMUNITIES_RUNS_DELETE: Op = op(
    "graphs.communities.runs.delete",
    Verb::Delete,
    "/v1/graphs/{graph}/communities/runs/{id}",
);
pub(crate) const GRAPHS_COMMUNITIES_RUNS_CANCEL: Op = op(
    "graphs.communities.runs.cancel",
    Verb::Post,
    "/v1/graphs/{graph}/communities/runs/{id}/cancel",
);
pub(crate) const GRAPHS_COMMUNITIES_RUNS_LEVELS: Op = op(
    "graphs.communities.runs.levels",
    Verb::Get,
    "/v1/graphs/{graph}/communities/runs/{id}/levels",
);
pub(crate) const GRAPHS_COMMUNITIES_RUNS_MEMBERS: Op = op(
    "graphs.communities.runs.members",
    Verb::Get,
    "/v1/graphs/{graph}/communities/runs/{id}/members",
);
pub(crate) const GRAPHS_COMMUNITIES_EVOLUTION: Op = op(
    "graphs.communities.evolution",
    Verb::Get,
    "/v1/graphs/{graph}/communities/evolution",
);

#[cfg(test)]
pub(crate) const ALL: &[Op] = &[
    HEALTH,
    RECALLS_RUN,
    GRAPHS_LIST,
    GRAPHS_CREATE,
    GRAPHS_GET,
    GRAPHS_DELETE,
    GRAPHS_NODES_LIST,
    GRAPHS_NODES_GET,
    GRAPHS_NODES_ERASE,
    GRAPHS_EDGES_LIST,
    GRAPHS_EDGES_GET,
    GRAPHS_MUTATE,
    GRAPHS_NODES_PUT_VECTOR,
    GRAPHS_VECTORS_SEARCH,
    GRAPHS_SEARCH_LEXICAL,
    GRAPHS_SEARCH_HYBRID,
    GRAPHS_QUERY,
    GRAPHS_ONTOLOGY_EXPORT,
    GRAPHS_ONTOLOGY_IMPORT,
    GRAPHS_PROJECTIONS_LIST,
    GRAPHS_PROJECTIONS_PUT,
    GRAPHS_PROJECTIONS_GET,
    GRAPHS_PROJECTIONS_DELETE,
    GRAPHS_PROJECTIONS_VERSIONS,
    GRAPHS_PROJECTIONS_RESOLVE,
    GRAPHS_TRAVERSE,
    GRAPHS_PATHS,
    GRAPHS_PAGERANK,
    GRAPHS_COMMUNITIES_RUNS_CREATE,
    GRAPHS_COMMUNITIES_RUNS_LIST,
    GRAPHS_COMMUNITIES_RUNS_GET,
    GRAPHS_COMMUNITIES_RUNS_DELETE,
    GRAPHS_COMMUNITIES_RUNS_CANCEL,
    GRAPHS_COMMUNITIES_RUNS_LEVELS,
    GRAPHS_COMMUNITIES_RUNS_MEMBERS,
    GRAPHS_COMMUNITIES_EVOLUTION,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verb {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl Verb {
    pub(crate) fn method(self) -> reqwest::Method {
        match self {
            Self::Get => reqwest::Method::GET,
            Self::Post => reqwest::Method::POST,
            Self::Put => reqwest::Method::PUT,
            Self::Patch => reqwest::Method::PATCH,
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
pub(crate) const GRAPHS_UPDATE: Op = op("graphs.update", Verb::Patch, "/v1/graphs/{graph}");
pub(crate) const GRAPHS_DELETE: Op = op("graphs.delete", Verb::Delete, "/v1/graphs/{graph}");
pub(crate) const GRAPHS_STATS: Op = op("graphs.stats", Verb::Get, "/v1/graphs/{graph}/stats");
pub(crate) const GRAPHS_GC: Op = op("graphs.gc", Verb::Post, "/v1/graphs/{graph}/gc");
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
pub(crate) const GRAPHS_APPLY: Op = op("graphs.apply", Verb::Post, "/v1/graphs/{graph}/apply");
pub(crate) const GRAPHS_SEARCH_LEXICAL: Op = op(
    "graphs.search.lexical",
    Verb::Post,
    "/v1/graphs/{graph}/search/lexical",
);
pub(crate) const GRAPHS_QUERY: Op = op("graphs.query", Verb::Post, "/v1/graphs/{graph}/query");
pub(crate) const GRAPHS_ONTOLOGY_EXPORT: Op = op(
    "graphs.ontology.export",
    Verb::Get,
    "/v1/graphs/{graph}/ontology",
);
pub(crate) const GRAPHS_ONTOLOGY_BIND: Op = op(
    "graphs.ontology.bind",
    Verb::Put,
    "/v1/graphs/{graph}/ontology",
);
pub(crate) const GRAPHS_ONTOLOGY_IMPORT: Op = op(
    "graphs.ontology.import",
    Verb::Post,
    "/v1/graphs/{graph}/ontology/import",
);
pub(crate) const GRAPHS_TRAVERSE: Op =
    op("graphs.traverse", Verb::Post, "/v1/graphs/{graph}/traverse");
pub(crate) const GRAPHS_RECALL: Op = op("graphs.recall", Verb::Post, "/v1/graphs/{graph}/recalls");
pub(crate) const GRAPHS_EVENTS_EMIT: Op = op(
    "graphs.events.emit",
    Verb::Post,
    "/v1/graphs/{graph}/events",
);
pub(crate) const GRAPHS_EVENTS_LIST: Op =
    op("graphs.events.list", Verb::Get, "/v1/graphs/{graph}/events");

#[cfg(test)]
pub(crate) const ALL: &[Op] = &[
    HEALTH,
    RECALLS_RUN,
    GRAPHS_LIST,
    GRAPHS_CREATE,
    GRAPHS_GET,
    GRAPHS_UPDATE,
    GRAPHS_DELETE,
    GRAPHS_STATS,
    GRAPHS_GC,
    GRAPHS_NODES_LIST,
    GRAPHS_NODES_GET,
    GRAPHS_NODES_ERASE,
    GRAPHS_EDGES_LIST,
    GRAPHS_EDGES_GET,
    GRAPHS_APPLY,
    GRAPHS_SEARCH_LEXICAL,
    GRAPHS_QUERY,
    GRAPHS_ONTOLOGY_EXPORT,
    GRAPHS_ONTOLOGY_BIND,
    GRAPHS_ONTOLOGY_IMPORT,
    GRAPHS_TRAVERSE,
    GRAPHS_RECALL,
    GRAPHS_EVENTS_EMIT,
    GRAPHS_EVENTS_LIST,
];

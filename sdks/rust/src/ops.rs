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
pub(crate) const MEMORIES_LIST: Op = op("memories.list", Verb::Get, "/v1/memories");
pub(crate) const MEMORIES_WRITE: Op = op("memories.write", Verb::Post, "/v1/memories");
pub(crate) const MEMORIES_GET: Op = op("memories.get", Verb::Get, "/v1/memories/{id}");
pub(crate) const MEMORIES_UPDATE: Op = op("memories.update", Verb::Patch, "/v1/memories/{id}");
pub(crate) const MEMORIES_LINK: Op = op("memories.link", Verb::Post, "/v1/memories/{id}/links");
pub(crate) const MEMORIES_FORGET: Op = op("memories.forget", Verb::Delete, "/v1/memories/{id}");
pub(crate) const GRAPH: Op = op("graph", Verb::Get, "/v1/graph");
pub(crate) const RECALLS_RUN: Op = op("recalls.run", Verb::Post, "/v1/recalls");
pub(crate) const RECALLS_LIST: Op = op("recalls.list", Verb::Get, "/v1/recalls");
pub(crate) const RECALLS_FEEDBACK: Op = op("recalls.feedback", Verb::Post, "/v1/recalls/feedback");
pub(crate) const TURNS_SEND: Op = op("turns.send", Verb::Post, "/v1/turns");
pub(crate) const INGEST_SEND: Op = op("ingest.send", Verb::Post, "/v1/ingest");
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
pub(crate) const GRAPHS_ALIASES_LIST: Op = op(
    "graphs.aliases.list",
    Verb::Get,
    "/v1/graphs/{graph}/aliases",
);
pub(crate) const GRAPHS_ALIASES_COMMIT: Op = op(
    "graphs.aliases.commit",
    Verb::Post,
    "/v1/graphs/{graph}/aliases",
);
pub(crate) const GRAPHS_SOURCE_TURNS_RECORD: Op = op(
    "graphs.sourceTurns.record",
    Verb::Post,
    "/v1/graphs/{graph}/source-turns",
);
pub(crate) const GRAPHS_SOURCE_TURNS_LIST: Op = op(
    "graphs.sourceTurns.list",
    Verb::Get,
    "/v1/graphs/{graph}/source-turns",
);
pub(crate) const GRAPHS_SOURCE_TURNS_GET: Op = op(
    "graphs.sourceTurns.get",
    Verb::Get,
    "/v1/graphs/{graph}/source-turns/{id}",
);
pub(crate) const GRAPHS_NODES_BUMP_RECURRENCE: Op = op(
    "graphs.nodes.bumpRecurrence",
    Verb::Post,
    "/v1/graphs/{graph}/nodes/{id}/recurrence",
);
pub(crate) const GRAPHS_CORRECTIONS_CANDIDATES: Op = op(
    "graphs.corrections.candidates",
    Verb::Post,
    "/v1/graphs/{graph}/corrections/candidates",
);
pub(crate) const GRAPHS_EXTRACTION_SNAPSHOT: Op = op(
    "graphs.extraction.snapshot",
    Verb::Get,
    "/v1/graphs/{graph}/extraction/snapshot",
);
pub(crate) const GRAPHS_TRAVERSE: Op =
    op("graphs.traverse", Verb::Post, "/v1/graphs/{graph}/traverse");
pub(crate) const GRAPHS_PATHS: Op = op("graphs.paths", Verb::Post, "/v1/graphs/{graph}/paths");
pub(crate) const GRAPHS_PAGERANK: Op =
    op("graphs.pagerank", Verb::Post, "/v1/graphs/{graph}/pagerank");

#[cfg(test)]
pub(crate) const ALL: &[Op] = &[
    HEALTH,
    MEMORIES_LIST,
    MEMORIES_WRITE,
    MEMORIES_GET,
    MEMORIES_UPDATE,
    MEMORIES_LINK,
    MEMORIES_FORGET,
    GRAPH,
    RECALLS_RUN,
    RECALLS_LIST,
    RECALLS_FEEDBACK,
    TURNS_SEND,
    INGEST_SEND,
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
    GRAPHS_ALIASES_LIST,
    GRAPHS_ALIASES_COMMIT,
    GRAPHS_SOURCE_TURNS_RECORD,
    GRAPHS_SOURCE_TURNS_LIST,
    GRAPHS_SOURCE_TURNS_GET,
    GRAPHS_NODES_BUMP_RECURRENCE,
    GRAPHS_CORRECTIONS_CANDIDATES,
    GRAPHS_EXTRACTION_SNAPSHOT,
    GRAPHS_TRAVERSE,
    GRAPHS_PATHS,
    GRAPHS_PAGERANK,
];

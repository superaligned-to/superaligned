#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verb {
    Get,
    Post,
    Patch,
    Delete,
}

impl Verb {
    pub(crate) fn method(self) -> reqwest::Method {
        match self {
            Self::Get => reqwest::Method::GET,
            Self::Post => reqwest::Method::POST,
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
];

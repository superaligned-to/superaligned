use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::client::Client;
use crate::error::Error;
use crate::ops;
use crate::page::{Page, Paging};
use crate::transport::Call;

/// The memory calls of a [`Client`], from [`Client::memories`].
#[derive(Debug, Clone, Copy)]
pub struct Memories<'a> {
    client: &'a Client,
}

impl Client {
    /// The memory calls: write, list, search, get and forget.
    pub fn memories(&self) -> Memories<'_> {
        Memories { client: self }
    }
}

/// A memory to store directly, without extraction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Write {
    content: String,
    category: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    entity_ref: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    structured_attributes: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idempotency_key: Option<String>,
}

impl Write {
    /// A memory with its text and its category.
    ///
    /// The category is a built-in one, such as `fact`, `decision` or `preference`, or
    /// one the namespace defines.
    pub fn new(content: impl Into<String>, category: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            category: category.into(),
            subject: None,
            session_key: None,
            entity_ref: None,
            structured_attributes: BTreeMap::new(),
            idempotency_key: None,
        }
    }

    /// Who asserted it: `user`, `agent` or `world`.
    #[must_use]
    pub fn subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }

    /// The conversation it came from.
    #[must_use]
    pub fn session_key(mut self, key: impl Into<String>) -> Self {
        self.session_key = Some(key.into());
        self
    }

    /// The stable slug of the thing it is about.
    #[must_use]
    pub fn entity_ref(mut self, entity: impl Into<String>) -> Self {
        self.entity_ref = Some(entity.into());
        self
    }

    /// Set an attribute. A later memory with the same entity and attribute supersedes this one.
    #[must_use]
    pub fn attribute(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.structured_attributes.insert(name.into(), value.into());
        self
    }

    /// Make a retry safe: the same key stores one memory.
    #[must_use]
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }
}

/// The result of storing a memory.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct Written {
    /// The memory id, `mem-` and hex digits; `None` when nothing was stored.
    pub id: Option<String>,
    /// Whether the memory already existed.
    pub duplicate: bool,
}

/// Filters for listing memories, newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryQuery {
    paging: Paging,
    contains: Option<String>,
    entity_ref: Option<String>,
}

impl MemoryQuery {
    /// List everything in the namespace.
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask for at most this many memories.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.paging = self.paging.limit(limit);
        self
    }

    /// Continue from the `next_cursor` of a previous page.
    #[must_use]
    pub fn cursor(mut self, cursor: impl Into<String>) -> Self {
        self.paging = self.paging.cursor(cursor);
        self
    }

    /// Keep memories whose id, text, category or agent contains this text.
    #[must_use]
    pub fn contains(mut self, text: impl Into<String>) -> Self {
        self.contains = Some(text.into());
        self
    }

    /// Keep memories about this entity.
    #[must_use]
    pub fn entity_ref(mut self, entity: impl Into<String>) -> Self {
        self.entity_ref = Some(entity.into());
        self
    }

    fn query(&self) -> Vec<(&'static str, String)> {
        let mut query = Vec::new();
        self.paging.push_query(&mut query);
        if let Some(text) = &self.contains {
            query.push(("search", text.clone()));
        }
        if let Some(entity) = &self.entity_ref {
            query.push(("entityRef", entity.clone()));
        }
        query
    }
}

/// How a search orders its results.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SearchOrder {
    /// Best match first.
    Relevance,
    /// Newest first.
    Recent,
}

/// A ranked search over the memories of a namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Search {
    text: String,
    paging: Paging,
    category: Option<String>,
    subject: Option<String>,
    thread_id: Option<String>,
    entity_ref: Option<String>,
    since: Option<String>,
    until: Option<String>,
    order: Option<SearchOrder>,
}

impl Search {
    /// Search for this text.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            paging: Paging::new(),
            category: None,
            subject: None,
            thread_id: None,
            entity_ref: None,
            since: None,
            until: None,
            order: None,
        }
    }

    /// Ask for at most this many results.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.paging = self.paging.limit(limit);
        self
    }

    /// Continue from the `next_cursor` of a previous page. Search cursors expire after 10 minutes.
    #[must_use]
    pub fn cursor(mut self, cursor: impl Into<String>) -> Self {
        self.paging = self.paging.cursor(cursor);
        self
    }

    /// Keep one category.
    #[must_use]
    pub fn category(mut self, category: impl Into<String>) -> Self {
        self.category = Some(category.into());
        self
    }

    /// Keep one subject: `user`, `agent` or `world`.
    #[must_use]
    pub fn subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }

    /// Keep one conversation thread.
    #[must_use]
    pub fn thread_id(mut self, thread: impl Into<String>) -> Self {
        self.thread_id = Some(thread.into());
        self
    }

    /// Keep memories about this entity.
    #[must_use]
    pub fn entity_ref(mut self, entity: impl Into<String>) -> Self {
        self.entity_ref = Some(entity.into());
        self
    }

    /// Keep memories observed at or after this ISO 8601 instant.
    #[must_use]
    pub fn since(mut self, instant: impl Into<String>) -> Self {
        self.since = Some(instant.into());
        self
    }

    /// Keep memories observed at or before this ISO 8601 instant.
    #[must_use]
    pub fn until(mut self, instant: impl Into<String>) -> Self {
        self.until = Some(instant.into());
        self
    }

    /// Choose the order of the results.
    #[must_use]
    pub fn order(mut self, order: SearchOrder) -> Self {
        self.order = Some(order);
        self
    }

    fn query(&self) -> Vec<(&'static str, String)> {
        let mut query = vec![("q", self.text.clone())];
        self.paging.push_query(&mut query);
        for (key, value) in [
            ("category", &self.category),
            ("subject", &self.subject),
            ("threadId", &self.thread_id),
            ("entityRef", &self.entity_ref),
            ("since", &self.since),
            ("until", &self.until),
        ] {
            if let Some(value) = value {
                query.push((key, value.clone()));
            }
        }
        match self.order {
            Some(SearchOrder::Relevance) => query.push(("sort", "relevance".to_owned())),
            Some(SearchOrder::Recent) => query.push(("sort", "recent".to_owned())),
            None => {}
        }
        query
    }
}

/// How much a memory matters, as the server scored it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct Importance {
    /// The score.
    pub score: f64,
    /// The level the score falls in.
    pub level: String,
    /// Why it scored this way.
    #[serde(default)]
    pub reasons: Vec<String>,
}

/// One memory in a list.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct MemoryListItem {
    /// The memory id.
    pub id: String,
    /// A short title, when the memory has one.
    #[serde(default)]
    pub title: Option<String>,
    /// The namespace it lives in.
    #[serde(default)]
    pub namespace: Option<String>,
    /// The kind of record.
    #[serde(default)]
    pub kind: Option<String>,
    /// The memory text.
    pub content: String,
    /// The category.
    #[serde(default)]
    pub category: Option<String>,
    /// The importance, as the server reports it: a number or an object.
    #[serde(default)]
    pub importance: Option<Value>,
    /// When it was created, as an ISO 8601 instant.
    #[serde(default)]
    pub created: Option<String>,
}

/// One memory in a search result.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct MemorySearchItem {
    /// The memory id.
    pub id: String,
    /// The memory text.
    pub content: String,
    /// The category.
    #[serde(default)]
    pub category: Option<String>,
    /// Who asserted it.
    #[serde(default)]
    pub subject: Option<String>,
    /// The conversation thread it belongs to.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// The entity it is about.
    #[serde(default)]
    pub entity_ref: Option<String>,
    /// The namespace it lives in.
    #[serde(default)]
    pub namespace: Option<String>,
    /// When it was created.
    #[serde(default)]
    pub created: Option<String>,
    /// When the fact was observed.
    #[serde(default)]
    pub observed_at: Option<String>,
    /// Where it came from.
    #[serde(default)]
    pub source: Option<String>,
    /// Its tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Its importance.
    #[serde(default)]
    pub importance: Option<Importance>,
}

/// The metadata stored with a memory.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Frontmatter {
    /// The memory id.
    #[serde(default)]
    pub id: Option<String>,
    /// The category.
    #[serde(default)]
    pub category: Option<String>,
    /// The namespace it lives in.
    #[serde(default)]
    pub namespace: Option<String>,
    /// When it was created.
    #[serde(default)]
    pub created: Option<String>,
    /// When it last changed.
    #[serde(default)]
    pub updated: Option<String>,
    /// When the fact was observed.
    #[serde(default)]
    pub observed_at: Option<String>,
    /// Its status, such as `active`.
    #[serde(default)]
    pub status: Option<String>,
    /// Where it came from.
    #[serde(default)]
    pub source: Option<String>,
    /// The conversation thread it belongs to.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Its importance.
    #[serde(default)]
    pub importance: Option<Importance>,
}

/// One stored memory with its metadata.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct MemoryFile {
    /// Where the server keeps it.
    #[serde(default)]
    pub locator: Option<String>,
    /// The memory id.
    #[serde(default)]
    pub id: Option<String>,
    /// The stored metadata.
    pub frontmatter: Frontmatter,
    /// The memory text.
    pub content: String,
}

#[derive(Deserialize)]
struct Forgotten {
    forgotten: bool,
}

impl Memories<'_> {
    /// Store one memory directly, without extraction.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request is over the size limit, fails or is refused.
    pub async fn write(&self, memory: &Write) -> Result<Written, Error> {
        self.client
            .send(Call::new(ops::MEMORIES_WRITE).json(memory)?)
            .await
    }

    /// List memories, newest first.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn list(&self, query: &MemoryQuery) -> Result<Page<MemoryListItem>, Error> {
        self.client
            .send(Call::new(ops::MEMORIES_LIST).query(query.query()))
            .await
    }

    /// Search memories by text.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn search(&self, search: &Search) -> Result<Page<MemorySearchItem>, Error> {
        self.client
            .send(Call::new(ops::MEMORIES_LIST).query(search.query()))
            .await
    }

    /// Fetch one memory by id.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::NotFound`](crate::ErrorKind::NotFound) when the id is unknown,
    /// or another [`Error`] when the request fails.
    pub async fn get(&self, id: &str) -> Result<MemoryFile, Error> {
        self.client
            .send(Call::new(ops::MEMORIES_GET).param(id))
            .await
    }

    /// Mark one memory forgotten. Only an operator can reverse it.
    ///
    /// Returns whether the server forgot it.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn forget(&self, id: &str) -> Result<bool, Error> {
        let res: Forgotten = self
            .client
            .send(Call::new(ops::MEMORIES_FORGET).param(id))
            .await?;
        Ok(res.forgotten)
    }
}

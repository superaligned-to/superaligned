use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::client::Client;
use crate::error::Error;
use crate::ops;
use crate::page::{Page, Paging};
use crate::transport::Call;

/// The recall calls of a [`Client`], from [`Client::recalls`].
#[derive(Debug, Clone, Copy)]
pub struct Recalls<'a> {
    client: &'a Client,
}

impl Client {
    /// The recall calls: run a recall, read past recalls and send feedback.
    pub fn recalls(&self) -> Recalls<'_> {
        Recalls { client: self }
    }
}

/// Which relevance floor a recall applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Surface {
    /// The floor that harness hooks use, so weak matches are left out.
    Hook,
}

/// A request to recall packed memory context for a prompt.
///
/// Only the prompt is required. The server picks the rest from the namespace settings.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Recall {
    prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    as_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    budget_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_hops: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    beam_width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_nodes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_score: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hop_decay: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mmr_lambda: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    semantic_budget_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trace: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bind: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    include_derived: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    include_source: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    with_memories: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    surface: Option<Surface>,
}

impl Recall {
    /// Recall what matters for this prompt: what the caller is about to answer.
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            session_key: None,
            as_of: None,
            limit: None,
            budget_tokens: None,
            max_hops: None,
            beam_width: None,
            max_nodes: None,
            min_score: None,
            hop_decay: None,
            mmr_lambda: None,
            semantic_budget_ms: None,
            trace: None,
            bind: None,
            include_derived: None,
            include_source: None,
            with_memories: None,
            surface: None,
        }
    }

    /// Tie the recall to a conversation.
    #[must_use]
    pub fn session_key(mut self, key: impl Into<String>) -> Self {
        self.session_key = Some(key.into());
        self
    }

    /// Recall the memories as they were believed at this ISO 8601 instant.
    #[must_use]
    pub fn as_of(mut self, instant: impl Into<String>) -> Self {
        self.as_of = Some(instant.into());
        self
    }

    /// Cap the number of memories packed.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Set the token budget for the packed context.
    #[must_use]
    pub fn budget_tokens(mut self, tokens: u32) -> Self {
        self.budget_tokens = Some(tokens);
        self
    }

    /// Set how many graph hops the walk may take from a match.
    #[must_use]
    pub fn max_hops(mut self, hops: u32) -> Self {
        self.max_hops = Some(hops);
        self
    }

    /// Set how many candidates the graph walk keeps at each hop.
    #[must_use]
    pub fn beam_width(mut self, width: u32) -> Self {
        self.beam_width = Some(width);
        self
    }

    /// Cap the number of graph nodes the walk visits.
    #[must_use]
    pub fn max_nodes(mut self, nodes: u32) -> Self {
        self.max_nodes = Some(nodes);
        self
    }

    /// Drop candidates that score below this.
    #[must_use]
    pub fn min_score(mut self, score: f64) -> Self {
        self.min_score = Some(score);
        self
    }

    /// Set how much a candidate's score decays with each hop.
    #[must_use]
    pub fn hop_decay(mut self, decay: f64) -> Self {
        self.hop_decay = Some(decay);
        self
    }

    /// Set the diversity weight used to pick among similar memories.
    #[must_use]
    pub fn mmr_lambda(mut self, lambda: f64) -> Self {
        self.mmr_lambda = Some(lambda);
        self
    }

    /// Give recall setup and one query embedding this many milliseconds.
    ///
    /// A recall that runs out of budget falls back to text and graph matching.
    #[must_use]
    pub fn semantic_budget_ms(mut self, millis: u32) -> Self {
        self.semantic_budget_ms = Some(millis);
        self
    }

    /// Also return the candidate trace.
    #[must_use]
    pub fn trace(mut self, on: bool) -> Self {
        self.trace = Some(on);
        self
    }

    /// Bind the recall to its session.
    #[must_use]
    pub fn bind(mut self, on: bool) -> Self {
        self.bind = Some(on);
        self
    }

    /// Include derived memories.
    #[must_use]
    pub fn include_derived(mut self, on: bool) -> Self {
        self.include_derived = Some(on);
        self
    }

    /// Also pack the conversation turns the matching memories came from.
    #[must_use]
    pub fn include_source(mut self, on: bool) -> Self {
        self.include_source = Some(on);
        self
    }

    /// Also return each packed memory's id and text, in packed order.
    #[must_use]
    pub fn with_memories(mut self, on: bool) -> Self {
        self.with_memories = Some(on);
        self
    }

    /// Apply the relevance floor of a calling surface.
    #[must_use]
    pub fn surface(mut self, surface: Surface) -> Self {
        self.surface = Some(surface);
        self
    }
}

/// The packed context a recall returns.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct RecallResult {
    /// Markdown context packed under the token budget, ready to put in a prompt.
    pub context: String,
    /// Whether the budget cut some matches.
    pub truncated: bool,
    /// The memories packed into the context.
    pub included_memories: Vec<IncludedMemory>,
    /// Matches left out of the context.
    pub omitted: Vec<Value>,
    /// Whether the recall fell back to a cheaper path.
    pub degraded: bool,
    /// How many seed matches the search found.
    #[serde(default)]
    pub seed_count: Option<u32>,
    /// How many memories the graph walk added.
    #[serde(default)]
    pub expanded_count: Option<u32>,
    /// The candidate trace, when the request set `trace`.
    #[serde(default)]
    pub trace: Option<Trace>,
    /// The settings the recall ran with.
    pub settings: RecallSettings,
    /// Each packed memory's id and text, when the request set `with_memories`.
    #[serde(default)]
    pub memories: Option<Vec<RecalledMemory>>,
}

/// A memory packed into the context.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct IncludedMemory {
    /// The memory id.
    pub id: String,
    /// Where the server keeps it.
    #[serde(default)]
    pub locator: Option<String>,
}

/// A memory's id and text, in packed order.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct RecalledMemory {
    /// The memory id.
    pub id: String,
    /// The memory text.
    pub content: String,
}

/// A memory id with its score at one stage of a recall.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct ScoredId {
    /// The memory id.
    pub id: String,
    /// The score at this stage.
    pub score: f64,
    /// How many graph hops from a seed, for walk results.
    #[serde(default)]
    pub hops: Option<u32>,
}

/// The candidates at each stage of a recall.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[non_exhaustive]
pub struct Trace {
    /// Matches from text search.
    #[serde(default)]
    pub lexical: Vec<ScoredId>,
    /// Matches from vector search.
    #[serde(default)]
    pub vector: Vec<ScoredId>,
    /// Text and vector matches merged.
    #[serde(default)]
    pub merged: Vec<ScoredId>,
    /// Memories the graph walk added.
    #[serde(default)]
    pub walk: Vec<ScoredId>,
    /// Candidates dropped before ranking.
    #[serde(default)]
    pub dropped: Vec<Value>,
    /// Candidates after ranking.
    #[serde(default)]
    pub ranked: Vec<ScoredId>,
    /// The candidates that were packed.
    #[serde(default)]
    pub selected: Vec<ScoredId>,
}

/// The settings a recall ran with.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct RecallSettings {
    /// The token budget.
    #[serde(default)]
    pub budget_tokens: Option<u32>,
    /// The cap on memories packed; zero means no cap.
    #[serde(default)]
    pub limit: Option<u32>,
    /// The hop limit of the graph walk.
    #[serde(default)]
    pub max_hops: Option<u32>,
    /// The beam width of the graph walk.
    #[serde(default)]
    pub beam_width: Option<u32>,
    /// The score floor.
    #[serde(default)]
    pub min_score: Option<f64>,
    /// The score decay per hop.
    #[serde(default)]
    pub hop_decay: Option<f64>,
    /// The diversity weight.
    #[serde(default)]
    pub mmr_lambda: Option<f64>,
    /// The events the server observes for this namespace.
    #[serde(default)]
    pub observe_events: Vec<String>,
}

/// Filters for reading past recalls, newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecallQuery {
    paging: Paging,
    since: Option<String>,
    until: Option<String>,
    summary: bool,
}

impl RecallQuery {
    /// Read the newest recalls.
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask for at most this many recalls.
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

    /// Keep recalls at or after this ISO 8601 instant.
    #[must_use]
    pub fn since(mut self, instant: impl Into<String>) -> Self {
        self.since = Some(instant.into());
        self
    }

    /// Keep recalls at or before this ISO 8601 instant.
    #[must_use]
    pub fn until(mut self, instant: impl Into<String>) -> Self {
        self.until = Some(instant.into());
        self
    }

    /// Leave out each recall's packed context and scores.
    #[must_use]
    pub fn summary(mut self) -> Self {
        self.summary = true;
        self
    }

    fn query(&self) -> Vec<(&'static str, String)> {
        let mut query = Vec::new();
        self.paging.push_query(&mut query);
        if let Some(since) = &self.since {
            query.push(("since", since.clone()));
        }
        if let Some(until) = &self.until {
            query.push(("until", until.clone()));
        }
        if self.summary {
            query.push(("view", "summary".to_owned()));
        }
        query
    }
}

/// One past recall.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct RecallLogItem {
    /// When it ran, as an ISO 8601 instant.
    pub at: String,
    /// Its sequence number in the log.
    #[serde(default)]
    pub seq: Option<u64>,
    /// The token it ran under.
    #[serde(default)]
    pub token_id: Option<String>,
    /// The namespace it ran in.
    #[serde(default)]
    pub namespace: Option<String>,
    /// The packed context; left out of a summary.
    #[serde(default)]
    pub context: Option<String>,
    /// A hash of the packed context.
    #[serde(default)]
    pub context_hash: Option<String>,
    /// The prompt it ran for.
    pub prompt: String,
    /// A hash of the prompt.
    #[serde(default)]
    pub prompt_hash: Option<String>,
    /// The parameters it ran with.
    #[serde(default)]
    pub params: Option<Map<String, Value>>,
    /// The ids of the memories it packed.
    pub selected_ids: Vec<String>,
    /// How many tokens it packed.
    #[serde(default)]
    pub packed_tokens: Option<u32>,
    /// Whether the budget cut some matches.
    #[serde(default)]
    pub truncated: Option<bool>,
    /// How long it took, in milliseconds.
    #[serde(default)]
    pub latency_ms: Option<u64>,
}

/// Whether a recalled memory helped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Verdict {
    /// The memory helped.
    Used,
    /// The memory was not relevant.
    Irrelevant,
    /// The memory was wrong.
    Wrong,
}

/// Feedback on the memories a recall returned.
///
/// Feedback is advisory: it never changes ranking, corrections or forgetting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Feedback {
    memory_ids: Vec<String>,
    verdict: Verdict,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_key: Option<String>,
}

impl Feedback {
    /// One verdict for one to fifty memory ids.
    pub fn new<I, S>(memory_ids: I, verdict: Verdict) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            memory_ids: memory_ids.into_iter().map(Into::into).collect(),
            verdict,
            session_key: None,
        }
    }

    /// Tie the feedback to a conversation.
    #[must_use]
    pub fn session_key(mut self, key: impl Into<String>) -> Self {
        self.session_key = Some(key.into());
        self
    }
}

/// The outcome of sending [`Feedback`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct FeedbackResult {
    /// The ids the server recorded.
    pub accepted: Vec<String>,
    /// The ids it left out, with reasons.
    pub dropped: Vec<Value>,
}

impl Recalls<'_> {
    /// Recall packed memory context for a prompt.
    ///
    /// A recall leaves a record in the recall log.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request is over the size limit, fails or is refused.
    pub async fn run(&self, recall: &Recall) -> Result<RecallResult, Error> {
        self.client
            .send(Call::new(ops::RECALLS_RUN).json(recall)?)
            .await
    }

    /// Read past recalls, newest first.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn list(&self, query: &RecallQuery) -> Result<Page<RecallLogItem>, Error> {
        self.client
            .send(Call::new(ops::RECALLS_LIST).query(query.query()))
            .await
    }

    /// Record whether the memories of a recall helped.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn feedback(&self, feedback: &Feedback) -> Result<FeedbackResult, Error> {
        self.client
            .send(Call::new(ops::RECALLS_FEEDBACK).json(feedback)?)
            .await
    }
}

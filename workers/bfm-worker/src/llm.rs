//! Extraction interface and OpenAI-compatible LLM extractor for the standalone worker.

use std::future::Future;
use std::pin::Pin;

use bfm::graphs::ExtractionSnapshotResponse;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedMemory {
    pub content: String,
    pub category: String,
    #[serde(default)]
    pub entity_ref: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub valid_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedAlias {
    pub from: String,
    pub to: String,
    pub same: bool,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractionPlan {
    #[serde(default)]
    pub memories: Vec<ExtractedMemory>,
    #[serde(default)]
    pub recurrences: Vec<String>,
    #[serde(default)]
    pub aliases: Vec<ExtractedAlias>,
}

#[derive(Clone, Debug)]
pub struct ExtractionInput {
    pub graph: String,
    pub session_key: String,
    pub role: String,
    pub content: String,
    pub at: String,
    pub snapshot: ExtractionSnapshotResponse,
}

pub type ExtractFuture<'a> = Pin<Box<dyn Future<Output = Result<ExtractionPlan, String>> + Send + 'a>>;

pub trait Extractor: Send + Sync {
    fn extract<'a>(&'a self, input: &'a ExtractionInput) -> ExtractFuture<'a>;
}

/// Deterministic pass-through extractor used when no LLM endpoint is configured.
#[derive(Clone, Debug, Default)]
pub struct PassthroughExtractor;

impl Extractor for PassthroughExtractor {
    fn extract<'a>(&'a self, input: &'a ExtractionInput) -> ExtractFuture<'a> {
        Box::pin(async move {
            let trimmed = input.content.trim();
            if trimmed.is_empty() {
                return Ok(ExtractionPlan::default());
            }
            Ok(ExtractionPlan {
                memories: vec![ExtractedMemory {
                    content: trimmed.to_owned(),
                    category: "fact".to_owned(),
                    entity_ref: None,
                    tags: Vec::new(),
                    valid_at: None,
                }],
                recurrences: Vec::new(),
                aliases: Vec::new(),
            })
        })
    }
}

/// OpenAI-compatible `/v1/chat/completions` extractor.
#[derive(Clone, Debug)]
pub struct OpenAiExtractor {
    http: reqwest::Client,
    base_url: String,
    model: String,
    api_key: Option<String>,
}

impl OpenAiExtractor {
    pub fn new(
        base_url: impl Into<String>,
        model: impl Into<String>,
        api_key: Option<String>,
    ) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|e| format!("build llm http client: {e}"))?;
        Ok(Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            model: model.into(),
            api_key,
        })
    }
}

impl Extractor for OpenAiExtractor {
    fn extract<'a>(&'a self, input: &'a ExtractionInput) -> ExtractFuture<'a> {
        Box::pin(async move {
            let url = if self.base_url.ends_with("/chat/completions") {
                self.base_url.clone()
            } else {
                format!("{}/chat/completions", self.base_url)
            };
            let system = "Extract durable memories from the conversation turn as strict JSON: \
                {\"memories\":[{\"content\":\"...\",\"category\":\"fact|preference|decision|event\",\"entity_ref\":null,\"tags\":[]}],\
                \"recurrences\":[],\"aliases\":[]}. Return empty arrays if nothing durable is present.";
            let body = json!({
                "model": self.model,
                "response_format": { "type": "json_object" },
                "messages": [
                    { "role": "system", "content": system },
                    { "role": "user", "content": format!("[{} {}] {}", input.at, input.role, input.content) }
                ]
            });
            let mut req = self.http.post(&url).json(&body);
            if let Some(key) = &self.api_key {
                req = req.bearer_auth(key);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| format!("llm request failed: {e}"))?;
            if !resp.status().is_success() {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                return Err(format!("llm returned HTTP {status}: {text}"));
            }
            let raw: Value = resp
                .json()
                .await
                .map_err(|e| format!("decode llm response: {e}"))?;
            let content = raw
                .pointer("/choices/0/message/content")
                .and_then(Value::as_str)
                .ok_or_else(|| "llm response missing choices[0].message.content".to_owned())?;
            serde_json::from_str::<ExtractionPlan>(content)
                .map_err(|e| format!("parse extraction JSON: {e}"))
        })
    }
}

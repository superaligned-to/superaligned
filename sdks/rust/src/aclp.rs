use aclp::events::{ContentBlock, InputSubmittedParams};
use aclp::{Callbacks, ResultSchema, SchemaError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::client::Client;
use crate::error::Error;
use crate::recalls::Recall;

pub const CONTEXT_RESULT_SCHEMA: &str = r#"{"type":"object","properties":{"context":{"type":"array","items":{"type":"object","properties":{"id":{"type":"string","minLength":1},"content":{"type":"string"}},"required":["content"],"additionalProperties":false}},"warnings":{"type":"array","items":{"type":"string"}}},"required":["context"],"additionalProperties":false}"#;

pub const DEFAULT_MAX_ITEMS: usize = 8;
pub const DEFAULT_MAX_BYTES: usize = 8192;

const FILLER_WORDS: [&str; 36] = [
    "again", "alright", "and", "anything", "carry", "continue", "doing", "done", "else", "going",
    "good", "great", "just", "keep", "next", "now", "okay", "please", "proceed", "right", "same",
    "still", "sure", "thank", "thanks", "that", "the", "then", "this", "what", "whatever", "with",
    "yeah", "yes", "you", "your",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub content: String,
}

impl ContextItem {
    pub fn new(content: impl Into<String>) -> Self {
        Self {
            id: None,
            content: content.into(),
        }
    }

    pub fn with_id(id: impl Into<String>, content: impl Into<String>) -> Self {
        let id = id.into();
        Self {
            id: (!id.is_empty()).then_some(id),
            content: content.into(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextReply {
    pub context: Vec<ContextItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecallConfig {
    pub graph: Option<String>,
    pub limit: Option<u32>,
    pub max_items: usize,
    pub max_bytes: usize,
    pub skip_filler: bool,
}

impl Default for RecallConfig {
    fn default() -> Self {
        Self {
            graph: None,
            limit: None,
            max_items: DEFAULT_MAX_ITEMS,
            max_bytes: DEFAULT_MAX_BYTES,
            skip_filler: true,
        }
    }
}

impl RecallConfig {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn graph(mut self, graph: impl Into<String>) -> Self {
        self.graph = Some(graph.into());
        self
    }

    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    pub fn max_items(mut self, max_items: usize) -> Self {
        self.max_items = max_items;
        self
    }

    pub fn max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    pub fn skip_filler(mut self, on: bool) -> Self {
        self.skip_filler = on;
        self
    }
}

pub fn context_result_schema() -> Result<ResultSchema<ContextReply>, SchemaError> {
    ResultSchema::new(json!({
        "type": "object",
        "properties": {
            "context": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "minLength": 1 },
                        "content": { "type": "string" }
                    },
                    "required": ["content"],
                    "additionalProperties": false
                }
            },
            "warnings": {
                "type": "array",
                "items": { "type": "string" }
            },
            "notices": {
                "type": "array",
                "items": { "type": "string" }
            }
        },
        "required": ["context"],
        "additionalProperties": false
    }))
}

pub fn prompt_text(params: &InputSubmittedParams) -> String {
    params
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn trimmed_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub fn extract_workspace(structured: &Value) -> Option<String> {
    if let Some(repo) = trimmed_field(structured, "repo") {
        return Some(repo.to_owned());
    }
    trimmed_field(structured, "cwd")
        .and_then(|cwd| cwd.rsplit('/').find(|part| !part.is_empty()))
        .map(str::to_owned)
}

pub fn is_filler_prompt(prompt: &str) -> bool {
    let trimmed = prompt.trim();
    if trimmed.is_empty() || trimmed.starts_with("<task-notification") {
        return true;
    }
    trimmed
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.len() >= 3 && !FILLER_WORDS.contains(word))
        .take(2)
        .count()
        < 2
}

pub fn build_context_items(
    memories: Vec<ContextItem>,
    max_items: usize,
    max_bytes: usize,
) -> Vec<ContextItem> {
    let mut kept: Vec<ContextItem> = Vec::new();
    let mut bytes = 2usize;
    for mut item in memories {
        if kept.len() >= max_items {
            break;
        }
        if item.id.as_deref().is_some_and(str::is_empty) {
            item.id = None;
        }
        let encoded = serde_json::to_vec(&item).map_or(usize::MAX, |b| b.len());
        let len = encoded.saturating_add(usize::from(!kept.is_empty()));
        if bytes.saturating_add(len) > max_bytes {
            continue;
        }
        bytes += len;
        kept.push(item);
    }
    kept
}

pub async fn recall_for_input(
    client: &Client,
    params: &InputSubmittedParams,
    cfg: &RecallConfig,
) -> Result<ContextReply, Error> {
    let prompt = prompt_text(params);
    if prompt.trim().is_empty() || (cfg.skip_filler && is_filler_prompt(&prompt)) {
        return Ok(ContextReply::default());
    }
    let limit = cfg
        .limit
        .unwrap_or_else(|| u32::try_from(cfg.max_items).unwrap_or(u32::MAX));
    let mut req = Recall::new(prompt)
        .session_key(&params.session_id)
        .limit(limit)
        .with_memories(true);
    if let Some(workspace) = params
        .structured_content
        .as_ref()
        .and_then(extract_workspace)
    {
        req = req.workspace(workspace);
    }
    let res = match cfg.graph.as_deref() {
        Some(graph) => client.graphs().recall(graph, &req).await?,
        None => client.recall(req).await?,
    };
    let items = match res.memories {
        Some(memories) => memories
            .into_iter()
            .map(|m| ContextItem::with_id(m.id, m.content))
            .collect(),
        None if !res.context.trim().is_empty() => vec![ContextItem::new(res.context)],
        None => Vec::new(),
    };
    Ok(ContextReply {
        context: build_context_items(items, cfg.max_items, cfg.max_bytes),
        warnings: Vec::new(),
        notices: Vec::new(),
    })
}

pub fn recall_callbacks(client: Client, cfg: RecallConfig) -> Result<Callbacks, SchemaError> {
    let schema = context_result_schema()?;
    let callbacks = Callbacks::new().request(&schema, move |params: InputSubmittedParams| {
        let client = client.clone();
        let cfg = cfg.clone();
        async move { recall_for_input(&client, &params, &cfg).await }
    });
    Ok(callbacks)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn context_schema_compiles_and_matches_constant() {
        let from_const: Value =
            serde_json::from_str(CONTEXT_RESULT_SCHEMA).expect("constant schema is valid JSON");
        let schema = context_result_schema().expect("schema compiles");
        assert!(ResultSchema::<ContextReply>::new(from_const).is_ok());
        assert_eq!(schema.schema()["required"], json!(["context"]));
    }

    #[test]
    fn filler_detection_and_workspace_extraction_match_expected_rules() {
        assert!(is_filler_prompt("  "));
        assert!(is_filler_prompt(
            "<task-notification>done</task-notification>"
        ));
        assert!(is_filler_prompt("okay thanks please continue"));
        assert!(!is_filler_prompt("Where does the amber renderer deploy?"));

        assert_eq!(
            extract_workspace(&json!({"repo": "atlas", "cwd": "/tmp/other"})).as_deref(),
            Some("atlas")
        );
        assert_eq!(
            extract_workspace(&json!({"cwd": "/w/atlas/"})).as_deref(),
            Some("atlas")
        );
        assert_eq!(extract_workspace(&json!({})), None);
    }

    #[test]
    fn build_context_items_enforces_count_bytes_and_empty_ids() {
        let many: Vec<_> = (0..12)
            .map(|i| ContextItem::with_id(format!("m{i}"), "x"))
            .collect();
        assert_eq!(build_context_items(many, 5, 8192).len(), 5);

        let big = vec![
            ContextItem::with_id("a", "x".repeat(400)),
            ContextItem::with_id("b", "y".repeat(400)),
        ];
        assert_eq!(build_context_items(big, 8, 500).len(), 1);

        let cleaned = build_context_items(
            vec![ContextItem {
                id: Some(String::new()),
                content: "anon".to_owned(),
            }],
            8,
            8192,
        );
        assert_eq!(cleaned, vec![ContextItem::new("anon")]);
    }

    #[test]
    fn build_context_items_skips_oversized_item() {
        let items = vec![
            ContextItem::with_id("big", "x".repeat(9000)),
            ContextItem::with_id("p", "User prefers pnpm."),
            ContextItem::with_id("q", "Uses biome."),
        ];
        assert_eq!(
            build_context_items(items, 8, 4096),
            vec![
                ContextItem::with_id("p", "User prefers pnpm."),
                ContextItem::with_id("q", "Uses biome."),
            ]
        );
    }
}

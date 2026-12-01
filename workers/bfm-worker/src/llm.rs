//! Extraction interface, ontology-driven OpenAI-compatible extractor, and
//! headless local harness CLI extractor (`claude-code`, `codex`, `opencode`, `agy`, `pi`).

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::config::{HarnessKind, InferenceProvider};
use crate::ontology::{
    OntologySpec, Related, build_extraction_schema, build_extraction_tool, build_system_prompt,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExtractedNode {
    #[serde(default)]
    pub ref_id: Option<String>,
    #[serde(rename = "type")]
    pub node_type: String,
    #[serde(default)]
    pub properties: BTreeMap<String, Value>,
    #[serde(default)]
    pub valid_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExtractedNodeUpdate {
    pub id: String,
    #[serde(rename = "type")]
    pub node_type: String,
    #[serde(default)]
    pub properties: BTreeMap<String, Value>,
    #[serde(default)]
    pub valid_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExtractedEdge {
    #[serde(rename = "type")]
    pub edge_type: String,
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub properties: BTreeMap<String, Value>,
    #[serde(default)]
    pub valid_at: Option<String>,
}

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
pub struct ExtractedRetraction {
    pub target_id: String,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedAlias {
    pub from: String,
    pub to: String,
    pub same: bool,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExtractionPlan {
    #[serde(default)]
    pub nodes: Vec<ExtractedNode>,
    #[serde(default)]
    pub edges: Vec<ExtractedEdge>,
    #[serde(default)]
    pub updates: Vec<ExtractedNodeUpdate>,
    #[serde(default)]
    pub close_nodes: Vec<String>,
    #[serde(default)]
    pub close_edges: Vec<String>,
    #[serde(default)]
    pub memories: Vec<ExtractedMemory>,
    #[serde(default)]
    pub retractions: Vec<ExtractedRetraction>,
    #[serde(default)]
    pub aliases: Vec<ExtractedAlias>,
}

impl ExtractionPlan {
    #[must_use]
    pub fn mutation_count(&self) -> usize {
        self.nodes.len()
            + self.edges.len()
            + self.updates.len()
            + self.close_nodes.len()
            + self.close_edges.len()
            + self.memories.len()
            + self.retractions.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.mutation_count() == 0 && self.aliases.is_empty()
    }
}

#[derive(Clone, Debug)]
pub struct ExtractionInput {
    pub graph: String,
    pub source: String,
    pub session_key: String,
    pub role: String,
    pub content: String,
    pub at: String,
    pub document_ref: Option<String>,
    pub ontology: OntologySpec,
    pub instructions: Option<String>,
    pub related: Vec<Related>,
}

pub type ExtractFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ExtractionPlan, String>> + Send + 'a>>;

pub trait Extractor: Send + Sync {
    fn extract<'a>(&'a self, input: &'a ExtractionInput) -> ExtractFuture<'a>;
}

pub fn build_extractor(provider: &InferenceProvider) -> Result<Arc<dyn Extractor>, String> {
    match provider {
        InferenceProvider::Passthrough => Ok(Arc::new(PassthroughExtractor)),
        InferenceProvider::OpenAi {
            base_url,
            model,
            api_key,
        } => Ok(Arc::new(OpenAiExtractor::new(
            base_url,
            model,
            api_key.clone(),
        )?)),
        InferenceProvider::Harness { kind, model, bin } => Ok(Arc::new(HarnessExtractor::new(
            *kind,
            model.clone(),
            bin.clone(),
        ))),
    }
}

/// Deterministic pass-through extractor used when no LLM endpoint or harness is configured.
///
/// Respects the destination graph's ontology: if the ontology defines custom non-category
/// node types, emits a node of the fallback (or first extractable) type; otherwise emits
/// a durable `fact` memory.
#[derive(Clone, Debug, Default)]
pub struct PassthroughExtractor;

impl Extractor for PassthroughExtractor {
    fn extract<'a>(&'a self, input: &'a ExtractionInput) -> ExtractFuture<'a> {
        Box::pin(async move {
            let trimmed = input.content.trim();
            if trimmed.is_empty() {
                return Ok(ExtractionPlan::default());
            }
            if !input.ontology.is_schemaless()
                && !input.ontology.is_memory_profile()
                && let Some(nt) = input.ontology.fallback_node_type()
            {
                let mut props = BTreeMap::new();
                let mut populated = false;
                for p in &nt.properties {
                    if p.required && p.value_type == "string" {
                        props.insert(p.name.clone(), json!(trimmed));
                        populated = true;
                    }
                }
                if !populated {
                    props.insert("content".to_owned(), json!(trimmed));
                }
                return Ok(ExtractionPlan {
                    nodes: vec![ExtractedNode {
                        ref_id: Some("n0".to_owned()),
                        node_type: nt.name.clone(),
                        properties: props,
                        valid_at: None,
                    }],
                    ..ExtractionPlan::default()
                });
            }
            Ok(ExtractionPlan {
                memories: vec![ExtractedMemory {
                    content: trimmed.to_owned(),
                    category: "fact".to_owned(),
                    entity_ref: None,
                    tags: Vec::new(),
                    valid_at: None,
                }],
                ..ExtractionPlan::default()
            })
        })
    }
}

/// Strips optional ```json ... ``` markdown fences and parses an [`ExtractionPlan`].
pub fn parse_extraction_json(raw: &str) -> Result<ExtractionPlan, String> {
    let start = raw
        .find('{')
        .ok_or_else(|| "parse extraction JSON: the answer holds no JSON object".to_owned())?;
    serde_json::Deserializer::from_str(&raw[start..])
        .into_iter::<ExtractionPlan>()
        .next()
        .unwrap_or_else(|| Err(serde::de::Error::custom("empty answer")))
        .map_err(|e| {
            let head: String = raw[start..].chars().take(120).collect();
            format!("parse extraction JSON: {e}; answer starts {head:?}")
        })
}

fn format_user_turn(input: &ExtractionInput) -> String {
    match &input.document_ref {
        Some(doc_ref) => format!("[{} document {}]\n{}", input.at, doc_ref, input.content),
        None => format!("[{} {}] {}", input.at, input.role, input.content),
    }
}

/// OpenAI-compatible `/v1/chat/completions` extractor driven dynamically by the
/// destination graph's ontology.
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
            .timeout(Duration::from_secs(60))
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
            let system = build_system_prompt(
                &input.ontology,
                &input.graph,
                input.instructions.as_deref(),
                &input.related,
            );
            let tool = build_extraction_tool(&input.ontology);
            let body = json!({
                "model": self.model,
                "response_format": { "type": "json_object" },
                "tools": [tool],
                "messages": [
                    { "role": "system", "content": system },
                    { "role": "user", "content": format_user_turn(input) }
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

            // Support either OpenAI tool_calls (`commit_extraction`) or direct JSON message content.
            if let Some(args) = raw
                .pointer("/choices/0/message/tool_calls/0/function/arguments")
                .and_then(Value::as_str)
            {
                return parse_extraction_json(args);
            }
            let content = raw
                .pointer("/choices/0/message/content")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    "llm response missing choices[0].message.content and tool_calls".to_owned()
                })?;
            parse_extraction_json(content)
        })
    }
}

const OPENCODE_DENY: &str = r#"{"permissions":[{"action":"*","resource":"*","effect":"deny"}]}"#;
const AGY_DENY: &str = r#"{"toolPermission":"strict","permissions":{"deny":["read_file(*)","write_file(*)","read_url(*)","execute_url(*)","command(*)","mcp(*)"]}}"#;

const STRIPPED_SECRET_ENVS: &[&str] = &[
    "BFM_WORKER_TOKEN",
    "BFM_DATABASE_URL",
    "BFM_LLM_API_KEY",
    "BFM_AUTH_TOKEN",
    "BFM_ADMIN_TOKEN",
];

struct HarnessSpec {
    bin: &'static str,
    args: &'static [&'static str],
    model_flag: &'static str,
    schema_flag: Option<&'static str>,
    env: &'static [(&'static str, &'static str)],
    format_stdin: fn(&str) -> String,
    parse_stdout: fn(&str) -> Result<String, String>,
}

fn plain_stdin(prompt: &str) -> String {
    prompt.to_owned()
}

fn agy_stdin(prompt: &str) -> String {
    let msg = json!({
        "event": "user",
        "message": { "content": prompt }
    });
    format!("{msg}\n")
}

fn text_at<'a>(v: &'a Value, path: &str) -> &'a str {
    v.pointer(path).and_then(Value::as_str).unwrap_or_default()
}

fn structured_or_text(v: &Value, text: &str) -> String {
    match v.get("structured_output") {
        Some(o) if !o.is_null() => o.to_string(),
        _ => text.to_owned(),
    }
}

fn parse_claude_stdout(out: &str) -> Result<String, String> {
    let v: Value =
        serde_json::from_str(out.trim()).map_err(|_| "claude printed no JSON answer".to_owned())?;
    let text = text_at(&v, "/result");
    if v.get("is_error").and_then(Value::as_bool) != Some(false) {
        let msg = if text.trim().is_empty() {
            "claude returned error"
        } else {
            text.trim()
        };
        return Err(msg.to_owned());
    }
    let content = structured_or_text(&v, text);
    if content.trim().is_empty() {
        return Err("claude printed no answer".to_owned());
    }
    Ok(content)
}

fn parse_codex_stdout(out: &str) -> Result<String, String> {
    let mut text = String::new();
    let mut err_msg = "codex printed no answer".to_owned();
    for line in out.lines() {
        let Ok(e) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        match text_at(&e, "/type") {
            "item.completed" if text_at(&e, "/item/type") == "agent_message" => {
                text = text_at(&e, "/item/text").to_owned();
            }
            "turn.failed" => return Err(text_at(&e, "/error/message").to_owned()),
            "error" => err_msg = text_at(&e, "/message").to_owned(),
            _ => {}
        }
    }
    if text.trim().is_empty() {
        Err(err_msg)
    } else {
        Ok(text)
    }
}

fn parse_opencode_stdout(out: &str) -> Result<String, String> {
    let mut text = String::new();
    for line in out.lines() {
        let Ok(e) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        match text_at(&e, "/type") {
            "text" => text.push_str(text_at(&e, "/part/text")),
            "error" => return Err(text_at(&e, "/error/message").to_owned()),
            _ => {}
        }
    }
    if text.trim().is_empty() {
        Err("opencode printed no answer".to_owned())
    } else {
        Ok(text)
    }
}

fn parse_agy_stdout(out: &str) -> Result<String, String> {
    let res = out
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .find(|e| text_at(e, "/event") == "result")
        .and_then(|e| e.get("result").cloned())
        .ok_or_else(|| "agy printed no result event".to_owned())?;
    if text_at(&res, "/status") != "SUCCESS" {
        return Err(format!(
            "{} {}",
            text_at(&res, "/status"),
            text_at(&res, "/error")
        ));
    }
    let content = structured_or_text(&res, text_at(&res, "/response"));
    if content.trim().is_empty() {
        return Err("agy printed no answer".to_owned());
    }
    Ok(content)
}

fn parse_pi_stdout(out: &str) -> Result<String, String> {
    let trimmed = out.trim();
    if trimmed.is_empty() {
        Err("pi printed no answer".to_owned())
    } else {
        Ok(trimmed.to_owned())
    }
}

fn harness_spec(kind: HarnessKind) -> HarnessSpec {
    match kind {
        HarnessKind::ClaudeCode => HarnessSpec {
            bin: "claude",
            args: &[
                "-p",
                "--output-format",
                "json",
                "--safe-mode",
                "--tools",
                "",
                "--strict-mcp-config",
                "--disable-slash-commands",
                "--no-session-persistence",
            ],
            model_flag: "--model",
            schema_flag: Some("--json-schema"),
            env: &[],
            format_stdin: plain_stdin,
            parse_stdout: parse_claude_stdout,
        },
        HarnessKind::Codex => HarnessSpec {
            bin: "codex",
            args: &[
                "exec",
                "--json",
                "--ephemeral",
                "--ignore-user-config",
                "--ignore-rules",
                "--skip-git-repo-check",
                "--sandbox",
                "read-only",
                "--disable",
                "shell_tool",
                "--disable",
                "unified_exec",
                "--disable",
                "apps",
                "--disable",
                "plugins",
                "--disable",
                "multi_agent",
                "--disable",
                "hooks",
                "--config",
                "web_search=\"disabled\"",
            ],
            model_flag: "--model",
            schema_flag: None,
            env: &[],
            format_stdin: plain_stdin,
            parse_stdout: parse_codex_stdout,
        },
        HarnessKind::OpenCode => HarnessSpec {
            bin: "opencode",
            args: &["run", "--standalone", "--format", "json", "--archived"],
            model_flag: "--model",
            schema_flag: None,
            env: &[("OPENCODE_CONFIG_CONTENT", OPENCODE_DENY)],
            format_stdin: plain_stdin,
            parse_stdout: parse_opencode_stdout,
        },
        HarnessKind::Agy => HarnessSpec {
            bin: "agy",
            args: &[
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--disable-slash-commands",
                "--settings",
                AGY_DENY,
            ],
            model_flag: "--model",
            schema_flag: Some("--json-schema"),
            env: &[],
            format_stdin: agy_stdin,
            parse_stdout: parse_agy_stdout,
        },
        HarnessKind::Pi => HarnessSpec {
            bin: "pi",
            args: &[
                "--print",
                "--no-session",
                "--no-tools",
                "--no-mcp",
                "--no-extensions",
                "--no-skills",
                "--no-prompt-templates",
                "--no-context-files",
            ],
            model_flag: "--model",
            schema_flag: None,
            env: &[],
            format_stdin: plain_stdin,
            parse_stdout: parse_pi_stdout,
        },
    }
}

/// Headless local agent harness CLI extractor (`claude-code`, `codex`, `opencode`, `agy`, `pi`).
///
/// Runs one isolated child process per extraction with its own tools disabled,
/// an empty temporary working directory, and BFM secret env vars stripped.
#[derive(Clone, Debug)]
pub struct HarnessExtractor {
    kind: HarnessKind,
    model: Option<String>,
    bin_override: Option<PathBuf>,
    timeout: Duration,
}

impl HarnessExtractor {
    #[must_use]
    pub fn new(kind: HarnessKind, model: Option<String>, bin_override: Option<String>) -> Self {
        Self {
            kind,
            model,
            bin_override: bin_override.map(PathBuf::from),
            timeout: Duration::from_secs(120),
        }
    }
}

impl Extractor for HarnessExtractor {
    fn extract<'a>(&'a self, input: &'a ExtractionInput) -> ExtractFuture<'a> {
        Box::pin(async move {
            let spec = harness_spec(self.kind);
            let schema = build_extraction_schema(&input.ontology);
            let schema_str = schema.to_string();
            let system = build_system_prompt(
                &input.ontology,
                &input.graph,
                input.instructions.as_deref(),
                &input.related,
            );
            let prompt = format!(
                "{system}\n\nJSON Schema:\n{schema_str}\n\nINPUT:\n{}",
                format_user_turn(input)
            );
            let stdin_payload = (spec.format_stdin)(&prompt);

            let workdir = std::env::temp_dir().join(format!(
                "bfm-worker-harness-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&workdir)
                .map_err(|e| format!("create harness temp dir: {e}"))?;

            let mut cmd = match &self.bin_override {
                Some(path) => Command::new(path),
                None => Command::new(spec.bin),
            };
            cmd.args(spec.args);
            if let Some(model) = &self.model {
                cmd.arg(spec.model_flag).arg(model);
            }
            if let Some(flag) = spec.schema_flag {
                cmd.arg(flag).arg(&schema_str);
            }
            cmd.current_dir(&workdir)
                .env("PWD", &workdir)
                .env("ACLP_CONFIG_DIR", &workdir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            for secret in STRIPPED_SECRET_ENVS {
                cmd.env_remove(secret);
            }
            for (k, v) in spec.env {
                cmd.env(k, v);
            }

            let mut child = cmd.spawn().map_err(|e| {
                let _ = std::fs::remove_dir_all(&workdir);
                format!("spawn harness {}: {e}", self.kind.as_str())
            })?;

            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(stdin_payload.as_bytes()).await;
                let _ = stdin.shutdown().await;
            }

            let output_res = tokio::time::timeout(self.timeout, child.wait_with_output()).await;
            let _ = std::fs::remove_dir_all(&workdir);

            let output = output_res
                .map_err(|_| format!("harness {} timed out", self.kind.as_str()))?
                .map_err(|e| format!("wait for harness {}: {e}", self.kind.as_str()))?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(format!(
                    "harness {} exited with {}: {}",
                    self.kind.as_str(),
                    output.status,
                    stderr.trim()
                ));
            }

            let stdout = String::from_utf8_lossy(&output.stdout);
            let answer = (spec.parse_stdout)(&stdout)?;
            parse_extraction_json(&answer)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::parse_extraction_json;

    #[test]
    fn the_first_json_object_in_an_answer_is_the_plan() {
        let plan = r#"{"memories":[{"content":"standup is at 10","category":"fact"}]}"#;
        for raw in [
            plan.to_owned(),
            format!("```json\n{plan}\n```"),
            format!("Here is the extraction:\n{plan}\nDone."),
            format!("{plan}\n{plan}"),
        ] {
            let got = parse_extraction_json(&raw).unwrap_or_else(|e| panic!("{raw}: {e}"));
            assert_eq!(got.memories.len(), 1, "{raw}");
        }
        assert!(parse_extraction_json("no plan today").is_err());
        assert!(parse_extraction_json("{'memories': []}").is_err());
    }
}

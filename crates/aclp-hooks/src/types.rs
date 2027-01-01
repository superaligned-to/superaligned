use std::collections::BTreeMap;
use std::path::PathBuf;

use aclp::events::{
    AgentFinishedParams, AgentStartedParams, ContextCompactionRequestedParams,
    InputSubmittedParams, ModelFinishedParams, RunFinishedParams, SessionEndedParams,
    SessionStartedParams, ToolFinishedParams, ToolRequestedParams, WorkspaceChangedParams,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::HookError;

pub use crate::harness::{ALL_HARNESSES, HarnessId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Support {
    Lifecycle,
    Observe,
    Mcp,
}

impl Support {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Lifecycle => "lifecycle hooks, context injected before the model runs",
            Self::Observe => "lifecycle hooks, observe only (no context injection)",
            Self::Mcp => "MCP tool, model-initiated (no lifecycle hooks)",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    #[default]
    User,
    Project,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenclawPluginConfig {
    pub url: Option<String>,
    pub aclp_url: Option<String>,
    pub token: Option<String>,
    pub aclp_token: Option<String>,
    pub cloud: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookRuntime {
    pub hook_argv: Vec<String>,
    pub mcp_argv: Vec<String>,
    pub openclaw_config: OpenclawPluginConfig,
}

impl HookRuntime {
    #[must_use]
    pub fn superaligned(bin: impl Into<String>) -> Self {
        let bin = bin.into();
        Self {
            hook_argv: vec![bin.clone(), "hook".to_owned()],
            mcp_argv: vec![bin, "mcp".to_owned()],
            openclaw_config: OpenclawPluginConfig::default(),
        }
    }

    #[must_use]
    pub fn stable(hook_bin: impl Into<String>, mcp_bin: impl Into<String>) -> Self {
        Self {
            hook_argv: vec![hook_bin.into()],
            mcp_argv: vec![mcp_bin.into(), "mcp".to_owned()],
            openclaw_config: OpenclawPluginConfig::default(),
        }
    }

    #[must_use]
    pub fn with_openclaw_config(mut self, config: OpenclawPluginConfig) -> Self {
        self.openclaw_config = config;
        self
    }

    #[must_use]
    pub fn mcp_command_and_args(&self, harness: HarnessId) -> (String, Vec<String>) {
        let mut iter = self.mcp_argv.iter();
        let command = iter
            .next()
            .cloned()
            .unwrap_or_else(|| "superaligned".to_owned());
        let mut args: Vec<String> = iter.cloned().collect();
        args.push(harness.as_str().to_owned());
        (command, args)
    }
}

impl Default for HookRuntime {
    fn default() -> Self {
        Self::superaligned("superaligned")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanOptions {
    pub scope: Scope,
    pub runtime: HookRuntime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HooksEdit {
    pub path: PathBuf,
    pub root: Option<String>,
    pub entries: BTreeMap<String, Vec<Value>>,
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEdit {
    pub path: PathBuf,
    pub content: String,
    pub executable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockEdit {
    pub path: PathBuf,
    pub comment: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonEdit {
    pub path: PathBuf,
    pub section: String,
    pub key: String,
    pub value: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TomlEdit {
    pub path: PathBuf,
    pub table: Vec<String>,
    pub command: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YamlListEdit {
    pub path: PathBuf,
    pub section: String,
    pub key: String,
    pub item: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    Hooks(HooksEdit),
    File(FileEdit),
    Block(BlockEdit),
    Json(JsonEdit),
    Toml(TomlEdit),
    YamlList(YamlListEdit),
}

impl Edit {
    #[must_use]
    pub fn path(&self) -> &std::path::Path {
        match self {
            Self::Hooks(e) => &e.path,
            Self::File(e) => &e.path,
            Self::Block(e) => &e.path,
            Self::Json(e) => &e.path,
            Self::Toml(e) => &e.path,
            Self::YamlList(e) => &e.path,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub harness: HarnessId,
    pub scope: Scope,
    pub edits: Vec<Edit>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AclpEvent {
    SessionStarted(SessionStartedParams),
    SessionEnded(SessionEndedParams),
    InputSubmitted(InputSubmittedParams),
    ToolRequested(ToolRequestedParams),
    ToolFinished(ToolFinishedParams),
    ContextCompactionRequested(ContextCompactionRequestedParams),
    ModelFinished(ModelFinishedParams),
    AgentStarted(AgentStartedParams),
    AgentFinished(AgentFinishedParams),
    RunFinished(RunFinishedParams),
    WorkspaceChanged(WorkspaceChangedParams),
}

impl AclpEvent {
    #[must_use]
    pub const fn method(&self) -> &'static str {
        match self {
            Self::SessionStarted(_) => "session.started",
            Self::SessionEnded(_) => "session.ended",
            Self::InputSubmitted(_) => "input.submitted",
            Self::ToolRequested(_) => "tool.requested",
            Self::ToolFinished(_) => "tool.finished",
            Self::ContextCompactionRequested(_) => "context.compaction.requested",
            Self::ModelFinished(_) => "model.finished",
            Self::AgentStarted(_) => "agent.started",
            Self::AgentFinished(_) => "agent.finished",
            Self::RunFinished(_) => "run.finished",
            Self::WorkspaceChanged(_) => "workspace.changed",
        }
    }

    pub fn to_value(&self) -> Result<Value, HookError> {
        let val = match self {
            Self::SessionStarted(p) => serde_json::to_value(p)?,
            Self::SessionEnded(p) => serde_json::to_value(p)?,
            Self::InputSubmitted(p) => serde_json::to_value(p)?,
            Self::ToolRequested(p) => serde_json::to_value(p)?,
            Self::ToolFinished(p) => serde_json::to_value(p)?,
            Self::ContextCompactionRequested(p) => serde_json::to_value(p)?,
            Self::ModelFinished(p) => serde_json::to_value(p)?,
            Self::AgentStarted(p) => serde_json::to_value(p)?,
            Self::AgentFinished(p) => serde_json::to_value(p)?,
            Self::RunFinished(p) => serde_json::to_value(p)?,
            Self::WorkspaceChanged(p) => serde_json::to_value(p)?,
        };
        Ok(val)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookMessage {
    pub event: AclpEvent,
    pub guarded: bool,
}

impl HookMessage {
    #[must_use]
    pub const fn new(event: AclpEvent, guarded: bool) -> Self {
        Self { event, guarded }
    }

    #[must_use]
    pub const fn method(&self) -> &'static str {
        self.event.method()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    pub context: Vec<String>,
    pub blocked: Option<String>,
    pub failed: Option<String>,
    pub notices: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookOutput {
    pub stdout: Option<String>,
    pub stderr: Option<String>,
    pub exit_code: i32,
}

impl HookOutput {
    #[must_use]
    pub const fn ok() -> Self {
        Self {
            stdout: None,
            stderr: None,
            exit_code: 0,
        }
    }

    #[must_use]
    pub fn stdout(text: impl Into<String>) -> Self {
        Self {
            stdout: Some(text.into()),
            stderr: None,
            exit_code: 0,
        }
    }

    #[must_use]
    pub fn stderr(text: impl Into<String>, exit_code: i32) -> Self {
        Self {
            stdout: None,
            stderr: Some(text.into()),
            exit_code,
        }
    }
}

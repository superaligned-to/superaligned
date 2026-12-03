use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::HookError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HarnessId {
    ClaudeCode,
    Codex,
    Opencode,
    Pi,
    Omp,
    Openclaw,
    Hermes,
    Cursor,
    GeminiCli,
    CopilotCli,
    KiroCli,
    Amp,
    ClineCli,
    DevinCli,
    QwenCode,
    Droid,
    Antigravity,
    Openhands,
    Moltis,
    Continue,
    Auggie,
    Goose,
    Windsurf,
    Crush,
    ClaudeDesktop,
    ChatgptDesktop,
    Zed,
}

pub const ALL_HARNESSES: [HarnessId; 27] = [
    HarnessId::ClaudeCode,
    HarnessId::Codex,
    HarnessId::Opencode,
    HarnessId::Pi,
    HarnessId::Omp,
    HarnessId::Openclaw,
    HarnessId::Hermes,
    HarnessId::Cursor,
    HarnessId::GeminiCli,
    HarnessId::CopilotCli,
    HarnessId::KiroCli,
    HarnessId::Amp,
    HarnessId::ClineCli,
    HarnessId::DevinCli,
    HarnessId::QwenCode,
    HarnessId::Droid,
    HarnessId::Antigravity,
    HarnessId::Openhands,
    HarnessId::Moltis,
    HarnessId::Continue,
    HarnessId::Auggie,
    HarnessId::Goose,
    HarnessId::Windsurf,
    HarnessId::Crush,
    HarnessId::ClaudeDesktop,
    HarnessId::ChatgptDesktop,
    HarnessId::Zed,
];

pub const SUPPORTED_EVENTS: [&str; 10] = [
    "session.started",
    "session.ended",
    "input.submitted",
    "tool.requested",
    "tool.finished",
    "context.compaction.requested",
    "model.finished",
    "agent.started",
    "agent.finished",
    "run.finished",
];

impl HarnessId {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
            Self::Pi => "pi",
            Self::Omp => "omp",
            Self::Openclaw => "openclaw",
            Self::Hermes => "hermes",
            Self::Cursor => "cursor",
            Self::GeminiCli => "gemini-cli",
            Self::CopilotCli => "copilot-cli",
            Self::KiroCli => "kiro-cli",
            Self::Amp => "amp",
            Self::ClineCli => "cline-cli",
            Self::DevinCli => "devin-cli",
            Self::QwenCode => "qwen-code",
            Self::Droid => "droid",
            Self::Antigravity => "antigravity",
            Self::Openhands => "openhands",
            Self::Moltis => "moltis",
            Self::Continue => "continue",
            Self::Auggie => "auggie",
            Self::Goose => "goose",
            Self::Windsurf => "windsurf",
            Self::Crush => "crush",
            Self::ClaudeDesktop => "claude-desktop",
            Self::ChatgptDesktop => "chatgpt-desktop",
            Self::Zed => "zed",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "claude-code" => Some(Self::ClaudeCode),
            "codex" => Some(Self::Codex),
            "opencode" => Some(Self::Opencode),
            "pi" => Some(Self::Pi),
            "omp" => Some(Self::Omp),
            "openclaw" => Some(Self::Openclaw),
            "hermes" => Some(Self::Hermes),
            "cursor" => Some(Self::Cursor),
            "gemini-cli" => Some(Self::GeminiCli),
            "copilot-cli" => Some(Self::CopilotCli),
            "kiro-cli" => Some(Self::KiroCli),
            "amp" => Some(Self::Amp),
            "cline-cli" => Some(Self::ClineCli),
            "devin-cli" => Some(Self::DevinCli),
            "qwen-code" => Some(Self::QwenCode),
            "droid" => Some(Self::Droid),
            "antigravity" => Some(Self::Antigravity),
            "openhands" => Some(Self::Openhands),
            "moltis" => Some(Self::Moltis),
            "continue" => Some(Self::Continue),
            "auggie" => Some(Self::Auggie),
            "goose" => Some(Self::Goose),
            "windsurf" => Some(Self::Windsurf),
            "crush" => Some(Self::Crush),
            "claude-desktop" => Some(Self::ClaudeDesktop),
            "chatgpt-desktop" => Some(Self::ChatgptDesktop),
            "zed" => Some(Self::Zed),
            _ => None,
        }
    }
}

impl fmt::Display for HarnessId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for HarnessId {
    type Err = HookError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| HookError::validation(format!("unknown harness: {s}")))
    }
}

impl Serialize for HarnessId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for HarnessId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown harness id: {raw}")))
    }
}

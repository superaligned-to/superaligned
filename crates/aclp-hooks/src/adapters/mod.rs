pub mod amp_cline;
pub mod antigravity;
pub mod command;
pub mod copilot_kiro;
pub mod hook_spec;
pub mod mcp_hosts;
pub mod moltis;
pub mod observe;
pub mod observe_extra;
pub mod openclaw_hermes;
pub mod opencode;
pub mod pi;
pub mod plugins;
pub mod render;
pub mod standard;

use serde_json::Value;

use crate::paths::HookEnv;
use crate::types::{
    ALL_HARNESSES, HarnessId, HookMessage, HookOutput, Outcome, Plan, PlanOptions, Support,
};

pub trait Adapter: Sync {
    fn id(&self) -> HarnessId;
    fn name(&self) -> &'static str;
    fn support(&self) -> Support;
    fn events(&self) -> &'static [&'static str];
    fn detect(&self, env: &HookEnv) -> bool;
    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan;
    fn map_event(&self, event: &str, payload: &Value, env: Option<&HookEnv>) -> Vec<HookMessage>;
    fn render(&self, event: &str, outcome: &Outcome, payload: Option<&Value>) -> HookOutput;

    fn timeout_ms(&self, _event: &str) -> Option<u64> {
        None
    }
}

#[must_use]
pub fn adapter_for(harness: HarnessId) -> &'static dyn Adapter {
    match harness {
        HarnessId::ClaudeCode => &standard::CLAUDE_CODE,
        HarnessId::Codex => &standard::CODEX,
        HarnessId::Opencode => &opencode::OPENCODE,
        HarnessId::Pi => &pi::PI,
        HarnessId::Omp => &pi::OMP,
        HarnessId::Openclaw => &openclaw_hermes::OPENCLAW,
        HarnessId::Hermes => &openclaw_hermes::HERMES,
        HarnessId::Cursor => &observe::CURSOR,
        HarnessId::GeminiCli => &standard::GEMINI_CLI,
        HarnessId::CopilotCli => &copilot_kiro::COPILOT_CLI,
        HarnessId::KiroCli => &copilot_kiro::KIRO_CLI,
        HarnessId::Amp => &amp_cline::AMP,
        HarnessId::ClineCli => &amp_cline::CLINE_CLI,
        HarnessId::DevinCli => &standard::DEVIN_CLI,
        HarnessId::QwenCode => &standard::QWEN_CODE,
        HarnessId::Droid => &standard::DROID,
        HarnessId::Antigravity => &antigravity::ANTIGRAVITY,
        HarnessId::Openhands => &standard::OPENHANDS,
        HarnessId::Moltis => &moltis::MOLTIS,
        HarnessId::Continue => &standard::CONTINUE,
        HarnessId::Auggie => &observe::AUGGIE,
        HarnessId::Goose => &observe_extra::GOOSE,
        HarnessId::Windsurf => &observe::WINDSURF,
        HarnessId::Crush => &observe_extra::CRUSH,
        HarnessId::ClaudeDesktop => &mcp_hosts::CLAUDE_DESKTOP,
        HarnessId::ChatgptDesktop => &mcp_hosts::CHATGPT_DESKTOP,
        HarnessId::Zed => &mcp_hosts::ZED,
    }
}

#[must_use]
pub fn all_adapters() -> [&'static dyn Adapter; 27] {
    ALL_HARNESSES.map(adapter_for)
}

#[must_use]
pub fn detect(harness: HarnessId, env: &HookEnv) -> bool {
    adapter_for(harness).detect(env)
}

#[must_use]
pub fn detect_all(env: &HookEnv) -> Vec<HarnessId> {
    ALL_HARNESSES
        .into_iter()
        .filter(|h| adapter_for(*h).detect(env))
        .collect()
}

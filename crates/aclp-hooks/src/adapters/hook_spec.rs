use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::adapters::Adapter;
use crate::adapters::command::{
    Canonical, HookInput, HookSpec, MapOptions, command_handler, extract_parent_session_id,
    extract_subagent_structured, extract_workspace_structured, grouped, merge_structured_content,
    spec_timeout_ms, to_messages,
};
use crate::paths::HookEnv;
use crate::transcript::UsageRecord;
use crate::types::{
    AclpEvent, Edit, HarnessId, HookMessage, HookOutput, HooksEdit, Outcome, Plan, PlanOptions,
    Support,
};

pub struct HookAdapter {
    pub id: HarnessId,
    pub name: &'static str,
    pub support: Support,
    pub events: &'static [&'static str],
    pub home: fn(&HookEnv) -> PathBuf,
    pub path: fn(&HookEnv, &PlanOptions) -> PathBuf,
    pub root: fn(&HookEnv, &Path) -> Option<String>,
    pub hooks: &'static [HookSpec],
    pub alias: fn(&str) -> Option<Canonical>,
    pub handler: Option<fn(&str, u64) -> Value>,
    pub extra: fn() -> Map<String, Value>,
    pub normalize: fn(&Value) -> HookInput,
    pub usage: Option<fn(&Path) -> Vec<UsageRecord>>,
    pub render_fn: fn(&str, &Outcome, Option<&Value>) -> HookOutput,
    pub notes: &'static [&'static str],
}

pub fn default_root(_env: &HookEnv, _path: &Path) -> Option<String> {
    Some("hooks".to_owned())
}

pub fn no_extra() -> Map<String, Value> {
    Map::new()
}

impl Adapter for HookAdapter {
    fn id(&self) -> HarnessId {
        self.id
    }

    fn name(&self) -> &'static str {
        self.name
    }

    fn support(&self) -> Support {
        self.support
    }

    fn events(&self) -> &'static [&'static str] {
        self.events
    }

    fn detect(&self, env: &HookEnv) -> bool {
        (self.home)(env).exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let path = (self.path)(env, opts);
        let root = (self.root)(env, &path);
        let handler = self.handler.unwrap_or(command_handler);
        let entries = grouped(&opts.runtime, self.id, self.hooks, env.platform, handler);
        Plan {
            harness: self.id,
            scope: opts.scope,
            edits: vec![Edit::Hooks(HooksEdit {
                path,
                root,
                entries,
                extra: (self.extra)(),
            })],
            notes: self.notes.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    fn map_event(&self, event: &str, payload: &Value, env: Option<&HookEnv>) -> Vec<HookMessage> {
        let Some(mut canonical) = (self.alias)(event) else {
            return Vec::new();
        };
        let mut input = (self.normalize)(payload);
        if canonical == Canonical::PostToolUse && input.error.is_some() {
            canonical = Canonical::PostToolUseFailure;
        }
        input.structured_content = merge_structured_content(
            input.structured_content,
            extract_workspace_structured(payload, env),
        );
        if !matches!(
            canonical,
            Canonical::SubagentStart | Canonical::SubagentStop
        ) {
            if input.parent_session_id.is_none() {
                input.parent_session_id = extract_parent_session_id(payload);
            }
            input.structured_content = merge_structured_content(
                input.structured_content,
                extract_subagent_structured(payload, env),
            );
        }
        let mut msgs = to_messages(
            canonical,
            input,
            MapOptions {
                guarded: self.support == Support::Lifecycle,
                usage: self.usage,
            },
        );
        if self.support == Support::Lifecycle
            && matches!(
                canonical,
                Canonical::SessionStart | Canonical::PostToolUse | Canonical::PostToolUseFailure
            )
        {
            for msg in &mut msgs {
                if !matches!(msg.event, AclpEvent::WorkspaceChanged(_)) {
                    msg.guarded = true;
                }
            }
        }
        msgs
    }

    fn render(&self, event: &str, outcome: &Outcome, payload: Option<&Value>) -> HookOutput {
        (self.render_fn)(event, outcome, payload)
    }

    fn timeout_ms(&self, event: &str) -> Option<u64> {
        let unit_ms = match self.id {
            HarnessId::Auggie => 1,
            _ => 1_000,
        };
        spec_timeout_ms(self.hooks, event, unit_ms)
    }
}

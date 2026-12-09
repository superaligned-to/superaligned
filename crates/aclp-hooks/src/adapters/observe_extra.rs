use serde_json::{Value, json};

use crate::adapters::Adapter;
use crate::adapters::command::{
    Canonical, HookSpec, MapOptions, claude_input, extract_workspace_structured, grouped,
    hook_line, merge_structured_content, non_empty_str, quote_arg, spec_timeout_ms, to_messages,
};
use crate::edits::MANAGED;
use crate::paths::HookEnv;
use crate::run::VERSION;
use crate::types::{
    BlockEdit, Edit, FileEdit, HarnessId, HookMessage, HookOutput, Outcome, Plan, PlanOptions,
    Scope, Support,
};

const GOOSE_HOOKS: &[HookSpec] = &[
    HookSpec::plain("SessionStart", 5),
    HookSpec::plain("UserPromptSubmit", 5),
    HookSpec::plain("PreToolUse", 5),
    HookSpec::plain("PostToolUse", 5),
    HookSpec::plain("PostToolUseFailure", 5),
    HookSpec::plain("Stop", 10),
    HookSpec::plain("SessionEnd", 5),
];

const GOOSE_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "Stop",
    "SessionEnd",
];

const CRUSH_HOOKS: &[HookSpec] = &[
    HookSpec::plain("SessionStart", 5),
    HookSpec::plain("PreToolUse", 5),
    HookSpec::plain("PostToolUse", 5),
    HookSpec::plain("PostToolUseFailure", 5),
    HookSpec::plain("TurnEnd", 10),
    HookSpec::plain("SessionEnd", 2),
];

const CRUSH_EVENTS: &[&str] = &[
    "SessionStart",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "TurnEnd",
    "SessionEnd",
];

pub struct GooseAdapter;

pub static GOOSE: GooseAdapter = GooseAdapter;

fn goose_handler(command: &str, _timeout: u64) -> Value {
    json!({ "type": "command", "command": command })
}

impl Adapter for GooseAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Goose
    }

    fn name(&self) -> &'static str {
        "Goose"
    }

    fn support(&self) -> Support {
        Support::Observe
    }

    fn events(&self) -> &'static [&'static str] {
        GOOSE_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        env.home.join(".config").join("goose").exists()
            || env.xdg_config_dir().join("goose").exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let base = match opts.scope {
            Scope::Project => &env.cwd,
            Scope::User => &env.home,
        };
        let dir = base.join(".agents").join("plugins").join("aclp");
        let plugin_json = serde_json::to_string_pretty(&json!({
            "name": "aclp",
            "version": VERSION,
            "description": format!("Reports goose events to ACLP servers. {MANAGED}."),
        }))
        .unwrap_or_default();
        let hooks_map = grouped(
            &opts.runtime,
            HarnessId::Goose,
            GOOSE_HOOKS,
            env.platform,
            goose_handler,
        );
        let hooks_json =
            serde_json::to_string_pretty(&json!({ "hooks": hooks_map })).unwrap_or_default();
        Plan {
            harness: HarnessId::Goose,
            scope: opts.scope,
            edits: vec![
                Edit::File(FileEdit {
                    path: dir.join("plugin.json"),
                    content: format!("{plugin_json}\n"),
                    executable: false,
                }),
                Edit::File(FileEdit {
                    path: dir.join("hooks").join("hooks.json"),
                    content: format!("{hooks_json}\n"),
                    executable: false,
                }),
            ],
            notes: vec![
                "Goose hooks can block or observe but cannot add context, so servers observe goose prompts and tools.".to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, env: Option<&HookEnv>) -> Vec<HookMessage> {
        let Some(canonical) = GOOSE_EVENTS
            .contains(&event)
            .then(|| Canonical::parse(event))
            .flatten()
        else {
            return Vec::new();
        };
        let mut input = claude_input(payload);
        if input.session_id.is_none()
            && let Some(obj) = payload.as_object()
        {
            input.session_id = non_empty_str(obj.get("sessionId"));
        }
        input.structured_content = merge_structured_content(
            input.structured_content,
            extract_workspace_structured(payload, env),
        );
        to_messages(
            canonical,
            input,
            MapOptions {
                guarded: false,
                usage: None,
            },
        )
    }

    fn render(&self, _event: &str, _outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
        HookOutput::ok()
    }

    fn timeout_ms(&self, event: &str) -> Option<u64> {
        spec_timeout_ms(GOOSE_HOOKS, event, 1_000)
    }
}

pub struct CrushAdapter;

pub static CRUSH: CrushAdapter = CrushAdapter;

impl Adapter for CrushAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Crush
    }

    fn name(&self) -> &'static str {
        "Crush"
    }

    fn support(&self) -> Support {
        Support::Observe
    }

    fn events(&self) -> &'static [&'static str] {
        CRUSH_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        env.xdg_config_dir().join("crush").exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let path = match opts.scope {
            Scope::Project => env.cwd.join(".crushrc"),
            Scope::User => env.xdg_config_dir().join("crush").join("crushrc"),
        };
        let lines: Vec<String> = CRUSH_HOOKS
            .iter()
            .map(|h| {
                let cmd = hook_line(&opts.runtime, HarnessId::Crush, h.event, env.platform);
                format!(
                    "hook add {} --name aclp --command {} --timeout {}",
                    h.event,
                    quote_arg(&cmd, env.platform, true),
                    h.timeout
                )
            })
            .collect();
        Plan {
            harness: HarnessId::Crush,
            scope: opts.scope,
            edits: vec![Edit::Block(BlockEdit {
                path,
                comment: "#".to_owned(),
                content: lines.join("\n"),
            })],
            notes: vec![
                "Crush's TurnStart hook carries no prompt text, so servers do not receive Crush prompts; tools, turn ends and sessions are reported.".to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, env: Option<&HookEnv>) -> Vec<HookMessage> {
        let canonical = match event {
            "SessionStart" => Canonical::SessionStart,
            "PreToolUse" => Canonical::PreToolUse,
            "PostToolUse" => Canonical::PostToolUse,
            "PostToolUseFailure" => Canonical::PostToolUseFailure,
            "TurnEnd" => Canonical::Stop,
            "SessionEnd" => Canonical::SessionEnd,
            _ => return Vec::new(),
        };
        let mut input = claude_input(payload);
        input.structured_content = merge_structured_content(
            input.structured_content,
            extract_workspace_structured(payload, env),
        );
        to_messages(
            canonical,
            input,
            MapOptions {
                guarded: false,
                usage: None,
            },
        )
    }

    fn render(&self, _event: &str, _outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
        HookOutput::ok()
    }

    fn timeout_ms(&self, event: &str) -> Option<u64> {
        spec_timeout_ms(CRUSH_HOOKS, event, 1_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Platform;
    use crate::types::{HookRuntime, Scope};

    #[test]
    fn crush_uses_windows_quoting_on_windows_and_unix_quoting_on_unix() {
        let runtime =
            HookRuntime::superaligned("C:\\Program Files\\Superaligned\\superaligned.exe");
        let opts = PlanOptions {
            scope: Scope::User,
            runtime,
        };
        let win_env =
            HookEnv::with_paths("C:\\Users\\dev", "C:\\work").with_platform(Platform::Windows);
        let win_plan = CRUSH.plan(&win_env, &opts);
        let Edit::Block(win_block) = &win_plan.edits[0] else {
            panic!("expected block edit");
        };
        assert!(
            win_block.content.contains("--command \""),
            "{}",
            win_block.content
        );
        assert!(
            !win_block.content.contains("--command '"),
            "{}",
            win_block.content
        );

        let linux_env = HookEnv::with_paths("/home/dev", "/work").with_platform(Platform::Linux);
        let linux_plan = CRUSH.plan(&linux_env, &opts);
        let Edit::Block(linux_block) = &linux_plan.edits[0] else {
            panic!("expected block edit");
        };
        assert!(
            linux_block.content.contains("--command '"),
            "{}",
            linux_block.content
        );
    }
}

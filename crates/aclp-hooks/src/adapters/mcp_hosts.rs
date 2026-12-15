use std::path::PathBuf;

use serde_json::{Map, Value};

use crate::adapters::Adapter;
use crate::adapters::command::{
    Canonical, MapOptions, claude_input, extract_workspace_structured, merge_structured_content,
    to_messages,
};
use crate::paths::{HookEnv, Platform};
use crate::types::{
    Edit, HarnessId, HookMessage, HookOutput, JsonEdit, Outcome, Plan, PlanOptions, Scope, Support,
    TomlEdit,
};

pub const MCP_EVENTS: &[&str] = &["initialize", "context", "shutdown"];

const MCP_COMMON_NOTE: &str = "There are no lifecycle hooks here: the model decides when to call the aclp_context tool, which asks your servers for context with an input.submitted request.";

fn mcp_server_map(opts: &PlanOptions, harness: HarnessId) -> Map<String, Value> {
    let (command, args) = opts.runtime.mcp_command_and_args(harness);
    let mut map = Map::new();
    map.insert("command".to_owned(), Value::String(command));
    map.insert(
        "args".to_owned(),
        Value::Array(args.into_iter().map(Value::String).collect()),
    );
    map
}

fn map_mcp(event: &str, payload: &Value, env: Option<&HookEnv>) -> Vec<HookMessage> {
    let canonical = match event {
        "initialize" => Canonical::SessionStart,
        "context" => Canonical::UserPromptSubmit,
        "shutdown" => Canonical::SessionEnd,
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
            guarded: true,
            usage: None,
        },
    )
}

pub struct ClaudeDesktopAdapter;

pub static CLAUDE_DESKTOP: ClaudeDesktopAdapter = ClaudeDesktopAdapter;

fn claude_desktop_dir(env: &HookEnv) -> PathBuf {
    match env.platform {
        Platform::MacOs => env
            .home
            .join("Library")
            .join("Application Support")
            .join("Claude"),
        Platform::Windows => env.appdata_dir().join("Claude"),
        Platform::Linux | Platform::Other => env.xdg_config_dir().join("Claude"),
    }
}

impl Adapter for ClaudeDesktopAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::ClaudeDesktop
    }

    fn name(&self) -> &'static str {
        "Claude Desktop"
    }

    fn support(&self) -> Support {
        Support::Mcp
    }

    fn events(&self) -> &'static [&'static str] {
        MCP_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        claude_desktop_dir(env).exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        Plan {
            harness: HarnessId::ClaudeDesktop,
            scope: opts.scope,
            edits: vec![Edit::Json(JsonEdit {
                path: claude_desktop_dir(env).join("claude_desktop_config.json"),
                section: "mcpServers".to_owned(),
                key: "aclp".to_owned(),
                value: mcp_server_map(opts, HarnessId::ClaudeDesktop),
            })],
            notes: vec![
                MCP_COMMON_NOTE.to_owned(),
                "Quit and reopen Claude Desktop to load the aclp MCP server.".to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, env: Option<&HookEnv>) -> Vec<HookMessage> {
        map_mcp(event, payload, env)
    }

    fn render(&self, _event: &str, _outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
        HookOutput::ok()
    }
}

pub struct ChatgptDesktopAdapter;

pub static CHATGPT_DESKTOP: ChatgptDesktopAdapter = ChatgptDesktopAdapter;

fn chatgpt_desktop_dir(env: &HookEnv) -> PathBuf {
    match env.platform {
        Platform::Windows => env.appdata_dir().join("com.openai.chat"),
        _ => env
            .home
            .join("Library")
            .join("Application Support")
            .join("com.openai.chat"),
    }
}

impl Adapter for ChatgptDesktopAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::ChatgptDesktop
    }

    fn name(&self) -> &'static str {
        "ChatGPT Desktop"
    }

    fn support(&self) -> Support {
        Support::Mcp
    }

    fn events(&self) -> &'static [&'static str] {
        MCP_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        chatgpt_desktop_dir(env).exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let codex_home = env.env_path("CODEX_HOME", env.home.join(".codex"));
        let (command, args) = opts.runtime.mcp_command_and_args(HarnessId::ChatgptDesktop);
        Plan {
            harness: HarnessId::ChatgptDesktop,
            scope: opts.scope,
            edits: vec![Edit::Toml(TomlEdit {
                path: codex_home.join("config.toml"),
                table: vec!["mcp_servers".to_owned(), "aclp".to_owned()],
                command,
                args,
            })],
            notes: vec![
                MCP_COMMON_NOTE.to_owned(),
                "The ChatGPT desktop app runs local STDIO MCP servers from ~/.codex/config.toml, which Codex shares.".to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, env: Option<&HookEnv>) -> Vec<HookMessage> {
        map_mcp(event, payload, env)
    }

    fn render(&self, _event: &str, _outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
        HookOutput::ok()
    }
}

pub struct ZedAdapter;

pub static ZED: ZedAdapter = ZedAdapter;

fn zed_config_dir(env: &HookEnv) -> PathBuf {
    match env.platform {
        Platform::Windows => env.appdata_dir().join("Zed"),
        _ => env.xdg_config_dir().join("zed"),
    }
}

impl Adapter for ZedAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Zed
    }

    fn name(&self) -> &'static str {
        "Zed"
    }

    fn support(&self) -> Support {
        Support::Mcp
    }

    fn events(&self) -> &'static [&'static str] {
        MCP_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        zed_config_dir(env).exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let path = match opts.scope {
            Scope::Project => env.cwd.join(".zed").join("settings.json"),
            Scope::User => zed_config_dir(env).join("settings.json"),
        };
        Plan {
            harness: HarnessId::Zed,
            scope: opts.scope,
            edits: vec![Edit::Json(JsonEdit {
                path,
                section: "context_servers".to_owned(),
                key: "aclp".to_owned(),
                value: mcp_server_map(opts, HarnessId::Zed),
            })],
            notes: vec![
                MCP_COMMON_NOTE.to_owned(),
                "Zed's agent has no lifecycle hooks. External agents in Zed (Claude Code, Codex) use their own hooks.".to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, env: Option<&HookEnv>) -> Vec<HookMessage> {
        map_mcp(event, payload, env)
    }

    fn render(&self, _event: &str, _outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
        HookOutput::ok()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::types::HookRuntime;

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "aclp-mcp-hosts-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap_or_else(|e| panic!("{e}"));
        root
    }

    #[test]
    fn zed_uses_appdata_on_windows_and_xdg_on_unix() {
        let root = temp_root("zed");
        let home = root.join("home");
        let cwd = root.join("cwd");
        let appdata = root.join("appdata");
        let xdg = root.join("xdg");
        for dir in [&home, &cwd, &appdata, &xdg] {
            fs::create_dir_all(dir).unwrap_or_else(|e| panic!("{e}"));
        }

        let user_opts = PlanOptions {
            scope: Scope::User,
            runtime: HookRuntime::superaligned("/bin/superaligned"),
        };
        let project_opts = PlanOptions {
            scope: Scope::Project,
            runtime: HookRuntime::superaligned("/bin/superaligned"),
        };

        let win_env = HookEnv::with_paths(&home, &cwd)
            .with_platform(Platform::Windows)
            .with_var("AppData", appdata.to_string_lossy().into_owned())
            .with_var("XDG_CONFIG_HOME", xdg.to_string_lossy().into_owned());
        let win_plan = ZED.plan(&win_env, &user_opts);
        assert_eq!(
            win_plan.edits[0].path(),
            appdata.join("Zed").join("settings.json")
        );
        assert_eq!(
            ZED.plan(&win_env, &project_opts).edits[0].path(),
            cwd.join(".zed").join("settings.json")
        );

        let win_fallback = HookEnv::with_paths(&home, &cwd).with_platform(Platform::Windows);
        assert_eq!(
            ZED.plan(&win_fallback, &user_opts).edits[0].path(),
            home.join("AppData")
                .join("Roaming")
                .join("Zed")
                .join("settings.json")
        );

        let unix_env = HookEnv::with_paths(&home, &cwd)
            .with_platform(Platform::Linux)
            .with_var("APPDATA", appdata.to_string_lossy().into_owned())
            .with_var("XDG_CONFIG_HOME", xdg.to_string_lossy().into_owned());
        assert_eq!(
            ZED.plan(&unix_env, &user_opts).edits[0].path(),
            xdg.join("zed").join("settings.json")
        );

        fs::create_dir_all(xdg.join("zed")).unwrap_or_else(|e| panic!("{e}"));
        assert!(ZED.detect(&unix_env));
        assert!(!ZED.detect(&win_env));

        fs::create_dir_all(appdata.join("Zed")).unwrap_or_else(|e| panic!("{e}"));
        assert!(ZED.detect(&win_env));

        let _ = fs::remove_dir_all(&root);
    }
}

use memory_core::js_json::JsonValue;
use sha2::{Digest, Sha256};

use super::plan::{obj, path_join, s};
use super::templates;

pub const SERVER_ID: &str = "memory";
pub const EVENTS: [&str; 3] = ["message.received", "tool.completed", "session.ended"];
pub const INPUT_FIELDS: [&str; 4] = [
    "current_task",
    "message_text",
    "tool_name",
    "tool_arguments",
];
pub const ACLP_HARNESSES: [&str; 3] = ["claude-code", "codex", "opencode"];

#[derive(Clone, Copy, Debug)]
pub struct HookSpec {
    pub event: &'static str,
    pub matcher: &'static str,
    pub timeout_ms: u64,
}

pub const CLAUDE_HOOKS: [HookSpec; 2] = [
    HookSpec {
        event: "UserPromptSubmit",
        matcher: "*",
        timeout_ms: 10000,
    },
    HookSpec {
        event: "PostToolUse",
        matcher: "Write|Edit|MultiEdit",
        timeout_ms: 5000,
    },
];

pub const CODEX_HOOKS: [HookSpec; 2] = [
    HookSpec {
        event: "UserPromptSubmit",
        matcher: "*",
        timeout_ms: 10000,
    },
    HookSpec {
        event: "PostToolUse",
        matcher: "Bash",
        timeout_ms: 5000,
    },
];

pub fn hook_specs(harness: &str) -> &'static [HookSpec] {
    if harness == "codex" {
        &CODEX_HOOKS
    } else {
        &CLAUDE_HOOKS
    }
}

pub fn registry_path(home: &str) -> String {
    path_join(&[home, ".config", "aclp", "servers.json"])
}

pub fn hook_adapter_path(home: &str) -> String {
    path_join(&[home, ".config", "aclp", "bin", "aclp-hook.mjs"])
}

pub fn opencode_adapter_path(home: &str) -> String {
    path_join(&[home, ".config", "aclp", "bin", "aclp-opencode.js"])
}

pub fn opencode_plugin_path(home: &str) -> String {
    path_join(&[home, ".config", "opencode", "plugins", "aclp.js"])
}

pub fn hook_config_path(harness: &str, home: &str) -> String {
    if harness == "codex" {
        path_join(&[home, ".codex", "hooks.json"])
    } else {
        path_join(&[home, ".claude", "settings.json"])
    }
}

pub fn legacy_plugin_path(harness: &str, home: &str) -> String {
    path_join(&[home, ".config", harness, "plugins", "nevermem.ts"])
}

pub fn entry_id(settings_file: Option<&str>) -> String {
    match settings_file {
        None => SERVER_ID.to_owned(),
        Some(f) => {
            let hex: String = Sha256::digest(f.as_bytes())
                .iter()
                .take(4)
                .map(|b| format!("{b:02x}"))
                .collect();
            format!("{SERVER_ID}-{hex}")
        }
    }
}

fn strs(items: &[&str]) -> JsonValue {
    JsonValue::Array(items.iter().map(|i| s(i)).collect())
}

fn int(n: i64) -> JsonValue {
    JsonValue::from(n)
}

pub fn adapter_args(spec: &HookSpec, harness: &str, adapter: &str, registry: &str) -> Vec<String> {
    vec![
        adapter.to_owned(),
        "--harness".to_owned(),
        harness.to_owned(),
        "--config".to_owned(),
        registry.to_owned(),
        "--timeout-ms".to_owned(),
        spec.timeout_ms.to_string(),
    ]
}

pub fn shell_quote(arg: &str, always: bool) -> String {
    let plain = !always
        && !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_./:=@%+-".contains(c));
    if plain {
        return arg.to_owned();
    }
    format!("'{}'", arg.replace('\'', "'\"'\"'"))
}

fn handler(spec: &HookSpec, harness: &str, adapter: &str, registry: &str) -> JsonValue {
    let args = adapter_args(spec, harness, adapter, registry);
    let mut h = vec![("type", s("command"))];
    if harness == "codex" {
        let quoted: Vec<String> = args
            .iter()
            .map(|a| {
                if a.starts_with('/') {
                    shell_quote(a, true)
                } else {
                    a.clone()
                }
            })
            .collect();
        h.push(("command", s(&format!("node {}", quoted.join(" ")))));
    } else {
        h.push(("command", s("node")));
        h.push((
            "args",
            JsonValue::Array(args.iter().map(|a| s(a)).collect()),
        ));
    }
    h.push(("timeout", JsonValue::from(spec.timeout_ms.div_ceil(1000))));
    obj(h)
}

pub fn hooks(harness: &str, home: &str) -> JsonValue {
    let adapter = hook_adapter_path(home);
    let registry = registry_path(home);
    let mut events: Vec<(String, JsonValue)> = Vec::new();
    for spec in hook_specs(harness) {
        let group = obj(vec![
            ("matcher", s(spec.matcher)),
            (
                "hooks",
                JsonValue::Array(vec![handler(spec, harness, &adapter, &registry)]),
            ),
        ]);
        match events.iter_mut().find(|(e, _)| e == spec.event) {
            Some((_, JsonValue::Array(groups))) => groups.push(group),
            _ => events.push((spec.event.to_owned(), JsonValue::Array(vec![group]))),
        }
    }
    JsonValue::Object(events)
}

pub fn registry_entry(
    harness: &str,
    bin: &str,
    namespace: &str,
    settings_file: Option<&str>,
) -> JsonValue {
    let scopes = JsonValue::Array(vec![obj(vec![
        ("kind", s("project")),
        ("id", s(namespace)),
    ])]);
    let manifest = obj(vec![
        ("manifest_version", s("0.1")),
        (
            "server",
            obj(vec![("id", s(SERVER_ID)), ("name", s("Memory"))]),
        ),
        (
            "transport",
            obj(vec![
                ("type", s("stdio")),
                ("command", s(bin)),
                ("args", strs(&["aclp", "serve"])),
            ]),
        ),
        (
            "requires",
            obj(vec![
                ("boundaries", strs(&["model.before_request"])),
                ("profiles", JsonValue::Array(Vec::new())),
            ]),
        ),
        (
            "requests",
            obj(vec![
                ("profiles", strs(&["events-v1", "changes-v1"])),
                ("events", strs(&EVENTS)),
                ("input_fields", strs(&INPUT_FIELDS)),
                ("scopes", scopes.clone()),
            ]),
        ),
    ]);
    let mut e = vec![("id", s(&entry_id(settings_file))), ("manifest", manifest)];
    if let Some(f) = settings_file {
        e.push(("env", obj(vec![("MEMORY_HARNESS_CONFIG", s(f))])));
    }
    e.extend([
        (
            "grants",
            obj(vec![
                ("events", strs(&EVENTS)),
                ("input_fields", strs(&INPUT_FIELDS)),
                ("scopes", scopes),
            ]),
        ),
        ("harnesses", strs(&[harness])),
        ("order", int(1)),
        ("required", JsonValue::Bool(false)),
        ("timeout_ms", int(4000)),
        (
            "budget",
            obj(vec![
                ("max_items", int(8)),
                ("max_bytes", int(8192)),
                ("max_tokens", int(2000)),
            ]),
        ),
    ]);
    obj(vec![
        ("version", int(1)),
        ("servers", JsonValue::Array(vec![obj(e)])),
    ])
}

pub fn opencode_plugin(home: &str, version: &str) -> String {
    templates::OPENCODE_PLUGIN
        .replace(
            "@@GENERATED@@",
            &templates::GENERATED.replace("@@VERSION@@", version),
        )
        .replace(
            "@@ADAPTER@@",
            &JsonValue::String(opencode_adapter_path(home)).to_json_string(),
        )
        .replace(
            "@@REGISTRY@@",
            &JsonValue::String(registry_path(home)).to_json_string(),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quote_leaves_plain_words_bare_unless_asked() {
        assert_eq!(
            shell_quote("plugins.slots.memory", false),
            "plugins.slots.memory"
        );
        assert_eq!(shell_quote("/h/x.mjs", true), "'/h/x.mjs'");
        assert_eq!(shell_quote("\"memory\"", false), "'\"memory\"'");
        assert_eq!(shell_quote("it's", false), r#"'it'"'"'s'"#);
        assert_eq!(shell_quote("", false), "''");
    }

    #[test]
    fn entries_are_keyed_by_settings_file() {
        assert_eq!(entry_id(None), "memory");
        let id = entry_id(Some("/home/u/codex.json"));
        assert!(id.starts_with("memory-") && id.len() == 15, "{id}");
        assert_ne!(id, entry_id(Some("/home/u/other.json")));
    }

    #[test]
    fn codex_handlers_are_one_shell_string_and_claude_handlers_an_argv() {
        let c = hooks("codex", "/h o");
        let cmd = c
            .get("PostToolUse")
            .and_then(|g| g.as_array())
            .and_then(|g| g.first())
            .and_then(|g| g.get("hooks"))
            .and_then(|h| h.as_array())
            .and_then(|h| h.first())
            .and_then(|h| h.get("command"))
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_owned();
        assert_eq!(
            cmd,
            "node '/h o/.config/aclp/bin/aclp-hook.mjs' --harness codex --config '/h o/.config/aclp/servers.json' --timeout-ms 5000"
        );
        let cc = hooks("claude-code", "/h");
        let handler = cc
            .get("PostToolUse")
            .and_then(|g| g.as_array())
            .and_then(|g| g.first())
            .and_then(|g| g.get("hooks"))
            .and_then(|h| h.as_array())
            .and_then(|h| h.first())
            .cloned()
            .unwrap_or(JsonValue::Null);
        assert_eq!(handler.get("command"), Some(&s("node")));
        assert!(handler.get("args").and_then(JsonValue::as_array).is_some());
        assert_eq!(handler.get("timeout"), Some(&JsonValue::from(5_i64)));
    }
}

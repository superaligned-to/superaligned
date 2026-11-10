//! Cleanup and detection of the native hooks earlier releases wrote.
use memory_service::env_compat::Env;
use serde_json::Value;

use super::plan::{
    InstallError, InstallOpts, InstallTarget, Merge, path_dirname, path_join, shell_quote,
};

pub const IDS: [&str; 11] = [
    "claude-code",
    "codex",
    "opencode",
    "omp",
    "cursor",
    "gemini-cli",
    "copilot-cli",
    "kiro-cli",
    "amp",
    "cline-cli",
    "devin-cli",
];

pub const LOADERS: [&str; 4] = ["omp", "amp", "cline-cli", "opencode"];

const MANAGED_HEADER: &str = "// Managed by memory.\n";

// Shell hosts grant 10 seconds; reserve only the process handoff margin.
const SHELL_HOOK_TIMEOUT_MS: u64 = 9_850;

fn value<'a>(env: &'a Env, name: &str) -> Option<&'a str> {
    env.get(name).map(String::as_str).filter(|v| !v.is_empty())
}

fn absolute_override(home: &str, raw: &str) -> String {
    if raw.starts_with('/') {
        path_join(&[raw])
    } else {
        path_join(&[home, raw])
    }
}

pub fn config_path(harness: &str, home: &str, env: &Env) -> Result<String, InstallError> {
    let xdg = value(env, "XDG_CONFIG_HOME")
        .map(|p| absolute_override(home, p))
        .unwrap_or_else(|| path_join(&[home, ".config"]));
    Ok(match harness {
        "omp" => {
            let profile = env
                .get("OMP_PROFILE")
                .or_else(|| env.get("PI_PROFILE"))
                .map(|p| p.trim())
                .filter(|p| !p.is_empty() && *p != "default");
            if let Some(p) = profile {
                let reserved = p.split('.').next().unwrap_or_default().to_ascii_uppercase();
                if p.len() > 64
                    || !p.as_bytes()[0].is_ascii_lowercase() && !p.as_bytes()[0].is_ascii_digit()
                    || !p.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)
                    })
                    || p.ends_with('.')
                    || matches!(reserved.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                    || reserved.len() == 4
                        && (reserved.starts_with("COM") || reserved.starts_with("LPT"))
                        && reserved.as_bytes()[3].is_ascii_digit()
                {
                    return Err(InstallError("invalid OMP_PROFILE/PI_PROFILE".into()));
                }
            }
            let root = path_join(&[home, value(env, "PI_CONFIG_DIR").unwrap_or(".omp")]);
            let derived = profile.map(|p| path_join(&[&root, "profiles", p, "agent"]));
            let override_dir = value(env, "PI_CODING_AGENT_DIR").filter(|raw| {
                // OMP clears a profile-derived override when explicitly selecting default.
                let legacy = value(env, "PI_PROFILE").filter(|p| *p != "default");
                !legacy.is_some_and(|p| *raw == path_join(&[&root, "profiles", p, "agent"]))
            });
            let agent = match (derived, override_dir) {
                (Some(dir), _) => dir,
                (None, Some(dir)) if dir.starts_with('/') => path_join(&[dir]),
                (None, Some(dir)) => {
                    let cwd = std::env::current_dir()
                        .map_err(|e| InstallError(format!("resolving PI_CODING_AGENT_DIR: {e}")))?;
                    path_join(&[&cwd.to_string_lossy(), dir])
                }
                _ => path_join(&[&root, "agent"]),
            };
            path_join(&[&agent, "extensions", "memory.ts"])
        }
        "claude-code" => path_join(&[home, ".claude", "settings.json"]),
        "codex" => path_join(&[home, ".codex", "hooks.json"]),
        "opencode" => path_join(&[&xdg, "opencode", "plugins", "memory.js"]),
        "amp" => path_join(&[&xdg, "amp", "plugins", "memory.ts"]),
        "cline-cli" => path_join(&[home, ".cline", "plugins", "memory.ts"]),
        "cursor" => path_join(&[home, ".cursor", "hooks.json"]),
        "gemini-cli" => path_join(&[home, ".gemini", "settings.json"]),
        "copilot-cli" => {
            let root = value(env, "COPILOT_HOME")
                .map(|p| absolute_override(home, p))
                .unwrap_or_else(|| path_join(&[home, ".copilot"]));
            path_join(&[&root, "hooks", "memory.json"])
        }
        "kiro-cli" => path_join(&[home, ".kiro", "hooks", "memory.json"]),
        "devin-cli" => path_join(&[&xdg, "devin", "config.json"]),
        _ => return Err(InstallError(format!("unknown native harness: {harness}"))),
    })
}

fn hook_args(opts: &InstallOpts, event: &str) -> Vec<String> {
    let mut args = vec![
        "hook".into(),
        opts.harness.clone(),
        event.into(),
        "--timeout-ms".into(),
        SHELL_HOOK_TIMEOUT_MS.to_string(),
    ];
    if let Some(path) = &opts.settings_file {
        args.extend(["--settings-file".into(), path.clone()]);
    }
    args
}

fn command(opts: &InstallOpts, event: &str) -> String {
    let mut result = shell_quote(&opts.bin, true);
    // Canonical ID/event tokens contain only ASCII letters and hyphens.
    result.push_str(&format!(
        " hook {} {event} --timeout-ms {SHELL_HOOK_TIMEOUT_MS}",
        opts.harness
    ));
    if let Some(path) = &opts.settings_file {
        result.push_str(" --settings-file ");
        result.push_str(&shell_quote(path, true));
    }
    result.push_str(&format!(" # memory-native:{}", opts.harness));
    result
}

fn quoted_literal(input: &str) -> Option<(String, &str)> {
    if !input.starts_with('\'') {
        return None;
    }
    let mut value = String::new();
    let mut offset = 1;
    while offset < input.len() {
        let remaining = &input[offset..];
        if remaining.starts_with("'\"'\"'") {
            value.push('\'');
            offset += 5;
        } else if let Some(remaining) = remaining.strip_prefix('\'') {
            return Some((value, remaining));
        } else {
            let ch = remaining.chars().next()?;
            value.push(ch);
            offset += ch.len_utf8();
        }
    }
    None
}

fn shell_events(harness: &str) -> &'static [&'static str] {
    match harness {
        "cursor" => &[
            "sessionStart",
            "beforeSubmitPrompt",
            "postToolUse",
            "postToolUseFailure",
            "sessionEnd",
        ],
        "gemini-cli" => &["BeforeAgent", "AfterTool", "SessionEnd"],
        "kiro-cli" => &["UserPromptSubmit", "SessionEnd"],
        "devin-cli" | "claude-code" => &["UserPromptSubmit", "PostToolUse", "SessionEnd"],
        "codex" => &["UserPromptSubmit", "PostToolUse"],
        _ => &[],
    }
}

/// Returns whether a native shell hook is an exact managed registration and,
/// if so, its explicit settings path.
pub(crate) fn managed_command_settings_file(
    raw_command: &str,
    expected_harness: &str,
) -> Option<Option<String>> {
    if !IDS.contains(&expected_harness) {
        return None;
    }
    let suffix = format!(" # memory-native:{expected_harness}");
    let body = raw_command.strip_suffix(&suffix)?;
    let (bin, rest) = quoted_literal(body)?;
    if shell_quote(&bin, true) != body.strip_suffix(rest)? {
        return None;
    }
    let prefix = format!(" hook {expected_harness} ");
    let rest = rest.strip_prefix(&prefix)?;
    let (event, rest) = rest.split_once(' ')?;
    if !shell_events(expected_harness).contains(&event) {
        return None;
    }
    let fixed = format!("--timeout-ms {SHELL_HOOK_TIMEOUT_MS}");
    let rest = rest.strip_prefix(&fixed)?;
    let settings_file = if let Some(rest) = rest.strip_prefix(" --settings-file ") {
        let (settings, trailing) = quoted_literal(rest)?;
        if !trailing.is_empty() {
            return None;
        }
        Some(settings)
    } else if rest.is_empty() {
        None
    } else {
        return None;
    };
    let opts = InstallOpts {
        harness: expected_harness.to_owned(),
        bin,
        settings_file: settings_file.clone(),
        ..InstallOpts::default()
    };
    if command(&opts, event) != raw_command {
        return None;
    }
    Some(settings_file)
}

pub(crate) fn managed_exec_settings_file(
    executable: &str,
    args: &[String],
    expected_harness: &str,
) -> Option<Option<String>> {
    if expected_harness != "copilot-cli"
        || std::path::Path::new(executable)
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            != Some("memory")
    {
        return None;
    }
    for event in ["userPromptTransformed", "postToolUse", "sessionEnd"] {
        let path = match args {
            [_, _, _, _, _, flag, path] if flag == "--settings-file" => Some(path.clone()),
            [_, _, _, _, _] => None,
            _ => continue,
        };
        let opts = InstallOpts {
            harness: expected_harness.to_owned(),
            bin: executable.to_owned(),
            settings_file: path.clone(),
            ..InstallOpts::default()
        };
        if hook_args(&opts, event) == args {
            return Some(path);
        }
    }
    None
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod managed_exec_tests {
    use super::*;

    #[test]
    fn direct_exec_requires_the_exact_copilot_argv() {
        let mut options = InstallOpts {
            harness: "copilot-cli".to_owned(),
            bin: "/opt/memory/bin/memory".to_owned(),
            settings_file: Some("/accounts/Work Profile.json".to_owned()),
            ..InstallOpts::default()
        };
        let args = hook_args(&options, "userPromptTransformed");
        assert_eq!(
            managed_exec_settings_file(&options.bin, &args, "copilot-cli"),
            Some(Some("/accounts/Work Profile.json".to_owned()))
        );
        options.settings_file = None;
        let mut foreign = hook_args(&options, "userPromptTransformed");
        foreign.push("--extra".to_owned());
        assert_eq!(
            managed_exec_settings_file(&options.bin, &foreign, "copilot-cli"),
            None
        );
    }
}

fn cleanup_target(path: String, contents: &str, merge: Merge) -> InstallTarget {
    InstallTarget {
        path,
        contents: contents.to_owned(),
        mode: 0,
        merge,
    }
}

pub fn cleanup(opts: &InstallOpts, env: &Env) -> Result<Vec<InstallTarget>, InstallError> {
    let path = config_path(&opts.harness, &opts.home, env)?;
    if !LOADERS.contains(&opts.harness.as_str()) {
        let empty = if opts.harness == "kiro-cli" {
            r#"{"hooks":[]}"#
        } else {
            r#"{"hooks":{}}"#
        };
        return Ok(vec![cleanup_target(path, empty, Merge::StripNativeHooks)]);
    }
    let dir = path_join(&[&opts.home, ".memory", "agents", "native"]);
    let mut out = vec![
        cleanup_target(path.clone(), "", Merge::RemoveManaged),
        cleanup_target(
            path_join(&[&dir, &format!("{}.mjs", opts.harness)]),
            "",
            Merge::RemoveManaged,
        ),
    ];
    if opts.harness == "opencode" {
        let plugins = path_dirname(&path);
        out.push(cleanup_target(
            path_join(&[&plugins, "aclp.js"]),
            "",
            Merge::RemoveLegacy,
        ));
    }
    Ok(out)
}

pub fn is_managed_loader(raw: &str) -> bool {
    raw.starts_with(MANAGED_HEADER)
}

fn stale(value: &Value) -> bool {
    memory_core::js_json::JsonValue::from_json_str(&value.to_string())
        .is_ok_and(|hook| super::hook_command::is_adapter_handler(&hook))
}

fn owned(value: &Value) -> bool {
    if stale(value) {
        return true;
    }
    if value
        .get("name")
        .and_then(Value::as_str)
        .is_some_and(|n| n.starts_with("memory:"))
    {
        return true;
    }
    if value
        .get("args")
        .and_then(Value::as_array)
        .is_some_and(|args| {
            args.first().and_then(Value::as_str) == Some("hook")
                && args
                    .get(1)
                    .and_then(Value::as_str)
                    .is_some_and(|id| IDS.contains(&id))
        })
    {
        return true;
    }
    value
        .get("command")
        .or_else(|| value.get("action").and_then(|a| a.get("command")))
        .and_then(Value::as_str)
        .is_some_and(|cmd| {
            IDS.iter()
                .any(|id| cmd.ends_with(&format!(" # memory-native:{id}")))
        })
}

fn retain_unowned(entry: &mut Value) -> bool {
    if owned(entry) {
        return false;
    }
    if let Some(hooks) = entry.get_mut("hooks").and_then(Value::as_array_mut) {
        hooks.retain(|h| !owned(h));
        return !hooks.is_empty();
    }
    true
}

fn invalid_hooks() -> InstallError {
    InstallError(
        "native hook configuration has an invalid hooks shape; fix it before installing".into(),
    )
}

pub fn strip_hooks(mut cfg: Value) -> Result<(Value, bool), InstallError> {
    let before = cfg.clone();
    let root = cfg.as_object_mut().ok_or_else(invalid_hooks)?;
    match root.get_mut("hooks") {
        None => {}
        Some(Value::Array(list)) => list.retain_mut(retain_unowned),
        Some(Value::Object(map)) => {
            let mut emptied = Vec::new();
            for (event, entries) in map.iter_mut() {
                let list = entries.as_array_mut().ok_or_else(invalid_hooks)?;
                let had = !list.is_empty();
                list.retain_mut(retain_unowned);
                if had && list.is_empty() {
                    emptied.push(event.clone());
                }
            }
            for event in emptied {
                map.remove(&event);
            }
        }
        Some(_) => return Err(invalid_hooks()),
    }
    let changed = cfg != before;
    Ok((cfg, changed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn opts(harness: &str) -> InstallOpts {
        InstallOpts {
            harness: harness.into(),
            bin: "/opt/memory/bin/memory".into(),
            home: "/home/test".into(),
            settings_file: Some("/accounts/work's files.json".into()),
            ..InstallOpts::default()
        }
    }

    #[test]
    fn managed_native_command_extracts_only_canonical_selected_settings() {
        let options = opts("cursor");
        let expected = command(&options, "sessionStart");
        assert_eq!(
            managed_command_settings_file(&expected, "cursor"),
            Some(Some("/accounts/work's files.json".into()))
        );
        let foreign =
            expected.replace(" # memory-native:cursor", " --extra # memory-native:cursor");
        assert_eq!(managed_command_settings_file(&foreign, "cursor"), None);
        assert_eq!(managed_command_settings_file(&expected, "devin-cli"), None);
    }

    #[test]
    fn copilot_exec_registration_is_recognised() {
        let options = opts("copilot-cli");
        let args = hook_args(&options, "userPromptTransformed");
        assert_eq!(
            managed_exec_settings_file(&options.bin, &args, "copilot-cli"),
            Some(Some("/accounts/work's files.json".into()))
        );
    }

    #[test]
    fn strip_removes_only_memory_owned_hooks() {
        let cfg = json!({
            "theme": "dark",
            "hooks": {
                "UserPromptSubmit": [
                    {"hooks": [
                        {"type": "command", "command": "'/opt/memory/bin/memory' hook claude-code UserPromptSubmit --timeout-ms 9850 # memory-native:claude-code"},
                        {"type": "command", "command": "~/.claude/hooks/workflow-cost.sh"}
                    ]}
                ],
                "Stop": [
                    {"hooks": [{"type": "command", "command": "node /h/.config/aclp/bin/aclp-hook.mjs claude-code Stop"}]}
                ]
            }
        });
        let (next, changed) = strip_hooks(cfg).unwrap_or_default();
        assert!(changed);
        let text = next.to_string();
        assert!(text.contains("workflow-cost.sh"));
        assert!(!text.contains("memory-native"));
        assert!(!text.contains("aclp-hook.mjs"));
        assert_eq!(next["theme"], "dark");
        assert!(next["hooks"].get("Stop").is_none());
    }

    #[test]
    fn strip_keeps_the_aclp_runtime_hook() {
        let cfg = json!({"hooks": {"Stop": [{"hooks": [
            {"type": "command", "command": "node /h/.config/aclp/runtime/aclp-hook.js claude-code Stop"}
        ]}]}});
        let (next, changed) = strip_hooks(cfg.clone()).unwrap_or_default();
        assert!(!changed);
        assert_eq!(next, cfg);
    }
}

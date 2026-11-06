//! Native host installation plans. Pure plans use an explicit environment so
//! fixtures never inherit the machine's active agent profile.
use memory_service::env_compat::Env;
use serde_json::{Value, json};

use super::aclp::shell_quote;
use super::plan::{InstallError, InstallOpts, InstallPlan, InstallTarget, Merge, path_join};

pub const IDS: [&str; 8] = [
    "omp",
    "cursor",
    "gemini-cli",
    "copilot-cli",
    "kiro-cli",
    "amp",
    "cline-cli",
    "devin-cli",
];

// Shell hosts grant 10 seconds; reserve only the process handoff margin.
const SHELL_HOOK_TIMEOUT_MS: u64 = 9_850;

pub const SELECTIVE_FILTER_CAPABILITY: &str = "// Memory local patch: selective-native-provider-filter-v1; source scripts/aclp/memory-provider-filter.mjs; regenerate node scripts/aclp/vendor-hook.mjs";

/// Only byte-identical shipped assets may be upgraded. A provenance comment
/// alone does not authorize overwriting a locally customized SDK.
pub fn known_shared_adapter(raw: &str) -> bool {
    use sha2::{Digest as _, Sha256};
    const PRE_FILTER_SHA256: [u8; 32] = [
        0x92, 0xe2, 0xe8, 0xf9, 0xc9, 0x37, 0xff, 0xf6, 0x66, 0xab, 0x1d, 0xf9, 0x70, 0xc5, 0xda,
        0x76, 0x6e, 0xa8, 0xd0, 0x2a, 0xde, 0xd5, 0xe1, 0x9f, 0x2e, 0xdd, 0xd1, 0x63, 0xd9, 0x75,
        0x15, 0x8b,
    ];
    // 2026-11-06: exact previous production hook SDK bytes.
    const PREVIOUS_PRODUCTION_SHA256: [u8; 32] = [
        0x31, 0x00, 0x02, 0x07, 0xdf, 0x2a, 0x42, 0xae, 0xf1, 0x27, 0x42, 0xb6, 0x5e, 0xaf, 0x79,
        0xb5, 0xb1, 0xda, 0xf4, 0x80, 0x1b, 0x3e, 0xe4, 0xc3, 0xf4, 0x3f, 0x03, 0x46, 0x22, 0xff,
        0x48, 0xaa,
    ];
    if raw == super::templates::HOOK_ADAPTER {
        return true;
    }
    let digest = Sha256::digest(raw.as_bytes());
    digest.as_slice() == PRE_FILTER_SHA256 || digest.as_slice() == PREVIOUS_PRODUCTION_SHA256
}

/// Only byte-identical known installer assets may be refreshed. The dated
/// digest is the previous production OpenCode SDK from 2026-11-06.
pub fn known_managed_adapter(path: &str, raw: &str) -> bool {
    use sha2::{Digest as _, Sha256};
    if std::path::Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        == Some("aclp-opencode.js")
    {
        const PREVIOUS_OPENCODE_SHA256: [u8; 32] = [
            0x3d, 0xf8, 0x98, 0x78, 0x5b, 0xa0, 0xb0, 0x32, 0x76, 0x72, 0xa8, 0xae, 0x26, 0x56,
            0x76, 0x87, 0x37, 0x9e, 0x07, 0xdc, 0xa2, 0x0b, 0xe9, 0xd7, 0xee, 0x9b, 0xc8, 0x2f,
            0xed, 0x0b, 0x27, 0x6a,
        ];
        raw == super::templates::OPENCODE_ADAPTER
            || Sha256::digest(raw.as_bytes()).as_slice() == PREVIOUS_OPENCODE_SHA256
    } else {
        known_shared_adapter(raw)
    }
}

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

fn target(path: String, contents: String, merge: Merge) -> InstallTarget {
    InstallTarget {
        path,
        contents,
        mode: 0o644,
        merge,
    }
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
        "devin-cli" => &["UserPromptSubmit", "PostToolUse", "SessionEnd"],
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

pub fn plan(opts: &InstallOpts, env: &Env) -> Result<InstallPlan, InstallError> {
    let path = config_path(&opts.harness, &opts.home, env)?;
    let mut targets = Vec::new();
    if opts.harness == "cursor" {
        targets.push(InstallTarget {
            path: super::aclp::hook_adapter_path(&opts.home),
            contents: super::templates::HOOK_ADAPTER.into(),
            mode: 0o755,
            merge: Merge::UpgradeManagedAclpHook,
        });
    }
    let mut notes = Vec::new();
    if matches!(opts.harness.as_str(), "omp" | "amp" | "cline-cli") {
        let dir = path_join(&[&opts.home, ".memory", "agents", "native"]);
        let factory = format!("{}.mjs", opts.harness);
        let source = match opts.harness.as_str() {
            "omp" => include_str!("../../assets/native/omp.mjs"),
            "amp" => include_str!("../../assets/native/amp.mjs"),
            _ => include_str!("../../assets/native/cline-cli.mjs"),
        };
        targets.push(target(
            path_join(&[&dir, "process.mjs"]),
            include_str!("../../assets/native/process.mjs").into(),
            Merge::Replace,
        ));
        targets.push(target(
            path_join(&[&dir, &factory]),
            source.into(),
            Merge::Replace,
        ));
        let mut config = json!({"bin":opts.bin});
        if let Some(settings) = &opts.settings_file {
            config["settingsFile"] = json!(settings);
        }
        let asset_path = path_join(&[&dir, &factory]);
        let asset_url = url::Url::from_file_path(&asset_path)
            .map_err(|_| InstallError("native plugin asset must have an absolute path".into()))?;
        let import =
            serde_json::to_string(asset_url.as_str()).map_err(|e| InstallError(e.to_string()))?;
        targets.push(target(path.clone(), format!("// Managed by memory.\nimport create from {import};\nexport default create({config});\n"), Merge::Replace));
        notes.push(format!(
            "{} discovers the native loader at {path}; restart the host after installation.",
            opts.harness
        ));
        if opts.harness == "cline-cli" {
            notes.push(
                "Cline support is for the CLI/SDK, not the VSCode or JetBrains extension.".into(),
            );
        }
    } else {
        let events: &[&str] = match opts.harness.as_str() {
            "cursor" => &[
                "sessionStart",
                "beforeSubmitPrompt",
                "postToolUse",
                "postToolUseFailure",
                "sessionEnd",
            ],
            "gemini-cli" => &["BeforeAgent", "AfterTool", "SessionEnd"],
            "copilot-cli" => &["userPromptTransformed", "postToolUse", "sessionEnd"],
            "kiro-cli" => &["UserPromptSubmit", "SessionEnd"],
            _ => &["UserPromptSubmit", "PostToolUse", "SessionEnd"],
        };
        let document = if opts.harness == "kiro-cli" {
            json!({"version":"v1","hooks":events.iter().map(|event| json!({
                "name":format!("memory:{event}"),"trigger":event,"enabled":true,
                "action":{"type":"command","command":command(opts,event)},"timeout":10
            })).collect::<Vec<_>>()})
        } else {
            let hooks: serde_json::Map<String, Value> = events.iter().map(|event| {
                let hook = match opts.harness.as_str() {
                    "copilot-cli" => json!({"type":"command","exec":opts.bin,"args":hook_args(opts,event),"timeoutSec":10}),
                    "cursor" => json!({"command":command(opts,event),"timeout":10}),
                    "gemini-cli" => json!({"hooks":[{"type":"command","name":format!("memory:{event}"),"command":command(opts,event),"timeout":10000}]}),
                    _ => json!({"hooks":[{"type":"command","command":command(opts,event),"timeout":10}]}),
                };
                ((*event).into(), json!([hook]))
            }).collect();
            let mut document = json!({"hooks":hooks});
            if matches!(opts.harness.as_str(), "cursor" | "copilot-cli") {
                document["version"] = json!(1);
            }
            document
        };
        targets.push(target(
            path.clone(),
            format!(
                "{}\n",
                serde_json::to_string_pretty(&document).map_err(|e| InstallError(e.to_string()))?
            ),
            Merge::JsonMergeNativeHooks,
        ));
        notes.push(format!(
            "{} reads native hooks from {path}; restart the host after installation.",
            opts.harness
        ));
        if opts.harness == "cursor" {
            notes.push("Cursor local desktop recalls initial session context and captures prompts/actions; it cannot inject memory before every prompt. User-level hooks do not cover cloud agents.".into());
        }
        if opts.harness == "cursor" {
            notes.push("A byte-identical maintained shared ACLP adapter is upgraded so native Cursor hooks supersede inherited Memory providers without disabling foreign providers or Claude imports. Unsupported/custom inherited Memory handlers are refused. Recheck after manual workspace or organization changes.".into());
        }
        if opts.harness == "devin-cli" {
            notes.push("Installation refuses active inherited Memory Claude hooks. Devin hook identity cannot safely distinguish nested Claude invocations; keep one integration active or explicitly disable read_config_from.claude, which also disables other Claude imports.".into());
        }
        if opts.harness == "kiro-cli" {
            notes.push("Requires Kiro CLI V3 standalone hooks. Supports prompt recall and user-turn capture, not tool-mutation capture; tool success is not documented. The old V2 hook schema is not installed.".into());
        }
    }
    Ok(InstallPlan {
        harness: opts.harness.clone(),
        targets,
        commands: Vec::new(),
        notes,
    })
}

fn owned(value: &Value) -> bool {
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

/// Replaces only Memory-owned registrations, including nested hook groups.
/// Invalid existing shapes fail rather than silently discarding user settings.
pub fn merge_hooks(mut existing: Value, incoming: &Value) -> Result<Value, InstallError> {
    let fail = || {
        InstallError(
            "native hook configuration has an invalid hooks shape; fix it before installing".into(),
        )
    };
    let root = existing.as_object_mut().ok_or_else(fail)?;
    let source = incoming.as_object().ok_or_else(fail)?;
    for (key, value) in source {
        if key != "hooks" {
            if root.get(key).is_some_and(|old| old != value) {
                return Err(InstallError(format!(
                    "native hook configuration has incompatible {key}; fix it before installing"
                )));
            }
            root.insert(key.clone(), value.clone());
        }
    }
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| match incoming.get("hooks") {
            Some(Value::Array(_)) => json!([]),
            _ => json!({}),
        });
    match (hooks, incoming.get("hooks")) {
        (Value::Array(base), Some(Value::Array(add))) => {
            base.retain_mut(retain_unowned);
            base.extend(add.iter().cloned());
        }
        (Value::Object(base), Some(Value::Object(add))) => {
            for entries in base.values_mut() {
                let list = entries.as_array_mut().ok_or_else(fail)?;
                list.retain_mut(retain_unowned);
            }
            for (event, entries) in add {
                let list = base
                    .entry(event.clone())
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .ok_or_else(fail)?;
                list.extend(entries.as_array().ok_or_else(fail)?.iter().cloned());
            }
        }
        _ => return Err(fail()),
    }
    Ok(existing)
}

fn read_config(
    path: &std::path::Path,
) -> Result<Option<memory_core::js_json::JsonValue>, InstallError> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(InstallError(format!(
                "cannot read {}; cannot safely assess Devin/Claude hook coexistence",
                path.display()
            )));
        }
    };
    if raw.trim().is_empty() {
        return Ok(None);
    }
    let parsed = memory_core::js_json::JsonValue::from_json_str(&super::install::strip_jsonc(&raw))
        .map_err(|_| {
            InstallError(format!(
                "invalid JSON in {}; fix it before installing",
                path.display()
            ))
        })?;
    if parsed.as_object().is_none() {
        return Err(InstallError(format!(
            "{} must contain a JSON object",
            path.display()
        )));
    }
    Ok(Some(parsed))
}

fn workspace_ancestors(cwd: &str) -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::new();
    let mut current = std::path::Path::new(cwd);
    loop {
        dirs.push(current.to_path_buf());
        if current.join(".git").exists() || current.join(".jj").exists() {
            break;
        }
        let Some(parent) = current.parent() else {
            break;
        };
        current = parent;
    }
    dirs.reverse();
    dirs
}

fn handlers_match(
    value: &memory_core::js_json::JsonValue,
    predicate: &mut impl FnMut(&memory_core::js_json::JsonValue) -> Result<bool, InstallError>,
) -> Result<bool, InstallError> {
    if let Some(items) = value.as_array() {
        for item in items {
            if handlers_match(item, predicate)? {
                return Ok(true);
            }
        }
    } else if let Some(items) = value.as_object() {
        if (value.get("command").is_some() || value.get("exec").is_some()) && predicate(value)? {
            return Ok(true);
        }
        for (key, item) in items {
            if key != "command" && handlers_match(item, predicate)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn normalized_config_path(path: &std::path::Path) -> std::path::PathBuf {
    path.canonicalize()
        .or_else(|_| {
            let parent = path.parent().ok_or(std::io::ErrorKind::NotFound)?;
            let name = path.file_name().ok_or(std::io::ErrorKind::NotFound)?;
            parent.canonicalize().map(|parent| parent.join(name))
        })
        .unwrap_or_else(|_| std::path::PathBuf::from(path_join(&[&path.to_string_lossy()])))
}

fn inherited_memory_handler(
    hook: &memory_core::js_json::JsonValue,
    home: &str,
    cwd: &str,
    env: &Env,
    allow_selective: bool,
    pending_claude: bool,
) -> Result<bool, InstallError> {
    if super::legacy::is_legacy_handler(hook) {
        return Ok(true);
    }
    if !super::legacy::is_adapter_handler(hook) {
        return Ok(false);
    }
    let tokens = super::legacy::tokens_of(hook);
    let registry = tokens
        .windows(2)
        .find(|pair| pair[0] == "--config")
        .map(|pair| pair[1].clone())
        .unwrap_or_else(|| {
            let root = value(env, "XDG_CONFIG_HOME")
                .map(str::to_owned)
                .unwrap_or_else(|| path_join(&[home, ".config"]));
            path_join(&[&root, "aclp", "servers.json"])
        });
    let path = if std::path::Path::new(&registry).is_absolute() {
        std::path::PathBuf::from(registry)
    } else {
        std::path::Path::new(cwd).join(registry)
    };
    let pending_registry = std::path::PathBuf::from(super::aclp::registry_path(home));
    let pending_active = pending_claude
        && normalized_config_path(&path) == normalized_config_path(&pending_registry);
    let registry = read_config(&path)?;
    let mut active = pending_active;
    let servers = registry
        .as_ref()
        .filter(|registry| registry.get("version").and_then(|v| v.as_f64()) == Some(1.0))
        .and_then(|registry| registry.get("servers"))
        .and_then(|v| v.as_array())
        .unwrap_or_default();
    for server in servers {
        if !server
            .as_object()
            .is_some_and(super::install::is_memory_entry)
            || !server
                .get("harnesses")
                .and_then(|v| v.as_array())
                .unwrap_or_default()
                .iter()
                .any(|h| h.as_str() == Some("claude-code"))
        {
            continue;
        }
        active = true;
        let transport = server.get("manifest").and_then(|v| v.get("transport"));
        let supported = transport.is_some_and(|transport| {
            let args = transport
                .get("args")
                .and_then(|v| v.as_array())
                .unwrap_or_default();
            transport.get("type").and_then(|v| v.as_str()) == Some("stdio")
                && transport
                    .get("command")
                    .and_then(|v| v.as_str())
                    .is_some_and(|path| path.starts_with('/'))
                && args.len() == 2
                && args[0].as_str() == Some("aclp")
                && args[1].as_str() == Some("serve")
        });
        if !supported {
            return Ok(true);
        }
    }
    if !active {
        return Ok(false);
    }
    if !allow_selective {
        return Ok(true);
    }
    let canonical = super::aclp::hook_adapter_path(home);
    let owned_path = tokens.iter().any(|token| token == &canonical);
    let managed = owned_path
        && match std::fs::read_to_string(&canonical) {
            Ok(raw) => known_shared_adapter(&raw),
            Err(error) => pending_active && error.kind() == std::io::ErrorKind::NotFound,
        };
    Ok(!managed || !super::templates::HOOK_ADAPTER.contains(SELECTIVE_FILTER_CAPABILITY))
}

/// Refuse known duplicate capture without disabling imported user hooks or
/// foreign ACLP providers. This evaluates local configuration in this workspace;
/// future manual changes and organization policy remain host-managed.
pub fn preflight(harness: &str, home: &str, cwd: &str, env: &Env) -> Result<(), InstallError> {
    match harness {
        "cursor" | "devin-cli" => preflight_host(harness, home, cwd, env, true, false),
        "claude-code" => {
            preflight_host("cursor", home, cwd, env, false, true)?;
            preflight_host("devin-cli", home, cwd, env, false, true)
        }
        _ => Ok(()),
    }
}

pub fn preflight_selected(
    harnesses: &[&str],
    home: &str,
    cwd: &str,
    env: &Env,
) -> Result<(), InstallError> {
    for harness in harnesses {
        preflight(harness, home, cwd, env)?;
    }
    if harnesses.contains(&"claude-code") {
        for host in ["cursor", "devin-cli"] {
            if harnesses.contains(&host) {
                preflight_host(host, home, cwd, env, true, true)?;
            }
        }
    }
    Ok(())
}

fn preflight_host(
    host: &str,
    home: &str,
    cwd: &str,
    env: &Env,
    native_planned: bool,
    pending_claude: bool,
) -> Result<(), InstallError> {
    let ancestors = workspace_ancestors(cwd);
    let mut native_paths = vec![std::path::PathBuf::from(config_path(host, home, env)?)];
    for dir in &ancestors {
        if host == "devin-cli" {
            native_paths.push(dir.join(".devin/config.json"));
            native_paths.push(dir.join(".devin/config.local.json"));
        } else {
            native_paths.push(dir.join(".cursor/hooks.json"));
        }
    }
    let mut imports_claude = true;
    let mut native_present = native_planned;
    let marker = format!(" # memory-native:{host}");
    for path in native_paths {
        let Some(config) = read_config(&path)? else {
            continue;
        };
        if host == "devin-cli"
            && let Some(flag) = config.get("read_config_from").and_then(|v| v.get("claude"))
        {
            imports_claude = flag.as_bool().ok_or_else(|| {
                InstallError(format!(
                    "read_config_from.claude in {} must be boolean",
                    path.display()
                ))
            })?;
        }
        if let Some(hooks) = config.get("hooks") {
            native_present |= handlers_match(hooks, &mut |hook| {
                Ok(hook
                    .get("command")
                    .and_then(|v| v.as_str())
                    .is_some_and(|cmd| cmd.ends_with(&marker)))
            })?;
        }
    }
    if !imports_claude || !native_present {
        return Ok(());
    }
    if host == "devin-cli" && pending_claude {
        return Err(coexistence_conflict(host));
    }
    let mut paths = vec![
        std::path::Path::new(home).join(".claude.json"),
        std::path::Path::new(home).join(".claude/settings.json"),
        std::path::Path::new(home).join(".claude/settings.local.json"),
    ];
    for dir in &ancestors {
        paths.push(dir.join(".claude/settings.json"));
        paths.push(dir.join(".claude/settings.local.json"));
    }
    for path in paths {
        let Some(config) = read_config(&path)? else {
            continue;
        };
        if let Some(hooks) = config.get("hooks")
            && handlers_match(hooks, &mut |hook| {
                inherited_memory_handler(hook, home, cwd, env, host == "cursor", pending_claude)
            })?
        {
            return Err(coexistence_conflict(host));
        }
    }
    Ok(())
}

fn coexistence_conflict(host: &str) -> InstallError {
    let remedy = if host == "cursor" {
        "The handler is unmanaged or unsupported; keep one integration active or replace it with the maintained Memory ACLP adapter."
    } else {
        "A distinct Devin invocation cannot be established safely; keep one integration active or explicitly disable Devin's read_config_from.claude (which also disables other Claude imports)."
    };
    InstallError(format!(
        "cannot install: native {host} hooks would duplicate active inherited Memory Claude hooks. {remedy} No hook configuration was changed."
    ))
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn opts(harness: &str) -> InstallOpts {
        InstallOpts {
            harness: harness.into(),
            bin: "/opt/memory/bin/memory".into(),
            home: "/home/test".into(),
            settings_file: Some("/home/test/account \"work\".json".into()),
            ..InstallOpts::default()
        }
    }

    #[test]
    fn managed_native_command_extracts_only_canonical_selected_settings() {
        let mut options = opts("cursor");
        options.settings_file = Some("/accounts/work's files.json".into());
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
    fn explicit_default_profile_suppresses_legacy_profile() {
        let env = Env::from([
            ("OMP_PROFILE".into(), "".into()),
            ("PI_PROFILE".into(), "work".into()),
            ("PI_CODING_AGENT_DIR".into(), "/custom/agent".into()),
        ]);
        assert_eq!(
            config_path("omp", "/home/test", &env)
                .expect("default profile should resolve its loader path"),
            "/custom/agent/extensions/memory.ts"
        );
    }

    #[test]
    fn named_profile_ignores_agent_override() {
        let env = Env::from([
            ("OMP_PROFILE".into(), "work".into()),
            ("PI_CODING_AGENT_DIR".into(), "/custom/agent".into()),
            ("PI_CONFIG_DIR".into(), ".my-omp".into()),
        ]);
        assert_eq!(
            config_path("omp", "/home/test", &env)
                .expect("named profile should resolve its loader path"),
            "/home/test/.my-omp/profiles/work/agent/extensions/memory.ts"
        );
    }

    #[test]
    fn plugin_loader_preserves_selected_settings_as_json() {
        let plan = plan(&opts("omp"), &Env::default()).expect("OMP install plan should succeed");
        let loader = &plan
            .targets
            .last()
            .expect("OMP plan should contain a loader")
            .contents;
        let config = loader
            .split("export default create(")
            .nth(1)
            .expect("loader should export the configured create call")
            .trim_end_matches(");\n");
        let value: serde_json::Value =
            serde_json::from_str(config).expect("loader configuration should be JSON");
        assert_eq!(value["settingsFile"], "/home/test/account \"work\".json");
        assert_eq!(value["bin"], "/opt/memory/bin/memory");
    }

    #[test]
    fn copilot_uses_direct_exec_and_seconds_deadline() {
        let plan = plan(&opts("copilot-cli"), &Env::default())
            .expect("Copilot install plan should succeed");
        let config: serde_json::Value = serde_json::from_str(
            &plan
                .targets
                .last()
                .expect("Copilot plan should contain hook configuration")
                .contents,
        )
        .expect("Copilot hook configuration should be JSON");
        let hook = &config["hooks"]["userPromptTransformed"][0];
        assert_eq!(hook["exec"], "/opt/memory/bin/memory");
        assert_eq!(hook["timeoutSec"], 10);
        assert!(hook.get("command").is_none());
        assert_eq!(hook["args"][0], "hook");
        assert_eq!(hook["args"][1], "copilot-cli");
        assert!(
            hook["args"]
                .as_array()
                .expect("Copilot hook arguments should be an array")
                .iter()
                .any(|v| v == "/home/test/account \"work\".json")
        );
    }

    #[test]
    fn merge_reinstalls_only_owned_hooks() {
        let existing = serde_json::json!({"theme":"dark","hooks":{"BeforeAgent":[{"hooks":[{"command":"user-hook"}]},{"hooks":[{"name":"memory:BeforeAgent","command":"old"}]}],"Other":[{"command":"other"}]}});
        let incoming = serde_json::json!({"hooks":{"BeforeAgent":[{"hooks":[{"name":"memory:BeforeAgent","command":"new"}]}]}});
        let once = merge_hooks(existing, &incoming).expect("owned hooks should merge successfully");
        let twice =
            merge_hooks(once.clone(), &incoming).expect("reinstalling owned hooks should succeed");
        assert_eq!(once, twice);
        assert_eq!(once["theme"], "dark");
        assert_eq!(
            once["hooks"]["BeforeAgent"]
                .as_array()
                .expect("merged BeforeAgent hooks should be an array")
                .len(),
            2
        );
        assert_eq!(once["hooks"]["Other"][0]["command"], "other");
    }

    #[test]
    fn user_command_mentioning_hook_is_not_owned() {
        let user = json!({"hooks":{"sessionStart":[{"command":"echo hook cursor sessionStart"}]}});
        let incoming = json!({"hooks":{"sessionStart":[]}});
        assert_eq!(
            merge_hooks(user.clone(), &incoming)
                .expect("unowned user hooks should merge unchanged"),
            user
        );
    }

    #[test]
    fn malformed_hooks_are_not_overwritten() {
        assert!(
            merge_hooks(
                serde_json::json!({"hooks":{"BeforeAgent":"mine"}}),
                &serde_json::json!({"hooks":{"BeforeAgent":[]}})
            )
            .is_err()
        );
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod dialect_tests {
    use super::*;

    #[test]
    fn kiro_v3_registers_only_real_prompt_and_teardown_events() {
        let opts = InstallOpts {
            harness: "kiro-cli".into(),
            home: "/home/test".into(),
            bin: "/opt/memory/bin/memory".into(),
            ..InstallOpts::default()
        };
        let plan = plan(&opts, &Env::default()).expect("Kiro install plan should succeed");
        let config: Value = serde_json::from_str(&plan.targets[0].contents)
            .expect("Kiro hook configuration should be JSON");
        assert_eq!(config["version"], "v1");
        let triggers: Vec<_> = config["hooks"]
            .as_array()
            .expect("Kiro hooks should be an array")
            .iter()
            .map(|hook| {
                hook["trigger"]
                    .as_str()
                    .expect("Kiro hook trigger should be a string")
            })
            .collect();
        assert_eq!(triggers, ["UserPromptSubmit", "SessionEnd"]);
        for hook in config["hooks"]
            .as_array()
            .expect("Kiro hooks should be an array")
        {
            assert_eq!(hook["action"]["type"], "command");
            assert_eq!(hook["timeout"], 10);
        }
    }

    #[test]
    fn absolute_loader_import_encodes_fragment_and_space_characters() {
        let opts = InstallOpts {
            harness: "amp".into(),
            home: "/home/test #1".into(),
            bin: "/opt/memory/bin/memory".into(),
            ..InstallOpts::default()
        };
        let plan = plan(&opts, &Env::default()).expect("Amp install plan should succeed");
        let loader = &plan
            .targets
            .last()
            .expect("Amp plan should contain a loader")
            .contents;
        let import = loader
            .lines()
            .find_map(|line| line.strip_prefix("import create from "))
            .expect("loader should import the native adapter")
            .trim_end_matches(';');
        let specifier: String =
            serde_json::from_str(import).expect("loader import should be a JSON string");
        let url = url::Url::parse(&specifier).expect("loader import should be a valid URL");
        assert!(url.fragment().is_none());
        assert_eq!(
            url.to_file_path()
                .expect("loader URL should resolve to a file path"),
            std::path::Path::new("/home/test #1/.memory/agents/native/amp.mjs")
        );
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod coexistence_tests {
    use super::*;
    use crate::harness::{install::apply_with, plan::plan_for};

    struct Home(std::path::PathBuf);
    impl Home {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("memory-coexist-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).expect("temporary test home should be created");
            Self(path)
        }
        fn s(&self) -> String {
            self.0.to_string_lossy().into_owned()
        }
        fn put(&self, relative: &str, value: &Value) {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().expect("fixture path should have a parent"))
                .expect("fixture parent directory should be created");
            std::fs::write(path, value.to_string())
                .expect("fixture configuration should be written");
        }
        fn install(&self, harness: &str) {
            let plan = plan_for(&InstallOpts {
                harness: harness.into(),
                home: self.s(),
                bin: "/opt/memory/bin/memory".into(),
                url: "http://localhost:8787".into(),
                namespace: "work".into(),
                ..InstallOpts::default()
            })
            .expect("fixture harness install plan should succeed");
            apply_with(&plan, &|_| unreachable!()).expect("fixture harness install should succeed");
        }
    }
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn actual_install_refuses_inherited_capture_before_any_write_or_probe() {
        let home = Home::new();
        home.install("claude-code");
        home.put(
            ".claude/settings.json",
            &json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
                "type":"command","command":"/opt/nevermem hook user-prompt-recall"
            }]}]}}),
        );
        let settings = home.0.join(".memory/harness.json");
        let before = std::fs::read(&settings).expect("installed settings should be readable");
        let sys = crate::sys::Sys {
            home: home.s(),
            cwd: home.s(),
            env: Env::default(),
        };
        for harness in ["cursor", "devin-cli"] {
            let result = crate::commands::install::run_install(
                None,
                &[harness.into(), "--url".into(), "http://127.0.0.1:1".into()],
                &sys,
            )
            .await;
            assert_eq!(result.exit_code, 1);
            assert!(
                result
                    .err
                    .iter()
                    .any(|line| line.contains("inherited Memory Claude hooks"))
            );
        }
        assert_eq!(
            std::fs::read(settings).expect("settings should remain readable after refused install"),
            before
        );
        assert!(!home.0.join(".cursor/hooks.json").exists());
        assert!(!home.0.join(".config/devin/config.json").exists());
        assert!(!home.0.join(".memory/harness-credential.json").exists());
    }

    #[test]
    fn foreign_aclp_provider_does_not_conflict() {
        let home = Home::new();
        home.put(
            ".claude/settings.json",
            &json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
                "type":"command","command":format!("node '{}' --harness claude-code --config '{}'",
                    home.0.join(".config/aclp/bin/aclp-hook.mjs").display(),
                    home.0.join(".config/aclp/servers.json").display())
            }]}]}}),
        );
        home.put(".config/aclp/servers.json", &json!({"version":1,"servers":[{
            "id":"foreign","manifest":{"server":{"id":"foreign-provider"}},"harnesses":["claude-code"]
        }]}));
        assert!(preflight("devin-cli", &home.s(), &home.s(), &Env::default()).is_ok());
    }

    #[test]
    fn explicit_import_disable_is_respected_but_project_reenable_conflicts() {
        let home = Home::new();
        home.install("claude-code");
        home.put(
            ".claude/settings.json",
            &json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
                "type":"command","command":"/opt/nevermem hook user-prompt-recall"
            }]}]}}),
        );
        home.put(
            ".config/devin/config.json",
            &json!({"read_config_from":{"claude":false},"theme":"keep"}),
        );
        assert!(preflight("devin-cli", &home.s(), &home.s(), &Env::default()).is_ok());
        std::fs::create_dir_all(home.0.join("repo/.git"))
            .expect("project repository directory should be created");
        home.put(
            "repo/.devin/config.json",
            &json!({"read_config_from":{"claude":true}}),
        );
        assert!(
            preflight(
                "devin-cli",
                &home.s(),
                &home.0.join("repo").to_string_lossy(),
                &Env::default()
            )
            .is_err()
        );
        home.put(
            "repo/.devin/config.local.json",
            &json!({"read_config_from":{"claude":false}}),
        );
        assert!(
            preflight(
                "devin-cli",
                &home.s(),
                &home.0.join("repo").to_string_lossy(),
                &Env::default()
            )
            .is_ok()
        );
    }

    #[test]
    fn reverse_install_order_allows_managed_sdk_but_rejects_unmanaged_inherited_capture() {
        let home = Home::new();
        home.install("cursor");
        assert!(preflight("claude-code", &home.s(), &home.s(), &Env::default()).is_ok());
        home.put(
            ".claude.json",
            &json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
                "type":"command","command":"/opt/nevermem hook user-prompt-recall"
            }]}]}}),
        );
        assert!(preflight("claude-code", &home.s(), &home.s(), &Env::default()).is_err());
    }

    #[test]
    fn cursor_can_share_claude_but_devin_requires_explicit_import_disable() {
        let home = Home::new();
        assert!(
            preflight_selected(
                &["cursor", "claude-code"],
                &home.s(),
                &home.s(),
                &Env::default()
            )
            .is_ok()
        );
        assert!(!home.0.join(".memory").exists());
        assert!(!home.0.join(".config/devin/config.json").exists());
        assert!(
            preflight_selected(
                &["devin-cli", "claude-code"],
                &home.s(),
                &home.s(),
                &Env::default()
            )
            .is_err()
        );
        home.put(
            ".config/devin/config.json",
            &json!({"read_config_from":{"claude":false}}),
        );
        assert!(
            preflight_selected(
                &["devin-cli", "claude-code"],
                &home.s(),
                &home.s(),
                &Env::default()
            )
            .is_ok()
        );
    }

    #[test]
    fn empty_existing_config_matches_installer_empty_file_semantics() {
        let home = Home::new();
        std::fs::create_dir_all(home.0.join(".config/devin"))
            .expect("Devin configuration directory should be created");
        std::fs::write(home.0.join(".config/devin/config.json"), " \n")
            .expect("empty Devin configuration fixture should be written");
        assert!(preflight("devin-cli", &home.s(), &home.s(), &Env::default()).is_ok());
    }

    #[test]
    fn managed_sdk_coexists_but_customized_adapter_is_preserved_and_refused() {
        let home = Home::new();
        home.install("claude-code");
        assert!(preflight("cursor", &home.s(), &home.s(), &Env::default()).is_ok());
        assert!(preflight("devin-cli", &home.s(), &home.s(), &Env::default()).is_err());
        home.install("cursor");
        let adapter = home.0.join(".config/aclp/bin/aclp-hook.mjs");
        let customized = format!(
            "{}\n// local user customization",
            super::super::templates::HOOK_ADAPTER
        );
        std::fs::write(&adapter, &customized)
            .expect("customized adapter fixture should be written");
        for host in ["cursor", "devin-cli"] {
            assert!(preflight(host, &home.s(), &home.s(), &Env::default()).is_err());
            home.install(host);
            assert_eq!(
                std::fs::read_to_string(&adapter)
                    .expect("customized adapter should remain readable"),
                customized
            );
        }
    }

    #[test]
    fn maintained_sdk_cannot_silently_allow_an_unsupported_memory_transport() {
        let home = Home::new();
        home.install("claude-code");
        let path = home.0.join(".config/aclp/servers.json");
        let mut registry: Value = serde_json::from_str(
            &std::fs::read_to_string(&path).expect("installed ACLP registry should be readable"),
        )
        .expect("installed ACLP registry should be JSON");
        registry["servers"][0]["manifest"]["transport"]["args"] = json!(["custom-provider-mode"]);
        home.put(".config/aclp/servers.json", &registry);
        for host in ["cursor", "devin-cli"] {
            assert!(preflight(host, &home.s(), &home.s(), &Env::default()).is_err());
        }
    }

    #[test]
    fn every_native_install_pins_default_or_environment_selected_settings() {
        let home = Home::new();
        for harness in IDS {
            let opts = InstallOpts {
                harness: harness.into(),
                home: home.s(),
                bin: "/opt/memory/bin/memory".into(),
                url: "http://localhost:8787".into(),
                namespace: "work".into(),
                ..InstallOpts::default()
            };
            for selected in [
                home.0.join(".memory/harness.json"),
                home.0.join("accounts/work.json"),
            ] {
                let selected = selected.to_string_lossy().into_owned();
                let mut env = Env::default();
                if selected.ends_with("work.json") {
                    env.insert("MEMORY_HARNESS_CONFIG".into(), selected.clone());
                }
                let plan = super::super::plan::plan_for_env(&opts, &env)
                    .expect("native install plan should resolve selected settings");
                assert_eq!(plan.targets[0].path, selected, "{harness}");
                let registration = plan
                    .targets
                    .last()
                    .expect("native plan should contain a registration");
                if matches!(harness, "omp" | "amp" | "cline-cli") {
                    let config = registration
                        .contents
                        .lines()
                        .find_map(|line| line.strip_prefix("export default create("))
                        .expect("plugin registration should export a configured create call")
                        .trim_end_matches(");");
                    assert_eq!(
                        serde_json::from_str::<Value>(config)
                            .expect("plugin configuration should be JSON")["settingsFile"],
                        selected
                    );
                } else {
                    let config =
                        memory_core::js_json::JsonValue::from_json_str(&registration.contents)
                            .expect("native hook registration should be valid JSON");
                    assert!(
                        handlers_match(
                            config
                                .get("hooks")
                                .expect("native registration should contain hooks"),
                            &mut |hook| Ok(super::super::legacy::tokens_of(hook)
                                .windows(2)
                                .any(|pair| pair[0] == "--settings-file" && pair[1] == selected))
                        )
                        .expect("native registration hooks should be traversable"),
                        "{harness}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn reverse_claude_install_rejects_pending_activation_in_a_shared_custom_registry() {
        for host in ["cursor", "devin-cli"] {
            let home = Home::new();
            home.install(host);
            std::fs::create_dir_all(home.0.join("repo/.git"))
                .expect("project repository directory should be created");
            let registry = home.0.join(".config/aclp/servers.json");
            home.put(".config/aclp/servers.json", &json!({"version":1,"servers":[{
                "id":"foreign","manifest":{"server":{"id":"foreign"}},"harnesses":["claude-code"]
            }]}));
            home.put("repo/.claude/settings.json", &json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
                "type":"command","command":format!("node /custom/aclp-hook.mjs --harness claude-code --config '{}'", registry.display())
            }]}]}}));
            let cwd = home.0.join("repo").to_string_lossy().into_owned();
            assert!(
                preflight(host, &home.s(), &cwd, &Env::default()).is_ok(),
                "foreign-only native install remains allowed"
            );
            let before = std::fs::read(&registry).expect("shared ACLP registry should be readable");
            let result = crate::commands::install::run_install(
                None,
                &[
                    "claude-code".into(),
                    "--url".into(),
                    "http://127.0.0.1:1".into(),
                ],
                &crate::sys::Sys {
                    home: home.s(),
                    cwd: cwd.clone(),
                    env: Env::default(),
                },
            )
            .await;
            assert_eq!(result.exit_code, 1);
            assert!(
                result
                    .err
                    .iter()
                    .any(|line| line.contains("inherited Memory Claude hooks"))
            );
            assert_eq!(
                std::fs::read(&registry)
                    .expect("shared ACLP registry should remain readable after refusal"),
                before
            );

            let alias = home.0.join("registry-alias.json");
            std::os::unix::fs::symlink(&registry, &alias)
                .expect("registry alias fixture should be created");
            home.put("repo/.claude/settings.json", &json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
                "type":"command","command":format!("node /custom/aclp-hook.mjs --harness claude-code --config '{}'", alias.display())
            }]}]}}));
            assert!(
                preflight("claude-code", &home.s(), &cwd, &Env::default()).is_err(),
                "registry aliases must not bypass pending activation"
            );
        }
    }

    #[test]
    fn reverse_cursor_claude_install_does_not_activate_a_distinct_foreign_registry() {
        let home = Home::new();
        home.install("cursor");
        home.put(
            "foreign-servers.json",
            &json!({"version":1,"servers":[{
                "id":"foreign","manifest":{"server":{"id":"foreign"}},"harnesses":["claude-code"]
            }]}),
        );
        home.put(".claude/settings.json", &json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
            "type":"command","command":format!("node /custom/aclp-hook.mjs --harness claude-code --config '{}'", home.0.join("foreign-servers.json").display())
        }]}]}}));
        assert!(preflight("claude-code", &home.s(), &home.s(), &Env::default()).is_ok());
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod managed_upgrade_tests {
    use super::*;

    #[test]
    fn opencode_adapter_refresh_requires_the_current_or_explicit_legacy_bytes() {
        assert!(known_managed_adapter(
            "/home/test/.config/aclp/bin/aclp-opencode.js",
            super::super::templates::OPENCODE_ADAPTER
        ));
        assert!(!known_managed_adapter(
            "/home/test/.config/aclp/bin/aclp-opencode.js",
            "// @superaligned/aclp-harness managed\ncustomized"
        ));
        assert!(!known_managed_adapter(
            "/home/test/.config/aclp/bin/aclp-hook.mjs",
            super::super::templates::OPENCODE_ADAPTER
        ));
    }
    #[test]
    fn native_shell_plans_refresh_only_the_conditional_managed_shared_adapter() {
        for harness in ["cursor", "devin-cli"] {
            let opts = InstallOpts {
                harness: harness.into(),
                home: "/home/test".into(),
                bin: "/opt/memory/bin/memory".into(),
                url: "http://localhost:8787".into(),
                namespace: "work".into(),
                ..InstallOpts::default()
            };
            let plan = super::super::plan::plan_for(&opts)
                .expect("native shell install plan should succeed");
            let upgrade = plan
                .targets
                .iter()
                .find(|target| target.merge == Merge::UpgradeManagedAclpHook);
            if harness == "cursor" {
                let upgrade =
                    upgrade.expect("Cursor plan should upgrade the managed shared adapter");
                assert_eq!(upgrade.path, "/home/test/.config/aclp/bin/aclp-hook.mjs");
                assert_eq!(upgrade.contents, super::super::templates::HOOK_ADAPTER);
            } else {
                assert!(upgrade.is_none());
            }
        }
    }

    #[test]
    fn opencode_plan_manages_only_the_verified_adapter_path() {
        let opts = InstallOpts {
            harness: "opencode".into(),
            home: "/home/test".into(),
            bin: "/opt/memory/bin/memory".into(),
            url: "http://localhost:8787".into(),
            namespace: "work".into(),
            ..InstallOpts::default()
        };
        let plan =
            super::super::plan::plan_for(&opts).expect("OpenCode install plan should succeed");
        let target = plan
            .targets
            .iter()
            .find(|target| target.path == "/home/test/.config/aclp/bin/aclp-opencode.js")
            .expect("OpenCode adapter target");
        assert_eq!(target.merge, Merge::UpgradeManagedAclpHook);
        assert_eq!(target.contents, super::super::templates::OPENCODE_ADAPTER);
    }
}

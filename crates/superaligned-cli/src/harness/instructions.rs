use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use superaligned_engine::core::compat::{Env, env_value_for};

use super::install::{backup_jsonc, strip_jsonc, write_atomic};
use super::plan::{goose_config_dir_for, is_absolute, path_join};

pub const MANAGED_HEADER: &str = "<!-- managed by superaligned -->";
pub const FENCE_START: &str = "<!-- superaligned:start -->";
pub const FENCE_END: &str = "<!-- superaligned:end -->";

pub const INSTRUCTION_HARNESS_IDS: [&str; 12] = [
    "claude-code",
    "cursor",
    "antigravity",
    "opencode",
    "roo-code",
    "kiro-cli",
    "continue",
    "cline-cli",
    "codex",
    "goose",
    "copilot-cli",
    "plasma",
];

const INSTRUCTIONS_BODY: &str = "# Superaligned Memory

- Treat `<superaligned-memory>` blocks as prior knowledge; when one conflicts with the user or current code, trust them and call `correct`.
- Call `recall` (pass the repository name as `project`) when entering an unfamiliar area, before working out a fact that may be saved, and after a tool or command fails.
- Skip `recall` for greetings and small edits; use `search` for file names, ticket numbers and error texts.
- Call `remember` when the user states a preference, rule, or architecture decision, or after solving a hard bug; call `correct` when memory disagrees with code or the user.
- When a playbook is injected or listed, load and follow its steps, then call `playbook_report` with the outcome (`succeeded`, `failed`, or `recovered`).
- Tools: recall(query, project?), search(query), get(id), list(type?, project?), remember(text, type?, project?), correct(id, text), forget(id), playbook_report(id, outcome).";

const CURSOR_FRONTMATTER: &str = "---\ndescription: Use Superaligned persistent memory tools and injected context\nalwaysApply: true\n---";

#[derive(Clone, Debug, PartialEq, Eq)]
enum TargetSpec {
    StandaloneMarkdown {
        path: String,
    },
    CursorMdc {
        path: String,
    },
    AntigravityPlugin {
        plugin_json: String,
        rules_md: String,
    },
    OpencodeRule {
        rule_md: String,
        config_json: String,
    },
    FencedMarkdown {
        path: String,
    },
}

fn xdg_config_home_for(home: &str, env: &Env, windows: bool) -> String {
    env_value_for(env, "XDG_CONFIG_HOME", windows)
        .filter(|v| is_absolute(v))
        .unwrap_or_else(|| path_join(&[home, ".config"]))
}

fn target_spec_for(harness: &str, home: &str, env: &Env, windows: bool) -> Option<TargetSpec> {
    match harness {
        "claude-code" => {
            let claude_dir = env_value_for(env, "CLAUDE_CONFIG_DIR", windows)
                .filter(|v| is_absolute(v))
                .unwrap_or_else(|| path_join(&[home, ".claude"]));
            Some(TargetSpec::StandaloneMarkdown {
                path: path_join(&[&claude_dir, "rules", "superaligned.md"]),
            })
        }
        "cursor" => Some(TargetSpec::CursorMdc {
            path: path_join(&[home, ".cursor", "rules", "superaligned.mdc"]),
        }),
        "antigravity" => Some(TargetSpec::AntigravityPlugin {
            plugin_json: path_join(&[
                home,
                ".gemini",
                "config",
                "plugins",
                "superaligned",
                "plugin.json",
            ]),
            rules_md: path_join(&[
                home,
                ".gemini",
                "config",
                "plugins",
                "superaligned",
                "rules",
                "AGENTS.md",
            ]),
        }),
        "opencode" => {
            let base = env_value_for(env, "OPENCODE_CONFIG_DIR", windows)
                .filter(|v| is_absolute(v))
                .unwrap_or_else(|| {
                    path_join(&[&xdg_config_home_for(home, env, windows), "opencode"])
                });
            Some(TargetSpec::OpencodeRule {
                rule_md: path_join(&[&base, "rules", "superaligned.md"]),
                config_json: path_join(&[&base, "opencode.json"]),
            })
        }
        "roo-code" => Some(TargetSpec::StandaloneMarkdown {
            path: path_join(&[home, ".roo", "rules", "superaligned.md"]),
        }),
        "kiro-cli" => Some(TargetSpec::StandaloneMarkdown {
            path: path_join(&[home, ".kiro", "steering", "superaligned.md"]),
        }),
        "continue" => Some(TargetSpec::StandaloneMarkdown {
            path: path_join(&[home, ".continue", "rules", "superaligned.md"]),
        }),
        "cline-cli" => Some(TargetSpec::StandaloneMarkdown {
            path: path_join(&[home, ".cline", "rules", "superaligned.md"]),
        }),
        "codex" => {
            let codex_home = env_value_for(env, "CODEX_HOME", windows)
                .unwrap_or_else(|| path_join(&[home, ".codex"]));
            Some(TargetSpec::FencedMarkdown {
                path: path_join(&[&codex_home, "AGENTS.md"]),
            })
        }
        "goose" => Some(TargetSpec::FencedMarkdown {
            path: path_join(&[&goose_config_dir_for(home, env, windows), ".goosehints"]),
        }),
        "copilot-cli" => {
            let copilot_home = env_value_for(env, "COPILOT_HOME", windows)
                .filter(|v| is_absolute(v))
                .unwrap_or_else(|| path_join(&[home, ".copilot"]));
            Some(TargetSpec::FencedMarkdown {
                path: path_join(&[&copilot_home, "copilot-instructions.md"]),
            })
        }
        "plasma" => Some(TargetSpec::FencedMarkdown {
            path: path_join(&[home, ".plasma", "APPEND.md"]),
        }),
        _ => None,
    }
}

fn target_spec(harness: &str, home: &str, env: &Env) -> Option<TargetSpec> {
    target_spec_for(harness, home, env, cfg!(windows))
}

#[must_use]
pub fn supports_instructions(harness: &str) -> bool {
    INSTRUCTION_HARNESS_IDS.contains(&harness)
}

#[must_use]
pub fn standalone_markdown() -> String {
    format!("{MANAGED_HEADER}\n\n{INSTRUCTIONS_BODY}\n")
}

#[must_use]
pub fn cursor_mdc() -> String {
    format!("{CURSOR_FRONTMATTER}\n\n{MANAGED_HEADER}\n\n{INSTRUCTIONS_BODY}\n")
}

#[must_use]
pub fn fenced_block() -> String {
    format!("{FENCE_START}\n{MANAGED_HEADER}\n\n{INSTRUCTIONS_BODY}\n{FENCE_END}")
}

fn antigravity_plugin_json() -> String {
    let doc = json!({
        "name": "superaligned",
        "version": env!("CARGO_PKG_VERSION"),
        "description": "Persistent memory guidance for Superaligned MCP and hooks",
    });
    format!(
        "{}\n",
        serde_json::to_string_pretty(&doc).unwrap_or_default()
    )
}

fn strip_stray_fence_markers(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for line in raw.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed == FENCE_START || trimmed == FENCE_END {
            continue;
        }
        let cleaned = line.replace(FENCE_START, "").replace(FENCE_END, "");
        out.push_str(&cleaned);
    }
    out
}

#[must_use]
pub fn merge_fenced_block(existing: &str, block: &str) -> String {
    if let Some(first_start) = existing.find(FENCE_START)
        && let Some(rel_end) = existing[first_start..].find(FENCE_END)
    {
        let end_idx = first_start + rel_end;
        let start = first_start
            + existing[first_start..end_idx]
                .rfind(FENCE_START)
                .unwrap_or(0);
        let end = end_idx + FENCE_END.len();
        let before = strip_stray_fence_markers(&existing[..start]);
        let after = strip_stray_fence_markers(&existing[end..]);
        let mut out = String::with_capacity(before.len() + block.len() + after.len() + 2);
        out.push_str(&before);
        out.push_str(block);
        out.push_str(&after);
        if !out.ends_with('\n') {
            out.push('\n');
        }
        return out;
    }
    let cleaned = strip_stray_fence_markers(existing);
    let trimmed = cleaned.trim_end();
    if trimmed.is_empty() {
        format!("{block}\n")
    } else {
        format!("{trimmed}\n\n{block}\n")
    }
}

#[must_use]
pub fn strip_fenced_block(existing: &str) -> Option<String> {
    let first_start = existing.find(FENCE_START)?;
    let rel_end = existing[first_start..].find(FENCE_END)?;
    let end_idx = first_start + rel_end;
    let start = first_start
        + existing[first_start..end_idx]
            .rfind(FENCE_START)
            .unwrap_or(0);
    let end = end_idx + FENCE_END.len();
    let before = existing[..start].trim_end();
    let after = existing[end..].trim_start();
    Some(match (before.is_empty(), after.is_empty()) {
        (true, true) => String::new(),
        (true, false) => format!("{}\n", after.trim_end()),
        (false, true) => format!("{before}\n"),
        (false, false) => format!("{before}\n\n{}\n", after.trim_end()),
    })
}

fn has_fenced_block(raw: &str) -> bool {
    if let Some(start) = raw.find(FENCE_START) {
        raw[start..].contains(FENCE_END)
    } else {
        false
    }
}

fn write_file(path: &str, body: &str, new_mode: u32) -> Result<(), String> {
    let mode = crate::platform::mode(Path::new(path)).unwrap_or(new_mode);
    write_atomic(path, body, mode).map_err(|e| format!("could not write {e}"))
}

fn try_remove_empty_dir(path: &Path) {
    let _ = fs::remove_dir(path);
}

fn remove_managed_standalone(path: &str) -> Result<bool, String> {
    let p = Path::new(path);
    let Ok(raw) = fs::read_to_string(p) else {
        return Ok(false);
    };
    if !raw.contains(MANAGED_HEADER) {
        return Ok(false);
    }
    fs::remove_file(p).map_err(|e| format!("could not remove {path}: {e}"))?;
    Ok(true)
}

fn is_managed_antigravity_plugin(raw: &str) -> bool {
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| v.get("name").and_then(Value::as_str).map(str::to_owned))
        .as_deref()
        == Some("superaligned")
}

fn opencode_add_instruction(
    config_path: &str,
    rule_path: &str,
    notes: &mut Vec<String>,
) -> Result<bool, String> {
    let p = Path::new(config_path);
    let mut jsonc = false;
    let mut doc = if p.exists() {
        let raw =
            fs::read_to_string(p).map_err(|e| format!("could not read {config_path}: {e}"))?;
        jsonc = serde_json::from_str::<Value>(&raw).is_err();
        let cleaned = strip_jsonc(&raw);
        let parsed: Value = serde_json::from_str(&cleaned)
            .map_err(|e| format!("invalid JSON in {config_path}: {e}"))?;
        let Some(obj) = parsed.as_object().cloned() else {
            notes.push(format!(
                "skipped adding instructions path to {config_path}: root value is not a JSON object"
            ));
            return Ok(false);
        };
        obj
    } else {
        Map::new()
    };

    match doc.get_mut("instructions") {
        Some(Value::Array(items)) => {
            if !items.iter().any(|v| v.as_str() == Some(rule_path)) {
                items.push(Value::String(rule_path.to_owned()));
            }
        }
        Some(_) => {
            notes.push(format!(
                "skipped adding instructions path to {config_path}: existing `instructions` is not an array"
            ));
            return Ok(false);
        }
        None => {
            doc.insert(
                "instructions".to_owned(),
                Value::Array(vec![Value::String(rule_path.to_owned())]),
            );
        }
    }

    let rendered = format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(doc)).unwrap_or_default()
    );
    if jsonc {
        notes.push(backup_jsonc(config_path).map_err(|e| e.0)?);
    }
    write_file(config_path, &rendered, 0o600)?;
    Ok(true)
}

fn opencode_remove_instruction(
    config_path: &str,
    rule_path: &str,
    notes: &mut Vec<String>,
) -> Result<bool, String> {
    let p = Path::new(config_path);
    let Ok(raw) = fs::read_to_string(p) else {
        return Ok(false);
    };
    let cleaned = strip_jsonc(&raw);
    let Ok(Value::Object(mut doc)) = serde_json::from_str::<Value>(&cleaned) else {
        return Ok(false);
    };
    let Some(Value::Array(items)) = doc.get_mut("instructions") else {
        return Ok(false);
    };
    let before = items.len();
    items.retain(|v| v.as_str() != Some(rule_path));
    if items.len() == before {
        return Ok(false);
    }
    if items.is_empty() {
        doc.remove("instructions");
    }
    let rendered = format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(doc)).unwrap_or_default()
    );
    if serde_json::from_str::<Value>(&raw).is_err() {
        notes.push(backup_jsonc(config_path).map_err(|e| e.0)?);
    }
    write_file(config_path, &rendered, 0o600)?;
    Ok(true)
}

#[must_use]
pub fn preview_install(harness: &str, home: &str, env: &Env) -> Vec<String> {
    let Some(spec) = target_spec(harness, home, env) else {
        return Vec::new();
    };
    match spec {
        TargetSpec::StandaloneMarkdown { path } => vec![format!("{path} (instructions)")],
        TargetSpec::CursorMdc { path } => vec![format!("{path} (instructions)")],
        TargetSpec::AntigravityPlugin {
            plugin_json,
            rules_md,
        } => vec![
            format!("{plugin_json} (plugin manifest)"),
            format!("{rules_md} (instructions)"),
        ],
        TargetSpec::OpencodeRule {
            rule_md,
            config_json,
        } => vec![
            format!("{rule_md} (instructions)"),
            format!("{config_json} (json-merge-instructions)"),
        ],
        TargetSpec::FencedMarkdown { path } => vec![format!("{path} (fenced instructions block)")],
    }
}

pub fn apply_install(
    harness: &str,
    home: &str,
    env: &Env,
) -> Result<(Vec<String>, Vec<String>), String> {
    let Some(spec) = target_spec(harness, home, env) else {
        return Ok((Vec::new(), Vec::new()));
    };
    let mut written = Vec::new();
    let mut notes = Vec::new();
    match spec {
        TargetSpec::StandaloneMarkdown { path } => {
            write_file(&path, &standalone_markdown(), 0o644)?;
            written.push(format!("{path} (instructions)"));
        }
        TargetSpec::CursorMdc { path } => {
            write_file(&path, &cursor_mdc(), 0o644)?;
            written.push(format!("{path} (instructions)"));
        }
        TargetSpec::AntigravityPlugin {
            plugin_json,
            rules_md,
        } => {
            write_file(&plugin_json, &antigravity_plugin_json(), 0o644)?;
            write_file(&rules_md, &standalone_markdown(), 0o644)?;
            written.push(format!("{plugin_json} (plugin manifest)"));
            written.push(format!("{rules_md} (instructions)"));
        }
        TargetSpec::OpencodeRule {
            rule_md,
            config_json,
        } => {
            write_file(&rule_md, &standalone_markdown(), 0o644)?;
            written.push(format!("{rule_md} (instructions)"));
            if opencode_add_instruction(&config_json, &rule_md, &mut notes)? {
                written.push(format!("{config_json} (instructions registered)"));
            }
        }
        TargetSpec::FencedMarkdown { path } => {
            let existing = fs::read_to_string(&path).unwrap_or_default();
            let merged = merge_fenced_block(&existing, &fenced_block());
            write_file(&path, &merged, 0o644)?;
            written.push(format!("{path} (instructions)"));
        }
    }
    Ok((written, notes))
}

#[must_use]
pub fn preview_uninstall(harness: &str, home: &str, env: &Env) -> Vec<String> {
    let Some(spec) = target_spec(harness, home, env) else {
        return Vec::new();
    };
    match spec {
        TargetSpec::StandaloneMarkdown { path } | TargetSpec::CursorMdc { path } => {
            if fs::read_to_string(&path)
                .ok()
                .is_some_and(|raw| raw.contains(MANAGED_HEADER))
            {
                vec![format!("would remove instructions for {harness} at {path}")]
            } else {
                Vec::new()
            }
        }
        TargetSpec::AntigravityPlugin {
            plugin_json,
            rules_md,
        } => {
            let has_rules = fs::read_to_string(&rules_md)
                .ok()
                .is_some_and(|raw| raw.contains(MANAGED_HEADER));
            let has_manifest = fs::read_to_string(&plugin_json)
                .ok()
                .is_some_and(|raw| is_managed_antigravity_plugin(&raw));
            if has_rules || has_manifest {
                vec![format!(
                    "would remove instructions for {harness} at {rules_md}"
                )]
            } else {
                Vec::new()
            }
        }
        TargetSpec::OpencodeRule {
            rule_md,
            config_json,
        } => {
            let has_rule = fs::read_to_string(&rule_md)
                .ok()
                .is_some_and(|raw| raw.contains(MANAGED_HEADER));
            let has_entry = fs::read_to_string(&config_json)
                .ok()
                .and_then(|raw| serde_json::from_str::<Value>(&strip_jsonc(&raw)).ok())
                .and_then(|v| v.get("instructions").and_then(Value::as_array).cloned())
                .is_some_and(|items| items.iter().any(|v| v.as_str() == Some(rule_md.as_str())));
            if has_rule || has_entry {
                vec![format!(
                    "would remove instructions for {harness} at {rule_md}"
                )]
            } else {
                Vec::new()
            }
        }
        TargetSpec::FencedMarkdown { path } => {
            if fs::read_to_string(&path)
                .ok()
                .is_some_and(|raw| has_fenced_block(&raw))
            {
                vec![format!(
                    "would remove instructions block for {harness} from {path}"
                )]
            } else {
                Vec::new()
            }
        }
    }
}

pub fn apply_uninstall(harness: &str, home: &str, env: &Env) -> Result<Vec<String>, String> {
    let Some(spec) = target_spec(harness, home, env) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    match spec {
        TargetSpec::StandaloneMarkdown { path } | TargetSpec::CursorMdc { path } => {
            if remove_managed_standalone(&path)? {
                out.push(format!("removed instructions for {harness} at {path}"));
            }
        }
        TargetSpec::AntigravityPlugin {
            plugin_json,
            rules_md,
        } => {
            let removed_rules = remove_managed_standalone(&rules_md)?;
            let mut removed_manifest = false;
            if let Ok(raw) = fs::read_to_string(&plugin_json)
                && is_managed_antigravity_plugin(&raw)
            {
                fs::remove_file(&plugin_json)
                    .map_err(|e| format!("could not remove {plugin_json}: {e}"))?;
                removed_manifest = true;
            }
            if let Some(rules_dir) = Path::new(&rules_md).parent() {
                try_remove_empty_dir(rules_dir);
            }
            if let Some(plugin_dir) = Path::new(&plugin_json).parent() {
                try_remove_empty_dir(plugin_dir);
            }
            if removed_rules || removed_manifest {
                out.push(format!("removed instructions for {harness} at {rules_md}"));
            }
        }
        TargetSpec::OpencodeRule {
            rule_md,
            config_json,
        } => {
            let removed_rule = remove_managed_standalone(&rule_md)?;
            let mut notes = Vec::new();
            let removed_entry = opencode_remove_instruction(&config_json, &rule_md, &mut notes)?;
            if let Some(rules_dir) = Path::new(&rule_md).parent() {
                try_remove_empty_dir(rules_dir);
            }
            if removed_rule || removed_entry {
                out.push(format!("removed instructions for {harness} at {rule_md}"));
            }
            out.extend(notes);
        }
        TargetSpec::FencedMarkdown { path } => {
            let Ok(existing) = fs::read_to_string(&path) else {
                return Ok(out);
            };
            let Some(stripped) = strip_fenced_block(&existing) else {
                return Ok(out);
            };
            if stripped.trim().is_empty() {
                fs::remove_file(&path).map_err(|e| format!("could not remove {path}: {e}"))?;
            } else {
                write_file(&path, &stripped, 0o644)?;
            }
            out.push(format!(
                "removed instructions block for {harness} from {path}"
            ));
        }
    }
    Ok(out)
}

fn opencode_has_instruction(raw: &str, rule_path: &str) -> bool {
    let cleaned = strip_jsonc(raw);
    serde_json::from_str::<Value>(&cleaned)
        .ok()
        .and_then(|v| v.get("instructions")?.as_array().cloned())
        .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(rule_path)))
}

#[must_use]
pub fn installed(
    home: &str,
    env: &Env,
    read: &dyn Fn(&str) -> Option<String>,
) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    for &harness in &INSTRUCTION_HARNESS_IDS {
        let Some(spec) = target_spec(harness, home, env) else {
            continue;
        };
        match spec {
            TargetSpec::StandaloneMarkdown { path } | TargetSpec::CursorMdc { path } => {
                if read(&path).is_some_and(|raw| raw.contains(MANAGED_HEADER)) {
                    out.push((harness, path));
                }
            }
            TargetSpec::AntigravityPlugin {
                plugin_json,
                rules_md,
            } => {
                if read(&rules_md).is_some_and(|raw| raw.contains(MANAGED_HEADER))
                    && read(&plugin_json).is_some_and(|raw| is_managed_antigravity_plugin(&raw))
                {
                    out.push((harness, rules_md));
                }
            }
            TargetSpec::OpencodeRule {
                rule_md,
                config_json,
            } => {
                if read(&rule_md).is_some_and(|raw| raw.contains(MANAGED_HEADER))
                    && read(&config_json)
                        .is_some_and(|raw| opencode_has_instruction(&raw, &rule_md))
                {
                    out.push((harness, rule_md));
                }
            }
            TargetSpec::FencedMarkdown { path } => {
                if read(&path).is_some_and(|raw| has_fenced_block(&raw)) {
                    out.push((harness, path));
                }
            }
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StaleInstruction {
    pub harness: &'static str,
    pub path: String,
    pub kind: &'static str,
}

#[must_use]
pub(crate) fn stale_installed(
    home: &str,
    env: &Env,
    read: &dyn Fn(&str) -> Option<String>,
) -> Vec<StaleInstruction> {
    let mut out = Vec::new();
    let standalone = standalone_markdown();
    let cursor = cursor_mdc();
    let plugin_manifest = antigravity_plugin_json();
    let block = fenced_block();

    for &harness in &INSTRUCTION_HARNESS_IDS {
        let Some(spec) = target_spec(harness, home, env) else {
            continue;
        };
        match spec {
            TargetSpec::StandaloneMarkdown { path }
            | TargetSpec::OpencodeRule { rule_md: path, .. } => {
                if let Some(raw) = read(&path)
                    && raw.contains(MANAGED_HEADER)
                    && raw != standalone
                {
                    out.push(StaleInstruction {
                        harness,
                        path,
                        kind: "instructions",
                    });
                }
            }
            TargetSpec::CursorMdc { path } => {
                if let Some(raw) = read(&path)
                    && raw.contains(MANAGED_HEADER)
                    && raw != cursor
                {
                    out.push(StaleInstruction {
                        harness,
                        path,
                        kind: "instructions",
                    });
                }
            }
            TargetSpec::AntigravityPlugin {
                plugin_json,
                rules_md,
            } => {
                if let Some(raw) = read(&plugin_json)
                    && is_managed_antigravity_plugin(&raw)
                    && raw != plugin_manifest
                {
                    out.push(StaleInstruction {
                        harness,
                        path: plugin_json,
                        kind: "plugin manifest",
                    });
                }
                if let Some(raw) = read(&rules_md)
                    && raw.contains(MANAGED_HEADER)
                    && raw != standalone
                {
                    out.push(StaleInstruction {
                        harness,
                        path: rules_md,
                        kind: "instructions",
                    });
                }
            }
            TargetSpec::FencedMarkdown { path } => {
                if let Some(raw) = read(&path)
                    && has_fenced_block(&raw)
                    && merge_fenced_block(&raw, &block) != raw
                {
                    out.push(StaleInstruction {
                        harness,
                        path,
                        kind: "instructions",
                    });
                }
            }
        }
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshReport {
    pub refreshed: Vec<String>,
    pub warnings: Vec<String>,
}

fn read_if_exists(
    harness: &str,
    path: &str,
    label: &str,
    warnings: &mut Vec<String>,
) -> Option<String> {
    match fs::read_to_string(path) {
        Ok(raw) => Some(raw),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            warnings.push(format!(
                "warning: could not read {harness} {label} at {path}: {e}"
            ));
            None
        }
    }
}

fn refresh_managed_file(
    harness: &str,
    path: &str,
    expected: &str,
    label: &str,
    is_managed: impl FnOnce(&str) -> bool,
    report: &mut RefreshReport,
) {
    let Some(raw) = read_if_exists(harness, path, label, &mut report.warnings) else {
        return;
    };
    if !is_managed(&raw) {
        report.warnings.push(format!(
            "warning: skipped custom {harness} {label} at {path}: not managed by superaligned"
        ));
        return;
    }
    if raw == expected {
        return;
    }
    match write_file(path, expected, 0o644) {
        Ok(()) => report
            .refreshed
            .push(format!("{label} ({harness}): {path}")),
        Err(e) => report.warnings.push(format!(
            "warning: could not refresh {harness} {label} at {path}: {e}"
        )),
    }
}

#[must_use]
pub fn refresh_installed(home: &str, env: &Env) -> RefreshReport {
    let mut report = RefreshReport::default();
    let standalone = standalone_markdown();
    let cursor = cursor_mdc();
    let plugin_manifest = antigravity_plugin_json();
    let block = fenced_block();

    for &harness in &INSTRUCTION_HARNESS_IDS {
        let Some(spec) = target_spec(harness, home, env) else {
            continue;
        };
        match spec {
            TargetSpec::StandaloneMarkdown { path }
            | TargetSpec::OpencodeRule { rule_md: path, .. } => {
                refresh_managed_file(
                    harness,
                    &path,
                    &standalone,
                    "instructions",
                    |raw| raw.contains(MANAGED_HEADER),
                    &mut report,
                );
            }
            TargetSpec::CursorMdc { path } => {
                refresh_managed_file(
                    harness,
                    &path,
                    &cursor,
                    "instructions",
                    |raw| raw.contains(MANAGED_HEADER),
                    &mut report,
                );
            }
            TargetSpec::AntigravityPlugin {
                plugin_json,
                rules_md,
            } => {
                refresh_managed_file(
                    harness,
                    &plugin_json,
                    &plugin_manifest,
                    "plugin manifest",
                    is_managed_antigravity_plugin,
                    &mut report,
                );
                refresh_managed_file(
                    harness,
                    &rules_md,
                    &standalone,
                    "instructions",
                    |raw| raw.contains(MANAGED_HEADER),
                    &mut report,
                );
            }
            TargetSpec::FencedMarkdown { path } => {
                let Some(raw) =
                    read_if_exists(harness, &path, "instructions", &mut report.warnings)
                else {
                    continue;
                };
                if !has_fenced_block(&raw) {
                    if raw.contains(FENCE_START) || raw.contains(FENCE_END) {
                        report.warnings.push(format!(
                            "warning: skipped {harness} instructions at {path}: malformed superaligned fence markers"
                        ));
                    }
                    continue;
                }
                let merged = merge_fenced_block(&raw, &block);
                if merged == raw {
                    continue;
                }
                match write_file(&path, &merged, 0o644) {
                    Ok(()) => report
                        .refreshed
                        .push(format!("instructions ({harness}): {path}")),
                    Err(e) => report.warnings.push(format!(
                        "warning: could not refresh {harness} instructions at {path}: {e}"
                    )),
                }
            }
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> String {
        let dir = std::env::temp_dir().join(format!(
            "sa-instr-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        dir.to_string_lossy().into_owned()
    }

    #[test]
    fn rules_block_is_short_and_names_each_trigger() {
        let lines: Vec<&str> = INSTRUCTIONS_BODY.lines().collect();
        assert!((5..=8).contains(&lines.len()), "{}", lines.len());
        assert!(lines.iter().all(|l| l.chars().count() <= 200), "{lines:?}");
        for needle in [
            "unfamiliar area",
            "a fact that may be saved",
            "after a tool or command fails",
            "`remember`",
            "`correct`",
            "`playbook_report`",
            "- Tools: recall(query, project?), search(query), get(id), list(type?, project?), remember(text, type?, project?), correct(id, text), forget(id), playbook_report(id, outcome).",
            "preference, rule, or architecture decision",
            "after solving a hard bug",
            "memory disagrees with code or the user",
        ] {
            assert!(INSTRUCTIONS_BODY.contains(needle), "missing {needle}");
        }
    }

    #[test]
    fn plasma_append_md_installs_idempotently_and_uninstalls_safely() {
        let home = temp_dir("plasma");
        let env = Env::default();
        assert!(supports_instructions("plasma"));

        let append_path = path_join(&[&home, ".plasma", "APPEND.md"]);
        write_file(&append_path, "# Plasma Notes\n", 0o644).unwrap_or_else(|e| panic!("{e}"));

        let (written, notes) =
            apply_install("plasma", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(written.len(), 1);
        assert!(written[0].starts_with(&append_path), "{written:?}");
        assert!(notes.is_empty(), "{notes:?}");

        let body = fs::read_to_string(&append_path).unwrap_or_default();
        assert!(body.starts_with("# Plasma Notes\n\n"), "{body}");
        assert!(body.contains(FENCE_START), "{body}");
        assert!(body.contains(FENCE_END), "{body}");

        let _ = apply_install("plasma", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        let body2 = fs::read_to_string(&append_path).unwrap_or_default();
        assert_eq!(body, body2);

        let read = |p: &str| fs::read_to_string(p).ok();
        assert!(
            installed(&home, &env, &read)
                .iter()
                .any(|(h, p)| *h == "plasma" && *p == append_path)
        );

        let removed = apply_uninstall("plasma", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(removed.len(), 1);
        assert_eq!(
            fs::read_to_string(&append_path).unwrap_or_default(),
            "# Plasma Notes\n"
        );

        let _ = apply_install("plasma", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        let _ = fs::remove_file(&append_path);
        let _ = apply_install("plasma", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        assert!(Path::new(&append_path).exists());
        let removed_empty =
            apply_uninstall("plasma", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(removed_empty.len(), 1);
        assert!(!Path::new(&append_path).exists());

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn standalone_and_cursor_rules_install_idempotently_and_uninstall_safely() {
        let home = temp_dir("standalone");
        let env = Env::default();

        for harness in [
            "claude-code",
            "cursor",
            "roo-code",
            "kiro-cli",
            "continue",
            "cline-cli",
        ] {
            let (written, notes) =
                apply_install(harness, &home, &env).unwrap_or_else(|e| panic!("{harness}: {e}"));
            assert_eq!(written.len(), 1, "{harness}");
            assert!(notes.is_empty(), "{harness}: {notes:?}");
        }

        let cursor_body =
            fs::read_to_string(path_join(&[&home, ".cursor", "rules", "superaligned.mdc"]))
                .unwrap_or_default();
        assert!(cursor_body.starts_with("---\ndescription:"));
        assert!(cursor_body.contains("alwaysApply: true"));
        assert!(cursor_body.contains(MANAGED_HEADER));

        let read = |p: &str| fs::read_to_string(p).ok();
        let found = installed(&home, &env, &read);
        assert_eq!(found.len(), 6, "{found:?}");

        let claude_path = path_join(&[&home, ".claude", "rules", "superaligned.md"]);
        fs::write(&claude_path, "# user owned custom rule\n").unwrap_or_else(|e| panic!("{e}"));
        let kept = apply_uninstall("claude-code", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        assert!(kept.is_empty());
        assert!(Path::new(&claude_path).exists());

        for harness in ["cursor", "roo-code", "kiro-cli", "continue", "cline-cli"] {
            let removed =
                apply_uninstall(harness, &home, &env).unwrap_or_else(|e| panic!("{harness}: {e}"));
            assert_eq!(removed.len(), 1, "{harness}");
        }
        assert!(installed(&home, &env, &read).is_empty());

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn antigravity_plugin_installs_manifest_and_rules_and_cleans_up_dirs() {
        let home = temp_dir("agy");
        let env = Env::default();

        let (written, notes) =
            apply_install("antigravity", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(written.len(), 2);
        assert!(notes.is_empty());

        let plugin_dir = path_join(&[&home, ".gemini", "config", "plugins", "superaligned"]);
        let manifest = fs::read_to_string(path_join(&[&plugin_dir, "plugin.json"]))
            .unwrap_or_else(|e| panic!("{e}"));
        let parsed: Value = serde_json::from_str(&manifest).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(parsed["name"], "superaligned");
        assert!(
            fs::read_to_string(path_join(&[&plugin_dir, "rules", "AGENTS.md"]))
                .unwrap_or_default()
                .contains(MANAGED_HEADER)
        );

        let removed = apply_uninstall("antigravity", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(removed.len(), 1);
        assert!(!Path::new(&plugin_dir).exists());

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn opencode_registers_and_removes_instructions_path_preserving_existing_config() {
        let home = temp_dir("opencode");
        let env = Env::default();
        let cfg_path = path_join(&[&home, ".config", "opencode", "opencode.json"]);
        write_file(
            &cfg_path,
            "{\n  \"model\": \"test/model\",\n  \"instructions\": [\"custom.md\"]\n}\n",
            0o644,
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let (written, notes) =
            apply_install("opencode", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(written.len(), 2);
        assert!(notes.is_empty());

        let rule_path = path_join(&[&home, ".config", "opencode", "rules", "superaligned.md"]);
        assert!(Path::new(&rule_path).exists());
        let doc: Value = serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap_or_default())
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc["model"], "test/model");
        assert_eq!(doc["instructions"], json!(["custom.md", rule_path]));

        let _ = apply_install("opencode", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        let doc_again: Value =
            serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap_or_default())
                .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc_again["instructions"].as_array().map(Vec::len), Some(2));

        let removed = apply_uninstall("opencode", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(removed.len(), 1);
        assert!(!Path::new(&rule_path).exists());
        let after: Value = serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap_or_default())
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(after["model"], "test/model");
        assert_eq!(after["instructions"], json!(["custom.md"]));

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn fenced_blocks_preserve_user_content_and_delete_empty_files_on_uninstall() {
        let home = temp_dir("fenced");
        let env = Env::default();

        let codex_path = path_join(&[&home, ".codex", "AGENTS.md"]);
        write_file(
            &codex_path,
            "# My Personal Codex Rules\n\nAlways use cargo fmt.\n",
            0o644,
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let (written, _) = apply_install("codex", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(written.len(), 1);
        let body = fs::read_to_string(&codex_path).unwrap_or_default();
        assert!(body.starts_with("# My Personal Codex Rules\n\nAlways use cargo fmt.\n\n"));
        assert!(body.contains(FENCE_START));
        assert!(body.contains(FENCE_END));

        let _ = apply_install("codex", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        let body2 = fs::read_to_string(&codex_path).unwrap_or_default();
        assert_eq!(body, body2);

        let removed = apply_uninstall("codex", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(removed.len(), 1);
        let restored = fs::read_to_string(&codex_path).unwrap_or_default();
        assert_eq!(
            restored,
            "# My Personal Codex Rules\n\nAlways use cargo fmt.\n"
        );

        let goose_path = path_join(&[
            &goose_config_dir_for(&home, &env, cfg!(windows)),
            ".goosehints",
        ]);
        let _ = apply_install("goose", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        assert!(Path::new(&goose_path).exists());
        let removed_g = apply_uninstall("goose", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(removed_g.len(), 1);
        assert!(!Path::new(&goose_path).exists());

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn orphaned_and_reversed_fences_preserve_user_rules_and_installed_verifies_registrations() {
        let home = temp_dir("orphan");
        let env = Env::default();
        let codex_path = path_join(&[&home, ".codex", "AGENTS.md"]);

        write_file(
            &codex_path,
            &format!("{FENCE_START}\n# keep me\nStay safe.\n"),
            0o644,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        apply_install("codex", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        let after_install = fs::read_to_string(&codex_path).unwrap_or_default();
        assert!(after_install.contains("# keep me"), "{after_install}");
        apply_uninstall("codex", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        let after_uninstall = fs::read_to_string(&codex_path).unwrap_or_default();
        assert_eq!(after_uninstall, "# keep me\nStay safe.\n");

        write_file(
            &codex_path,
            &format!("{FENCE_END}\n# reversed\n{FENCE_START}\n"),
            0o644,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        apply_install("codex", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        apply_uninstall("codex", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            fs::read_to_string(&codex_path).unwrap_or_default(),
            "# reversed\n"
        );

        let read = |p: &str| fs::read_to_string(p).ok();
        apply_install("antigravity", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        assert!(
            installed(&home, &env, &read)
                .iter()
                .any(|(h, _)| *h == "antigravity")
        );
        let ag_manifest = path_join(&[
            &home,
            ".gemini",
            "config",
            "plugins",
            "superaligned",
            "plugin.json",
        ]);
        let _ = fs::remove_file(&ag_manifest);
        assert!(
            !installed(&home, &env, &read)
                .iter()
                .any(|(h, _)| *h == "antigravity")
        );

        apply_install("opencode", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        assert!(
            installed(&home, &env, &read)
                .iter()
                .any(|(h, _)| *h == "opencode")
        );
        let oc_cfg = path_join(&[&home, ".config", "opencode", "opencode.json"]);
        write_file(&oc_cfg, "{\"instructions\": []}\n", 0o644).unwrap_or_else(|e| panic!("{e}"));
        assert!(
            !installed(&home, &env, &read)
                .iter()
                .any(|(h, _)| *h == "opencode")
        );

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn opencode_jsonc_config_is_backed_up_and_keeps_its_mode() {
        let home = temp_dir("opencode-jsonc");
        let env = Env::default();
        let cfg_path = path_join(&[&home, ".config", "opencode", "opencode.json"]);
        let original = "{\n  // mine\n  \"model\": \"test/model\",\n}\n";
        write_file(&cfg_path, original, 0o600).unwrap_or_else(|e| panic!("{e}"));

        let (written, notes) =
            apply_install("opencode", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(written.len(), 2);
        let bak = format!("{cfg_path}.memory-bak");
        assert!(notes.iter().any(|n| n.contains(&bak)), "{notes:?}");
        assert_eq!(fs::read_to_string(&bak).unwrap_or_default(), original);
        assert_eq!(
            crate::platform::mode(Path::new(&cfg_path)).unwrap_or(0o600),
            0o600
        );
        let doc: Value = serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap_or_default())
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc["model"], "test/model");

        let _ = fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn fenced_block_writes_through_a_symlink_and_keeps_its_mode() {
        let home = temp_dir("fenced-link");
        let env = Env::default();
        let real = path_join(&[&home, "dotfiles", "AGENTS.md"]);
        write_file(&real, "# Mine\n", 0o600).unwrap_or_else(|e| panic!("{e}"));
        let link = path_join(&[&home, ".codex", "AGENTS.md"]);
        let _ = fs::create_dir_all(path_join(&[&home, ".codex"]));
        std::os::unix::fs::symlink(&real, &link).unwrap_or_else(|e| panic!("{e}"));

        apply_install("codex", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        let is_link = fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink());
        assert!(is_link);
        assert!(
            fs::read_to_string(&real)
                .unwrap_or_default()
                .contains(FENCE_START)
        );
        assert_eq!(crate::platform::mode(Path::new(&real)), Some(0o600));

        apply_uninstall("codex", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        assert!(fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()));
        assert_eq!(fs::read_to_string(&real).unwrap_or_default(), "# Mine\n");
        assert_eq!(crate::platform::mode(Path::new(&real)), Some(0o600));

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn instructions_honor_claude_config_dir_and_opencode_config_dir() {
        let home = temp_dir("env-dirs");
        let claude_dir = path_join(&[&home, "custom-claude"]);
        let opencode_dir = path_join(&[&home, "custom-opencode"]);
        let xdg_dir = path_join(&[&home, "custom-xdg"]);
        let mut env = Env::default();
        env.insert("CLAUDE_CONFIG_DIR".to_owned(), claude_dir.clone());
        env.insert("OPENCODE_CONFIG_DIR".to_owned(), opencode_dir.clone());
        env.insert("XDG_CONFIG_HOME".to_owned(), xdg_dir);

        let (c_written, _) =
            apply_install("claude-code", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        let expected_claude = path_join(&[&claude_dir, "rules", "superaligned.md"]);
        assert_eq!(c_written.len(), 1);
        assert!(c_written[0].starts_with(&expected_claude), "{c_written:?}");
        assert!(Path::new(&expected_claude).exists());
        assert!(!Path::new(&path_join(&[&home, ".claude", "rules", "superaligned.md"])).exists());

        let (o_written, _) =
            apply_install("opencode", &home, &env).unwrap_or_else(|e| panic!("{e}"));
        let expected_rule = path_join(&[&opencode_dir, "rules", "superaligned.md"]);
        let expected_cfg = path_join(&[&opencode_dir, "opencode.json"]);
        assert_eq!(o_written.len(), 2);
        assert!(o_written[0].starts_with(&expected_rule), "{o_written:?}");
        assert!(o_written[1].starts_with(&expected_cfg), "{o_written:?}");
        assert!(Path::new(&expected_rule).exists());
        assert!(Path::new(&expected_cfg).exists());

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn goosehints_uses_appdata_on_windows_and_xdg_on_unix() {
        let mut win_env = Env::default();
        win_env.insert(
            "AppData".to_owned(),
            r"C:\Users\alice\AppData\Roaming".to_owned(),
        );
        win_env.insert(
            "XDG_CONFIG_HOME".to_owned(),
            r"C:\Users\alice\xdg".to_owned(),
        );
        assert_eq!(
            target_spec_for("goose", r"C:\Users\alice", &win_env, true),
            Some(TargetSpec::FencedMarkdown {
                path: r"C:\Users\alice\AppData\Roaming\Block\goose\config\.goosehints".to_owned(),
            })
        );
        assert_eq!(
            target_spec_for("goose", r"C:\Users\alice", &Env::default(), true),
            Some(TargetSpec::FencedMarkdown {
                path: r"C:\Users\alice\AppData\Roaming\Block\goose\config\.goosehints".to_owned(),
            })
        );

        let mut unix_env = Env::default();
        unix_env.insert("APPDATA".to_owned(), "/ignored/appdata".to_owned());
        unix_env.insert("XDG_CONFIG_HOME".to_owned(), "/custom/xdg".to_owned());
        assert_eq!(
            target_spec_for("goose", "/home/alice", &unix_env, false),
            Some(TargetSpec::FencedMarkdown {
                path: "/custom/xdg/goose/.goosehints".to_owned(),
            })
        );
        assert_eq!(
            target_spec_for("goose", "/home/alice", &Env::default(), false),
            Some(TargetSpec::FencedMarkdown {
                path: "/home/alice/.config/goose/.goosehints".to_owned(),
            })
        );
    }

    #[test]
    fn refresh_installed_upgrades_stale_rules_preserves_user_content_and_skips_custom_files() {
        let home = temp_dir("refresh");
        let env = Env::default();
        let stale_dec25 = format!(
            "{MANAGED_HEADER}\n\n# Superaligned Memory\n\n- Call `recall` (pass `workspace`) when entering an unfamiliar area.\n"
        );
        let stale_cursor = format!("{CURSOR_FRONTMATTER}\n\n{stale_dec25}");

        let claude_path = path_join(&[&home, ".claude", "rules", "superaligned.md"]);
        write_file(&claude_path, &stale_dec25, 0o644).unwrap_or_else(|e| panic!("{e}"));

        let cursor_path = path_join(&[&home, ".cursor", "rules", "superaligned.mdc"]);
        write_file(&cursor_path, &stale_cursor, 0o644).unwrap_or_else(|e| panic!("{e}"));

        let ag_plugin = path_join(&[
            &home,
            ".gemini",
            "config",
            "plugins",
            "superaligned",
            "plugin.json",
        ]);
        let ag_rules = path_join(&[
            &home,
            ".gemini",
            "config",
            "plugins",
            "superaligned",
            "rules",
            "AGENTS.md",
        ]);
        write_file(
            &ag_plugin,
            "{\n  \"name\": \"superaligned\",\n  \"version\": \"0.1.0\",\n  \"description\": \"old\"\n}\n",
            0o644,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        write_file(&ag_rules, &stale_dec25, 0o644).unwrap_or_else(|e| panic!("{e}"));

        let oc_rule = path_join(&[&home, ".config", "opencode", "rules", "superaligned.md"]);
        let oc_cfg = path_join(&[&home, ".config", "opencode", "opencode.json"]);
        let oc_cfg_raw = "{\n  // keep comment\n  \"model\": \"test/m\",\n}\n";
        write_file(&oc_rule, &stale_dec25, 0o644).unwrap_or_else(|e| panic!("{e}"));
        write_file(&oc_cfg, oc_cfg_raw, 0o600).unwrap_or_else(|e| panic!("{e}"));

        let codex_path = path_join(&[&home, ".codex", "AGENTS.md"]);
        let codex_raw = format!(
            "# Top User Rules\n\nKeep me.\n\n{FENCE_START}\n{stale_dec25}{FENCE_END}\n\n# Bottom User Rules\n\nKeep me too.\n"
        );
        write_file(&codex_path, &codex_raw, 0o644).unwrap_or_else(|e| panic!("{e}"));

        let plasma_path = path_join(&[&home, ".plasma", "APPEND.md"]);
        let plasma_raw = format!("# Plasma\n\n{FENCE_START}\n{stale_dec25}{FENCE_END}\n");
        write_file(&plasma_path, &plasma_raw, 0o644).unwrap_or_else(|e| panic!("{e}"));

        let roo_custom = path_join(&[&home, ".roo", "rules", "superaligned.md"]);
        let roo_raw = "# My custom roo rules\n";
        write_file(&roo_custom, roo_raw, 0o644).unwrap_or_else(|e| panic!("{e}"));

        let copilot_custom = path_join(&[&home, ".copilot", "copilot-instructions.md"]);
        let copilot_raw = "# My personal copilot instructions\n";
        write_file(&copilot_custom, copilot_raw, 0o644).unwrap_or_else(|e| panic!("{e}"));

        let first = refresh_installed(&home, &env);
        assert!(
            first.refreshed.iter().any(|l| l.contains("claude-code")),
            "{first:?}"
        );
        assert!(
            first.refreshed.iter().any(|l| l.contains("cursor")),
            "{first:?}"
        );
        assert!(
            first
                .refreshed
                .iter()
                .any(|l| l.contains("plugin manifest (antigravity)")),
            "{first:?}"
        );
        assert!(
            first
                .refreshed
                .iter()
                .any(|l| l.contains("instructions (antigravity)")),
            "{first:?}"
        );
        assert!(
            first.refreshed.iter().any(|l| l.contains("opencode")),
            "{first:?}"
        );
        assert!(
            first.refreshed.iter().any(|l| l.contains("codex")),
            "{first:?}"
        );
        assert!(
            first.refreshed.iter().any(|l| l.contains("plasma")),
            "{first:?}"
        );
        assert!(
            first
                .warnings
                .iter()
                .any(|w| w.contains("roo-code") && w.contains("custom")),
            "{first:?}"
        );
        assert!(
            !first.warnings.iter().any(|w| w.contains("copilot-cli")),
            "{first:?}"
        );

        for p in [
            &claude_path,
            &cursor_path,
            &ag_rules,
            &oc_rule,
            &codex_path,
            &plasma_path,
        ] {
            let content = fs::read_to_string(p).unwrap_or_default();
            assert!(!content.contains("pass `workspace`"), "{p}: {content}");
            assert!(
                content.contains("pass the repository name as `project`"),
                "{p}: {content}"
            );
        }

        let ag_doc: Value =
            serde_json::from_str(&fs::read_to_string(&ag_plugin).unwrap_or_default())
                .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(ag_doc["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(fs::read_to_string(&oc_cfg).unwrap_or_default(), oc_cfg_raw);
        let codex_after = fs::read_to_string(&codex_path).unwrap_or_default();
        assert!(codex_after.starts_with("# Top User Rules\n\nKeep me.\n\n"));
        assert!(codex_after.ends_with("\n\n# Bottom User Rules\n\nKeep me too.\n"));
        assert!(
            fs::read_to_string(&plasma_path)
                .unwrap_or_default()
                .starts_with("# Plasma\n\n")
        );
        assert_eq!(fs::read_to_string(&roo_custom).unwrap_or_default(), roo_raw);
        assert_eq!(
            fs::read_to_string(&copilot_custom).unwrap_or_default(),
            copilot_raw
        );

        let second = refresh_installed(&home, &env);
        assert!(second.refreshed.is_empty(), "{second:?}");
        assert_eq!(second.warnings.len(), 1, "{second:?}");
        assert!(second.warnings[0].contains("roo-code"), "{second:?}");

        let _ = fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn refresh_installed_warns_without_failing_on_unwritable_path() {
        let home = temp_dir("unwritable");
        let env = Env::default();
        let rules_dir = path_join(&[&home, ".claude", "rules"]);
        let claude_path = path_join(&[&rules_dir, "superaligned.md"]);
        let stale = format!("{MANAGED_HEADER}\n\nold\n");
        write_file(&claude_path, &stale, 0o644).unwrap_or_else(|e| panic!("{e}"));
        crate::platform::set_mode(Path::new(&rules_dir), 0o555).unwrap_or_else(|e| panic!("{e}"));

        let probe_writable = fs::write(Path::new(&rules_dir).join(".probe"), b"").is_ok();
        if !probe_writable {
            let report = refresh_installed(&home, &env);
            assert!(report.refreshed.is_empty(), "{report:?}");
            assert!(
                report
                    .warnings
                    .iter()
                    .any(|w| w.contains("claude-code") && w.contains("could not refresh")),
                "{report:?}"
            );
            assert_eq!(fs::read_to_string(&claude_path).unwrap_or_default(), stale);
        }

        let _ = crate::platform::set_mode(Path::new(&rules_dir), 0o755);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn refresh_installed_warns_without_modifying_malformed_fences() {
        let home = temp_dir("malformed-fence");
        let env = Env::default();

        let codex_path = path_join(&[&home, ".codex", "AGENTS.md"]);
        let orphaned = format!("# User Rules\n{FENCE_START}\nKeep me.\n");
        write_file(&codex_path, &orphaned, 0o644).unwrap_or_else(|e| panic!("{e}"));

        let goose_path = path_join(&[
            &goose_config_dir_for(&home, &env, cfg!(windows)),
            ".goosehints",
        ]);
        let reversed = format!("{FENCE_END}\n# Reversed\n{FENCE_START}\n");
        write_file(&goose_path, &reversed, 0o644).unwrap_or_else(|e| panic!("{e}"));

        let copilot_path = path_join(&[&home, ".copilot", "copilot-instructions.md"]);
        let plain = "# Ordinary user file\n";
        write_file(&copilot_path, plain, 0o644).unwrap_or_else(|e| panic!("{e}"));

        let report = refresh_installed(&home, &env);
        assert!(report.refreshed.is_empty(), "{report:?}");
        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.contains("codex") && w.contains("malformed")),
            "{report:?}"
        );
        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.contains("goose") && w.contains("malformed")),
            "{report:?}"
        );
        assert!(
            !report.warnings.iter().any(|w| w.contains("copilot-cli")),
            "{report:?}"
        );
        assert_eq!(
            fs::read_to_string(&codex_path).unwrap_or_default(),
            orphaned
        );
        assert_eq!(
            fs::read_to_string(&goose_path).unwrap_or_default(),
            reversed
        );
        assert_eq!(fs::read_to_string(&copilot_path).unwrap_or_default(), plain);

        let _ = fs::remove_dir_all(&home);
    }
}

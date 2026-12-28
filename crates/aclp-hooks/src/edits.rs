use serde_json::{Map, Value};

use crate::error::HookError;
use crate::files::{
    is_executable, read_json_object, read_text, remove_if_exists, write_atomic, write_config,
    write_json_config,
};
use crate::types::{BlockEdit, FileEdit, JsonEdit};

pub use crate::toml_ops::{apply_toml, remove_toml, toml_ready};
pub use crate::yaml_ops::{apply_yaml_list, remove_yaml_list, yaml_list_ready};

pub const MANAGED: &str = "Managed by aclp";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeAction {
    Write,
    Merge,
    Remove,
    Unchanged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: std::path::PathBuf,
    pub action: ChangeAction,
    pub backup: Option<std::path::PathBuf>,
}

impl Change {
    #[must_use]
    pub fn new(path: impl Into<std::path::PathBuf>, action: ChangeAction) -> Self {
        Self {
            path: path.into(),
            action,
            backup: None,
        }
    }

    #[must_use]
    pub fn with_backup(mut self, backup: Option<std::path::PathBuf>) -> Self {
        self.backup = backup;
        self
    }
}

fn clean_token(token: &str) -> &str {
    token.trim_matches(|c: char| {
        matches!(
            c,
            '\'' | '"' | '\\' | ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}'
        )
    })
}

fn clean_bin_name(token: &str) -> &str {
    let trimmed = clean_token(token);
    trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed)
}

fn is_aclp_bin(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "aclp"
            | "aclp-hook"
            | "aclp.exe"
            | "aclp-hook.exe"
            | "aclp.js"
            | "aclp.mjs"
            | "aclp.cjs"
            | "aclp.ts"
            | "aclp.mts"
            | "aclp.cts"
            | "aclp-hook.js"
            | "aclp-hook.mjs"
            | "aclp-hook.cjs"
            | "aclp-hook.ts"
            | "aclp-hook.mts"
            | "aclp-hook.cts"
    )
}

fn is_hook_subcommand_bin(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "superaligned"
            | "superaligned.exe"
            | "bfm"
            | "bfm.exe"
            | "aclp"
            | "aclp.exe"
            | "aclp-hooks"
            | "aclp-hooks.exe"
    )
}

#[must_use]
pub fn owns_command(value: &str, harness: &str) -> bool {
    !owned_commands(value, harness).is_empty()
}

#[must_use]
pub fn has_legacy_command(value: &str, harness: &str) -> bool {
    owned_commands(value, harness).contains(&true)
}

fn owned_commands(value: &str, harness: &str) -> Vec<bool> {
    let tokens: Vec<&str> = value
        .lines()
        .filter(|l| {
            let l = l.trim_start();
            !l.starts_with('#') && !l.starts_with("//")
        })
        .flat_map(str::split_whitespace)
        .collect();
    let mut found = Vec::new();
    for i in 0..tokens.len() {
        let bin = clean_bin_name(tokens[i]);
        if is_aclp_bin(bin) && i + 2 < tokens.len() && clean_token(tokens[i + 1]) == harness {
            found.push(!is_stable_bin(bin));
        }
        if is_hook_subcommand_bin(bin)
            && i + 3 < tokens.len()
            && clean_token(tokens[i + 1]) == "hook"
            && clean_token(tokens[i + 2]) == harness
        {
            found.push(true);
        }
        if harness != "antigravity"
            && tokens[i] == "aclp-hook"
            && let Some(cfg) =
                (i + 1..tokens.len()).find(|&j| clean_bin_name(tokens[j]) == "harness.toml")
            && cfg + 2 < tokens.len()
            && clean_token(tokens[cfg + 1]) == harness
        {
            found.push(true);
        }
    }
    found
}

fn is_stable_bin(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "aclp-hook" | "aclp-hook.exe"
    )
}

fn owns_file(text: &str, harness: &str) -> bool {
    text.contains(MANAGED) || owns_command(text, harness)
}

pub fn file_ready(edit: &FileEdit) -> Result<bool, HookError> {
    let Some(current) = read_text(&edit.path)? else {
        if edit.content.is_empty() {
            return Ok(!is_empty_managed_parent(&edit.path));
        }
        return Ok(false);
    };
    if edit.content.is_empty() {
        return Ok(false);
    }
    if current != edit.content {
        return Ok(false);
    }
    if edit.executable && !is_executable(&edit.path) {
        return Ok(false);
    }
    Ok(true)
}

pub fn apply_file(edit: &FileEdit, harness: &str) -> Result<Change, HookError> {
    if edit.content.is_empty() {
        return remove_file(edit, harness);
    }
    let current = read_text(&edit.path)?;
    if current.as_deref() == Some(edit.content.as_str())
        && (!edit.executable || is_executable(&edit.path))
    {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    }
    if let Some(existing) = current.as_deref()
        && !owns_file(existing, harness)
    {
        return Err(HookError::invalid_config(format!(
            "{} exists and is not managed by aclp; move it before installing",
            edit.path.display()
        )));
    }
    let mode = if edit.executable { 0o755 } else { 0o644 };
    write_atomic(&edit.path, &edit.content, mode)?;
    Ok(Change::new(edit.path.clone(), ChangeAction::Write))
}

fn is_empty_managed_parent(file_path: &std::path::Path) -> bool {
    let Some(dir) = file_path.parent() else {
        return false;
    };
    dir.file_name().and_then(|n| n.to_str()) == Some("aclp")
        && dir.is_dir()
        && std::fs::read_dir(dir)
            .ok()
            .is_some_and(|mut entries| entries.next().is_none())
}

fn is_managed_plugin_dir(dir: &std::path::Path) -> bool {
    dir.file_name().and_then(|n| n.to_str()) == Some("aclp")
        || dir
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            == Some("aclp")
}

fn prune_managed_plugin_dirs(file_path: &std::path::Path) {
    let mut current = file_path.parent();
    while let Some(dir) = current {
        if !is_managed_plugin_dir(dir) {
            break;
        }
        let is_aclp_root = dir.file_name().and_then(|n| n.to_str()) == Some("aclp");
        if std::fs::remove_dir(dir).is_err() {
            break;
        }
        if is_aclp_root {
            break;
        }
        current = dir.parent();
    }
}

pub fn remove_file(edit: &FileEdit, harness: &str) -> Result<Change, HookError> {
    let Some(current) = read_text(&edit.path)? else {
        if edit.content.is_empty() && is_empty_managed_parent(&edit.path) {
            prune_managed_plugin_dirs(&edit.path);
            return Ok(Change::new(edit.path.clone(), ChangeAction::Remove));
        }
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    };
    if !owns_file(&current, harness) {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    }
    remove_if_exists(&edit.path)?;
    prune_managed_plugin_dirs(&edit.path);
    Ok(Change::new(edit.path.clone(), ChangeAction::Remove))
}

fn markers(comment: &str, harness: &str) -> (String, String) {
    (
        format!("{comment} >>> {MANAGED} ({harness})"),
        format!("{comment} <<< {MANAGED} ({harness})"),
    )
}

fn render_block(edit: &BlockEdit, harness: &str) -> String {
    let (open, close) = markers(&edit.comment, harness);
    format!("{open}\n{}\n{close}\n", edit.content.trim_end())
}

pub(crate) struct SplitBlock<'a> {
    pub(crate) before: &'a str,
    pub(crate) current: Option<&'a str>,
    pub(crate) after: &'a str,
}

pub(crate) fn split_block<'a>(comment: &str, harness: &str, text: &'a str) -> SplitBlock<'a> {
    let (open, close) = markers(comment, harness);
    let Some(start) = text.find(&open) else {
        return SplitBlock {
            before: text,
            current: None,
            after: "",
        };
    };
    let Some(rel_end) = text[start..].find(&close) else {
        return SplitBlock {
            before: text,
            current: None,
            after: "",
        };
    };
    let end = start + rel_end;
    let tail = match text[end..].find('\n') {
        Some(offset) => end + offset + 1,
        None => text.len(),
    };
    SplitBlock {
        before: &text[..start],
        current: Some(&text[start..tail]),
        after: &text[tail..],
    }
}

pub fn block_ready(edit: &BlockEdit, harness: &str) -> Result<bool, HookError> {
    let Some(text) = read_text(&edit.path)? else {
        return Ok(false);
    };
    let expected = render_block(edit, harness);
    Ok(split_block(&edit.comment, harness, &text).current == Some(expected.as_str()))
}

pub fn apply_block(edit: &BlockEdit, harness: &str) -> Result<Change, HookError> {
    let text = read_text(&edit.path)?.unwrap_or_default();
    let parts = split_block(&edit.comment, harness, &text);
    let next = render_block(edit, harness);
    if parts.current == Some(next.as_str()) {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    }
    let mut out = String::with_capacity(parts.before.len() + next.len() + parts.after.len() + 1);
    out.push_str(parts.before);
    if !parts.before.is_empty() && !parts.before.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&next);
    out.push_str(parts.after);
    write_config(&edit.path, &out, 0o777)?;
    Ok(Change::new(edit.path.clone(), ChangeAction::Merge))
}

pub fn remove_block(edit: &BlockEdit, harness: &str) -> Result<Change, HookError> {
    let Some(text) = read_text(&edit.path)? else {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    };
    let parts = split_block(&edit.comment, harness, &text);
    if parts.current.is_none() {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    }
    let rest = format!("{}{}", parts.before, parts.after);
    if rest.trim().is_empty() {
        remove_if_exists(&edit.path)?;
    } else {
        write_config(&edit.path, &rest, 0o777)?;
    }
    Ok(Change::new(edit.path.clone(), ChangeAction::Remove))
}

fn read_plain_json(path: &std::path::Path) -> Result<Option<Map<String, Value>>, HookError> {
    match read_json_object(path) {
        Ok(doc) => Ok(doc),
        Err(HookError::Json(_)) => Err(HookError::invalid_config(format!(
            "{} is not valid JSON; fix it before installing",
            path.display()
        ))),
        Err(err) => Err(err),
    }
}

fn section_segments(section: &str) -> Vec<&str> {
    section.split('.').filter(|s| !s.is_empty()).collect()
}

fn is_openclaw_plugin_entry(edit: &JsonEdit) -> bool {
    edit.section == "plugins.entries" && (edit.key == "aclp" || edit.key == "superaligned")
}

fn non_empty_str_field(map: &Map<String, Value>, key: &str) -> bool {
    map.get(key)
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

fn entry_has_secret(entry: &Value) -> bool {
    entry
        .as_object()
        .and_then(|obj| obj.get("config"))
        .and_then(Value::as_object)
        .is_some_and(|cfg| {
            non_empty_str_field(cfg, "token") || non_empty_str_field(cfg, "aclpToken")
        })
}

fn doc_has_openclaw_secret(doc: &Map<String, Value>) -> bool {
    let plugin_secret = doc
        .get("plugins")
        .and_then(Value::as_object)
        .and_then(|p| p.get("entries"))
        .and_then(Value::as_object)
        .is_some_and(|entries| entries.values().any(entry_has_secret));
    let mcp_secret = doc
        .get("mcp")
        .and_then(Value::as_object)
        .and_then(|m| m.get("servers"))
        .and_then(Value::as_object)
        .is_some_and(|servers| {
            servers.values().any(|s| {
                s.as_object()
                    .and_then(|o| o.get("headers"))
                    .and_then(Value::as_object)
                    .is_some_and(|h| !h.is_empty())
            })
        });
    plugin_secret || mcp_secret
}

#[cfg(unix)]
fn file_mode_is_private(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o077 == 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn file_mode_is_private(_path: &std::path::Path) -> bool {
    true
}

fn json_section(
    edit: &JsonEdit,
    doc: &Map<String, Value>,
) -> Result<Map<String, Value>, HookError> {
    let segments = section_segments(&edit.section);
    let mut cursor = doc;
    for (idx, seg) in segments.iter().enumerate() {
        match cursor.get(*seg) {
            None => return Ok(Map::new()),
            Some(Value::Object(map)) => {
                if idx + 1 == segments.len() {
                    return Ok(map.clone());
                }
                cursor = map;
            }
            Some(_) => {
                let path_so_far = segments[..=idx].join(".");
                return Err(HookError::invalid_config(format!(
                    "{} has a non-object \"{path_so_far}\" field; fix it before installing",
                    edit.path.display(),
                )));
            }
        }
    }
    Ok(Map::new())
}

fn set_nested_section(doc: &mut Map<String, Value>, segments: &[&str], leaf: Map<String, Value>) {
    let Some((first, rest)) = segments.split_first() else {
        return;
    };
    if rest.is_empty() {
        if leaf.is_empty() {
            doc.remove(*first);
        } else {
            doc.insert((*first).to_owned(), Value::Object(leaf));
        }
        return;
    }
    let mut child = match doc.get(*first) {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    set_nested_section(&mut child, rest, leaf);
    if child.is_empty() {
        doc.remove(*first);
    } else {
        doc.insert((*first).to_owned(), Value::Object(child));
    }
}

fn json_contains(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Object(a), Value::Object(e)) => e.iter().all(|(k, v)| match a.get(k) {
            Some(av) => json_contains(av, v),
            None => v.is_null(),
        }),
        _ => actual == expected,
    }
}

fn merge_json_object(target: &mut Map<String, Value>, patch: &Map<String, Value>) {
    for (k, v) in patch {
        match v {
            Value::Null => {
                target.remove(k);
            }
            Value::Object(patch_obj) => {
                let slot = target.entry(k.clone()).or_insert(Value::Null);
                if !slot.is_object() {
                    *slot = Value::Object(Map::new());
                }
                if let Value::Object(cur) = slot {
                    merge_json_object(cur, patch_obj);
                }
            }
            _ => {
                target.insert(k.clone(), v.clone());
            }
        }
    }
}

fn owns_mcp_json(value: &Value, harness: &str) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    let Some(args) = obj.get("args").and_then(Value::as_array) else {
        return false;
    };
    let has_mcp = args.iter().any(|v| v.as_str() == Some("mcp"));
    let has_harness = args.iter().any(|v| v.as_str() == Some(harness));
    has_mcp && has_harness
}

fn owns_json_entry(edit: &JsonEdit, value: &Value, harness: &str) -> bool {
    if owns_mcp_json(value, harness) {
        return true;
    }
    harness == "openclaw" && is_openclaw_plugin_entry(edit) && value.is_object()
}

pub fn json_ready(edit: &JsonEdit) -> Result<bool, HookError> {
    let Some(doc) = read_plain_json(&edit.path)? else {
        return Ok(edit.value.is_empty());
    };
    let current = json_section(edit, &doc)?;
    if edit.value.is_empty() {
        return Ok(!current.contains_key(&edit.key));
    }
    let expected = Value::Object(edit.value.clone());
    if is_openclaw_plugin_entry(edit) {
        if doc_has_openclaw_secret(&doc) && !file_mode_is_private(&edit.path) {
            return Ok(false);
        }
        Ok(current
            .get(&edit.key)
            .is_some_and(|existing| json_contains(existing, &expected)))
    } else {
        Ok(current.get(&edit.key) == Some(&expected))
    }
}

pub fn apply_json(edit: &JsonEdit, harness: &str) -> Result<Change, HookError> {
    if edit.value.is_empty() {
        return remove_json(edit, harness);
    }
    let mut doc = read_plain_json(&edit.path)?.unwrap_or_default();
    let mut current = json_section(edit, &doc)?;
    let expected = Value::Object(edit.value.clone());
    let already_ready = if is_openclaw_plugin_entry(edit) {
        current
            .get(&edit.key)
            .is_some_and(|existing| json_contains(existing, &expected))
            && (!doc_has_openclaw_secret(&doc) || file_mode_is_private(&edit.path))
    } else {
        current.get(&edit.key) == Some(&expected)
    };
    if already_ready {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    }
    if let Some(existing) = current.get(&edit.key)
        && !owns_json_entry(edit, existing, harness)
    {
        return Err(HookError::invalid_config(format!(
            "{} already has {}.{} not managed by aclp; rename it before installing",
            edit.path.display(),
            edit.section,
            edit.key
        )));
    }
    let next_value = if is_openclaw_plugin_entry(edit) {
        let mut merged = match current.get(&edit.key) {
            Some(Value::Object(cur)) => cur.clone(),
            _ => Map::new(),
        };
        merge_json_object(&mut merged, &edit.value);
        Value::Object(merged)
    } else {
        expected
    };
    current.insert(edit.key.clone(), next_value);
    let segments = section_segments(&edit.section);
    set_nested_section(&mut doc, &segments, current);
    let cap = if is_openclaw_plugin_entry(edit) && doc_has_openclaw_secret(&doc) {
        0o600
    } else {
        0o777
    };
    let backup = write_json_config(&edit.path, &doc, cap)?;
    Ok(Change::new(edit.path.clone(), ChangeAction::Merge).with_backup(backup))
}

pub fn remove_json(edit: &JsonEdit, harness: &str) -> Result<Change, HookError> {
    let Some(mut doc) = read_plain_json(&edit.path)? else {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    };
    let mut current = json_section(edit, &doc)?;
    let owned = current
        .get(&edit.key)
        .is_some_and(|existing| owns_json_entry(edit, existing, harness));
    if !owned {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    }
    current.remove(&edit.key);
    let segments = section_segments(&edit.section);
    set_nested_section(&mut doc, &segments, current);
    let cap = if is_openclaw_plugin_entry(edit) && doc_has_openclaw_secret(&doc) {
        0o600
    } else {
        0o777
    };
    let backup = write_json_config(&edit.path, &doc, cap)?;
    Ok(Change::new(edit.path.clone(), ChangeAction::Remove).with_backup(backup))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_marker_comments_are_not_legacy_commands() {
        let crush = "# >>> Managed by aclp (crush)\nhook add Stop --name aclp --command ''\"'\"'/h/.config/aclp/bin/aclp-hook'\"'\"' crush Stop' --timeout 5\n# <<< Managed by aclp (crush)\n";
        assert!(owns_command(crush, "crush"));
        assert!(!has_legacy_command(crush, "crush"));
        let codex = "# Managed by aclp (chatgpt-desktop)\n[mcp_servers.aclp]\ncommand = \"/h/.local/bin/superaligned\"\nargs = [\"mcp\", \"chatgpt-desktop\"]\n";
        assert!(!has_legacy_command(codex, "chatgpt-desktop"));
        assert!(has_legacy_command("// x\naclp codex Stop", "codex"));
    }

    #[test]
    fn legacy_node_runtime_and_subcommand_commands_are_owned_and_flagged() {
        let node = "/opt/mise/installs/node/22/bin/node /home/op/.config/aclp/runtime/aclp-hook.js claude-code SessionStart";
        assert!(owns_command(node, "claude-code"));
        assert!(has_legacy_command(node, "claude-code"));

        let subcommand = "'/usr/local/bin/superaligned' hook claude-code Stop";
        assert!(owns_command(subcommand, "claude-code"));
        assert!(has_legacy_command(subcommand, "claude-code"));

        let stable = "'/home/op/.config/aclp/bin/aclp-hook' claude-code SessionStart";
        assert!(owns_command(stable, "claude-code"));
        assert!(!has_legacy_command(stable, "claude-code"));
        assert!(!has_legacy_command(
            "\"C:\\Users\\op\\.config\\aclp\\bin\\aclp-hook.exe\" cursor Stop",
            "cursor"
        ));
    }

    #[test]
    fn old_desktop_app_commands_are_owned_and_flagged() {
        for cmd in [
            "'/Applications/Superaligned Dev.app/Contents/MacOS/superaligned-desktop' aclp-hook '/Users/t/Library/Application Support/to.superaligned/engine/harness.toml' codex Stop",
            "/usr/bin/superaligned-desktop aclp-hook /home/t/.local/share/to.superaligned/engine/harness.toml codex Stop",
            "'/Users/t/Bob'\"'\"'s Apps/superaligned-desktop' aclp-hook '/Users/t/engine/harness.toml' codex Stop",
        ] {
            assert!(owns_command(cmd, "codex"), "{cmd}");
            assert!(has_legacy_command(cmd, "codex"), "{cmd}");
            assert!(!owns_command(cmd, "claude-code"), "{cmd}");
            assert!(!has_legacy_command(cmd, "claude-code"), "{cmd}");
        }
        for cmd in [
            "'/Applications/Superaligned.app/Contents/MacOS/superaligned-desktop' aclp-hook '/Users/t/Library/Application Support/to.superaligned/engine/harness.toml'",
            "'/x/tool' --cfg '/x/harness.toml' codex Stop",
        ] {
            assert!(!owns_command(cmd, "codex"), "{cmd}");
            assert!(!has_legacy_command(cmd, "codex"), "{cmd}");
        }
        let antigravity = "/usr/bin/superaligned-desktop aclp-hook /home/t/.local/share/to.superaligned/engine/harness.toml antigravity Stop";
        assert!(!owns_command(antigravity, "antigravity"));
        assert!(!has_legacy_command(antigravity, "antigravity"));
    }

    #[test]
    fn owns_command_matches_windows_executable_case_insensitively() {
        assert!(owns_command(
            "\"C:\\Users\\dev\\.local\\bin\\SUPERALIGNED.EXE\" hook claude-code SessionStart",
            "claude-code"
        ));
        assert!(owns_command(
            "\"C:\\Program Files\\Superaligned\\Superaligned.Exe\" hook cursor Stop",
            "cursor"
        ));
    }
}

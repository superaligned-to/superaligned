use serde_json::{Map, Value};

use crate::error::HookError;
use crate::files::{
    is_executable, read_json_object, read_text, remove_if_exists, write_atomic, write_json,
};
use crate::types::{BlockEdit, FileEdit, JsonEdit};

pub use crate::toml_ops::{apply_toml, remove_toml, toml_ready};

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
}

impl Change {
    #[must_use]
    pub fn new(path: impl Into<std::path::PathBuf>, action: ChangeAction) -> Self {
        Self {
            path: path.into(),
            action,
        }
    }
}

#[must_use]
pub fn same_json(a: Option<&Value>, b: Option<&Value>) -> bool {
    a == b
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
    matches!(
        name,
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
    matches!(
        name,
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
    let tokens: Vec<&str> = value.split_whitespace().collect();
    for i in 0..tokens.len() {
        let bin = clean_bin_name(tokens[i]);
        if is_aclp_bin(bin) && i + 2 < tokens.len() && clean_token(tokens[i + 1]) == harness {
            return true;
        }
        if is_hook_subcommand_bin(bin)
            && i + 3 < tokens.len()
            && clean_token(tokens[i + 1]) == "hook"
            && clean_token(tokens[i + 2]) == harness
        {
            return true;
        }
    }
    false
}

fn owns_file(text: &str, harness: &str) -> bool {
    text.contains(MANAGED) || owns_command(text, harness)
}

pub fn file_ready(edit: &FileEdit) -> Result<bool, HookError> {
    let Some(current) = read_text(&edit.path)? else {
        return Ok(false);
    };
    if current != edit.content {
        return Ok(false);
    }
    if edit.executable && !is_executable(&edit.path) {
        return Ok(false);
    }
    Ok(true)
}

pub fn apply_file(edit: &FileEdit, harness: &str) -> Result<Change, HookError> {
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

pub fn remove_file(edit: &FileEdit, harness: &str) -> Result<Change, HookError> {
    let Some(current) = read_text(&edit.path)? else {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    };
    if !owns_file(&current, harness) {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    }
    remove_if_exists(&edit.path)?;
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
    write_atomic(&edit.path, &out, 0o644)?;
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
        write_atomic(&edit.path, &rest, 0o644)?;
    }
    Ok(Change::new(edit.path.clone(), ChangeAction::Remove))
}

fn read_plain_json(path: &std::path::Path) -> Result<Option<Map<String, Value>>, HookError> {
    match read_json_object(path) {
        Ok(doc) => Ok(doc),
        Err(HookError::Json(_)) => Err(HookError::invalid_config(format!(
            "{} is not plain JSON (comments or trailing commas); add the aclp entry by hand",
            path.display()
        ))),
        Err(err) => Err(err),
    }
}

fn json_section(
    edit: &JsonEdit,
    doc: &Map<String, Value>,
) -> Result<Map<String, Value>, HookError> {
    match doc.get(&edit.section) {
        None => Ok(Map::new()),
        Some(Value::Object(map)) => Ok(map.clone()),
        Some(_) => Err(HookError::invalid_config(format!(
            "{} has a non-object \"{}\" field; fix it before installing",
            edit.path.display(),
            edit.section
        ))),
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

pub fn json_ready(edit: &JsonEdit) -> Result<bool, HookError> {
    let Some(doc) = read_plain_json(&edit.path)? else {
        return Ok(false);
    };
    let current = json_section(edit, &doc)?;
    let expected = Value::Object(edit.value.clone());
    Ok(current.get(&edit.key) == Some(&expected))
}

pub fn apply_json(edit: &JsonEdit, harness: &str) -> Result<Change, HookError> {
    let mut doc = read_plain_json(&edit.path)?.unwrap_or_default();
    let mut current = json_section(edit, &doc)?;
    let expected = Value::Object(edit.value.clone());
    if current.get(&edit.key) == Some(&expected) {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    }
    if let Some(existing) = current.get(&edit.key)
        && !owns_mcp_json(existing, harness)
    {
        return Err(HookError::invalid_config(format!(
            "{} already has {}.{} not managed by aclp; rename it before installing",
            edit.path.display(),
            edit.section,
            edit.key
        )));
    }
    current.insert(edit.key.clone(), expected);
    doc.insert(edit.section.clone(), Value::Object(current));
    write_json(&edit.path, &doc, 0o644)?;
    Ok(Change::new(edit.path.clone(), ChangeAction::Merge))
}

pub fn remove_json(edit: &JsonEdit, harness: &str) -> Result<Change, HookError> {
    let Some(mut doc) = read_plain_json(&edit.path)? else {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    };
    let mut current = json_section(edit, &doc)?;
    let owned = current
        .get(&edit.key)
        .is_some_and(|existing| owns_mcp_json(existing, harness));
    if !owned {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    }
    current.remove(&edit.key);
    if current.is_empty() {
        doc.remove(&edit.section);
    } else {
        doc.insert(edit.section.clone(), Value::Object(current));
    }
    write_json(&edit.path, &doc, 0o644)?;
    Ok(Change::new(edit.path.clone(), ChangeAction::Remove))
}

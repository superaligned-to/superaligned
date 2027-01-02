use std::path::PathBuf;

use serde_json::{Map, Value};

use crate::edits::{
    Change, ChangeAction, apply_block, apply_file, apply_json, apply_toml, apply_yaml_list,
    block_ready, file_ready, json_ready, owns_command, remove_block, remove_file, remove_json,
    remove_toml, remove_yaml_list, toml_ready, yaml_list_ready,
};
use crate::error::HookError;
use crate::files::{read_json_object, read_text, write_json_config};
use crate::types::{Edit, HooksEdit, Plan};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallStatus {
    pub installed: bool,
    pub partial: bool,
    pub missing: Vec<PathBuf>,
}

fn owns_handler(value: &Value, harness: &str) -> bool {
    value
        .as_object()
        .and_then(|obj| obj.get("command"))
        .and_then(Value::as_str)
        .is_some_and(|cmd| owns_command(cmd, harness))
}

fn strip_entry(entry: &Value, harness: &str) -> Option<Value> {
    if owns_handler(entry, harness) {
        return None;
    }
    let Some(obj) = entry.as_object() else {
        return Some(entry.clone());
    };
    let Some(hooks) = obj.get("hooks").and_then(Value::as_array) else {
        return Some(entry.clone());
    };
    let kept: Vec<Value> = hooks
        .iter()
        .filter(|h| !owns_handler(h, harness))
        .cloned()
        .collect();
    if kept.len() == hooks.len() {
        return Some(entry.clone());
    }
    if kept.is_empty() {
        return None;
    }
    let mut updated = obj.clone();
    updated.insert("hooks".to_owned(), Value::Array(kept));
    Some(Value::Object(updated))
}

fn entry_is_owned(entry: &Value, harness: &str) -> bool {
    match strip_entry(entry, harness) {
        None => true,
        Some(stripped) => &stripped != entry,
    }
}

fn hooks_of(edit: &HooksEdit, doc: &Map<String, Value>) -> Result<Map<String, Value>, HookError> {
    match &edit.root {
        None => Ok(doc.clone()),
        Some(root) => match doc.get(root) {
            None => Ok(Map::new()),
            Some(Value::Object(map)) => Ok(map.clone()),
            Some(_) => Err(HookError::invalid_config(format!(
                "{} has a non-object \"{root}\" field; fix it before installing",
                edit.path.display()
            ))),
        },
    }
}

fn with_hooks(
    edit: &HooksEdit,
    doc: &Map<String, Value>,
    hooks: Map<String, Value>,
) -> Map<String, Value> {
    let Some(root) = &edit.root else {
        return hooks;
    };
    let mut out = doc.clone();
    if hooks.is_empty() {
        out.remove(root);
    } else {
        out.insert(root.clone(), Value::Object(hooks));
    }
    out
}

fn strip_all(
    edit: &HooksEdit,
    harness: &str,
    hooks: &Map<String, Value>,
) -> Result<Map<String, Value>, HookError> {
    let mut out = Map::new();
    for (event, value) in hooks {
        let Some(entries) = value.as_array() else {
            if edit.entries.contains_key(event) {
                let root_name = edit.root.as_deref().unwrap_or("hooks");
                return Err(HookError::invalid_config(format!(
                    "{} {root_name}.{event} is not an array; fix it before installing",
                    edit.path.display()
                )));
            }
            out.insert(event.clone(), value.clone());
            continue;
        };
        let kept: Vec<Value> = entries
            .iter()
            .filter_map(|e| strip_entry(e, harness))
            .collect();
        if !kept.is_empty() || entries.is_empty() {
            out.insert(event.clone(), Value::Array(kept));
        }
    }
    Ok(out)
}

fn hooks_ready(edit: &HooksEdit, harness: &str) -> Result<bool, HookError> {
    let Some(doc) = read_json_object(&edit.path)? else {
        return Ok(false);
    };
    let hooks = hooks_of(edit, &doc)?;
    let extra_ok = edit.extra.keys().all(|k| doc.contains_key(k));
    if !extra_ok {
        return Ok(false);
    }
    for (event, expected) in &edit.entries {
        let Some(present) = hooks.get(event).and_then(Value::as_array) else {
            return Ok(false);
        };
        let owned: Vec<&Value> = present
            .iter()
            .filter(|e| entry_is_owned(e, harness))
            .collect();
        let expected_refs: Vec<&Value> = expected.iter().collect();
        if owned != expected_refs {
            return Ok(false);
        }
    }
    for (event, value) in &hooks {
        if edit.entries.contains_key(event) {
            continue;
        }
        if value
            .as_array()
            .is_some_and(|entries| entries.iter().any(|e| entry_is_owned(e, harness)))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn apply_hooks(edit: &HooksEdit, harness: &str) -> Result<Change, HookError> {
    if hooks_ready(edit, harness)? {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    }
    let doc = read_json_object(&edit.path)?.unwrap_or_default();
    let current = hooks_of(edit, &doc)?;
    let mut hooks = strip_all(edit, harness, &current)?;
    for (event, entries) in &edit.entries {
        let mut combined = hooks
            .get(event)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        combined.extend(entries.iter().cloned());
        hooks.insert(event.clone(), Value::Array(combined));
    }
    let mut merged = Map::new();
    for (k, v) in &edit.extra {
        if !doc.contains_key(k) {
            merged.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in with_hooks(edit, &doc, hooks) {
        merged.insert(k, v);
    }
    let backup = write_json_config(&edit.path, &merged, 0o777)?;
    Ok(Change::new(edit.path.clone(), ChangeAction::Merge).with_backup(backup))
}

fn remove_hooks(edit: &HooksEdit, harness: &str) -> Result<Change, HookError> {
    let Some(doc) = read_json_object(&edit.path)? else {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    };
    let before = hooks_of(edit, &doc)?;
    let after = strip_all(edit, harness, &before)?;
    if after == before {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    }
    let updated = with_hooks(edit, &doc, after);
    let backup = write_json_config(&edit.path, &updated, 0o777)?;
    Ok(Change::new(edit.path.clone(), ChangeAction::Remove).with_backup(backup))
}

fn apply_edit(edit: &Edit, harness: &str) -> Result<Change, HookError> {
    match edit {
        Edit::Hooks(e) => apply_hooks(e, harness),
        Edit::File(e) => apply_file(e, harness),
        Edit::Block(e) => apply_block(e, harness),
        Edit::Json(e) => apply_json(e, harness),
        Edit::Toml(e) => apply_toml(e, harness),
        Edit::YamlList(e) => apply_yaml_list(e),
    }
}

fn edit_ready(edit: &Edit, harness: &str) -> Result<bool, HookError> {
    match edit {
        Edit::Hooks(e) => hooks_ready(e, harness),
        Edit::File(e) => file_ready(e),
        Edit::Block(e) => block_ready(e, harness),
        Edit::Json(e) => json_ready(e),
        Edit::Toml(e) => toml_ready(e),
        Edit::YamlList(e) => yaml_list_ready(e),
    }
}

fn revert_edit(edit: &Edit, harness: &str) -> Result<Change, HookError> {
    match edit {
        Edit::Hooks(e) => remove_hooks(e, harness),
        Edit::File(e) => remove_file(e, harness),
        Edit::Block(e) => remove_block(e, harness),
        Edit::Json(e) => remove_json(e, harness),
        Edit::Toml(e) => remove_toml(e, harness),
        Edit::YamlList(e) => remove_yaml_list(e),
    }
}

fn validate_edit(edit: &Edit, harness: &str) -> Result<(), HookError> {
    match edit {
        Edit::Hooks(e) => {
            if let Some(doc) = read_json_object(&e.path)? {
                let current = hooks_of(e, &doc)?;
                let _ = strip_all(e, harness, &current)?;
            }
            Ok(())
        }
        Edit::Json(e) => {
            let _ = json_ready(e)?;
            Ok(())
        }
        Edit::Toml(e) => {
            let _ = toml_ready(e)?;
            Ok(())
        }
        Edit::YamlList(e) => {
            let _ = yaml_list_ready(e)?;
            Ok(())
        }
        Edit::File(e) => {
            let _ = read_text(&e.path)?;
            Ok(())
        }
        Edit::Block(e) => {
            let _ = read_text(&e.path)?;
            Ok(())
        }
    }
}

pub fn validate(plan: &Plan) -> Result<(), HookError> {
    let harness = plan.harness.as_str();
    for edit in &plan.edits {
        validate_edit(edit, harness)?;
    }
    Ok(())
}

pub fn install(plan: &Plan) -> Result<Vec<Change>, HookError> {
    validate(plan)?;
    let harness = plan.harness.as_str();
    let mut changes = Vec::with_capacity(plan.edits.len());
    for edit in &plan.edits {
        changes.push(apply_edit(edit, harness)?);
    }
    Ok(changes)
}

pub fn status(plan: &Plan) -> Result<InstallStatus, HookError> {
    let harness = plan.harness.as_str();
    let mut missing = Vec::new();
    for edit in &plan.edits {
        if !edit_ready(edit, harness)? {
            missing.push(edit.path().to_path_buf());
        }
    }
    let installed = missing.is_empty();
    let partial = !installed && missing.len() < plan.edits.len();
    Ok(InstallStatus {
        installed,
        partial,
        missing,
    })
}

pub fn uninstall(plan: &Plan) -> Result<Vec<Change>, HookError> {
    let harness = plan.harness.as_str();
    let mut changes = Vec::with_capacity(plan.edits.len());
    for edit in plan.edits.iter().rev() {
        changes.push(revert_edit(edit, harness)?);
    }
    Ok(changes)
}

fn redacted_json_preview(value: &Map<String, Value>) -> Value {
    let mut preview = value.clone();
    if let Some(Value::Object(cfg)) = preview.get_mut("config") {
        for secret_key in ["token", "aclpToken"] {
            if cfg.contains_key(secret_key) {
                cfg.insert(secret_key.to_owned(), Value::String("***".to_owned()));
            }
        }
    }
    Value::Object(preview)
}

#[must_use]
pub fn describe(plan: &Plan) -> Vec<String> {
    plan.edits
        .iter()
        .map(|edit| match edit {
            Edit::Hooks(e) => {
                let events: Vec<&str> = e.entries.keys().map(String::as_str).collect();
                format!(
                    "merge {} hooks into {}",
                    events.join(", "),
                    e.path.display()
                )
            }
            Edit::File(e) if e.content.is_empty() => format!("remove {}", e.path.display()),
            Edit::File(e) => format!("write {}", e.path.display()),
            Edit::Block(e) => format!(
                "add a managed block to {}:\n{}",
                e.path.display(),
                e.content.trim_end()
            ),
            Edit::Json(e) if e.value.is_empty() => {
                format!("remove {}.{} from {}", e.section, e.key, e.path.display())
            }
            Edit::Json(e) => format!(
                "set {}.{} in {} to {}",
                e.section,
                e.key,
                e.path.display(),
                redacted_json_preview(&e.value)
            ),
            Edit::Toml(e) => format!(
                "set [{}] in {} to {} {:?}",
                e.table.join("."),
                e.path.display(),
                e.command,
                e.args
            ),
            Edit::YamlList(e) => format!(
                "add {} to {}.{} in {}",
                e.item,
                e.section,
                e.key,
                e.path.display()
            ),
        })
        .collect()
}

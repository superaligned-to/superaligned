use std::path::Path;

use toml_edit::{Array, DocumentMut, Item, Table};

use crate::edits::{Change, ChangeAction, MANAGED, split_block};
use crate::error::HookError;
use crate::files::{read_text, remove_if_exists, write_atomic};
use crate::types::TomlEdit;

fn toml_args_of(table: &Table) -> Option<Vec<String>> {
    let arr = table.get("args")?.as_value()?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr.iter() {
        out.push(item.as_str()?.to_owned());
    }
    Some(out)
}

fn toml_command_of(table: &Table) -> Option<&str> {
    table.get("command")?.as_value()?.as_str()
}

fn owns_toml_table(table: &Table, harness: &str) -> bool {
    if let Some(args) = toml_args_of(table) {
        let has_mcp = args.iter().any(|a| a == "mcp");
        let has_harness = args.iter().any(|a| a == harness);
        if has_mcp && has_harness {
            return true;
        }
    }
    table
        .decor()
        .prefix()
        .and_then(|raw| raw.as_str())
        .is_some_and(|prefix| prefix.contains(MANAGED))
}

fn lookup_toml_table<'a>(doc: &'a DocumentMut, path: &[String]) -> Option<&'a Table> {
    let mut current = doc.as_table();
    for segment in path {
        current = current.get(segment)?.as_table()?;
    }
    Some(current)
}

fn parse_toml_doc(path: &Path, text: &str) -> Result<DocumentMut, HookError> {
    text.parse::<DocumentMut>()
        .map_err(|err| HookError::toml(format!("{}: {err}", path.display())))
}

fn strip_legacy_toml_block(text: &str, harness: &str) -> String {
    let parts = split_block("#", harness, text);
    if parts.current.is_some() {
        format!("{}{}", parts.before, parts.after)
    } else {
        text.to_owned()
    }
}

pub fn toml_ready(edit: &TomlEdit) -> Result<bool, HookError> {
    let Some(text) = read_text(&edit.path)? else {
        return Ok(false);
    };
    let doc = parse_toml_doc(&edit.path, &text)?;
    let Some(table) = lookup_toml_table(&doc, &edit.table) else {
        return Ok(false);
    };
    Ok(toml_command_of(table) == Some(edit.command.as_str())
        && toml_args_of(table).as_deref() == Some(edit.args.as_slice()))
}

pub fn apply_toml(edit: &TomlEdit, harness: &str) -> Result<Change, HookError> {
    let raw = read_text(&edit.path)?.unwrap_or_default();
    let stripped_legacy = strip_legacy_toml_block(&raw, harness);
    let mut doc = parse_toml_doc(&edit.path, &stripped_legacy)?;

    if let Some(existing) = lookup_toml_table(&doc, &edit.table) {
        if toml_command_of(existing) == Some(edit.command.as_str())
            && toml_args_of(existing).as_deref() == Some(edit.args.as_slice())
            && stripped_legacy == raw
        {
            return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
        }
        if !owns_toml_table(existing, harness) {
            return Err(HookError::invalid_config(format!(
                "{} already has [{}] not managed by aclp; rename it before installing",
                edit.path.display(),
                edit.table.join(".")
            )));
        }
    }

    let Some((leaf_key, parents)) = edit.table.split_last() else {
        return Err(HookError::validation("TOML table path cannot be empty"));
    };

    let mut cursor = doc.as_table_mut();
    for parent in parents {
        if !cursor.contains_key(parent) {
            let mut next = Table::new();
            next.set_implicit(true);
            cursor.insert(parent, Item::Table(next));
        }
        let item = cursor.get_mut(parent).ok_or_else(|| {
            HookError::toml(format!(
                "{}: missing TOML table {parent}",
                edit.path.display()
            ))
        })?;
        if !item.is_table() {
            return Err(HookError::invalid_config(format!(
                "{} has a non-table \"{parent}\" field; fix it before installing",
                edit.path.display()
            )));
        }
        cursor = item.as_table_mut().ok_or_else(|| {
            HookError::toml(format!(
                "{}: table {parent} is not mutable",
                edit.path.display()
            ))
        })?;
    }

    let mut leaf = Table::new();
    let prefix = if stripped_legacy.trim().is_empty() {
        format!("# {MANAGED} ({harness})\n")
    } else {
        format!("\n# {MANAGED} ({harness})\n")
    };
    leaf.decor_mut().set_prefix(prefix);
    leaf["command"] = toml_edit::value(edit.command.as_str());
    let mut arr = Array::new();
    for arg in &edit.args {
        arr.push(arg.as_str());
    }
    leaf["args"] = toml_edit::value(arr);
    cursor.insert(leaf_key, Item::Table(leaf));

    let mut rendered = doc.to_string();
    if !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    write_atomic(&edit.path, &rendered, 0o644)?;
    Ok(Change::new(edit.path.clone(), ChangeAction::Merge))
}

pub fn remove_toml(edit: &TomlEdit, harness: &str) -> Result<Change, HookError> {
    let Some(raw) = read_text(&edit.path)? else {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    };

    let parts = split_block("#", harness, &raw);
    if parts.current.is_some() {
        let rest = format!("{}{}", parts.before, parts.after);
        if rest.trim().is_empty() {
            remove_if_exists(&edit.path)?;
        } else {
            write_atomic(&edit.path, &rest, 0o644)?;
        }
        return Ok(Change::new(edit.path.clone(), ChangeAction::Remove));
    }

    let mut doc = parse_toml_doc(&edit.path, &raw)?;
    let owned = lookup_toml_table(&doc, &edit.table)
        .is_some_and(|existing| owns_toml_table(existing, harness));
    if !owned {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    }

    if remove_nested_table(doc.as_table_mut(), &edit.table) {
        let rendered = doc.to_string();
        if rendered.trim().is_empty() {
            remove_if_exists(&edit.path)?;
        } else {
            write_atomic(&edit.path, &rendered, 0o644)?;
        }
        return Ok(Change::new(edit.path.clone(), ChangeAction::Remove));
    }

    Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged))
}

fn remove_nested_table(table: &mut Table, path: &[String]) -> bool {
    let Some((first, rest)) = path.split_first() else {
        return false;
    };
    if rest.is_empty() {
        return table.remove(first).is_some();
    }
    let removed = match table.get_mut(first).and_then(Item::as_table_mut) {
        Some(child) => remove_nested_table(child, rest),
        None => false,
    };
    if removed {
        let empty = table
            .get(first)
            .and_then(Item::as_table)
            .is_some_and(Table::is_empty);
        if empty {
            table.remove(first);
        }
    }
    removed
}

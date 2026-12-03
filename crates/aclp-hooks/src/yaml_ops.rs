use crate::edits::{Change, ChangeAction};
use crate::error::HookError;
use crate::files::{read_text, remove_if_exists, write_atomic};
use crate::types::YamlListEdit;

fn leading_spaces(line: &str) -> usize {
    line.bytes().take_while(|&b| b == b' ').count()
}

fn is_blank_or_comment(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.is_empty() || trimmed.starts_with('#')
}

fn split_inline_comment(raw: &str) -> (&str, &str) {
    let bytes = raw.as_bytes();
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    for (idx, &b) in bytes.iter().enumerate() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if q == b'"' && b == b'\\' {
                escaped = true;
            } else if b == q {
                quote = None;
            }
        } else if b == b'\'' || b == b'"' {
            quote = Some(b);
        } else if b == b'#' && (idx == 0 || bytes[idx - 1].is_ascii_whitespace()) {
            return (raw[..idx].trim_end(), &raw[idx..]);
        }
    }
    (raw.trim_end(), "")
}

fn unquote_scalar(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    }
}

fn parse_mapping_key(line: &str) -> Option<(usize, &str, &str)> {
    if is_blank_or_comment(line) {
        return None;
    }
    let indent = leading_spaces(line);
    let rest = &line[indent..];
    if rest.starts_with('-') {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut quote: Option<u8> = None;
    for (idx, &b) in bytes.iter().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'\'' || b == b'"' {
            quote = Some(b);
        } else if b == b':' && (idx + 1 == bytes.len() || bytes[idx + 1].is_ascii_whitespace()) {
            let key = unquote_scalar(&rest[..idx]);
            let after = rest[idx + 1..].trim();
            return Some((indent, key, after));
        }
    }
    None
}

fn parse_flow_items(inner: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in inner.chars() {
        if let Some(q) = quote {
            current.push(ch);
            if escaped {
                escaped = false;
            } else if q == '"' && ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
        } else if ch == '\'' || ch == '"' {
            quote = Some(ch);
            current.push(ch);
        } else if ch == ',' {
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_owned());
            }
            current.clear();
        } else {
            current.push(ch);
        }
    }
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        out.push(trimmed.to_owned());
    }
    out
}

fn section_span(lines: &[String], section: &str) -> Option<(usize, usize, String)> {
    for (idx, line) in lines.iter().enumerate() {
        let Some((indent, key, after)) = parse_mapping_key(line) else {
            continue;
        };
        if indent != 0 || key != section {
            continue;
        }
        let mut end = lines.len();
        for (j, next) in lines.iter().enumerate().skip(idx + 1) {
            if !is_blank_or_comment(next) && leading_spaces(next) == 0 {
                end = j;
                break;
            }
        }
        return Some((idx, end, after.to_owned()));
    }
    None
}

fn find_child_key(
    lines: &[String],
    section_start: usize,
    section_end: usize,
    key: &str,
) -> Option<(usize, usize, String)> {
    let child_indent = lines
        .iter()
        .take(section_end)
        .skip(section_start + 1)
        .find(|line| !is_blank_or_comment(line))
        .map(|line| leading_spaces(line))?;
    for (idx, line) in lines
        .iter()
        .enumerate()
        .take(section_end)
        .skip(section_start + 1)
    {
        let Some((indent, k, after)) = parse_mapping_key(line) else {
            continue;
        };
        if indent == child_indent && k == key {
            return Some((idx, indent, after.to_owned()));
        }
    }
    None
}

fn parse_block_list_item(line: &str, min_indent: usize) -> Option<(usize, String)> {
    if is_blank_or_comment(line) {
        return None;
    }
    let indent = leading_spaces(line);
    if indent < min_indent {
        return None;
    }
    let rest = &line[indent..];
    let after_dash = if let Some(s) = rest.strip_prefix("- ") {
        s
    } else if let Some(s) = rest.strip_prefix("-\t") {
        s
    } else if rest == "-" {
        ""
    } else {
        return None;
    };
    let (clean, _) = split_inline_comment(after_dash);
    Some((indent, unquote_scalar(clean).to_owned()))
}

enum KeyState {
    Flow {
        line_idx: usize,
        indent: usize,
        items: Vec<String>,
        comment: String,
    },
    Block {
        line_idx: usize,
        indent: usize,
        item_indent: usize,
        entries: Vec<(usize, String)>,
        is_null: bool,
    },
}

fn inspect_key(
    edit: &YamlListEdit,
    lines: &[String],
    key_idx: usize,
    key_indent: usize,
    key_after: &str,
    section_end: usize,
) -> Result<KeyState, HookError> {
    let (clean, comment) = split_inline_comment(key_after);
    if clean.starts_with('[') && clean.ends_with(']') {
        let inner = &clean[1..clean.len() - 1];
        return Ok(KeyState::Flow {
            line_idx: key_idx,
            indent: key_indent,
            items: parse_flow_items(inner),
            comment: comment.to_owned(),
        });
    }
    if !clean.is_empty() && clean != "null" && clean != "~" {
        return Err(HookError::invalid_config(format!(
            "{} has a non-list {}.{} field; fix it before installing",
            edit.path.display(),
            edit.section,
            edit.key
        )));
    }
    let mut entries = Vec::new();
    let mut detected_indent: Option<usize> = None;
    for (idx, line) in lines.iter().enumerate().take(section_end).skip(key_idx + 1) {
        if is_blank_or_comment(line) {
            continue;
        }
        if let Some((item_indent, value)) = parse_block_list_item(line, key_indent) {
            if detected_indent.is_none() {
                detected_indent = Some(item_indent);
            }
            entries.push((idx, value));
        } else if leading_spaces(line) <= key_indent {
            break;
        } else {
            return Err(HookError::invalid_config(format!(
                "{} has a non-list {}.{} field; fix it before installing",
                edit.path.display(),
                edit.section,
                edit.key
            )));
        }
    }
    Ok(KeyState::Block {
        line_idx: key_idx,
        indent: key_indent,
        item_indent: detected_indent.unwrap_or(key_indent + 2),
        entries,
        is_null: !clean.is_empty(),
    })
}

fn validate_section_value(edit: &YamlListEdit, after: &str) -> Result<bool, HookError> {
    let (clean, _) = split_inline_comment(after);
    if clean.is_empty() {
        return Ok(false);
    }
    if clean == "{}" || clean == "null" || clean == "~" {
        return Ok(true);
    }
    Err(HookError::invalid_config(format!(
        "{} has a non-mapping \"{}\" field; fix it before installing",
        edit.path.display(),
        edit.section
    )))
}

fn render_lines(lines: &[String]) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

pub fn yaml_list_ready(edit: &YamlListEdit) -> Result<bool, HookError> {
    let Some(raw) = read_text(&edit.path)? else {
        return Ok(false);
    };
    let lines: Vec<String> = raw.lines().map(str::to_owned).collect();
    let Some((sec_start, sec_end, sec_after)) = section_span(&lines, &edit.section) else {
        return Ok(false);
    };
    validate_section_value(edit, &sec_after)?;
    let Some((key_idx, key_indent, key_after)) =
        find_child_key(&lines, sec_start, sec_end, &edit.key)
    else {
        return Ok(false);
    };
    match inspect_key(edit, &lines, key_idx, key_indent, &key_after, sec_end)? {
        KeyState::Flow { items, .. } => {
            Ok(items.iter().any(|item| unquote_scalar(item) == edit.item))
        }
        KeyState::Block { entries, .. } => Ok(entries.iter().any(|(_, val)| val == &edit.item)),
    }
}

pub fn apply_yaml_list(edit: &YamlListEdit) -> Result<Change, HookError> {
    if yaml_list_ready(edit)? {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    }
    let raw = read_text(&edit.path)?.unwrap_or_default();
    let mut lines: Vec<String> = raw.lines().map(str::to_owned).collect();

    if let Some((sec_start, sec_end, sec_after)) = section_span(&lines, &edit.section) {
        let replace_section_header = validate_section_value(edit, &sec_after)?;
        if let Some((key_idx, key_indent, key_after)) =
            find_child_key(&lines, sec_start, sec_end, &edit.key)
        {
            match inspect_key(edit, &lines, key_idx, key_indent, &key_after, sec_end)? {
                KeyState::Flow {
                    line_idx,
                    indent,
                    mut items,
                    comment,
                } => {
                    items.push(edit.item.clone());
                    let suffix = if comment.is_empty() {
                        String::new()
                    } else {
                        format!(" {comment}")
                    };
                    lines[line_idx] = format!(
                        "{}{}: [{}]{suffix}",
                        " ".repeat(indent),
                        edit.key,
                        items.join(", ")
                    );
                }
                KeyState::Block {
                    line_idx,
                    indent,
                    item_indent,
                    entries,
                    is_null,
                } => {
                    if is_null {
                        lines[line_idx] = format!("{}{}:", " ".repeat(indent), edit.key);
                    }
                    let insert_at = entries.last().map_or(line_idx + 1, |(i, _)| i + 1);
                    lines.insert(
                        insert_at,
                        format!("{}- {}", " ".repeat(item_indent), edit.item),
                    );
                }
            }
        } else {
            if replace_section_header {
                lines[sec_start] = format!("{}:", edit.section);
            }
            let child_indent = lines
                .iter()
                .take(sec_end)
                .skip(sec_start + 1)
                .find(|line| !is_blank_or_comment(line))
                .map_or(2, |line| leading_spaces(line));
            let last_content = lines
                .iter()
                .enumerate()
                .take(sec_end)
                .skip(sec_start + 1)
                .rev()
                .find(|(_, line)| !is_blank_or_comment(line))
                .map_or(sec_start, |(i, _)| i);
            let insert_at = last_content + 1;
            lines.insert(
                insert_at,
                format!("{}{}:", " ".repeat(child_indent), edit.key),
            );
            lines.insert(
                insert_at + 1,
                format!("{}- {}", " ".repeat(child_indent + 2), edit.item),
            );
        }
    } else {
        lines.push(format!("{}:", edit.section));
        lines.push(format!("  {}:", edit.key));
        lines.push(format!("    - {}", edit.item));
    }

    write_atomic(&edit.path, &render_lines(&lines), 0o644)?;
    Ok(Change::new(edit.path.clone(), ChangeAction::Merge))
}

pub fn remove_yaml_list(edit: &YamlListEdit) -> Result<Change, HookError> {
    let Some(raw) = read_text(&edit.path)? else {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    };
    let mut lines: Vec<String> = raw.lines().map(str::to_owned).collect();
    let Some((sec_start, sec_end, sec_after)) = section_span(&lines, &edit.section) else {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    };
    validate_section_value(edit, &sec_after)?;
    let Some((key_idx, key_indent, key_after)) =
        find_child_key(&lines, sec_start, sec_end, &edit.key)
    else {
        return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
    };

    match inspect_key(edit, &lines, key_idx, key_indent, &key_after, sec_end)? {
        KeyState::Flow {
            line_idx,
            indent,
            items,
            comment,
        } => {
            let kept: Vec<String> = items
                .into_iter()
                .filter(|item| unquote_scalar(item) != edit.item)
                .collect();
            let suffix = if comment.is_empty() {
                String::new()
            } else {
                format!(" {comment}")
            };
            let next_line = format!(
                "{}{}: [{}]{suffix}",
                " ".repeat(indent),
                edit.key,
                kept.join(", ")
            );
            if next_line == lines[line_idx] {
                return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
            }
            lines[line_idx] = next_line;
        }
        KeyState::Block {
            line_idx, entries, ..
        } => {
            let to_remove: Vec<usize> = entries
                .iter()
                .filter(|(_, val)| val == &edit.item)
                .map(|(idx, _)| *idx)
                .collect();
            if to_remove.is_empty() {
                return Ok(Change::new(edit.path.clone(), ChangeAction::Unchanged));
            }
            let all_removed = to_remove.len() == entries.len();
            for idx in to_remove.iter().rev() {
                lines.remove(*idx);
            }
            if all_removed {
                lines.remove(line_idx);
                if let Some((new_start, new_end, _)) = section_span(&lines, &edit.section) {
                    let has_children = lines
                        .iter()
                        .take(new_end)
                        .skip(new_start + 1)
                        .any(|l| !is_blank_or_comment(l));
                    if !has_children {
                        lines.remove(new_start);
                    }
                }
            }
        }
    }

    if lines.iter().all(|l| l.trim().is_empty()) {
        remove_if_exists(&edit.path)?;
    } else {
        write_atomic(&edit.path, &render_lines(&lines), 0o644)?;
    }
    Ok(Change::new(edit.path.clone(), ChangeAction::Remove))
}

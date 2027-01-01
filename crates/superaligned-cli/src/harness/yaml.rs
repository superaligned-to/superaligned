use std::fs;
use std::path::Path;

use serde_json::{Map, Value};

use super::install::{is_current_mcp_client, slot, write_atomic};
use super::plan::InstallError;

fn fail<T>(msg: String) -> Result<T, InstallError> {
    Err(InstallError(msg))
}

fn is_safe_bare_yaml(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "true" | "false" | "yes" | "no" | "on" | "off" | "null" | "~"
    ) {
        return false;
    }
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

fn format_yaml_scalar(v: &Value) -> String {
    match v {
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Null => "null".to_owned(),
        Value::String(s) if is_safe_bare_yaml(s) => s.clone(),
        Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_owned()),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn render_yaml_map(map: &Map<String, Value>, indent: usize, out: &mut Vec<String>) {
    let pad = " ".repeat(indent);
    for (k, v) in map {
        match v {
            Value::Object(child) => {
                if child.is_empty() {
                    out.push(format!("{pad}{k}: {{}}"));
                } else {
                    out.push(format!("{pad}{k}:"));
                    render_yaml_map(child, indent + 2, out);
                }
            }
            scalar => {
                out.push(format!("{pad}{k}: {}", format_yaml_scalar(scalar)));
            }
        }
    }
}

#[must_use]
pub fn render_yaml_doc(section: &str, name: &str, entry: &Value) -> String {
    let mut lines = vec![format!("{section}:")];
    render_yaml_entry(name, entry, 2, &mut lines);
    format!("{}\n", lines.join("\n"))
}

fn render_yaml_entry(name: &str, entry: &Value, indent: usize, out: &mut Vec<String>) {
    let pad = " ".repeat(indent);
    out.push(format!("{pad}{name}:"));
    if let Some(map) = entry.as_object() {
        render_yaml_map(map, indent + 2, out);
    }
}

fn indent_of(line: &str) -> usize {
    line.bytes().take_while(|b| *b == b' ').count()
}

fn is_blank_or_comment(line: &str) -> bool {
    let t = line.trim_start();
    t.is_empty() || t.starts_with('#')
}

fn parse_entry_value(lines: &[&str], _entry_indent: usize) -> Value {
    let Some(min_indent) = lines
        .iter()
        .filter(|l| !is_blank_or_comment(l))
        .map(|l| indent_of(l))
        .min()
    else {
        return Value::Object(Map::new());
    };
    let mut dedented = String::new();
    for line in lines {
        if is_blank_or_comment(line) {
            dedented.push('\n');
            continue;
        }
        dedented.push_str(&line[min_indent.min(line.len())..]);
        dedented.push('\n');
    }
    match serde_yaml_ng::from_str::<Value>(&dedented) {
        Ok(val @ Value::Object(_)) => val,
        _ => Value::Object(Map::new()),
    }
}

fn parse_mapping_key(trimmed: &str) -> Option<(&str, &str)> {
    if trimmed.starts_with('-') || trimmed.starts_with('#') {
        return None;
    }
    let (raw_key, rest) = trimmed.split_once(':')?;
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let key = raw_key.trim().trim_matches('"').trim_matches('\'');
    (!key.is_empty()).then_some((key, rest.trim()))
}

struct YamlSection {
    header: usize,
    end: usize,
    inline_empty: bool,
    entry_indent: usize,
    entries: Vec<YamlEntry>,
}

struct YamlEntry {
    key: String,
    start: usize,
    end: usize,
    value: Value,
}

fn find_section(
    lines: &[&str],
    section: &str,
    path: &str,
) -> Result<Option<YamlSection>, InstallError> {
    for (idx, line) in lines.iter().enumerate() {
        if is_blank_or_comment(line) || indent_of(line) != 0 {
            continue;
        }
        let Some((key, rest)) = parse_mapping_key(line) else {
            continue;
        };
        if key != section {
            continue;
        }
        let rest_no_comment = rest
            .split_once('#')
            .map_or(rest, |(before, _)| before)
            .trim();
        let inline_empty = rest_no_comment == "{}";
        if !rest_no_comment.is_empty() && !inline_empty {
            return fail(format!("{path}: {section} is not a YAML mapping"));
        }
        let mut raw_end = idx + 1;
        while raw_end < lines.len() {
            let l = lines[raw_end];
            if !is_blank_or_comment(l) && indent_of(l) == 0 {
                break;
            }
            raw_end += 1;
        }
        let mut end = raw_end;
        while end > idx + 1 && is_blank_or_comment(lines[end - 1]) {
            end -= 1;
        }
        let entry_indent = lines[idx + 1..end]
            .iter()
            .filter(|l| !is_blank_or_comment(l))
            .map(|l| indent_of(l))
            .min()
            .unwrap_or(2);
        let mut starts = Vec::new();
        for (offset, l) in lines[idx + 1..end].iter().enumerate() {
            if !is_blank_or_comment(l)
                && indent_of(l) == entry_indent
                && let Some((ek, _)) = parse_mapping_key(l.trim_start())
            {
                starts.push((ek.to_owned(), idx + 1 + offset));
            }
        }
        let mut entries = Vec::with_capacity(starts.len());
        for (i, (ek, start)) in starts.iter().enumerate() {
            let mut e_end = starts.get(i + 1).map_or(end, |(_, next)| *next);
            while e_end > start + 1 && is_blank_or_comment(lines[e_end - 1]) {
                e_end -= 1;
            }
            let value = parse_entry_value(&lines[start + 1..e_end], entry_indent);
            entries.push(YamlEntry {
                key: ek.clone(),
                start: *start,
                end: e_end,
                value,
            });
        }
        return Ok(Some(YamlSection {
            header: idx,
            end,
            inline_empty,
            entry_indent,
            entries,
        }));
    }
    Ok(None)
}

fn validate_yaml_root(raw: &str, path: &str) -> Result<(), InstallError> {
    if raw.trim().is_empty() {
        return Ok(());
    }
    let parsed: serde_yaml_ng::Value = serde_yaml_ng::from_str(raw).map_err(|e| {
        InstallError(format!(
            "{path} exists but is not valid YAML ({e}). Fix or move it before installing."
        ))
    })?;
    if !matches!(
        parsed,
        serde_yaml_ng::Value::Mapping(_) | serde_yaml_ng::Value::Null
    ) {
        return fail(format!(
            "{path} exists but is not a YAML mapping. Fix or move it before installing."
        ));
    }
    Ok(())
}

#[must_use]
pub fn registered_yaml(raw: &str, key: &[&str]) -> Vec<(String, Value)> {
    let Some(&section) = key.first() else {
        return Vec::new();
    };
    let lines: Vec<&str> = raw.lines().collect();
    let Ok(Some(sec)) = find_section(&lines, section, "") else {
        return Vec::new();
    };
    sec.entries
        .into_iter()
        .filter(|e| is_current_mcp_client(&e.key, &e.value))
        .map(|e| (e.key, e.value))
        .collect()
}

pub fn merge_yaml_doc(path: &str, incoming: &str, key: &[&str]) -> Result<String, InstallError> {
    let Some(&section) = key.first() else {
        return fail("planned YAML config has no section key".to_owned());
    };
    let inc_lines: Vec<&str> = incoming.lines().collect();
    let Some(inc_sec) = find_section(&inc_lines, section, path)? else {
        return fail("planned YAML config has no section to merge".to_owned());
    };
    let Some(inc_entry) = inc_sec.entries.first() else {
        return fail("planned YAML config has no entry to merge".to_owned());
    };
    let body_lines: Vec<&str> = inc_lines[inc_entry.start + 1..inc_entry.end].to_vec();
    let raw = match fs::read_to_string(path) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return fail(format!("{path} exists but cannot be read ({e})")),
    };
    validate_yaml_root(&raw, path)?;
    if raw.trim().is_empty() || raw.trim() == "{}" {
        return Ok(format!("{}\n", inc_lines.join("\n")));
    }
    let lines: Vec<&str> = raw.lines().collect();
    let Some(sec) = find_section(&lines, section, path)? else {
        let mut out: Vec<String> = lines.into_iter().map(str::to_owned).collect();
        out.push(format!("{section}:"));
        out.extend(reindent_entry(
            &inc_entry.key,
            &inc_entry.key,
            &body_lines,
            inc_sec.entry_indent,
            2,
        ));
        return Ok(format!("{}\n", out.join("\n")));
    };

    let existing_map: Map<String, Value> = sec
        .entries
        .iter()
        .map(|e| (e.key.clone(), e.value.clone()))
        .collect();
    let target = slot(&existing_map, &inc_entry.key);

    let mut out: Vec<String> = Vec::with_capacity(lines.len() + body_lines.len() + 4);
    out.extend(lines[..sec.header].iter().map(|l| (*l).to_owned()));
    if sec.inline_empty {
        out.push(format!("{section}:"));
    } else {
        out.push(lines[sec.header].to_owned());
    }

    let mut skip = vec![false; lines.len()];
    for e in &sec.entries {
        if is_current_mcp_client(&e.key, &e.value) {
            for flag in &mut skip[e.start..e.end] {
                *flag = true;
            }
        }
    }
    for (idx, line) in lines.iter().enumerate().take(sec.end).skip(sec.header + 1) {
        if !skip[idx] {
            out.push((*line).to_owned());
        }
    }
    out.extend(reindent_entry(
        &inc_entry.key,
        &target,
        &body_lines,
        inc_sec.entry_indent,
        sec.entry_indent,
    ));
    out.extend(lines[sec.end..].iter().map(|l| (*l).to_owned()));
    Ok(format!("{}\n", out.join("\n")))
}

fn reindent_entry(
    original_name: &str,
    target_name: &str,
    body_lines: &[&str],
    from_indent: usize,
    to_indent: usize,
) -> Vec<String> {
    let mut out = Vec::with_capacity(body_lines.len() + 1);
    out.push(format!("{}{target_name}:", " ".repeat(to_indent)));
    for line in body_lines {
        let cur = indent_of(line);
        let rel = cur.saturating_sub(from_indent);
        let trimmed = line.trim_start();
        let adjusted = if original_name != target_name
            && rel == 2
            && trimmed == format!("name: {original_name}")
        {
            format!("name: {target_name}")
        } else {
            trimmed.to_owned()
        };
        out.push(format!("{}{adjusted}", " ".repeat(to_indent + rel)));
    }
    out
}

pub fn remove_yaml_at(
    path: &str,
    key: &[&str],
    remove_if_empty: bool,
) -> Result<bool, InstallError> {
    let Some(&section) = key.first() else {
        return Ok(false);
    };
    let raw = match fs::read_to_string(path) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return fail(format!("{path} exists but cannot be read ({e})")),
    };
    if raw.trim().is_empty() {
        return Ok(false);
    }
    validate_yaml_root(&raw, path)?;
    let lines: Vec<&str> = raw.lines().collect();
    let Some(sec) = find_section(&lines, section, path)? else {
        return Ok(false);
    };
    let mut skip = vec![false; lines.len()];
    let mut removed_any = false;
    let mut remaining_entries = 0usize;
    for e in &sec.entries {
        if is_current_mcp_client(&e.key, &e.value) {
            removed_any = true;
            for flag in &mut skip[e.start..e.end] {
                *flag = true;
            }
        } else {
            remaining_entries += 1;
        }
    }
    if !removed_any {
        return Ok(false);
    }
    if remaining_entries == 0 {
        skip[sec.header] = true;
    }
    let kept: Vec<&str> = lines
        .into_iter()
        .enumerate()
        .filter(|(idx, _)| !skip[*idx])
        .map(|(_, l)| l)
        .collect();
    let body = if kept.iter().all(|l| l.trim().is_empty()) {
        String::new()
    } else {
        format!("{}\n", kept.join("\n"))
    };
    if remove_if_empty && body.trim().is_empty() {
        fs::remove_file(path).map_err(|e| InstallError(format!("{path}: {e}")))?;
        return Ok(true);
    }
    let mode = crate::platform::mode(Path::new(path)).unwrap_or(0o600);
    write_atomic(path, &body, mode)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn yaml_merge_and_remove_preserve_siblings_and_handle_collisions() {
        let dir = std::env::temp_dir().join(format!("sa-yaml-{}", uuid::Uuid::new_v4()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("config.yaml");
        let p = path.to_string_lossy().into_owned();

        let initial = "# Goose config\nGOOSE_PROVIDER: anthropic\nextensions:\n  developer:\n    enabled: true\n    name: developer\n    type: builtin\n  bfm:\n    enabled: true\n    name: bfm\n    type: streamable_http\n    uri: \"http://127.0.0.1:8787/mcp\"\nTELEMETRY: false\n";
        fs::write(&path, initial).unwrap_or_else(|e| panic!("{e}"));

        let entry = json!({
            "enabled": true,
            "name": "superaligned",
            "type": "streamable_http",
            "uri": "http://127.0.0.1:8787/mcp"
        });
        let entry_doc = render_yaml_doc("extensions", "superaligned", &entry);
        let merged =
            merge_yaml_doc(&p, &entry_doc, &["extensions"]).unwrap_or_else(|e| panic!("{e}"));
        assert!(merged.contains("# Goose config\nGOOSE_PROVIDER: anthropic\n"));
        assert!(merged.contains("  developer:\n"));
        assert!(merged.contains("  superaligned:\n"));
        assert!(!merged.contains("  bfm:\n"), "{merged}");
        assert!(merged.contains("TELEMETRY: false\n"));
        assert_eq!(
            registered_yaml(&merged, &["extensions"]),
            vec![("superaligned".to_owned(), entry.clone())]
        );

        fs::write(&path, &merged).unwrap_or_else(|e| panic!("{e}"));
        let again =
            merge_yaml_doc(&p, &entry_doc, &["extensions"]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(again, merged);

        let removed = remove_yaml_at(&p, &["extensions"], true).unwrap_or_else(|e| panic!("{e}"));
        assert!(removed);
        let after = fs::read_to_string(&path).unwrap_or_default();
        assert!(after.contains("  developer:\n"), "{after}");
        assert!(!after.contains("  superaligned:\n"), "{after}");
        assert!(after.contains("TELEMETRY: false\n"), "{after}");

        let collision = "extensions:\n  superaligned:\n    cmd: /usr/bin/other\n    type: stdio\n";
        fs::write(&path, collision).unwrap_or_else(|e| panic!("{e}"));
        let merged_col =
            merge_yaml_doc(&p, &entry_doc, &["extensions"]).unwrap_or_else(|e| panic!("{e}"));
        assert!(merged_col.contains("cmd: /usr/bin/other"), "{merged_col}");
        assert!(
            merged_col.contains("  superaligned-local:\n"),
            "{merged_col}"
        );

        let auth_entry = json!({
            "enabled": true,
            "headers": {"Authorization": "Bearer tok_1"},
            "name": "superaligned",
            "type": "streamable_http",
            "uri": "http://127.0.0.1:8787/mcp"
        });
        let doc = render_yaml_doc("extensions", "superaligned", &auth_entry);
        let merged_doc =
            merge_yaml_doc(&p, &doc, &["extensions"]).unwrap_or_else(|e| panic!("{e}"));
        assert!(
            merged_doc.contains("Authorization: \"Bearer tok_1\""),
            "{merged_doc}"
        );
        assert!(
            merged_doc.contains("name: superaligned-local"),
            "{merged_doc}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_yaml_is_rejected_without_mutating_file() {
        let dir = std::env::temp_dir().join(format!("sa-yaml-corrupt-{}", uuid::Uuid::new_v4()));
        let _ = fs::create_dir_all(&dir);
        let entry = json!({"url": "http://127.0.0.1:8787/mcp"});

        for (label, section, bad) in [
            (
                "tab-indent",
                "extensions",
                "ok: true\nextensions:\n\tbad: 1\n",
            ),
            (
                "unclosed-flow",
                "mcp_servers",
                "model: gpt-5\nmcp_servers: [unclosed\n",
            ),
            (
                "broken-syntax",
                "extensions",
                "ok: true\n  bad: [a, b\nfoo: : :\n",
            ),
            ("sequence-root", "mcp_servers", "- item1\n- item2\n"),
        ] {
            let path = dir.join(format!("{label}.yaml"));
            let p = path.to_string_lossy().into_owned();
            fs::write(&path, bad).unwrap_or_else(|e| panic!("{e}"));
            let incoming = render_yaml_doc(section, "superaligned", &entry);
            let err = match merge_yaml_doc(&p, &incoming, &[section]) {
                Ok(v) => panic!("{label} should have failed, got:\n{v}"),
                Err(e) => e.0,
            };
            assert!(err.contains(&p), "{label}: missing path in {err}");
            assert_eq!(
                fs::read_to_string(&path).unwrap_or_default(),
                bad,
                "{label}: file was mutated"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn yaml_parses_flow_and_block_sequences_for_bridged_goose_and_hermes() {
        let dir = std::env::temp_dir().join(format!("sa-yaml-bridge-{}", uuid::Uuid::new_v4()));
        let _ = fs::create_dir_all(&dir);

        let goose_entry = json!({
            "enabled": true,
            "name": "superaligned",
            "type": "stdio",
            "cmd": "/usr/local/bin/superaligned",
            "args": ["mcp", "goose"]
        });
        let hermes_entry = json!({
            "command": "/usr/local/bin/superaligned",
            "args": ["mcp", "hermes"]
        });

        for (harness, section, entry, variants) in [
            (
                "goose",
                "extensions",
                goose_entry,
                vec![
                    "extensions:\n  superaligned:\n    enabled: true\n    name: superaligned\n    type: stdio\n    cmd: \"/usr/local/bin/superaligned\"\n    args: [mcp, goose] # flow\n".to_owned(),
                    "extensions:\n  superaligned:\n    enabled: true\n    name: superaligned\n    type: stdio\n    cmd: \"/usr/local/bin/superaligned\"\n    args:\n      - mcp\n      - goose\n".to_owned(),
                ],
            ),
            (
                "hermes",
                "mcp_servers",
                hermes_entry,
                vec![
                    "mcp_servers:\n  superaligned:\n    command: \"/usr/local/bin/superaligned\"\n    args: [mcp, hermes] # flow\n".to_owned(),
                    "mcp_servers:\n  superaligned:\n    command: \"/usr/local/bin/superaligned\"\n    args:\n      - mcp\n      - hermes\n".to_owned(),
                ],
            ),
        ] {
            let rendered = render_yaml_doc(section, "superaligned", &entry);
            let mut all_variants = vec![rendered.clone()];
            all_variants.extend(variants);

            for (idx, doc) in all_variants.iter().enumerate() {
                let path = dir.join(format!("{harness}-{idx}.yaml"));
                let p = path.to_string_lossy().into_owned();
                fs::write(&path, doc).unwrap_or_else(|e| panic!("{e}"));

                let parsed = registered_yaml(doc, &[section]);
                assert_eq!(parsed.len(), 1, "{harness}-{idx}: {doc}");
                assert_eq!(parsed[0].0, "superaligned");
                assert_eq!(parsed[0].1, entry, "{harness}-{idx}");
                assert!(
                    crate::harness::install::reaches_cloud_in_raw(
                        harness,
                        doc,
                        "https://platform.superaligned.to"
                    ),
                    "{harness}-{idx}: {doc}"
                );

                let merged =
                    merge_yaml_doc(&p, &rendered, &[section]).unwrap_or_else(|e| panic!("{e}"));
                assert_eq!(
                    merged.matches("superaligned:").count(),
                    1,
                    "{harness}-{idx}: {merged}"
                );

                let removed = remove_yaml_at(&p, &[section], true).unwrap_or_else(|e| panic!("{e}"));
                assert!(removed, "{harness}-{idx}");
                assert!(!path.exists(), "{harness}-{idx}");
            }
        }

        let _ = fs::remove_dir_all(&dir);
    }
}

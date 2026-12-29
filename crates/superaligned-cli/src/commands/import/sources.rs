use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use super::{
    DiscoveryOutcome, ImportItem, ItemKind, canonical_string, collect_markdown_in_dir, expand_path,
    sha256_hex,
};

fn split_frontmatter(raw: &str) -> (Option<&str>, &str) {
    let trimmed = raw.trim_start_matches('\u{feff}');
    if let Some(rest) = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))
        && let Some(end) = rest.find("\n---")
    {
        let fm = &rest[..end];
        let after = &rest[end + 4..];
        return (Some(fm), after.trim_start_matches(['\r', '\n']));
    }
    (None, trimmed)
}

fn strip_frontmatter(raw: &str) -> &str {
    split_frontmatter(raw).1
}

fn push_doc(
    source_tag: &str,
    path: &Path,
    text: &str,
    workspace: Option<String>,
    category: &'static str,
    seen: &mut BTreeSet<String>,
    out: &mut DiscoveryOutcome,
) {
    let cleaned = text.trim();
    if cleaned.is_empty() {
        return;
    }
    let canon = canonical_string(path);
    if !seen.insert(canon.clone()) {
        return;
    }
    let hash = sha256_hex(cleaned);
    let prefix = &hash[..hash.len().min(16)];
    out.items.push(ImportItem {
        kind: ItemKind::Doc,
        source_key: format!("{source_tag}:{canon}"),
        display_path: path.display().to_string(),
        session_key: format!("import:{source_tag}:{prefix}"),
        document_ref: Some(format!("{source_tag}:{canon}")),
        workspace,
        category,
        text: cleaned.to_owned(),
        sha256: hash,
        turn_count: None,
        db: None,
    });
}

fn push_doc_file(
    source_tag: &str,
    path: &Path,
    workspace: Option<String>,
    seen: &mut BTreeSet<String>,
    out: &mut DiscoveryOutcome,
) {
    if !path.is_file() {
        return;
    }
    let raw = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => {
            out.warnings
                .push(format!("could not read {}: {e}", path.display()));
            return;
        }
    };
    let cleaned = strip_frontmatter(&raw);
    push_doc(source_tag, path, cleaned, workspace, "fact", seen, out);
}

fn unquote_yaml_scalar(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        return trimmed[1..trimmed.len() - 1].trim();
    }
    trimmed
}

fn extract_frontmatter_type(frontmatter: Option<&str>) -> Option<String> {
    let fm = frontmatter?;
    let mut in_metadata = false;
    let mut nested_type: Option<String> = None;

    for raw_line in fm.lines() {
        let line = raw_line.trim_end();
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len().saturating_sub(line.trim_start().len());
        if indent == 0 {
            in_metadata = trimmed == "metadata:";
            if let Some(rest) = trimmed.strip_prefix("type:") {
                let val = unquote_yaml_scalar(rest);
                if !val.is_empty() {
                    return Some(val.to_ascii_lowercase());
                }
            }
        } else if in_metadata
            && nested_type.is_none()
            && let Some(rest) = trimmed.strip_prefix("type:")
        {
            let val = unquote_yaml_scalar(rest);
            if !val.is_empty() {
                nested_type = Some(val.to_ascii_lowercase());
            }
        }
    }

    nested_type
}

fn claude_memory_category(frontmatter_type: Option<&str>) -> &'static str {
    match frontmatter_type {
        Some("user") => "preference",
        Some("feedback") => "correction",
        Some("project") => "decision",
        _ => "fact",
    }
}

fn strip_list_marker(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))
    {
        return Some(rest.trim_start());
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 {
        let after = &trimmed[digits..];
        if let Some(rest) = after
            .strip_prefix(". ")
            .or_else(|| after.strip_prefix(") "))
        {
            return Some(rest.trim_start());
        }
    }
    None
}

fn is_markdown_topic_index_line(line: &str) -> bool {
    let Some(rest) = strip_list_marker(line) else {
        return false;
    };
    let Some(after_open) = rest.strip_prefix('[') else {
        return false;
    };
    let Some(mid) = after_open.find("](") else {
        return false;
    };
    let after_mid = &after_open[mid + 2..];
    let Some(close) = after_mid.find(')') else {
        return false;
    };
    let raw_target = after_mid[..close].trim();
    let target = raw_target
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(raw_target)
        .split('#')
        .next()
        .unwrap_or("")
        .trim();
    if target.is_empty() || target.starts_with("http://") || target.starts_with("https://") {
        return false;
    }
    target
        .rsplit('.')
        .next()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
}

fn strip_memory_index_lines(body: &str) -> String {
    let kept: Vec<&str> = body
        .lines()
        .filter(|line| !is_markdown_topic_index_line(line))
        .collect();
    let has_content = kept.iter().any(|line| {
        let t = line.trim();
        !t.is_empty() && !t.starts_with('#')
    });
    if !has_content {
        return String::new();
    }
    kept.join("\n").trim().to_owned()
}

fn cwd_from_session_jsonl(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if let Some(cwd) = val
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(cwd.to_owned());
        }
    }
    None
}

fn workspace_for_claude_project(project_dir: &Path) -> String {
    if let Ok(entries) = std::fs::read_dir(project_dir) {
        let mut transcripts: Vec<(SystemTime, PathBuf)> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"))
            })
            .map(|p| {
                let mtime = p
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                (mtime, p)
            })
            .collect();
        transcripts.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        for (_, path) in transcripts {
            if let Some(cwd) = cwd_from_session_jsonl(&path) {
                return cwd;
            }
        }
    }
    let encoded = project_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    encoded.replace('-', "/")
}

const IN_ACCOUNT: &str =
    "Claude Code may keep its memory in your Claude account, where this import cannot read it";

pub fn discover_claude_memory(home: &str) -> Result<DiscoveryOutcome, String> {
    let projects_dir = Path::new(home).join(".claude").join("projects");
    if !projects_dir.is_dir() {
        return Err(format!(
            "Claude Code projects directory not found: {}; {IN_ACCOUNT}",
            projects_dir.display()
        ));
    }

    let mut project_dirs: Vec<PathBuf> = std::fs::read_dir(&projects_dir)
        .map_err(|e| format!("could not read {}: {e}", projects_dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    project_dirs.sort();

    let mut out = DiscoveryOutcome::default();
    let mut seen = BTreeSet::new();

    for project_dir in project_dirs {
        let mut files = Vec::new();
        collect_markdown_in_dir(&project_dir, &mut files);
        if files.is_empty() {
            continue;
        }
        let workspace = Some(workspace_for_claude_project(&project_dir));

        for file in files {
            let raw = match std::fs::read_to_string(&file) {
                Ok(text) => text,
                Err(e) => {
                    out.warnings
                        .push(format!("could not read {}: {e}", file.display()));
                    continue;
                }
            };
            let (frontmatter, body) = split_frontmatter(&raw);
            let fm_type = extract_frontmatter_type(frontmatter);
            let category = claude_memory_category(fm_type.as_deref());
            let is_index = file
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("MEMORY.md"));
            let processed = if is_index {
                strip_memory_index_lines(body)
            } else {
                body.trim().to_owned()
            };
            push_doc(
                "claude-memory",
                &file,
                &processed,
                workspace.clone(),
                category,
                &mut seen,
                &mut out,
            );
        }
    }

    if out.items.is_empty() {
        return Err(format!("no Claude Code memory files found; {IN_ACCOUNT}"));
    }

    Ok(out)
}

fn collect_ext_recursive(root: &Path, exts: &[&str], skip_dirs: &[&str], out: &mut Vec<PathBuf>) {
    if root.is_file() {
        out.push(root.to_path_buf());
        return;
    }
    if !root.is_dir() {
        return;
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        children.sort();
        for p in children {
            if p.is_dir() {
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                if skip_dirs.iter().any(|skip| skip.eq_ignore_ascii_case(name)) {
                    continue;
                }
                stack.push(p);
            } else if p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| exts.iter().any(|want| e.eq_ignore_ascii_case(want)))
            {
                out.push(p);
            }
        }
    }
}

pub fn discover_markdown_source(
    source_tag: &str,
    explicit_paths: &[String],
    cwd: &str,
    home: &str,
) -> Result<DiscoveryOutcome, String> {
    let cwd_path = Path::new(cwd);
    let ws = Some(canonical_string(cwd_path));
    let mut candidates: Vec<PathBuf> = Vec::new();

    if explicit_paths.is_empty() {
        match source_tag {
            "claude-md" => {
                for p in [
                    cwd_path.join("CLAUDE.md"),
                    cwd_path.join(".claude").join("CLAUDE.md"),
                    Path::new(home).join(".claude").join("CLAUDE.md"),
                ] {
                    if p.is_file() {
                        candidates.push(p);
                    }
                }
            }
            "agents-md" => {
                for p in [
                    cwd_path.join("AGENTS.md"),
                    Path::new(home).join(".agents").join("AGENTS.md"),
                ] {
                    if p.is_file() {
                        candidates.push(p);
                    }
                }
            }
            "cursor-rules" => {
                let legacy = cwd_path.join(".cursorrules");
                if legacy.is_file() {
                    candidates.push(legacy);
                }
                collect_ext_recursive(
                    &cwd_path.join(".cursor").join("rules"),
                    &["mdc", "md"],
                    &[".git", "node_modules"],
                    &mut candidates,
                );
            }
            "skill-md" => {
                let direct = cwd_path.join("SKILL.md");
                if direct.is_file() {
                    candidates.push(direct);
                }
                for dir in [
                    cwd_path.join("skills"),
                    cwd_path.join(".agents").join("skills"),
                    Path::new(home).join(".agents").join("skills"),
                ] {
                    let mut md_files = Vec::new();
                    collect_ext_recursive(&dir, &["md"], &[".git", "node_modules"], &mut md_files);
                    for f in md_files {
                        if f.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.eq_ignore_ascii_case("SKILL.md"))
                        {
                            candidates.push(f);
                        }
                    }
                }
            }
            _ => {}
        }
    } else {
        let exts: &[&str] = if source_tag == "cursor-rules" {
            &["mdc", "md"]
        } else {
            &["md", "txt"]
        };
        for raw in explicit_paths {
            let p = expand_path(raw, home, cwd_path);
            if !p.exists() {
                return Err(format!("path not found: {}", p.display()));
            }
            if p.is_dir() {
                collect_ext_recursive(
                    &p,
                    exts,
                    &[".git", ".obsidian", ".trash", "node_modules", "target"],
                    &mut candidates,
                );
            } else {
                candidates.push(p);
            }
        }
    }

    if candidates.is_empty() {
        return Err(format!(
            "no {source_tag} files found; pass an explicit file or directory path"
        ));
    }

    let mut out = DiscoveryOutcome::default();
    let mut seen = BTreeSet::new();
    for path in candidates {
        push_doc_file(source_tag, &path, ws.clone(), &mut seen, &mut out);
    }
    Ok(out)
}

pub fn discover_obsidian(
    explicit_paths: &[String],
    cwd: &str,
    home: &str,
) -> Result<DiscoveryOutcome, String> {
    if explicit_paths.is_empty() {
        return Err(
            "missing Obsidian vault directory (e.g. `superaligned import obsidian ~/Vault`)"
                .to_owned(),
        );
    }
    let cwd_path = Path::new(cwd);
    let mut out = DiscoveryOutcome::default();
    let mut seen = BTreeSet::new();

    for raw in explicit_paths {
        let root = expand_path(raw, home, cwd_path);
        if !root.exists() {
            return Err(format!("Obsidian vault path not found: {}", root.display()));
        }
        let ws = Some(canonical_string(&root));
        let mut files = Vec::new();
        collect_ext_recursive(
            &root,
            &["md"],
            &[".obsidian", ".trash", ".git", "node_modules"],
            &mut files,
        );
        for f in files {
            push_doc_file("obsidian", &f, ws.clone(), &mut seen, &mut out);
        }
    }
    Ok(out)
}

fn format_turns(title: &str, turns: &[(String, String)]) -> String {
    let mut buf = String::new();
    if !title.trim().is_empty() {
        buf.push_str("# ");
        buf.push_str(title.trim());
        buf.push_str("\n\n");
    }
    for (role, text) in turns {
        buf.push_str(role);
        buf.push_str(": ");
        buf.push_str(text.trim());
        buf.push_str("\n\n");
    }
    buf.trim().to_owned()
}

pub fn discover_chatgpt_export(
    explicit_paths: &[String],
    cwd: &str,
    home: &str,
) -> Result<DiscoveryOutcome, String> {
    if explicit_paths.is_empty() {
        return Err("missing ChatGPT conversations.json path (e.g. `superaligned import chatgpt ./conversations.json`)".to_owned());
    }
    let cwd_path = Path::new(cwd);
    let mut out = DiscoveryOutcome::default();
    let mut seen = BTreeSet::new();

    for raw in explicit_paths {
        let p = expand_path(raw, home, cwd_path);
        let file_path = if p.is_dir() {
            p.join("conversations.json")
        } else {
            p
        };
        let raw_json = std::fs::read_to_string(&file_path)
            .map_err(|e| format!("could not read {}: {e}", file_path.display()))?;
        let parsed: Value = serde_json::from_str(&raw_json).map_err(|e| {
            format!(
                "invalid ChatGPT export JSON in {}: {e}",
                file_path.display()
            )
        })?;
        let Some(conversations) = parsed.as_array() else {
            return Err(format!(
                "expected top-level JSON array of conversations in {}",
                file_path.display()
            ));
        };

        for (idx, conv) in conversations.iter().enumerate() {
            let Some(obj) = conv.as_object() else {
                continue;
            };
            let conv_id = obj
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("conv-{idx}"));
            let title = obj
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("ChatGPT conversation");
            let Some(mapping) = obj.get("mapping").and_then(Value::as_object) else {
                continue;
            };
            let mut dated_turns: Vec<(f64, String, String)> = Vec::new();
            for node in mapping.values() {
                let Some(msg_val) = node.get("message") else {
                    continue;
                };
                if !msg_val.is_object() {
                    continue;
                }
                let role = msg_val
                    .pointer("/author/role")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if role != "user" && role != "assistant" {
                    continue;
                }
                let parts = msg_val
                    .pointer("/content/parts")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                if parts.is_empty() {
                    continue;
                }
                let ts = msg_val
                    .get("create_time")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                dated_turns.push((ts, role.to_owned(), parts));
            }
            dated_turns.sort_by(|a, b| a.0.total_cmp(&b.0));
            let turns: Vec<(String, String)> = dated_turns
                .into_iter()
                .map(|(_, role, text)| (role, text))
                .collect();
            if turns.is_empty() {
                continue;
            }
            let text = format_turns(title, &turns);
            let source_key = format!("chatgpt:{conv_id}");
            if !seen.insert(source_key.clone()) {
                continue;
            }
            let hash = sha256_hex(&text);
            out.items.push(ImportItem {
                kind: ItemKind::Session,
                source_key,
                display_path: format!("chatgpt:{title}"),
                session_key: format!("import:chatgpt:{conv_id}"),
                document_ref: Some(format!("chatgpt:{conv_id}")),
                workspace: None,
                category: "fact",
                text,
                sha256: hash,
                turn_count: Some(turns.len()),
                db: None,
            });
        }
    }
    Ok(out)
}

pub fn discover_claude_export(
    explicit_paths: &[String],
    cwd: &str,
    home: &str,
) -> Result<DiscoveryOutcome, String> {
    if explicit_paths.is_empty() {
        return Err("missing Claude export JSON path (e.g. `superaligned import claude ./conversations.json`)".to_owned());
    }
    let cwd_path = Path::new(cwd);
    let mut out = DiscoveryOutcome::default();
    let mut seen = BTreeSet::new();

    for raw in explicit_paths {
        let p = expand_path(raw, home, cwd_path);
        let file_path = if p.is_dir() {
            p.join("conversations.json")
        } else {
            p
        };
        let raw_json = std::fs::read_to_string(&file_path)
            .map_err(|e| format!("could not read {}: {e}", file_path.display()))?;
        let parsed: Value = serde_json::from_str(&raw_json)
            .map_err(|e| format!("invalid Claude export JSON in {}: {e}", file_path.display()))?;
        let Some(conversations) = parsed.as_array() else {
            return Err(format!(
                "expected top-level JSON array of conversations in {}",
                file_path.display()
            ));
        };

        for (idx, conv) in conversations.iter().enumerate() {
            let Some(obj) = conv.as_object() else {
                continue;
            };
            let conv_id = obj
                .get("uuid")
                .or_else(|| obj.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("claude-{idx}"));
            let title = obj
                .get("name")
                .or_else(|| obj.get("title"))
                .and_then(Value::as_str)
                .unwrap_or("Claude conversation");
            let Some(messages) = obj.get("chat_messages").and_then(Value::as_array) else {
                continue;
            };
            let mut turns: Vec<(String, String)> = Vec::new();
            for msg in messages {
                let Some(m) = msg.as_object() else {
                    continue;
                };
                let sender = m
                    .get("sender")
                    .or_else(|| m.get("role"))
                    .and_then(Value::as_str)
                    .unwrap_or("user");
                let text = m
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        m.get("content").and_then(Value::as_array).map(|arr| {
                            arr.iter()
                                .filter_map(|part| part.get("text").and_then(Value::as_str))
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                    })
                    .unwrap_or_default();
                if text.is_empty() {
                    continue;
                }
                let role = if sender == "human" { "user" } else { sender };
                turns.push((role.to_owned(), text));
            }
            if turns.is_empty() {
                continue;
            }
            let text = format_turns(title, &turns);
            let source_key = format!("claude:{conv_id}");
            if !seen.insert(source_key.clone()) {
                continue;
            }
            let hash = sha256_hex(&text);
            out.items.push(ImportItem {
                kind: ItemKind::Session,
                source_key,
                display_path: format!("claude:{title}"),
                session_key: format!("import:claude:{conv_id}"),
                document_ref: Some(format!("claude:{conv_id}")),
                workspace: None,
                category: "fact",
                text,
                sha256: hash,
                turn_count: Some(turns.len()),
                db: None,
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sa-import-src-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn discovers_claude_md_cursor_rules_obsidian_chatgpt_and_claude_exports() {
        let root = tmp_dir("all");
        let home = root.join("home");
        let _ = std::fs::create_dir_all(root.join(".cursor/rules"));
        let _ = std::fs::create_dir_all(root.join("vault/.obsidian"));
        let _ = std::fs::create_dir_all(&home);

        std::fs::write(
            root.join("CLAUDE.md"),
            "# Team Rules\n- Always run cargo test.\n",
        )
        .unwrap();
        std::fs::write(
            root.join("AGENTS.md"),
            "# Agent Rules\n- Keep diffs small.\n",
        )
        .unwrap();
        std::fs::write(
            root.join(".cursor/rules/rust.mdc"),
            "---\ndescription: Rust rules\n---\nNever use unwrap in prod.\n",
        )
        .unwrap();
        std::fs::write(
            root.join("vault/note.md"),
            "---\ntags: [arch]\n---\nUse PostgreSQL 18.\n",
        )
        .unwrap();
        std::fs::write(root.join("vault/.obsidian/ignored.md"), "ignore me").unwrap();

        let chatgpt_json = root.join("chatgpt.json");
        std::fs::write(
            &chatgpt_json,
            r#"[{"id":"c1","title":"DB Choice","mapping":{"n1":{"message":{"author":{"role":"user"},"create_time":10,"content":{"parts":["Use PostgreSQL 18"]}}},"n2":{"message":{"author":{"role":"assistant"},"create_time":20,"content":{"parts":["Confirmed PostgreSQL 18"]}}}}}]"#,
        )
        .unwrap();

        let claude_json = root.join("claude.json");
        std::fs::write(
            &claude_json,
            r#"[{"uuid":"cl1","name":"Deploy Plan","chat_messages":[{"sender":"human","text":"Deploy on Fly.io Frankfurt"}]}]"#,
        )
        .unwrap();

        let cwd = root.to_string_lossy().into_owned();
        let home_str = home.to_string_lossy().into_owned();

        let cm = discover_markdown_source("claude-md", &[], &cwd, &home_str).unwrap();
        assert_eq!(cm.items.len(), 1);
        assert!(cm.items[0].text.contains("Always run cargo test"));

        let am = discover_markdown_source("agents-md", &[], &cwd, &home_str).unwrap();
        assert_eq!(am.items.len(), 1);

        let cr = discover_markdown_source("cursor-rules", &[], &cwd, &home_str).unwrap();
        assert_eq!(cr.items.len(), 1);
        assert!(!cr.items[0].text.contains("description:"));
        assert!(cr.items[0].text.contains("Never use unwrap"));

        let obs = discover_obsidian(
            &[root.join("vault").to_string_lossy().into_owned()],
            &cwd,
            &home_str,
        )
        .unwrap();
        assert_eq!(obs.items.len(), 1);
        assert!(obs.items[0].text.contains("Use PostgreSQL 18"));

        let cg = discover_chatgpt_export(
            &[chatgpt_json.to_string_lossy().into_owned()],
            &cwd,
            &home_str,
        )
        .unwrap();
        assert_eq!(cg.items.len(), 1);
        assert_eq!(cg.items[0].turn_count, Some(2));
        assert!(cg.items[0].text.contains("Use PostgreSQL 18"));

        let cl = discover_claude_export(
            &[claude_json.to_string_lossy().into_owned()],
            &cwd,
            &home_str,
        )
        .unwrap();
        assert_eq!(cl.items.len(), 1);
        assert!(cl.items[0].text.contains("Deploy on Fly.io Frankfurt"));

        let _ = std::fs::remove_dir_all(&root);
    }
}

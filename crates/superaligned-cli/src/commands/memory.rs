use std::io::Read as _;

use bfm_engine::core::entity_alias::normalize_entity;
use serde_json::{Map, Value, json};

use crate::args::{has, last_of, parse_mixed};
use crate::graph_state::{active_graph, parse_graph_name};
use crate::harness::settings::read_settings;
use crate::result::CommandResult;
use crate::sys::Sys;

use super::tool::{
    ALL_FLAG, ALL_PAGE_SIZE, HELP, JSON_OUT, base_of, call_mcp_raw, pagination_hint,
    parse_limit_flag, parse_offset_flag, pretty_body,
};

const DEFAULT_LIST_LIMIT: u64 = 20;
const DEFAULT_SEARCH_LIMIT: u64 = 10;
const SNIPPET_LIMIT: usize = 140;
const DEFAULT_CORRECTION_REASON: &str = "corrected by newer memory";

pub(crate) fn resolve_graph(flags: &[(String, String)], sys: &Sys) -> Result<String, String> {
    let raw = match last_of(flags, "--graph") {
        Some(g) => g.to_owned(),
        None => active_graph(sys)?,
    };
    parse_graph_name(&raw).map(|g| g.as_str().to_owned())
}

pub(crate) fn parse_attr_pair(raw: &str) -> Result<(String, String), String> {
    let Some((k, v)) = raw.split_once('=') else {
        return Err("--attr requires <key>=<value>".to_owned());
    };
    let key = k.trim();
    if key.is_empty() {
        return Err("--attr requires a non-empty key in <key>=<value>".to_owned());
    }
    Ok((key.to_owned(), v.to_owned()))
}

pub(crate) fn parse_typed_scalar(raw: &str) -> Value {
    match raw {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ => {
            if let Ok(n) = raw.parse::<i64>() {
                return Value::from(n);
            }
            if let Ok(n) = raw.parse::<f64>()
                && n.is_finite()
                && (raw.contains('.') || raw.contains('e') || raw.contains('E'))
            {
                return json!(n);
            }
            Value::String(raw.to_owned())
        }
    }
}

pub(crate) fn parse_link_spec(raw: &str) -> Result<Value, String> {
    let Some((raw_kind, raw_rest)) = raw.split_once(':') else {
        return Err("--link requires <kind>:<target_id>".to_owned());
    };
    let kind = raw_kind.trim();
    let rest = raw_rest.trim();
    if kind.is_empty() || rest.is_empty() {
        return Err("--link requires <kind>:<target_id>".to_owned());
    }
    if kind == "relation"
        && let Some((raw_label, raw_target)) = rest.split_once(':')
    {
        let label = raw_label.trim();
        let target = raw_target.trim();
        if label.is_empty() || target.is_empty() {
            return Err("--link relation requires relation:<label>:<target_id>".to_owned());
        }
        return Ok(json!({
            "kind": kind,
            "label": label,
            "targetId": target,
        }));
    }
    Ok(json!({
        "kind": kind,
        "targetId": rest,
    }))
}

pub(crate) fn parse_relation_spec(raw: &str) -> Result<(String, String), String> {
    let Some((raw_type, raw_target)) = raw.split_once(':') else {
        return Err("--rel requires <type>:<target_id>".to_owned());
    };
    let rel_type = raw_type.trim();
    let target = raw_target.trim();
    if rel_type.is_empty() || target.is_empty() {
        return Err("--rel requires <type>:<target_id>".to_owned());
    }
    Ok((rel_type.to_owned(), target.to_owned()))
}

pub(crate) fn parse_tags(flags: &[(String, String)]) -> Result<Vec<String>, String> {
    let mut tags: Vec<String> = Vec::new();
    for (k, v) in flags {
        if k == "--tag" {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                return Err("--tag requires a non-empty value".to_owned());
            }
            if !tags.iter().any(|existing| existing == trimmed) {
                tags.push(trimmed.to_owned());
            }
        } else if k == "--tags" {
            let mut count = 0usize;
            for part in v.split(',') {
                let trimmed = part.trim();
                if trimmed.is_empty() {
                    return Err("--tags contains an empty tag".to_owned());
                }
                count += 1;
                if !tags.iter().any(|existing| existing == trimmed) {
                    tags.push(trimmed.to_owned());
                }
            }
            if count == 0 {
                return Err("--tags requires at least one tag".to_owned());
            }
        }
    }
    Ok(tags)
}

pub(crate) fn parse_source_spec(raw: &str) -> Result<Value, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("--source requires a non-empty value".to_owned());
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        Ok(json!({ "url": trimmed }))
    } else {
        Ok(json!({ "quote": trimmed }))
    }
}

pub(crate) fn read_content_with<F>(pos: &[String], read_stdin: F) -> Result<String, String>
where
    F: FnOnce() -> Result<String, String>,
{
    if pos.is_empty() {
        return Err("content is required".to_owned());
    }
    let raw = if pos.len() == 1 {
        let single = pos[0].as_str();
        if single == "-" {
            read_stdin()?
        } else if let Some(path) = single.strip_prefix('@') {
            std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?
        } else {
            single.to_owned()
        }
    } else {
        pos.join(" ")
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("content must not be empty".to_owned());
    }
    Ok(trimmed.to_owned())
}

fn read_stdin_text() -> Result<String, String> {
    let mut s = String::new();
    std::io::stdin()
        .read_to_string(&mut s)
        .map_err(|e| format!("stdin: {e}"))?;
    Ok(s)
}

pub(crate) fn truncate_snippet(raw: &str, max_chars: usize) -> String {
    let compact: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = compact.chars().count();
    if count <= max_chars {
        return compact;
    }
    let keep = max_chars.saturating_sub(3);
    let prefix: String = compact.chars().take(keep).collect();
    format!("{}...", prefix.trim_end())
}

pub(crate) fn revision_suffix(doc: &Value) -> String {
    match doc.get("revision") {
        Some(Value::Number(n)) => format!("rev {n}"),
        Some(Value::String(s)) if !s.is_empty() => format!("rev {s}"),
        _ => String::new(),
    }
}

pub(crate) fn format_inline_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Null => "null".to_owned(),
        other => other.to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn fetch_paginated_array(
    base: &str,
    token: Option<&str>,
    tool_name: &str,
    mut args: Map<String, Value>,
    flags: &[(String, String)],
    default_limit: u64,
    array_key: &str,
    label: &str,
) -> Result<(Value, Vec<String>), String> {
    let show_all = flags.iter().any(|(k, _)| k == ALL_FLAG);
    let has_limit = last_of(flags, "--limit").is_some();
    if show_all && has_limit {
        return Err("--all cannot be combined with --limit".to_owned());
    }
    let offset = match last_of(flags, "--offset") {
        Some(raw) => parse_offset_flag(raw)?,
        None => 0,
    };
    if show_all {
        let mut current_offset = offset;
        let mut merged: Vec<Value> = Vec::new();
        let mut out_obj = loop {
            let mut page_args = args.clone();
            page_args.insert("limit".to_owned(), Value::from(ALL_PAGE_SIZE));
            page_args.insert("offset".to_owned(), Value::from(current_offset));
            let body = call_mcp_raw(base, token, tool_name, page_args)
                .await
                .map_err(|e| e.into_message())?;
            let Value::Object(obj) = serde_json::from_str::<Value>(&body)
                .map_err(|e| format!("invalid server response: {e}"))?
            else {
                return Err("unexpected non-object server response".to_owned());
            };
            let page_items = obj
                .get(array_key)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let page_len = page_items.len();
            let has_more = obj.get("has_more").and_then(Value::as_bool) == Some(true);
            let next_offset = obj
                .get("next_offset")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| current_offset.saturating_add(page_len as u64));
            merged.extend(page_items);
            if !has_more || page_len == 0 || next_offset <= current_offset {
                break obj;
            }
            current_offset = next_offset;
        };
        out_obj.insert(array_key.to_owned(), Value::Array(merged));
        out_obj.insert("has_more".to_owned(), Value::Bool(false));
        out_obj.remove("next_offset");
        return Ok((Value::Object(out_obj), Vec::new()));
    }
    let limit = match last_of(flags, "--limit") {
        Some(raw) => parse_limit_flag(raw)?,
        None => default_limit,
    };
    args.insert("limit".to_owned(), Value::from(limit));
    if offset > 0 {
        args.insert("offset".to_owned(), Value::from(offset));
    }
    let body = call_mcp_raw(base, token, tool_name, args)
        .await
        .map_err(|e| e.into_message())?;
    let doc: Value =
        serde_json::from_str(&body).map_err(|e| format!("invalid server response: {e}"))?;
    let mut err = Vec::new();
    if doc.get("has_more").and_then(Value::as_bool) == Some(true) {
        let count = doc
            .get(array_key)
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let next_offset = doc
            .get("next_offset")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| offset.saturating_add(count as u64));
        err.push(pagination_hint(count, label, offset, next_offset));
    }
    Ok((doc, err))
}

pub(crate) async fn fetch_paginated_nodes(
    base: &str,
    token: Option<&str>,
    tool_name: &str,
    args: Map<String, Value>,
    flags: &[(String, String)],
    default_limit: u64,
    label: &str,
) -> Result<(Value, Vec<String>), String> {
    fetch_paginated_array(
        base,
        token,
        tool_name,
        args,
        flags,
        default_limit,
        "nodes",
        label,
    )
    .await
}

pub(crate) fn non_empty_flag(
    flags: &[(String, String)],
    name: &str,
) -> Result<Option<String>, String> {
    match last_of(flags, name) {
        None => Ok(None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Err(format!("{name} must not be empty"))
            } else {
                Ok(Some(trimmed.to_owned()))
            }
        }
    }
}

pub(crate) fn non_empty_flag_any(
    flags: &[(String, String)],
    names: &[&str],
) -> Result<Option<String>, String> {
    match flags
        .iter()
        .rev()
        .find(|(k, _)| names.contains(&k.as_str()))
    {
        None => Ok(None),
        Some((matched, raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Err(format!("{matched} must not be empty"))
            } else {
                Ok(Some(trimmed.to_owned()))
            }
        }
    }
}

fn format_remember_result(
    body: &str,
    category: &str,
    about: Option<&str>,
    workspace: Option<&str>,
) -> String {
    let Ok(doc) = serde_json::from_str::<Value>(body) else {
        return body.to_owned();
    };
    let rev = revision_suffix(&doc);
    let replay = doc
        .get("idempotent_replay")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let first = doc.pointer("/results/0");
    let kind = first
        .and_then(|r| r.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if kind == "deduplicated" {
        let kept = first
            .and_then(|r| r.get("kept_id"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        return if kept.is_empty() {
            "skipped (already present)".to_owned()
        } else {
            format!("skipped (already present as {kept})")
        };
    }
    let id = first
        .and_then(|r| r.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let mut meta = vec![category.to_owned()];
    if let Some(entity) = about {
        meta.push(format!("about {entity}"));
    }
    if let Some(ws) = workspace {
        meta.push(format!("workspace {ws}"));
    }
    let superseded: Vec<&str> = first
        .and_then(|r| r.get("superseded_ids"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut parens = Vec::new();
    if !rev.is_empty() {
        parens.push(rev);
    }
    if !superseded.is_empty() {
        parens.push(format!("superseded {}", superseded.join(", ")));
    }
    if replay {
        parens.push("replayed".to_owned());
    }
    if parens.is_empty() {
        format!("remembered {id} [{}]", meta.join(" | "))
    } else {
        format!(
            "remembered {id} [{}] ({})",
            meta.join(" | "),
            parens.join(", ")
        )
    }
}

pub async fn run_remember(
    rest: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    run_remember_with_topic(rest, explicit_config, sys, "remember").await
}

async fn run_remember_with_topic(
    rest: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
    topic: &str,
) -> CommandResult {
    let valued = [
        "--type",
        "--category",
        "--about",
        "--entity",
        "--workspace",
        "--tag",
        "--tags",
        "--valid-at",
        "--observed-at",
        "--session",
        "--source",
        "--link",
        "--rel",
        "--attr",
        "--idempotency-key",
        "--graph",
        "--url",
    ];
    let bare = ["--supersede-by-key", "--if-absent", JSON_OUT, HELP];
    let hint = || format!("see superaligned {topic} --help");
    let (pos, flags) = match parse_mixed(rest, &valued, &bare) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic(topic));
    }
    let content = match read_content_with(&pos, read_stdin_text) {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let category = match non_empty_flag_any(&flags, &["--type", "--category"]) {
        Ok(Some(v)) => v,
        Ok(None) => "fact".to_owned(),
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let about = match non_empty_flag_any(&flags, &["--about", "--entity"]) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let workspace = match non_empty_flag(&flags, "--workspace") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let valid_at = match non_empty_flag(&flags, "--valid-at") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let observed_at = match non_empty_flag(&flags, "--observed-at") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let session = match non_empty_flag(&flags, "--session") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let idempotency_key = match non_empty_flag(&flags, "--idempotency-key") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let tags = match parse_tags(&flags) {
        Ok(t) => t,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let mut links = Vec::new();
    let mut relations: Vec<(String, String)> = Vec::new();
    let mut sources = Vec::new();
    let mut attrs = Map::new();
    for (k, v) in &flags {
        match k.as_str() {
            "--link" => match parse_link_spec(v) {
                Ok(item) => links.push(item),
                Err(e) => return CommandResult::fail(vec![e, hint()]),
            },
            "--rel" => match parse_relation_spec(v) {
                Ok(pair) => relations.push(pair),
                Err(e) => return CommandResult::fail(vec![e, hint()]),
            },
            "--source" => match parse_source_spec(v) {
                Ok(item) => sources.push(item),
                Err(e) => return CommandResult::fail(vec![e, hint()]),
            },
            "--attr" => match parse_attr_pair(v) {
                Ok((ak, av)) => {
                    attrs.insert(ak, Value::String(av));
                }
                Err(e) => return CommandResult::fail(vec![e, hint()]),
            },
            _ => {}
        }
    }
    let supersede = flags.iter().any(|(k, _)| k == "--supersede-by-key");
    let if_absent = flags.iter().any(|(k, _)| k == "--if-absent");
    if supersede && if_absent {
        return CommandResult::fail(vec![
            "--supersede-by-key cannot be combined with --if-absent".to_owned(),
            hint(),
        ]);
    }
    if supersede && (about.is_none() || attrs.is_empty()) {
        return CommandResult::fail(vec![
            "--supersede-by-key requires --about <entity> and at least one --attr <key>=<value>"
                .to_owned(),
            hint(),
        ]);
    }
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let mut op = Map::new();
    op.insert("op".to_owned(), json!("write"));
    if !relations.is_empty() {
        op.insert("ref_id".to_owned(), json!("m1"));
    }
    op.insert("content".to_owned(), json!(content));
    op.insert("category".to_owned(), json!(category));
    if let Some(entity) = &about {
        op.insert("entity_ref".to_owned(), json!(entity));
    }
    if let Some(ws) = &workspace {
        op.insert("workspace".to_owned(), json!(ws));
    }
    if !tags.is_empty() {
        op.insert("tags".to_owned(), json!(tags));
    }
    if let Some(v) = &valid_at {
        op.insert("valid_at".to_owned(), json!(v));
    }
    if let Some(v) = &observed_at {
        op.insert("observed_at".to_owned(), json!(v));
    }
    if let Some(v) = &session {
        op.insert("session_key".to_owned(), json!(v));
    }
    if !sources.is_empty() {
        op.insert("sources".to_owned(), Value::Array(sources));
    }
    if !links.is_empty() {
        op.insert("links".to_owned(), Value::Array(links));
    }
    if !attrs.is_empty() {
        op.insert("structured_attributes".to_owned(), Value::Object(attrs));
    }
    if supersede {
        op.insert("condition".to_owned(), json!("supersede_by_key"));
    } else if if_absent {
        op.insert("condition".to_owned(), json!("if_absent_by_hash"));
    }

    let mut ops = Vec::with_capacity(1 + relations.len());
    ops.push(Value::Object(op));
    for (rel_type, target_id) in relations {
        ops.push(json!({
            "op": "add_edge",
            "type": rel_type,
            "from": "m1",
            "to": target_id,
        }));
    }

    let mut args = Map::new();
    args.insert("graph".to_owned(), json!(graph));
    args.insert("operations".to_owned(), Value::Array(ops));
    if let Some(idem) = &idempotency_key {
        args.insert("idempotency_key".to_owned(), json!(idem));
    }

    let body = match call_mcp_raw(&base, token.as_deref(), "graph_apply", args).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };
    if want_json {
        return CommandResult::ok(vec![pretty_body(&body)]);
    }
    CommandResult::ok(vec![format_remember_result(
        &body,
        &category,
        about.as_deref(),
        workspace.as_deref(),
    )])
}

pub(crate) fn format_memory_card(body: &str) -> Vec<String> {
    let Ok(node) = serde_json::from_str::<Value>(body) else {
        return vec![body.to_owned()];
    };
    let props = node.get("properties").and_then(Value::as_object);
    let prop_str = |key: &str| {
        props
            .and_then(|p| p.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let mut lines = Vec::new();
    let id = node.get("id").and_then(Value::as_str).unwrap_or("unknown");
    let kind = node
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    lines.push(format!("id:         {id}"));
    lines.push(format!("type:       {kind}"));
    if let Some(about) = prop_str("entityRef") {
        lines.push(format!("about:      {about}"));
    }
    if let Some(ws) = prop_str("workspace") {
        lines.push(format!("workspace:  {ws}"));
    }
    let valid_at = node
        .get("valid_at")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| prop_str("valid_at"))
        .or_else(|| prop_str("validAt"));
    let invalid_at = node
        .get("invalid_at")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| prop_str("invalid_at"))
        .or_else(|| prop_str("invalidAt"));
    if let Some(status) = prop_str("status") {
        let superseded_by = prop_str("supersededBy");
        let cause = prop_str("supersessionCause");
        let reason = prop_str("retractionReason");
        let is_retracted = status == "active"
            && invalid_at.is_some()
            && superseded_by.is_none()
            && cause != Some("dependency");
        let mut status_text = if is_retracted {
            "retracted".to_owned()
        } else {
            status.to_owned()
        };
        if let Some(reason) = reason {
            status_text.push_str(&format!(" ({reason})"));
        } else if let Some(by) = superseded_by {
            status_text.push_str(&format!(" (superseded by {by})"));
        }
        lines.push(format!("status:     {status_text}"));
    }
    if let Some(imp) = props.and_then(|p| p.get("importance")) {
        if let Some(obj) = imp.as_object() {
            let score = obj.get("score").and_then(Value::as_f64);
            let level = obj.get("level").and_then(Value::as_str);
            match (score, level) {
                (Some(s), Some(l)) => lines.push(format!("importance: {s:.2} ({l})")),
                (Some(s), None) => lines.push(format!("importance: {s:.2}")),
                (None, Some(l)) => lines.push(format!("importance: {l}")),
                (None, None) => {}
            }
        } else if let Some(s) = imp.as_f64() {
            lines.push(format!("importance: {s:.2}"));
        }
    }
    if let Some(v) = valid_at {
        lines.push(format!("valid_at:   {v}"));
    }
    if let Some(v) = invalid_at {
        lines.push(format!("invalid_at: {v}"));
    }
    if let Some(tags) = props
        .and_then(|p| p.get("tags"))
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .filter(|t| !t.is_empty())
    {
        lines.push(format!("tags:       {}", tags.join(", ")));
    }
    if let Some(attrs) = props
        .and_then(|p| p.get("structuredAttributes"))
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty())
    {
        let mut keys: Vec<&str> = attrs.keys().map(String::as_str).collect();
        keys.sort_unstable();
        let pairs: Vec<String> = keys
            .into_iter()
            .filter_map(|k| {
                attrs
                    .get(k)
                    .map(|v| format!("{k}={}", format_inline_value(v)))
            })
            .collect();
        lines.push(format!("attrs:      {}", pairs.join(", ")));
    }
    if let Some(content) = node
        .get("content")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mut content_lines = content.lines();
        if let Some(first) = content_lines.next() {
            lines.push(format!("content:    {first}"));
            for cont in content_lines {
                lines.push(format!("            {cont}"));
            }
        }
    }
    if let Some(links) = props
        .and_then(|p| p.get("links"))
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
    {
        let rendered: Vec<String> = links
            .iter()
            .filter_map(|l| {
                let kind = l.get("kind").and_then(Value::as_str)?;
                let target = l.get("targetId").and_then(Value::as_str)?;
                match l.get("label").and_then(Value::as_str) {
                    Some(lbl) => Some(format!("{kind}({lbl}) -> {target}")),
                    None => Some(format!("{kind} -> {target}")),
                }
            })
            .collect();
        if !rendered.is_empty() {
            lines.push(format!("links:      {}", rendered.join(", ")));
        }
    }
    if let Some(rels) = props
        .and_then(|p| p.get("relations"))
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
    {
        let rendered: Vec<String> = rels
            .iter()
            .filter_map(|r| {
                let ty = r.get("type").and_then(Value::as_str)?;
                let target = r.get("target").and_then(Value::as_str)?;
                Some(format!("{ty} -> {target}"))
            })
            .collect();
        if !rendered.is_empty() {
            lines.push(format!("relations:  {}", rendered.join(", ")));
        }
    }
    lines
}

async fn run_get(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned memory get --help".to_owned();
    let (pos, flags) = match parse_mixed(rest, &["--graph", "--url"], &[JSON_OUT, HELP]) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("memory get"));
    }
    let [id] = pos.as_slice() else {
        return CommandResult::fail(vec![
            "superaligned memory get requires <id>".to_owned(),
            hint(),
        ]);
    };
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let mut args = Map::new();
    args.insert("graph".to_owned(), json!(graph));
    args.insert("id".to_owned(), json!(id));

    let body = match call_mcp_raw(&base, token.as_deref(), "graph_node_get", args).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };
    if want_json {
        return CommandResult::ok(vec![pretty_body(&body)]);
    }
    CommandResult::ok(format_memory_card(&body))
}

fn format_memory_list_lines(doc: &Value) -> Vec<String> {
    let nodes = doc
        .get("nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if nodes.is_empty() {
        return vec!["No memories found.".to_owned()];
    }
    let mut lines = Vec::with_capacity(nodes.len());
    for node in &nodes {
        let id = node.get("id").and_then(Value::as_str).unwrap_or("unknown");
        let kind = node.get("type").and_then(Value::as_str).unwrap_or("memory");
        let props = node.get("properties").and_then(Value::as_object);
        let about = props
            .and_then(|p| p.get("entityRef"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let ws = props
            .and_then(|p| p.get("workspace"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut meta = vec![kind.to_owned(), format!("id:{id}")];
        if let Some(e) = about {
            meta.push(format!("about {e}"));
        }
        if let Some(w) = ws {
            meta.push(format!("ws:{w}"));
        }
        let body = node
            .get("content")
            .and_then(Value::as_str)
            .or_else(|| props.and_then(|p| p.get("name")).and_then(Value::as_str))
            .unwrap_or_default();
        let snippet = truncate_snippet(body, SNIPPET_LIMIT);
        lines.push(format!("- [{}] {snippet}", meta.join(" | ")));
    }
    lines
}

async fn run_list(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned memory list --help".to_owned();
    let valued = [
        "--graph",
        "--type",
        "--category",
        "--about",
        "--entity",
        "--workspace",
        "--limit",
        "--offset",
        "--url",
    ];
    let bare = [ALL_FLAG, JSON_OUT, HELP];
    let (pos, flags) = match parse_mixed(rest, &valued, &bare) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("memory list"));
    }
    if !pos.is_empty() {
        return CommandResult::fail(vec![
            "superaligned memory list takes no positional arguments".to_owned(),
            hint(),
        ]);
    }
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let category = match non_empty_flag_any(&flags, &["--type", "--category"]) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let about = match non_empty_flag_any(&flags, &["--about", "--entity"]) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let workspace = match non_empty_flag(&flags, "--workspace") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };

    let mut cond = Map::new();
    cond.insert("contentHash".to_owned(), json!({ "$exists": true }));
    if let Some(entity) = &about {
        cond.insert("entityRef".to_owned(), json!(normalize_entity(entity)));
    }
    if let Some(ws) = &workspace {
        cond.insert("workspace".to_owned(), json!(ws));
    }

    let mut args = Map::new();
    args.insert("graph".to_owned(), json!(graph));
    if let Some(cat) = &category {
        args.insert("type".to_owned(), json!(cat));
    }
    args.insert("where".to_owned(), Value::Object(cond));
    args.insert("order_by".to_owned(), json!("created"));
    args.insert("order".to_owned(), json!("desc"));

    let (doc, err) = match fetch_paginated_nodes(
        &base,
        token.as_deref(),
        "graph_query",
        args,
        &flags,
        DEFAULT_LIST_LIMIT,
        "memories",
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    if want_json {
        let rendered = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string());
        return CommandResult {
            exit_code: 0,
            out: vec![rendered],
            err,
        };
    }
    CommandResult {
        exit_code: 0,
        out: format_memory_list_lines(&doc),
        err,
    }
}

fn format_search_hits(doc: &Value) -> Vec<String> {
    let hits = doc
        .get("hits")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if hits.is_empty() {
        return vec!["No matching memories.".to_owned()];
    }
    let mut lines = Vec::with_capacity(hits.len());
    for (idx, hit) in hits.iter().enumerate() {
        let node = hit.get("node");
        let id = hit
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| node.and_then(|n| n.get("id")).and_then(Value::as_str))
            .unwrap_or("unknown");
        let kind = hit
            .get("type")
            .and_then(Value::as_str)
            .or_else(|| node.and_then(|n| n.get("type")).and_then(Value::as_str))
            .unwrap_or("memory");
        let score = hit.get("score").and_then(Value::as_f64).unwrap_or(0.0);
        let props = node
            .and_then(|n| n.get("properties"))
            .and_then(Value::as_object);
        let about = props
            .and_then(|p| p.get("entityRef"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut meta = vec![kind.to_owned(), format!("id:{id}")];
        if let Some(e) = about {
            meta.push(format!("about {e}"));
        }
        let body = node
            .and_then(|n| n.get("content"))
            .and_then(Value::as_str)
            .or_else(|| props.and_then(|p| p.get("name")).and_then(Value::as_str))
            .unwrap_or_default();
        let snippet = truncate_snippet(body, SNIPPET_LIMIT);
        lines.push(format!(
            "{}. ({score:.2}) [{}] {snippet}",
            idx + 1,
            meta.join(" | ")
        ));
    }
    lines
}

async fn run_search(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned memory search --help".to_owned();
    let (pos, flags) = match parse_mixed(
        rest,
        &["--graph", "--limit", "--offset", "--url"],
        &[ALL_FLAG, JSON_OUT, HELP],
    ) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("memory search"));
    }
    let query = pos.join(" ").trim().to_owned();
    if query.is_empty() {
        return CommandResult::fail(vec![
            "superaligned memory search requires <query>".to_owned(),
            hint(),
        ]);
    }
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let mut args = Map::new();
    args.insert("graph".to_owned(), json!(graph));
    args.insert("text".to_owned(), json!(query));

    let (doc, err) = match fetch_paginated_array(
        &base,
        token.as_deref(),
        "graph_search_lexical",
        args,
        &flags,
        DEFAULT_SEARCH_LIMIT,
        "hits",
        "hits",
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    if want_json {
        let rendered = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string());
        return CommandResult {
            exit_code: 0,
            out: vec![rendered],
            err,
        };
    }
    CommandResult {
        exit_code: 0,
        out: format_search_hits(&doc),
        err,
    }
}

async fn run_update(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned memory update --help".to_owned();
    let (pos, flags) = match parse_mixed(
        rest,
        &["--attr", "--unset", "--link", "--graph", "--url"],
        &[JSON_OUT, HELP],
    ) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("memory update"));
    }
    let [id] = pos.as_slice() else {
        return CommandResult::fail(vec![
            "superaligned memory update requires <id>".to_owned(),
            hint(),
        ]);
    };
    let mut patch = Map::new();
    let mut links = Vec::new();
    for (k, v) in &flags {
        match k.as_str() {
            "--attr" => match parse_attr_pair(v) {
                Ok((ak, av)) => {
                    patch.insert(ak, Value::String(av));
                }
                Err(e) => return CommandResult::fail(vec![e, hint()]),
            },
            "--unset" => {
                let key = v.trim();
                if key.is_empty() {
                    return CommandResult::fail(vec![
                        "--unset requires a non-empty key".to_owned(),
                        hint(),
                    ]);
                }
                patch.insert(key.to_owned(), Value::Null);
            }
            "--link" => match parse_link_spec(v) {
                Ok(item) => links.push(item),
                Err(e) => return CommandResult::fail(vec![e, hint()]),
            },
            _ => {}
        }
    }
    if patch.is_empty() && links.is_empty() {
        return CommandResult::fail(vec![
            "superaligned memory update requires at least one of --attr, --unset, or --link"
                .to_owned(),
            hint(),
        ]);
    }
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let mut ops = Vec::new();
    if !patch.is_empty() {
        ops.push(json!({
            "op": "update_attributes",
            "target_id": id,
            "patch": patch,
        }));
    }
    if !links.is_empty() {
        ops.push(json!({
            "op": "add_links",
            "target_id": id,
            "links": links,
        }));
    }

    let mut args = Map::new();
    args.insert("graph".to_owned(), json!(graph));
    args.insert("operations".to_owned(), Value::Array(ops));

    let body = match call_mcp_raw(&base, token.as_deref(), "graph_apply", args).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };
    if want_json {
        return CommandResult::ok(vec![pretty_body(&body)]);
    }
    let Ok(doc) = serde_json::from_str::<Value>(&body) else {
        return CommandResult::ok(vec![body]);
    };
    let changed = doc
        .get("results")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .any(|r| r.get("changed").and_then(Value::as_bool) == Some(true))
        });
    let rev = revision_suffix(&doc);
    let label = if changed {
        format!("updated {id}")
    } else {
        format!("no changes to {id}")
    };
    if rev.is_empty() {
        CommandResult::ok(vec![label])
    } else {
        CommandResult::ok(vec![format!("{label} ({rev})")])
    }
}

async fn run_correct(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned memory correct --help".to_owned();
    let valued = [
        "--type",
        "--category",
        "--about",
        "--entity",
        "--workspace",
        "--reason",
        "--graph",
        "--url",
    ];
    let bare = ["--keep-old", JSON_OUT, HELP];
    let (pos, flags) = match parse_mixed(rest, &valued, &bare) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("memory correct"));
    }
    if pos.len() < 2 {
        return CommandResult::fail(vec![
            "superaligned memory correct requires <old_id> <new_content>".to_owned(),
            hint(),
        ]);
    }
    let old_id = pos[0].trim();
    if old_id.is_empty() {
        return CommandResult::fail(vec!["old_id must not be empty".to_owned(), hint()]);
    }
    let new_content = match read_content_with(&pos[1..], read_stdin_text) {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let category = match non_empty_flag_any(&flags, &["--type", "--category"]) {
        Ok(Some(v)) => v,
        Ok(None) => "correction".to_owned(),
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let about = match non_empty_flag_any(&flags, &["--about", "--entity"]) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let workspace = match non_empty_flag(&flags, "--workspace") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let reason = match non_empty_flag(&flags, "--reason") {
        Ok(Some(v)) => v,
        Ok(None) => DEFAULT_CORRECTION_REASON.to_owned(),
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let keep_old = flags.iter().any(|(k, _)| k == "--keep-old");
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;

    let mut write_op = Map::new();
    write_op.insert("op".to_owned(), json!("write"));
    write_op.insert("ref_id".to_owned(), json!("c1"));
    write_op.insert("content".to_owned(), json!(new_content));
    write_op.insert("category".to_owned(), json!(category));
    if let Some(entity) = about {
        write_op.insert("entity_ref".to_owned(), json!(entity));
    }
    if let Some(ws) = workspace {
        write_op.insert("workspace".to_owned(), json!(ws));
    }

    let mut ops = vec![
        Value::Object(write_op),
        json!({
            "op": "add_edge",
            "type": "corrects",
            "from": "c1",
            "to": old_id,
        }),
    ];
    if !keep_old {
        ops.push(json!({
            "op": "retract",
            "target_id": old_id,
            "cause": "correction",
            "reason": reason,
        }));
    }

    let mut args = Map::new();
    args.insert("graph".to_owned(), json!(graph));
    args.insert("operations".to_owned(), Value::Array(ops));

    let body = match call_mcp_raw(&base, token.as_deref(), "graph_apply", args).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };
    if want_json {
        return CommandResult::ok(vec![pretty_body(&body)]);
    }
    let Ok(doc) = serde_json::from_str::<Value>(&body) else {
        return CommandResult::ok(vec![body]);
    };
    let new_id = doc
        .pointer("/results/0/id")
        .and_then(Value::as_str)
        .or_else(|| doc.pointer("/results/0/kept_id").and_then(Value::as_str))
        .unwrap_or("unknown");
    let state = if keep_old {
        "kept old"
    } else {
        "retracted old"
    };
    let rev = revision_suffix(&doc);
    if rev.is_empty() {
        CommandResult::ok(vec![format!("corrected {old_id} -> {new_id} ({state})")])
    } else {
        CommandResult::ok(vec![format!(
            "corrected {old_id} -> {new_id} ({state}, {rev})"
        )])
    }
}

async fn run_retract(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned memory retract --help".to_owned();
    let (pos, flags) = match parse_mixed(rest, &["--reason", "--graph", "--url"], &[JSON_OUT, HELP])
    {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("memory retract"));
    }
    let [id] = pos.as_slice() else {
        return CommandResult::fail(vec![
            "superaligned memory retract requires <id>".to_owned(),
            hint(),
        ]);
    };
    let reason = match non_empty_flag(&flags, "--reason") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let mut op = Map::new();
    op.insert("op".to_owned(), json!("retract"));
    op.insert("target_id".to_owned(), json!(id));
    if let Some(reason) = reason {
        op.insert("reason".to_owned(), json!(reason));
    }

    let mut args = Map::new();
    args.insert("graph".to_owned(), json!(graph));
    args.insert(
        "operations".to_owned(),
        Value::Array(vec![Value::Object(op)]),
    );

    let body = match call_mcp_raw(&base, token.as_deref(), "graph_apply", args).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };
    if want_json {
        return CommandResult::ok(vec![pretty_body(&body)]);
    }
    let Ok(doc) = serde_json::from_str::<Value>(&body) else {
        return CommandResult::ok(vec![body]);
    };
    let replay = doc
        .pointer("/results/0/replay")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let rev = revision_suffix(&doc);
    let label = if replay {
        format!("already retracted {id}")
    } else {
        format!("retracted {id}")
    };
    if rev.is_empty() {
        CommandResult::ok(vec![label])
    } else {
        CommandResult::ok(vec![format!("{label} ({rev})")])
    }
}

async fn run_forget(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned memory forget --help".to_owned();
    let (pos, flags) = match parse_mixed(rest, &["--graph", "--url"], &[JSON_OUT, HELP]) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("memory forget"));
    }
    let [id] = pos.as_slice() else {
        return CommandResult::fail(vec![
            "superaligned memory forget requires <id>".to_owned(),
            hint(),
        ]);
    };
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let mut args = Map::new();
    args.insert("graph".to_owned(), json!(graph));
    args.insert("id".to_owned(), json!(id));

    let body = match call_mcp_raw(&base, token.as_deref(), "graph_node_erase", args).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };
    if want_json {
        return CommandResult::ok(vec![pretty_body(&body)]);
    }
    CommandResult::ok(vec![format!("forgotten {id}")])
}

pub(crate) async fn run_link_edge(
    rest: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
    topic: &str,
    usage_args: &str,
) -> CommandResult {
    let hint = || format!("see superaligned {topic} --help");
    let (pos, flags) = match parse_mixed(rest, &["--graph", "--url"], &[JSON_OUT, HELP]) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic(topic));
    }
    let [from_id, kind, to_id] = pos.as_slice() else {
        return CommandResult::fail(vec![
            format!("superaligned {topic} requires {usage_args}"),
            hint(),
        ]);
    };
    if from_id.trim().is_empty() || kind.trim().is_empty() || to_id.trim().is_empty() {
        return CommandResult::fail(vec![
            format!("superaligned {topic} requires non-empty {usage_args}"),
            hint(),
        ]);
    }
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let mut args = Map::new();
    args.insert("graph".to_owned(), json!(graph));
    args.insert(
        "operations".to_owned(),
        json!([{
            "op": "add_edge",
            "type": kind.trim(),
            "from": from_id.trim(),
            "to": to_id.trim(),
        }]),
    );

    let body = match call_mcp_raw(&base, token.as_deref(), "graph_apply", args).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };
    if want_json {
        return CommandResult::ok(vec![pretty_body(&body)]);
    }
    let Ok(doc) = serde_json::from_str::<Value>(&body) else {
        return CommandResult::ok(vec![body]);
    };
    let edge_id = doc
        .pointer("/results/0/id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let rev = revision_suffix(&doc);
    let mut parens = Vec::new();
    if !edge_id.is_empty() {
        parens.push(format!("edge {edge_id}"));
    }
    if !rev.is_empty() {
        parens.push(rev);
    }
    let head = format!(
        "linked {} -[{}]-> {}",
        from_id.trim(),
        kind.trim(),
        to_id.trim()
    );
    if parens.is_empty() {
        CommandResult::ok(vec![head])
    } else {
        CommandResult::ok(vec![format!("{head} ({})", parens.join(", "))])
    }
}

fn format_neighbors(doc: &Value, seed_id: &str) -> Vec<String> {
    let hits = doc
        .get("hits")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let neighbors: Vec<&Value> = hits
        .iter()
        .filter(|h| {
            let hops = h.get("hops").and_then(Value::as_u64).unwrap_or(0);
            let id = h.get("id").and_then(Value::as_str).unwrap_or_default();
            !(hops == 0 && id == seed_id)
        })
        .collect();
    if neighbors.is_empty() {
        return vec![format!("No neighbors found for {seed_id}.")];
    }
    let mut lines = Vec::with_capacity(neighbors.len());
    for h in neighbors {
        let id = h.get("id").and_then(Value::as_str).unwrap_or("unknown");
        let hops = h.get("hops").and_then(Value::as_u64).unwrap_or(0);
        let score = h.get("score").and_then(Value::as_f64).unwrap_or(0.0);
        let mut details = vec![format!("hop {hops}"), format!("score {score:.2}")];
        if let Some(via) = h.get("via").and_then(Value::as_str) {
            if let Some(from) = h.get("from").and_then(Value::as_str) {
                details.push(format!("via {via} from {from}"));
            } else {
                details.push(format!("via {via}"));
            }
        }
        lines.push(format!("- {id} ({})", details.join(", ")));
    }
    lines
}

async fn run_neighbors(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned memory neighbors --help".to_owned();
    let (pos, flags) = match parse_mixed(
        rest,
        &["--hops", "--limit", "--direction", "--graph", "--url"],
        &[JSON_OUT, HELP],
    ) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("memory neighbors"));
    }
    let [id] = pos.as_slice() else {
        return CommandResult::fail(vec![
            "superaligned memory neighbors requires <id>".to_owned(),
            hint(),
        ]);
    };
    let max_hops = match last_of(&flags, "--hops") {
        Some(raw) => match raw.parse::<i64>() {
            Ok(n) if n >= 0 => Some(u64::try_from(n).unwrap_or(0)),
            _ => {
                return CommandResult::fail(vec![
                    "--hops must be a non-negative integer".to_owned(),
                    hint(),
                ]);
            }
        },
        None => None,
    };
    let max_nodes = match last_of(&flags, "--limit") {
        Some(raw) => match parse_limit_flag(raw) {
            Ok(n) => Some(n),
            Err(e) => return CommandResult::fail(vec![e, hint()]),
        },
        None => None,
    };
    let direction = match last_of(&flags, "--direction") {
        Some(raw) => match raw.trim() {
            "outgoing" | "incoming" | "both" => raw.trim(),
            other => {
                return CommandResult::fail(vec![
                    format!("invalid --direction {other:?}; expected outgoing, incoming, or both"),
                    hint(),
                ]);
            }
        },
        None => "both",
    };
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let mut args = Map::new();
    args.insert("graph".to_owned(), json!(graph));
    args.insert("seeds".to_owned(), json!([id]));
    args.insert("direction".to_owned(), json!(direction));
    if let Some(hops) = max_hops {
        args.insert("max_hops".to_owned(), Value::from(hops));
    }
    if let Some(limit) = max_nodes {
        args.insert("max_nodes".to_owned(), Value::from(limit));
    }

    let body = match call_mcp_raw(&base, token.as_deref(), "graph_traverse", args).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };
    if want_json {
        return CommandResult::ok(vec![pretty_body(&body)]);
    }
    let Ok(doc) = serde_json::from_str::<Value>(&body) else {
        return CommandResult::ok(vec![body]);
    };
    CommandResult::ok(format_neighbors(&doc, id))
}

pub async fn run(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let Some(sub) = rest.first().map(String::as_str) else {
        return CommandResult {
            exit_code: 1,
            out: crate::help::for_topic("memory"),
            err: Vec::new(),
        };
    };
    if sub == "--help" || sub == "-h" {
        return CommandResult::ok(crate::help::for_topic("memory"));
    }
    let tail = &rest[1..];
    match sub {
        "add" => run_remember_with_topic(tail, explicit_config, sys, "memory add").await,
        "get" => run_get(tail, explicit_config, sys).await,
        "list" => run_list(tail, explicit_config, sys).await,
        "search" => run_search(tail, explicit_config, sys).await,
        "update" => run_update(tail, explicit_config, sys).await,
        "correct" => run_correct(tail, explicit_config, sys).await,
        "retract" => run_retract(tail, explicit_config, sys).await,
        "forget" => run_forget(tail, explicit_config, sys).await,
        "link" => {
            run_link_edge(
                tail,
                explicit_config,
                sys,
                "memory link",
                "<from_id> <kind> <to_id>",
            )
            .await
        }
        "neighbors" => run_neighbors(tail, explicit_config, sys).await,
        other => {
            if has(rest, "--help") || has(rest, "-h") {
                return CommandResult::ok(crate::help::for_topic("memory"));
            }
            let mut err = vec![format!("unknown memory command: {other}")];
            err.extend(crate::help::for_topic("memory"));
            CommandResult::fail(err)
        }
    }
}

#[cfg(test)]
pub(crate) fn assert_valid_graph_apply_args(args: &Value) {
    let tool = bfm_engine::server::mcp::tools::find_tool("graph_apply")
        .unwrap_or_else(|| panic!("missing graph_apply schema in tools.json"));
    let root_schema = tool
        .get("inputSchema")
        .unwrap_or_else(|| panic!("missing inputSchema"));
    let root_props = root_schema
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or_else(|| panic!("missing root properties"));
    let root_req: Vec<&str> = root_schema
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let obj = args
        .as_object()
        .unwrap_or_else(|| panic!("graph_apply args must be object: {args}"));
    for req in root_req {
        assert!(
            obj.contains_key(req),
            "graph_apply missing required key `{req}`: {args}"
        );
    }
    for key in obj.keys() {
        assert!(
            root_props.contains_key(key),
            "graph_apply has unknown top-level key `{key}`: {args}"
        );
    }
    let ops = obj
        .get("operations")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("operations must be array: {args}"));
    assert!(!ops.is_empty(), "operations must not be empty");
    let variants = root_props
        .get("operations")
        .and_then(|o| o.pointer("/items/oneOf"))
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("missing operations oneOf schema"));
    for (idx, op_val) in ops.iter().enumerate() {
        let op_obj = op_val
            .as_object()
            .unwrap_or_else(|| panic!("operations[{idx}] must be object"));
        let op_name = op_obj
            .get("op")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("operations[{idx}] missing op"));
        let schema = variants
            .iter()
            .find(|v| v.pointer("/properties/op/const").and_then(Value::as_str) == Some(op_name))
            .unwrap_or_else(|| panic!("unknown op `{op_name}` in tools.json"));
        let allowed = schema
            .get("properties")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("missing properties for op `{op_name}`"));
        for req in schema
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            assert!(
                op_obj.contains_key(req),
                "operations[{idx}] ({op_name}) missing required key `{req}`: {op_val}"
            );
        }
        for (k, v) in op_obj {
            let prop_schema = allowed.get(k).unwrap_or_else(|| {
                panic!("operations[{idx}] ({op_name}) has disallowed key `{k}`: {op_val}")
            });
            match prop_schema.get("type").and_then(Value::as_str) {
                Some("string") => assert!(
                    v.is_string(),
                    "operations[{idx}] ({op_name}).{k} must be string: {v}"
                ),
                Some("array") => assert!(
                    v.is_array(),
                    "operations[{idx}] ({op_name}).{k} must be array: {v}"
                ),
                Some("number") => assert!(
                    v.is_number(),
                    "operations[{idx}] ({op_name}).{k} must be number: {v}"
                ),
                Some("object") => {
                    let map = v.as_object().unwrap_or_else(|| {
                        panic!("operations[{idx}] ({op_name}).{k} must be object: {v}")
                    });
                    if prop_schema
                        .pointer("/additionalProperties/type")
                        .and_then(Value::as_str)
                        == Some("string")
                    {
                        for (ak, av) in map {
                            assert!(
                                av.is_string(),
                                "operations[{idx}] ({op_name}).{k}.{ak} must be string: {av}"
                            );
                        }
                    }
                    if op_name == "update_attributes" && k == "patch" {
                        assert!(!map.is_empty(), "update_attributes.patch must not be empty");
                        for (pk, pv) in map {
                            assert!(
                                pv.is_string() || pv.is_null(),
                                "update_attributes.patch.{pk} must be string or null: {pv}"
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use bfm_engine::core::compat::Env;

    use super::*;
    use crate::args::strs;
    use crate::graph_state::write_saved_graph;

    fn temp_sys(tag: &str) -> Sys {
        let dir = std::env::temp_dir().join(format!(
            "sa-mem-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let h = dir.to_string_lossy().into_owned();
        Sys {
            home: h.clone(),
            cwd: h,
            env: Env::new(),
        }
    }

    fn ok_rpc(payload: Value) -> (u16, String) {
        (
            200,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": {
                    "content": [{"type": "text", "text": payload.to_string()}],
                    "isError": false
                }
            })
            .to_string(),
        )
    }

    #[test]
    fn parsers_validate_attr_link_rel_tags_sources_and_content_inputs() {
        assert_eq!(
            parse_attr_pair("owner=ada=dev"),
            Ok(("owner".to_owned(), "ada=dev".to_owned()))
        );
        assert!(parse_attr_pair("no_equals").is_err());
        assert!(parse_attr_pair("=val").is_err());

        assert_eq!(parse_typed_scalar("true"), json!(true));
        assert_eq!(parse_typed_scalar("false"), json!(false));
        assert_eq!(parse_typed_scalar("42"), json!(42));
        assert_eq!(parse_typed_scalar("-7"), json!(-7));
        assert_eq!(parse_typed_scalar("2.75"), json!(2.75));
        assert_eq!(parse_typed_scalar("hello"), json!("hello"));

        assert_eq!(
            parse_link_spec("supports:mem-1"),
            Ok(json!({"kind": "supports", "targetId": "mem-1"}))
        );
        assert_eq!(
            parse_link_spec("relation:rests_on:mem-2"),
            Ok(json!({"kind": "relation", "label": "rests_on", "targetId": "mem-2"}))
        );
        assert!(parse_link_spec("supports:").is_err());
        assert!(parse_link_spec(":mem-1").is_err());
        assert!(parse_link_spec("bare").is_err());

        assert_eq!(
            parse_relation_spec("depends_on:ent-42"),
            Ok(("depends_on".to_owned(), "ent-42".to_owned()))
        );
        assert!(parse_relation_spec("depends_on:").is_err());
        assert!(parse_relation_spec(":ent-42").is_err());

        assert_eq!(
            parse_source_spec("https://example.test/doc"),
            Ok(json!({"url": "https://example.test/doc"}))
        );
        assert_eq!(
            parse_source_spec("standup notes"),
            Ok(json!({"quote": "standup notes"}))
        );

        let tag_flags = vec![
            ("--tag".to_owned(), "infra".to_owned()),
            ("--tags".to_owned(), "db, infra, prod".to_owned()),
        ];
        assert_eq!(parse_tags(&tag_flags), Ok(strs(&["infra", "db", "prod"])));
        assert!(parse_tags(&[("--tags".to_owned(), "a,,b".to_owned())]).is_err());

        assert_eq!(
            read_content_with(&strs(&["-"]), || Ok("  from stdin  ".to_owned())),
            Ok("from stdin".to_owned())
        );
        assert_eq!(
            read_content_with(&strs(&["multi", "word", "note"]), || {
                panic!("stdin must not be read")
            }),
            Ok("multi word note".to_owned())
        );
        assert!(read_content_with(&strs(&["-"]), || Ok("   ".to_owned())).is_err());

        let s = temp_sys("atfile");
        let file = std::path::Path::new(&s.home).join("note.txt");
        std::fs::write(&file, "  from file body \n").unwrap_or_else(|e| panic!("{e}"));
        let at_arg = format!("@{}", file.to_string_lossy());
        assert_eq!(
            read_content_with(&[at_arg], || panic!("stdin must not be read")),
            Ok("from file body".to_owned())
        );
        let _ = std::fs::remove_dir_all(&s.home);

        let long = "a".repeat(160);
        let trunc = truncate_snippet(&long, 140);
        assert_eq!(trunc.chars().count(), 140);
        assert!(trunc.ends_with("..."));
    }

    #[tokio::test]
    async fn remember_and_memory_add_emit_exact_write_batch_and_format_output() {
        let seen: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_srv = Arc::clone(&seen);
        let stub = super::super::test_http::serve(move |req| {
            let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
            let rpc: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let name = rpc
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let args = rpc
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or(Value::Null);
            if let Ok(mut g) = seen_srv.lock() {
                g.push((name, args.clone()));
            }
            if args
                .pointer("/operations/0/condition")
                .and_then(Value::as_str)
                == Some("if_absent_by_hash")
            {
                return ok_rpc(json!({
                    "revision": 12,
                    "idempotent_replay": false,
                    "results": [{"kind": "deduplicated", "kept_id": "mem-existing"}]
                }));
            }
            ok_rpc(json!({
                "revision": 11,
                "idempotent_replay": false,
                "results": [{"kind": "written", "id": "mem-001", "superseded_ids": []}]
            }))
        })
        .await;

        let s = temp_sys("remember");
        write_saved_graph(&s.home, "ops").unwrap_or_else(|e| panic!("{e}"));

        let r1 = run_remember(
            &strs(&[
                "Postgres",
                "runs",
                "on",
                "5432",
                "--type",
                "decision",
                "--about",
                "tool:postgres",
                "--workspace",
                "superaligned",
                "--tag",
                "db",
                "--tags",
                "infra,prod",
                "--valid-at",
                "2026-12-01T00:00:00Z",
                "--observed-at",
                "2026-12-09T10:00:00Z",
                "--session",
                "sess-1",
                "--source",
                "https://docs.example.test/pg",
                "--link",
                "supports:mem-000",
                "--rel",
                "depends_on:ent-docker",
                "--attr",
                "port=5432",
                "--attr",
                "primary=true",
                "--supersede-by-key",
                "--idempotency-key",
                "idem-1",
                "--url",
                &stub.url,
            ]),
            None,
            &s,
        )
        .await;
        assert_eq!(r1.exit_code, 0, "{:?}", r1.err);
        assert_eq!(
            r1.out,
            [
                "remembered mem-001 [decision | about tool:postgres | workspace superaligned] (rev 11)"
            ]
        );

        let r2 = run(
            &strs(&[
                "add",
                "Duplicate",
                "fact",
                "--if-absent",
                "--url",
                &stub.url,
            ]),
            None,
            &s,
        )
        .await;
        assert_eq!(r2.exit_code, 0, "{:?}", r2.err);
        assert_eq!(r2.out, ["skipped (already present as mem-existing)"]);

        let r3 = run_remember(
            &strs(&[
                "Raw json check",
                "--json",
                "--graph",
                "eng",
                "--url",
                &stub.url,
            ]),
            None,
            &s,
        )
        .await;
        assert_eq!(r3.exit_code, 0, "{:?}", r3.err);
        let parsed: Value = serde_json::from_str(&r3.out[0]).unwrap_or(Value::Null);
        assert_eq!(parsed["results"][0]["id"], "mem-001");

        let bad_combo = run_remember(
            &strs(&["x", "--supersede-by-key", "--if-absent", "--url", &stub.url]),
            None,
            &s,
        )
        .await;
        assert_eq!(bad_combo.exit_code, 1);
        assert!(bad_combo.err[0].contains("cannot be combined"));

        let bad_sup = run_remember(
            &strs(&["x", "--supersede-by-key", "--url", &stub.url]),
            None,
            &s,
        )
        .await;
        assert_eq!(bad_sup.exit_code, 1);
        assert!(bad_sup.err[0].contains("requires --about"));

        let bad_invalid_at = run_remember(
            &strs(&[
                "x",
                "--invalid-at",
                "2027-01-01T00:00:00Z",
                "--url",
                &stub.url,
            ]),
            None,
            &s,
        )
        .await;
        assert_eq!(bad_invalid_at.exit_code, 1);
        assert!(bad_invalid_at.err[0].contains("unknown flag: --invalid-at"));

        let calls = seen.lock().map(|g| g.clone()).unwrap_or_default();
        assert_eq!(calls.len(), 3);
        for (name, args) in &calls {
            if name == "graph_apply" {
                assert_valid_graph_apply_args(args);
            }
        }
        assert_eq!(calls[0].0, "graph_apply");
        assert_eq!(
            calls[0].1,
            json!({
                "graph": "ops",
                "idempotency_key": "idem-1",
                "operations": [
                    {
                        "op": "write",
                        "ref_id": "m1",
                        "content": "Postgres runs on 5432",
                        "category": "decision",
                        "entity_ref": "tool:postgres",
                        "workspace": "superaligned",
                        "tags": ["db", "infra", "prod"],
                        "valid_at": "2026-12-01T00:00:00Z",
                        "observed_at": "2026-12-09T10:00:00Z",
                        "session_key": "sess-1",
                        "sources": [{"url": "https://docs.example.test/pg"}],
                        "links": [{"kind": "supports", "targetId": "mem-000"}],
                        "structured_attributes": {"port": "5432", "primary": "true"},
                        "condition": "supersede_by_key"
                    },
                    {
                        "op": "add_edge",
                        "type": "depends_on",
                        "from": "m1",
                        "to": "ent-docker"
                    }
                ]
            })
        );
        assert_eq!(calls[1].1["operations"][0]["category"], "fact");
        assert_eq!(
            calls[1].1["operations"][0]["condition"],
            "if_absent_by_hash"
        );
        assert_eq!(calls[2].1["graph"], "eng");

        let _ = std::fs::remove_dir_all(&s.home);
    }

    #[tokio::test]
    async fn memory_read_search_update_correct_retract_forget_link_and_neighbors_work() {
        let seen: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_srv = Arc::clone(&seen);
        let stub = super::super::test_http::serve(move |req| {
            let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
            let rpc: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let name = rpc
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let args = rpc
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or(Value::Null);
            if let Ok(mut g) = seen_srv.lock() {
                g.push((name.clone(), args.clone()));
            }
            match name.as_str() {
                "graph_node_get" => ok_rpc(json!({
                    "id": "mem-100",
                    "type": "decision",
                    "content": "Orbit deploys via Coolify.",
                    "valid_at": "2026-12-01T00:00:00Z",
                    "properties": {
                        "status": "active",
                        "entityRef": "project:orbit",
                        "workspace": "superaligned",
                        "importance": {"score": 0.65, "level": "high"},
                        "tags": ["deploy", "infra"],
                        "structuredAttributes": {"env": "prod"},
                        "links": [{"kind": "supports", "targetId": "mem-001"}],
                        "relations": [{"type": "depends_on", "target": "tool:coolify"}]
                    }
                })),
                "graph_query" => {
                    if args.get("type").and_then(Value::as_str) == Some("fact") {
                        let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0);
                        if offset == 0 {
                            ok_rpc(json!({
                                "graph": "default",
                                "revision": 5,
                                "nodes": [{"id": "mem-1", "type": "fact", "content": "First"}],
                                "has_more": true,
                                "next_offset": 1
                            }))
                        } else {
                            ok_rpc(json!({
                                "graph": "default",
                                "revision": 5,
                                "nodes": [{"id": "mem-2", "type": "fact", "content": "Second"}],
                                "has_more": false
                            }))
                        }
                    } else {
                        ok_rpc(json!({
                            "graph": "default",
                            "revision": 5,
                            "nodes": [{
                                "id": "mem-100",
                                "type": "decision",
                                "content": "Orbit deploys via Coolify.",
                                "properties": {
                                    "entityRef": "project:orbit",
                                    "workspace": "superaligned"
                                }
                            }],
                            "has_more": true,
                            "next_offset": 1
                        }))
                    }
                }
                "graph_search_lexical" => {
                    let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0);
                    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(10);
                    if limit == ALL_PAGE_SIZE && offset > 0 {
                        ok_rpc(json!({
                            "graph": "default",
                            "revision": 5,
                            "hits": [{
                                "id": "mem-101",
                                "type": "fact",
                                "score": 3.10,
                                "node": {
                                    "id": "mem-101",
                                    "type": "fact",
                                    "content": "Coolify webhook deploys on main."
                                }
                            }],
                            "has_more": false
                        }))
                    } else {
                        ok_rpc(json!({
                            "graph": "default",
                            "revision": 5,
                            "hits": [{
                                "id": "mem-100",
                                "type": "decision",
                                "score": 4.25,
                                "node": {
                                    "id": "mem-100",
                                    "type": "decision",
                                    "content": "Orbit deploys via Coolify.",
                                    "properties": {"entityRef": "project:orbit"}
                                }
                            }],
                            "has_more": true,
                            "next_offset": 1
                        }))
                    }
                }
                "graph_apply" => {
                    let first_op = args
                        .pointer("/operations/0/op")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    match first_op {
                        "update_attributes" => ok_rpc(json!({
                            "revision": 6,
                            "results": [{"kind": "attributes_updated", "id": "mem-100", "changed": true}]
                        })),
                        "write" => ok_rpc(json!({
                            "revision": 7,
                            "results": [
                                {"kind": "written", "id": "mem-200", "superseded_ids": []},
                                {"kind": "edge_added", "id": "edge-9"},
                                {"kind": "retracted", "id": "mem-100", "replay": false}
                            ]
                        })),
                        "retract" => ok_rpc(json!({
                            "revision": 8,
                            "results": [{"kind": "retracted", "id": "mem-100", "replay": false}]
                        })),
                        "add_edge" => ok_rpc(json!({
                            "revision": 9,
                            "results": [{"kind": "edge_added", "id": "edge-10"}]
                        })),
                        _ => ok_rpc(json!({"revision": 10, "results": []})),
                    }
                }
                "graph_node_erase" => ok_rpc(json!({"id": "mem-100", "erased": true})),
                "graph_traverse" => ok_rpc(json!({
                    "graph": "default",
                    "revision": 9,
                    "hits": [
                        {"id": "mem-100", "score": 1.0, "hops": 0},
                        {"id": "mem-200", "score": 0.9, "hops": 1, "via": "corrects", "from": "mem-100"},
                        {"id": "ent-1", "score": 0.7, "hops": 1, "via": "about", "from": "mem-100"}
                    ]
                })),
                _ => ok_rpc(json!({})),
            }
        })
        .await;

        let s = temp_sys("ops");

        let got = run(&strs(&["get", "mem-100", "--url", &stub.url]), None, &s).await;
        assert_eq!(got.exit_code, 0, "{:?}", got.err);
        let card = got.out.join("\n");
        assert!(card.contains("id:         mem-100"), "{card}");
        assert!(card.contains("type:       decision"), "{card}");
        assert!(card.contains("about:      project:orbit"), "{card}");
        assert!(card.contains("importance: 0.65 (high)"), "{card}");
        assert!(card.contains("attrs:      env=prod"), "{card}");
        assert!(card.contains("links:      supports -> mem-001"), "{card}");
        assert!(
            card.contains("relations:  depends_on -> tool:coolify"),
            "{card}"
        );

        let listed = run(
            &strs(&[
                "list",
                "--about",
                "Project:Orbit",
                "--workspace",
                "superaligned",
                "--url",
                &stub.url,
            ]),
            None,
            &s,
        )
        .await;
        assert_eq!(listed.exit_code, 0, "{:?}", listed.err);
        assert_eq!(
            listed.out,
            [
                "- [decision | id:mem-100 | about project:orbit | ws:superaligned] Orbit deploys via Coolify."
            ]
        );
        assert_eq!(listed.err.len(), 1);
        assert!(listed.err[0].contains("showing 1 memories"));

        let listed_all = run(
            &strs(&["list", "--type", "fact", "--all", "--url", &stub.url]),
            None,
            &s,
        )
        .await;
        assert_eq!(listed_all.exit_code, 0, "{:?}", listed_all.err);
        assert!(listed_all.err.is_empty());
        assert_eq!(listed_all.out.len(), 2);

        let searched = run(
            &strs(&[
                "search", "orbit", "coolify", "--limit", "5", "--url", &stub.url,
            ]),
            None,
            &s,
        )
        .await;
        assert_eq!(searched.exit_code, 0, "{:?}", searched.err);
        assert_eq!(
            searched.out,
            ["1. (4.25) [decision | id:mem-100 | about project:orbit] Orbit deploys via Coolify."]
        );
        assert_eq!(searched.err.len(), 1);
        assert!(searched.err[0].contains("showing 1 hits"));

        let searched_all = run(
            &strs(&["search", "orbit", "coolify", "--all", "--url", &stub.url]),
            None,
            &s,
        )
        .await;
        assert_eq!(searched_all.exit_code, 0, "{:?}", searched_all.err);
        assert!(searched_all.err.is_empty());
        assert_eq!(searched_all.out.len(), 2);
        assert!(searched_all.out[1].contains("mem-101"));

        let search_conflict = run(
            &strs(&[
                "search", "orbit", "--all", "--limit", "5", "--url", &stub.url,
            ]),
            None,
            &s,
        )
        .await;
        assert_eq!(search_conflict.exit_code, 1);
        assert_eq!(
            search_conflict.err,
            ["--all cannot be combined with --limit"]
        );

        let no_update = run(&strs(&["update", "mem-100", "--url", &stub.url]), None, &s).await;
        assert_eq!(no_update.exit_code, 1);
        assert!(no_update.err[0].contains("requires at least one"));

        let updated = run(
            &strs(&[
                "update",
                "mem-100",
                "--attr",
                "env=staging",
                "--unset",
                "old",
                "--link",
                "elaborates:mem-001",
                "--url",
                &stub.url,
            ]),
            None,
            &s,
        )
        .await;
        assert_eq!(updated.exit_code, 0, "{:?}", updated.err);
        assert_eq!(updated.out, ["updated mem-100 (rev 6)"]);

        let corrected = run(
            &strs(&[
                "correct",
                "mem-100",
                "Orbit",
                "now",
                "uses",
                "Fly.io",
                "--about",
                "project:orbit",
                "--workspace",
                "superaligned",
                "--reason",
                "migrated hosts",
                "--url",
                &stub.url,
            ]),
            None,
            &s,
        )
        .await;
        assert_eq!(corrected.exit_code, 0, "{:?}", corrected.err);
        assert_eq!(
            corrected.out,
            ["corrected mem-100 -> mem-200 (retracted old, rev 7)"]
        );

        let corrected_keep = run(
            &strs(&[
                "correct",
                "mem-100",
                "Nuance note",
                "--keep-old",
                "--url",
                &stub.url,
            ]),
            None,
            &s,
        )
        .await;
        assert_eq!(corrected_keep.exit_code, 0, "{:?}", corrected_keep.err);
        assert_eq!(
            corrected_keep.out,
            ["corrected mem-100 -> mem-200 (kept old, rev 7)"]
        );

        let retracted = run(
            &strs(&[
                "retract", "mem-100", "--reason", "outdated", "--url", &stub.url,
            ]),
            None,
            &s,
        )
        .await;
        assert_eq!(retracted.exit_code, 0, "{:?}", retracted.err);
        assert_eq!(retracted.out, ["retracted mem-100 (rev 8)"]);

        let forgotten = run(&strs(&["forget", "mem-100", "--url", &stub.url]), None, &s).await;
        assert_eq!(forgotten.exit_code, 0, "{:?}", forgotten.err);
        assert_eq!(forgotten.out, ["forgotten mem-100"]);

        let linked = run(
            &strs(&["link", "mem-100", "supports", "mem-200", "--url", &stub.url]),
            None,
            &s,
        )
        .await;
        assert_eq!(linked.exit_code, 0, "{:?}", linked.err);
        assert_eq!(
            linked.out,
            ["linked mem-100 -[supports]-> mem-200 (edge edge-10, rev 9)"]
        );

        let nbrs = run(
            &strs(&[
                "neighbors",
                "mem-100",
                "--hops",
                "2",
                "--limit",
                "15",
                "--url",
                &stub.url,
            ]),
            None,
            &s,
        )
        .await;
        assert_eq!(nbrs.exit_code, 0, "{:?}", nbrs.err);
        assert_eq!(
            nbrs.out,
            [
                "- mem-200 (hop 1, score 0.90, via corrects from mem-100)",
                "- ent-1 (hop 1, score 0.70, via about from mem-100)",
            ]
        );

        let calls = seen.lock().map(|g| g.clone()).unwrap_or_default();
        for (name, args) in &calls {
            if name == "graph_apply" {
                assert_valid_graph_apply_args(args);
            }
        }
        assert_eq!(
            calls[1],
            (
                "graph_query".to_owned(),
                json!({
                    "graph": "default",
                    "where": {
                        "contentHash": {"$exists": true},
                        "entityRef": "project:orbit",
                        "workspace": "superaligned"
                    },
                    "order_by": "created",
                    "order": "desc",
                    "limit": 20
                })
            )
        );
        assert_eq!(
            calls[2],
            (
                "graph_query".to_owned(),
                json!({
                    "graph": "default",
                    "type": "fact",
                    "where": {"contentHash": {"$exists": true}},
                    "order_by": "created",
                    "order": "desc",
                    "limit": 1000,
                    "offset": 0
                })
            )
        );
        assert_eq!(
            calls[4],
            (
                "graph_search_lexical".to_owned(),
                json!({"graph": "default", "text": "orbit coolify", "limit": 5})
            )
        );
        assert_eq!(
            calls[5],
            (
                "graph_search_lexical".to_owned(),
                json!({"graph": "default", "text": "orbit coolify", "limit": 1000, "offset": 0})
            )
        );
        assert_eq!(
            calls[6],
            (
                "graph_search_lexical".to_owned(),
                json!({"graph": "default", "text": "orbit coolify", "limit": 1000, "offset": 1})
            )
        );
        assert_eq!(
            calls[7],
            (
                "graph_apply".to_owned(),
                json!({
                    "graph": "default",
                    "operations": [
                        {
                            "op": "update_attributes",
                            "target_id": "mem-100",
                            "patch": {"env": "staging", "old": null}
                        },
                        {
                            "op": "add_links",
                            "target_id": "mem-100",
                            "links": [{"kind": "elaborates", "targetId": "mem-001"}]
                        }
                    ]
                })
            )
        );
        assert_eq!(
            calls[8],
            (
                "graph_apply".to_owned(),
                json!({
                    "graph": "default",
                    "operations": [
                        {
                            "op": "write",
                            "ref_id": "c1",
                            "content": "Orbit now uses Fly.io",
                            "category": "correction",
                            "entity_ref": "project:orbit",
                            "workspace": "superaligned"
                        },
                        {
                            "op": "add_edge",
                            "type": "corrects",
                            "from": "c1",
                            "to": "mem-100"
                        },
                        {
                            "op": "retract",
                            "target_id": "mem-100",
                            "cause": "correction",
                            "reason": "migrated hosts"
                        }
                    ]
                })
            )
        );
        assert_eq!(calls[9].1["operations"].as_array().map(Vec::len), Some(2));
        assert_eq!(
            calls[10],
            (
                "graph_apply".to_owned(),
                json!({
                    "graph": "default",
                    "operations": [{
                        "op": "retract",
                        "target_id": "mem-100",
                        "reason": "outdated"
                    }]
                })
            )
        );
        assert_eq!(
            calls[11],
            (
                "graph_node_erase".to_owned(),
                json!({"graph": "default", "id": "mem-100"})
            )
        );
        assert_eq!(
            calls[12],
            (
                "graph_apply".to_owned(),
                json!({
                    "graph": "default",
                    "operations": [{
                        "op": "add_edge",
                        "type": "supports",
                        "from": "mem-100",
                        "to": "mem-200"
                    }]
                })
            )
        );
        assert_eq!(
            calls[13],
            (
                "graph_traverse".to_owned(),
                json!({
                    "graph": "default",
                    "seeds": ["mem-100"],
                    "direction": "both",
                    "max_hops": 2,
                    "max_nodes": 15
                })
            )
        );

        let _ = std::fs::remove_dir_all(&s.home);
    }

    #[tokio::test]
    async fn memory_edge_cases_json_empty_states_and_error_handling_work() {
        let seen: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_srv = Arc::clone(&seen);
        let stub = super::super::test_http::serve(move |req| {
            let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
            let rpc: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let name = rpc
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let args = rpc
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or(Value::Null);
            if let Ok(mut g) = seen_srv.lock() {
                g.push((name.clone(), args.clone()));
            }
            match name.as_str() {
                "graph_query" => ok_rpc(json!({"graph": "default", "revision": 1, "nodes": [], "has_more": false})),
                "graph_search_lexical" => ok_rpc(json!({"graph": "default", "revision": 1, "hits": [], "has_more": false})),
                "graph_traverse" => ok_rpc(json!({
                    "graph": "default",
                    "revision": 1,
                    "hits": [{"id": "mem-solo", "score": 1.0, "hops": 0}]
                })),
                "graph_apply" => {
                    let op = args
                        .pointer("/operations/0/op")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    match op {
                        "update_attributes" => ok_rpc(json!({
                            "revision": 2,
                            "results": [{"kind": "attributes_updated", "id": "mem-1", "changed": false}]
                        })),
                        "retract" => ok_rpc(json!({
                            "revision": 2,
                            "results": [{"kind": "retracted", "id": "mem-1", "replay": true}]
                        })),
                        _ => ok_rpc(json!({"revision": 2, "results": []})),
                    }
                }
                "graph_node_get" => (
                    200,
                    json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "error": {"code": -32000, "message": "node mem-missing not found", "data": {"code": "not_found"}}
                    })
                    .to_string(),
                ),
                _ => ok_rpc(json!({})),
            }
        })
        .await;

        let s = temp_sys("edge");

        let bare = run(&[], None, &s).await;
        assert_eq!(bare.exit_code, 1);
        assert!(bare.out.join("\n").contains("superaligned memory"));

        let bad_sub = run(&strs(&["bogus"]), None, &s).await;
        assert_eq!(bad_sub.exit_code, 1);
        assert!(bad_sub.err[0].contains("unknown memory command: bogus"));

        let list_default = run(&strs(&["list", "--url", &stub.url]), None, &s).await;
        assert_eq!(list_default.exit_code, 0, "{:?}", list_default.err);
        assert_eq!(list_default.out, ["No memories found."]);

        let list_conflict = run(
            &strs(&["list", "--all", "--limit", "5", "--url", &stub.url]),
            None,
            &s,
        )
        .await;
        assert_eq!(list_conflict.exit_code, 1);
        assert_eq!(list_conflict.err, ["--all cannot be combined with --limit"]);

        let search_empty = run(&strs(&["search", "missing", "--url", &stub.url]), None, &s).await;
        assert_eq!(search_empty.exit_code, 0);
        assert_eq!(search_empty.out, ["No matching memories."]);

        let nbr_empty = run(
            &strs(&[
                "neighbors",
                "mem-solo",
                "--direction",
                "outgoing",
                "--url",
                &stub.url,
            ]),
            None,
            &s,
        )
        .await;
        assert_eq!(nbr_empty.exit_code, 0);
        assert_eq!(nbr_empty.out, ["No neighbors found for mem-solo."]);

        let bad_dir = run(
            &strs(&["neighbors", "mem-1", "--direction", "sideways"]),
            None,
            &s,
        )
        .await;
        assert_eq!(bad_dir.exit_code, 1);
        assert!(bad_dir.err[0].contains("invalid --direction"));

        let bad_hops = run(&strs(&["neighbors", "mem-1", "--hops", "-1"]), None, &s).await;
        assert_eq!(bad_hops.exit_code, 1);
        assert!(bad_hops.err[0].contains("--hops must be a non-negative integer"));

        let unchanged = run(
            &strs(&["update", "mem-1", "--attr", "k=v", "--url", &stub.url]),
            None,
            &s,
        )
        .await;
        assert_eq!(unchanged.exit_code, 0);
        assert_eq!(unchanged.out, ["no changes to mem-1 (rev 2)"]);

        let replayed = run(&strs(&["retract", "mem-1", "--url", &stub.url]), None, &s).await;
        assert_eq!(replayed.exit_code, 0);
        assert_eq!(replayed.out, ["already retracted mem-1 (rev 2)"]);

        let not_found = run(&strs(&["get", "mem-missing", "--url", &stub.url]), None, &s).await;
        assert_eq!(not_found.exit_code, 1);
        assert_eq!(not_found.err, ["node mem-missing not found"]);

        let calls = seen.lock().map(|g| g.clone()).unwrap_or_default();
        assert_eq!(
            calls[0],
            (
                "graph_query".to_owned(),
                json!({
                    "graph": "default",
                    "where": {"contentHash": {"$exists": true}},
                    "order_by": "created",
                    "order": "desc",
                    "limit": 20
                })
            )
        );
        assert_eq!(calls[2].1["direction"], json!("outgoing"));

        for bad in [
            &["list", "--type", "   "][..],
            &["list", "--about", "   "],
            &["list", "--workspace", "   "],
            &["retract", "mem-1", "--reason", "   "],
            &["correct", "mem-1", "fixed", "--reason", "   "],
            &["correct", "mem-1", "fixed", "--workspace", "   "],
        ] {
            let res = run(&strs(bad), None, &s).await;
            assert_eq!(res.exit_code, 1, "{bad:?}");
            assert!(
                res.err[0].contains("must not be empty"),
                "{bad:?}: {:?}",
                res.err
            );
        }

        let _ = std::fs::remove_dir_all(&s.home);
    }

    #[test]
    fn memory_card_renders_retracted_status_when_closed_without_successor() {
        let retracted_with_reason = format_memory_card(
            &json!({
                "id": "mem-r1",
                "type": "fact",
                "content": "Old claim.",
                "invalid_at": "2026-12-09T10:00:00Z",
                "properties": {
                    "status": "active",
                    "supersessionCause": "direct",
                    "retractionReason": "outdated"
                }
            })
            .to_string(),
        )
        .join("\n");
        assert!(
            retracted_with_reason.contains("status:     retracted (outdated)"),
            "{retracted_with_reason}"
        );

        let retracted_plain = format_memory_card(
            &json!({
                "id": "mem-r2",
                "type": "fact",
                "content": "Old claim.",
                "invalid_at": "2026-12-09T10:00:00Z",
                "properties": {
                    "status": "active",
                    "supersessionCause": "correction"
                }
            })
            .to_string(),
        )
        .join("\n");
        assert!(
            retracted_plain.contains("status:     retracted\n"),
            "{retracted_plain}"
        );

        let dep_closed = format_memory_card(
            &json!({
                "id": "mem-r3",
                "type": "fact",
                "content": "Imported claim.",
                "invalid_at": "2026-12-09T10:00:00Z",
                "properties": {
                    "status": "active",
                    "supersessionCause": "dependency"
                }
            })
            .to_string(),
        )
        .join("\n");
        assert!(dep_closed.contains("status:     active\n"), "{dep_closed}");

        let superseded = format_memory_card(
            &json!({
                "id": "mem-r4",
                "type": "fact",
                "content": "Older claim.",
                "invalid_at": "2026-12-09T10:00:00Z",
                "properties": {
                    "status": "active",
                    "supersededBy": "mem-r5"
                }
            })
            .to_string(),
        )
        .join("\n");
        assert!(
            superseded.contains("status:     active (superseded by mem-r5)"),
            "{superseded}"
        );
    }
}

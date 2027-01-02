use std::fs;
use std::path::Path;

use serde_json::{Map, Value};
use superaligned_engine::core::compat::Env;

use crate::cloud::same_cloud_origin;

use super::plan::{
    InstallError, InstallOpts, InstallPlan, InstallTarget, Merge, is_harness_id, is_toml_harness,
    is_yaml_harness, mcp_config_path_in, mcp_key, plan_for_env,
};
use super::yaml::{merge_yaml_doc, registered_yaml, remove_yaml_at};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyResult {
    pub written: Vec<String>,
    pub notes: Vec<String>,
}

fn fail<T>(msg: String) -> Result<T, InstallError> {
    Err(InstallError(msg))
}

type Read = (Option<Map<String, Value>>, bool);

pub(crate) fn read_json_object(target: &str) -> Result<Read, InstallError> {
    let raw = match fs::read_to_string(target) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((None, false)),
        Err(e) => {
            return fail(format!(
                "{target} exists but cannot be read ({e}); fix its permissions before installing."
            ));
        }
    };
    if raw.trim().is_empty() {
        return Ok((Some(Map::new()), false));
    }
    let (parsed, jsonc) = match serde_json::from_str::<Value>(&raw) {
        Ok(v) => (v, false),
        Err(strict) => match serde_json::from_str::<Value>(&strip_jsonc(&raw)) {
            Ok(v) => (v, true),
            Err(_) => {
                return fail(format!(
                    "{target} exists but is not valid JSON ({strict}). Fix or move it before installing; overwriting it would lose its other settings."
                ));
            }
        },
    };
    match parsed {
        Value::Object(entries) => Ok((Some(entries), jsonc)),
        _ => fail(format!(
            "{target} exists but is not a JSON object. Move it before installing."
        )),
    }
}

#[must_use]
pub fn strip_jsonc(raw: &str) -> String {
    let c: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    let mut in_str = false;
    let mut esc = false;
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if in_str {
            out.push(ch);
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if ch == '"' {
            in_str = true;
            out.push(ch);
            i += 1;
            continue;
        }
        if ch == '/' && c.get(i + 1) == Some(&'/') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            out.push('\n');
            i += 1;
            continue;
        }
        if ch == '/' && c.get(i + 1) == Some(&'*') {
            i += 2;
            while i < c.len() && !(c[i] == '*' && c.get(i + 1) == Some(&'/')) {
                i += 1;
            }
            i += 1;
            out.push(' ');
            i += 1;
            continue;
        }
        out.push(ch);
        i += 1;
    }
    strip_trailing_commas(&out)
}

fn strip_trailing_commas(raw: &str) -> String {
    let c: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    let mut in_str = false;
    let mut esc = false;
    for i in 0..c.len() {
        let ch = c[i];
        if in_str {
            out.push(ch);
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        if ch == '"' {
            in_str = true;
            out.push(ch);
            continue;
        }
        if ch == ',' {
            let mut next = i + 1;
            while next < c.len() && c[next].is_whitespace() {
                next += 1;
            }
            if matches!(c.get(next), Some('}') | Some(']')) {
                continue;
            }
        }
        out.push(ch);
    }
    out
}

type Obj = Map<String, Value>;

fn write_path(root: &Obj, path: &[&str], val: Value) -> Obj {
    let Some((head, rest)) = path.split_first() else {
        return root.clone();
    };
    let mut out = root.clone();
    if rest.is_empty() {
        out.insert((*head).to_owned(), val);
        return out;
    }
    let base: Obj = match root.get(*head) {
        Some(Value::Object(o)) => o.clone(),
        _ => Map::new(),
    };
    out.insert(
        (*head).to_owned(),
        Value::Object(write_path(&base, rest, val)),
    );
    out
}

fn own_command_args(entry: &Value) -> Option<Vec<&str>> {
    let f = entry.as_object()?;
    let typed = f
        .get("type")
        .is_none_or(|t| matches!(t.as_str(), Some("stdio" | "local")));
    let argv: Vec<&str> = match (f.get("command").or_else(|| f.get("cmd")), f.get("args")) {
        (Some(Value::String(c)), Some(Value::Array(a))) => std::iter::once(c.as_str())
            .chain(a.iter().filter_map(Value::as_str))
            .collect(),
        (Some(Value::Array(c)), None) => c.iter().filter_map(Value::as_str).collect(),
        _ => return None,
    };
    let (cmd, rest) = argv.split_first()?;
    let stem = cmd.rsplit(['/', '\\']).next().unwrap_or(cmd);
    let stem = stem.strip_suffix(".exe").unwrap_or(stem);
    let current = std::env::current_exe()
        .ok()
        .is_some_and(|p| p.to_string_lossy() == *cmd);
    (typed
        && (current
            || matches!(
                stem.to_ascii_lowercase().as_str(),
                "memory" | "bfm" | "superaligned" | "superaligned-desktop"
            )))
    .then(|| rest.to_vec())
}

fn is_bridge_entry(key: &str, entry: &Value) -> bool {
    is_superaligned_key(key)
        && own_command_args(entry)
            .is_some_and(|args| matches!(args.as_slice(), ["mcp", id, ..] if is_harness_id(id)))
}

fn is_superaligned_key(key: &str) -> bool {
    key == "superaligned" || key.starts_with("superaligned-local")
}

fn is_legacy_key(key: &str) -> bool {
    matches!(key, "bfm" | "memory") || key.starts_with("bfm-local")
}

pub(crate) fn http_mcp_url(entry: &Value) -> Option<url::Url> {
    let f = entry.as_object()?;
    if f.contains_key("command") || f.contains_key("cmd") {
        return None;
    }
    let raw = f
        .get("url")
        .or_else(|| f.get("httpUrl"))
        .or_else(|| f.get("serverUrl"))
        .or_else(|| f.get("uri"))
        .and_then(Value::as_str)?;
    url::Url::parse(raw).ok().filter(|u| {
        matches!(u.scheme(), "http" | "https") && u.path().trim_end_matches('/').ends_with("/mcp")
    })
}

fn is_loopback(u: &url::Url) -> bool {
    match u.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

#[must_use]
pub fn is_current_mcp_client(key: &str, entry: &Value) -> bool {
    if own_command_args(entry).is_some_and(|args| args.first() == Some(&"mcp-bridge"))
        || is_bridge_entry(key, entry)
    {
        return true;
    }
    let Some(u) = http_mcp_url(entry) else {
        return false;
    };
    is_superaligned_key(key) || (is_legacy_key(key) && is_loopback(&u))
}

pub(crate) fn servers_at<'a>(doc: &'a Obj, key: &[&str]) -> Option<&'a Obj> {
    let (last, path) = key.split_last()?;
    let mut o = doc;
    for k in path {
        o = o.get(*k)?.as_object()?;
    }
    o.get(*last)?.as_object()
}

pub(crate) fn mcp_bearer_token(entry: &Value) -> Option<String> {
    let f = entry.as_object()?;
    for key in ["headers", "http_headers"] {
        let Some(headers) = f.get(key).and_then(Value::as_object) else {
            continue;
        };
        for (hk, hv) in headers {
            if !hk.eq_ignore_ascii_case("authorization") {
                continue;
            }
            let Some(raw) = hv.as_str().map(str::trim) else {
                continue;
            };
            if raw
                .get(..7)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("bearer "))
            {
                let tok = raw[7..].trim();
                if !tok.is_empty() {
                    return Some(tok.to_owned());
                }
            }
        }
    }
    None
}

pub(crate) fn registered_in_raw(harness: &str, raw: &str) -> Vec<(String, Value)> {
    if is_yaml_harness(harness) {
        return registered_yaml(raw, mcp_key(harness));
    }
    let doc: Value = if is_toml_harness(harness) {
        match superaligned_engine::core::toml_json::parse(raw) {
            Ok(v) => v,
            Err(_) => return Vec::new(),
        }
    } else {
        match serde_json::from_str(&strip_jsonc(raw)) {
            Ok(v) => v,
            Err(_) => return Vec::new(),
        }
    };
    let Some(obj) = doc.as_object() else {
        return Vec::new();
    };
    servers_at(obj, mcp_key(harness))
        .map(|servers| {
            servers
                .iter()
                .filter(|(k, v)| is_current_mcp_client(k, v))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn registered_keys_in_raw(harness: &str, raw: &str) -> Vec<String> {
    registered_in_raw(harness, raw)
        .into_iter()
        .map(|(k, _)| k)
        .collect()
}

pub(crate) fn reaches_cloud_in_raw(harness: &str, raw: &str, cloud_url: &str) -> bool {
    registered_in_raw(harness, raw).iter().any(|(k, v)| {
        is_bridge_entry(k, v)
            || http_mcp_url(v).is_some_and(|u| same_cloud_origin(u.as_str(), cloud_url))
    })
}

pub(crate) fn is_registered_in_raw(harness: &str, raw: &str) -> bool {
    !registered_keys_in_raw(harness, raw).is_empty()
}

pub(crate) fn slot(servers: &Obj, name: &str) -> String {
    let free = |k: &str| servers.get(k).is_none_or(|v| is_current_mcp_client(k, v));
    if free(name) {
        return name.to_owned();
    }
    let mut target = format!("{name}-local");
    let mut n = 2;
    while !free(&target) {
        target = format!("{name}-local-{n}");
        n += 1;
    }
    target
}

fn merge_mcp_servers(
    existing: Option<&Obj>,
    incoming: &Obj,
    key: &[&str],
) -> Result<Obj, InstallError> {
    let Some(incoming_servers) = servers_at(incoming, key) else {
        return fail("planned config has no MCP servers object to merge".to_owned());
    };
    let mut servers: Obj = existing
        .and_then(|o| servers_at(o, key))
        .cloned()
        .unwrap_or_default();
    let mut kept = Vec::new();
    for (name, entry) in incoming_servers {
        let target = slot(&servers, name);
        servers.insert(target.clone(), entry.clone());
        kept.push(target);
    }
    servers.retain(|k, v| kept.contains(k) || !is_current_mcp_client(k, v));
    Ok(write_path(
        existing.unwrap_or(&Map::new()),
        key,
        Value::Object(servers),
    ))
}

fn merge_toml_mcp(path: &str, incoming: &str, key: &[&str]) -> Result<String, InstallError> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return fail(format!("{path} exists but cannot be read ({e})")),
    };
    let bad = |e: String| {
        InstallError(format!(
            "{path} exists but is not valid TOML ({e}). Fix or move it before installing; overwriting it would lose its other settings."
        ))
    };
    let mut doc: toml_edit::DocumentMut = raw
        .parse()
        .map_err(|e: toml_edit::TomlError| bad(e.to_string()))?;
    let cur = superaligned_engine::core::toml_json::parse(&raw).map_err(bad)?;
    let mut servers = cur
        .as_object()
        .and_then(|o| servers_at(o, key))
        .cloned()
        .unwrap_or_default();
    let inc = superaligned_engine::core::toml_json::parse(incoming).map_err(InstallError)?;
    let Some(add) = inc.as_object().and_then(|o| servers_at(o, key)) else {
        return fail("planned config has no MCP servers table to merge".to_owned());
    };
    let mut t: &mut dyn toml_edit::TableLike = doc.as_table_mut();
    let mut in_inline = false;
    for k in key {
        let missing = if in_inline {
            toml_edit::Item::Value(toml_edit::Value::InlineTable(toml_edit::InlineTable::new()))
        } else {
            let mut fresh = toml_edit::Table::new();
            fresh.set_implicit(true);
            toml_edit::Item::Table(fresh)
        };
        let next = t.entry(k).or_insert(missing);
        in_inline = next.is_inline_table();
        t = next
            .as_table_like_mut()
            .ok_or_else(|| InstallError(format!("{path}: {k} is not a table")))?;
    }
    let mut kept = Vec::new();
    for (name, entry) in add {
        let target = slot(&servers, name);
        let Some(item) = superaligned_engine::core::toml_json::json_to_item(entry) else {
            continue;
        };
        let item = if in_inline {
            match item.into_value() {
                Ok(v) => toml_edit::Item::Value(v),
                Err(_) => continue,
            }
        } else {
            item
        };
        t.insert(&target, item);
        servers.insert(target.clone(), entry.clone());
        kept.push(target);
    }
    let doomed: Vec<String> = servers
        .iter()
        .filter(|(k, v)| !kept.contains(k) && is_current_mcp_client(k, v))
        .map(|(k, _)| k.clone())
        .collect();
    for k in &doomed {
        t.remove(k);
        servers.remove(k);
    }
    Ok(doc.to_string())
}

fn io_err(target: &str, e: std::io::Error) -> InstallError {
    InstallError(format!("{target}: {e}"))
}

pub fn write_atomic(target: &str, contents: &str, mode: u32) -> Result<(), InstallError> {
    aclp_hooks::files::write_atomic(Path::new(target), contents, mode)
        .map_err(|e| InstallError(format!("{target}: {e}")))
}

pub(crate) fn backup_jsonc(target: &str) -> Result<String, InstallError> {
    let raw = fs::read_to_string(target).map_err(|e| io_err(target, e))?;
    let bak = aclp_hooks::files::write_backup(Path::new(target), &raw)
        .map_err(|e| InstallError(format!("{target}.memory-bak: {e}")))?;
    Ok(format!(
        "{target} was rewritten as plain JSON, so its comments and trailing commas are gone; the original is at {}",
        bak.display()
    ))
}

fn ensure_codex_hooks_feature(raw: &str, dry_run: bool) -> Result<(String, String), InstallError> {
    let mut doc: toml_edit::DocumentMut = raw.parse().map_err(|e: toml_edit::TomlError| {
        InstallError(format!("could not update Codex [features] hooks: {e}"))
    })?;
    let features_item = doc
        .entry("features")
        .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()));
    let Some(features) = features_item.as_table_like_mut() else {
        return Ok((
            raw.to_owned(),
            "warning: Codex `features` is not a table and was left unchanged; run `codex features enable hooks` and approve hooks via /hooks before they run.".to_owned(),
        ));
    };
    if let Some(hooks_item) = features.get("hooks") {
        return match hooks_item.as_bool() {
            Some(true) => Ok((
                raw.to_owned(),
                "Codex [features] hooks = true is enabled; run /hooks in Codex to review and approve hooks before they run.".to_owned(),
            )),
            Some(false) => Ok((
                raw.to_owned(),
                "warning: Codex [features] hooks is explicitly set to false and was left unchanged; run `codex features enable hooks` and approve hooks via /hooks to enable them.".to_owned(),
            )),
            None => Ok((
                raw.to_owned(),
                "warning: Codex [features] hooks is not a boolean and was left unchanged; run `codex features enable hooks` and approve hooks via /hooks to enable them.".to_owned(),
            )),
        };
    }
    features.insert("hooks", toml_edit::value(true));
    let verb = if dry_run { "would enable" } else { "enabled" };
    Ok((
        doc.to_string(),
        format!(
            "{verb} [features] hooks = true in Codex config; run /hooks in Codex to review and approve hooks before they run."
        ),
    ))
}

pub fn ensure_codex_hooks_feature_in_file(
    path: &str,
    dry_run: bool,
) -> Result<(bool, String), InstallError> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return fail(format!("{path} exists but cannot be read ({e})")),
    };
    let (updated, note) = ensure_codex_hooks_feature(&raw, dry_run)?;
    let changed = updated != raw;
    if changed && !dry_run {
        let mode = crate::platform::mode(Path::new(path)).unwrap_or(0o600);
        write_atomic(path, &updated, mode)?;
    }
    Ok((changed, note))
}

fn apply_target(t: &InstallTarget) -> Result<Option<String>, InstallError> {
    let key = match t.merge {
        Merge::Toml(key) => {
            let out = merge_toml_mcp(&t.path, &t.contents, key)?;
            write_atomic(&t.path, &out, t.mode)?;
            return Ok(None);
        }
        Merge::Yaml(key) => {
            let out = merge_yaml_doc(&t.path, &t.contents, key)?;
            write_atomic(&t.path, &out, t.mode)?;
            return Ok(None);
        }
        Merge::Json(key) => key,
    };
    let (existing, jsonc) = read_json_object(&t.path)?;
    let incoming = match serde_json::from_str::<Value>(&t.contents) {
        Ok(Value::Object(o)) => o,
        _ => {
            return fail(format!(
                "planned config for {} is not a JSON object",
                t.path
            ));
        }
    };
    let merged = merge_mcp_servers(existing.as_ref(), &incoming, key)?;
    let out = format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(merged)).unwrap_or_default()
    );
    let note = if jsonc {
        Some(backup_jsonc(&t.path)?)
    } else {
        None
    };
    write_atomic(&t.path, &out, t.mode)?;
    Ok(note)
}

pub fn apply(plan: &InstallPlan) -> Result<ApplyResult, InstallError> {
    let mut written = Vec::new();
    let mut notes = Vec::new();
    for t in &plan.targets {
        if let Some(n) = apply_target(t)? {
            notes.push(n);
        }
        written.push(t.path.clone());
    }
    notes.extend(plan.notes.iter().cloned());
    Ok(ApplyResult { written, notes })
}

pub fn connect(opts: &InstallOpts, env: &Env) -> Result<ApplyResult, InstallError> {
    let plan = plan_for_env(opts, env)?;
    apply(&plan)
}

fn remove_json_at(obj: &mut Obj, key: &[&str]) -> bool {
    let Some((head, rest)) = key.split_first() else {
        return false;
    };
    let Some(Value::Object(child)) = obj.get_mut(*head) else {
        return false;
    };
    let changed = if rest.is_empty() {
        let doomed: Vec<String> = child
            .iter()
            .filter(|(k, v)| is_current_mcp_client(k, v))
            .map(|(k, _)| k.clone())
            .collect();
        if doomed.is_empty() {
            false
        } else {
            for k in doomed {
                child.remove(&k);
            }
            true
        }
    } else {
        remove_json_at(child, rest)
    };
    if changed && child.is_empty() {
        obj.remove(*head);
    }
    changed
}

fn remove_toml_table(
    table: &mut dyn toml_edit::TableLike,
    key: &[&str],
    doomed: &[String],
) -> bool {
    let Some((head, rest)) = key.split_first() else {
        return false;
    };
    let Some(child) = table.get_mut(head) else {
        return false;
    };
    let (changed, empty) = if rest.is_empty() {
        let Some(leaf) = child.as_table_like_mut() else {
            return false;
        };
        let mut removed = false;
        for k in doomed {
            if leaf.remove(k).is_some() {
                removed = true;
            }
        }
        (removed, leaf.is_empty())
    } else {
        let Some(sub) = child.as_table_like_mut() else {
            return false;
        };
        let changed = remove_toml_table(sub, rest, doomed);
        (changed, sub.is_empty())
    };
    if changed && empty {
        table.remove(head);
    }
    changed
}

fn remove_toml_at(path: &str, key: &[&str], remove_if_empty: bool) -> Result<bool, InstallError> {
    let raw = match fs::read_to_string(path) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return fail(format!("{path} exists but cannot be read ({e})")),
    };
    if raw.trim().is_empty() {
        return Ok(false);
    }
    let bad = |e: String| {
        InstallError(format!(
            "{path} exists but is not valid TOML ({e}). Fix or move it before uninstalling."
        ))
    };
    let parsed = superaligned_engine::core::toml_json::parse(&raw).map_err(bad)?;
    let doomed: Vec<String> = parsed
        .as_object()
        .and_then(|o| servers_at(o, key))
        .map(|s| {
            s.iter()
                .filter(|(k, v)| is_current_mcp_client(k, v))
                .map(|(k, _)| k.clone())
                .collect()
        })
        .unwrap_or_default();
    if doomed.is_empty() {
        return Ok(false);
    }
    let mut doc: toml_edit::DocumentMut = raw
        .parse()
        .map_err(|e: toml_edit::TomlError| bad(e.to_string()))?;
    if !remove_toml_table(doc.as_table_mut(), key, &doomed) {
        return Ok(false);
    }
    let body = doc.to_string();
    if remove_if_empty && body.trim().is_empty() {
        fs::remove_file(path).map_err(|e| io_err(path, e))?;
        return Ok(true);
    }
    let mode = crate::platform::mode(Path::new(path)).unwrap_or(0o600);
    write_atomic(path, &body, mode)?;
    Ok(true)
}

pub fn disconnect(
    harness: &str,
    home: &str,
    env: &Env,
    remove_if_empty: bool,
) -> Result<Option<(String, Option<String>)>, InstallError> {
    if !is_harness_id(harness) {
        return fail(format!("unknown agent: {harness}"));
    }
    let path = mcp_config_path_in(harness, home, env);
    let key = mcp_key(harness);
    if is_toml_harness(harness) {
        return remove_toml_at(&path, key, remove_if_empty)
            .map(|changed| changed.then_some((path, None)));
    }
    if is_yaml_harness(harness) {
        return remove_yaml_at(&path, key, remove_if_empty)
            .map(|changed| changed.then_some((path, None)));
    }
    let (Some(mut root), jsonc) = read_json_object(&path)? else {
        return Ok(None);
    };
    if !remove_json_at(&mut root, key) {
        return Ok(None);
    }
    if remove_if_empty && root.is_empty() {
        fs::remove_file(&path).map_err(|e| io_err(&path, e))?;
        return Ok(Some((path, None)));
    }
    let mode = crate::platform::mode(Path::new(&path)).unwrap_or(0o600);
    let out = format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(root)).unwrap_or_default()
    );
    let note = if jsonc {
        Some(backup_jsonc(&path)?)
    } else {
        None
    };
    write_atomic(&path, &out, mode)?;
    Ok(Some((path, note)))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    const BIN: &str = "/opt/memory/bin/memory";
    fn mcp_config(servers: Vec<(&str, Value)>) -> Map<String, Value> {
        vec![(
            "mcpServers".to_owned(),
            Value::Object(
                servers
                    .into_iter()
                    .map(|(name, entry)| (name.to_owned(), entry))
                    .collect(),
            ),
        )]
        .into_iter()
        .collect()
    }

    fn server_entry(command: &str, args: &[&str]) -> Value {
        Value::Object(
            vec![
                ("command".to_owned(), Value::String(command.to_owned())),
                (
                    "args".to_owned(),
                    Value::Array(
                        args.iter()
                            .map(|arg| Value::String((*arg).to_owned()))
                            .collect(),
                    ),
                ),
            ]
            .into_iter()
            .collect(),
        )
    }

    #[test]
    fn mcp_merge_preserves_unowned_name_collisions() {
        let foreign = server_entry("/usr/bin/foreign", &["serve"]);
        let foreign_old_key = server_entry("/usr/bin/other", &["mcp"]);
        let existing = mcp_config(vec![
            ("memory", foreign.clone()),
            ("other", foreign_old_key.clone()),
        ]);
        let current = Value::Object(
            vec![
                ("type".to_owned(), Value::String("stdio".to_owned())),
                ("command".to_owned(), Value::String(BIN.to_owned())),
                (
                    "args".to_owned(),
                    Value::Array(vec![Value::String("mcp-bridge".to_owned())]),
                ),
            ]
            .into_iter()
            .collect(),
        );
        let incoming = mcp_config(vec![("memory", current)]);
        let merged = merge_mcp_servers(Some(&existing), &incoming, &["mcpServers"])
            .unwrap_or_else(|error| panic!("{error}"));
        let servers = merged
            .get("mcpServers")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("merged config has no mcpServers object"));
        assert_eq!(servers.get("memory"), Some(&foreign));
        assert_eq!(servers.get("other"), Some(&foreign_old_key));
        assert!(servers.get("memory-local").is_some());
    }

    fn bridge(command: &str) -> Value {
        Value::Object(
            vec![
                ("type".to_owned(), Value::String("stdio".to_owned())),
                ("command".to_owned(), Value::String(command.to_owned())),
                (
                    "args".to_owned(),
                    Value::Array(vec![Value::String("mcp-bridge".to_owned())]),
                ),
            ]
            .into_iter()
            .collect(),
        )
    }

    #[test]
    fn mcp_bearer_token_is_utf8_safe() {
        assert_eq!(mcp_bearer_token(&serde_json::json!({})), None);
        assert_eq!(
            mcp_bearer_token(&serde_json::json!({
                "headers": { "Authorization": "éééé1234" }
            })),
            None
        );
        assert_eq!(
            mcp_bearer_token(&serde_json::json!({
                "headers": { "authorization": "bearer tok-abc" }
            })),
            Some("tok-abc".to_owned())
        );
        assert_eq!(
            mcp_bearer_token(&serde_json::json!({
                "http_headers": { "Authorization": "Bearer tok-xyz" }
            })),
            Some("tok-xyz".to_owned())
        );
    }

    #[test]
    fn a_foreign_memory_entry_stays_and_a_foreign_bfm_entry_is_not_overwritten() {
        let foreign = server_entry("/usr/bin/foreign", &["serve"]);
        let existing = mcp_config(vec![("memory", foreign.clone()), ("bfm", foreign.clone())]);
        let incoming = mcp_config(vec![("bfm", bridge("/opt/bin/bfm"))]);
        let merged = merge_mcp_servers(Some(&existing), &incoming, &["mcpServers"])
            .unwrap_or_else(|error| panic!("{error}"));
        let servers = merged
            .get("mcpServers")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("no mcpServers"));
        assert_eq!(servers.get("memory"), Some(&foreign));
        assert_eq!(servers.get("bfm"), Some(&foreign));
        assert_eq!(servers.get("bfm-local"), Some(&bridge("/opt/bin/bfm")));
    }

    struct Home(PathBuf);

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl Home {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("nm-install-{}", uuid::Uuid::new_v4()));
            let _ = fs::create_dir_all(&p);
            Home(p)
        }
        fn s(&self) -> String {
            self.0.to_string_lossy().into_owned()
        }
    }

    #[test]
    fn codex_toml_keeps_its_comments_and_a_foreign_bfm_server() {
        let h = Home::new();
        let p = format!("{}/config.toml", h.s());
        let raw = "# mine\nmodel = \"o3\"\n\n[mcp_servers.bfm]\ncommand = \"/usr/bin/other\"\nargs = [\"serve\"]\n";
        let _ = fs::write(&p, raw);
        let inc = "[mcp_servers.bfm]\ncommand = \"/opt/bin/bfm\"\nargs = [\"mcp-bridge\"]\n";
        let out = merge_toml_mcp(&p, inc, &["mcp_servers"]).unwrap_or_else(|e| panic!("{e}"));
        assert!(out.starts_with("# mine\nmodel = \"o3\"\n"), "{out}");
        let doc =
            superaligned_engine::core::toml_json::parse(&out).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc["mcp_servers"]["bfm"]["command"], "/usr/bin/other");
        assert_eq!(doc["mcp_servers"]["bfm-local"]["command"], "/opt/bin/bfm");
        let _ = fs::write(&p, &out);
        let again = merge_toml_mcp(&p, inc, &["mcp_servers"]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(again, out, "a second install changes nothing");
    }

    #[test]
    fn http_and_legacy_bridge_entries_are_recognised_without_touching_foreign_servers() {
        let legacy_oc =
            serde_json::json!({"type": "local", "command": ["/opt/bin/bfm", "mcp-bridge"]});
        assert!(is_current_mcp_client("bfm", &legacy_oc));
        let desktop = serde_json::json!({"command": "/Applications/Superaligned.app/Contents/MacOS/superaligned", "args": ["mcp-bridge", "/x/harness.toml"]});
        assert!(is_current_mcp_client("superaligned", &desktop));
        let dev_desktop = serde_json::json!({"command": "/Users/dev/target/debug/superaligned-desktop", "args": ["mcp-bridge", "/x/harness.toml"]});
        assert!(is_current_mcp_client("superaligned", &dev_desktop));
        let http_sa = serde_json::json!({"type": "http", "url": "http://127.0.0.1:8787/mcp"});
        assert!(is_current_mcp_client("superaligned", &http_sa));
        assert!(is_current_mcp_client("bfm", &http_sa));
        assert!(!is_current_mcp_client("browser", &http_sa));
        let remote =
            serde_json::json!({"type": "http", "url": "https://mcp.example-memory.com/mcp"});
        assert!(!is_current_mcp_client("memory", &remote));
        assert!(!is_current_mcp_client("bfm-local", &remote));
        assert!(is_current_mcp_client("superaligned", &remote));
        let localhost = serde_json::json!({"url": "http://localhost:8787/mcp"});
        assert!(is_current_mcp_client("memory", &localhost));
        let qwen_http = serde_json::json!({"httpUrl": "http://127.0.0.1:8787/mcp"});
        assert!(is_current_mcp_client("superaligned", &qwen_http));
        let agy_http =
            serde_json::json!({"disabled": false, "serverUrl": "http://127.0.0.1:8787/mcp"});
        assert!(is_current_mcp_client("superaligned", &agy_http));
        assert!(!is_current_mcp_client("tabsmith", &agy_http));
        let other = serde_json::json!({"type": "local", "command": ["npx", "x"]});
        assert!(!is_current_mcp_client("superaligned", &other));
    }

    #[test]
    fn connect_and_disconnect_keep_a_third_party_memory_server() {
        let remote = "https://mcp.example-memory.com/mcp";
        let cases = [
            (
                "claude-code",
                format!(
                    "{{\"mcpServers\":{{\"memory\":{{\"type\":\"http\",\"url\":\"{remote}\"}}}}}}\n"
                ),
            ),
            ("plasma", format!("[mcp.memory]\nurl = \"{remote}\"\n")),
            (
                "hermes",
                format!("mcp_servers:\n  memory:\n    url: {remote}\n"),
            ),
        ];
        for (harness, initial) in cases {
            let h = Home::new();
            let env = Env::default();
            let path = PathBuf::from(mcp_config_path_in(harness, &h.s(), &env));
            let _ = fs::create_dir_all(path.parent().unwrap_or(Path::new(".")));
            let _ = fs::write(&path, &initial);
            let opts = InstallOpts {
                harness: harness.to_owned(),
                url: "http://127.0.0.1:8787".to_owned(),
                token: None,
                home: h.s(),
                ..InstallOpts::default()
            };
            for _ in 0..2 {
                connect(&opts, &env).unwrap_or_else(|e| panic!("{harness}: {e}"));
                let raw = fs::read_to_string(&path).unwrap_or_default();
                assert!(raw.contains(remote), "{harness}: {raw}");
                assert_eq!(
                    registered_keys_in_raw(harness, &raw),
                    vec!["superaligned".to_owned()],
                    "{harness}: {raw}"
                );
            }
            disconnect(harness, &h.s(), &env, true).unwrap_or_else(|e| panic!("{harness}: {e}"));
            let raw = fs::read_to_string(&path).unwrap_or_default();
            assert!(raw.contains(remote), "{harness}: {raw}");
            assert!(!is_registered_in_raw(harness, &raw), "{harness}: {raw}");
        }
    }

    #[test]
    fn plasma_toml_connect_and_disconnect_preserve_sibling_mcp_servers() {
        let h = Home::new();
        let env = Env::default();
        let path = PathBuf::from(mcp_config_path_in("plasma", &h.s(), &env));
        let _ = fs::create_dir_all(path.parent().unwrap_or(Path::new(".")));
        let initial = "# plasma config\nmodel = \"demo\"\n\n[mcp.browser]\nurl = \"http://127.0.0.1:47390/mcp\"\n\n[mcp.bfm]\nurl = \"http://127.0.0.1:8787/mcp\"\n";
        let _ = fs::write(&path, initial);

        let plan = super::super::plan::plan_for_env(
            &super::super::plan::InstallOpts {
                harness: "plasma".to_owned(),
                url: "http://127.0.0.1:8787".to_owned(),
                token: None,
                home: h.s(),
                ..InstallOpts::default()
            },
            &env,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        apply(&plan).unwrap_or_else(|e| panic!("{e}"));
        let connected = fs::read_to_string(&path).unwrap_or_default();
        assert!(
            connected.starts_with("# plasma config\nmodel = \"demo\"\n"),
            "{connected}"
        );
        assert!(is_registered_in_raw("plasma", &connected), "{connected}");
        let doc = superaligned_engine::core::toml_json::parse(&connected)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc["mcp"]["browser"]["url"], "http://127.0.0.1:47390/mcp");
        assert!(doc["mcp"].get("bfm").is_none(), "{connected}");
        assert_eq!(
            doc["mcp"]["superaligned"],
            serde_json::json!({"url": "http://127.0.0.1:8787/mcp?tools=core"})
        );

        let removed = disconnect("plasma", &h.s(), &env, true).unwrap_or_else(|e| panic!("{e}"));
        assert!(removed.is_some());
        let after = fs::read_to_string(&path).unwrap_or_default();
        assert!(!is_registered_in_raw("plasma", &after), "{after}");
        let doc_after =
            superaligned_engine::core::toml_json::parse(&after).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            doc_after["mcp"]["browser"]["url"],
            "http://127.0.0.1:47390/mcp"
        );
    }

    #[test]
    fn connect_and_disconnect_preserve_unrelated_keys_and_prune_empty_parents() {
        let h = Home::new();
        let env = Env::default();
        let claw_path = PathBuf::from(mcp_config_path_in("openclaw", &h.s(), &env));
        let _ = fs::create_dir_all(claw_path.parent().unwrap_or(Path::new(".")));
        let _ = fs::write(&claw_path, "{\n  \"gateway\": {\"port\": 3000}\n}\n");

        let codex_path = PathBuf::from(mcp_config_path_in("codex", &h.s(), &env));
        let _ = fs::create_dir_all(codex_path.parent().unwrap_or(Path::new(".")));
        let _ = fs::write(&codex_path, "# comment\nmodel = \"o3\"\n");

        for harness in super::super::plan::HARNESS_IDS {
            let res = connect(
                &InstallOpts {
                    harness: harness.to_owned(),
                    url: "http://127.0.0.1:8787".to_owned(),
                    token: Some("tok_1".to_owned()),
                    home: h.s(),
                    ..InstallOpts::default()
                },
                &env,
            )
            .unwrap_or_else(|e| panic!("{harness}: {e}"));
            assert_eq!(res.written.len(), 1, "{harness}: {:?}", res.written);
            assert!(!res.written.iter().any(|p| p.ends_with("harness.toml")));
            assert!(
                !Path::new(&format!("{}/.superaligned/harness.toml", h.s())).exists(),
                "harness.toml must not be created"
            );
        }

        let claw_body: Value =
            serde_json::from_str(&fs::read_to_string(&claw_path).unwrap_or_default())
                .unwrap_or_default();
        assert_eq!(claw_body["gateway"]["port"], 3000);
        assert_eq!(
            claw_body["mcp"]["servers"]["superaligned"],
            serde_json::json!({
                "transport": "streamable-http",
                "url": "http://127.0.0.1:8787/mcp?tools=core",
                "headers": {"Authorization": "Bearer tok_1"}
            })
        );

        for harness in super::super::plan::HARNESS_IDS {
            let removed = disconnect(harness, &h.s(), &env, true)
                .unwrap_or_else(|e| panic!("{harness}: {e}"));
            assert!(removed.is_some(), "{harness}");
        }

        let claw_after: Value =
            serde_json::from_str(&fs::read_to_string(&claw_path).unwrap_or_default())
                .unwrap_or_default();
        assert_eq!(claw_after, serde_json::json!({"gateway": {"port": 3000}}));
        let codex_after = fs::read_to_string(&codex_path).unwrap_or_default();
        assert!(codex_after.contains("# comment\nmodel = \"o3\""));
        assert!(!codex_after.contains("mcp_servers"));
        assert!(
            !Path::new(&mcp_config_path_in("antigravity", &h.s(), &env)).exists(),
            "empty newly created config should be removed when remove_if_empty=true"
        );
    }

    #[test]
    fn codex_inline_table_connect_and_disconnect() {
        let h = Home::new();
        let env = Env::default();
        let codex_path = PathBuf::from(mcp_config_path_in("codex", &h.s(), &env));
        let _ = fs::create_dir_all(codex_path.parent().unwrap_or(Path::new(".")));

        let raw_with_other = "model = \"o3\"\nmcp_servers = { bfm = { command = \"/opt/bin/bfm\", args = [\"mcp-bridge\"] }, other = { command = \"/usr/bin/true\", args = [] } }\n";
        let _ = fs::write(&codex_path, raw_with_other);
        let removed = disconnect("codex", &h.s(), &env, true).unwrap_or_else(|e| panic!("{e}"));
        assert!(removed.is_some());
        let after = fs::read_to_string(&codex_path).unwrap_or_default();
        let doc =
            superaligned_engine::core::toml_json::parse(&after).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc["model"], "o3");
        assert!(doc["mcp_servers"].get("bfm").is_none(), "{after}");
        assert_eq!(doc["mcp_servers"]["other"]["command"], "/usr/bin/true");
        assert!(!is_registered_in_raw("codex", &after));

        let res = connect(
            &InstallOpts {
                harness: "codex".to_owned(),
                url: "http://127.0.0.1:8787".to_owned(),
                token: None,
                home: h.s(),
                ..InstallOpts::default()
            },
            &env,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(!res.written.is_empty());
        let connected = fs::read_to_string(&codex_path).unwrap_or_default();
        assert!(is_registered_in_raw("codex", &connected), "{connected}");
        let doc2 = superaligned_engine::core::toml_json::parse(&connected)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc2["mcp_servers"]["other"]["command"], "/usr/bin/true");
        assert_eq!(
            doc2["mcp_servers"]["superaligned"]["url"],
            "http://127.0.0.1:8787/mcp?tools=core"
        );

        let removed2 = disconnect("codex", &h.s(), &env, true).unwrap_or_else(|e| panic!("{e}"));
        assert!(removed2.is_some());
        let after2 = fs::read_to_string(&codex_path).unwrap_or_default();
        assert!(!is_registered_in_raw("codex", &after2), "{after2}");

        let only_bfm =
            "mcp_servers = { bfm = { command = \"/opt/bin/bfm\", args = [\"mcp-bridge\"] } }\n";
        let _ = fs::write(&codex_path, only_bfm);
        let removed3 = disconnect("codex", &h.s(), &env, false).unwrap_or_else(|e| panic!("{e}"));
        assert!(removed3.is_some());
        let kept_empty = fs::read_to_string(&codex_path).unwrap_or_default();
        assert!(!kept_empty.contains("mcp_servers"), "{kept_empty}");

        let _ = fs::write(&codex_path, only_bfm);
        let removed4 = disconnect("codex", &h.s(), &env, true).unwrap_or_else(|e| panic!("{e}"));
        assert!(removed4.is_some());
        assert!(!codex_path.exists());
    }

    #[test]
    fn remove_toml_at_supports_nested_keys() {
        let h = Home::new();
        let p = format!("{}/nested.toml", h.s());
        let raw = "[mcp.other]\nflag = true\n\n[mcp.servers.bfm]\ncommand = \"/opt/bin/bfm\"\nargs = [\"mcp-bridge\"]\n";
        let _ = fs::write(&p, raw);
        let changed =
            remove_toml_at(&p, &["mcp", "servers"], true).unwrap_or_else(|e| panic!("{e}"));
        assert!(changed);
        let after = fs::read_to_string(&p).unwrap_or_default();
        let doc =
            superaligned_engine::core::toml_json::parse(&after).unwrap_or_else(|e| panic!("{e}"));
        assert!(doc["mcp"].get("servers").is_none(), "{after}");
        assert_eq!(doc["mcp"]["other"]["flag"], true);

        let raw_only = "mcp = { servers = { bfm = { command = \"/opt/bin/bfm\", args = [\"mcp-bridge\"] } } }\n";
        let _ = fs::write(&p, raw_only);
        let changed2 =
            remove_toml_at(&p, &["mcp", "servers"], true).unwrap_or_else(|e| panic!("{e}"));
        assert!(changed2);
        assert!(!Path::new(&p).exists());
    }

    #[test]
    fn json_reinstall_prunes_legacy_bfm_and_memory_entries_with_zero_duplicates() {
        let foreign = server_entry("/usr/bin/other", &["mcp"]);
        let existing = mcp_config(vec![
            ("bfm", bridge("/opt/bin/bfm")),
            ("memory", bridge("/opt/bin/memory")),
            ("other", foreign.clone()),
        ]);
        let incoming = mcp_config(vec![("superaligned", bridge("/opt/bin/superaligned"))]);
        let merged = merge_mcp_servers(Some(&existing), &incoming, &["mcpServers"])
            .unwrap_or_else(|e| panic!("{e}"));
        let servers = merged
            .get("mcpServers")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("no mcpServers"));
        assert_eq!(servers.len(), 2, "{servers:?}");
        assert_eq!(
            servers.get("superaligned"),
            Some(&bridge("/opt/bin/superaligned"))
        );
        assert_eq!(servers.get("other"), Some(&foreign));
        assert!(!servers.contains_key("bfm"));
        assert!(!servers.contains_key("memory"));

        let foreign_sa = server_entry("/usr/bin/custom-sa", &["serve"]);
        let collision_existing = mcp_config(vec![
            ("superaligned", foreign_sa.clone()),
            ("bfm", bridge("/opt/bin/bfm")),
        ]);
        let merged2 = merge_mcp_servers(Some(&collision_existing), &incoming, &["mcpServers"])
            .unwrap_or_else(|e| panic!("{e}"));
        let servers2 = merged2
            .get("mcpServers")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("no mcpServers"));
        assert_eq!(servers2.len(), 2, "{servers2:?}");
        assert_eq!(servers2.get("superaligned"), Some(&foreign_sa));
        assert_eq!(
            servers2.get("superaligned-local"),
            Some(&bridge("/opt/bin/superaligned"))
        );
        assert!(!servers2.contains_key("bfm"));
    }

    #[test]
    fn codex_toml_reinstall_prunes_legacy_entries_and_preserves_foreign_collisions() {
        let h = Home::new();
        let p = format!("{}/config.toml", h.s());
        let raw = "# mine\nmodel = \"o3\"\n\n[mcp_servers.bfm]\ncommand = \"/opt/bin/bfm\"\nargs = [\"mcp-bridge\"]\n\n[mcp_servers.memory]\ncommand = \"/opt/bin/memory\"\nargs = [\"mcp-bridge\"]\n\n[mcp_servers.other]\ncommand = \"/usr/bin/other\"\nargs = [\"serve\"]\n";
        let _ = fs::write(&p, raw);
        let inc = "[mcp_servers.superaligned]\ncommand = \"/opt/bin/superaligned\"\nargs = [\"mcp-bridge\"]\n";
        let out = merge_toml_mcp(&p, inc, &["mcp_servers"]).unwrap_or_else(|e| panic!("{e}"));
        assert!(out.starts_with("# mine\nmodel = \"o3\"\n"), "{out}");
        let doc =
            superaligned_engine::core::toml_json::parse(&out).unwrap_or_else(|e| panic!("{e}"));
        let servers = doc["mcp_servers"]
            .as_object()
            .unwrap_or_else(|| panic!("no mcp_servers: {out}"));
        assert_eq!(servers.len(), 2, "{out}");
        assert_eq!(servers["superaligned"]["command"], "/opt/bin/superaligned");
        assert_eq!(servers["other"]["command"], "/usr/bin/other");
        assert!(!servers.contains_key("bfm"));
        assert!(!servers.contains_key("memory"));

        let collision_raw = "model = \"o3\"\n\n[mcp_servers.superaligned]\ncommand = \"/usr/bin/foreign\"\nargs = [\"serve\"]\n\n[mcp_servers.bfm]\ncommand = \"/opt/bin/bfm\"\nargs = [\"mcp-bridge\"]\n";
        let _ = fs::write(&p, collision_raw);
        let out2 = merge_toml_mcp(&p, inc, &["mcp_servers"]).unwrap_or_else(|e| panic!("{e}"));
        let doc2 =
            superaligned_engine::core::toml_json::parse(&out2).unwrap_or_else(|e| panic!("{e}"));
        let servers2 = doc2["mcp_servers"]
            .as_object()
            .unwrap_or_else(|| panic!("no mcp_servers: {out2}"));
        assert_eq!(servers2.len(), 2, "{out2}");
        assert_eq!(servers2["superaligned"]["command"], "/usr/bin/foreign");
        assert_eq!(
            servers2["superaligned-local"]["command"],
            "/opt/bin/superaligned"
        );
        assert!(!servers2.contains_key("bfm"));
    }

    #[test]
    fn disconnect_backs_up_a_jsonc_config_and_keeps_its_mode() {
        let h = Home::new();
        let env = Env::default();
        let path = mcp_config_path_in("qwen-code", &h.s(), &env);
        let _ = fs::create_dir_all(Path::new(&path).parent().unwrap_or(Path::new(".")));
        let original = "{\n  // mine\n  \"theme\": \"dark\",\n  \"mcpServers\": {\"superaligned\": {\"httpUrl\": \"http://127.0.0.1:8787/mcp\"}},\n}\n";
        let _ = fs::write(&path, original);
        let _ = crate::platform::set_mode(Path::new(&path), 0o640);

        let removed =
            disconnect("qwen-code", &h.s(), &env, false).unwrap_or_else(|e| panic!("{e}"));
        let bak = format!("{path}.memory-bak");
        let Some((written, Some(note))) = removed else {
            panic!("expected a disconnect with a backup note");
        };
        assert_eq!(written, path);
        assert!(note.contains(&bak), "{note}");
        assert_eq!(fs::read_to_string(&bak).unwrap_or_default(), original);
        let doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap_or_default())
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc, serde_json::json!({"theme": "dark"}));
        #[cfg(unix)]
        assert_eq!(crate::platform::mode(Path::new(&path)), Some(0o640));
    }

    #[cfg(unix)]
    #[test]
    fn connect_writes_through_a_symlinked_config() {
        let h = Home::new();
        let env = Env::default();
        let path = mcp_config_path_in("qwen-code", &h.s(), &env);
        let _ = fs::create_dir_all(Path::new(&path).parent().unwrap_or(Path::new(".")));
        let real = format!("{}/real-settings.json", h.s());
        let _ = fs::write(&real, "{\"theme\": \"dark\"}\n");
        std::os::unix::fs::symlink(&real, &path).unwrap_or_else(|e| panic!("{e}"));

        connect(
            &InstallOpts {
                harness: "qwen-code".to_owned(),
                url: "http://127.0.0.1:8787".to_owned(),
                token: Some("tok_1".to_owned()),
                home: h.s(),
                ..InstallOpts::default()
            },
            &env,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()));
        let doc: Value = serde_json::from_str(&fs::read_to_string(&real).unwrap_or_default())
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc["theme"], "dark");
        assert!(doc["mcpServers"]["superaligned"].is_object(), "{doc}");
        assert_eq!(crate::platform::mode(Path::new(&real)), Some(0o600));
    }

    #[test]
    fn codex_hooks_feature_is_inserted_idempotently_and_preserves_comments() {
        let raw = "# my codex config\nmodel = \"o3\"\n\n[mcp_servers.superaligned]\nurl = \"http://127.0.0.1:8787/mcp?tools=core\"\n";
        let (updated, note) =
            ensure_codex_hooks_feature(raw, false).unwrap_or_else(|e| panic!("{e}"));
        assert!(
            updated.starts_with("# my codex config\nmodel = \"o3\"\n"),
            "{updated}"
        );
        assert!(note.contains("[features] hooks = true"), "{note}");
        assert!(note.contains("/hooks"), "{note}");
        let doc =
            superaligned_engine::core::toml_json::parse(&updated).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc["features"]["hooks"], true);

        let (again, note_again) =
            ensure_codex_hooks_feature(&updated, false).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(again, updated);
        assert!(
            note_again.contains("[features] hooks = true"),
            "{note_again}"
        );
        assert!(note_again.contains("/hooks"), "{note_again}");
    }

    #[test]
    fn codex_hooks_feature_preserves_existing_features_and_respects_explicit_false() {
        let with_other = "# keep\n[features]\nshell_tool = true\n";
        let (updated, note) =
            ensure_codex_hooks_feature(with_other, false).unwrap_or_else(|e| panic!("{e}"));
        assert!(updated.starts_with("# keep\n"), "{updated}");
        assert!(note.contains("/hooks"), "{note}");
        let doc =
            superaligned_engine::core::toml_json::parse(&updated).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc["features"]["shell_tool"], true);
        assert_eq!(doc["features"]["hooks"], true);

        let disabled = "# keep\n[features]\nhooks = false\n";
        let (kept, warn) =
            ensure_codex_hooks_feature(disabled, false).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(kept, disabled);
        assert!(warn.contains("codex features enable hooks"), "{warn}");
        assert!(warn.contains("/hooks"), "{warn}");

        let non_table = "features = true\n";
        let (kept_nt, warn_nt) =
            ensure_codex_hooks_feature(non_table, true).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(kept_nt, non_table);
        assert!(warn_nt.contains("codex features enable hooks"), "{warn_nt}");
    }

    #[test]
    fn mcp_connect_leaves_features_untouched_and_file_helper_respects_dry_run() {
        let h = Home::new();
        let env = Env::default();
        let codex_path = mcp_config_path_in("codex", &h.s(), &env);
        let _ = fs::create_dir_all(Path::new(&codex_path).parent().unwrap_or(Path::new(".")));
        let initial = "# codex\nmodel = \"o3\"\n";
        let _ = fs::write(&codex_path, initial);

        let codex_res = connect(
            &InstallOpts {
                harness: "codex".to_owned(),
                url: "http://127.0.0.1:8787".to_owned(),
                token: None,
                home: h.s(),
                ..InstallOpts::default()
            },
            &env,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let codex_raw = fs::read_to_string(&codex_path).unwrap_or_default();
        assert!(!codex_raw.contains("[features]"), "{codex_raw}");
        assert!(
            !codex_res.notes.iter().any(|n| n.contains("features")),
            "{:?}",
            codex_res.notes
        );

        let (dry_changed, dry_note) =
            ensure_codex_hooks_feature_in_file(&codex_path, true).unwrap_or_else(|e| panic!("{e}"));
        assert!(dry_changed);
        assert!(
            dry_note.contains("would enable [features] hooks = true"),
            "{dry_note}"
        );
        assert!(
            !fs::read_to_string(&codex_path)
                .unwrap_or_default()
                .contains("[features]")
        );

        let (changed, note) = ensure_codex_hooks_feature_in_file(&codex_path, false)
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(changed);
        assert!(note.contains("enabled [features] hooks = true"), "{note}");
        let after = fs::read_to_string(&codex_path).unwrap_or_default();
        let doc =
            superaligned_engine::core::toml_json::parse(&after).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc["features"]["hooks"], true);

        let (again, _) = ensure_codex_hooks_feature_in_file(&codex_path, false)
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(!again);

        let plasma_res = connect(
            &InstallOpts {
                harness: "plasma".to_owned(),
                url: "http://127.0.0.1:8787".to_owned(),
                token: None,
                home: h.s(),
                ..InstallOpts::default()
            },
            &env,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let plasma_path = mcp_config_path_in("plasma", &h.s(), &env);
        let plasma_raw = fs::read_to_string(&plasma_path).unwrap_or_default();
        assert!(!plasma_raw.contains("[features]"), "{plasma_raw}");
        assert!(
            !plasma_res.notes.iter().any(|n| n.contains("features")),
            "{:?}",
            plasma_res.notes
        );
    }
}

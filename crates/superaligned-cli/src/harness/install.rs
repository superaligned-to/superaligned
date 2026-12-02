use std::fs;
use std::io::Write;
use std::path::Path;

use bfm_engine::core::compat::Env;
use serde_json::{Map, Value};

use super::plan::{
    InstallError, InstallOpts, InstallPlan, InstallTarget, Merge, is_harness_id, is_toml_harness,
    mcp_config_path_in, mcp_key, path_dirname, plan_for_env,
};
use super::settings::parse_settings_with;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyResult {
    pub written: Vec<String>,
    pub created: Vec<(String, bool)>,
    pub notes: Vec<String>,
}

impl ApplyResult {
    #[must_use]
    pub fn was_created(&self, path: &str) -> bool {
        self.created
            .iter()
            .find(|(p, _)| p == path)
            .is_some_and(|(_, created)| *created)
    }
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

fn is_legacy_bridge_entry(entry: &Value) -> bool {
    let Some(f) = entry.as_object() else {
        return false;
    };
    let typed = f
        .get("type")
        .is_none_or(|t| matches!(t.as_str(), Some("stdio" | "local")));
    let argv: Vec<&str> = match (f.get("command"), f.get("args")) {
        (Some(Value::String(c)), Some(Value::Array(a))) => std::iter::once(c.as_str())
            .chain(a.iter().filter_map(Value::as_str))
            .collect(),
        (Some(Value::Array(c)), None) => c.iter().filter_map(Value::as_str).collect(),
        _ => return false,
    };
    let Some((cmd, rest)) = argv.split_first() else {
        return false;
    };
    let stem = cmd.rsplit(['/', '\\']).next().unwrap_or(cmd);
    let stem = stem.strip_suffix(".exe").unwrap_or(stem);
    let current = std::env::current_exe()
        .ok()
        .is_some_and(|p| p.to_string_lossy() == *cmd);
    typed
        && rest.first().copied() == Some("mcp-bridge")
        && (current
            || matches!(
                stem.to_ascii_lowercase().as_str(),
                "memory" | "bfm" | "superaligned" | "superaligned-desktop"
            ))
}

fn is_superaligned_key(key: &str) -> bool {
    matches!(key, "superaligned" | "bfm" | "memory")
        || key.starts_with("superaligned-local")
        || key.starts_with("bfm-local")
}

fn is_http_mcp_entry(entry: &Value) -> bool {
    let Some(f) = entry.as_object() else {
        return false;
    };
    if f.contains_key("command") {
        return false;
    }
    let Some(raw) = f
        .get("url")
        .or_else(|| f.get("httpUrl"))
        .or_else(|| f.get("serverUrl"))
        .and_then(Value::as_str)
    else {
        return false;
    };
    url::Url::parse(raw).ok().is_some_and(|u| {
        matches!(u.scheme(), "http" | "https") && u.path().trim_end_matches('/').ends_with("/mcp")
    })
}

#[must_use]
pub fn is_current_mcp_client(key: &str, entry: &Value) -> bool {
    is_legacy_bridge_entry(entry) || (is_superaligned_key(key) && is_http_mcp_entry(entry))
}

pub(crate) fn servers_at<'a>(doc: &'a Obj, key: &[&str]) -> Option<&'a Obj> {
    let (last, path) = key.split_last()?;
    let mut o = doc;
    for k in path {
        o = o.get(*k)?.as_object()?;
    }
    o.get(*last)?.as_object()
}

pub(crate) fn registered_keys_in_raw(harness: &str, raw: &str) -> Vec<String> {
    let doc: Value = if is_toml_harness(harness) {
        match bfm_engine::core::toml_json::parse(raw) {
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
                .map(|(k, _)| k.clone())
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn is_registered_in_raw(harness: &str, raw: &str) -> bool {
    !registered_keys_in_raw(harness, raw).is_empty()
}

fn slot(servers: &Obj, name: &str) -> String {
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
    let cur = bfm_engine::core::toml_json::parse(&raw).map_err(bad)?;
    let mut servers = cur
        .as_object()
        .and_then(|o| servers_at(o, key))
        .cloned()
        .unwrap_or_default();
    let inc = bfm_engine::core::toml_json::parse(incoming).map_err(InstallError)?;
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
        let Some(item) = bfm_engine::core::toml_json::json_to_item(entry) else {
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

fn merge_settings_toml(path: &str, incoming: &str) -> Result<String, InstallError> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => Some(raw),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return fail(format!("{path} exists but cannot be read ({e})")),
    };
    let mut doc: toml_edit::DocumentMut = match raw.as_deref() {
        None => toml_edit::DocumentMut::new(),
        Some(r) if r.trim().is_empty() => toml_edit::DocumentMut::new(),
        Some(r) if r.trim_start().starts_with('{') => {
            let legacy = parse_settings_with(&Env::new(), Some(r));
            let mut fresh = toml_edit::DocumentMut::new();
            if let Some(tok) = legacy.token {
                fresh["token"] = toml_edit::value(tok);
            }
            if legacy.timeout_ms != super::settings::DEFAULT_TIMEOUT_MS
                && let Ok(ms) = i64::try_from(legacy.timeout_ms)
            {
                fresh["timeout_ms"] = toml_edit::value(ms);
            }
            fresh
        }
        Some(r) => r.parse().map_err(|e: toml_edit::TomlError| {
            InstallError(format!(
                "{path} exists but is not valid TOML ({e}). Fix or move it before installing."
            ))
        })?,
    };
    let inc: toml_edit::DocumentMut = incoming
        .parse()
        .map_err(|e: toml_edit::TomlError| InstallError(e.to_string()))?;
    for key in ["version", "url"] {
        if let Some(item) = inc.get(key) {
            doc[key] = item.clone();
        }
    }
    if let Some(tok) = inc.get("token") {
        doc["token"] = tok.clone();
    }
    Ok(doc.to_string())
}

fn io_err(target: &str, e: std::io::Error) -> InstallError {
    InstallError(format!("{target}: {e}"))
}

pub fn write_atomic(target: &str, contents: &str, mode: u32) -> Result<(), InstallError> {
    let resolved = match fs::symlink_metadata(target) {
        Ok(m) if m.file_type().is_symlink() => fs::canonicalize(target)
            .map_err(|e| io_err(target, e))?
            .to_string_lossy()
            .into_owned(),
        _ => target.to_owned(),
    };
    let target = resolved.as_str();
    let dir = path_dirname(target);
    fs::create_dir_all(&dir).map_err(|e| io_err(&dir, e))?;
    let tmp = format!("{target}.memory-{}.tmp", std::process::id());
    let res = (|| {
        let mut f = crate::platform::opts(mode)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        f.write_all(contents.as_bytes())?;
        drop(f);
        crate::platform::set_mode(Path::new(&tmp), mode)?;
        fs::rename(&tmp, target)
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(Path::new(&tmp));
        return Err(io_err(target, e));
    }
    Ok(())
}

fn apply_target(t: &InstallTarget) -> Result<(bool, Option<String>), InstallError> {
    let existed = fs::symlink_metadata(&t.path).is_ok();
    let created = !existed;
    let key = match t.merge {
        Merge::Replace => {
            write_atomic(&t.path, &t.contents, t.mode)?;
            return Ok((created, None));
        }
        Merge::Settings => {
            let out = merge_settings_toml(&t.path, &t.contents)?;
            write_atomic(&t.path, &out, t.mode)?;
            return Ok((created, None));
        }
        Merge::Toml(key) => {
            let out = merge_toml_mcp(&t.path, &t.contents, key)?;
            write_atomic(&t.path, &out, t.mode)?;
            return Ok((created, None));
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
        let bak = format!("{}.memory-bak", t.path);
        fs::copy(&t.path, &bak).map_err(|e| io_err(&bak, e))?;
        Some(format!(
            "{} was rewritten as plain JSON, so its comments and trailing commas are gone; the original is at {bak}",
            t.path
        ))
    } else {
        None
    };
    write_atomic(&t.path, &out, t.mode)?;
    Ok((created, note))
}

pub fn apply(plan: &InstallPlan) -> Result<ApplyResult, InstallError> {
    apply_with(plan)
}

pub fn apply_with(plan: &InstallPlan) -> Result<ApplyResult, InstallError> {
    let mut written = Vec::new();
    let mut created = Vec::new();
    let mut notes = Vec::new();
    for t in &plan.targets {
        let (is_new, note) = apply_target(t)?;
        if let Some(n) = note {
            notes.push(n);
        }
        written.push(t.path.clone());
        created.push((t.path.clone(), is_new));
    }
    notes.extend(plan.notes.iter().cloned());
    Ok(ApplyResult {
        written,
        created,
        notes,
    })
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
    let parsed = bfm_engine::core::toml_json::parse(&raw).map_err(bad)?;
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
) -> Result<Option<String>, InstallError> {
    if !is_harness_id(harness) {
        return fail(format!("unknown harness: {harness}"));
    }
    let path = mcp_config_path_in(harness, home, env);
    let key = mcp_key(harness);
    if is_toml_harness(harness) {
        return remove_toml_at(&path, key, remove_if_empty).map(|changed| changed.then_some(path));
    }
    let (Some(mut root), _) = read_json_object(&path)? else {
        return Ok(None);
    };
    if !remove_json_at(&mut root, key) {
        return Ok(None);
    }
    if remove_if_empty && root.is_empty() {
        fs::remove_file(&path).map_err(|e| io_err(&path, e))?;
        return Ok(Some(path));
    }
    let mode = crate::platform::mode(Path::new(&path)).unwrap_or(0o600);
    let out = format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(root)).unwrap_or_default()
    );
    write_atomic(&path, &out, mode)?;
    Ok(Some(path))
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
        let doc = bfm_engine::core::toml_json::parse(&out).unwrap_or_else(|e| panic!("{e}"));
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
        let gemini_http = serde_json::json!({"httpUrl": "http://127.0.0.1:8787/mcp"});
        assert!(is_current_mcp_client("superaligned", &gemini_http));
        let agy_http =
            serde_json::json!({"disabled": false, "serverUrl": "http://127.0.0.1:8787/mcp"});
        assert!(is_current_mcp_client("superaligned", &agy_http));
        assert!(!is_current_mcp_client("tabsmith", &agy_http));
        let other = serde_json::json!({"type": "local", "command": ["npx", "x"]});
        assert!(!is_current_mcp_client("superaligned", &other));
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
                existing_token: None,
                home: h.s(),
                settings_file: None,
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
        let doc = bfm_engine::core::toml_json::parse(&connected).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc["mcp"]["browser"]["url"], "http://127.0.0.1:47390/mcp");
        assert!(doc["mcp"].get("bfm").is_none(), "{connected}");
        assert_eq!(
            doc["mcp"]["superaligned"],
            serde_json::json!({"url": "http://127.0.0.1:8787/mcp"})
        );

        let removed = disconnect("plasma", &h.s(), &env, true).unwrap_or_else(|e| panic!("{e}"));
        assert!(removed.is_some());
        let after = fs::read_to_string(&path).unwrap_or_default();
        assert!(!is_registered_in_raw("plasma", &after), "{after}");
        let doc_after =
            bfm_engine::core::toml_json::parse(&after).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            doc_after["mcp"]["browser"]["url"],
            "http://127.0.0.1:47390/mcp"
        );
    }

    #[test]
    fn merge_settings_toml_preserves_existing_token_and_timeout_when_omitted() {
        let h = Home::new();
        let p = format!("{}/harness.toml", h.s());
        let first = "version = 2\nurl = \"http://127.0.0.1:8787\"\ntoken = \"mn_keep\"\ntimeout_ms = 12000\n";
        let _ = fs::write(&p, first);
        let merged = merge_settings_toml(&p, "version = 2\nurl = \"http://127.0.0.1:8788\"\n")
            .unwrap_or_else(|e| panic!("{e}"));
        let doc = bfm_engine::core::toml_json::parse(&merged).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc["url"], "http://127.0.0.1:8788");
        assert_eq!(doc["token"], "mn_keep");
        assert_eq!(doc["timeout_ms"], 12000);

        let _ = fs::write(&p, &merged);
        let updated = merge_settings_toml(
            &p,
            "version = 2\nurl = \"http://127.0.0.1:8788\"\ntoken = \"mn_new\"\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let doc = bfm_engine::core::toml_json::parse(&updated).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc["token"], "mn_new");
        assert_eq!(doc["timeout_ms"], 12000);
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
                    existing_token: None,
                    home: h.s(),
                    settings_file: None,
                },
                &env,
            )
            .unwrap_or_else(|e| panic!("{harness}: {e}"));
            assert!(res.written.iter().any(|p| p.ends_with("harness.toml")));
            #[cfg(unix)]
            assert_eq!(
                crate::platform::mode(Path::new(&format!("{}/.superaligned/harness.toml", h.s()))),
                Some(0o600)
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
                "url": "http://127.0.0.1:8787/mcp",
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
        let doc = bfm_engine::core::toml_json::parse(&after).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc["model"], "o3");
        assert!(doc["mcp_servers"].get("bfm").is_none(), "{after}");
        assert_eq!(doc["mcp_servers"]["other"]["command"], "/usr/bin/true");
        assert!(!is_registered_in_raw("codex", &after));

        let res = connect(
            &InstallOpts {
                harness: "codex".to_owned(),
                url: "http://127.0.0.1:8787".to_owned(),
                token: None,
                existing_token: None,
                home: h.s(),
                settings_file: None,
            },
            &env,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(!res.written.is_empty());
        let connected = fs::read_to_string(&codex_path).unwrap_or_default();
        assert!(is_registered_in_raw("codex", &connected), "{connected}");
        let doc2 = bfm_engine::core::toml_json::parse(&connected).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc2["mcp_servers"]["other"]["command"], "/usr/bin/true");
        assert_eq!(
            doc2["mcp_servers"]["superaligned"]["url"],
            "http://127.0.0.1:8787/mcp"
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
        let doc = bfm_engine::core::toml_json::parse(&after).unwrap_or_else(|e| panic!("{e}"));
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
        let doc = bfm_engine::core::toml_json::parse(&out).unwrap_or_else(|e| panic!("{e}"));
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
        let doc2 = bfm_engine::core::toml_json::parse(&out2).unwrap_or_else(|e| panic!("{e}"));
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
}

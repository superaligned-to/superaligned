use std::fs;
use std::io::Write;
use std::path::Path;

use serde_json::{Map, Value};

use super::plan::{InstallError, InstallPlan, InstallTarget, Merge, path_dirname};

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

pub(crate) fn is_current_mcp_client(entry: &Value) -> bool {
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
    typed
        && matches!(argv.as_slice(), [cmd, "mcp-bridge"]
            if matches!(cmd.rsplit('/').next().unwrap_or(cmd), "memory" | "bfm"))
}

pub(crate) fn servers_at<'a>(doc: &'a Obj, key: &[&str]) -> Option<&'a Obj> {
    let (last, path) = key.split_last()?;
    let mut o = doc;
    for k in path {
        o = o.get(*k)?.as_object()?;
    }
    o.get(*last)?.as_object()
}

fn slot(servers: &Obj, name: &str) -> String {
    let free = |k: &str| servers.get(k).is_none_or(is_current_mcp_client);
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
    for (name, entry) in incoming_servers {
        servers.insert(slot(&servers, name), entry.clone());
    }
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
    let mut t = doc.as_table_mut();
    for k in key {
        let mut fresh = toml_edit::Table::new();
        fresh.set_implicit(true);
        t = t
            .entry(k)
            .or_insert(toml_edit::Item::Table(fresh))
            .as_table_mut()
            .ok_or_else(|| InstallError(format!("{path}: {k} is not a table")))?;
    }
    for (name, entry) in add {
        let target = slot(&servers, name);
        let Some(item) = bfm_engine::core::toml_json::json_to_item(entry) else {
            continue;
        };
        t.insert(&target, item);
        servers.insert(target, entry.clone());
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

pub type Run<'a> = &'a dyn Fn(&[String]) -> Result<String, String>;

pub fn run_command(argv: &[String], home: &str, path: &str) -> Result<String, String> {
    let Some((cmd, args)) = argv.split_first() else {
        return Err("empty command".to_owned());
    };
    let res = std::process::Command::new(cmd)
        .args(args)
        .stdin(std::process::Stdio::null())
        .env("HOME", home)
        .env("PATH", path)
        .output()
        .map_err(|e| format!("{cmd}: {e}"))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&res.stdout),
        String::from_utf8_lossy(&res.stderr)
    );
    if res.status.success() {
        Ok(text)
    } else {
        Err(format!("{} failed: {}", argv.join(" "), text.trim()))
    }
}

fn apply_target(t: &InstallTarget) -> Result<Option<String>, InstallError> {
    let key = match t.merge {
        Merge::Replace => {
            write_atomic(&t.path, &t.contents, t.mode)?;
            return Ok(None);
        }
        Merge::Toml(key) => {
            let out = merge_toml_mcp(&t.path, &t.contents, key)?;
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
    Ok(note)
}

pub fn apply(plan: &InstallPlan) -> Result<ApplyResult, InstallError> {
    apply_with(plan)
}

pub fn apply_with(plan: &InstallPlan) -> Result<ApplyResult, InstallError> {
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
    fn opencode_entries_are_recognised_as_the_bridge() {
        let entry = serde_json::json!({"type": "local", "command": ["/opt/bin/bfm", "mcp-bridge"]});
        assert!(is_current_mcp_client(&entry));
        let other = serde_json::json!({"type": "local", "command": ["npx", "x"]});
        assert!(!is_current_mcp_client(&other));
    }

    #[test]
    fn commands_run_with_the_install_home_and_path() {
        let h = Home::new();
        let out = run_command(
            &["sh".to_owned(), "-c".to_owned(), "echo $HOME".to_owned()],
            &h.s(),
            "/bin:/usr/bin",
        );
        assert_eq!(out.map(|o| o.trim().to_owned()), Ok(h.s()));
        assert!(run_command(&["memory-missing-command".to_owned()], &h.s(), "").is_err());
    }
}

use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use memory_core::js_json::JsonValue;

use super::plan::{InstallError, InstallPlan, InstallTarget, Merge, path_dirname};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyResult {
    pub written: Vec<String>,
    pub notes: Vec<String>,
}

fn fail<T>(msg: String) -> Result<T, InstallError> {
    Err(InstallError(msg))
}

type Read = (Option<Vec<(String, JsonValue)>>, bool);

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
        return Ok((Some(Vec::new()), false));
    }
    let (parsed, jsonc) = match JsonValue::from_json_str(&raw) {
        Ok(v) => (v, false),
        Err(strict) => match JsonValue::from_json_str(&strip_jsonc(&raw)) {
            Ok(v) => (v, true),
            Err(_) => {
                return fail(format!(
                    "{target} exists but is not valid JSON ({strict}). Fix or move it before installing; overwriting it would lose its other settings."
                ));
            }
        },
    };
    match parsed {
        JsonValue::Object(entries) => Ok((Some(entries), jsonc)),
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

type Obj = Vec<(String, JsonValue)>;

fn field<'a>(o: &'a [(String, JsonValue)], k: &str) -> Option<&'a JsonValue> {
    o.iter().rev().find(|(key, _)| key == k).map(|(_, v)| v)
}

fn set(o: &mut Obj, k: &str, v: JsonValue) {
    match o.iter_mut().find(|(key, _)| key == k) {
        Some(slot) => slot.1 = v,
        None => o.push((k.to_owned(), v)),
    }
}

fn write_path(root: &[(String, JsonValue)], path: &[&str], val: JsonValue) -> Obj {
    let Some((head, rest)) = path.split_first() else {
        return root.to_vec();
    };
    let mut out = root.to_vec();
    if rest.is_empty() {
        set(&mut out, head, val);
        return out;
    }
    let base: Obj = match field(root, head) {
        Some(JsonValue::Object(o)) => o.clone(),
        _ => Vec::new(),
    };
    set(
        &mut out,
        head,
        JsonValue::Object(write_path(&base, rest, val)),
    );
    out
}

pub(crate) fn is_current_mcp_client(entry: &JsonValue) -> bool {
    let Some(fields) = entry.as_object() else {
        return false;
    };
    let command = field(fields, "command").and_then(JsonValue::as_str);
    let args = field(fields, "args").and_then(JsonValue::as_array);
    field(fields, "type").and_then(JsonValue::as_str) == Some("stdio")
        && command.is_some_and(|command| {
            matches!(
                command.rsplit('/').next().unwrap_or(command),
                "memory" | "bfm"
            )
        })
        && args.is_some_and(|args| args.len() == 1 && args[0].as_str() == Some("mcp-bridge"))
}

fn merge_mcp_servers(
    existing: Option<&[(String, JsonValue)]>,
    incoming: &[(String, JsonValue)],
) -> Result<Obj, InstallError> {
    let Some(JsonValue::Object(incoming_servers)) = field(incoming, "mcpServers") else {
        return fail("planned config has no mcpServers object to merge".to_owned());
    };
    let mut servers: Obj = field(existing.unwrap_or(&[]), "mcpServers")
        .and_then(JsonValue::as_object)
        .map(|servers| servers.to_vec())
        .unwrap_or_default();
    for (name, entry) in incoming_servers {
        let mut target = name.clone();
        if let Some((_, current)) = servers.iter().find(|(key, _)| key == name)
            && !is_current_mcp_client(current)
        {
            target = format!("{name}-local");
            let mut suffix = 2;
            while servers.iter().any(|(key, _)| key == &target) {
                target = format!("{name}-local-{suffix}");
                suffix += 1;
            }
        }
        set(&mut servers, &target, entry.clone());
        if name == super::plan::MCP_NAME
            && servers
                .iter()
                .any(|(key, v)| key == super::plan::OLD_MCP_NAME && is_current_mcp_client(v))
        {
            servers.retain(|(key, _)| key != super::plan::OLD_MCP_NAME);
        }
    }
    Ok(write_path(
        existing.unwrap_or(&[]),
        &["mcpServers"],
        JsonValue::Object(servers),
    ))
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
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(&tmp)?;
        f.write_all(contents.as_bytes())?;
        drop(f);
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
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

struct Applied {
    wrote: bool,
    note: Option<String>,
}

fn applied(wrote: bool, note: Option<String>) -> Result<Applied, InstallError> {
    Ok(Applied { wrote, note })
}

fn retire_legacy_settings(path: &str) -> Result<Option<String>, InstallError> {
    let Some(old) = super::settings::legacy_of(path) else {
        return Ok(None);
    };
    if !Path::new(&old).exists() {
        return Ok(None);
    }
    let kept = format!("{old}.migrated");
    fs::rename(&old, &kept).map_err(|e| io_err(&old, e))?;
    Ok(Some(format!(
        "converted {old} to {path}; the old file is kept as {kept}"
    )))
}

fn apply_target(t: &InstallTarget) -> Result<Applied, InstallError> {
    if t.merge == Merge::Replace {
        write_atomic(&t.path, &t.contents, t.mode)?;
        let note = retire_legacy_settings(&t.path)?;
        return applied(true, note);
    }
    let (existing, jsonc) = read_json_object(&t.path)?;
    let incoming = match JsonValue::from_json_str(&t.contents) {
        Ok(JsonValue::Object(o)) => o,
        _ => {
            return fail(format!(
                "planned config for {} is not a JSON object",
                t.path
            ));
        }
    };
    let merged = match t.merge {
        Merge::JsonMergeMcp => merge_mcp_servers(existing.as_deref(), &incoming)?,
        Merge::Replace => return fail(format!("invalid JSON merge for {}", t.path)),
    };
    let out = format!("{}\n", JsonValue::Object(merged).to_json_pretty_string());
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
    applied(true, note)
}

pub fn apply(plan: &InstallPlan, home: &str, path: &str) -> Result<ApplyResult, InstallError> {
    apply_with(plan, &|argv| run_command(argv, home, path))
}

pub fn apply_with(plan: &InstallPlan, run: Run) -> Result<ApplyResult, InstallError> {
    let mut written = Vec::new();
    let mut notes = Vec::new();
    for t in &plan.targets {
        let res = apply_target(t)?;
        if let Some(n) = res.note {
            notes.push(n);
        }
        if res.wrote {
            written.push(t.path.clone());
        }
    }
    for c in &plan.commands {
        run(c).map_err(InstallError)?;
        written.push(format!("ran {}", c.join(" ")));
    }
    notes.extend(plan.notes.iter().cloned());
    Ok(ApplyResult { written, notes })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    const BIN: &str = "/opt/memory/bin/memory";
    fn mcp_config(servers: Vec<(&str, JsonValue)>) -> Vec<(String, JsonValue)> {
        vec![(
            "mcpServers".to_owned(),
            JsonValue::Object(
                servers
                    .into_iter()
                    .map(|(name, entry)| (name.to_owned(), entry))
                    .collect(),
            ),
        )]
    }

    fn server_entry(command: &str, args: &[&str]) -> JsonValue {
        JsonValue::Object(vec![
            ("command".to_owned(), JsonValue::String(command.to_owned())),
            (
                "args".to_owned(),
                JsonValue::Array(
                    args.iter()
                        .map(|arg| JsonValue::String((*arg).to_owned()))
                        .collect(),
                ),
            ),
        ])
    }

    #[test]
    fn mcp_merge_preserves_unowned_name_collisions() {
        let foreign = server_entry("/usr/bin/foreign", &["serve"]);
        let foreign_old_key = server_entry("/usr/bin/other", &["mcp"]);
        let existing = mcp_config(vec![
            ("memory", foreign.clone()),
            ("other", foreign_old_key.clone()),
        ]);
        let current = JsonValue::Object(vec![
            ("type".to_owned(), JsonValue::String("stdio".to_owned())),
            ("command".to_owned(), JsonValue::String(BIN.to_owned())),
            (
                "args".to_owned(),
                JsonValue::Array(vec![JsonValue::String("mcp-bridge".to_owned())]),
            ),
        ]);
        let incoming = mcp_config(vec![("memory", current)]);
        let merged =
            merge_mcp_servers(Some(&existing), &incoming).unwrap_or_else(|error| panic!("{error}"));
        let servers = field(&merged, "mcpServers")
            .and_then(JsonValue::as_object)
            .unwrap_or_else(|| panic!("merged config has no mcpServers object"));
        assert_eq!(field(servers, "memory"), Some(&foreign));
        assert_eq!(field(servers, "other"), Some(&foreign_old_key));
        assert!(field(servers, "memory-local").is_some());
    }

    fn bridge(command: &str) -> JsonValue {
        JsonValue::Object(vec![
            ("type".to_owned(), JsonValue::String("stdio".to_owned())),
            ("command".to_owned(), JsonValue::String(command.to_owned())),
            (
                "args".to_owned(),
                JsonValue::Array(vec![JsonValue::String("mcp-bridge".to_owned())]),
            ),
        ])
    }

    #[test]
    fn the_bfm_entry_replaces_the_earlier_memory_entry_it_owns() {
        let foreign = server_entry("/usr/bin/other", &["mcp"]);
        let existing = mcp_config(vec![
            ("memory", bridge("/opt/memory/bin/memory")),
            ("other", foreign.clone()),
        ]);
        let incoming = mcp_config(vec![("bfm", bridge("/opt/memory/bin/bfm"))]);
        let merged =
            merge_mcp_servers(Some(&existing), &incoming).unwrap_or_else(|error| panic!("{error}"));
        let servers = field(&merged, "mcpServers")
            .and_then(JsonValue::as_object)
            .unwrap_or_else(|| panic!("no mcpServers"));
        assert_eq!(field(servers, "bfm"), Some(&bridge("/opt/memory/bin/bfm")));
        assert_eq!(field(servers, "memory"), None);
        assert_eq!(field(servers, "other"), Some(&foreign));
        let again =
            merge_mcp_servers(Some(&merged), &incoming).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(again, merged);
    }

    #[test]
    fn a_foreign_memory_entry_stays_and_a_foreign_bfm_entry_is_not_overwritten() {
        let foreign = server_entry("/usr/bin/foreign", &["serve"]);
        let existing = mcp_config(vec![("memory", foreign.clone()), ("bfm", foreign.clone())]);
        let incoming = mcp_config(vec![("bfm", bridge("/opt/bin/bfm"))]);
        let merged =
            merge_mcp_servers(Some(&existing), &incoming).unwrap_or_else(|error| panic!("{error}"));
        let servers = field(&merged, "mcpServers")
            .and_then(JsonValue::as_object)
            .unwrap_or_else(|| panic!("no mcpServers"));
        assert_eq!(field(servers, "memory"), Some(&foreign));
        assert_eq!(field(servers, "bfm"), Some(&foreign));
        assert_eq!(field(servers, "bfm-local"), Some(&bridge("/opt/bin/bfm")));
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

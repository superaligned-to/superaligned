use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use memory_core::js_json::JsonValue;

use super::hook_command::is_generated_plugin;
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

fn read_json_object(target: &str) -> Result<Read, InstallError> {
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

fn read_path<'a>(root: &'a [(String, JsonValue)], path: &[&str]) -> Option<&'a JsonValue> {
    let (head, rest) = path.split_first()?;
    let v = field(root, head)?;
    if rest.is_empty() {
        return Some(v);
    }
    match v {
        JsonValue::Object(o) => read_path(o, rest),
        _ => None,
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

pub fn merge_section(
    existing: Option<&[(String, JsonValue)]>,
    incoming: &[(String, JsonValue)],
    path: &[&str],
) -> Result<Obj, InstallError> {
    let base = existing.unwrap_or(&[]);
    let Some(JsonValue::Object(inc)) = read_path(incoming, path) else {
        return fail(format!(
            "planned config has no {} object to merge",
            path.join(".")
        ));
    };
    let mut merged: Obj = match read_path(base, path) {
        Some(JsonValue::Object(o)) => o.clone(),
        _ => Vec::new(),
    };
    for (name, entry) in inc {
        set(&mut merged, name, entry.clone());
    }
    Ok(write_path(base, path, JsonValue::Object(merged)))
}

fn is_current_mcp_client(entry: &JsonValue) -> bool {
    let Some(fields) = entry.as_object() else {
        return false;
    };
    let command = field(fields, "command").and_then(JsonValue::as_str);
    let args = field(fields, "args").and_then(JsonValue::as_array);
    field(fields, "type").and_then(JsonValue::as_str) == Some("stdio")
        && command.is_some_and(|command| command.rsplit('/').next().unwrap_or(command) == "memory")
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

fn remove_target(t: &InstallTarget, notes: &mut Vec<String>) -> Result<bool, InstallError> {
    let Ok(raw) = fs::read_to_string(&t.path) else {
        return Ok(false);
    };
    if t.merge == Merge::RemoveLegacy && !is_generated_plugin(&raw) {
        notes.push(format!(
            "kept {}: it was not written by memory; remove it by hand if it still talks to memory",
            t.path
        ));
        return Ok(false);
    }
    if t.merge == Merge::RemoveManaged
        && !t.path.contains("/.memory/agents/native/")
        && !super::native::is_managed_loader(&raw)
    {
        notes.push(format!(
            "kept {}: it was not written by memory; remove it by hand if it still talks to memory",
            t.path
        ));
        return Ok(false);
    }
    fs::remove_file(&t.path).map_err(|e| io_err(&t.path, e))?;
    Ok(true)
}

struct Applied {
    wrote: bool,
    note: Option<String>,
}

fn applied(wrote: bool, note: Option<String>) -> Result<Applied, InstallError> {
    Ok(Applied { wrote, note })
}

fn apply_target(t: &InstallTarget) -> Result<Applied, InstallError> {
    if t.merge == Merge::Replace && t.contents.starts_with("// Managed by memory.\n") {
        match fs::read_to_string(&t.path) {
            Ok(old) if !old.starts_with("// Managed by memory.\n") => {
                return fail(format!(
                    "{} is not a memory-managed loader; move it before installing",
                    t.path
                ));
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(io_err(&t.path, e)),
            _ => {}
        }
    }
    if t.merge == Merge::Replace {
        write_atomic(&t.path, &t.contents, t.mode)?;
        return applied(true, None);
    }
    let (existing, jsonc) = read_json_object(&t.path)?;
    if t.merge == Merge::StripNativeHooks {
        let Some(entries) = existing else {
            return applied(false, None);
        };
        let base = serde_json::from_str(&JsonValue::Object(entries).to_json_string())
            .map_err(|e| InstallError(e.to_string()))?;
        let (next, changed) = super::native::strip_hooks(base)?;
        if !changed {
            return applied(false, None);
        }
        let out = format!(
            "{}\n",
            serde_json::to_string_pretty(&next).map_err(|e| InstallError(e.to_string()))?
        );
        let note = jsonc.then(|| {
            format!(
                "{} was rewritten as plain JSON, so its comments and trailing commas are gone",
                t.path
            )
        });
        write_atomic(
            &t.path,
            &out,
            fs::metadata(&t.path).map_or(0o644, |m| m.permissions().mode() & 0o777),
        )?;
        return applied(true, note);
    }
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
        Merge::JsonMergeNativeHooks => {
            let base = JsonValue::Object(existing.unwrap_or_default()).to_json_string();
            let source = JsonValue::Object(incoming).to_json_string();
            let base = serde_json::from_str(&base).map_err(|e| InstallError(e.to_string()))?;
            let source = serde_json::from_str(&source).map_err(|e| InstallError(e.to_string()))?;
            let merged = super::native::merge_hooks(base, &source)?;
            match JsonValue::from_json_str(&merged.to_string())
                .map_err(|e| InstallError(e.to_string()))?
            {
                JsonValue::Object(entries) => entries,
                _ => return fail("native hook merge produced a non-object".into()),
            }
        }
        Merge::JsonMergeMcp => merge_mcp_servers(existing.as_deref(), &incoming)?,
        Merge::Replace | Merge::RemoveLegacy | Merge::RemoveManaged | Merge::StripNativeHooks => {
            return fail(format!("invalid JSON merge for {}", t.path));
        }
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
        if matches!(t.merge, Merge::RemoveLegacy | Merge::RemoveManaged) {
            if remove_target(t, &mut notes)? {
                written.push(format!("removed {}", t.path));
            }
            continue;
        }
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
    use crate::harness::plan::{InstallOpts, plan_for};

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
        fn put(&self, rel: &str, body: &str) {
            let p = self.0.join(rel);
            let _ = fs::create_dir_all(p.parent().unwrap_or(&self.0));
            let _ = fs::write(p, body);
        }
        fn read(&self, rel: &str) -> String {
            fs::read_to_string(self.0.join(rel)).unwrap_or_default()
        }
        fn json(&self, rel: &str) -> JsonValue {
            JsonValue::from_json_str(&self.read(rel)).unwrap_or(JsonValue::Null)
        }
        fn install(
            &self,
            harness: &str,
            settings: Option<&str>,
        ) -> Result<ApplyResult, InstallError> {
            self.install_with(harness, settings, &|_| Ok("--event".to_owned()))
        }
        fn install_with(
            &self,
            harness: &str,
            settings: Option<&str>,
            run: Run,
        ) -> Result<ApplyResult, InstallError> {
            let plan = plan_for(&InstallOpts {
                harness: harness.to_owned(),
                bin: BIN.to_owned(),
                url: "http://127.0.0.1:8787".to_owned(),
                namespace: "team".to_owned(),
                home: self.s(),
                settings_file: settings.map(str::to_owned),
                ..InstallOpts::default()
            })?;
            apply_with(&plan, run)
        }
    }

    #[test]
    fn native_reinstall_preserves_user_hooks_and_settings() {
        for (harness, relative, original) in [
            (
                "cursor",
                ".cursor/hooks.json",
                r#"{"version":1,"theme":"dark","hooks":{"beforeSubmitPrompt":[{"command":"user-hook"}]}}"#,
            ),
            (
                "gemini-cli",
                ".gemini/settings.json",
                r#"{"theme":"dark","hooks":{"BeforeAgent":[{"hooks":[{"command":"user-hook"}]}]}}"#,
            ),
            (
                "copilot-cli",
                ".copilot/hooks/memory.json",
                r#"{"version":1,"theme":"dark","hooks":{"postToolUse":[{"exec":"/user/tool","args":[]}]}}"#,
            ),
            (
                "kiro-cli",
                ".kiro/hooks/memory.json",
                r#"{"version":"v1","theme":"dark","hooks":[{"name":"user-hook","trigger":"PostToolUse","action":{"type":"command","command":"user-hook"}}]}"#,
            ),
            (
                "devin-cli",
                ".config/devin/config.json",
                r#"{"theme":"dark","hooks":{"PostToolUse":[{"hooks":[{"command":"user-hook"}]}]}}"#,
            ),
        ] {
            let h = Home::new();
            h.put(relative, original);
            assert!(
                h.install(harness, Some(&format!("{}/profiles/work.json", h.s())))
                    .is_ok(),
                "{harness}"
            );
            let first = h.read(relative);
            assert!(
                first.contains("user-hook") || first.contains("/user/tool"),
                "{harness}"
            );
            assert_eq!(
                h.json(relative).get("theme").and_then(JsonValue::as_str),
                Some("dark")
            );
            assert!(
                h.install(harness, Some(&format!("{}/profiles/work.json", h.s())))
                    .is_ok()
            );
            assert_eq!(h.read(relative), first, "{harness}");
        }
    }

    #[test]
    fn a_loader_memory_did_not_write_is_kept_with_a_note() {
        let h = Home::new();
        h.put(
            ".omp/agent/extensions/memory.ts",
            "export default function userExtension() {}",
        );
        let r = h.install("omp", None);
        assert!(
            r.as_ref().is_ok_and(|r| r
                .notes
                .iter()
                .any(|n| n.contains("was not written by memory"))),
            "{r:?}"
        );
        assert_eq!(
            h.read(".omp/agent/extensions/memory.ts"),
            "export default function userExtension() {}"
        );
    }

    #[test]
    fn a_managed_loader_and_its_modules_are_removed() {
        let h = Home::new();
        h.put(
            ".omp/agent/extensions/memory.ts",
            "// Managed by memory.\nimport create from \"file:///x/omp.mjs\";\nexport default create({});\n",
        );
        h.put(".memory/agents/native/omp.mjs", "export default () => {};");
        h.put(".memory/agents/native/process.mjs", "export {};");
        let r = h.install("omp", None);
        assert!(r.is_ok(), "{r:?}");
        assert!(!h.0.join(".omp/agent/extensions/memory.ts").exists());
        assert!(!h.0.join(".memory/agents/native/omp.mjs").exists());
    }
    fn handlers(cfg: &JsonValue, event: &str) -> Vec<String> {
        cfg.get("hooks")
            .and_then(|h| h.get(event))
            .and_then(JsonValue::as_array)
            .unwrap_or_default()
            .iter()
            .flat_map(|g| {
                g.get("hooks")
                    .and_then(JsonValue::as_array)
                    .unwrap_or_default()
                    .to_vec()
            })
            .map(|h| h.to_json_string())
            .collect()
    }

    #[test]
    fn cleanup_keeps_foreign_hooks_drops_memory_native_and_adapter_hooks_and_is_idempotent() {
        let h = Home::new();
        let home = h.s();
        h.put(
            ".claude/settings.json",
            &format!(
                r#"{{"theme":"dark","hooks":{{
                  "SessionStart":[
                    {{"matcher":"*","hooks":[{{"type":"command","command":"/usr/bin/greet"}}]}}],
                  "SessionEnd":[{{"matcher":"*","hooks":[{{"type":"command","command":"'{BIN}' hook claude-code SessionEnd --timeout-ms 9850 --settings-file '{home}/.memory/harness.json' # memory-native:claude-code"}}]}}],
                  "PostToolUse":[{{"matcher":"Bash","hooks":[{{"type":"command","command":"MEMORY_HARNESS_CONFIG='{home}/.memory/x.json' /usr/bin/audit"}}]}},
                    {{"matcher":"Write","hooks":[{{"type":"command","command":"node","args":["{home}/.config/aclp/bin/aclp-hook.mjs","--harness","claude-code"]}}]}}]}}}}"#
            ),
        );
        assert!(h.install("claude-code", None).is_ok());
        let first = h.read(".claude/settings.json");
        let cfg = h.json(".claude/settings.json");
        assert_eq!(cfg.get("theme").and_then(JsonValue::as_str), Some("dark"));
        assert_eq!(
            handlers(&cfg, "SessionStart"),
            vec![r#"{"type":"command","command":"/usr/bin/greet"}"#.to_owned()]
        );
        assert!(handlers(&cfg, "SessionEnd").is_empty());
        let post = handlers(&cfg, "PostToolUse");
        assert_eq!(post.len(), 1, "{post:?}");
        assert!(post[0].contains("/usr/bin/audit"));
        assert!(!first.contains("aclp-hook.mjs") && !first.contains("memory-native"));
        assert!(h.install("claude-code", None).is_ok());
        assert_eq!(h.read(".claude/settings.json"), first);
    }
    #[test]
    fn a_symlinked_config_is_written_through_the_link() {
        let h = Home::new();
        let native = format!(
            "'{BIN}' hook claude-code SessionEnd --timeout-ms 9850 --settings-file '/x.json' # memory-native:claude-code"
        );
        h.put(
            "dotfiles/claude-settings.json",
            &format!(
                r#"{{"theme":"dark","hooks":{{"SessionEnd":[{{"matcher":"*","hooks":[{{"type":"command","command":"{native}"}}]}}]}}}}"#
            ),
        );
        let _ = fs::create_dir_all(h.0.join(".claude"));
        let link = h.0.join(".claude/settings.json");
        let _ = std::os::unix::fs::symlink(h.0.join("dotfiles/claude-settings.json"), &link);
        assert!(h.install("claude-code", None).is_ok());
        assert!(
            fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()),
            "the link was replaced"
        );
        let cfg = h.json("dotfiles/claude-settings.json");
        assert_eq!(cfg.get("theme").and_then(JsonValue::as_str), Some("dark"));
        assert!(handlers(&cfg, "SessionEnd").is_empty());
    }
    #[test]
    fn an_unreadable_config_is_refused_and_left_untouched() {
        let h = Home::new();
        h.put(".claude/settings.json", "");
        let p = h.0.join(".claude/settings.json");
        let raw = [b'{', 0xff, 0xfe, b'}'];
        let _ = fs::write(&p, raw);
        let r = h.install("claude-code", None);
        assert!(
            r.as_ref()
                .is_err_and(|e| e.0.contains("exists but cannot be read")),
            "{r:?}"
        );
        assert_eq!(fs::read(&p).unwrap_or_default(), raw);
    }

    #[test]
    fn generated_aclp_plugins_are_removed_and_foreign_ones_kept() {
        let h = Home::new();
        let path = ".config/opencode/plugins/aclp.js";
        h.put(
            path,
            "// generated by memory install (0.1.0); do not edit\nimport plugin from \"x\";\n",
        );
        let r = h.install("opencode", None);
        assert!(r.is_ok(), "{r:?}");
        assert!(!h.0.join(path).exists());
        assert!(!h.0.join(".config/opencode/plugins/memory.js").exists());

        let foreign = "export default { id: \"mine\" };";
        h.put(path, foreign);
        let again = h.install("opencode", None);
        assert!(again.is_ok(), "{again:?}");
        assert_eq!(h.read(path), foreign);
    }
    #[test]
    fn codex_cleanup_removes_native_hooks_and_writes_no_aclp_files() {
        let h = Home::new();
        let native = format!(
            "'{BIN}' hook codex UserPromptSubmit --timeout-ms 9850 --settings-file '/x.json' # memory-native:codex"
        );
        h.put(
            ".codex/hooks.json",
            &format!(
                r#"{{"hooks":{{"UserPromptSubmit":[{{"matcher":"*","hooks":[{{"type":"command","command":"{native}"}}]}}]}}}}"#
            ),
        );
        assert!(h.install("codex", None).is_ok());
        let cfg = h.json(".codex/hooks.json");
        assert!(handlers(&cfg, "UserPromptSubmit").is_empty());
        assert!(!h.0.join(".config/aclp").exists());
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

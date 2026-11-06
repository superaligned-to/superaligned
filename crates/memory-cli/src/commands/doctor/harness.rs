use memory_core::js_json::JsonValue;
use memory_service::env_compat::Env;

use crate::harness::install::strip_jsonc;
use crate::harness::legacy::{
    is_adapter_handler, is_generated_plugin, is_legacy_handler, is_legacy_plugin,
};
use crate::harness::native::{IDS, config_path};
use crate::harness::plan::{HERMES_FILES, path_join};

pub struct Install<'a> {
    pub home: &'a str,
    pub hermes: &'a str,
    pub env: &'a Env,
    pub read: &'a dyn Fn(&str) -> Option<String>,
    pub executable: &'a dyn Fn(&str) -> bool,
}

fn json(raw: Option<String>) -> Option<JsonValue> {
    let raw = raw?;
    JsonValue::from_json_str(&raw)
        .or_else(|_| JsonValue::from_json_str(&strip_jsonc(&raw)))
        .ok()
}

fn arr(v: Option<&JsonValue>) -> Vec<JsonValue> {
    v.and_then(JsonValue::as_array)
        .map(<[_]>::to_vec)
        .unwrap_or_default()
}

fn text(v: Option<&JsonValue>) -> Option<&str> {
    v.and_then(JsonValue::as_str)
}

fn handlers(cfg: &JsonValue, event: &str) -> Vec<JsonValue> {
    arr(cfg.get("hooks").and_then(|h| h.get(event)))
        .iter()
        .flat_map(|g| arr(g.get("hooks")))
        .collect()
}

fn events(cfg: &JsonValue) -> Vec<String> {
    match cfg.get("hooks") {
        Some(JsonValue::Object(o)) => o.iter().map(|(k, _)| k.clone()).collect(),
        _ => Vec::new(),
    }
}

fn has_token(raw: &str) -> bool {
    raw.match_indices("mn_").any(|(i, _)| {
        let pre = raw[..i].chars().next_back();
        !pre.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            && raw[i + 3..]
                .chars()
                .take_while(char::is_ascii_hexdigit)
                .count()
                >= 40
    })
}

fn leaks(raw: &str) -> bool {
    raw.contains("Bearer ") || raw.contains("\"token\"") || has_token(raw)
}

const OPENCLAW_FILES: [&str; 3] = ["index.mjs", "package.json", "openclaw.plugin.json"];

fn openclaw_dir(home: &str) -> String {
    path_join(&[home, ".openclaw", "extensions", "memory"])
}

fn hermes_plugin_dir(hermes: &str) -> String {
    path_join(&[hermes, "plugins", "memory"])
}

pub(super) fn managed_native_settings(harness: &str, home: &str, raw: &str) -> Option<Vec<String>> {
    let parsed = JsonValue::from_json_str(raw).ok();
    let mut settings = Vec::new();
    let mut owned = false;
    let mut pending = parsed.iter().collect::<Vec<_>>();
    while let Some(item) = pending.pop() {
        match item {
            JsonValue::Object(entries) => {
                if let Some(command) = item.get("command").and_then(JsonValue::as_str)
                    && let Some(path) =
                        crate::harness::native::managed_command_settings_file(command, harness)
                {
                    owned = true;
                    if let Some(path) = path {
                        settings.push(path);
                    }
                }
                if let Some(executable) = item.get("exec").and_then(JsonValue::as_str) {
                    let args: Option<Vec<String>> = item
                        .get("args")
                        .and_then(JsonValue::as_array)
                        .and_then(|items| {
                            items
                                .iter()
                                .map(JsonValue::as_str)
                                .collect::<Option<Vec<_>>>()
                                .map(|items| items.into_iter().map(str::to_owned).collect())
                        });
                    if let Some(args) = args
                        && let Some(path) = crate::harness::native::managed_exec_settings_file(
                            executable, &args, harness,
                        )
                    {
                        owned = true;
                        if let Some(path) = path {
                            settings.push(path);
                        }
                    }
                }
                for (_key, child) in entries {
                    pending.push(child);
                }
            }
            JsonValue::Array(items) => pending.extend(items),
            _ => {}
        }
    }
    let dir = path_join(&[home, ".memory", "agents", "native"]);
    let factory = path_join(&[&dir, &format!("{harness}.mjs")]);
    let expected_url = url::Url::from_file_path(&factory)
        .ok()
        .and_then(|url| serde_json::to_string(url.as_str()).ok());
    if let Some(expected_url) = expected_url {
        let prefix = format!(
            "// Managed by memory.\nimport create from {expected_url};\nexport default create("
        );
        if raw.starts_with(&prefix)
            && raw.ends_with(");\n")
            && let Some(config) = raw
                .strip_prefix(&prefix)
                .and_then(|s| s.strip_suffix(");\n"))
            && let Ok(config) = serde_json::from_str::<serde_json::Value>(config)
        {
            owned = true;
            if let Some(path) = config
                .get("settingsFile")
                .and_then(serde_json::Value::as_str)
            {
                settings.push(path.to_owned());
            }
        }
    }
    if owned {
        settings.sort();
        settings.dedup();
        Some(settings)
    } else {
        None
    }
}

fn opencode_plugins(i: &Install) -> Vec<String> {
    config_path("opencode", i.home, i.env)
        .ok()
        .and_then(|p| {
            std::path::Path::new(&p)
                .parent()
                .map(|d| d.to_string_lossy().into_owned())
        })
        .map(|dir| {
            vec![
                path_join(&[&dir, "aclp.js"]),
                path_join(&[&dir, "nevermem.ts"]),
            ]
        })
        .unwrap_or_default()
}

// Hooks and plugins written by earlier memory releases, before `memory hook`.
fn stale(i: &Install, harness: &str) -> Vec<String> {
    let Ok(path) = config_path(harness, i.home, i.env) else {
        return Vec::new();
    };
    match harness {
        "claude-code" | "codex" => json((i.read)(&path))
            .map(|cfg| {
                events(&cfg)
                    .into_iter()
                    .filter(|e| {
                        handlers(&cfg, e)
                            .iter()
                            .any(|x| is_adapter_handler(x) || is_legacy_handler(x))
                    })
                    .map(|e| format!("{path} ({e})"))
                    .collect()
            })
            .unwrap_or_default(),
        "opencode" => opencode_plugins(i)
            .into_iter()
            .filter(|p| {
                (i.read)(p).is_some_and(|raw| is_generated_plugin(&raw) || is_legacy_plugin(&raw))
            })
            .collect(),
        _ => Vec::new(),
    }
}

pub fn installed(i: &Install) -> Vec<&'static str> {
    let mut out = Vec::new();
    if (i.read)(&path_join(&[i.hermes, "memory.json"])).is_some()
        || (i.read)(&path_join(&[&hermes_plugin_dir(i.hermes), "__init__.py"])).is_some()
    {
        out.push("hermes");
    }
    if (i.read)(&path_join(&[&openclaw_dir(i.home), "openclaw.plugin.json"])).is_some() {
        out.push("openclaw");
    }
    for harness in IDS {
        let managed = config_path(harness, i.home, i.env)
            .ok()
            .and_then(|path| (i.read)(&path))
            .is_some_and(|raw| managed_native_settings(harness, i.home, &raw).is_some());
        if managed || !stale(i, harness).is_empty() {
            out.push(harness);
        }
    }
    out
}

fn check_bundles(i: &Install, hs: &[&str], out: &mut Vec<String>, err: &mut Vec<String>) {
    for h in hs {
        let (dir, files): (String, Vec<&str>) = match *h {
            "hermes" => (
                hermes_plugin_dir(i.hermes),
                HERMES_FILES.iter().map(|(n, _)| *n).collect(),
            ),
            "openclaw" => (openclaw_dir(i.home), OPENCLAW_FILES.to_vec()),
            _ => continue,
        };
        let missing: Vec<&str> = files
            .into_iter()
            .filter(|f| (i.read)(&path_join(&[&dir, f])).is_none())
            .collect();
        if missing.is_empty() {
            out.push(format!("{h} plugin: {dir}"));
        } else {
            err.push(format!(
                "{h} plugin: {dir} is missing {}. Run: memory install {h}",
                missing.join(", ")
            ));
        }
    }
    if hs.contains(&"hermes") {
        let p = path_join(&[i.hermes, "memory.json"]);
        let cfg = json((i.read)(&p));
        match text(cfg.as_ref().and_then(|c| c.get("endpoint"))) {
            Some(url) if url.starts_with("http://") || url.starts_with("https://") => {
                out.push(format!("hermes config: {p} posts to {url}"));
            }
            _ => err.push(format!(
                "hermes config: {p} names no memory ACLP endpoint. Run: memory install hermes"
            )),
        }
    }
}

fn check_plugins(i: &Install, out: &mut Vec<String>) {
    for p in opencode_plugins(i) {
        if let Some(raw) = (i.read)(&p)
            && !is_generated_plugin(&raw)
            && !is_legacy_plugin(&raw)
        {
            out.push(format!(
                "warning: {p} was not written by memory; remove it if it still talks to memory"
            ));
        }
    }
}

fn check_native_bundle(
    i: &Install,
    harness: &str,
    loader: &str,
    raw: &str,
    out: &mut Vec<String>,
    err: &mut Vec<String>,
) {
    let source = match harness {
        "omp" => include_str!("../../../assets/native/omp.mjs"),
        "amp" => include_str!("../../../assets/native/amp.mjs"),
        "cline-cli" => include_str!("../../../assets/native/cline-cli.mjs"),
        "opencode" => include_str!("../../../assets/native/opencode.mjs"),
        _ => return,
    };
    let dir = path_join(&[i.home, ".memory", "agents", "native"]);
    let factory = path_join(&[&dir, &format!("{harness}.mjs")]);
    let imported = raw
        .lines()
        .find_map(|line| line.strip_prefix("import create from ")?.strip_suffix(';'))
        .and_then(|value| serde_json::from_str::<String>(value).ok())
        .and_then(|value| url::Url::parse(&value).ok())
        .and_then(|url| url.to_file_path().ok());
    if imported.as_deref() != Some(std::path::Path::new(&factory)) {
        err.push(format!("native plugin ({harness}): {loader} does not import the managed factory {factory}. Run: memory install {harness}"));
    }
    for (path, expected) in [
        (factory, source),
        (
            path_join(&[&dir, "process.mjs"]),
            include_str!("../../../assets/native/process.mjs"),
        ),
    ] {
        match (i.read)(&path) {
            Some(actual) if actual == expected => out.push(format!("native plugin ({harness}): {path} matches the shipped module")),
            Some(_) => err.push(format!("native plugin ({harness}): {path} does not match the shipped module. Run: memory install {harness}")),
            None => err.push(format!("native plugin ({harness}): {path} is missing. Run: memory install {harness}")),
        }
    }
}

pub fn check_install(i: &Install, out: &mut Vec<String>, err: &mut Vec<String>) -> Option<bool> {
    let hs = installed(i);
    if hs.is_empty() {
        let paths: Vec<String> = IDS
            .iter()
            .filter_map(|harness| config_path(harness, i.home, i.env).ok())
            .collect();
        err.push(format!(
            "harness hooks: not installed - no harness config at {}. Run: memory install claude-code",
            paths.join(" or ")
        ));
        return None;
    }
    let before = err.len();
    for h in &hs {
        let leftovers = stale(i, h);
        if !leftovers.is_empty() {
            err.push(format!(
                "harness hooks ({h}): {} still run an earlier memory integration. Run: memory install {h}",
                leftovers.join(", ")
            ));
        }
        if IDS.contains(h) {
            let Ok(path) = config_path(h, i.home, i.env) else {
                continue;
            };
            if let Some(raw) = (i.read)(&path) {
                let files = managed_native_settings(h, i.home, &raw).unwrap_or_default();
                let files = if files.is_empty() {
                    vec![crate::harness::settings::settings_path(i.env, i.home)]
                } else {
                    files
                };
                check_native_bundle(i, h, &path, &raw, out, err);
                out.push(format!(
                    "native hooks ({h}): {path}; settings: {}",
                    files.join(", ")
                ));
                if leaks(&raw) {
                    err.push(format!(
                        "native hooks ({h}): {path} carries a credential. Run: memory install {h}"
                    ));
                }
            }
        }
    }
    check_plugins(i, out);
    check_bundles(i, &hs, out, err);
    Some(err.len() > before)
}

pub fn is_executable(p: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

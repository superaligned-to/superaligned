use std::fmt;

use memory_core::js_json::JsonValue;

use super::openclaw;

const HERMES_TIMEOUT_MS: u64 = 120_000;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub const HARNESS_IDS: [&str; 13] = [
    "claude-code",
    "codex",
    "opencode",
    "openclaw",
    "hermes",
    "omp",
    "cursor",
    "gemini-cli",
    "copilot-cli",
    "kiro-cli",
    "amp",
    "cline-cli",
    "devin-cli",
];

pub const HERMES_FILES: [(&str, &str); 3] = [
    (
        "__init__.py",
        include_str!("../../../../apps/hermes/memory/__init__.py"),
    ),
    (
        "host.py",
        include_str!("../../../../apps/hermes/memory/host.py"),
    ),
    (
        "plugin.yaml",
        include_str!("../../../../apps/hermes/memory/plugin.yaml"),
    ),
];

pub fn is_harness_id(raw: &str) -> bool {
    HARNESS_IDS.contains(&raw)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Merge {
    Replace,
    JsonMergeMcp,
    JsonMergeNativeHooks,
    StripNativeHooks,
    RemoveLegacy,
    RemoveManaged,
}

impl Merge {
    pub fn as_str(self) -> &'static str {
        match self {
            Merge::Replace => "replace",
            Merge::JsonMergeMcp => "json-merge-mcp",
            Merge::JsonMergeNativeHooks => "json-merge-native-hooks",
            Merge::StripNativeHooks => "strip-native-hooks",
            Merge::RemoveLegacy => "remove-legacy",
            Merge::RemoveManaged => "remove-managed",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstallTarget {
    pub path: String,
    pub contents: String,
    pub mode: u32,
    pub merge: Merge,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstallPlan {
    pub harness: String,
    pub targets: Vec<InstallTarget>,
    pub commands: Vec<Vec<String>>,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct InstallOpts {
    pub harness: String,
    pub bin: String,
    pub url: String,
    pub namespace: String,
    pub home: String,
    pub settings_file: Option<String>,
    pub hermes_home: Option<String>,
    pub aclp_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallError(pub String);

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InstallError {}

fn err<T>(msg: String) -> Result<T, InstallError> {
    Err(InstallError(msg))
}

pub fn is_absolute(p: &str) -> bool {
    p.starts_with('/')
}

pub fn path_join(parts: &[&str]) -> String {
    let joined = parts
        .iter()
        .filter(|p| !p.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("/");
    if joined.is_empty() {
        return ".".to_owned();
    }
    let abs = joined.starts_with('/');
    let trailing = joined.ends_with('/');
    let mut out: Vec<&str> = Vec::new();
    for seg in joined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if matches!(out.last(), Some(l) if *l != "..") {
                    out.pop();
                } else if !abs {
                    out.push("..");
                }
            }
            s => out.push(s),
        }
    }
    let mut res = out.join("/");
    if res.is_empty() && !abs {
        res = ".".to_owned();
    }
    if trailing && !res.is_empty() && res != "." {
        res.push('/');
    }
    if abs { format!("/{res}") } else { res }
}

pub fn path_dirname(p: &str) -> String {
    let trimmed = p.trim_end_matches('/');
    if trimmed.is_empty() {
        return if p.starts_with('/') {
            "/".to_owned()
        } else {
            ".".to_owned()
        };
    }
    match trimmed.rfind('/') {
        None => ".".to_owned(),
        Some(i) => {
            let d = trimmed[..i].trim_end_matches('/');
            if d.is_empty() {
                "/".to_owned()
            } else {
                d.to_owned()
            }
        }
    }
}

fn require_absolute(what: &str, val: &str) -> Result<(), InstallError> {
    if is_absolute(val) {
        return Ok(());
    }
    err(format!("{what} must be an absolute path: {val}"))
}

fn validate(opts: &InstallOpts) -> Result<(), InstallError> {
    if !is_harness_id(&opts.harness) {
        return err(format!(
            "unknown harness: {} (expected one of {})",
            opts.harness,
            HARNESS_IDS.join(", ")
        ));
    }
    require_absolute("memory binary", &opts.bin)?;
    require_absolute("home", &opts.home)?;
    if let Some(h) = &opts.hermes_home {
        require_absolute("HERMES_HOME", h)?;
    }
    if let Some(sf) = &opts.settings_file {
        require_absolute("settings file", sf)?;
        if opts.harness == "openclaw" {
            return err("--settings-file is not supported for openclaw".to_owned());
        }
    }
    if opts.namespace.trim().is_empty() {
        return err("namespace must not be empty".to_owned());
    }
    match url::Url::parse(&opts.url) {
        Ok(u) if u.scheme() == "http" || u.scheme() == "https" => Ok(()),
        Ok(_) => err(format!("url must be http or https: {}", opts.url)),
        Err(_) => err(format!("url is not a valid URL: {}", opts.url)),
    }
}

pub fn s(v: &str) -> JsonValue {
    JsonValue::String(v.to_owned())
}

pub fn obj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

pub fn shell_quote(arg: &str, always: bool) -> String {
    let plain = !always
        && !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_./:=@%+-".contains(c));
    if plain {
        return arg.to_owned();
    }
    format!("'{}'", arg.replace('\'', "'\"'\"'"))
}

fn pretty(v: &JsonValue) -> String {
    format!("{}\n", v.to_json_pretty_string())
}

pub fn secret_target(opts: &InstallOpts) -> InstallTarget {
    let mut entries = vec![
        ("version", JsonValue::from(2_i64)),
        ("url", s(&opts.url)),
        ("namespace", s(&opts.namespace)),
    ];
    if let Some(aclp) = &opts.aclp_url {
        entries.push(("aclpUrl", s(aclp)));
    }
    InstallTarget {
        path: opts
            .settings_file
            .clone()
            .unwrap_or_else(|| path_join(&[&opts.home, ".memory", "harness.json"])),
        contents: pretty(&obj(entries)),
        mode: 0o600,
        merge: Merge::Replace,
    }
}

pub fn claude_code_mcp_servers(bin: &str) -> JsonValue {
    obj(vec![(
        "memory",
        obj(vec![
            ("type", s("stdio")),
            ("command", s(bin)),
            ("args", JsonValue::Array(vec![s("mcp-bridge")])),
        ]),
    )])
}

pub fn hermes_dir(opts: &InstallOpts) -> String {
    opts.hermes_home
        .clone()
        .unwrap_or_else(|| path_join(&[&opts.home, ".hermes"]))
}

pub fn hermes_config(opts: &InstallOpts) -> JsonValue {
    let endpoint = opts
        .aclp_url
        .clone()
        .or_else(|| crate::install_paths::aclp_url(&opts.url, None));
    let mut entries = Vec::new();
    if let Some(endpoint) = endpoint {
        entries.push(("endpoint", s(&endpoint)));
    }
    entries.push(("timeout_ms", JsonValue::from(HERMES_TIMEOUT_MS)));
    obj(entries)
}

fn hermes_plan(opts: &InstallOpts, secret: InstallTarget) -> InstallPlan {
    let dir = hermes_dir(opts);
    let mut targets = vec![secret];
    for (name, body) in HERMES_FILES {
        targets.push(target(
            path_join(&[&dir, "plugins", "memory", name]),
            body.to_owned(),
            0o644,
            Merge::Replace,
        ));
    }
    targets.push(target(
        path_join(&[&dir, "memory.toml"]),
        memory_core::toml_json::to_string(&hermes_config(opts)),
        0o644,
        Merge::Replace,
    ));
    InstallPlan {
        harness: "hermes".to_owned(),
        targets,
        commands: Vec::new(),
        notes: vec![
            format!("Hermes loads the provider from {dir}/plugins/memory and reads {dir}/memory.toml."),
            "The provider posts each turn to memory's local ACLP endpoint; it fails open when memory is not running.".to_owned(),
            "Activate with: hermes config set memory.provider memory, restart Hermes, then confirm with: hermes memory status".to_owned(),
        ],
    }
}

fn target(path: String, contents: String, mode: u32, merge: Merge) -> InstallTarget {
    InstallTarget {
        path,
        contents,
        mode,
        merge,
    }
}

fn notes(items: &[&str]) -> Vec<String> {
    items.iter().map(|n| (*n).to_owned()).collect()
}

pub fn plan_for(opts: &InstallOpts) -> Result<InstallPlan, InstallError> {
    plan_for_env(opts, &memory_service::env_compat::Env::default())
}

pub fn plan_for_env(
    opts: &InstallOpts,
    env: &memory_service::env_compat::Env,
) -> Result<InstallPlan, InstallError> {
    validate(opts)?;
    if super::native::IDS.contains(&opts.harness.as_str()) {
        let mut resolved = opts.clone();
        resolved.settings_file = Some(
            opts.settings_file
                .clone()
                .unwrap_or_else(|| super::settings::settings_path(env, &opts.home)),
        );
        validate(&resolved)?;
        let secret = secret_target(&resolved);
        let mut targets = vec![secret];
        targets.extend(super::native::cleanup(&resolved, env)?);
        let mut notes = vec![format!(
            "{} hooks come from aclp (`aclp install {}`), and memory is registered as an ACLP server; restart the host after installation.",
            opts.harness, opts.harness
        )];
        if opts.harness == "claude-code" {
            targets.push(target(
                path_join(&[&opts.home, ".claude.json"]),
                pretty(&obj(vec![(
                    "mcpServers",
                    claude_code_mcp_servers(&opts.bin),
                )])),
                0o600,
                Merge::JsonMergeMcp,
            ));
            notes.push("Quit Claude Code before installing; it rewrites ~/.claude.json while running. Restart it, then confirm with: memory doctor and /mcp".into());
        }
        let plan = InstallPlan {
            harness: opts.harness.clone(),
            targets,
            commands: Vec::new(),
            notes,
        };
        return Ok(plan);
    }
    let secret = secret_target(opts);
    let home = opts.home.as_str();
    let plan = match opts.harness.as_str() {
        "hermes" => hermes_plan(opts, secret),
        _ => {
            let dir = path_join(&[home, ".openclaw", "extensions", "memory"]);
            InstallPlan {
                harness: "openclaw".to_owned(),
                targets: vec![
                    secret,
                    target(
                        path_join(&[&dir, "index.mjs"]),
                        openclaw::BUNDLE.to_owned(),
                        0o644,
                        Merge::Replace,
                    ),
                    target(
                        path_join(&[&dir, "package.json"]),
                        pretty(&openclaw::package()),
                        0o644,
                        Merge::Replace,
                    ),
                    target(
                        path_join(&[&dir, "openclaw.plugin.json"]),
                        pretty(&openclaw::manifest()),
                        0o644,
                        Merge::Replace,
                    ),
                ],
                commands: Vec::new(),
                notes: notes(&[
                    "OpenClaw loads the plugin from ~/.openclaw/extensions/memory; it reaches memory through its local ACLP endpoint.",
                    "Activation sets plugins.slots.memory, the plugin entry, conversation access and its config with openclaw config set, which needs the gateway stopped.",
                    "Restart the gateway, then confirm with: openclaw plugins inspect memory --runtime --json",
                ]),
            }
        }
    };
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harness_settings_carry_the_aclp_endpoint_only_when_one_is_known() {
        let opts = InstallOpts {
            url: "http://127.0.0.1:8787".to_owned(),
            namespace: "team".to_owned(),
            home: "/home/test".to_owned(),
            aclp_url: Some("http://127.0.0.1:8788/aclp".to_owned()),
            ..InstallOpts::default()
        };

        let body = JsonValue::from_json_str(&secret_target(&opts).contents)
            .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(
            body.get("aclpUrl").and_then(JsonValue::as_str),
            Some("http://127.0.0.1:8788/aclp")
        );

        let remote = InstallOpts {
            aclp_url: None,
            ..opts
        };

        let body = JsonValue::from_json_str(&secret_target(&remote).contents)
            .unwrap_or_else(|e| panic!("{e}"));

        assert!(body.get("aclpUrl").is_none());
    }
}

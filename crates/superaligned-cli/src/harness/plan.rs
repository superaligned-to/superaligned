use std::fmt;
use std::path::Path;

use serde_json::Value;
use superaligned_engine::core::compat::{Env, env_value_for};

use crate::cloud::{active, is_cloud_url, same_cloud_origin};
use crate::install_paths::mcp_binary_path;

pub const HARNESS_IDS: [&str; 24] = [
    "claude-code",
    "openclaw",
    "codex",
    "cursor",
    "opencode",
    "plasma",
    "antigravity",
    "droid",
    "goose",
    "cline-cli",
    "roo-code",
    "windsurf",
    "zed",
    "copilot-cli",
    "openhands",
    "continue",
    "zeroclaw",
    "picoclaw",
    "hermes",
    "amp",
    "kiro-cli",
    "devin-cli",
    "qwen-code",
    "omp",
];

const BRIDGE_ONLY: [&str; 5] = ["plasma", "roo-code", "continue", "zeroclaw", "picoclaw"];

#[must_use]
pub fn uses_bridge(harness: &str, remote_oauth: bool) -> bool {
    !remote_oauth || BRIDGE_ONLY.contains(&harness)
}

#[must_use]
pub fn is_harness_id(raw: &str) -> bool {
    HARNESS_IDS.contains(&raw)
}

#[must_use]
pub fn is_toml_harness(harness: &str) -> bool {
    matches!(harness, "codex" | "plasma" | "zeroclaw")
}

#[must_use]
pub fn is_yaml_harness(harness: &str) -> bool {
    matches!(harness, "goose" | "hermes")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Merge {
    Json(&'static [&'static str]),
    Toml(&'static [&'static str]),
    Yaml(&'static [&'static str]),
}

impl Merge {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Merge::Json(_) => "json-merge-mcp",
            Merge::Toml(_) => "toml-merge-mcp",
            Merge::Yaml(_) => "yaml-merge-mcp",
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
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct InstallOpts {
    pub harness: String,
    pub url: String,
    pub token: Option<String>,
    pub home: String,
    pub remote_oauth: bool,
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

fn is_windows_drive_abs(p: &str) -> bool {
    let bytes = p.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

fn is_windows_unc(p: &str) -> bool {
    p.starts_with(r"\\")
}

fn split_unc_root(p: &str) -> Option<(String, &str)> {
    let rest = p.strip_prefix(r"\\")?;
    let sep_pos = rest.find(['\\', '/']);
    let (server, after_server) = match sep_pos {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, ""),
    };
    if server.is_empty() {
        return None;
    }
    let after_server = after_server.trim_start_matches(['\\', '/']);
    if after_server.is_empty() {
        return Some((format!(r"\\{server}"), ""));
    }
    let share_pos = after_server.find(['\\', '/']);
    let (share, tail) = match share_pos {
        Some(i) => (&after_server[..i], &after_server[i + 1..]),
        None => (after_server, ""),
    };
    if share.is_empty() {
        Some((format!(r"\\{server}"), ""))
    } else {
        Some((format!(r"\\{server}\{share}"), tail))
    }
}

#[must_use]
pub fn is_absolute(p: &str) -> bool {
    Path::new(p).is_absolute() || p.starts_with('/') || is_windows_drive_abs(p) || is_windows_unc(p)
}

fn normalize_segments<'a>(segments: impl Iterator<Item = &'a str>, abs: bool) -> Vec<&'a str> {
    let mut out: Vec<&'a str> = Vec::new();
    for seg in segments {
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
    out
}

#[must_use]
pub fn path_join(parts: &[&str]) -> String {
    let non_empty: Vec<&str> = parts.iter().copied().filter(|p| !p.is_empty()).collect();
    let Some((&first, rest)) = non_empty.split_first() else {
        return ".".to_owned();
    };
    let trailing = non_empty
        .last()
        .is_some_and(|p| p.ends_with('/') || p.ends_with('\\'));

    if is_windows_unc(first) {
        let (root, first_tail) = split_unc_root(first).unwrap_or_else(|| (r"\\".to_owned(), ""));
        let segs = std::iter::once(first_tail)
            .chain(rest.iter().copied())
            .flat_map(|p| p.split(['/', '\\']));
        let out = normalize_segments(segs, true);
        if out.is_empty() {
            return root;
        }
        let mut res = format!(r"{root}\{}", out.join(r"\"));
        if trailing && !res.ends_with('\\') {
            res.push('\\');
        }
        return res;
    }

    if is_windows_drive_abs(first) {
        let drive = &first[..2];
        let sep = if first.as_bytes()[2] == b'\\' {
            '\\'
        } else {
            '/'
        };
        let sep_str = if sep == '\\' { r"\" } else { "/" };
        let segs = std::iter::once(&first[3..])
            .chain(rest.iter().copied())
            .flat_map(|p| p.split(['/', '\\']));
        let out = normalize_segments(segs, true);
        let mut res = format!("{drive}{sep}{}", out.join(sep_str));
        if trailing && !out.is_empty() && !res.ends_with(sep) {
            res.push(sep);
        }
        return res;
    }

    let abs = first.starts_with('/');
    let sep = if !abs && non_empty.iter().any(|p| p.contains('\\')) {
        '\\'
    } else {
        '/'
    };
    let sep_str = if sep == '\\' { r"\" } else { "/" };
    let segs = non_empty.iter().flat_map(|p| p.split(['/', '\\']));
    let out = normalize_segments(segs, abs);
    let mut res = out.join(sep_str);
    if res.is_empty() && !abs {
        res = ".".to_owned();
    }
    if trailing && !res.is_empty() && res != "." {
        res.push(sep);
    }
    if abs { format!("/{res}") } else { res }
}

fn require_absolute(what: &str, val: &str) -> Result<(), InstallError> {
    if is_absolute(val) {
        return Ok(());
    }
    err(format!("{what} must be an absolute path: {val}"))
}

pub fn mcp_endpoint_url(base_url: &str) -> Result<String, InstallError> {
    let mut u = match url::Url::parse(base_url) {
        Ok(u) if matches!(u.scheme(), "http" | "https") && u.host_str().is_some() => u,
        Ok(_) => return err(format!("url must be http or https: {base_url}")),
        Err(_) => return err(format!("url is not a valid URL: {base_url}")),
    };
    if !u.username().is_empty() || u.password().is_some() {
        return err("url must not embed credentials".to_owned());
    }
    u.set_query(Some("tools=core"));
    u.set_fragment(None);
    while u.path().ends_with('/') {
        let before = u.path().len();
        {
            let Ok(mut segs) = u.path_segments_mut() else {
                return err(format!("url is not a valid URL: {base_url}"));
            };
            segs.pop_if_empty();
        }
        if u.path().len() == before {
            break;
        }
    }
    if !u.path().ends_with("/mcp") {
        let Ok(mut segs) = u.path_segments_mut() else {
            return err(format!("url is not a valid URL: {base_url}"));
        };
        segs.pop_if_empty().push("mcp");
    }
    Ok(u.to_string())
}

fn validate(opts: &InstallOpts) -> Result<String, InstallError> {
    if !is_harness_id(&opts.harness) {
        return err(format!(
            "unknown agent: {} (expected one of {})",
            opts.harness,
            HARNESS_IDS.join(", ")
        ));
    }
    require_absolute("home", &opts.home)?;
    if let Some(token) = &opts.token
        && token.trim().is_empty()
    {
        return err("token must not be empty".to_owned());
    }
    mcp_endpoint_url(&opts.url)
}

#[must_use]
pub fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}

#[must_use]
pub fn obj(entries: Vec<(&str, Value)>) -> Value {
    Value::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

fn pretty(v: &Value) -> String {
    format!("{}\n", serde_json::to_string_pretty(v).unwrap_or_default())
}

pub const MCP_NAME: &str = "superaligned";

#[must_use]
pub fn mcp_key(harness: &str) -> &'static [&'static str] {
    match harness {
        "codex" | "hermes" => &["mcp_servers"],
        "plasma" => &["mcp"],
        "opencode" | "openclaw" | "zeroclaw" => &["mcp", "servers"],
        "zed" => &["context_servers"],
        "goose" => &["extensions"],
        "picoclaw" => &["tools", "mcp", "servers"],
        "amp" => &["amp.mcpServers"],
        _ => &["mcpServers"],
    }
}

fn bridge_entry(harness: &str, url: Option<&str>) -> Value {
    let mut args = vec![s("mcp"), s(harness)];
    if let Some(url) = url {
        args.extend([s("--url"), s(url)]);
    }
    if harness == "opencode" {
        let mut command = Vec::with_capacity(args.len() + 1);
        command.push(s(&mcp_binary_path()));
        command.extend(args);
        return obj(vec![
            ("type", s("local")),
            ("command", Value::Array(command)),
        ]);
    }
    if harness == "goose" {
        return obj(vec![
            ("enabled", Value::Bool(true)),
            ("name", s(MCP_NAME)),
            ("type", s("stdio")),
            ("cmd", s(&mcp_binary_path())),
            ("args", Value::Array(args)),
        ]);
    }
    let mut entries = vec![
        ("command", s(&mcp_binary_path())),
        ("args", Value::Array(args)),
    ];
    match harness {
        "continue" => entries.push(("type", s("stdio"))),
        "copilot-cli" => {
            entries.push(("type", s("stdio")));
            entries.push(("tools", Value::Array(vec![s("*")])));
        }
        "zeroclaw" => entries.push(("transport", s("stdio"))),
        "picoclaw" => entries.push(("enabled", Value::Bool(true))),
        _ => {}
    }
    obj(entries)
}

fn normalized_base_url(raw: &str) -> Option<String> {
    let mut u = url::Url::parse(raw).ok()?;
    if !u.username().is_empty() || u.password().is_some() {
        return None;
    }
    u.set_query(None);
    u.set_fragment(None);
    Some(u.to_string().trim_end_matches('/').to_owned())
}

fn cloud_entry(opts: &InstallOpts, mcp_url: &str) -> Value {
    let harness = opts.harness.as_str();
    if uses_bridge(harness, opts.remote_oauth) {
        let in_use = active(&opts.home).is_some_and(|p| same_cloud_origin(&p.url, &opts.url));
        let clean = (!in_use).then(|| normalized_base_url(&opts.url)).flatten();
        return bridge_entry(harness, clean.as_deref());
    }
    let mut entry = mcp_entry(harness, mcp_url, None);
    if let Some(fields) = entry.as_object_mut() {
        match harness {
            "opencode" => {
                fields.remove("oauth");
            }
            "hermes" | "openclaw" | "openhands" => {
                fields.insert("auth".to_owned(), s("oauth"));
            }
            _ => {}
        }
    }
    entry
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloudLogin {
    Session,
    Command(String),
    Browser,
}

#[must_use]
pub fn cloud_login_for(harness: &str, remote_oauth: bool) -> CloudLogin {
    if uses_bridge(harness, remote_oauth) {
        return CloudLogin::Session;
    }
    match harness {
        "claude-code" => CloudLogin::Command("/mcp".to_owned()),
        "copilot-cli" => CloudLogin::Command(format!("/mcp auth {MCP_NAME}")),
        "omp" => CloudLogin::Command(format!("/mcp reauth {MCP_NAME}")),
        "codex" | "hermes" | "openclaw" | "devin-cli" => {
            let bin = harness.trim_end_matches("-cli");
            CloudLogin::Command(format!("{bin} mcp login {MCP_NAME}"))
        }
        _ => CloudLogin::Browser,
    }
}

fn cloud_note(harness: &str, remote_oauth: bool) -> String {
    match cloud_login_for(harness, remote_oauth) {
        CloudLogin::Session => format!(
            "{harness} reaches Superaligned Cloud through `superaligned mcp {harness}`, which uses your `superaligned login` session."
        ),
        CloudLogin::Command(login) => {
            format!("{harness} signs in to Superaligned Cloud on its own; start it with `{login}`.")
        }
        CloudLogin::Browser => format!(
            "{harness} signs in to Superaligned Cloud on its own; approve it in the browser when it asks."
        ),
    }
}

#[must_use]
pub fn mcp_entry(harness: &str, mcp_url: &str, token: Option<&str>) -> Value {
    let auth = token
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| obj(vec![("Authorization", s(&format!("Bearer {t}")))]));
    let mut entries = match harness {
        "claude-code" | "droid" | "omp" => vec![("type", s("http")), ("url", s(mcp_url))],
        "copilot-cli" => vec![
            ("type", s("http")),
            ("url", s(mcp_url)),
            ("tools", Value::Array(vec![s("*")])),
        ],
        "opencode" => vec![
            ("type", s("remote")),
            ("url", s(mcp_url)),
            ("oauth", Value::Bool(false)),
        ],
        "openclaw" | "openhands" => {
            vec![("transport", s("streamable-http")), ("url", s(mcp_url))]
        }
        "qwen-code" => vec![("httpUrl", s(mcp_url))],
        "antigravity" => vec![("disabled", Value::Bool(false)), ("serverUrl", s(mcp_url))],
        "windsurf" => vec![("serverUrl", s(mcp_url))],
        "cline-cli" => vec![("type", s("streamableHttp")), ("url", s(mcp_url))],
        "roo-code" | "continue" => vec![("type", s("streamable-http")), ("url", s(mcp_url))],
        "goose" => vec![
            ("enabled", Value::Bool(true)),
            ("name", s(MCP_NAME)),
            ("type", s("streamable_http")),
            ("uri", s(mcp_url)),
        ],
        _ => vec![("url", s(mcp_url))],
    };
    if let Some(headers) = auth {
        let header_key = if harness == "codex" {
            "http_headers"
        } else {
            "headers"
        };
        entries.push((header_key, headers));
    }
    obj(entries)
}

fn xdg_config_home_for(home: &str, env: &Env, windows: bool) -> String {
    env_value_for(env, "XDG_CONFIG_HOME", windows)
        .filter(|v| is_absolute(v))
        .unwrap_or_else(|| path_join(&[home, ".config"]))
}

fn appdata_dir(home: &str, env: &Env, windows: bool) -> String {
    env_value_for(env, "APPDATA", windows)
        .filter(|v| is_absolute(v))
        .unwrap_or_else(|| path_join(&[home, "AppData", "Roaming"]))
}

fn opencode_config_dir_for(home: &str, env: &Env, windows: bool) -> String {
    env_value_for(env, "OPENCODE_CONFIG_DIR", windows)
        .filter(|v| is_absolute(v))
        .unwrap_or_else(|| path_join(&[&xdg_config_home_for(home, env, windows), "opencode"]))
}

#[must_use]
pub(crate) fn goose_config_dir_for(home: &str, env: &Env, windows: bool) -> String {
    if windows {
        path_join(&[&appdata_dir(home, env, true), "Block", "goose", "config"])
    } else {
        path_join(&[&xdg_config_home_for(home, env, false), "goose"])
    }
}

#[must_use]
fn zed_config_dir_for(home: &str, env: &Env, windows: bool) -> String {
    if windows {
        path_join(&[&appdata_dir(home, env, true), "Zed"])
    } else {
        path_join(&[&xdg_config_home_for(home, env, false), "zed"])
    }
}

#[must_use]
pub fn mcp_config_path_for(harness: &str, home: &str, env: &Env, windows: bool) -> String {
    match harness {
        "openclaw" => path_join(&[home, ".openclaw", "openclaw.json"]),
        "cursor" => path_join(&[home, ".cursor", "mcp.json"]),
        "plasma" => path_join(&[home, ".plasma", "config.toml"]),
        "antigravity" => path_join(&[home, ".gemini", "config", "mcp_config.json"]),
        "codex" => {
            let codex_home = env_value_for(env, "CODEX_HOME", windows)
                .unwrap_or_else(|| path_join(&[home, ".codex"]));
            path_join(&[&codex_home, "config.toml"])
        }
        "opencode" => path_join(&[
            &opencode_config_dir_for(home, env, windows),
            "opencode.json",
        ]),
        "droid" => path_join(&[home, ".factory", "mcp.json"]),
        "goose" => path_join(&[&goose_config_dir_for(home, env, windows), "config.yaml"]),
        "cline-cli" => path_join(&[
            home,
            ".cline",
            "data",
            "settings",
            "cline_mcp_settings.json",
        ]),
        "roo-code" => path_join(&[home, ".roo", "mcp.json"]),
        "windsurf" => path_join(&[home, ".codeium", "windsurf", "mcp_config.json"]),
        "zed" => path_join(&[&zed_config_dir_for(home, env, windows), "settings.json"]),
        "copilot-cli" => {
            let copilot_home = env_value_for(env, "COPILOT_HOME", windows)
                .filter(|v| is_absolute(v))
                .unwrap_or_else(|| path_join(&[home, ".copilot"]));
            path_join(&[&copilot_home, "mcp-config.json"])
        }
        "openhands" => path_join(&[home, ".openhands", "mcp.json"]),
        "continue" => path_join(&[home, ".continue", "config.json"]),
        "zeroclaw" => path_join(&[home, ".zeroclaw", "config.toml"]),
        "picoclaw" => path_join(&[home, ".picoclaw", "config.json"]),
        "hermes" => {
            let hermes_home = env_value_for(env, "HERMES_HOME", windows)
                .filter(|v| is_absolute(v))
                .unwrap_or_else(|| path_join(&[home, ".hermes"]));
            path_join(&[&hermes_home, "config.yaml"])
        }
        "amp" => path_join(&[
            &xdg_config_home_for(home, env, windows),
            "amp",
            "settings.json",
        ]),
        "kiro-cli" => path_join(&[home, ".kiro", "settings", "mcp.json"]),
        "devin-cli" => path_join(&[
            &xdg_config_home_for(home, env, windows),
            "devin",
            "mcp_config.json",
        ]),
        "qwen-code" => path_join(&[home, ".qwen", "settings.json"]),
        "omp" => path_join(&[home, ".omp", "agent", "mcp.json"]),
        _ => {
            if let Some(claude_dir) =
                env_value_for(env, "CLAUDE_CONFIG_DIR", windows).filter(|v| is_absolute(v))
            {
                path_join(&[&claude_dir, ".claude.json"])
            } else {
                path_join(&[home, ".claude.json"])
            }
        }
    }
}

#[must_use]
pub fn mcp_config_path_in(harness: &str, home: &str, env: &Env) -> String {
    mcp_config_path_for(harness, home, env, cfg!(windows))
}

fn nest(key: &[&str], v: Value) -> Value {
    key.iter().rev().fold(v, |acc, k| obj(vec![(*k, acc)]))
}

fn target(path: String, contents: String, mode: u32, merge: Merge) -> InstallTarget {
    InstallTarget {
        path,
        contents,
        mode,
        merge,
    }
}

pub fn plan_for_env(opts: &InstallOpts, env: &Env) -> Result<InstallPlan, InstallError> {
    let mcp_url = validate(opts)?;
    let cloud = is_cloud_url(&opts.home, &opts.url);
    let mut notes = vec![format!(
        "{} connects to Superaligned at {mcp_url}; restart it after installation.",
        opts.harness
    )];
    if opts.harness == "claude-code" {
        notes.push("Quit Claude Code before installing; it rewrites ~/.claude.json while running. Restart it, then confirm with: superaligned doctor and /mcp".into());
    }
    let key = mcp_key(&opts.harness);
    let entry = if cloud {
        notes.push(cloud_note(&opts.harness, opts.remote_oauth));
        cloud_entry(opts, &mcp_url)
    } else {
        mcp_entry(&opts.harness, &mcp_url, opts.token.as_deref())
    };
    let (contents, merge) = if is_yaml_harness(&opts.harness) {
        (
            super::yaml::render_yaml_doc(key[0], MCP_NAME, &entry),
            Merge::Yaml(key),
        )
    } else {
        let doc = nest(key, obj(vec![(MCP_NAME, entry)]));
        if is_toml_harness(&opts.harness) {
            (
                superaligned_engine::core::toml_json::to_string(&doc),
                Merge::Toml(key),
            )
        } else {
            (pretty(&doc), Merge::Json(key))
        }
    };
    Ok(InstallPlan {
        harness: opts.harness.clone(),
        targets: vec![target(
            mcp_config_path_in(&opts.harness, &opts.home, env),
            contents,
            0o600,
            merge,
        )],
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use superaligned_engine::core::compat::env_of;

    fn plan_of(h: &str) -> InstallPlan {
        plan_of_with_token(h, None)
    }

    fn plan_of_with_token(h: &str, token: Option<&str>) -> InstallPlan {
        plan_for_env(
            &InstallOpts {
                harness: h.to_owned(),
                url: "http://127.0.0.1:8787".to_owned(),
                token: token.map(str::to_owned),
                home: "/home/test".to_owned(),
                ..InstallOpts::default()
            },
            &Env::default(),
        )
        .unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn mcp_endpoint_url_normalizes_trailing_slashes_and_avoids_double_mcp() {
        assert_eq!(
            mcp_endpoint_url("http://127.0.0.1:8787").unwrap_or_default(),
            "http://127.0.0.1:8787/mcp?tools=core"
        );
        assert_eq!(
            mcp_endpoint_url("http://127.0.0.1:8787/").unwrap_or_default(),
            "http://127.0.0.1:8787/mcp?tools=core"
        );
        assert_eq!(
            mcp_endpoint_url("http://127.0.0.1:8787/mcp?old=1").unwrap_or_default(),
            "http://127.0.0.1:8787/mcp?tools=core"
        );
        assert_eq!(
            mcp_endpoint_url("https://example.com/api/").unwrap_or_default(),
            "https://example.com/api/mcp?tools=core"
        );
        assert!(mcp_endpoint_url("ftp://127.0.0.1:8787").is_err());
    }

    #[test]
    fn every_json_mcp_servers_harness_gets_only_its_native_http_entry() {
        for (h, file, expected) in [
            (
                "claude-code",
                "/home/test/.claude.json",
                serde_json::json!({"mcpServers": {"superaligned": {"type": "http", "url": "http://127.0.0.1:8787/mcp?tools=core"}}}),
            ),
            (
                "cursor",
                "/home/test/.cursor/mcp.json",
                serde_json::json!({"mcpServers": {"superaligned": {"url": "http://127.0.0.1:8787/mcp?tools=core"}}}),
            ),
            (
                "antigravity",
                "/home/test/.gemini/config/mcp_config.json",
                serde_json::json!({"mcpServers": {"superaligned": {"disabled": false, "serverUrl": "http://127.0.0.1:8787/mcp?tools=core"}}}),
            ),
        ] {
            let plan = plan_of(h);
            assert_eq!(plan.targets.len(), 1, "{h}");
            assert_eq!(plan.targets[0].path, file);
            assert_eq!(plan.targets[0].merge, Merge::Json(&["mcpServers"]));
            let doc: Value =
                serde_json::from_str(&plan.targets[0].contents).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(doc, expected, "{h}");
        }
    }

    #[test]
    fn codex_and_plasma_get_http_url_tables_in_config_toml() {
        let codex = plan_of_with_token("codex", Some("tok_1"));
        assert_eq!(codex.targets.len(), 1);
        let ct = &codex.targets[0];
        assert_eq!(ct.path, "/home/test/.codex/config.toml");
        assert_eq!(ct.merge, Merge::Toml(&["mcp_servers"]));
        let cdoc = superaligned_engine::core::toml_json::parse(&ct.contents)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            cdoc,
            serde_json::json!({
                "mcp_servers": {
                    "superaligned": {
                        "url": "http://127.0.0.1:8787/mcp?tools=core",
                        "http_headers": {"Authorization": "Bearer tok_1"}
                    }
                }
            })
        );

        let plasma = plan_of_with_token("plasma", Some("tok_2"));
        assert_eq!(plasma.targets.len(), 1);
        let pt = &plasma.targets[0];
        assert_eq!(pt.path, "/home/test/.plasma/config.toml");
        assert_eq!(pt.merge, Merge::Toml(&["mcp"]));
        let pdoc = superaligned_engine::core::toml_json::parse(&pt.contents)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            pdoc,
            serde_json::json!({
                "mcp": {
                    "superaligned": {
                        "url": "http://127.0.0.1:8787/mcp?tools=core",
                        "headers": {"Authorization": "Bearer tok_2"}
                    }
                }
            })
        );
    }

    #[test]
    fn opencode_and_openclaw_get_http_entries_under_mcp_servers() {
        let plan = plan_of("opencode");
        assert_eq!(plan.targets.len(), 1);
        let t = &plan.targets[0];
        assert_eq!(t.path, "/home/test/.config/opencode/opencode.json");
        assert_eq!(t.merge, Merge::Json(&["mcp", "servers"]));
        let doc: Value = serde_json::from_str(&t.contents).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            doc,
            serde_json::json!({"mcp": {"servers": {"superaligned": {"type": "remote", "url": "http://127.0.0.1:8787/mcp?tools=core", "oauth": false}}}})
        );

        let claw = plan_of("openclaw");
        assert_eq!(claw.targets.len(), 1);
        let ct = &claw.targets[0];
        assert_eq!(ct.path, "/home/test/.openclaw/openclaw.json");
        assert_eq!(ct.merge, Merge::Json(&["mcp", "servers"]));
        let doc: Value = serde_json::from_str(&ct.contents).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            doc,
            serde_json::json!({"mcp": {"servers": {"superaligned": {"transport": "streamable-http", "url": "http://127.0.0.1:8787/mcp?tools=core"}}}})
        );
    }

    #[test]
    fn env_overrides_codex_home_and_xdg_config_home() {
        let env = env_of([
            ("CODEX_HOME", "/custom/codex"),
            ("XDG_CONFIG_HOME", "/custom/xdg"),
        ]);
        assert_eq!(
            mcp_config_path_in("codex", "/home/test", &env),
            "/custom/codex/config.toml"
        );
        assert_eq!(
            mcp_config_path_in("opencode", "/home/test", &env),
            "/custom/xdg/opencode/opencode.json"
        );
    }

    #[test]
    fn windows_drive_and_unc_paths_are_absolute_and_joined() {
        assert!(is_absolute("/home/alice"));
        assert!(is_absolute(r"C:\Users\alice"));
        assert!(is_absolute("C:/Users/alice"));
        assert!(is_absolute(r"\\server\share\alice"));
        assert!(is_absolute(r"\\server\share"));
        assert!(!is_absolute("C:relative"));
        assert!(!is_absolute("relative/path"));
        assert!(!is_absolute(""));

        assert_eq!(
            path_join(&[r"C:\Users\alice", ".cursor", "mcp.json"]),
            r"C:\Users\alice\.cursor\mcp.json"
        );
        assert_eq!(
            path_join(&["C:/Users/alice", ".cursor", "mcp.json"]),
            "C:/Users/alice/.cursor/mcp.json"
        );
        assert_eq!(
            path_join(&[r"C:\Users\alice\", "..", "bob", ".claude.json"]),
            r"C:\Users\bob\.claude.json"
        );
        assert_eq!(path_join(&[r"C:\", ".."]), r"C:\");
        assert_eq!(
            path_join(&[r"\\server\share\alice", ".cursor", "mcp.json"]),
            r"\\server\share\alice\.cursor\mcp.json"
        );
        assert_eq!(
            path_join(&[r"\\server\share", "..", "x"]),
            r"\\server\share\x"
        );

        let win_plan = plan_for_env(
            &InstallOpts {
                harness: "cursor".to_owned(),
                url: "http://127.0.0.1:8787".to_owned(),
                token: None,
                home: r"C:\Users\alice".to_owned(),
                ..InstallOpts::default()
            },
            &Env::default(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(win_plan.targets[0].path, r"C:\Users\alice\.cursor\mcp.json");

        let unc_plan = plan_for_env(
            &InstallOpts {
                harness: "claude-code".to_owned(),
                url: "http://127.0.0.1:8787".to_owned(),
                token: None,
                home: r"\\fileserver\profiles\alice".to_owned(),
                ..InstallOpts::default()
            },
            &Env::default(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            unc_plan.targets[0].path,
            r"\\fileserver\profiles\alice\.claude.json"
        );
    }

    #[test]
    fn all_24_mcp_targets_build_valid_plans_with_expected_paths_and_schemas() {
        assert_eq!(HARNESS_IDS.len(), 24);
        let goose_path = if cfg!(windows) {
            "/home/test/AppData/Roaming/Block/goose/config/config.yaml"
        } else {
            "/home/test/.config/goose/config.yaml"
        };
        let zed_path = if cfg!(windows) {
            "/home/test/AppData/Roaming/Zed/settings.json"
        } else {
            "/home/test/.config/zed/settings.json"
        };
        for (h, path, merge) in [
            (
                "droid",
                "/home/test/.factory/mcp.json",
                Merge::Json(&["mcpServers"]),
            ),
            ("goose", goose_path, Merge::Yaml(&["extensions"])),
            (
                "cline-cli",
                "/home/test/.cline/data/settings/cline_mcp_settings.json",
                Merge::Json(&["mcpServers"]),
            ),
            (
                "roo-code",
                "/home/test/.roo/mcp.json",
                Merge::Json(&["mcpServers"]),
            ),
            (
                "windsurf",
                "/home/test/.codeium/windsurf/mcp_config.json",
                Merge::Json(&["mcpServers"]),
            ),
            ("zed", zed_path, Merge::Json(&["context_servers"])),
            (
                "copilot-cli",
                "/home/test/.copilot/mcp-config.json",
                Merge::Json(&["mcpServers"]),
            ),
            (
                "openhands",
                "/home/test/.openhands/mcp.json",
                Merge::Json(&["mcpServers"]),
            ),
            (
                "continue",
                "/home/test/.continue/config.json",
                Merge::Json(&["mcpServers"]),
            ),
            (
                "zeroclaw",
                "/home/test/.zeroclaw/config.toml",
                Merge::Toml(&["mcp", "servers"]),
            ),
            (
                "picoclaw",
                "/home/test/.picoclaw/config.json",
                Merge::Json(&["tools", "mcp", "servers"]),
            ),
            (
                "hermes",
                "/home/test/.hermes/config.yaml",
                Merge::Yaml(&["mcp_servers"]),
            ),
            (
                "amp",
                "/home/test/.config/amp/settings.json",
                Merge::Json(&["amp.mcpServers"]),
            ),
            (
                "kiro-cli",
                "/home/test/.kiro/settings/mcp.json",
                Merge::Json(&["mcpServers"]),
            ),
            (
                "devin-cli",
                "/home/test/.config/devin/mcp_config.json",
                Merge::Json(&["mcpServers"]),
            ),
            (
                "qwen-code",
                "/home/test/.qwen/settings.json",
                Merge::Json(&["mcpServers"]),
            ),
            (
                "omp",
                "/home/test/.omp/agent/mcp.json",
                Merge::Json(&["mcpServers"]),
            ),
        ] {
            let plan = plan_of(h);
            assert_eq!(plan.targets.len(), 1, "{h}");
            assert_eq!(plan.targets[0].path, path, "{h}");
            assert_eq!(plan.targets[0].merge, merge, "{h}");
        }

        let hermes = plan_of_with_token("hermes", Some("tok_h"));
        assert!(hermes.targets[0].contents.contains("mcp_servers:"));
        assert!(
            hermes.targets[0]
                .contents
                .contains("url: \"http://127.0.0.1:8787/mcp?tools=core\"")
        );
        assert!(
            hermes.targets[0]
                .contents
                .contains("Authorization: \"Bearer tok_h\"")
        );

        let amp: Value =
            serde_json::from_str(&plan_of("amp").targets[0].contents).unwrap_or_default();
        assert_eq!(
            amp["amp.mcpServers"]["superaligned"]["url"],
            "http://127.0.0.1:8787/mcp?tools=core"
        );

        let qwen: Value =
            serde_json::from_str(&plan_of("qwen-code").targets[0].contents).unwrap_or_default();
        assert_eq!(
            qwen["mcpServers"]["superaligned"]["httpUrl"],
            "http://127.0.0.1:8787/mcp?tools=core"
        );

        let omp: Value =
            serde_json::from_str(&plan_of("omp").targets[0].contents).unwrap_or_default();
        assert_eq!(omp["mcpServers"]["superaligned"]["type"], "http");
        assert_eq!(
            omp["mcpServers"]["superaligned"]["url"],
            "http://127.0.0.1:8787/mcp?tools=core"
        );

        let oh: Value =
            serde_json::from_str(&plan_of("openhands").targets[0].contents).unwrap_or_default();
        assert_eq!(
            oh["mcpServers"]["superaligned"]["transport"],
            "streamable-http"
        );

        let copilot: Value =
            serde_json::from_str(&plan_of("copilot-cli").targets[0].contents).unwrap_or_default();
        assert_eq!(
            copilot["mcpServers"]["superaligned"]["tools"],
            serde_json::json!(["*"])
        );

        let goose = plan_of_with_token("goose", Some("tok_g"));
        assert!(goose.targets[0].contents.contains("type: streamable_http"));
        assert!(
            goose.targets[0]
                .contents
                .contains("uri: \"http://127.0.0.1:8787/mcp?tools=core\"")
        );
        assert!(
            goose.targets[0]
                .contents
                .contains("Authorization: \"Bearer tok_g\"")
        );

        let pico: Value =
            serde_json::from_str(&plan_of("picoclaw").targets[0].contents).unwrap_or_default();
        assert_eq!(
            pico["tools"]["mcp"]["servers"]["superaligned"]["url"],
            "http://127.0.0.1:8787/mcp?tools=core"
        );
    }

    #[test]
    fn env_overrides_claude_config_dir_and_opencode_config_dir() {
        let env = env_of([
            ("CLAUDE_CONFIG_DIR", "/custom/claude"),
            ("XDG_CONFIG_HOME", "/custom/xdg"),
            ("OPENCODE_CONFIG_DIR", "/custom/opencode"),
        ]);
        assert_eq!(
            mcp_config_path_in("claude-code", "/home/test", &env),
            "/custom/claude/.claude.json"
        );
        assert_eq!(
            mcp_config_path_in("opencode", "/home/test", &env),
            "/custom/opencode/opencode.json"
        );

        let rel_env = env_of([
            ("CLAUDE_CONFIG_DIR", "relative/claude"),
            ("OPENCODE_CONFIG_DIR", "relative/opencode"),
            ("XDG_CONFIG_HOME", "/custom/xdg"),
        ]);
        assert_eq!(
            mcp_config_path_in("claude-code", "/home/test", &rel_env),
            "/home/test/.claude.json"
        );
        assert_eq!(
            mcp_config_path_in("opencode", "/home/test", &rel_env),
            "/custom/xdg/opencode/opencode.json"
        );
    }

    #[test]
    fn opencode_with_bearer_token_disables_oauth() {
        let plan = plan_of_with_token("opencode", Some("tok_oc"));
        let doc: Value =
            serde_json::from_str(&plan.targets[0].contents).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            doc,
            serde_json::json!({
                "mcp": {
                    "servers": {
                        "superaligned": {
                            "type": "remote",
                            "url": "http://127.0.0.1:8787/mcp?tools=core",
                            "headers": {"Authorization": "Bearer tok_oc"},
                            "oauth": false
                        }
                    }
                }
            })
        );
    }

    #[test]
    fn zed_and_goose_use_appdata_on_windows_and_xdg_on_unix() {
        let win_env = env_of([
            ("AppData", r"C:\Users\alice\AppData\Roaming"),
            ("XDG_CONFIG_HOME", r"C:\Users\alice\xdg"),
        ]);
        assert_eq!(
            mcp_config_path_for("zed", r"C:\Users\alice", &win_env, true),
            r"C:\Users\alice\AppData\Roaming\Zed\settings.json"
        );
        assert_eq!(
            mcp_config_path_for("goose", r"C:\Users\alice", &win_env, true),
            r"C:\Users\alice\AppData\Roaming\Block\goose\config\config.yaml"
        );

        let rel_appdata = env_of([("APPDATA", "relative\\appdata")]);
        assert_eq!(
            mcp_config_path_for("zed", r"C:\Users\alice", &rel_appdata, true),
            r"C:\Users\alice\AppData\Roaming\Zed\settings.json"
        );
        assert_eq!(
            mcp_config_path_for("goose", r"C:\Users\alice", &rel_appdata, true),
            r"C:\Users\alice\AppData\Roaming\Block\goose\config\config.yaml"
        );

        let unix_env = env_of([
            ("APPDATA", "/ignored/appdata"),
            ("XDG_CONFIG_HOME", "/custom/xdg"),
        ]);
        assert_eq!(
            mcp_config_path_for("zed", "/home/alice", &unix_env, false),
            "/custom/xdg/zed/settings.json"
        );
        assert_eq!(
            mcp_config_path_for("goose", "/home/alice", &unix_env, false),
            "/custom/xdg/goose/config.yaml"
        );
        assert_eq!(
            mcp_config_path_for("zed", "/home/alice", &Env::default(), false),
            "/home/alice/.config/zed/settings.json"
        );
        assert_eq!(
            mcp_config_path_for("goose", "/home/alice", &Env::default(), false),
            "/home/alice/.config/goose/config.yaml"
        );
    }

    #[test]
    fn compat_and_aclp_hooks_agree_on_home_dir_across_windows_and_unix() {
        use std::path::PathBuf;

        use aclp_hooks::Platform;
        use aclp_hooks::paths::home_dir_from_vars;
        use superaligned_engine::core::compat::home_dir_for;

        let cases = [
            env_of([
                ("HOME", "/msys/home/dev"),
                ("USERPROFILE", r"C:\Users\dev"),
                ("HOMEDRIVE", "D:"),
                ("HOMEPATH", r"\Users\alt"),
            ]),
            env_of([
                ("USERPROFILE", "   "),
                ("HomeDrive", "C:"),
                ("homepath", r"\Users\dev"),
                ("HOME", "/msys/home/dev"),
            ]),
            env_of([("HOMEDRIVE", "C:"), ("Home", r"C:\Users\fallback")]),
            env_of([("USERPROFILE", ""), ("UserProfile", r"C:\Users\mixed")]),
            env_of([("HOME", "/home/unix")]),
            env_of([("USERPROFILE", r"C:\Users\only-profile")]),
            env_of([("HOME", "  "), ("USERPROFILE", "")]),
            Env::default(),
        ];

        for vars in &cases {
            assert_eq!(
                home_dir_for(vars, true).map(PathBuf::from),
                home_dir_from_vars(vars, Platform::Windows),
                "windows mismatch for {vars:?}"
            );
            assert_eq!(
                home_dir_for(vars, false).map(PathBuf::from),
                home_dir_from_vars(vars, Platform::Linux),
                "unix mismatch for {vars:?}"
            );
        }
    }

    #[test]
    fn cloud_defaults_to_stdio_bridge_and_remote_oauth_selects_http_except_bridge_only() {
        let cloud_url = "https://platform.superaligned.to";
        let cloud_mcp = "https://platform.superaligned.to/mcp?tools=core";
        let env = Env::default();

        for (h, expected_oauth_login) in [
            ("claude-code", CloudLogin::Command("/mcp".to_owned())),
            ("opencode", CloudLogin::Browser),
            (
                "codex",
                CloudLogin::Command("codex mcp login superaligned".to_owned()),
            ),
            ("antigravity", CloudLogin::Browser),
        ] {
            assert!(uses_bridge(h, false), "{h}");
            assert!(!uses_bridge(h, true), "{h}");
            assert_eq!(cloud_login_for(h, false), CloudLogin::Session, "{h}");
            assert_eq!(cloud_login_for(h, true), expected_oauth_login, "{h}");

            let bridged = plan_for_env(
                &InstallOpts {
                    harness: h.to_owned(),
                    url: cloud_url.to_owned(),
                    home: "/home/nonexistent-test".to_owned(),
                    remote_oauth: false,
                    ..InstallOpts::default()
                },
                &env,
            )
            .unwrap_or_else(|e| panic!("{h}: {e}"));
            let raw = &bridged.targets[0].contents;
            assert!(
                bridged
                    .notes
                    .iter()
                    .any(|n| n.contains(&format!("superaligned mcp {h}"))),
                "{h}: {:?}",
                bridged.notes
            );
            let doc: Value = if is_toml_harness(h) {
                superaligned_engine::core::toml_json::parse(raw)
                    .unwrap_or_else(|e| panic!("{h}: {e}"))
            } else {
                serde_json::from_str(raw).unwrap_or_else(|e| panic!("{h}: {e}"))
            };
            let entry = &mcp_key(h).iter().fold(&doc, |acc, k| &acc[*k])["superaligned"];
            if h == "opencode" {
                assert_eq!(entry["type"], "local", "{entry}");
                let cmd = entry["command"]
                    .as_array()
                    .unwrap_or_else(|| panic!("expected command array: {entry}"));
                assert_eq!(cmd[1], "mcp");
                assert_eq!(cmd[2], "opencode");
                assert_eq!(cmd[3], "--url");
                assert_eq!(cmd[4], cloud_url);
                assert!(entry.get("args").is_none(), "{entry}");
            } else {
                assert!(entry.get("command").is_some(), "{h}: {entry}");
                assert_eq!(
                    entry["args"],
                    serde_json::json!(["mcp", h, "--url", cloud_url]),
                    "{h}: {entry}"
                );
            }

            let oauth = plan_for_env(
                &InstallOpts {
                    harness: h.to_owned(),
                    url: cloud_url.to_owned(),
                    home: "/home/nonexistent-test".to_owned(),
                    remote_oauth: true,
                    ..InstallOpts::default()
                },
                &env,
            )
            .unwrap_or_else(|e| panic!("{h}: {e}"));
            let oauth_raw = &oauth.targets[0].contents;
            assert!(oauth_raw.contains(cloud_mcp), "{h}: {oauth_raw}");
            assert!(
                oauth
                    .notes
                    .iter()
                    .any(|n| n.contains("signs in to Superaligned Cloud on its own")),
                "{h}: {:?}",
                oauth.notes
            );

            let local = plan_for_env(
                &InstallOpts {
                    harness: h.to_owned(),
                    url: "http://127.0.0.1:8787".to_owned(),
                    home: "/home/nonexistent-test".to_owned(),
                    remote_oauth: false,
                    ..InstallOpts::default()
                },
                &env,
            )
            .unwrap_or_else(|e| panic!("{h}: {e}"));
            assert!(
                local.targets[0]
                    .contents
                    .contains("http://127.0.0.1:8787/mcp?tools=core"),
                "{h}: {}",
                local.targets[0].contents
            );
        }

        for h in BRIDGE_ONLY {
            assert!(uses_bridge(h, false), "{h}");
            assert!(uses_bridge(h, true), "{h}");
            assert_eq!(cloud_login_for(h, true), CloudLogin::Session, "{h}");
        }

        let goose = plan_for_env(
            &InstallOpts {
                harness: "goose".to_owned(),
                url: format!("{cloud_url}/?foo=bar#frag"),
                home: "/home/nonexistent-test".to_owned(),
                ..InstallOpts::default()
            },
            &env,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let goose_raw = &goose.targets[0].contents;
        assert!(goose_raw.contains("enabled: true"), "{goose_raw}");
        assert!(goose_raw.contains("name: superaligned"), "{goose_raw}");
        assert!(goose_raw.contains("type: stdio"), "{goose_raw}");
        assert!(goose_raw.contains("cmd: "), "{goose_raw}");
        assert!(
            goose_raw.contains(&format!("\"{cloud_url}\"")),
            "{goose_raw}"
        );
        assert!(!goose_raw.contains("foo=bar"), "{goose_raw}");
        assert!(!goose_raw.contains("frag"), "{goose_raw}");

        let copilot = plan_for_env(
            &InstallOpts {
                harness: "copilot-cli".to_owned(),
                url: cloud_url.to_owned(),
                home: "/home/nonexistent-test".to_owned(),
                ..InstallOpts::default()
            },
            &env,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let copilot_doc: Value =
            serde_json::from_str(&copilot.targets[0].contents).unwrap_or_else(|e| panic!("{e}"));
        let cp = &copilot_doc["mcpServers"]["superaligned"];
        assert_eq!(cp["type"], "stdio", "{cp}");
        assert_eq!(cp["tools"], serde_json::json!(["*"]), "{cp}");
        assert!(cp.get("command").is_some(), "{cp}");
        assert_eq!(
            cp["args"],
            serde_json::json!(["mcp", "copilot-cli", "--url", cloud_url]),
            "{cp}"
        );

        assert!(mcp_endpoint_url("https://user:pass@platform.superaligned.to").is_err());
        assert!(mcp_endpoint_url("http://user@127.0.0.1:8787").is_err());
        assert!(
            plan_for_env(
                &InstallOpts {
                    harness: "cursor".to_owned(),
                    url: "https://user:pass@platform.superaligned.to".to_owned(),
                    home: "/home/nonexistent-test".to_owned(),
                    ..InstallOpts::default()
                },
                &env,
            )
            .is_err()
        );
    }
}

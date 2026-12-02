use std::fmt;

use bfm_engine::core::compat::{Env, env_value};
use serde_json::Value;

pub const HARNESS_IDS: [&str; 8] = [
    "claude-code",
    "openclaw",
    "codex",
    "cursor",
    "opencode",
    "gemini-cli",
    "plasma",
    "antigravity",
];

#[must_use]
pub fn is_harness_id(raw: &str) -> bool {
    HARNESS_IDS.contains(&raw)
}

#[must_use]
pub fn is_toml_harness(harness: &str) -> bool {
    matches!(harness, "codex" | "plasma")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Merge {
    Replace,
    Settings,
    Json(&'static [&'static str]),
    Toml(&'static [&'static str]),
}

impl Merge {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Merge::Replace => "replace",
            Merge::Settings => "settings",
            Merge::Json(_) => "json-merge-mcp",
            Merge::Toml(_) => "toml-merge-mcp",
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
    pub existing_token: Option<String>,
    pub home: String,
    pub settings_file: Option<String>,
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

#[must_use]
pub fn is_absolute(p: &str) -> bool {
    p.starts_with('/')
}

#[must_use]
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

#[must_use]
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

pub fn mcp_endpoint_url(base_url: &str) -> Result<String, InstallError> {
    let mut u = match url::Url::parse(base_url) {
        Ok(u) if matches!(u.scheme(), "http" | "https") && u.host_str().is_some() => u,
        Ok(_) => return err(format!("url must be http or https: {base_url}")),
        Err(_) => return err(format!("url is not a valid URL: {base_url}")),
    };
    u.set_query(None);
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
            "unknown harness: {} (expected one of {})",
            opts.harness,
            HARNESS_IDS.join(", ")
        ));
    }
    require_absolute("home", &opts.home)?;
    if let Some(sf) = &opts.settings_file {
        require_absolute("settings file", sf)?;
    }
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

#[must_use]
pub fn secret_target(opts: &InstallOpts) -> InstallTarget {
    let mut entries = vec![("version", Value::from(2_i64)), ("url", s(&opts.url))];
    if let Some(token) = opts
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        entries.push(("token", s(token)));
    }
    InstallTarget {
        path: opts.settings_file.clone().unwrap_or_else(|| {
            path_join(&[
                &bfm_engine::core::compat::state_dir(&opts.home),
                "harness.toml",
            ])
        }),
        contents: bfm_engine::core::toml_json::to_string(&obj(entries)),
        mode: 0o600,
        merge: Merge::Settings,
    }
}

pub const MCP_NAME: &str = "superaligned";

#[must_use]
pub fn mcp_key(harness: &str) -> &'static [&'static str] {
    match harness {
        "codex" => &["mcp_servers"],
        "plasma" => &["mcp"],
        "opencode" | "openclaw" => &["mcp", "servers"],
        _ => &["mcpServers"],
    }
}

#[must_use]
pub fn mcp_entry(harness: &str, mcp_url: &str, token: Option<&str>) -> Value {
    let auth = token
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| obj(vec![("Authorization", s(&format!("Bearer {t}")))]));
    let mut entries = match harness {
        "claude-code" => vec![("type", s("http")), ("url", s(mcp_url))],
        "opencode" => vec![("type", s("remote")), ("url", s(mcp_url))],
        "openclaw" => vec![("transport", s("streamable-http")), ("url", s(mcp_url))],
        "gemini-cli" => vec![("httpUrl", s(mcp_url))],
        "antigravity" => vec![("disabled", Value::Bool(false)), ("serverUrl", s(mcp_url))],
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

#[must_use]
pub fn mcp_snippet(url: &str) -> String {
    let mcp_url = mcp_endpoint_url(url).unwrap_or_else(|_| url.to_owned());
    let doc = obj(vec![(
        "mcpServers",
        obj(vec![(MCP_NAME, mcp_entry("claude-code", &mcp_url, None))]),
    )]);
    serde_json::to_string_pretty(&doc).unwrap_or_default()
}

#[must_use]
pub fn mcp_config_path_in(harness: &str, home: &str, env: &Env) -> String {
    match harness {
        "openclaw" => path_join(&[home, ".openclaw", "openclaw.json"]),
        "cursor" => path_join(&[home, ".cursor", "mcp.json"]),
        "gemini-cli" => path_join(&[home, ".gemini", "settings.json"]),
        "plasma" => path_join(&[home, ".plasma", "config.toml"]),
        "antigravity" => path_join(&[home, ".gemini", "config", "mcp_config.json"]),
        "codex" => {
            let codex_home =
                env_value(env, "CODEX_HOME").unwrap_or_else(|| path_join(&[home, ".codex"]));
            path_join(&[&codex_home, "config.toml"])
        }
        "opencode" => {
            let xdg = env_value(env, "XDG_CONFIG_HOME")
                .filter(|v| is_absolute(v))
                .unwrap_or_else(|| path_join(&[home, ".config"]));
            path_join(&[&xdg, "opencode", "opencode.json"])
        }
        _ => path_join(&[home, ".claude.json"]),
    }
}

#[must_use]
pub fn mcp_config_path(harness: &str, home: &str) -> String {
    mcp_config_path_in(harness, home, &Env::default())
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

pub fn plan_for(opts: &InstallOpts) -> Result<InstallPlan, InstallError> {
    plan_for_env(opts, &Env::default())
}

pub fn plan_for_env(opts: &InstallOpts, env: &Env) -> Result<InstallPlan, InstallError> {
    let mut resolved = opts.clone();
    resolved.settings_file = Some(
        opts.settings_file
            .clone()
            .unwrap_or_else(|| super::settings::settings_path(env, &opts.home)),
    );
    let mcp_url = validate(&resolved)?;
    let header_token = resolved
        .token
        .as_deref()
        .or(resolved.existing_token.as_deref());
    let mut notes = vec![format!(
        "{} connects to Superaligned over HTTP MCP at {mcp_url}; restart it after installation.",
        opts.harness
    )];
    if opts.harness == "claude-code" {
        notes.push("Quit Claude Code before installing; it rewrites ~/.claude.json while running. Restart it, then confirm with: superaligned doctor and /mcp".into());
    }
    let key = mcp_key(&opts.harness);
    let doc = nest(
        key,
        obj(vec![(
            MCP_NAME,
            mcp_entry(&opts.harness, &mcp_url, header_token),
        )]),
    );
    let (contents, merge) = if is_toml_harness(&opts.harness) {
        (
            bfm_engine::core::toml_json::to_string(&doc),
            Merge::Toml(key),
        )
    } else {
        (pretty(&doc), Merge::Json(key))
    };
    Ok(InstallPlan {
        harness: opts.harness.clone(),
        targets: vec![
            secret_target(&resolved),
            target(
                mcp_config_path_in(&opts.harness, &opts.home, env),
                contents,
                0o600,
                merge,
            ),
        ],
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use bfm_engine::core::compat::env_of;

    fn plan_of(h: &str) -> InstallPlan {
        plan_of_with_token(h, None)
    }

    fn plan_of_with_token(h: &str, token: Option<&str>) -> InstallPlan {
        plan_for(&InstallOpts {
            harness: h.to_owned(),
            url: "http://127.0.0.1:8787".to_owned(),
            token: token.map(str::to_owned),
            existing_token: None,
            home: "/home/test".to_owned(),
            settings_file: None,
        })
        .unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn mcp_endpoint_url_normalizes_trailing_slashes_and_avoids_double_mcp() {
        assert_eq!(
            mcp_endpoint_url("http://127.0.0.1:8787").unwrap_or_default(),
            "http://127.0.0.1:8787/mcp"
        );
        assert_eq!(
            mcp_endpoint_url("http://127.0.0.1:8787/").unwrap_or_default(),
            "http://127.0.0.1:8787/mcp"
        );
        assert_eq!(
            mcp_endpoint_url("http://127.0.0.1:8787/mcp").unwrap_or_default(),
            "http://127.0.0.1:8787/mcp"
        );
        assert_eq!(
            mcp_endpoint_url("https://example.com/api/").unwrap_or_default(),
            "https://example.com/api/mcp"
        );
        assert!(mcp_endpoint_url("ftp://127.0.0.1:8787").is_err());
    }

    #[test]
    fn every_json_mcp_servers_harness_gets_native_http_entry_and_settings_file() {
        for (h, file, expected) in [
            (
                "claude-code",
                "/home/test/.claude.json",
                serde_json::json!({"mcpServers": {"superaligned": {"type": "http", "url": "http://127.0.0.1:8787/mcp"}}}),
            ),
            (
                "cursor",
                "/home/test/.cursor/mcp.json",
                serde_json::json!({"mcpServers": {"superaligned": {"url": "http://127.0.0.1:8787/mcp"}}}),
            ),
            (
                "gemini-cli",
                "/home/test/.gemini/settings.json",
                serde_json::json!({"mcpServers": {"superaligned": {"httpUrl": "http://127.0.0.1:8787/mcp"}}}),
            ),
            (
                "antigravity",
                "/home/test/.gemini/config/mcp_config.json",
                serde_json::json!({"mcpServers": {"superaligned": {"disabled": false, "serverUrl": "http://127.0.0.1:8787/mcp"}}}),
            ),
        ] {
            let plan = plan_of(h);
            assert_eq!(plan.targets.len(), 2, "{h}");
            let settings = bfm_engine::core::toml_json::parse(&plan.targets[0].contents)
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(
                settings,
                obj(vec![
                    ("version", Value::from(2_i64)),
                    ("url", s("http://127.0.0.1:8787"))
                ])
            );
            assert_eq!(plan.targets[0].merge, Merge::Settings);
            assert_eq!(plan.targets[1].path, file);
            assert_eq!(plan.targets[1].merge, Merge::Json(&["mcpServers"]));
            let doc: Value =
                serde_json::from_str(&plan.targets[1].contents).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(doc, expected, "{h}");
        }
    }

    #[test]
    fn codex_and_plasma_get_http_url_tables_in_config_toml() {
        let codex = plan_of_with_token("codex", Some("tok_1"));
        let ct = &codex.targets[1];
        assert_eq!(ct.path, "/home/test/.codex/config.toml");
        assert_eq!(ct.merge, Merge::Toml(&["mcp_servers"]));
        let cdoc =
            bfm_engine::core::toml_json::parse(&ct.contents).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            cdoc,
            serde_json::json!({
                "mcp_servers": {
                    "superaligned": {
                        "url": "http://127.0.0.1:8787/mcp",
                        "http_headers": {"Authorization": "Bearer tok_1"}
                    }
                }
            })
        );

        let plasma = plan_of_with_token("plasma", Some("tok_2"));
        let pt = &plasma.targets[1];
        assert_eq!(pt.path, "/home/test/.plasma/config.toml");
        assert_eq!(pt.merge, Merge::Toml(&["mcp"]));
        let pdoc =
            bfm_engine::core::toml_json::parse(&pt.contents).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            pdoc,
            serde_json::json!({
                "mcp": {
                    "superaligned": {
                        "url": "http://127.0.0.1:8787/mcp",
                        "headers": {"Authorization": "Bearer tok_2"}
                    }
                }
            })
        );
    }

    #[test]
    fn opencode_and_openclaw_get_http_entries_under_mcp_servers() {
        let plan = plan_of("opencode");
        let t = &plan.targets[1];
        assert_eq!(t.path, "/home/test/.config/opencode/opencode.json");
        assert_eq!(t.merge, Merge::Json(&["mcp", "servers"]));
        let doc: Value = serde_json::from_str(&t.contents).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            doc,
            serde_json::json!({"mcp": {"servers": {"superaligned": {"type": "remote", "url": "http://127.0.0.1:8787/mcp"}}}})
        );

        let claw = plan_of("openclaw");
        let ct = &claw.targets[1];
        assert_eq!(ct.path, "/home/test/.openclaw/openclaw.json");
        assert_eq!(ct.merge, Merge::Json(&["mcp", "servers"]));
        let doc: Value = serde_json::from_str(&ct.contents).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            doc,
            serde_json::json!({"mcp": {"servers": {"superaligned": {"transport": "streamable-http", "url": "http://127.0.0.1:8787/mcp"}}}})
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
    fn mcp_snippet_formats_http_json() {
        let snip = mcp_snippet("http://127.0.0.1:8787");
        let parsed: Value = serde_json::from_str(&snip).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            parsed,
            serde_json::json!({"mcpServers": {"superaligned": {"type": "http", "url": "http://127.0.0.1:8787/mcp"}}})
        );
    }
}

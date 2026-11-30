use std::fmt;

use serde_json::Value;

pub const HARNESS_IDS: [&str; 5] = ["claude-code", "cursor", "gemini-cli", "codex", "opencode"];

pub fn is_harness_id(raw: &str) -> bool {
    HARNESS_IDS.contains(&raw)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Merge {
    Replace,
    Json(&'static [&'static str]),
    Toml(&'static [&'static str]),
}

impl Merge {
    pub fn as_str(self) -> &'static str {
        match self {
            Merge::Replace => "replace",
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
    pub bin: String,
    pub url: String,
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
    if let Some(sf) = &opts.settings_file {
        require_absolute("settings file", sf)?;
    }
    match url::Url::parse(&opts.url) {
        Ok(u) if u.scheme() == "http" || u.scheme() == "https" => Ok(()),
        Ok(_) => err(format!("url must be http or https: {}", opts.url)),
        Err(_) => err(format!("url is not a valid URL: {}", opts.url)),
    }
}

pub fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}

pub fn obj(entries: Vec<(&str, Value)>) -> Value {
    Value::Object(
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

fn pretty(v: &Value) -> String {
    format!("{}\n", serde_json::to_string_pretty(v).unwrap_or_default())
}

pub fn secret_target(opts: &InstallOpts) -> InstallTarget {
    let entries = vec![("version", Value::from(2_i64)), ("url", s(&opts.url))];
    InstallTarget {
        path: opts.settings_file.clone().unwrap_or_else(|| {
            path_join(&[
                &bfm_engine::core::compat::state_dir(&opts.home),
                "harness.toml",
            ])
        }),
        contents: bfm_engine::core::toml_json::to_string(&obj(entries)),
        mode: 0o600,
        merge: Merge::Replace,
    }
}

pub const MCP_NAME: &str = "bfm";

pub fn mcp_key(harness: &str) -> &'static [&'static str] {
    match harness {
        "codex" => &["mcp_servers"],
        "opencode" => &["mcp", "servers"],
        _ => &["mcpServers"],
    }
}

pub fn mcp_entry(harness: &str, bin: &str) -> Value {
    let bridge = s("mcp-bridge");
    match harness {
        "codex" => obj(vec![
            ("command", s(bin)),
            ("args", Value::Array(vec![bridge])),
        ]),
        "opencode" => obj(vec![
            ("type", s("local")),
            ("command", Value::Array(vec![s(bin), bridge])),
        ]),
        _ => obj(vec![
            ("type", s("stdio")),
            ("command", s(bin)),
            ("args", Value::Array(vec![bridge])),
        ]),
    }
}

pub fn mcp_config_path(harness: &str, home: &str) -> String {
    match harness {
        "cursor" => path_join(&[home, ".cursor", "mcp.json"]),
        "gemini-cli" => path_join(&[home, ".gemini", "settings.json"]),
        "codex" => path_join(&[home, ".codex", "config.toml"]),
        "opencode" => path_join(&[home, ".config", "opencode", "opencode.json"]),
        _ => path_join(&[home, ".claude.json"]),
    }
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
    plan_for_env(opts, &bfm_engine::core::compat::Env::default())
}

pub fn plan_for_env(
    opts: &InstallOpts,
    env: &bfm_engine::core::compat::Env,
) -> Result<InstallPlan, InstallError> {
    validate(opts)?;
    let mut resolved = opts.clone();
    resolved.settings_file = Some(
        opts.settings_file
            .clone()
            .unwrap_or_else(|| super::settings::settings_path(env, &opts.home)),
    );
    validate(&resolved)?;
    let mut notes = vec![format!(
        "{} reaches BFM through the MCP server `bfm mcp-bridge`; restart it after installation.",
        opts.harness
    )];
    if opts.harness == "claude-code" {
        notes.push("Quit Claude Code before installing; it rewrites ~/.claude.json while running. Restart it, then confirm with: bfm doctor and /mcp".into());
    }
    let key = mcp_key(&opts.harness);
    let doc = nest(
        key,
        obj(vec![(MCP_NAME, mcp_entry(&opts.harness, &opts.bin))]),
    );
    let (contents, merge) = if opts.harness == "codex" {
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
                mcp_config_path(&opts.harness, &opts.home),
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

    #[test]
    fn every_harness_gets_the_bridge_in_its_own_mcp_config_and_the_settings_file() {
        for (h, file) in [
            ("claude-code", "/home/test/.claude.json"),
            ("cursor", "/home/test/.cursor/mcp.json"),
            ("gemini-cli", "/home/test/.gemini/settings.json"),
        ] {
            let plan = plan_for(&InstallOpts {
                harness: h.to_owned(),
                bin: "/opt/bin/bfm".to_owned(),
                url: "http://127.0.0.1:8787".to_owned(),
                home: "/home/test".to_owned(),
                settings_file: None,
            })
            .unwrap_or_else(|e| panic!("{e}"));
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
            assert_eq!(plan.targets[1].path, file);
            assert_eq!(plan.targets[1].merge, Merge::Json(&["mcpServers"]));
            assert!(plan.targets[1].contents.contains("mcp-bridge"), "{h}");
        }
    }

    fn plan_of(h: &str) -> InstallPlan {
        plan_for(&InstallOpts {
            harness: h.to_owned(),
            bin: "/opt/bin/bfm".to_owned(),
            url: "http://127.0.0.1:8787".to_owned(),
            home: "/home/test".to_owned(),
            settings_file: None,
        })
        .unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn codex_gets_an_mcp_servers_table_in_its_config_toml() {
        let plan = plan_of("codex");
        let t = &plan.targets[1];
        assert_eq!(t.path, "/home/test/.codex/config.toml");
        assert_eq!(t.merge, Merge::Toml(&["mcp_servers"]));
        let doc = bfm_engine::core::toml_json::parse(&t.contents).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            doc,
            serde_json::json!({"mcp_servers": {"bfm": {"command": "/opt/bin/bfm", "args": ["mcp-bridge"]}}})
        );
    }

    #[test]
    fn opencode_gets_a_local_server_under_mcp_servers() {
        let plan = plan_of("opencode");
        let t = &plan.targets[1];
        assert_eq!(t.path, "/home/test/.config/opencode/opencode.json");
        assert_eq!(t.merge, Merge::Json(&["mcp", "servers"]));
        let doc: Value = serde_json::from_str(&t.contents).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            doc,
            serde_json::json!({"mcp": {"servers": {"bfm": {"type": "local", "command": ["/opt/bin/bfm", "mcp-bridge"]}}}})
        );
    }
}

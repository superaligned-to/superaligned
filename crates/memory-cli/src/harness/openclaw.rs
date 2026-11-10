use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use memory_core::js_json::JsonValue;

use super::plan::shell_quote;
use super::plan::{obj, s};

pub const BUNDLE: &str = include_str!("../../assets/openclaw/index.mjs");

pub const PLUGIN_API: &str = ">=2026.10.5";

fn int(v: i64) -> JsonValue {
    JsonValue::from(v)
}

pub fn package() -> JsonValue {
    obj(vec![
        ("name", s("@superaligned-to/memory-openclaw")),
        ("version", s("0.1.0")),
        ("type", s("module")),
        (
            "openclaw",
            obj(vec![
                ("extensions", JsonValue::Array(vec![s("./index.mjs")])),
                ("compat", obj(vec![("pluginApi", s(PLUGIN_API))])),
            ]),
        ),
    ])
}

pub fn manifest() -> JsonValue {
    let ranged = |max: i64| {
        obj(vec![
            ("type", s("integer")),
            ("minimum", int(1)),
            ("maximum", int(max)),
        ])
    };
    obj(vec![
        ("id", s("memory")),
        ("name", s("Memory")),
        (
            "description",
            s("Long-term memory served by memory over ACLP, with search for the memory slot."),
        ),
        ("kind", s("memory")),
        (
            "configSchema",
            obj(vec![
                ("type", s("object")),
                ("additionalProperties", JsonValue::Bool(false)),
                (
                    "properties",
                    obj(vec![
                        ("aclpUrl", obj(vec![("type", s("string"))])),
                        ("apiUrl", obj(vec![("type", s("string"))])),
                        ("timeoutMs", ranged(9000)),
                    ]),
                ),
            ]),
        ),
    ])
}

fn set(key: &str, val: &JsonValue) -> Vec<String> {
    ["openclaw", "config", "set", key]
        .iter()
        .map(|a| (*a).to_owned())
        .chain([val.to_json_string(), "--strict-json".to_owned()])
        .collect()
}

pub fn activation(aclp_url: Option<&str>) -> Vec<Vec<String>> {
    let cfg = obj(aclp_url.map(|u| ("aclpUrl", s(u))).into_iter().collect());
    vec![
        set("plugins.slots.memory", &s("memory")),
        set("plugins.entries.memory.enabled", &JsonValue::Bool(true)),
        set(
            "plugins.entries.memory.hooks.allowConversationAccess",
            &JsonValue::Bool(true),
        ),
        set("plugins.entries.memory.config", &cfg),
    ]
}

fn executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

pub fn on_path(cmd: &str, path_env: Option<&str>) -> Option<PathBuf> {
    path_env?
        .split(':')
        .filter(|d| !d.is_empty())
        .map(|d| Path::new(d).join(cmd))
        .find(|p| executable(p))
}

pub fn run_quiet(argv: &[String], home: &str) -> bool {
    let Some((cmd, args)) = argv.split_first() else {
        return false;
    };
    Command::new(cmd)
        .args(args)
        .env("HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn activate(
    cmds: &[Vec<String>],
    path_env: Option<&str>,
    run: &mut dyn FnMut(&[String]) -> bool,
) -> Vec<String> {
    let print = |why: &str, rest: &[Vec<String>]| {
        let mut out = vec![why.to_owned()];
        out.extend(rest.iter().map(|c| {
            format!(
                "  {}",
                c.iter()
                    .map(|a| shell_quote(a, false))
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        }));
        out.push("then restart the gateway.".to_owned());
        out
    };
    let Some(cli) = on_path("openclaw", path_env) else {
        return print("openclaw is not on PATH; activate the plugin with:", cmds);
    };
    let cli = cli.to_string_lossy().into_owned();
    for (i, c) in cmds.iter().enumerate() {
        let argv: Vec<String> = std::iter::once(cli.clone())
            .chain(c.iter().skip(1).cloned())
            .collect();
        if !run(&argv) {
            return print(
                "openclaw config set refused (stop the gateway first), then run:",
                &cmds[i..],
            );
        }
    }
    vec!["activated the memory slot with openclaw config set; restart the gateway.".to_owned()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_bin(script: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "memory-openclaw-{}-{}",
            std::process::id(),
            script.len()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let cli = dir.join("openclaw");
        let _ = std::fs::write(&cli, script);
        let _ = std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755));
        dir
    }

    #[test]
    fn activation_replaces_the_plugin_config_with_the_aclp_endpoint() {
        let cmds = activation(Some("http://127.0.0.1:8788/aclp"));
        assert_eq!(
            cmds.last().map(|c| c[3..].to_vec()),
            Some(vec![
                "plugins.entries.memory.config".to_owned(),
                r#"{"aclpUrl":"http://127.0.0.1:8788/aclp"}"#.to_owned(),
                "--strict-json".to_owned(),
            ])
        );
        assert_eq!(
            activation(None).last().map(|c| c[4].clone()),
            Some("{}".to_owned())
        );
    }

    #[test]
    fn gateway_subprocess_uses_the_selected_install_home() {
        let probe =
            std::env::temp_dir().join(format!("memory-openclaw-home-{}", std::process::id()));
        let want = probe.display().to_string();
        let dir = tmp_bin(&format!("#!/bin/sh\n[ \"$HOME\" = \"{want}\" ]\n"));
        let argv = vec![dir.join("openclaw").to_string_lossy().into_owned()];
        assert!(run_quiet(&argv, &want));
        assert!(!run_quiet(&argv, "/elsewhere"));
        let _ = std::fs::remove_dir_all(dir);
    }
}

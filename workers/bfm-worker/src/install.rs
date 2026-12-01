use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::Value;

pub const PKG: &str = "@superaligned/aclp@0.1.0";
pub const SERVER: &str = "bfm";
pub const EVENTS: [&str; 5] = [
    "session.started",
    "session.ended",
    "input.submitted",
    "tool.finished",
    "model.finished",
];

const NEED: &str = "ACLP hooks need Node.js 22+ and either the aclp CLI (npm i -g @superaligned/aclp) or npx on PATH";

pub type Run<'a> = &'a dyn Fn(&[String]) -> Result<String, String>;

fn on_path(name: &str, env: &BTreeMap<String, String>) -> Option<String> {
    let exts: Vec<String> = if cfg!(windows) {
        env.get("PATHEXT")
            .map_or(".EXE;.CMD", String::as_str)
            .split(';')
            .map(|e| format!("{name}{}", e.to_ascii_lowercase()))
            .collect()
    } else {
        vec![name.to_owned()]
    };
    std::env::split_paths(env.get("PATH")?)
        .filter(|d| !d.as_os_str().is_empty())
        .flat_map(|d| exts.iter().map(move |n| d.join(n)))
        .find(|p: &PathBuf| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
}

pub fn base(env: &BTreeMap<String, String>) -> Result<Vec<String>, String> {
    on_path("node", env).ok_or(NEED)?;
    if let Some(bin) = on_path("aclp", env) {
        return Ok(vec![bin]);
    }
    on_path("npx", env)
        .map(|npx| vec![npx, "-y".to_owned(), PKG.to_owned()])
        .ok_or_else(|| NEED.to_owned())
}

fn cmd(base: &[String], rest: &[&str]) -> Vec<String> {
    base.iter()
        .cloned()
        .chain(rest.iter().map(|a| (*a).to_owned()))
        .collect()
}

#[must_use]
pub fn url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/aclp")
}

fn hook_argv(base: &[String], harness: &str, dry: bool) -> Vec<String> {
    cmd(
        base,
        &["install", harness, if dry { "--dry-run" } else { "--yes" }],
    )
}

fn json_block(out: &str) -> Option<Value> {
    let lines: Vec<&str> = out.lines().collect();
    let start = lines
        .iter()
        .position(|l| l.starts_with('[') || l.starts_with('{'))?;
    (start..lines.len()).rev().find_map(|end| {
        let l = lines[end].trim_end();
        (l.ends_with(']') || l.ends_with('}'))
            .then(|| serde_json::from_str::<Value>(&lines[start..=end].join("\n")).ok())
            .flatten()
    })
}

fn harnesses(row: &Value) -> Option<Vec<String>> {
    match row.get("harnesses") {
        Some(Value::String(s)) if s == "all" => None,
        other => Some(
            other
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        ),
    }
}

fn add_argv(
    base: &[String],
    listed: &str,
    harness: &str,
    url: &str,
) -> Result<Option<Vec<String>>, String> {
    let rows = json_block(listed).ok_or("aclp server list gave no JSON")?;
    let cur = rows
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r.get("name").and_then(Value::as_str) == Some(SERVER));
    let scope = cur.map_or_else(|| Some(Vec::new()), harnesses);
    let at_url = cur.and_then(|r| r.get("endpoint")).and_then(Value::as_str) == Some(url);
    let covered = scope
        .as_ref()
        .is_none_or(|v| v.iter().any(|h| h == harness));
    if at_url && covered {
        return Ok(None);
    }
    let mut a = cmd(base, &["server", "add", SERVER, "--url", url]);
    match scope {
        None => a.push("--all".to_owned()),
        Some(mut v) => {
            if !v.iter().any(|h| h == harness) {
                v.push(harness.to_owned());
            }
            a.extend(["--harness".to_owned(), v.join(",")]);
        }
    }
    a.extend(["--events".to_owned(), EVENTS.join(",")]);
    Ok(Some(a))
}

fn shown(argv: &[String]) -> String {
    argv.join(" ")
}

pub fn install(
    run: Run,
    base: &[String],
    harness: &str,
    port: u16,
    dry: bool,
) -> Result<Vec<String>, String> {
    let url = url(port);
    if dry {
        let mut out = vec![format!("run: {}", shown(&hook_argv(base, harness, false)))];
        if let Ok(plan) = run(&hook_argv(base, harness, true)) {
            out.extend(
                plan.lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| format!("  {}", l.trim_end())),
            );
        }
        out.push(format!(
            "run: {}",
            shown(&cmd(
                base,
                &[
                    "server",
                    "add",
                    SERVER,
                    "--url",
                    &url,
                    "--harness",
                    harness,
                    "--events",
                    &EVENTS.join(",")
                ]
            ))
        ));
        return Ok(out);
    }
    run(&hook_argv(base, harness, false))?;
    let mut out = vec![format!("aclp hook installed for {harness}")];
    let listed = run(&cmd(base, &["server", "list", "--json"]))
        .map_err(|e| format!("aclp server list failed: {e}"))?;
    match add_argv(base, &listed, harness, &url)? {
        None => out.push(format!(
            "bfm-worker is already registered for {harness} at {url}"
        )),
        Some(add) => {
            run(&add).map_err(|e| {
                format!(
                    "aclp server add failed: {e}\nregister it with: {}",
                    shown(&add)
                )
            })?;
            out.push(format!("registered bfm-worker for {harness} at {url}"));
        }
    }
    Ok(out)
}

pub fn run_command(argv: &[String]) -> Result<String, String> {
    let Some((cmd, args)) = argv.split_first() else {
        return Err("empty command".to_owned());
    };
    let res = std::process::Command::new(cmd)
        .args(args)
        .stdin(std::process::Stdio::null())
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

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn install_adds_the_worker_endpoint_for_the_harness() {
        let base = vec!["aclp".to_owned()];
        let calls = Mutex::new(Vec::<String>::new());
        let run = |a: &[String]| -> Result<String, String> {
            if let Ok(mut c) = calls.lock() {
                c.push(a.join(" "));
            }
            Ok(if a.iter().any(|x| x == "list") {
                "┌ aclp\n[]\n└ done".to_owned()
            } else {
                String::new()
            })
        };
        let out = install(&run, &base, "codex", 8788, false).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            out[1],
            "registered bfm-worker for codex at http://127.0.0.1:8788/aclp"
        );
        let calls = calls.lock().map(|c| c.clone()).unwrap_or_default();
        assert_eq!(calls[0], "aclp install codex --yes");
        assert_eq!(
            calls[2],
            "aclp server add bfm --url http://127.0.0.1:8788/aclp --harness codex --events session.started,session.ended,input.submitted,tool.finished,model.finished"
        );
        assert!(!EVENTS.contains(&"workspace.changed"));
    }

    #[test]
    fn an_existing_registration_is_extended_or_left_alone() {
        let base = vec!["aclp".to_owned()];
        let listed = r#"[{"name":"bfm","endpoint":"http://127.0.0.1:8788/aclp","harnesses":["claude-code"],"events":[]}]"#;
        let add = add_argv(&base, listed, "codex", "http://127.0.0.1:8788/aclp")
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(add.is_some_and(|a| a.join(" ").contains("--harness claude-code,codex")));
        assert_eq!(
            add_argv(&base, listed, "claude-code", "http://127.0.0.1:8788/aclp"),
            Ok(None)
        );
        let all = r#"[{"name":"bfm","endpoint":"http://127.0.0.1:8788/aclp","harnesses":"all"}]"#;
        assert_eq!(
            add_argv(&base, all, "codex", "http://127.0.0.1:8788/aclp"),
            Ok(None)
        );
        let moved = add_argv(&base, all, "codex", "http://127.0.0.1:9000/aclp")
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(moved.is_some_and(|a| a.contains(&"--all".to_owned())));
        let run = |_: &[String]| -> Result<String, String> { Ok(String::new()) };
        let dry = install(&run, &base, "codex", 8788, true).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(dry[0], "run: aclp install codex --yes");
    }
}

use bfm_core::compat::Env;
use serde_json::Value;

use super::install::Run;

pub const PKG: &str = "@superaligned/aclp@0.1.0";
pub const EVENTS: [&str; 4] = [
    "session.started",
    "session.ended",
    "input.submitted",
    "tool.finished",
];
pub const SERVER: &str = "bfm";
pub const OLD_SERVER: &str = "memory";

pub fn is_ours(name: &str) -> bool {
    name == SERVER || name == OLD_SERVER
}

pub fn ours(rows: &[Row]) -> Option<&Row> {
    rows.iter()
        .find(|r| r.name == SERVER)
        .or_else(|| rows.iter().find(|r| r.name == OLD_SERVER))
}

const NEED: &str = "ACLP hooks need Node.js 22+ and either the aclp CLI (npm i -g @superaligned/aclp) or npx on PATH";

pub fn on_path(name: &str, env: &Env) -> Option<String> {
    let names = crate::platform::exe_names(name, env.get("PATHEXT").map(String::as_str));
    std::env::split_paths(env.get("PATH")?)
        .filter(|d| !d.as_os_str().is_empty())
        .flat_map(|d| names.iter().map(move |n| d.join(n)))
        .find(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
}

pub fn base(env: &Env) -> Result<Vec<String>, String> {
    on_path("node", env).ok_or_else(|| NEED.to_owned())?;
    if let Some(bin) = on_path("aclp", env) {
        return Ok(vec![bin]);
    }
    match on_path("npx", env) {
        Some(npx) => Ok(vec![npx, "-y".to_owned(), PKG.to_owned()]),
        None => Err(NEED.to_owned()),
    }
}

fn cmd(base: &[String], rest: &[&str]) -> Vec<String> {
    base.iter()
        .cloned()
        .chain(rest.iter().map(|a| (*a).to_owned()))
        .collect()
}

pub fn install_argv(base: &[String], harness: &str, dry: bool) -> Vec<String> {
    let mut a = cmd(base, &["install", harness]);
    a.push(if dry { "--dry-run" } else { "--yes" }.to_owned());
    a
}

pub fn list_argv(base: &[String]) -> Vec<String> {
    cmd(base, &["server", "list", "--json"])
}

pub fn status_argv(base: &[String]) -> Vec<String> {
    cmd(base, &["status", "--json"])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    All,
    Some(Vec<String>),
}

impl Scope {
    pub fn covers(&self, harness: &str) -> bool {
        match self {
            Scope::All => true,
            Scope::Some(v) => v.iter().any(|h| h == harness),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub name: String,
    pub endpoint: String,
    pub harnesses: Scope,
    pub events: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hook {
    pub harness: String,
    pub installed: bool,
}

pub fn json_block(out: &str) -> Option<Value> {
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

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

pub fn servers(out: &str) -> Option<Vec<Row>> {
    let doc = json_block(out)?;
    Some(
        doc.as_array()?
            .iter()
            .filter_map(|r| {
                Some(Row {
                    name: r.get("name")?.as_str()?.to_owned(),
                    endpoint: r.get("endpoint")?.as_str()?.to_owned(),
                    harnesses: match r.get("harnesses") {
                        Some(Value::String(s)) if s == "all" => Scope::All,
                        other => Scope::Some(strings(other)),
                    },
                    events: strings(r.get("events")),
                })
            })
            .collect(),
    )
}

pub fn hooks(out: &str) -> Option<Vec<Hook>> {
    let doc = json_block(out)?;
    Some(
        doc.as_array()?
            .iter()
            .filter_map(|r| {
                Some(Hook {
                    harness: r.get("harness")?.as_str()?.to_owned(),
                    installed: r.get("installed").and_then(Value::as_bool)?,
                })
            })
            .collect(),
    )
}

pub struct Aclp {
    pub hooks: Result<Vec<Hook>, String>,
    pub servers: Result<Vec<Row>, String>,
}

pub fn probe(
    base: &Result<Vec<String>, String>,
    run: &dyn Fn(&[String]) -> Result<String, String>,
) -> Aclp {
    let Ok(base) = base else {
        let e = base.clone().err().unwrap_or_default();
        return Aclp {
            hooks: Err(e.clone()),
            servers: Err(e),
        };
    };
    Aclp {
        hooks: run(&status_argv(base))
            .and_then(|o| hooks(&o).ok_or_else(|| "aclp status gave no JSON".to_owned())),
        servers: run(&list_argv(base))
            .and_then(|o| servers(&o).ok_or_else(|| "aclp server list gave no JSON".to_owned())),
    }
}

pub fn remove_argv(base: &[String]) -> Vec<String> {
    cmd(base, &["server", "remove", OLD_SERVER])
}

pub fn rename_argv(base: &[String], row: &Row) -> Vec<String> {
    let mut a = cmd(base, &["server", "add", SERVER, "--url", &row.endpoint]);
    match &row.harnesses {
        Scope::All => a.push("--all".to_owned()),
        Scope::Some(v) => a.extend(["--harness".to_owned(), v.join(",")]),
    }
    if !row.events.is_empty() {
        a.extend(["--events".to_owned(), row.events.join(",")]);
    }
    a
}

pub fn add_argv(
    base: &[String],
    cur: Option<&Row>,
    harness: &str,
    url: &str,
) -> Option<Vec<String>> {
    let scope = match cur.map(|r| &r.harnesses) {
        Some(Scope::All) => Scope::All,
        Some(Scope::Some(v)) if v.iter().any(|h| h == harness) => Scope::Some(v.clone()),
        Some(Scope::Some(v)) => {
            Scope::Some(v.iter().cloned().chain([harness.to_owned()]).collect())
        }
        None => Scope::Some(vec![harness.to_owned()]),
    };
    if cur.is_some_and(|r| r.name == SERVER && r.endpoint == url && r.harnesses.covers(harness)) {
        return None;
    }
    let events = match cur {
        Some(r) => r.events.join(","),
        None => EVENTS.join(","),
    };
    let mut a = cmd(base, &["server", "add", SERVER, "--url", url]);
    match scope {
        Scope::All => a.push("--all".to_owned()),
        Scope::Some(v) => a.extend(["--harness".to_owned(), v.join(",")]),
    }
    a.extend(["--events".to_owned(), events]);
    Some(a)
}

pub fn shown(argv: &[String]) -> String {
    argv.iter()
        .map(|a| super::plan::shell_quote(a, false))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn dry_lines(base: &[String], harness: &str, url: Option<&str>, run: Run) -> Vec<String> {
    let mut out = vec![format!(
        "  run: {}",
        shown(&install_argv(base, harness, false))
    )];
    if let Ok(plan) = run(&install_argv(base, harness, true)) {
        out.extend(
            plan.lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| format!("    {}", l.trim_end())),
        );
    }
    match url {
        Some(url) => out.push(format!(
            "  run: {}",
            shown(&cmd(
                base,
                &[
                    "server",
                    "add",
                    SERVER,
                    "--url",
                    url,
                    "--harness",
                    harness,
                    "--events",
                    &EVENTS.join(",")
                ]
            ))
        )),
        None => out.push(no_endpoint(harness)),
    }
    out
}

fn no_endpoint(harness: &str) -> String {
    format!(
        "  not registered for {harness}: BFM has no loopback ACLP endpoint here; run `aclp server add bfm --url <aclp endpoint> --harness {harness}` against the server's ACLP URL"
    )
}

pub fn connect(
    run: Run,
    base: &[String],
    harness: &str,
    url: Option<&str>,
) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    run(&install_argv(base, harness, false)).map_err(|e| {
        format!(
            "{e}\nthe earlier BFM hooks for {harness} are already removed; finish with: {}",
            shown(&install_argv(base, harness, false))
        )
    })?;
    out.push(format!("aclp hook installed for {harness}"));
    let Some(url) = url else {
        out.push(no_endpoint(harness).trim().to_owned());
        return Ok(out);
    };
    let listed = run(&list_argv(base)).map_err(|e| format!("aclp server list failed: {e}"))?;
    let rows = servers(&listed).ok_or("aclp server list gave no JSON")?;
    let cur = ours(&rows);
    let legacy = rows.iter().any(|r| r.name == OLD_SERVER);
    match add_argv(base, cur, harness, url) {
        None => out.push(format!(
            "BFM is already registered with aclp for {harness} at {url}"
        )),
        Some(add) => {
            run(&add).map_err(|e| {
                format!(
                    "aclp server add failed: {e}\nregister it with: {}",
                    shown(&add)
                )
            })?;
            out.push(format!("registered BFM with aclp for {harness} at {url}"));
        }
    }
    if legacy {
        match run(&remove_argv(base)) {
            Ok(_) => out.push(format!("removed the earlier {OLD_SERVER} registration")),
            Err(e) => out.push(format!(
                "the earlier {OLD_SERVER} registration is still there ({e}); remove it with: {}",
                shown(&remove_argv(base))
            )),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    const LIST: &str = "┌  aclp\n[\n  {\n    \"name\": \"bfm\",\n    \"endpoint\": \"http://127.0.0.1:8788/aclp\",\n    \"harnesses\": [\n      \"codex\"\n    ],\n    \"events\": [\n      \"session.started\"\n    ],\n    \"requests\": [],\n    \"auth\": {\n      \"type\": \"none\"\n    }\n  }\n]\n└  Done\n";
    const URL: &str = "http://127.0.0.1:8788/aclp";

    fn b() -> Vec<String> {
        vec!["aclp".to_owned()]
    }

    #[test]
    fn json_is_cut_out_of_the_cli_banners() {
        let rows = servers(LIST).unwrap_or_default();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].harnesses, Scope::Some(vec!["codex".to_owned()]));
        assert_eq!(servers("┌  aclp\n[]\n└  Done\n"), Some(Vec::new()));
        assert_eq!(servers("not json"), None);
        let st =
            "[\n {\"harness\":\"codex\",\"installed\":true,\"partial\":false,\"servers\":[]}\n]";
        assert_eq!(
            hooks(st),
            Some(vec![Hook {
                harness: "codex".to_owned(),
                installed: true
            }])
        );
    }

    #[test]
    fn a_first_registration_shares_the_four_events_with_that_harness() {
        let a = add_argv(&b(), None, "claude-code", URL).unwrap_or_default();
        assert_eq!(
            a.join(" "),
            "aclp server add bfm --url http://127.0.0.1:8788/aclp --harness claude-code --events session.started,session.ended,input.submitted,tool.finished"
        );
    }

    #[test]
    fn re_adding_merges_harnesses_and_keeps_the_users_event_consent() {
        let rows = servers(LIST).unwrap_or_default();
        let a = add_argv(&b(), rows.first(), "claude-code", URL).unwrap_or_default();
        assert!(
            a.join(" ")
                .ends_with("--harness codex,claude-code --events session.started"),
            "{a:?}"
        );
        assert_eq!(add_argv(&b(), rows.first(), "codex", URL), None);
        let moved = add_argv(&b(), rows.first(), "codex", "http://127.0.0.1:9000/aclp");
        assert!(moved.is_some());
    }

    #[test]
    fn tooling_prefers_aclp_then_npx_and_needs_node() {
        let dir = std::env::temp_dir().join(format!("memory-aclp-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let env = |p: &str| bfm_core::compat::env_of([("PATH", p)]);
        let path = dir.to_string_lossy().into_owned();
        assert!(base(&env(&path)).is_err());
        std::fs::write(dir.join("node"), "").unwrap_or_else(|e| panic!("{e}"));
        assert!(base(&env(&path)).is_err());
        std::fs::write(dir.join("npx"), "").unwrap_or_else(|e| panic!("{e}"));
        let npx = base(&env(&path)).unwrap_or_default();
        assert_eq!(&npx[1..], ["-y", PKG]);
        std::fs::write(dir.join("aclp"), "").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(base(&env(&path)).unwrap_or_default().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn connect_installs_then_lists_then_adds() {
        let seen = RefCell::new(Vec::new());
        let run = |argv: &[String]| -> Result<String, String> {
            seen.borrow_mut().push(argv.join(" "));
            Ok(if argv.contains(&"list".to_owned()) {
                "[]".to_owned()
            } else {
                String::new()
            })
        };
        let out = connect(&run, &b(), "codex", Some(URL)).unwrap_or_default();
        let seen = seen.borrow();
        assert_eq!(seen.len(), 3, "{seen:?}");
        assert_eq!(seen[0], "aclp install codex --yes");
        assert_eq!(seen[1], "aclp server list --json");
        assert!(
            seen[2].starts_with(
                "aclp server add bfm --url http://127.0.0.1:8788/aclp --harness codex"
            )
        );
        assert!(
            out.iter()
                .any(|l| l.contains("registered BFM with aclp for codex"))
        );
    }

    #[test]
    fn an_earlier_memory_registration_is_re_registered_as_bfm_and_removed() {
        let legacy = LIST.replace("\"bfm\"", "\"memory\"");
        let seen = RefCell::new(Vec::new());
        let run = |argv: &[String]| -> Result<String, String> {
            seen.borrow_mut().push(argv.join(" "));
            Ok(if argv.contains(&"list".to_owned()) {
                legacy.clone()
            } else {
                String::new()
            })
        };
        let out = connect(&run, &b(), "codex", Some(URL)).unwrap_or_default();
        let seen = seen.borrow();
        assert_eq!(seen.len(), 4, "{seen:?}");
        assert_eq!(
            seen[2],
            "aclp server add bfm --url http://127.0.0.1:8788/aclp --harness codex --events session.started"
        );
        assert_eq!(seen[3], "aclp server remove memory");
        assert!(out.iter().any(|l| l.contains("removed the earlier memory")));
        let rows = servers(&legacy).unwrap_or_default();
        assert_eq!(ours(&rows).map(|r| r.name.as_str()), Some("memory"));
    }

    #[test]
    fn a_remote_server_installs_the_hook_but_skips_registration() {
        let seen = RefCell::new(Vec::new());
        let run = |argv: &[String]| -> Result<String, String> {
            seen.borrow_mut().push(argv.join(" "));
            Ok(String::new())
        };
        let out = connect(&run, &b(), "codex", None).unwrap_or_default();
        assert_eq!(seen.borrow().len(), 1);
        assert!(
            out.iter().any(|l| l.contains("no loopback ACLP endpoint")),
            "{out:?}"
        );
    }

    #[test]
    fn a_failed_install_names_the_command_to_finish_with() {
        let run = |_: &[String]| -> Result<String, String> { Err("boom".to_owned()) };
        let e = connect(&run, &b(), "codex", Some(URL))
            .err()
            .unwrap_or_default();
        assert!(
            e.contains("boom") && e.contains("aclp install codex --yes"),
            "{e}"
        );
    }
}

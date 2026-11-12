use std::os::unix::fs::PermissionsExt;

use bfm_core::compat::Env;
use bfm_core::js_json::JsonValue;

use crate::harness::aclp_cli::{self, OLD_SERVER, SERVER};
use crate::harness::install::{Run, is_current_mcp_client, read_json_object, write_atomic};
use crate::harness::plan::{MCP_NAME, OLD_MCP_NAME, path_join};

use super::Mode;
use super::agent::exe_for;

pub fn claude_json(home: &str) -> String {
    path_join(&[home, ".claude.json"])
}

type Obj = Vec<(String, JsonValue)>;

fn field<'a>(o: &'a [(String, JsonValue)], k: &str) -> Option<&'a JsonValue> {
    o.iter().find(|(key, _)| key == k).map(|(_, v)| v)
}

fn swap(servers: &[(String, JsonValue)], cur_exe: &str) -> Option<(Obj, String)> {
    let old = field(servers, OLD_MCP_NAME).filter(|v| is_current_mcp_client(v))?;
    let cmd = old.get("command").and_then(JsonValue::as_str)?;
    let bin = exe_for(cmd, cur_exe, &|p| std::path::Path::new(p).is_file());
    let has_new = field(servers, MCP_NAME).is_some();
    let mut out = Obj::new();
    for (k, v) in servers {
        if k != OLD_MCP_NAME {
            out.push((k.clone(), v.clone()));
        } else if !has_new {
            let fields = v.as_object().unwrap_or_default();
            let moved = fields
                .iter()
                .map(|(fk, fv)| match fk.as_str() {
                    "command" => (fk.clone(), JsonValue::String(bin.clone())),
                    _ => (fk.clone(), fv.clone()),
                })
                .collect();
            out.push((MCP_NAME.to_owned(), JsonValue::Object(moved)));
        }
    }
    Some((out, bin))
}

fn with_servers(scope: &[(String, JsonValue)], cur_exe: &str) -> Option<(Obj, String)> {
    let servers = field(scope, "mcpServers")?.as_object()?;
    let (next, bin) = swap(servers, cur_exe)?;
    let mut out = scope.to_vec();
    for (k, v) in &mut out {
        if k == "mcpServers" {
            *v = JsonValue::Object(next.clone());
        }
    }
    Some((out, bin))
}

fn migrate(root: &[(String, JsonValue)], cur_exe: &str) -> (Obj, Vec<String>) {
    let mut out = root.to_vec();
    let mut bins = Vec::new();
    if let Some((next, bin)) = with_servers(root, cur_exe) {
        out = next;
        bins.push(bin);
    }
    let Some(projects) = field(root, "projects").and_then(JsonValue::as_object) else {
        return (out, bins);
    };
    let mut next_projects = Obj::new();
    for (name, scope) in projects {
        let moved = scope
            .as_object()
            .and_then(|o| with_servers(o, cur_exe))
            .map(|(o, bin)| {
                bins.push(bin);
                JsonValue::Object(o)
            });
        next_projects.push((name.clone(), moved.unwrap_or_else(|| scope.clone())));
    }
    for (k, v) in &mut out {
        if k == "projects" {
            *v = JsonValue::Object(next_projects.clone());
        }
    }
    (out, bins)
}

pub fn mcp(home: &str, cur_exe: &str, mode: Mode) -> Result<Vec<String>, String> {
    let path = claude_json(home);
    let (root, _) = read_json_object(&path).map_err(|e| e.0)?;
    let root = root.unwrap_or_default();
    let (next, bins) = migrate(&root, cur_exe);
    if bins.is_empty() {
        return Ok(vec![format!(
            "claude-code mcp: no {OLD_MCP_NAME} server in {path}, nothing to do"
        )]);
    }
    let line = format!(
        "claude-code mcp: replace {} {OLD_MCP_NAME} server entr{} in {path} with {MCP_NAME} running {} mcp-bridge, keeping their other fields",
        bins.len(),
        if bins.len() == 1 { "y" } else { "ies" },
        bins[0]
    );
    if mode == Mode::Plan {
        return Ok(vec![
            line,
            format!(
                "claude-code mcp: undo by renaming {MCP_NAME} back to {OLD_MCP_NAME} in {path}"
            ),
        ]);
    }
    let mode = std::fs::metadata(&path).map_or(0o600, |m| m.permissions().mode() & 0o777);
    let body = format!("{}\n", JsonValue::Object(next).to_json_pretty_string());
    write_atomic(&path, &body, mode).map_err(|e| e.0)?;
    Ok(vec![
        line,
        "claude-code mcp: quit Claude Code before running this; it rewrites ~/.claude.json while open"
            .to_owned(),
    ])
}

pub fn aclp(env: &Env, mode: Mode, run: Run) -> Result<Vec<String>, String> {
    let base = match aclp_cli::base(env) {
        Ok(b) => b,
        Err(e) => {
            return Ok(vec![format!(
                "aclp: skipped ({e}); run `bfm install <harness>` once aclp is available"
            )]);
        }
    };
    let listed = run(&aclp_cli::list_argv(&base)).map_err(|e| format!("aclp server list: {e}"))?;
    let rows = aclp_cli::servers(&listed).ok_or("aclp server list gave no JSON")?;
    let Some(legacy) = rows.iter().find(|r| r.name == OLD_SERVER) else {
        return Ok(vec![format!("aclp: no {OLD_SERVER} server, nothing to do")]);
    };
    let have_new = rows.iter().any(|r| r.name == SERVER);
    let mut steps = Vec::new();
    if !have_new {
        steps.push(aclp_cli::rename_argv(&base, legacy));
    }
    steps.push(aclp_cli::remove_argv(&base));
    let mut out = Vec::new();
    for s in &steps {
        if mode == Mode::Plan {
            out.push(format!("aclp: run: {}", aclp_cli::shown(s)));
            continue;
        }
        run(s).map_err(|e| {
            format!(
                "aclp: {e}\nfinish by hand: {}",
                steps
                    .iter()
                    .map(|s| aclp_cli::shown(s))
                    .collect::<Vec<_>>()
                    .join(" && ")
            )
        })?;
        out.push(format!("aclp: ran {}", aclp_cli::shown(s)));
    }
    out.push("aclp hooks: unchanged, they do not name the server".to_owned());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    fn home() -> String {
        let p = std::env::temp_dir().join(format!("bfm-up-tools-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(p.join("bin")).unwrap_or_else(|e| panic!("{e}"));
        for t in ["node", "aclp"] {
            std::fs::write(p.join("bin").join(t), "").unwrap_or_else(|e| panic!("{e}"));
        }
        p.to_string_lossy().into_owned()
    }

    fn env(h: &str) -> Env {
        bfm_core::compat::env_of([("PATH", format!("{h}/bin").as_str())])
    }

    const LEGACY: &str = r#"[{"name":"memory","endpoint":"http://127.0.0.1:8788/aclp","harnesses":["claude-code","codex"],"events":["session.started","tool.finished"],"requests":[],"auth":{"type":"none"}}]"#;

    #[test]
    fn the_aclp_server_is_re_registered_as_bfm_then_the_old_name_removed() {
        let h = home();
        let seen = RefCell::new(Vec::new());
        let list = RefCell::new(LEGACY.to_owned());
        let run = |a: &[String]| -> Result<String, String> {
            let line = a.join(" ").replace(&format!("{h}/bin/"), "");
            seen.borrow_mut().push(line.clone());
            if line.ends_with("server list --json") {
                return Ok(list.borrow().clone());
            }
            if line.contains("server add bfm") {
                *list.borrow_mut() = LEGACY.replace("memory", "bfm");
            }
            if line.contains("server remove memory") {
                let only_new = LEGACY.replace("memory", "bfm");
                *list.borrow_mut() = only_new;
            }
            Ok(String::new())
        };
        let dry = aclp(&env(&h), Mode::Plan, &run).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(seen.borrow().len(), 1, "a dry run only lists");
        assert!(dry.iter().any(|l| l.contains("server add bfm")));
        let out = aclp(&env(&h), Mode::Apply, &run).unwrap_or_else(|e| panic!("{e}"));
        let seen_now = seen.borrow().clone();
        assert_eq!(
            seen_now[1..],
            [
                "aclp server list --json".to_owned(),
                "aclp server add bfm --url http://127.0.0.1:8788/aclp --harness claude-code,codex --events session.started,tool.finished".to_owned(),
                "aclp server remove memory".to_owned(),
            ]
        );
        assert!(out.iter().any(|l| l.contains("hooks: unchanged")));
        let again = aclp(&env(&h), Mode::Apply, &run).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            again,
            vec!["aclp: no memory server, nothing to do".to_owned()]
        );
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn an_existing_bfm_server_only_loses_the_old_row() {
        let h = home();
        let both = LEGACY.replace(
            "}]",
            "},{\"name\":\"bfm\",\"endpoint\":\"x\",\"harnesses\":\"all\",\"events\":[]}]",
        );
        let seen = RefCell::new(Vec::new());
        let run = |a: &[String]| -> Result<String, String> {
            seen.borrow_mut().push(a.join(" "));
            Ok(if a.iter().any(|x| x == "list") {
                both.clone()
            } else {
                String::new()
            })
        };
        aclp(&env(&h), Mode::Apply, &run).unwrap_or_else(|e| panic!("{e}"));
        let seen = seen.borrow();
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert!(seen[1].ends_with("server remove memory"));
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn without_node_aclp_is_skipped_with_a_hint() {
        let out = aclp(&Env::new(), Mode::Apply, &|_| Ok(String::new())).unwrap_or_default();
        assert!(out[0].contains("aclp: skipped") && out[0].contains("bfm install"));
    }

    #[test]
    fn the_claude_code_mcp_server_is_renamed_once_and_foreign_servers_stay() {
        let h = home();
        let path = claude_json(&h);
        std::fs::write(
            &path,
            r#"{"projects":{"a":1},"mcpServers":{"memory":{"type":"stdio","command":"/opt/bin/memory","args":["mcp-bridge"]},"other":{"command":"x","args":[]}}}"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let dry = mcp(&h, "/opt/bin/bfm", Mode::Plan).unwrap_or_else(|e| panic!("{e}"));
        assert!(dry[0].contains("replace 1 memory server entry"));
        assert!(
            std::fs::read_to_string(&path)
                .unwrap_or_default()
                .contains("\"memory\"")
        );
        mcp(&h, "/opt/bin/bfm", Mode::Apply).unwrap_or_else(|e| panic!("{e}"));
        let doc = JsonValue::from_json_str(&std::fs::read_to_string(&path).unwrap_or_default())
            .unwrap_or_else(|e| panic!("{e}"));
        let servers = doc
            .get("mcpServers")
            .unwrap_or_else(|| panic!("no mcpServers"));
        assert!(servers.get("memory").is_none());
        assert_eq!(
            servers
                .get("bfm")
                .and_then(|b| b.get("command"))
                .and_then(JsonValue::as_str),
            Some("/opt/bin/bfm")
        );
        assert!(servers.get("other").is_some());
        assert!(doc.get("projects").is_some());
        let again = mcp(&h, "/opt/bin/bfm", Mode::Apply).unwrap_or_else(|e| panic!("{e}"));
        assert!(again[0].contains("nothing to do"));
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn extra_fields_project_entries_and_the_file_mode_survive() {
        let h = home();
        let path = claude_json(&h);
        let entry = r#"{"type":"stdio","command":"/o/memory","args":["mcp-bridge"],"env":{"MEMORY_URL":"http://x"}}"#;
        std::fs::write(
            &path,
            format!(r#"{{"mcpServers":{{"memory":{entry}}},"projects":{{"/p":{{"mcpServers":{{"memory":{entry}}}}}}}}}"#),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
            .unwrap_or_else(|e| panic!("{e}"));
        mcp(&h, "/opt/bin/bfm", Mode::Apply).unwrap_or_else(|e| panic!("{e}"));
        let doc = JsonValue::from_json_str(&std::fs::read_to_string(&path).unwrap_or_default())
            .unwrap_or_else(|e| panic!("{e}"));
        let top = doc.get("mcpServers").and_then(|s| s.get("bfm"));
        let proj = doc
            .get("projects")
            .and_then(|p| p.get("/p"))
            .and_then(|p| p.get("mcpServers"))
            .and_then(|s| s.get("bfm"));
        for e in [top, proj] {
            let e = e.unwrap_or_else(|| panic!("no bfm entry"));
            assert_eq!(
                e.get("command").and_then(JsonValue::as_str),
                Some("/opt/bin/bfm")
            );
            assert_eq!(
                e.get("env")
                    .and_then(|v| v.get("MEMORY_URL"))
                    .and_then(JsonValue::as_str),
                Some("http://x")
            );
        }
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap_or_default()
                .contains("\"memory\"")
        );
        let m = std::fs::metadata(&path).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(m.permissions().mode() & 0o777, 0o644);
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn a_foreign_memory_mcp_entry_is_left_alone() {
        let h = home();
        std::fs::write(
            claude_json(&h),
            r#"{"mcpServers":{"memory":{"command":"/usr/bin/foreign","args":["serve"]}}}"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let out = mcp(&h, "/opt/bin/bfm", Mode::Apply).unwrap_or_default();
        assert!(out[0].contains("nothing to do"));
        let _ = std::fs::remove_dir_all(&h);
    }
}

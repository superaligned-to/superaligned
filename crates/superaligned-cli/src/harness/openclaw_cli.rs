use std::io::{IsTerminal as _, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use aclp_hooks::OpenclawPluginConfig;
use aclp_hooks::adapters::openclaw_hermes::{
    openclaw_plugin_entry, openclaw_plugin_ready, openclaw_plugin_spec,
};
use aclp_hooks::files::read_json_object;
use serde_json::{Map, Value, json};
use superaligned_engine::core::compat::env_value;

use super::install::{is_current_mcp_client, servers_at};
use super::plan::mcp_key;
use crate::commands::hook::hook_env_from_sys;
use crate::platform::{command, find_bin};
use crate::sys::Sys;

pub const PLUGIN_ID: &str = "superaligned";
const LEGACY_FILES: [&str; 3] = ["package.json", "openclaw.plugin.json", "index.js"];

#[derive(Debug, Default)]
pub struct Patch {
    val: Map<String, Value>,
    keys: Vec<String>,
}

impl Patch {
    fn set(&mut self, path: &[&str], v: Value) {
        let Some((last, head)) = path.split_last() else {
            return;
        };
        let mut cur = &mut self.val;
        for k in head {
            let next = cur
                .entry((*k).to_owned())
                .or_insert_with(|| Value::Object(Map::new()));
            let Some(m) = next.as_object_mut() else {
                return;
            };
            cur = m;
        }
        cur.insert((*last).to_owned(), v);
        self.keys.push(path.join("."));
    }
}

#[derive(Debug)]
pub enum Step {
    Run(Vec<String>),
    Patch(Patch),
}

impl Step {
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Run(args) => format!("openclaw {}", args.join(" ")),
            Self::Patch(p) => format!("openclaw config patch --stdin ({})", p.keys.join(", ")),
        }
    }
}

#[must_use]
pub fn find(sys: &Sys) -> Option<PathBuf> {
    find_bin("openclaw", &env_value(&sys.env, "PATH")?)
}

pub fn ready(cloud: bool, sys: &Sys) -> Result<(), String> {
    if find(sys).is_some() {
        return Ok(());
    }
    openclaw_plugin_ready(&hook_env_from_sys(sys), cloud)
        .map_err(|e| format!("openclaw was not found on the PATH and {e}"))
}

fn root(sys: &Sys) -> PathBuf {
    Path::new(&sys.home).join(".openclaw")
}

fn load(sys: &Sys) -> Value {
    read_json_object(&root(sys).join("openclaw.json"))
        .ok()
        .flatten()
        .map_or_else(|| json!({}), Value::Object)
}

fn has_native(doc: &Value) -> bool {
    doc.pointer("/plugins/entries/superaligned").is_some()
        || doc.pointer("/plugins/slots/memory").and_then(Value::as_str) == Some(PLUGIN_ID)
}

#[must_use]
pub fn mcp_entries(sys: &Sys) -> Vec<String> {
    load(sys)
        .as_object()
        .and_then(|o| servers_at(o, mcp_key("openclaw")))
        .into_iter()
        .flatten()
        .filter(|(k, v)| is_current_mcp_client(k, v))
        .map(|(k, _)| k.clone())
        .collect()
}

fn also_allow(doc: &Value, patch: &mut Patch, add: bool) {
    let mut lists: Vec<(Vec<&str>, &Vec<Value>)> = Vec::new();
    if let Some(list) = doc.pointer("/tools/alsoAllow").and_then(Value::as_array) {
        lists.push((vec!["tools", "alsoAllow"], list));
    }
    if let Some(agents) = doc.pointer("/agents/entries").and_then(Value::as_object) {
        for (id, a) in agents {
            if let Some(list) = a.pointer("/tools/alsoAllow").and_then(Value::as_array) {
                lists.push((vec!["agents", "entries", id, "tools", "alsoAllow"], list));
            }
        }
    }
    for (path, list) in lists {
        let has = list.iter().any(|v| v.as_str() == Some(PLUGIN_ID));
        if has == add {
            continue;
        }
        let next: Vec<Value> = if add {
            list.iter().cloned().chain([json!(PLUGIN_ID)]).collect()
        } else {
            list.iter()
                .filter(|v| v.as_str() != Some(PLUGIN_ID))
                .cloned()
                .collect()
        };
        patch.set(&path, Value::Array(next));
    }
}

#[must_use]
pub fn connect_steps(cfg: &OpenclawPluginConfig, sys: &Sys) -> Vec<Step> {
    let doc = load(sys);
    let mut steps = Vec::new();
    if cfg.cloud || !has_native(&doc) {
        let spec = openclaw_plugin_spec(cfg.cloud);
        steps.push(Step::Run(
            ["plugins", "install", spec, "--pin", "--force"]
                .map(str::to_owned)
                .to_vec(),
        ));
    }
    let mut patch = Patch::default();
    patch.set(
        &["plugins", "entries", PLUGIN_ID],
        Value::Object(openclaw_plugin_entry(cfg)),
    );
    if doc.pointer("/plugins/entries/aclp").is_some() {
        patch.set(&["plugins", "entries", "aclp"], Value::Null);
    }
    if cfg.cloud {
        for name in mcp_entries(sys) {
            patch.set(&["mcp", "servers", &name], Value::Null);
        }
    }
    also_allow(&doc, &mut patch, true);
    steps.push(Step::Patch(patch));
    steps
}

#[must_use]
pub fn disconnect_steps(sys: &Sys) -> Vec<Step> {
    let doc = load(sys);
    let mut patch = Patch::default();
    if doc.pointer("/plugins/entries/aclp").is_some() {
        patch.set(&["plugins", "entries", "aclp"], Value::Null);
    }
    also_allow(&doc, &mut patch, false);
    let mut steps = Vec::new();
    if !patch.keys.is_empty() {
        steps.push(Step::Patch(patch));
    }
    if has_native(&doc) {
        steps.push(Step::Run(
            ["plugins", "uninstall", PLUGIN_ID, "--force"]
                .map(str::to_owned)
                .to_vec(),
        ));
    }
    steps
}

#[must_use]
pub fn legacy_files(sys: &Sys) -> Vec<PathBuf> {
    let dir = root(sys).join("extensions").join("aclp");
    LEGACY_FILES
        .iter()
        .map(|n| dir.join(n))
        .filter(|p| p.exists())
        .collect()
}

pub fn remove_legacy(sys: &Sys) -> Result<Vec<PathBuf>, String> {
    let files = legacy_files(sys);
    for f in &files {
        std::fs::remove_file(f).map_err(|e| format!("remove {}: {e}", f.display()))?;
    }
    let _ = std::fs::remove_dir(root(sys).join("extensions").join("aclp"));
    Ok(files)
}

pub fn run(bin: &Path, step: &Step) -> Result<(), String> {
    let mut cmd = command(bin);
    let desc = step.describe();
    if let Step::Run(args) = step
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
    {
        let status = cmd
            .args(args)
            .status()
            .map_err(|e| format!("{desc}: {e}"))?;
        return if status.success() {
            Ok(())
        } else {
            Err(format!("{desc} failed: {status}"))
        };
    }
    let input = match step {
        Step::Run(args) => {
            cmd.args(args);
            None
        }
        Step::Patch(p) => {
            cmd.args(["config", "patch", "--stdin"]);
            Some(Value::Object(p.val.clone()).to_string())
        }
    };
    cmd.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("{desc}: {e}"))?;
    if let (Some(body), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin
            .write_all(body.as_bytes())
            .map_err(|e| format!("{desc}: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("{desc}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let msg = String::from_utf8_lossy(&out.stdout);
    let detail = if err.trim().is_empty() { msg } else { err };
    if detail.contains("requires capability consent") {
        return Err(format!(
            "OpenClaw asks you to accept what the Superaligned plugin may do; run `{desc}` in a terminal, answer there, then connect openclaw again"
        ));
    }
    Err(format!("{desc} failed: {}", detail.trim()))
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use aclp_hooks::{HarnessId, HarnessScope, find_server};

    use super::*;
    use crate::args::strs;
    use crate::commands::install::run_install;
    use crate::commands::uninstall::run_uninstall;

    struct Fx {
        sys: Sys,
        log: PathBuf,
        cfg: PathBuf,
    }

    fn fx(tag: &str, doc: &Value) -> Fx {
        let dir = std::env::temp_dir().join(format!("sa-oc-cli-{tag}-{}", uuid::Uuid::new_v4()));
        let bin = dir.join("bin");
        fs::create_dir_all(&bin).unwrap_or_else(|e| panic!("{e}"));
        let log = dir.join("openclaw.log");
        let script = format!(
            "#!/bin/sh\necho \"ARGS $*\" >> '{0}'\nif [ \"$1 $2\" = \"config patch\" ]; then cat >> '{0}'; echo >> '{0}'; fi\n",
            log.display()
        );
        fs::write(bin.join("openclaw"), script).unwrap_or_else(|e| panic!("{e}"));
        fs::set_permissions(bin.join("openclaw"), fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));
        let cfg = dir.join(".openclaw").join("openclaw.json");
        fs::create_dir_all(cfg.parent().unwrap_or(&dir)).unwrap_or_else(|e| panic!("{e}"));
        fs::write(&cfg, serde_json::to_string_pretty(doc).unwrap_or_default())
            .unwrap_or_else(|e| panic!("{e}"));
        let home = dir.to_string_lossy().into_owned();
        let mut env = superaligned_engine::core::compat::Env::new();
        env.insert("PATH".to_owned(), bin.to_string_lossy().into_owned());
        Fx {
            sys: Sys {
                home: home.clone(),
                cwd: home,
                env,
            },
            log,
            cfg,
        }
    }

    fn calls(f: &Fx) -> Vec<String> {
        fs::read_to_string(&f.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn patch_of(lines: &[String]) -> Value {
        let idx = lines
            .iter()
            .position(|l| l == "ARGS config patch --stdin")
            .unwrap_or_else(|| panic!("no patch call: {lines:?}"));
        serde_json::from_str(&lines[idx + 1]).unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn connect_without_a_terminal_leaves_the_consent_to_the_person() {
        let f = fx("consent", &json!({}));
        let script = "#!/bin/sh\necho 'Plugin \"superaligned\" requires capability consent. Re-run with --accept-capabilities' >&2\nexit 1\n";
        fs::write(Path::new(&f.sys.home).join("bin/openclaw"), script)
            .unwrap_or_else(|e| panic!("{e}"));
        let r = run_install(
            None,
            &strs(&["openclaw", "--url", "http://127.0.0.1:8787"]),
            &f.sys,
        );
        assert_eq!(r.exit_code, 1, "{:?}", r.out);
        let err = r.err.join("\n");
        assert!(
            err.contains(
                "run `openclaw plugins install npm:@superaligned/openclaw --pin --force` in a terminal"
            ),
            "{err}"
        );
        assert!(!err.contains("--accept-capabilities"), "{err}");
        let _ = fs::remove_dir_all(&f.sys.home);
    }

    #[test]
    fn connect_uses_openclaw_cli_and_leaves_config_file_alone() {
        let f = fx(
            "connect",
            &json!({
                "plugins": { "entries": { "aclp": { "enabled": true } } },
                "agents": { "entries": { "main": { "tools": { "alsoAllow": ["openclaw"] } } } }
            }),
        );
        let ext = Path::new(&f.sys.home).join(".openclaw/extensions/aclp");
        fs::create_dir_all(&ext).unwrap_or_else(|e| panic!("{e}"));
        fs::write(ext.join("index.js"), "x").unwrap_or_else(|e| panic!("{e}"));
        let before = fs::read_to_string(&f.cfg).unwrap_or_default();

        let dry = run_install(
            None,
            &strs(&["openclaw", "--url", "http://127.0.0.1:8787", "--dry-run"]),
            &f.sys,
        );
        assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
        let dry_text = dry.out.join("\n");
        assert!(
            dry_text
                .contains("run openclaw plugins install npm:@superaligned/openclaw --pin --force"),
            "{dry_text}"
        );
        assert!(calls(&f).is_empty());

        let r = run_install(
            None,
            &strs(&["openclaw", "--url", "http://127.0.0.1:8787"]),
            &f.sys,
        );
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        let lines = calls(&f);
        assert_eq!(
            lines[0],
            "ARGS plugins install npm:@superaligned/openclaw --pin --force"
        );
        let p = patch_of(&lines);
        let entry = &p["plugins"]["entries"]["superaligned"];
        assert_eq!(entry["enabled"], true);
        assert_eq!(entry["hooks"]["allowPromptModification"], true);
        assert_eq!(entry["hooks"]["allowConversationAccess"], true);
        assert_eq!(entry["config"]["aclpUrl"], "http://127.0.0.1:8788/aclp");
        assert_eq!(p["plugins"]["entries"]["aclp"], Value::Null);
        assert_eq!(
            p["agents"]["entries"]["main"]["tools"]["alsoAllow"],
            json!(["openclaw", "superaligned"])
        );
        assert_eq!(fs::read_to_string(&f.cfg).unwrap_or_default(), before);
        assert!(!ext.exists());

        let env = hook_env_from_sys(&f.sys);
        let srv = find_server(&env, "superaligned")
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("server not registered"));
        assert_eq!(srv.harnesses, HarnessScope::Only(vec![HarnessId::Openclaw]));
        let _ = fs::remove_dir_all(&f.sys.home);
    }

    #[test]
    fn connect_skips_plugin_install_when_native_plugin_is_present() {
        let f = fx(
            "native",
            &json!({ "plugins": { "entries": { "superaligned": { "enabled": true } } } }),
        );
        let r = run_install(
            None,
            &strs(&["openclaw", "--url", "http://127.0.0.1:8787"]),
            &f.sys,
        );
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        let lines = calls(&f);
        assert!(
            !lines.iter().any(|l| l.contains("plugins install")),
            "{lines:?}"
        );
        assert!(patch_of(&lines)["plugins"]["entries"].get("aclp").is_none());
        let _ = fs::remove_dir_all(&f.sys.home);
    }

    #[test]
    fn connecting_to_the_cloud_updates_the_plugin_and_removes_every_stored_token() {
        let f = fx(
            "cloud",
            &json!({
                "plugins": { "entries": { "superaligned": {
                    "enabled": true, "config": { "token": "sa_pat_old" }
                } } },
                "mcp": { "servers": {
                    "superaligned": {
                        "url": "https://platform.superaligned.to/mcp",
                        "headers": { "Authorization": "Bearer sa_pat_old" }
                    },
                    "other": { "url": "https://other.example/mcp" }
                } }
            }),
        );
        let r = run_install(
            None,
            &strs(&["openclaw", "--url", "https://platform.superaligned.to"]),
            &f.sys,
        );
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        let lines = calls(&f);
        let pkg: Value =
            serde_json::from_str(include_str!("../../../../plugins/openclaw/package.json"))
                .unwrap_or_default();
        let version = pkg["version"].as_str().unwrap_or_default();
        assert_eq!(
            lines[0],
            format!("ARGS plugins install npm:@superaligned/openclaw@{version} --pin --force")
        );
        let patch = patch_of(&lines);
        assert_eq!(patch["mcp"], json!({ "servers": { "superaligned": null } }));
        let config = &patch["plugins"]["entries"]["superaligned"]["config"];
        assert_eq!(config["url"], "https://platform.superaligned.to");
        assert_eq!(config.get("token"), Some(&Value::Null));
        let _ = fs::remove_dir_all(&f.sys.home);
    }

    #[test]
    fn a_refused_plugin_update_leaves_a_working_cloud_setup_alone() {
        let f = fx(
            "refused",
            &json!({ "plugins": { "entries": { "superaligned": {
                "enabled": true, "config": { "token": "sa_pat_old" }
            } } } }),
        );
        let bin = Path::new(&f.sys.home).join("bin/openclaw");
        let script = format!(
            "#!/bin/sh\necho \"ARGS $*\" >> '{}'\necho 'No matching version found' >&2\nexit 1\n",
            f.log.display()
        );
        fs::write(&bin, script).unwrap_or_else(|e| panic!("{e}"));
        let before = fs::read_to_string(&f.cfg).unwrap_or_default();
        let r = run_install(
            None,
            &strs(&["openclaw", "--url", "https://platform.superaligned.to"]),
            &f.sys,
        );
        assert_ne!(r.exit_code, 0);
        let shown = [r.out, r.err].concat().join("\n");
        assert!(shown.contains("No matching version found"), "{shown}");
        assert_eq!(calls(&f).len(), 1);
        assert_eq!(fs::read_to_string(&f.cfg).unwrap_or_default(), before);
        let _ = fs::remove_dir_all(&f.sys.home);
    }

    #[test]
    fn disconnect_reverts_tool_policy_and_uninstalls_plugin_through_cli() {
        let f = fx(
            "disconnect",
            &json!({
                "plugins": { "entries": { "superaligned": { "enabled": true } } },
                "tools": { "alsoAllow": ["superaligned"] },
                "agents": { "entries": {
                    "main": { "tools": { "alsoAllow": ["gateway", "superaligned"] } },
                    "milo": { "tools": { "alsoAllow": ["gateway"] } }
                } }
            }),
        );
        let before = fs::read_to_string(&f.cfg).unwrap_or_default();

        let dry = run_uninstall(&strs(&["openclaw", "--dry-run"]), &f.sys);
        assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
        assert!(
            dry.out
                .join("\n")
                .contains("via openclaw plugins uninstall superaligned --force"),
            "{:?}",
            dry.out
        );
        assert!(calls(&f).is_empty());

        let off = run_uninstall(&strs(&["openclaw"]), &f.sys);
        assert_eq!(off.exit_code, 0, "{:?}", off.err);
        let lines = calls(&f);
        let p = patch_of(&lines);
        assert_eq!(p["tools"]["alsoAllow"], json!([]));
        assert_eq!(
            p["agents"]["entries"]["main"]["tools"]["alsoAllow"],
            json!(["gateway"])
        );
        assert!(p["agents"]["entries"].get("milo").is_none(), "{p}");
        assert_eq!(
            lines.last().map(String::as_str),
            Some("ARGS plugins uninstall superaligned --force")
        );
        assert_eq!(fs::read_to_string(&f.cfg).unwrap_or_default(), before);
        let _ = fs::remove_dir_all(&f.sys.home);
    }
}

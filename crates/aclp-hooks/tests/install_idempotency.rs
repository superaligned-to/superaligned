use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use aclp_hooks::{
    ALL_HARNESSES, ChangeAction, Edit, FileEdit, HarnessId, HarnessScope, HookEnv, HookRuntime,
    MANAGED, OnError, Plan, PlanOptions, Platform, Scope, ServerAuth, ServerEntry, adapter_for,
    add_server, describe, detect, detect_all, install, list_servers, owns_command, plan,
    remove_server, servers_for_harness, status, uninstall,
};
use serde_json::{Map, Value, json};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("aclp-hooks-{prefix}-{}-{id}", std::process::id()));
        if let Err(err) = fs::create_dir_all(&dir) {
            panic!("failed creating temp dir: {err}");
        }
        Self(dir)
    }

    fn env(&self) -> HookEnv {
        let home = self.0.join("home");
        let cwd = home.join("work");
        if let Err(err) = fs::create_dir_all(&cwd) {
            panic!("failed creating cwd: {err}");
        }
        HookEnv::with_paths(home, cwd)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent()
        && let Err(err) = fs::create_dir_all(parent)
    {
        panic!("mkdir failed: {err}");
    }
    if let Err(err) = fs::write(path, content) {
        panic!("write failed: {err}");
    }
}

fn read_file(path: &Path) -> String {
    match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) => panic!("read {} failed: {err}", path.display()),
    }
}

fn seed_edit(edit: &Edit) -> Option<String> {
    let foreign = json!({ "type": "command", "command": "echo mine", "timeout": 1 });
    match edit {
        Edit::File(_) => None,
        Edit::Block(_) => Some("# my own settings\nexport KEEP=1\n".to_owned()),
        Edit::Toml(_) => Some(
            "# my own codex config\nmodel = \"o3\"\n\n[mcp_servers.other]\ncommand = \"other\"\n"
                .to_owned(),
        ),
        Edit::YamlList(_) => Some(
            "# my own hermes config\nmodel: claude-sonnet-4\nplugins:\n  enabled:\n    - other-plugin\n"
                .to_owned(),
        ),
        Edit::Json(e) => {
            let mut leaf = Map::new();
            leaf.insert("mine".to_owned(), json!({ "command": "mine" }));
            let mut nested = Value::Object(leaf);
            for seg in e.section.split('.').rev().filter(|s| !s.is_empty()) {
                let mut parent = Map::new();
                parent.insert(seg.to_owned(), nested);
                nested = Value::Object(parent);
            }
            let mut doc = match nested {
                Value::Object(map) => map,
                _ => Map::new(),
            };
            doc.insert("theme".to_owned(), json!("dark"));
            Some(format!(
                "{}\n",
                serde_json::to_string_pretty(&doc).unwrap_or_default()
            ))
        }
        Edit::Hooks(e) => {
            let first_event = e
                .entries
                .keys()
                .next()
                .cloned()
                .unwrap_or_else(|| "Event".to_owned());
            let grouped = e
                .entries
                .values()
                .next()
                .is_some_and(|list| list.iter().any(|v| v.get("hooks").is_some()));
            let mine = if grouped {
                json!({ "hooks": [foreign] })
            } else {
                json!({ "command": "echo mine" })
            };
            let mut hooks = Map::new();
            hooks.insert(first_event, Value::Array(vec![mine.clone()]));
            hooks.insert("Unrelated".to_owned(), Value::Array(vec![mine]));
            let doc = match &e.root {
                None => Value::Object(hooks),
                Some(root) => {
                    let mut top = Map::new();
                    top.insert("theme".to_owned(), json!("dark"));
                    for (k, v) in &e.extra {
                        top.insert(k.clone(), v.clone());
                    }
                    top.insert(root.clone(), Value::Object(hooks));
                    Value::Object(top)
                }
            };
            Some(format!(
                "{}\n",
                serde_json::to_string_pretty(&doc).unwrap_or_default()
            ))
        }
    }
}

#[test]
fn all_27_harnesses_install_idempotently_and_uninstall_cleanly_in_both_scopes() {
    let runtime = HookRuntime::superaligned("/usr/local/bin/superaligned");

    for harness in ALL_HARNESSES {
        for scope in [Scope::User, Scope::Project] {
            let tmp = TempDir::new("conform");
            let env = tmp.env();
            let opts = PlanOptions {
                scope,
                runtime: runtime.clone(),
            };
            let p = plan(harness, &env, &opts);
            assert!(!p.edits.is_empty(), "{harness} ({scope:?}) has edits");
            assert!(!describe(&p).is_empty(), "{harness} ({scope:?}) describe");

            let mut seeded: BTreeMap<PathBuf, String> = BTreeMap::new();
            for edit in &p.edits {
                assert!(
                    edit.path().starts_with(&env.home),
                    "{harness} path {} escaped temp home {}",
                    edit.path().display(),
                    env.home.display()
                );
                if let Some(content) = seed_edit(edit) {
                    write_file(edit.path(), &content);
                    seeded.insert(edit.path().to_path_buf(), content);
                }
            }

            let before = match status(&p) {
                Ok(s) => s,
                Err(err) => panic!("{harness} status before failed: {err}"),
            };
            assert!(!before.installed, "{harness} ({scope:?}) before install");

            let first = match install(&p) {
                Ok(c) => c,
                Err(err) => panic!("{harness} install failed: {err}"),
            };
            assert!(
                first.iter().any(|c| c.action != ChangeAction::Unchanged),
                "{harness} ({scope:?}) first install must change files"
            );

            let second = match install(&p) {
                Ok(c) => c,
                Err(err) => panic!("{harness} second install failed: {err}"),
            };
            assert!(
                second.iter().all(|c| c.action == ChangeAction::Unchanged),
                "{harness} ({scope:?}) second install must be idempotent: {second:?}"
            );

            let after_install = match status(&p) {
                Ok(s) => s,
                Err(err) => panic!("{harness} status after failed: {err}"),
            };
            assert!(after_install.installed, "{harness} ({scope:?}) installed");
            assert!(!after_install.partial);
            assert!(after_install.missing.is_empty());

            for edit in &p.edits {
                let text = read_file(edit.path());
                match edit {
                    Edit::Hooks(_) => {
                        assert!(owns_command(&text, harness.as_str()), "{harness} hooks");
                        assert!(text.contains("echo mine"), "{harness} kept user hook");
                    }
                    Edit::Block(_) => {
                        assert!(text.starts_with("# my own settings\nexport KEEP=1\n"));
                        assert!(text.contains(MANAGED));
                    }
                    Edit::Toml(_) => {
                        assert!(text.contains("# my own codex config"));
                        assert!(text.contains("[mcp_servers.other]"));
                        assert!(text.contains("[mcp_servers.aclp]"));
                    }
                    Edit::YamlList(e) => {
                        assert!(text.contains("# my own hermes config"));
                        assert!(text.contains("- other-plugin"));
                        assert!(text.contains(&format!("- {}", e.item)));
                    }
                    Edit::Json(e) => {
                        assert!(text.contains("\"mine\""));
                        assert!(text.contains(&format!("\"{}\"", e.key)));
                    }
                    Edit::File(_) => {
                        assert!(
                            text.contains(MANAGED) || owns_command(&text, harness.as_str()),
                            "{harness} file must carry managed marker or command"
                        );
                    }
                }
            }

            let removed = match uninstall(&p) {
                Ok(c) => c,
                Err(err) => panic!("{harness} uninstall failed: {err}"),
            };
            assert!(
                removed.iter().any(|c| c.action == ChangeAction::Remove),
                "{harness} ({scope:?}) uninstall must remove"
            );

            let after_remove = match status(&p) {
                Ok(s) => s,
                Err(err) => panic!("{harness} status after uninstall failed: {err}"),
            };
            assert!(!after_remove.installed, "{harness} ({scope:?}) uninstalled");
            assert!(!after_remove.partial);

            for (path, original) in &seeded {
                let current = read_file(path);
                if matches!(harness, HarnessId::ChatgptDesktop) {
                    assert!(current.contains("# my own codex config"));
                    assert!(current.contains("[mcp_servers.other]"));
                    assert!(!current.contains("[mcp_servers.aclp]"));
                } else {
                    assert_eq!(
                        current,
                        *original,
                        "{harness} ({scope:?}) restored {}",
                        path.display()
                    );
                }
            }
        }
    }
}

#[test]
fn owns_command_recognizes_ts_aclp_and_rust_superaligned_across_platforms() {
    assert!(owns_command("'/n' '/x/aclp-hook.js' codex Stop", "codex"));
    assert!(!owns_command(
        "'/n' '/x/aclp-hook.js' codex Stop",
        "claude-code"
    ));
    assert!(!owns_command("echo codex Stop", "codex"));
    assert!(owns_command(
        "'/usr/local/bin/superaligned' hook claude-code UserPromptSubmit",
        "claude-code"
    ));
    assert!(!owns_command(
        "'/usr/local/bin/superaligned' hook claude-code UserPromptSubmit",
        "codex"
    ));
    assert!(owns_command(
        "\"C:\\Program Files\\Superaligned\\superaligned.exe\" hook qwen-code UserPromptSubmit",
        "qwen-code"
    ));
}

#[test]
fn reinstalling_replaces_stale_ts_aclp_entries_and_legacy_toml_blocks() {
    let tmp = TempDir::new("upgrade");
    let env = tmp.env();
    let hooks = env.home.join(".codex").join("hooks.json");
    write_file(
        &hooks,
        &json!({
            "hooks": {
                "SessionStart": [{
                    "hooks": [{
                        "type": "command",
                        "command": "'/old/node' '/old/aclp-hook.js' codex SessionStart",
                        "timeout": 5
                    }]
                }]
            }
        })
        .to_string(),
    );

    let p = plan(HarnessId::Codex, &env, &PlanOptions::default());
    if let Err(err) = install(&p) {
        panic!("codex upgrade failed: {err}");
    }
    let doc: Value = match serde_json::from_str(&read_file(&hooks)) {
        Ok(v) => v,
        Err(err) => panic!("parse hooks.json failed: {err}"),
    };
    let arr = doc["hooks"]["SessionStart"].as_array();
    assert_eq!(arr.map(Vec::len), Some(1));
    let cmd = doc["hooks"]["SessionStart"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap_or_default();
    assert!(cmd.contains("superaligned"));

    let toml_path = env.home.join(".codex").join("config.toml");
    write_file(
        &toml_path,
        "# user comment\nmodel = \"o3\"\n# >>> Managed by aclp (chatgpt-desktop)\n[mcp_servers.aclp]\ncommand = \"/old/node\"\nargs = [\"/old/aclp.js\", \"mcp\", \"chatgpt-desktop\"]\n# <<< Managed by aclp (chatgpt-desktop)\n",
    );
    let cg_plan = plan(HarnessId::ChatgptDesktop, &env, &PlanOptions::default());
    if let Err(err) = install(&cg_plan) {
        panic!("chatgpt-desktop upgrade failed: {err}");
    }
    let upgraded = read_file(&toml_path);
    assert!(upgraded.contains("# user comment"));
    assert!(upgraded.contains("superaligned"));
    assert!(!upgraded.contains("/old/node"));
}

#[test]
fn installing_replaces_legacy_node_runtime_command_with_the_stable_binary() {
    let tmp = TempDir::new("stable-migration");
    let env = tmp.env();
    let hooks = env.home.join(".codex").join("hooks.json");
    let legacy = "'/usr/bin/node' '/home/op/.config/aclp/runtime/aclp-hook.js' codex SessionStart";
    write_file(
        &hooks,
        &json!({"hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": legacy, "timeout": 5}]}]}})
            .to_string(),
    );
    assert!(aclp_hooks::has_legacy_command(legacy, "codex"));

    let stable = env.hook_binary_path().to_string_lossy().into_owned();
    let opts = PlanOptions {
        runtime: HookRuntime::stable(stable.clone(), "/usr/local/bin/superaligned"),
        ..PlanOptions::default()
    };
    let p = plan(HarnessId::Codex, &env, &opts);
    if let Err(err) = install(&p) {
        panic!("migration failed: {err}");
    }

    let doc: Value = serde_json::from_str(&read_file(&hooks)).unwrap_or(Value::Null);
    assert_eq!(
        doc["hooks"]["SessionStart"].as_array().map(Vec::len),
        Some(1)
    );
    let cmd = doc["hooks"]["SessionStart"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap_or_default();
    let expected = if env.platform == Platform::Windows {
        format!("\"{stable}\" codex SessionStart")
    } else {
        format!("'{stable}' codex SessionStart")
    };
    assert_eq!(cmd, expected);
    assert!(!aclp_hooks::has_legacy_command(cmd, "codex"));
}

#[test]
fn installing_replaces_old_desktop_app_commands_and_keeps_foreign_hooks() {
    let cases = [
        (
            HarnessId::ClaudeCode,
            ".claude/settings.json",
            &["Superaligned"][..],
            &[
                "SessionStart",
                "UserPromptSubmit",
                "PostToolUse",
                "PostToolUseFailure",
                "Stop",
                "SessionEnd",
            ][..],
        ),
        (
            HarnessId::Codex,
            ".codex/hooks.json",
            &["Superaligned", "Superaligned Dev"][..],
            &[
                "SessionStart",
                "UserPromptSubmit",
                "PostToolUse",
                "Stop",
                "SessionEnd",
            ][..],
        ),
    ];
    for (harness, file, apps, events) in cases {
        let tmp = TempDir::new("old-desktop");
        let env = tmp.env();
        let path = env.home.join(file);
        let stable = env.hook_binary_path().to_string_lossy().into_owned();
        let opts = PlanOptions {
            runtime: HookRuntime::stable(stable, "/usr/local/bin/superaligned"),
            ..PlanOptions::default()
        };
        let p = plan(harness, &env, &opts);
        if let Err(err) = install(&p) {
            panic!("{harness} first install failed: {err}");
        }

        let mut want: Value = match serde_json::from_str(&read_file(&path)) {
            Ok(v) => v,
            Err(err) => panic!("{harness} parse failed: {err}"),
        };
        want["theme"] = json!("dark");
        let mut seeded = want.clone();
        for event in events {
            let mut groups = Vec::new();
            for app in apps {
                let mut group = json!({"hooks": [{
                    "type": "command",
                    "command": format!("'/Applications/{app}.app/Contents/MacOS/superaligned-desktop' aclp-hook '/Users/t/Library/Application Support/to.superaligned/engine/harness.toml' {harness} {event}"),
                    "timeout": 5
                }]});
                if event.starts_with("PostToolUse") {
                    group["matcher"] = json!("*");
                }
                groups.push(group);
            }
            if let Some(cur) = seeded["hooks"][event].as_array() {
                groups.extend(cur.iter().cloned());
            }
            seeded["hooks"][event] = Value::Array(groups);
        }
        let done = json!({"hooks": [{"type": "command", "command": "echo done"}]});
        let shared = json!({"type": "command", "command": "echo shared"});
        if let Some(hooks) = seeded["hooks"]["Stop"][0]["hooks"].as_array_mut() {
            hooks.push(shared.clone());
        }
        if let Some(groups) = seeded["hooks"]["Stop"].as_array_mut() {
            groups.insert(0, done.clone());
        }
        if let Some(groups) = want["hooks"]["Stop"].as_array_mut() {
            groups.splice(0..0, [done, json!({"hooks": [shared]})]);
        }
        write_file(&path, &seeded.to_string());

        if let Err(err) = install(&p) {
            panic!("{harness} migration failed: {err}");
        }
        let text = read_file(&path);
        let got: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(err) => panic!("{harness} parse after migration failed: {err}"),
        };
        assert!(!text.contains("superaligned-desktop"), "{harness}: {text}");
        assert_eq!(got, want, "{harness}");
        for edit in &p.edits {
            let Edit::Hooks(e) = edit else { continue };
            for (event, expected) in &e.entries {
                let owned: Vec<Value> = got["hooks"][event]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|v| owns_command(&v.to_string(), harness.as_str()))
                    .cloned()
                    .collect();
                assert_eq!(&owned, expected, "{harness} {event}");
                assert_eq!(owned.len(), 1, "{harness} {event}");
            }
        }

        let again = match install(&p) {
            Ok(c) => c,
            Err(err) => panic!("{harness} re-install failed: {err}"),
        };
        assert!(
            again.iter().all(|c| c.action == ChangeAction::Unchanged),
            "{harness}: {again:?}"
        );
    }
}

#[test]
fn executable_script_and_plugin_files_guard_unmanaged_user_files() {
    let tmp = TempDir::new("scripts");
    let env = tmp.env();

    let script_path = env.home.join("hooks").join("run.sh");
    let script_plan = Plan {
        harness: HarnessId::ClaudeCode,
        scope: Scope::User,
        edits: vec![Edit::File(FileEdit {
            path: script_path.clone(),
            content: format!("#!/bin/sh\n# {MANAGED}\nexec superaligned hook claude-code Stop\n"),
            executable: true,
        })],
        notes: Vec::new(),
    };

    let first = match install(&script_plan) {
        Ok(c) => c,
        Err(err) => panic!("script install failed: {err}"),
    };
    assert_eq!(first[0].action, ChangeAction::Write);
    assert!(aclp_hooks::files::is_executable(&script_path));

    let second = match install(&script_plan) {
        Ok(c) => c,
        Err(err) => panic!("script re-install failed: {err}"),
    };
    assert_eq!(second[0].action, ChangeAction::Unchanged);

    if let Err(err) = uninstall(&script_plan) {
        panic!("script uninstall failed: {err}");
    }
    assert!(!script_path.exists());

    let opencode_plan = plan(
        HarnessId::Opencode,
        &env,
        &PlanOptions {
            scope: Scope::User,
            runtime: HookRuntime::default(),
        },
    );
    let plugin_path = opencode_plan.edits[0].path().to_path_buf();
    write_file(&plugin_path, "export default {};\n");
    assert!(install(&opencode_plan).is_err());
    let removed = match uninstall(&opencode_plan) {
        Ok(c) => c,
        Err(err) => panic!("uninstall unmanaged failed: {err}"),
    };
    assert_eq!(removed[0].action, ChangeAction::Unchanged);
    assert_eq!(read_file(&plugin_path), "export default {};\n");

    let hermes_plan = plan(HarnessId::Hermes, &env, &PlanOptions::default());
    assert_eq!(hermes_plan.edits.len(), 3);
    if let Err(err) = install(&hermes_plan) {
        panic!("hermes install failed: {err}");
    }
    let yaml = read_file(hermes_plan.edits[0].path());
    let py = read_file(hermes_plan.edits[1].path());
    let cfg = read_file(hermes_plan.edits[2].path());
    assert!(yaml.contains("provides_hooks:"));
    assert!(yaml.contains("- pre_llm_call"));
    assert!(py.contains("def register(ctx):"));
    assert!(py.contains("HOOK_ARGV"));
    assert!(cfg.contains("plugins:"));
    assert!(cfg.contains("- aclp"));
}

#[test]
fn droid_uses_stable_settings_path_and_detect_honors_env_and_windows_appdata() {
    let tmp = TempDir::new("detect");
    let env = tmp.env();

    let factory_dir = env.home.join(".factory");
    if let Err(err) = fs::create_dir_all(&factory_dir) {
        panic!("mkdir .factory failed: {err}");
    }
    let p_settings = plan(HarnessId::Droid, &env, &PlanOptions::default());
    assert_eq!(
        p_settings.edits[0].path(),
        factory_dir.join("settings.json")
    );
    if let Err(err) = install(&p_settings) {
        panic!("droid install failed: {err}");
    }

    write_file(&factory_dir.join("hooks.json"), "{}\n");
    let p_after = plan(HarnessId::Droid, &env, &PlanOptions::default());
    assert_eq!(p_after.edits[0].path(), factory_dir.join("settings.json"));
    assert!(matches!(
        &p_after.edits[0],
        Edit::Hooks(h) if h.root.as_deref() == Some("hooks")
    ));
    let st = match status(&p_after) {
        Ok(s) => s,
        Err(err) => panic!("droid status failed: {err}"),
    };
    assert!(st.installed);
    if let Err(err) = uninstall(&p_after) {
        panic!("droid uninstall failed: {err}");
    }

    let custom_codex = tmp.0.join("custom-codex");
    let custom_appdata = tmp.0.join("Roaming");
    if let Err(err) = fs::create_dir_all(&custom_codex) {
        panic!("mkdir custom_codex failed: {err}");
    }
    if let Err(err) = fs::create_dir_all(custom_appdata.join("Claude")) {
        panic!("mkdir Claude failed: {err}");
    }
    let win_env = env
        .with_platform(Platform::Windows)
        .with_var("CODEX_HOME", custom_codex.to_string_lossy().into_owned())
        .with_var("APPDATA", custom_appdata.to_string_lossy().into_owned());

    assert!(detect(HarnessId::Codex, &win_env));
    assert!(detect(HarnessId::ClaudeDesktop, &win_env));
    assert!(detect(HarnessId::Droid, &win_env));
    let detected = detect_all(&win_env);
    assert!(detected.contains(&HarnessId::Codex));
    assert!(detected.contains(&HarnessId::ClaudeDesktop));

    let cd_plan = plan(HarnessId::ClaudeDesktop, &win_env, &PlanOptions::default());
    assert_eq!(
        cd_plan.edits[0].path(),
        custom_appdata
            .join("Claude")
            .join("claude_desktop_config.json")
    );
    assert_eq!(
        adapter_for(HarnessId::Codex)
            .plan(&win_env, &PlanOptions::default())
            .edits[0]
            .path(),
        custom_codex.join("hooks.json")
    );
}

#[test]
fn registry_crud_validation_filtering_and_foreign_entry_preservation() {
    let tmp = TempDir::new("registry");
    let env = tmp.env();

    let memory = ServerEntry {
        name: "memory".to_owned(),
        endpoint: "http://127.0.0.1:8788/aclp".to_owned(),
        harnesses: HarnessScope::Only(vec![HarnessId::ClaudeCode]),
        events: vec!["input.submitted".to_owned(), "tool.finished".to_owned()],
        requests: vec!["input.submitted".to_owned()],
        auth: ServerAuth::None,
        on_error: None,
    };

    if let Err(err) = add_server(&env, memory.clone()) {
        panic!("add_server failed: {err}");
    }
    let mut updated = memory.clone();
    updated.events = vec!["input.submitted".to_owned()];
    if let Err(err) = add_server(&env, updated) {
        panic!("replace server failed: {err}");
    }
    let listed = match list_servers(&env) {
        Ok(l) => l,
        Err(err) => panic!("list_servers failed: {err}"),
    };
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].events, vec!["input.submitted"]);

    let everywhere = ServerEntry {
        name: "everywhere".to_owned(),
        endpoint: "http://127.0.0.1:8789/aclp".to_owned(),
        harnesses: HarnessScope::All,
        events: vec!["input.submitted".to_owned(), "session.ended".to_owned()],
        requests: vec!["input.submitted".to_owned()],
        auth: ServerAuth::None,
        on_error: Some(OnError::Allow),
    };
    if let Err(err) = add_server(&env, everywhere) {
        panic!("add everywhere failed: {err}");
    }

    let claude_all = match servers_for_harness(&env, HarnessId::ClaudeCode) {
        Ok(s) => s,
        Err(err) => panic!("servers_for_harness failed: {err}"),
    };
    assert_eq!(claude_all.len(), 2);

    let codex_all = match servers_for_harness(&env, HarnessId::Codex) {
        Ok(s) => s,
        Err(err) => panic!("servers_for_harness failed: {err}"),
    };
    assert_eq!(codex_all.len(), 1);
    assert_eq!(codex_all[0].name, "everywhere");

    assert!(
        add_server(
            &env,
            ServerEntry {
                name: "Bad Name".to_owned(),
                ..memory.clone()
            }
        )
        .is_err()
    );
    assert!(
        add_server(
            &env,
            ServerEntry {
                endpoint: "ftp://example.com".to_owned(),
                ..memory.clone()
            }
        )
        .is_err()
    );
    assert!(
        add_server(
            &env,
            ServerEntry {
                endpoint: "https://u:p@example.com".to_owned(),
                ..memory.clone()
            }
        )
        .is_err()
    );
    assert!(
        add_server(
            &env,
            ServerEntry {
                requests: vec!["model.finished".to_owned()],
                ..memory.clone()
            }
        )
        .is_err()
    );

    let path = env.registry_path();
    let legacy = json!({ "id": "legacy-tool", "manifest": { "transport": { "type": "stdio" } } });
    let mut current: Value = match serde_json::from_str(&read_file(&path)) {
        Ok(v) => v,
        Err(err) => panic!("parse registry failed: {err}"),
    };
    if let Some(arr) = current["servers"].as_array_mut() {
        arr.insert(0, legacy.clone());
    }
    write_file(&path, &current.to_string());

    assert_eq!(remove_server(&env, "memory").ok(), Some(true));
    assert_eq!(remove_server(&env, "memory").ok(), Some(false));
    assert_eq!(remove_server(&env, "everywhere").ok(), Some(true));

    let after: Value = match serde_json::from_str(&read_file(&path)) {
        Ok(v) => v,
        Err(err) => panic!("parse after failed: {err}"),
    };
    assert_eq!(after, json!({ "version": 1, "servers": [legacy] }));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if let Ok(meta) = fs::metadata(&path) {
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        }
    }
}

#[test]
fn paths_honor_aclp_config_dir_xdg_and_windows_drive_paths() {
    let base = HookEnv::with_paths("/home/alice", "/work");
    assert_eq!(base.config_dir(), PathBuf::from("/home/alice/.config/aclp"));

    let with_xdg = base.clone().with_var("XDG_CONFIG_HOME", "/etc/xdg-custom");
    assert_eq!(with_xdg.config_dir(), PathBuf::from("/etc/xdg-custom/aclp"));

    let with_direct = with_xdg.with_var("ACLP_CONFIG_DIR", "/var/aclp-custom");
    assert_eq!(with_direct.config_dir(), PathBuf::from("/var/aclp-custom"));
    assert_eq!(
        with_direct.registry_path(),
        PathBuf::from("/var/aclp-custom/servers.json")
    );
    assert_eq!(
        with_direct.health_path(),
        PathBuf::from("/var/aclp-custom/health.json")
    );

    let win = HookEnv::with_paths(r"C:\Users\alice", r"C:\work")
        .with_platform(Platform::Windows)
        .with_var("ACLP_CONFIG_DIR", r"D:\aclp-state");
    assert_eq!(win.config_dir(), PathBuf::from(r"D:\aclp-state"));
}

#[test]
fn antigravity_named_root_preserves_sibling_hook_groups() {
    let tmp = TempDir::new("ag-root");
    let env = tmp.env();
    let hooks_path = env.home.join(".gemini").join("config").join("hooks.json");
    let lint_checker = json!({
        "PostToolUse": [{
            "matcher": "run_command",
            "hooks": [{ "type": "command", "command": "./scripts/lint.sh", "timeout": 10 }]
        }]
    });
    write_file(
        &hooks_path,
        &format!(
            "{}\n",
            serde_json::to_string_pretty(&json!({ "lint-checker": lint_checker }))
                .unwrap_or_default()
        ),
    );

    let p = plan(HarnessId::Antigravity, &env, &PlanOptions::default());
    if let Err(err) = install(&p) {
        panic!("antigravity install failed: {err}");
    }
    let after_install: Value = match serde_json::from_str(&read_file(&hooks_path)) {
        Ok(v) => v,
        Err(err) => panic!("parse failed: {err}"),
    };
    assert_eq!(after_install["lint-checker"], lint_checker);
    assert_eq!(
        after_install["aclp"]["PreInvocation"][0]["timeout"],
        json!(15)
    );
    assert!(after_install["aclp"].get("PreToolUse").is_none());
    let post_matchers: Vec<&str> = after_install["aclp"]["PostToolUse"]
        .as_array()
        .unwrap_or_else(|| panic!("PostToolUse must be an array"))
        .iter()
        .filter_map(|entry| entry["matcher"].as_str())
        .collect();
    assert!(!post_matchers.contains(&"*"));
    assert!(post_matchers.contains(&"run_command"));
    assert!(post_matchers.contains(&"edit_file"));
    assert!(post_matchers.contains(&"call_mcp_tool"));

    if let Err(err) = uninstall(&p) {
        panic!("antigravity uninstall failed: {err}");
    }
    let after_remove: Value = match serde_json::from_str(&read_file(&hooks_path)) {
        Ok(v) => v,
        Err(err) => panic!("parse after remove failed: {err}"),
    };
    assert_eq!(after_remove, json!({ "lint-checker": lint_checker }));
}

#[test]
fn antigravity_reinstall_removes_legacy_pre_tool_use_and_wildcard_post_tool_use() {
    let tmp = TempDir::new("ag-upgrade");
    let env = tmp.env();
    let hooks_path = env.home.join(".gemini").join("config").join("hooks.json");
    let p = plan(HarnessId::Antigravity, &env, &PlanOptions::default());
    let user_pre = json!({
        "matcher": "run_command",
        "hooks": [{ "type": "command", "command": "./scripts/guard.sh", "timeout": 5 }]
    });
    let user_post = json!({
        "matcher": "run_command",
        "hooks": [{ "type": "command", "command": "./scripts/lint.sh", "timeout": 10 }]
    });
    let legacy_cmd = "/home/op/.config/aclp/bin/aclp-hook antigravity";
    write_file(
        &hooks_path,
        &format!(
            "{}\n",
            serde_json::to_string_pretty(&json!({
                "lint-checker": { "PostToolUse": [user_post] },
                "aclp": {
                    "SessionStart": [{ "type": "command", "command": format!("{legacy_cmd} SessionStart"), "timeout": 5 }],
                    "PreInvocation": [{ "type": "command", "command": format!("{legacy_cmd} PreInvocation"), "timeout": 15 }],
                    "PreToolUse": [
                        { "matcher": "*", "hooks": [{ "type": "command", "command": format!("{legacy_cmd} PreToolUse"), "timeout": 5 }] },
                        user_pre
                    ],
                    "PostToolUse": [
                        { "matcher": "*", "hooks": [{ "type": "command", "command": format!("{legacy_cmd} PostToolUse"), "timeout": 5 }] }
                    ],
                    "Stop": [{ "type": "command", "command": format!("{legacy_cmd} Stop"), "timeout": 5 }]
                }
            }))
            .unwrap_or_default()
        ),
    );

    if let Err(err) = install(&p) {
        panic!("antigravity upgrade install failed: {err}");
    }
    let after: Value = match serde_json::from_str(&read_file(&hooks_path)) {
        Ok(v) => v,
        Err(err) => panic!("parse failed: {err}"),
    };
    assert_eq!(after["lint-checker"]["PostToolUse"][0], user_post);
    assert_eq!(after["aclp"]["PreToolUse"], json!([user_pre]));
    let post_matchers: Vec<&str> = after["aclp"]["PostToolUse"]
        .as_array()
        .unwrap_or_else(|| panic!("PostToolUse must be an array"))
        .iter()
        .filter_map(|entry| entry["matcher"].as_str())
        .collect();
    assert!(!post_matchers.contains(&"*"));
    assert!(post_matchers.contains(&"run_command"));

    let mut only_stale_pre = after.clone();
    only_stale_pre["aclp"]["PreToolUse"] = json!([
        { "matcher": "*", "hooks": [{ "type": "command", "command": format!("{legacy_cmd} PreToolUse"), "timeout": 5 }] }
    ]);
    write_file(
        &hooks_path,
        &format!(
            "{}\n",
            serde_json::to_string_pretty(&only_stale_pre).unwrap_or_default()
        ),
    );
    let st = status(&p).unwrap_or_else(|err| panic!("status failed: {err}"));
    assert!(!st.installed);
    let second = install(&p).unwrap_or_else(|err| panic!("reinstall failed: {err}"));
    assert!(second.iter().any(|c| c.action == ChangeAction::Merge));
    let cleaned: Value = match serde_json::from_str(&read_file(&hooks_path)) {
        Ok(v) => v,
        Err(err) => panic!("parse failed: {err}"),
    };
    assert!(cleaned["aclp"].get("PreToolUse").is_none());
}

#[cfg(unix)]
fn file_mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    match fs::metadata(path) {
        Ok(meta) => meta.permissions().mode() & 0o777,
        Err(err) => panic!("stat {} failed: {err}", path.display()),
    }
}

#[cfg(unix)]
fn set_file_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    if let Err(err) = fs::set_permissions(path, fs::Permissions::from_mode(mode)) {
        panic!("chmod {} failed: {err}", path.display());
    }
}

#[cfg(unix)]
#[test]
fn install_and_uninstall_keep_private_config_modes() {
    for harness in ALL_HARNESSES {
        let tmp = TempDir::new("mode");
        let env = tmp.env();
        let p = plan(harness, &env, &PlanOptions::default());
        let mut seeded = Vec::new();
        for edit in &p.edits {
            if let Some(content) = seed_edit(edit) {
                write_file(edit.path(), &content);
                set_file_mode(edit.path(), 0o600);
                seeded.push(edit.path().to_path_buf());
            }
        }
        if let Err(err) = install(&p) {
            panic!("{harness} install failed: {err}");
        }
        for path in &seeded {
            assert_eq!(
                file_mode(path),
                0o600,
                "{harness} install {}",
                path.display()
            );
        }
        if let Err(err) = uninstall(&p) {
            panic!("{harness} uninstall failed: {err}");
        }
        for path in seeded.iter().filter(|p| p.exists()) {
            assert_eq!(
                file_mode(path),
                0o600,
                "{harness} uninstall {}",
                path.display()
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn new_shared_configs_are_created_private() {
    let tmp = TempDir::new("newmode");
    let env = tmp.env();
    let p = plan(HarnessId::QwenCode, &env, &PlanOptions::default());
    if let Err(err) = install(&p) {
        panic!("qwen install failed: {err}");
    }
    let settings = env.home.join(".qwen").join("settings.json");
    assert_eq!(file_mode(&settings), 0o600);
}

#[cfg(unix)]
#[test]
fn install_writes_through_symlinked_config() {
    let tmp = TempDir::new("symlink");
    let env = tmp.env();
    let p = plan(HarnessId::QwenCode, &env, &PlanOptions::default());
    let settings = env.home.join(".qwen").join("settings.json");
    let real = tmp.0.join("dotfiles").join("qwen-settings.json");
    write_file(&real, "{\n  \"theme\": \"dark\"\n}\n");
    if let Some(parent) = settings.parent()
        && let Err(err) = fs::create_dir_all(parent)
    {
        panic!("mkdir failed: {err}");
    }
    if let Err(err) = std::os::unix::fs::symlink(&real, &settings) {
        panic!("symlink failed: {err}");
    }
    if let Err(err) = install(&p) {
        panic!("qwen install failed: {err}");
    }
    let is_link = fs::symlink_metadata(&settings).is_ok_and(|m| m.file_type().is_symlink());
    assert!(is_link, "settings.json must stay a symlink");
    let doc: Value = match serde_json::from_str(&read_file(&real)) {
        Ok(v) => v,
        Err(err) => panic!("parse failed: {err}"),
    };
    assert_eq!(doc["theme"], "dark");
    assert!(doc["hooks"].is_object(), "{doc}");
}

#[test]
fn jsonc_rewrite_keeps_a_backup() {
    let tmp = TempDir::new("jsonc");
    let env = tmp.env();
    let p = plan(HarnessId::QwenCode, &env, &PlanOptions::default());
    let settings = env.home.join(".qwen").join("settings.json");
    let original = "{\n  // my theme\n  \"theme\": \"dark\",\n}\n";
    write_file(&settings, original);
    let changes = match install(&p) {
        Ok(c) => c,
        Err(err) => panic!("qwen install failed: {err}"),
    };
    let bak = env.home.join(".qwen").join("settings.json.memory-bak");
    assert!(
        changes
            .iter()
            .any(|c| c.path == settings && c.backup.as_deref() == Some(bak.as_path())),
        "{changes:?}"
    );
    assert_eq!(read_file(&bak), original);
    let doc: Value = match serde_json::from_str(&read_file(&settings)) {
        Ok(v) => v,
        Err(err) => panic!("parse failed: {err}"),
    };
    assert_eq!(doc["theme"], "dark");

    let again = match install(&p) {
        Ok(c) => c,
        Err(err) => panic!("qwen reinstall failed: {err}"),
    };
    assert!(again.iter().all(|c| c.backup.is_none()), "{again:?}");
}

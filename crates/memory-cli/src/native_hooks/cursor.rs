//! Cursor runs the Claude Code hooks it imports. When native Cursor memory
//! hooks are installed for the same event, the imported Claude hook stands
//! down, so one turn is never captured twice.
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use crate::harness::native::managed_command_settings_file;

// Cursor's common hook schema identifies the current invocation; ambient
// editor variables inherited by a nested Claude process do not.
// https://cursor.com/docs/hooks#common-schema
#[derive(Deserialize)]
struct Invocation {
    cursor_version: Option<String>,
    conversation_id: Option<String>,
    generation_id: Option<String>,
    workspace_roots: Option<Vec<Value>>,
}

fn cursor_event(claude_event: &str) -> Option<&'static str> {
    match claude_event {
        "UserPromptSubmit" => Some("beforeSubmitPrompt"),
        "PostToolUse" => Some("postToolUse"),
        "SessionEnd" => Some("sessionEnd"),
        _ => None,
    }
}

fn active(val: &Value) -> bool {
    val.get("enabled") != Some(&Value::Bool(false))
        && val.get("disabled") != Some(&Value::Bool(true))
}

fn installed(path: &Path, event: &str) -> bool {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };

    let Ok(cfg) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };

    if !active(&cfg) || cfg.get("version") != Some(&Value::from(1)) {
        return false;
    }

    let fragment = format!(" hook cursor {event} ");

    cfg["hooks"][event].as_array().is_some_and(|handlers| {
        handlers.iter().any(|handler| {
            let command = handler.get("command").and_then(Value::as_str);

            active(handler)
                && handler.get("type").is_none_or(|t| t == "command")
                && handler.get("matcher").is_none_or(|m| m == "*")
                && command.is_some_and(|c| {
                    c.contains(&fragment)
                        && matches!(managed_command_settings_file(c, "cursor"), Some(Some(_)))
                })
        })
    })
}

pub(super) fn superseded(claude_event: &str, bytes: &[u8], home: &str) -> bool {
    let Some(event) = cursor_event(claude_event) else {
        return false;
    };

    let Ok(inv) = serde_json::from_slice::<Invocation>(bytes) else {
        return false;
    };

    let present = |v: &Option<String>| v.as_deref().is_some_and(|s| !s.is_empty());

    if !present(&inv.cursor_version)
        || !present(&inv.conversation_id)
        || !present(&inv.generation_id)
    {
        return false;
    }

    let mut configs = vec![Path::new(home).join(".cursor/hooks.json")];

    for root in inv.workspace_roots.unwrap_or_default() {
        if let Some(root) = root.as_str().filter(|r| Path::new(r).is_absolute()) {
            let path = PathBuf::from(root).join(".cursor/hooks.json");

            if !configs.contains(&path) {
                configs.push(path);
            }
        }
    }

    configs.iter().any(|p| installed(p, event))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Home(PathBuf);

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn home() -> Home {
        let dir = std::env::temp_dir().join(format!("memory-cursor-{}", uuid::Uuid::new_v4()));

        std::fs::create_dir_all(dir.join(".cursor")).unwrap_or_else(|e| panic!("{e}"));
        Home(dir)
    }

    fn write_native(home: &Path, settings: bool) {
        let opts = crate::harness::plan::InstallOpts {
            harness: "cursor".to_owned(),
            bin: "/opt/memory/bin/memory".to_owned(),
            settings_file: settings.then(|| "/home/u/.memory/harness.json".to_owned()),
            home: home.to_string_lossy().into_owned(),
            ..Default::default()
        };

        let plan = crate::harness::native::plan(&opts, &Default::default())
            .unwrap_or_else(|e| panic!("{e}"));

        let target = plan
            .targets
            .iter()
            .find(|t| t.path.ends_with("hooks.json"))
            .unwrap_or_else(|| panic!("cursor plan writes hooks.json"));

        std::fs::write(&target.path, &target.contents).unwrap_or_else(|e| panic!("{e}"));
    }

    fn payload(cursor: bool) -> Vec<u8> {
        let mut val = serde_json::json!({ "session_id": "s", "prompt": "p", "hook_event_name": "UserPromptSubmit" });

        if cursor {
            val["cursor_version"] = "1.7".into();
            val["conversation_id"] = "c".into();
            val["generation_id"] = "g".into();
        }

        val.to_string().into_bytes()
    }

    #[test]
    fn imported_claude_hooks_stand_down_only_under_cursor_with_native_hooks() {
        let h = home();

        let dir = h.0.to_string_lossy().into_owned();

        assert!(
            !superseded("UserPromptSubmit", &payload(true), &dir),
            "no native hooks"
        );

        write_native(&h.0, true);

        assert!(superseded("UserPromptSubmit", &payload(true), &dir));
        assert!(superseded("SessionEnd", &payload(true), &dir));
        assert!(
            !superseded("UserPromptSubmit", &payload(false), &dir),
            "real Claude Code"
        );
        assert!(!superseded("Stop", &payload(true), &dir), "unmapped event");
    }

    #[test]
    fn native_hooks_without_pinned_settings_do_not_supersede() {
        let h = home();

        write_native(&h.0, false);

        assert!(!superseded(
            "UserPromptSubmit",
            &payload(true),
            &h.0.to_string_lossy()
        ));
    }
}

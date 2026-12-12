use aclp_hooks::HarnessId;

use crate::args::{has, last_of, parse_long};
use crate::harness::aclp::{
    DEFAULT_ACLP_SERVER_NAME, all_connectable_harnesses, apply_disconnect, is_supported_harness,
    preview_disconnect, validate_server_name,
};
use crate::harness::install::{disconnect, is_registered_in_raw};
use crate::harness::instructions;
use crate::harness::plan::{is_harness_id, mcp_config_path_in};
use crate::result::{CommandResult, fail, ok};
use crate::sys::Sys;

pub fn uninstall_usage() -> Vec<String> {
    crate::help::for_topic("disconnect")
}

fn parse_disconnect_flags(rest: &[String]) -> Result<(bool, String), String> {
    let parsed = parse_long(rest, &["--server-name"], &["--dry-run"])?;
    let dry = parsed.iter().any(|(k, _)| k == "--dry-run");
    let server_name = validate_server_name(
        last_of(&parsed, "--server-name").unwrap_or(DEFAULT_ACLP_SERVER_NAME),
    )?;
    Ok((dry, server_name))
}

fn disconnect_all(rest: &[String], sys: &Sys) -> CommandResult {
    let (dry, server_name) = match parse_disconnect_flags(rest) {
        Ok(v) => v,
        Err(e) => {
            let mut err = vec![e];
            err.extend(uninstall_usage());
            return fail(err);
        }
    };
    let mut out = Vec::new();
    for harness in all_connectable_harnesses() {
        if dry {
            if is_harness_id(harness) {
                let path = mcp_config_path_in(harness, &sys.home, &sys.env);
                let registered = std::fs::read_to_string(&path)
                    .ok()
                    .is_some_and(|raw| is_registered_in_raw(harness, &raw));
                if registered {
                    out.push(format!("would disconnect {harness} from {path}"));
                }
            }
            if let Some(hid) = HarnessId::parse(harness) {
                out.extend(preview_disconnect(hid, &server_name, sys));
            }
            out.extend(instructions::preview_uninstall(
                harness, &sys.home, &sys.env,
            ));
            continue;
        }
        if is_harness_id(harness) {
            match disconnect(harness, &sys.home, &sys.env, false) {
                Ok(Some((path, note))) => {
                    out.push(format!("disconnected {harness} from {path}"));
                    out.extend(note);
                }
                Ok(None) => {}
                Err(e) => return fail(vec![e.0]),
            }
        }
        if let Some(hid) = HarnessId::parse(harness) {
            match apply_disconnect(hid, &server_name, sys) {
                Ok(lines) => out.extend(lines),
                Err(e) => return fail(vec![e]),
            }
        }
        match instructions::apply_uninstall(harness, &sys.home, &sys.env) {
            Ok(lines) => out.extend(lines),
            Err(e) => return fail(vec![e]),
        }
    }
    if out.is_empty() {
        return ok(vec!["no connected agent harnesses found".to_owned()]);
    }
    ok(out)
}

pub fn run_uninstall(argv: &[String], sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return ok(uninstall_usage());
    }
    let Some(first) = argv.first().map(String::as_str) else {
        return CommandResult {
            exit_code: 1,
            out: uninstall_usage(),
            err: Vec::new(),
        };
    };
    if first == "--all" || (first.starts_with('-') && argv.iter().any(|a| a == "--all")) {
        let rest: Vec<String> = argv
            .iter()
            .filter(|a| a.as_str() != "--all")
            .cloned()
            .collect();
        return disconnect_all(&rest, sys);
    }
    if !is_supported_harness(first) {
        let mut e = vec![format!(
            "unknown harness: {first} (expected one of {}, or --all)",
            all_connectable_harnesses().join(", ")
        )];
        e.extend(uninstall_usage());
        return fail(e);
    }
    let (dry, server_name) = match parse_disconnect_flags(&argv[1..]) {
        Ok(v) => v,
        Err(e) => return fail(vec![e]),
    };
    if dry {
        let mut out = Vec::new();
        if is_harness_id(first) {
            let path = mcp_config_path_in(first, &sys.home, &sys.env);
            let registered = std::fs::read_to_string(&path)
                .ok()
                .is_some_and(|raw| is_registered_in_raw(first, &raw));
            if registered {
                out.push(format!("would disconnect {first} from {path}"));
            }
        }
        if let Some(hid) = HarnessId::parse(first) {
            out.extend(preview_disconnect(hid, &server_name, sys));
        }
        out.extend(instructions::preview_uninstall(first, &sys.home, &sys.env));
        if out.is_empty() {
            return ok(vec![format!("{first}: not connected")]);
        }
        return ok(out);
    }

    let mut out = Vec::new();
    if is_harness_id(first) {
        match disconnect(first, &sys.home, &sys.env, false) {
            Ok(Some((path, note))) => {
                out.push(format!("disconnected {first} from {path}"));
                out.extend(note);
            }
            Ok(None) => {}
            Err(e) => return fail(vec![e.0]),
        }
    }
    if let Some(hid) = HarnessId::parse(first) {
        match apply_disconnect(hid, &server_name, sys) {
            Ok(lines) => out.extend(lines),
            Err(e) => return fail(vec![e]),
        }
    }
    match instructions::apply_uninstall(first, &sys.home, &sys.env) {
        Ok(lines) => out.extend(lines),
        Err(e) => return fail(vec![e]),
    }
    if out.is_empty() {
        return ok(vec![format!("{first} is not registered")]);
    }
    ok(out)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use aclp_hooks::find_server;

    use super::*;
    use crate::args::strs;
    use crate::commands::hook::hook_env_from_sys;
    use crate::commands::install::run_install;

    fn temp_sys(tag: &str) -> Sys {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-uninst-{tag}-{}",
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        Sys {
            home: dir.to_string_lossy().into_owned(),
            cwd: dir.to_string_lossy().into_owned(),
            env: superaligned_engine::core::compat::Env::new(),
        }
    }

    #[test]
    fn uninstall_removes_mcp_and_aclp_hooks_and_prunes_registry() {
        let sys = temp_sys("one");
        let r = run_install(
            None,
            &strs(&["cursor", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        assert!(Path::new(&format!("{}/.cursor/mcp.json", sys.home)).exists());
        assert!(Path::new(&format!("{}/.cursor/hooks.json", sys.home)).exists());

        let dry = run_uninstall(&strs(&["cursor", "--dry-run"]), &sys);
        assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
        let dry_text = dry.out.join("\n");
        assert!(dry_text.contains("would disconnect cursor"), "{dry_text}");
        assert!(
            dry_text.contains("would remove ACLP hook for cursor"),
            "{dry_text}"
        );

        let off = run_uninstall(&strs(&["cursor"]), &sys);
        assert_eq!(off.exit_code, 0, "{:?}", off.err);
        let off_text = off.out.join("\n");
        assert!(off_text.contains("disconnected cursor"), "{off_text}");
        assert!(
            off_text.contains("removed ACLP hook for cursor"),
            "{off_text}"
        );
        let env = hook_env_from_sys(&sys);
        assert_eq!(find_server(&env, "superaligned").unwrap_or_default(), None);

        let oc_r = run_install(
            None,
            &strs(&["openclaw", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(oc_r.exit_code, 0, "{:?}", oc_r.err);
        assert!(Path::new(&format!("{}/.openclaw/extensions/aclp/index.js", sys.home)).exists());
        let oc_off = run_uninstall(&strs(&["openclaw"]), &sys);
        assert_eq!(oc_off.exit_code, 0, "{:?}", oc_off.err);
        let oc_off_text = oc_off.out.join("\n");
        assert!(
            oc_off_text.contains("removed ACLP hook for openclaw"),
            "{oc_off_text}"
        );
        assert!(!Path::new(&format!("{}/.openclaw/extensions/aclp/index.js", sys.home)).exists());
        assert_eq!(find_server(&env, "superaligned").unwrap_or_default(), None);

        let again = run_uninstall(&strs(&["openclaw"]), &sys);
        assert_eq!(again.exit_code, 0);
        assert!(again.out[0].contains("not registered"));
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn disconnect_openclaw_removes_legacy_aclp_extension_next_to_native_plugin() {
        let sys = temp_sys("oc-native");
        let r = run_install(
            None,
            &strs(&["openclaw", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        let cfg = format!("{}/.openclaw/openclaw.json", sys.home);
        let mut doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap_or_default())
                .unwrap_or_else(|e| panic!("{e}"));
        doc["plugins"]["slots"] = serde_json::json!({ "memory": "superaligned" });
        doc["plugins"]["entries"]["superaligned"] = serde_json::json!({ "enabled": true });
        std::fs::write(&cfg, doc.to_string()).unwrap_or_else(|e| panic!("{e}"));
        let ext = format!("{}/.openclaw/extensions/aclp", sys.home);
        assert!(Path::new(&ext).join("index.js").exists());

        let off = run_uninstall(&strs(&["openclaw"]), &sys);
        assert_eq!(off.exit_code, 0, "{:?}", off.err);
        assert!(!Path::new(&ext).exists(), "{:?}", off.out);
        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap_or_default())
                .unwrap_or_else(|e| panic!("{e}"));
        assert!(after["plugins"]["entries"].get("aclp").is_none(), "{after}");
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn disconnect_all_previews_and_removes_every_connected_mcp_and_aclp_harness() {
        let sys = temp_sys("all");
        let none = run_uninstall(&strs(&["--all"]), &sys);
        assert_eq!(none.exit_code, 0, "{:?}", none.err);
        assert_eq!(none.out, ["no connected agent harnesses found"]);

        for h in ["claude-code", "cursor", "codex", "goose", "hermes"] {
            let r = run_install(None, &strs(&[h, "--url", "http://127.0.0.1:8787"]), &sys);
            assert_eq!(r.exit_code, 0, "{h}: {:?}", r.err);
        }

        let dry = run_uninstall(&strs(&["--all", "--dry-run"]), &sys);
        assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
        let dry_text = dry.out.join("\n");
        assert!(
            dry_text.contains("would disconnect claude-code"),
            "{dry_text}"
        );
        assert!(dry_text.contains("would disconnect cursor"), "{dry_text}");
        assert!(dry_text.contains("would disconnect codex"), "{dry_text}");
        assert!(dry_text.contains("would disconnect goose"), "{dry_text}");
        assert!(
            dry_text.contains("would remove ACLP hook for hermes"),
            "{dry_text}"
        );
        assert!(!dry_text.contains("openclaw"), "{dry_text}");

        let off = run_uninstall(&strs(&["--all"]), &sys);
        assert_eq!(off.exit_code, 0, "{:?}", off.err);
        let off_text = off.out.join("\n");
        assert!(off_text.contains("disconnected claude-code"), "{off_text}");
        assert!(off_text.contains("disconnected cursor"), "{off_text}");
        assert!(off_text.contains("disconnected codex"), "{off_text}");
        assert!(off_text.contains("disconnected goose"), "{off_text}");
        assert!(
            off_text.contains("removed ACLP hook for hermes"),
            "{off_text}"
        );

        let env = hook_env_from_sys(&sys);
        assert_eq!(find_server(&env, "superaligned").unwrap_or_default(), None);

        let after = run_uninstall(&strs(&["--all"]), &sys);
        assert_eq!(after.exit_code, 0);
        assert_eq!(after.out, ["no connected agent harnesses found"]);

        let bad = run_uninstall(&strs(&["--all", "--bogus"]), &sys);
        assert_eq!(bad.exit_code, 1);
        assert!(bad.err[0].contains("unknown flag: --bogus"));

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn disconnect_dry_run_reports_not_connected_when_nothing_is_installed() {
        let sys = temp_sys("dry-unconnected");
        for harness in ["cursor", "claude-code", "hermes"] {
            let dry = run_uninstall(&strs(&[harness, "--dry-run"]), &sys);
            assert_eq!(dry.exit_code, 0, "{harness}: {:?}", dry.err);
            assert_eq!(dry.out, vec![format!("{harness}: not connected")]);
        }
        let _ = std::fs::remove_dir_all(&sys.home);
    }
}

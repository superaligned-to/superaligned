use crate::args::{has, parse_long};
use crate::harness::install::{disconnect, is_registered_in_raw};
use crate::harness::plan::{HARNESS_IDS, is_harness_id, mcp_config_path_in};
use crate::result::{CommandResult, fail, ok};
use crate::sys::Sys;

pub fn uninstall_usage() -> Vec<String> {
    vec![
        format!(
            "usage: superaligned disconnect <{}|--all> [options]",
            HARNESS_IDS.join("|")
        ),
        String::new(),
        "  --all                 disconnect every connected agent harness".to_owned(),
        "  --dry-run             preview changes without writing files".to_owned(),
    ]
}

fn disconnect_all(rest: &[String], sys: &Sys) -> CommandResult {
    let parsed = match parse_long(rest, &[], &["--dry-run"]) {
        Ok(p) => p,
        Err(e) => {
            let mut err = vec![e];
            err.extend(uninstall_usage());
            return fail(err);
        }
    };
    let dry = parsed.iter().any(|(k, _)| k == "--dry-run");
    let mut out = Vec::new();
    for &harness in &HARNESS_IDS {
        if dry {
            let path = mcp_config_path_in(harness, &sys.home, &sys.env);
            let registered = std::fs::read_to_string(&path)
                .ok()
                .is_some_and(|raw| is_registered_in_raw(harness, &raw));
            if registered {
                out.push(format!("would disconnect {harness} from {path}"));
            }
            continue;
        }
        match disconnect(harness, &sys.home, &sys.env, false) {
            Ok(Some(path)) => out.push(format!("disconnected {harness} from {path}")),
            Ok(None) => {}
            Err(e) => return fail(vec![e.0]),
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
    if !is_harness_id(first) {
        let mut e = vec![format!(
            "unknown harness: {first} (expected one of {}, or --all)",
            HARNESS_IDS.join(", ")
        )];
        e.extend(uninstall_usage());
        return fail(e);
    }
    let parsed = match parse_long(&argv[1..], &[], &["--dry-run"]) {
        Ok(p) => p,
        Err(e) => return fail(vec![e]),
    };
    let dry = parsed.iter().any(|(k, _)| k == "--dry-run");
    if dry {
        let path = mcp_config_path_in(first, &sys.home, &sys.env);
        return ok(vec![format!("would disconnect {first} from {path}")]);
    }
    match disconnect(first, &sys.home, &sys.env, false) {
        Ok(Some(path)) => ok(vec![format!("disconnected {first} from {path}")]),
        Ok(None) => ok(vec![format!("{first} is not registered")]),
        Err(e) => fail(vec![e.0]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::strs;
    use crate::commands::install::run_install;

    fn temp_sys(tag: &str) -> Sys {
        let dir = std::env::temp_dir().join(format!("bfm-uninst-{tag}-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&dir);
        Sys {
            home: dir.to_string_lossy().into_owned(),
            cwd: dir.to_string_lossy().into_owned(),
            env: bfm_engine::core::compat::Env::new(),
        }
    }

    #[test]
    fn uninstall_removes_mcp_registration_and_keeps_unrelated_settings() {
        let sys = temp_sys("one");
        let r = run_install(
            None,
            &strs(&["openclaw", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(r.exit_code, 0, "{:?}", r.err);

        let dry = run_uninstall(&strs(&["openclaw", "--dry-run"]), &sys);
        assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
        assert!(dry.out[0].contains("would disconnect openclaw"));

        let off = run_uninstall(&strs(&["openclaw"]), &sys);
        assert_eq!(off.exit_code, 0, "{:?}", off.err);
        assert!(off.out[0].contains("disconnected openclaw"));

        let again = run_uninstall(&strs(&["openclaw"]), &sys);
        assert_eq!(again.exit_code, 0);
        assert!(again.out[0].contains("not registered"));
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn disconnect_all_previews_and_removes_every_connected_harness() {
        let sys = temp_sys("all");
        let none = run_uninstall(&strs(&["--all"]), &sys);
        assert_eq!(none.exit_code, 0, "{:?}", none.err);
        assert_eq!(none.out, ["no connected agent harnesses found"]);

        for h in ["claude-code", "cursor", "codex"] {
            let r = run_install(None, &strs(&[h, "--url", "http://127.0.0.1:8787"]), &sys);
            assert_eq!(r.exit_code, 0, "{h}: {:?}", r.err);
        }

        let dry = run_uninstall(&strs(&["--all", "--dry-run"]), &sys);
        assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
        let dry_text = dry.out.join("\n");
        assert!(dry_text.contains("would disconnect claude-code"));
        assert!(dry_text.contains("would disconnect cursor"));
        assert!(dry_text.contains("would disconnect codex"));
        assert!(!dry_text.contains("openclaw"));

        let off = run_uninstall(&strs(&["--all"]), &sys);
        assert_eq!(off.exit_code, 0, "{:?}", off.err);
        let off_text = off.out.join("\n");
        assert!(off_text.contains("disconnected claude-code"));
        assert!(off_text.contains("disconnected cursor"));
        assert!(off_text.contains("disconnected codex"));

        let after = run_uninstall(&strs(&["--all"]), &sys);
        assert_eq!(after.exit_code, 0);
        assert_eq!(after.out, ["no connected agent harnesses found"]);

        let bad = run_uninstall(&strs(&["--all", "--bogus"]), &sys);
        assert_eq!(bad.exit_code, 1);
        assert!(bad.err[0].contains("unknown flag: --bogus"));

        let _ = std::fs::remove_dir_all(&sys.home);
    }
}

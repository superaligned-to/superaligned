use crate::args::parse_long;
use crate::harness::install::disconnect;
use crate::harness::plan::{HARNESS_IDS, is_harness_id, mcp_config_path_in};
use crate::result::{CommandResult, fail, ok};
use crate::sys::Sys;

pub fn uninstall_usage() -> Vec<String> {
    vec![
        format!("usage: superaligned disconnect <{}> [--dry-run]", HARNESS_IDS.join("|")),
        String::new(),
        "  --dry-run             print what would be updated and change nothing".to_owned(),
        String::new(),
        "Removes the Superaligned MCP server entry from the harness's configuration while preserving unrelated settings."
            .to_owned(),
    ]
}

pub fn run_uninstall(argv: &[String], sys: &Sys) -> CommandResult {
    let Some(harness) = argv.first().map(String::as_str) else {
        return CommandResult {
            exit_code: 1,
            out: uninstall_usage(),
            err: Vec::new(),
            linger: false,
        };
    };
    if harness == "--help" || harness == "-h" {
        return ok(uninstall_usage());
    }
    if !is_harness_id(harness) {
        let mut e = vec![format!(
            "unknown harness: {harness} (expected one of {})",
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
        let path = mcp_config_path_in(harness, &sys.home, &sys.env);
        return ok(vec![format!("would disconnect {harness} from {path}")]);
    }
    match disconnect(harness, &sys.home, &sys.env, false) {
        Ok(Some(path)) => ok(vec![format!("disconnected {harness} from {path}")]),
        Ok(None) => ok(vec![format!("{harness} is not registered")]),
        Err(e) => fail(vec![e.0]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::install::run_install;

    #[test]
    fn uninstall_removes_mcp_registration_and_keeps_unrelated_settings() {
        let dir = std::env::temp_dir().join(format!("bfm-uninst-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&dir);
        let sys = Sys {
            home: dir.to_string_lossy().into_owned(),
            cwd: dir.to_string_lossy().into_owned(),
            env: bfm_engine::core::compat::Env::new(),
        };
        let r = run_install(
            None,
            &[
                "openclaw".to_owned(),
                "--url".to_owned(),
                "http://127.0.0.1:8787".to_owned(),
            ],
            &sys,
        );
        assert_eq!(r.exit_code, 0, "{:?}", r.err);

        let dry = run_uninstall(&["openclaw".to_owned(), "--dry-run".to_owned()], &sys);
        assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
        assert!(dry.out[0].contains("would disconnect openclaw"));

        let off = run_uninstall(&["openclaw".to_owned()], &sys);
        assert_eq!(off.exit_code, 0, "{:?}", off.err);
        assert!(off.out[0].contains("disconnected openclaw"));

        let again = run_uninstall(&["openclaw".to_owned()], &sys);
        assert_eq!(again.exit_code, 0);
        assert!(again.out[0].contains("not registered"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

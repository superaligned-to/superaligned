use bfm_engine::service::config::Config;

use crate::args::read_flag;
use crate::harness::install::apply;
use crate::harness::plan::{HARNESS_IDS, InstallOpts, is_absolute, is_harness_id, plan_for_env};
use crate::harness::settings::read_settings;
use crate::install_paths::{default_url, hook_binary_path, normalize_server_url};
use crate::result::{CommandResult, fail, ok};
use crate::sys::Sys;

pub fn install_usage() -> Vec<String> {
    vec![
        format!("usage: bfm install <{}> [options]", HARNESS_IDS.join("|")),
        String::new(),
        "  --url <url>           local service base URL".to_owned(),
        "  --settings-file <path>  settings path for the harness login".to_owned(),
        "  --dry-run             print what would be written and change nothing".to_owned(),
        String::new(),
        "Registers `bfm mcp-bridge` as the harness's `bfm` MCP server. Settings paths must be absolute."
            .to_owned(),
    ]
}

pub fn run_install(cfg: Option<&Config>, argv: &[String], sys: &Sys) -> CommandResult {
    let Some(harness) = argv.first().map(String::as_str) else {
        return CommandResult {
            exit_code: 1,
            out: install_usage(),
            err: Vec::new(),
            linger: false,
        };
    };
    if harness == "--help" || harness == "-h" {
        return ok(install_usage());
    }
    if !is_harness_id(harness) {
        let mut e = vec![format!(
            "unknown harness: {harness} (expected one of {})",
            HARNESS_IDS.join(", ")
        )];
        e.extend(install_usage());
        return fail(e);
    }
    match install_inner(cfg, harness, &argv[1..], sys) {
        Ok(r) => r,
        Err(e) => fail(vec![e]),
    }
}

fn install_inner(
    cfg: Option<&Config>,
    harness: &str,
    rest: &[String],
    sys: &Sys,
) -> Result<CommandResult, String> {
    for flag in rest.iter().filter(|arg| arg.starts_with("--")) {
        if !matches!(flag.as_str(), "--url" | "--settings-file" | "--dry-run") {
            return Err(format!("unknown install option: {flag}"));
        }
    }
    let requested_settings = read_flag(rest, "settings-file")?;
    let custom_settings = requested_settings.is_some()
        || sys
            .env
            .get("BFM_HARNESS_CONFIG")
            .is_some_and(|path| !path.is_empty());
    let settings_file = requested_settings
        .unwrap_or_else(|| crate::harness::settings::settings_path(&sys.env, &sys.home));
    if !is_absolute(&settings_file) {
        return Err(format!(
            "--settings-file must be an absolute path: {settings_file}"
        ));
    }
    let mut settings_env = sys.env.clone();
    settings_env.insert("BFM_HARNESS_CONFIG".into(), settings_file.clone());
    let settings = read_settings(&settings_env, &sys.home);
    let url = match read_flag(rest, "url")?
        .or_else(|| custom_settings.then(|| settings.url.clone()).flatten())
        .or_else(|| cfg.map(default_url))
    {
        Some(u) => u,
        None => {
            let mut e = vec!["--url is required when no config file is present".to_owned()];
            e.extend(install_usage());
            return Ok(fail(e));
        }
    };
    let server = normalize_server_url(&url)?;
    let plan = plan_for_env(
        &InstallOpts {
            harness: harness.to_owned(),
            bin: hook_binary_path(),
            url: server.clone(),
            home: sys.home.clone(),
            settings_file: Some(settings_file),
        },
        &sys.env,
    )
    .map_err(|e| e.0)?;
    let dry = rest.iter().any(|a| a == "--dry-run");
    let (head, written): (String, Vec<String>) = if dry {
        (
            format!("would connect {} to BFM:", plan.harness),
            plan.targets
                .iter()
                .map(|t| format!("{} ({:o}, {})", t.path, t.mode, t.merge.as_str()))
                .collect(),
        )
    } else {
        let res = apply(&plan).map_err(|e| e.0)?;
        (format!("connected {} to BFM:", plan.harness), res.written)
    };
    let mut out = vec![head];
    out.extend(written.iter().map(|p| format!("  {p}")));
    out.push(String::new());
    out.push(format!("local service: {server}"));
    out.push(String::new());
    out.extend(plan.notes.iter().map(|n| format!("  {n}")));
    Ok(ok(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(tag: &str) -> Sys {
        let dir = std::env::temp_dir().join(format!("memory-install-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let h = dir.to_string_lossy().into_owned();
        Sys {
            home: h.clone(),
            cwd: h,
            env: bfm_engine::core::compat::Env::default(),
        }
    }

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn install_writes_the_settings_and_the_mcp_server_only() {
        let sys = home("real");
        let r = run_install(
            None,
            &args(&["cursor", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        let settings =
            std::fs::read_to_string(format!("{}/.bfm/harness.toml", sys.home)).unwrap_or_default();
        assert!(
            settings.contains("url = \"http://127.0.0.1:8787\""),
            "{settings}"
        );
        let mcp =
            std::fs::read_to_string(format!("{}/.cursor/mcp.json", sys.home)).unwrap_or_default();
        assert!(mcp.contains("mcp-bridge"), "{mcp}");
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn dry_run_prints_the_targets_and_changes_nothing() {
        let sys = home("dry");
        let r = run_install(
            None,
            &args(&["claude-code", "--url", "http://127.0.0.1:8787", "--dry-run"]),
            &sys,
        );
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        let text = r.out.join("\n");
        assert!(text.contains(".claude.json"), "{text}");
        assert!(!std::path::Path::new(&format!("{}/.bfm/harness.toml", sys.home)).exists());
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn an_unknown_harness_is_refused() {
        let r = run_install(None, &args(&["nope"]), &home("unknown"));
        assert_eq!(r.exit_code, 1);
        assert!(r.err[0].starts_with("unknown harness: nope"), "{:?}", r.err);
    }
}

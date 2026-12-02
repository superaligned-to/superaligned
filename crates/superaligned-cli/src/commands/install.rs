use std::path::Path;

use bfm_engine::service::config::Config;

use crate::args::{last_of, parse_long};
use crate::harness::install::apply;
use crate::harness::plan::{HARNESS_IDS, InstallOpts, is_absolute, is_harness_id, plan_for_env};
use crate::harness::settings::{parse_settings_with, read_settings};
use crate::install_paths::{default_url, normalize_server_url};
use crate::result::{CommandResult, fail, ok};
use crate::sys::Sys;

pub fn install_usage() -> Vec<String> {
    vec![
        format!("usage: superaligned connect <{}> [options]", HARNESS_IDS.join("|")),
        String::new(),
        "  --url <url>             local service base URL".to_owned(),
        "  --token <token>         bearer token for authenticated servers".to_owned(),
        "  --settings-file <path>  settings path for the harness login".to_owned(),
        "  --dry-run               print what would be written and change nothing".to_owned(),
        String::new(),
        "Registers Superaligned as the harness's `superaligned` MCP server. Settings paths must be absolute."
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
    let parsed = parse_long(
        rest,
        &["--url", "--settings-file", "--token"],
        &["--dry-run"],
    )?;
    let requested_settings = last_of(&parsed, "--settings-file").map(str::to_owned);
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
    let url = match last_of(&parsed, "--url")
        .map(str::to_owned)
        .or_else(|| custom_settings.then(|| settings.url.clone()).flatten())
        .or_else(|| cfg.map(default_url))
        .or_else(|| {
            Path::new(&settings_file)
                .exists()
                .then_some(settings.url)
                .flatten()
        }) {
        Some(u) => u,
        None => {
            let mut e = vec!["--url is required when no config file is present".to_owned()];
            e.extend(install_usage());
            return Ok(fail(e));
        }
    };
    let server = normalize_server_url(&url)?;
    let token = last_of(&parsed, "--token").map(|t| t.trim().to_owned());
    if token.as_deref().is_some_and(str::is_empty) {
        return Err("--token requires a non-empty value".to_owned());
    }
    let file_token = std::fs::read_to_string(&settings_file)
        .ok()
        .and_then(|raw| {
            parse_settings_with(&bfm_engine::core::compat::Env::new(), Some(&raw)).token
        });
    let plan = plan_for_env(
        &InstallOpts {
            harness: harness.to_owned(),
            url: server.clone(),
            token,
            existing_token: file_token,
            home: sys.home.clone(),
            settings_file: Some(settings_file),
        },
        &sys.env,
    )
    .map_err(|e| e.0)?;
    let dry = parsed.iter().any(|(k, _)| k == "--dry-run");
    let (head, written): (String, Vec<String>) = if dry {
        (
            format!("would connect {} to Superaligned:", plan.harness),
            plan.targets
                .iter()
                .map(|t| format!("{} ({:o}, {})", t.path, t.mode, t.merge.as_str()))
                .collect(),
        )
    } else {
        let res = apply(&plan).map_err(|e| e.0)?;
        (
            format!("connected {} to Superaligned:", plan.harness),
            res.written,
        )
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
        let dir = std::env::temp_dir().join(format!(
            "memory-install-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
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
        let settings = std::fs::read_to_string(format!("{}/.superaligned/harness.toml", sys.home))
            .unwrap_or_default();
        assert!(
            settings.contains("url = \"http://127.0.0.1:8787\""),
            "{settings}"
        );
        let mcp =
            std::fs::read_to_string(format!("{}/.cursor/mcp.json", sys.home)).unwrap_or_default();
        assert!(mcp.contains("http://127.0.0.1:8787/mcp"), "{mcp}");
        assert!(!mcp.contains("mcp-bridge"), "{mcp}");
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn install_writes_token_privately_never_prints_it_and_preserves_it_on_reinstall() {
        let mut sys = home("token");
        let secret = "mn_super_secret_token_42";
        let r = run_install(
            None,
            &args(&[
                "claude-code",
                "--url",
                "http://127.0.0.1:8787",
                "--token",
                secret,
            ]),
            &sys,
        );
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        assert!(!r.out.join("\n").contains(secret));
        assert!(!r.err.join("\n").contains(secret));
        let settings_path = format!("{}/.superaligned/harness.toml", sys.home);
        #[cfg(unix)]
        assert_eq!(
            crate::platform::mode(Path::new(&settings_path)),
            Some(0o600)
        );
        let settings = std::fs::read_to_string(&settings_path).unwrap_or_default();
        assert!(settings.contains(secret), "{settings}");

        sys.env
            .insert("BFM_TOKEN".to_owned(), "transient_env_tok".to_owned());
        let dry = run_install(
            None,
            &args(&["cursor", "--token", secret, "--dry-run"]),
            &sys,
        );
        assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
        assert!(!dry.out.join("\n").contains(secret));

        let r2 = run_install(
            None,
            &args(&["openclaw", "--url", "http://127.0.0.1:8788"]),
            &sys,
        );
        assert_eq!(r2.exit_code, 0, "{:?}", r2.err);
        let settings2 = std::fs::read_to_string(&settings_path).unwrap_or_default();
        assert!(settings2.contains("http://127.0.0.1:8788"), "{settings2}");
        assert!(settings2.contains(secret), "{settings2}");
        assert!(!settings2.contains("transient_env_tok"), "{settings2}");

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
        assert!(!Path::new(&format!("{}/.superaligned/harness.toml", sys.home)).exists());
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn an_unknown_harness_is_refused() {
        let sys = home("unknown");
        let r = run_install(None, &args(&["nope"]), &sys);
        assert_eq!(r.exit_code, 1);
        assert!(r.err[0].starts_with("unknown harness: nope"), "{:?}", r.err);
        let _ = std::fs::remove_dir_all(&sys.home);
    }
}

use std::path::{Path, PathBuf};

use bfm_engine::core::compat::env_value;
use bfm_engine::service::config::Config;

use crate::args::{has, last_of, parse_long};
use crate::harness::detect::{detect_harness, path_with};
use crate::harness::install::apply;
use crate::harness::plan::{
    HARNESS_IDS, InstallOpts, is_harness_id, mcp_endpoint_url, plan_for_env,
};
use crate::harness::settings::read_settings;
use crate::install_paths::{default_url, normalize_server_url};
use crate::result::{CommandResult, fail, ok};
use crate::sys::Sys;

pub fn install_usage() -> Vec<String> {
    vec![
        format!(
            "usage: superaligned connect <{}|--all> [options]",
            HARNESS_IDS.join("|")
        ),
        String::new(),
        "  --all                 connect every detected agent harness".to_owned(),
        "  --url <url>           server base URL".to_owned(),
        "  --dry-run             preview changes without writing files".to_owned(),
        "  --config <path>       config file path".to_owned(),
    ]
}

pub fn run_install(cfg: Option<&Config>, argv: &[String], sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return ok(install_usage());
    }
    let Some(first) = argv.first().map(String::as_str) else {
        return CommandResult {
            exit_code: 1,
            out: install_usage(),
            err: Vec::new(),
        };
    };
    if first == "--all" || (first.starts_with('-') && argv.iter().any(|a| a == "--all")) {
        let rest: Vec<String> = argv
            .iter()
            .filter(|a| a.as_str() != "--all")
            .cloned()
            .collect();
        return match install_all(cfg, &rest, sys) {
            Ok(r) => r,
            Err(e) => fail(vec![e]),
        };
    }
    if !is_harness_id(first) {
        let mut e = vec![format!(
            "unknown harness: {first} (expected one of {}, or --all)",
            HARNESS_IDS.join(", ")
        )];
        e.extend(install_usage());
        return fail(e);
    }
    match install_inner(cfg, first, &argv[1..], sys) {
        Ok(r) => r,
        Err(e) => fail(vec![e]),
    }
}

struct ConnectArgs {
    server: Option<String>,
    token: Option<String>,
    dry: bool,
}

fn resolve_connect_args(
    cfg: Option<&Config>,
    rest: &[String],
    sys: &Sys,
) -> Result<ConnectArgs, String> {
    let parsed = parse_long(rest, &["--url"], &["--dry-run"])?;
    let env_settings = read_settings(&sys.env);
    let url = last_of(&parsed, "--url")
        .map(str::to_owned)
        .or(env_settings.url)
        .or_else(|| cfg.map(default_url));
    let server = match url {
        Some(u) => Some(normalize_server_url(&u)?),
        None => None,
    };
    let dry = parsed.iter().any(|(k, _)| k == "--dry-run");
    Ok(ConnectArgs {
        server,
        token: env_settings.token,
        dry,
    })
}

fn app_dirs(home: &str) -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        vec![
            PathBuf::from("/Applications"),
            Path::new(home).join("Applications"),
        ]
    } else {
        Vec::new()
    }
}

fn install_all(cfg: Option<&Config>, rest: &[String], sys: &Sys) -> Result<CommandResult, String> {
    let cur = env_value(&sys.env, "PATH").unwrap_or_default();
    let path = path_with(&cur, crate::platform::EXTRA_BIN_DIRS);
    let apps = app_dirs(&sys.home);
    install_all_with(cfg, rest, sys, &apps, &path)
}

fn install_all_with(
    cfg: Option<&Config>,
    rest: &[String],
    sys: &Sys,
    apps: &[PathBuf],
    path: &str,
) -> Result<CommandResult, String> {
    let args = resolve_connect_args(cfg, rest, sys)?;
    let detected: Vec<&'static str> = HARNESS_IDS
        .iter()
        .copied()
        .filter(|&id| detect_harness(id, apps, path, false).found)
        .collect();
    if detected.is_empty() {
        let mcp_url = args
            .server
            .as_deref()
            .and_then(|s| mcp_endpoint_url(s).ok())
            .unwrap_or_else(|| "http://127.0.0.1:8787/mcp".to_owned());
        return Ok(ok(vec![
            "no supported agent harnesses detected".to_owned(),
            format!("configure your MCP client manually with Streamable HTTP URL: {mcp_url}"),
        ]));
    }
    let Some(server) = args.server else {
        let mut e = vec!["--url is required when no config file is present".to_owned()];
        e.extend(install_usage());
        return Ok(fail(e));
    };
    let mut plans = Vec::with_capacity(detected.len());
    for harness in detected {
        let plan = plan_for_env(
            &InstallOpts {
                harness: harness.to_owned(),
                url: server.clone(),
                token: args.token.clone(),
                home: sys.home.clone(),
            },
            &sys.env,
        )
        .map_err(|e| e.0)?;
        plans.push(plan);
    }
    let mut out = Vec::new();
    let mut notes = Vec::new();
    for plan in &plans {
        let (head, written): (String, Vec<String>) = if args.dry {
            (
                format!("would connect {} to Superaligned:", plan.harness),
                plan.targets
                    .iter()
                    .map(|t| format!("{} ({:o}, {})", t.path, t.mode, t.merge.as_str()))
                    .collect(),
            )
        } else {
            let res = apply(plan).map_err(|e| e.0)?;
            (
                format!("connected {} to Superaligned:", plan.harness),
                res.written,
            )
        };
        out.push(head);
        out.extend(written.iter().map(|p| format!("  {p}")));
        for note in &plan.notes {
            if !notes.contains(note) {
                notes.push(note.clone());
            }
        }
    }
    out.push(String::new());
    out.push(format!("local service: {server}"));
    out.push(String::new());
    out.extend(notes.iter().map(|n| format!("  {n}")));
    Ok(ok(out))
}

fn install_inner(
    cfg: Option<&Config>,
    harness: &str,
    rest: &[String],
    sys: &Sys,
) -> Result<CommandResult, String> {
    let args = resolve_connect_args(cfg, rest, sys)?;
    let Some(server) = args.server else {
        let mut e = vec!["--url is required when no config file is present".to_owned()];
        e.extend(install_usage());
        return Ok(fail(e));
    };
    let plan = plan_for_env(
        &InstallOpts {
            harness: harness.to_owned(),
            url: server.clone(),
            token: args.token,
            home: sys.home.clone(),
        },
        &sys.env,
    )
    .map_err(|e| e.0)?;
    let (head, written): (String, Vec<String>) = if args.dry {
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
    fn install_writes_only_the_harness_mcp_config() {
        let sys = home("real");
        let r = run_install(
            None,
            &args(&["cursor", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        assert!(
            !Path::new(&format!("{}/.superaligned/harness.toml", sys.home)).exists(),
            "harness.toml must not be written"
        );
        let mcp =
            std::fs::read_to_string(format!("{}/.cursor/mcp.json", sys.home)).unwrap_or_default();
        assert!(mcp.contains("http://127.0.0.1:8787/mcp"), "{mcp}");
        assert!(!mcp.contains("mcp-bridge"), "{mcp}");
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn install_reads_env_token_without_printing_it_and_rejects_removed_flags() {
        let mut sys = home("token");
        let secret = "sa_env_secret_token_42";
        sys.env
            .insert("SUPERALIGNED_TOKEN".to_owned(), secret.to_owned());

        let r = run_install(
            None,
            &args(&["claude-code", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        assert!(!r.out.join("\n").contains(secret));
        assert!(!r.err.join("\n").contains(secret));
        assert!(!Path::new(&format!("{}/.superaligned/harness.toml", sys.home)).exists());
        let claude =
            std::fs::read_to_string(format!("{}/.claude.json", sys.home)).unwrap_or_default();
        assert!(claude.contains(&format!("Bearer {secret}")), "{claude}");

        let dry = run_install(
            None,
            &args(&["cursor", "--url", "http://127.0.0.1:8787", "--dry-run"]),
            &sys,
        );
        assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
        assert!(!dry.out.join("\n").contains(secret));

        let bad_token = run_install(
            None,
            &args(&[
                "cursor",
                "--url",
                "http://127.0.0.1:8787",
                "--token",
                secret,
            ]),
            &sys,
        );
        assert_eq!(bad_token.exit_code, 1);
        assert!(bad_token.err[0].contains("unknown flag: --token"));

        let bad_settings = run_install(
            None,
            &args(&[
                "cursor",
                "--url",
                "http://127.0.0.1:8787",
                "--settings-file",
                "/tmp/x.toml",
            ]),
            &sys,
        );
        assert_eq!(bad_settings.exit_code, 1);
        assert!(bad_settings.err[0].contains("unknown flag: --settings-file"));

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
        assert!(!Path::new(&format!("{}/.claude.json", sys.home)).exists());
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

    #[test]
    fn connect_all_reports_manual_mcp_url_when_no_harness_is_detected() {
        let sys = home("all-none");
        let empty_apps = Path::new(&sys.home).join("apps");
        std::fs::create_dir_all(&empty_apps).unwrap_or_else(|e| panic!("{e}"));
        let r =
            install_all_with(None, &[], &sys, &[empty_apps], "").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        let text = r.out.join("\n");
        assert!(text.contains("http://127.0.0.1:8787/mcp"), "{text}");
        assert!(!Path::new(&format!("{}/.superaligned/harness.toml", sys.home)).exists());
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[cfg(unix)]
    #[test]
    fn connect_all_connects_every_detected_harness_with_options() {
        use std::os::unix::fs::PermissionsExt as _;

        let mut sys = home("all-some");
        let apps = Path::new(&sys.home).join("apps");
        let bin = Path::new(&sys.home).join("bin");
        std::fs::create_dir_all(apps.join("Cursor.app")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(&bin).unwrap_or_else(|e| panic!("{e}"));
        let claude = bin.join("claude");
        std::fs::write(&claude, "#!/bin/sh\necho 2.0.0\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));
        let secret = "sa_all_secret_99";
        sys.env
            .insert("SUPERALIGNED_TOKEN".to_owned(), secret.to_owned());

        let dry = install_all_with(
            None,
            &args(&["--url", "http://127.0.0.1:8787", "--dry-run"]),
            &sys,
            std::slice::from_ref(&apps),
            &bin.to_string_lossy(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
        let dry_text = dry.out.join("\n");
        assert!(dry_text.contains("would connect claude-code"), "{dry_text}");
        assert!(dry_text.contains("would connect cursor"), "{dry_text}");
        assert!(!dry_text.contains(secret));

        let r = install_all_with(
            None,
            &args(&["--url", "http://127.0.0.1:8787"]),
            &sys,
            &[apps],
            &bin.to_string_lossy(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        let out = r.out.join("\n");
        assert!(out.contains("connected claude-code"), "{out}");
        assert!(out.contains("connected cursor"), "{out}");
        assert!(!out.contains(secret));
        assert!(Path::new(&format!("{}/.claude.json", sys.home)).exists());
        assert!(Path::new(&format!("{}/.cursor/mcp.json", sys.home)).exists());
        assert!(!Path::new(&format!("{}/.codex/config.toml", sys.home)).exists());
        assert!(!Path::new(&format!("{}/.superaligned/harness.toml", sys.home)).exists());
        let saved =
            std::fs::read_to_string(format!("{}/.cursor/mcp.json", sys.home)).unwrap_or_default();
        assert!(saved.contains(&format!("Bearer {secret}")), "{saved}");

        let _ = std::fs::remove_dir_all(&sys.home);
    }
}

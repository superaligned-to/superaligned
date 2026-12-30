use std::path::Path;

use superaligned_engine::server::boot::{BootOpts, boot};
use superaligned_engine::service::config::Config;
use toml_edit::DocumentMut;

use crate::args::{has, parse_long};
use crate::daemon::{Health, Ops as _, RealOps};
use crate::pg::{Layout, cluster, ensure_running};
use crate::result::CommandResult;

pub fn serve_usage() -> Vec<String> {
    crate::help::for_topic("serve")
}

pub fn check_args(argv: &[String]) -> Option<CommandResult> {
    if has(argv, "--help") || has(argv, "-h") {
        return Some(CommandResult::ok(serve_usage()));
    }
    if let Err(e) = parse_long(argv, &[], &[]) {
        let mut err = vec![e];
        err.extend(serve_usage());
        return Some(CommandResult::fail(err));
    }
    None
}

pub(crate) fn adopt_local_names(
    layout: &Layout,
    path: &Path,
    names: &cluster::Names,
) -> Result<bool, String> {
    set_database_url(path, |cur| {
        if !layout.is_local_dsn(cur) {
            return None;
        }
        cluster::with_names(cur, names)
    })
}

pub(crate) fn set_database_url(
    path: &Path,
    next_of: impl FnOnce(&str) -> Option<String>,
) -> Result<bool, String> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let raw = std::fs::read_to_string(path).map_err(|e| err(&e))?;
    let mut doc = raw.parse::<DocumentMut>().map_err(|e| err(&e))?;
    let Some(cur) = doc.get("database_url").and_then(|v| v.as_str()) else {
        return Ok(false);
    };
    let Some(next) = next_of(cur).filter(|n| n != cur) else {
        return Ok(false);
    };
    let Some(val) = doc.get_mut("database_url").and_then(|v| v.as_value_mut()) else {
        return Ok(false);
    };
    let decor = val.decor().clone();
    *val = next.into();
    *val.decor_mut() = decor;
    let real = std::fs::canonicalize(path).map_err(|e| err(&e))?;
    crate::private_file::write_private(&real.to_string_lossy(), &doc.to_string())
        .map_err(|e| err(&e))?;
    Ok(true)
}

pub async fn run_serve(
    cfg: &Config,
    argv: &[String],
    config_path: &Path,
    home: &str,
) -> CommandResult {
    if let Some(early) = check_args(argv) {
        return early;
    }
    superaligned_engine::core::log::set_level(
        superaligned_engine::core::log::Level::parse(cfg.log_level.as_str())
            .unwrap_or(superaligned_engine::core::log::Level::Info),
    );
    let Ok(port) = u16::try_from(cfg.listen_port) else {
        return CommandResult::fail(vec![format!("invalid listen_port: {}", cfg.listen_port)]);
    };
    let ops = RealOps;
    match ops.probe(&cfg.listen_address, port).await {
        Health::Answering => {
            return CommandResult::fail(vec![format!(
                "Superaligned is already running on {}:{} (one is enough)",
                cfg.listen_address, cfg.listen_port
            )]);
        }
        Health::Foreign => {
            return CommandResult::fail(vec![format!(
                "port {}:{} is already in use by another process",
                cfg.listen_address, cfg.listen_port
            )]);
        }
        Health::Silent => {
            if !ops.free(&cfg.listen_address, port).await {
                return CommandResult::fail(vec![format!(
                    "port {}:{} is already in use",
                    cfg.listen_address, cfg.listen_port
                )]);
            }
        }
    }

    tokio::spawn(aclp_hooks::hook_log::limit_service_log(
        crate::daemon::server_log_path(home).into(),
    ));

    let layout = Layout::local(home);
    let mut serve_cfg = cfg.clone();
    let local_pg = if layout.is_local_dsn(&cfg.database_url) {
        match ensure_running(&layout).await {
            Ok(run) => {
                serve_cfg.database_url = run.dsn.clone();
                if let Some(n) = &run.note {
                    eprintln!("{n}");
                }
                if let Err(e) = adopt_local_names(&layout, config_path, &run.names) {
                    eprintln!("could not update database_url in {e}");
                }
                Some(run)
            }
            Err(e) => return CommandResult::fail(vec![e]),
        }
    } else {
        let mut notes = Vec::new();
        match crate::commands::init::retry_docker_names(&cfg.database_url, &mut notes).await {
            Ok(Some(next)) => {
                let from = cfg.database_url.clone();
                serve_cfg.database_url = next.clone();
                if let Err(e) = set_database_url(config_path, |cur| (cur == from).then_some(next)) {
                    eprintln!("could not update database_url in {e}");
                }
            }
            Ok(None) => {}
            Err(e) => eprintln!("{e}"),
        }
        for n in notes {
            eprintln!("{n}");
        }
        None
    };

    match boot(serve_cfg, BootOpts::default()).await {
        Ok(booted) => {
            println!(
                "Superaligned listening on {}:{}",
                cfg.listen_address, cfg.listen_port
            );
            booted.wait_for_signal().await;
            if let Some(pg) = local_pg
                && let Err(e) = pg.stop_if_started().await
            {
                return CommandResult::fail(vec![e]);
            }
            CommandResult::ok(Vec::new())
        }
        Err(e) => {
            if let Some(pg) = local_pg {
                let _ = pg.stop_if_started().await;
            }
            CommandResult::fail(vec![e.0])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::strs;

    #[test]
    fn set_database_url_rewrites_only_that_key_and_keeps_the_file_private() {
        let dir = std::env::temp_dir().join(format!("sa-serve-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let path = dir.join("config.toml");
        let body = "listen_port = 9999\n# keep me\ndatabase_url = \"postgres://bfm:pw@127.0.0.1:54329/bfm\" # db\n\n[embeddings]\nprovider = \"openai\"\n";
        crate::private_file::write_private(&path.to_string_lossy(), body)
            .unwrap_or_else(|e| panic!("{e}"));
        let next = "postgres://memory:pw@127.0.0.1:54329/superaligned";
        assert_eq!(
            set_database_url(&path, |cur| (cur.ends_with("/bfm"))
                .then(|| next.to_owned())),
            Ok(true)
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap_or_default(),
            body.replace("postgres://bfm:pw@127.0.0.1:54329/bfm", next)
        );
        #[cfg(unix)]
        {
            let mode = std::os::unix::fs::PermissionsExt::mode(
                &std::fs::metadata(&path)
                    .unwrap_or_else(|e| panic!("{e}"))
                    .permissions(),
            );
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(
            set_database_url(&path, |_| Some(next.to_owned())),
            Ok(false)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn serve_handles_help_and_rejects_unknown_flags() {
        assert!(check_args(&[]).is_none());
        let help = check_args(&strs(&["--help"])).unwrap_or_else(|| panic!("expected help"));
        assert_eq!(help.exit_code, 0);
        assert!(help.out.join("\n").contains("superaligned start --here"));

        let short = check_args(&strs(&["-h"])).unwrap_or_else(|| panic!("expected -h"));
        assert_eq!(short.exit_code, 0);

        let bad = check_args(&strs(&["--bogus"])).unwrap_or_else(|| panic!("expected error"));
        assert_eq!(bad.exit_code, 1);
        assert!(bad.err[0].contains("unknown flag: --bogus"));

        let pos = check_args(&strs(&["extra"])).unwrap_or_else(|| panic!("expected error"));
        assert_eq!(pos.exit_code, 1);
        assert!(pos.err[0].contains("unexpected argument: extra"));
    }
}

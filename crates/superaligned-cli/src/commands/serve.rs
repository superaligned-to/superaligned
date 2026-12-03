use bfm_engine::server::boot::{BootOpts, boot};
use bfm_engine::service::config::Config;

use crate::args::{has, parse_long, strs};
use crate::daemon::{Health, Ops as _, RealOps};
use crate::pg::{Layout, ensure_running};
use crate::result::CommandResult;

pub fn serve_usage() -> Vec<String> {
    strs(&[
        "usage: superaligned serve [options]",
        "",
        "  --config <path>       config file path",
    ])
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

pub async fn run_serve(cfg: &Config, argv: &[String], home: &str) -> CommandResult {
    if let Some(early) = check_args(argv) {
        return early;
    }
    bfm_engine::core::log::set_level(
        bfm_engine::core::log::Level::parse(cfg.log_level.as_str())
            .unwrap_or(bfm_engine::core::log::Level::Info),
    );
    let Ok(port) = u16::try_from(cfg.listen_port) else {
        return CommandResult::fail(vec![format!("invalid listen_port: {}", cfg.listen_port)]);
    };
    let ops = RealOps;
    match ops.probe(&cfg.listen_address, port).await {
        Health::Answering => {
            return CommandResult::fail(vec![format!(
                "Superaligned is already running on {}:{} (only one local daemon is needed)",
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

    let layout = Layout::local(home);
    let mut serve_cfg = cfg.clone();
    let local_pg = if layout.is_local_dsn(&cfg.database_url) {
        match ensure_running(&layout).await {
            Ok(run) => {
                serve_cfg.database_url = run.dsn.clone();
                Some(run)
            }
            Err(e) => return CommandResult::fail(vec![e]),
        }
    } else {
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

    #[test]
    fn serve_handles_help_and_rejects_unknown_flags() {
        assert!(check_args(&[]).is_none());
        let help = check_args(&strs(&["--help"])).unwrap_or_else(|| panic!("expected help"));
        assert_eq!(help.exit_code, 0);
        assert!(help.out[0].contains("usage: superaligned serve"));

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

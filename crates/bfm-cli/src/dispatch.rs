use std::path::Path;

use bfm_service::config::{Config, load_config_file, read_config_path};

use crate::commands::{doctor, ingest, init, install, serve, service};
use crate::result::CommandResult;
use crate::server_guard::serve_lock_path;
use crate::sys::Sys;

pub fn usage() -> Vec<String> {
    [
        "usage: bfm <command> [options]",
        "",
        "  init                 write default ~/.bfm/bfm.toml (--path, --force)",
        "  start|stop|restart   manage background server",
        "  status               check server health",
        "  service <action>     manage launchd/systemd agent (install|uninstall|restart|status)",
        "  install <harness>    register BFM and hook with an agent harness",
        "  doctor               check config, storage, and models (--verify, --fix)",
        "  ingest               enqueue JSON/NDJSON items (--file, --stream)",
        "  backup <action>      snapshot, list, verify, or restore store",
        "",
        "  --config <path>      config file (default ./bfm.toml, ~/.bfm/bfm.toml)",
        "  --version            print bfm version",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect()
}

fn resolved(cwd: &str, target: &str) -> std::path::PathBuf {
    let p = Path::new(target);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        Path::new(cwd).join(p)
    }
}

pub async fn main_fn(argv: &[String], sys: &Sys) -> CommandResult {
    let Some(command) = argv.first().map(String::as_str) else {
        return CommandResult {
            exit_code: 1,
            out: usage(),
            err: Vec::new(),
            linger: false,
        };
    };
    if command == "--help" || command == "-h" {
        return CommandResult::ok(usage());
    }
    if command == "--version" {
        return CommandResult::ok(vec![format!("bfm {}", env!("CARGO_PKG_VERSION"))]);
    }
    if command == "init" {
        return init::run_init(&argv[1..], sys).await;
    }
    let rest: Vec<String> = argv[1..].to_vec();
    let owned;
    let sys = if command == "service" {
        match service::sudo_sys(sys) {
            Ok(Some(s)) => {
                owned = s;
                &owned
            }
            Ok(None) => sys,
            Err(e) => return CommandResult::fail(vec![e]),
        }
    } else {
        sys
    };
    let explicit = argv.iter().any(|a| a == "--config");
    let config_path = match read_config_path(argv, &sys.cwd, &sys.home) {
        Ok(p) => p,
        Err(err) => return CommandResult::fail(vec![err.text().to_owned()]),
    };
    if !explicit && !resolved(&sys.cwd, &config_path).exists() {
        if command == "install" {
            return install::run_install(None, &rest, sys);
        }
        if command == "doctor" {
            return doctor::run_harness_doctor(sys).await;
        }
    }
    let cfg = match load_config_file(&config_path, &sys.env, &sys.home, true) {
        Ok(c) => c,
        Err(err) => {
            let mut e = vec![err.text().to_owned()];
            if !explicit {
                e.push("Run `bfm init`, or pass --config <path>.".to_owned());
            }
            return CommandResult::fail(e);
        }
    };
    run_bound(command, &rest, &cfg, &config_path, sys).await
}

fn serve_opts(rest: &[String], config_path: &str, sys: &Sys) -> serve::ServeOpts {
    serve::ServeOpts {
        serve_lock: Some(serve_lock_path(&sys.home)),
        embedded_home: Some(sys.home.clone()),
        config_path: Some(config_path.to_owned()),
        no_worker: crate::args::has(rest, "--no-worker"),
        ..serve::ServeOpts::default()
    }
}

async fn run_bound(
    command: &str,
    rest: &[String],
    cfg: &Config,
    config_path: &str,
    sys: &Sys,
) -> CommandResult {
    match command {
        "install" => install::run_install(Some(cfg), rest, sys),
        "serve" => serve::run_serve(cfg, &serve_opts(rest, config_path, sys)).await,
        "start" | "stop" | "restart" | "status" => {
            crate::daemon::run_daemon_command(cfg, command, config_path, sys).await
        }
        "service" => service::run_service(cfg, rest, config_path, sys).await,
        "ingest" => ingest::run_ingest(cfg, rest).await,
        "backup" => crate::commands::backup::run_backup(cfg, rest, sys).await,
        "doctor" => doctor::run_doctor_cli(cfg, rest, sys).await,
        _ => {
            let mut e = vec![format!("unknown command: {command}")];
            e.extend(usage());
            CommandResult {
                exit_code: 1,
                out: Vec::new(),
                err: e,
                linger: false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn version_flag_prints_the_crate_version() {
        let res = main_fn(&["--version".to_owned()], &Sys::process()).await;
        assert_eq!(res.exit_code, 0);
        assert_eq!(res.out, vec![format!("bfm {}", env!("CARGO_PKG_VERSION"))]);
    }

    #[test]
    fn serve_parses_no_worker() {
        let sys = Sys::process();
        let on = serve_opts(&["--no-worker".to_owned()], "bfm.toml", &sys);
        assert!(on.no_worker);
        assert!(!serve_opts(&[], "bfm.toml", &sys).no_worker);
    }

    #[test]
    fn usage_is_compact_and_single_line() {
        let lines = usage();
        assert!(!lines.iter().any(|l| l.contains("container")));
        assert!(!lines.iter().any(|l| l.contains("postgres")));
        assert!(!lines.iter().any(|l| l.contains("openapi")));
    }
}

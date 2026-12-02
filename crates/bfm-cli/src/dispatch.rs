use std::path::Path;

use bfm_engine::service::config::{Config, load_config_file, read_config_path};

use crate::commands::{doctor, init, install, serve, service, tool, uninstall};
use crate::result::CommandResult;
use crate::sys::Sys;

pub fn usage() -> Vec<String> {
    [
        "usage: superaligned <command> [options]",
        "",
        "  init                  provision local PostgreSQL 18 and write ~/.bfm/bfm.toml (--path, --force, --docker, --database-url)",
        "  serve                 run the server in the foreground",
        "  service <action>      manage launchd/systemd agent (install|uninstall|restart|status)",
        "  connect <harness>     register the Superaligned MCP server with an agent harness",
        "  disconnect <harness>  remove the Superaligned MCP server from an agent harness",
        "  doctor                check config, storage, and MCP registration (--fix)",
        "  recall <prompt>       recall relevant memories for a prompt (--json, --trace)",
        "  graph <action>        apply, search, query, traverse, and read a graph (`graph --help`)",
        "",
        "  --config <path>       config file (default ./bfm.toml, ~/.bfm/bfm.toml)",
        "  --version             print superaligned version",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect()
}

const BOUND: [&str; 7] = [
    "connect",
    "disconnect",
    "install",
    "uninstall",
    "serve",
    "service",
    "doctor",
];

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
        return CommandResult::ok(vec![format!("superaligned {}", env!("CARGO_PKG_VERSION"))]);
    }
    if command == "init" {
        return init::run_init(&argv[1..], sys).await;
    }
    if !BOUND.contains(&command)
        && let Some(res) = tool::run(argv, sys).await
    {
        return res;
    }
    let rest: Vec<String> = argv[1..].to_vec();
    if command == "disconnect" || command == "uninstall" {
        return uninstall::run_uninstall(&rest, sys);
    }
    let explicit = argv.iter().any(|a| a == "--config");
    let config_path = match read_config_path(argv, &sys.cwd, &sys.home) {
        Ok(p) => p,
        Err(err) => return CommandResult::fail(vec![err.text().to_owned()]),
    };
    if !explicit && !resolved(&sys.cwd, &config_path).exists() {
        if command == "connect" || command == "install" {
            return install::run_install(None, &rest, sys);
        }
        if command == "doctor" {
            return doctor::run_harness_doctor(sys);
        }
    }
    let cfg = match load_config_file(&config_path, &sys.env, true) {
        Ok(c) => c,
        Err(err) => {
            let mut e = vec![err.text().to_owned()];
            if !explicit {
                e.push("Run `superaligned init`, or pass --config <path>.".to_owned());
            }
            return CommandResult::fail(e);
        }
    };
    run_bound(command, &rest, &cfg, &config_path, sys).await
}

async fn run_bound(
    command: &str,
    rest: &[String],
    cfg: &Config,
    config_path: &str,
    sys: &Sys,
) -> CommandResult {
    match command {
        "connect" | "install" => install::run_install(Some(cfg), rest, sys),
        "disconnect" | "uninstall" => uninstall::run_uninstall(rest, sys),
        "serve" => serve::run_serve(cfg, &sys.home).await,
        "service" => service::run_service(cfg, rest, config_path, sys).await,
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
        assert_eq!(
            res.out,
            vec![format!("superaligned {}", env!("CARGO_PKG_VERSION"))]
        );
    }

    #[test]
    fn usage_shows_public_commands_and_hides_internal_plumbing() {
        let text = usage().join("\n");
        assert!(text.contains("  connect <harness>"), "{text}");
        assert!(text.contains("  disconnect <harness>"), "{text}");
        assert!(text.contains("  recall <prompt>"), "{text}");
        assert!(text.contains("  graph <action>"), "{text}");
        assert!(!text.contains("mcp-bridge"), "{text}");
        assert!(!text.contains("  tools "), "{text}");
    }
}

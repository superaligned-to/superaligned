use std::path::Path;

use bfm_engine::service::config::{Config, load_config_file, read_config_path};

use crate::args::{has, strip_config};
use crate::commands::{
    doctor, hook, import, init, install, mcp, serve, service, tool, uninstall, update, worker,
};
use crate::result::CommandResult;
use crate::sys::Sys;

pub fn usage() -> Vec<String> {
    [
        "usage: superaligned <command> [options]",
        "",
        "  init                  set up local storage and config",
        "  serve                 run the local server",
        "  service <action>      manage the background service",
        "  worker <action>       manage and inspect the memory worker",
        "  import <source>       import memories and sessions",
        "  connect <harness>     connect agent harnesses",
        "  disconnect <harness>  disconnect agent harnesses",
        "  doctor                check local setup",
        "  update                update superaligned to the latest release",
        "  recall <prompt>       recall memories for a prompt",
        "  graph <action>        manage and query knowledge graphs",
        "",
        "  --config <path>       config file path",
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
    let (explicit_config, stripped) = match strip_config(argv) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let Some(command) = stripped.first().map(String::as_str) else {
        return CommandResult {
            exit_code: 1,
            out: usage(),
            err: Vec::new(),
        };
    };
    if command == "--help" || command == "-h" {
        return CommandResult::ok(usage());
    }
    if command == "--version" {
        return CommandResult::ok(vec![format!("superaligned {}", env!("CARGO_PKG_VERSION"))]);
    }
    let rest = &stripped[1..];
    if command == "init" {
        return init::run_init(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "update" {
        return update::run_update(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "hook" {
        return hook::run_hook(rest, sys).await;
    }
    if command == "mcp" {
        return mcp::run_mcp(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "worker" {
        return worker::run_worker(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "import" {
        return import::run_import(rest, explicit_config.as_deref(), sys).await;
    }
    if !BOUND.contains(&command)
        && let Some(res) = tool::run(&stripped, explicit_config.as_deref(), sys).await
    {
        return res;
    }
    if command == "disconnect" || command == "uninstall" {
        return uninstall::run_uninstall(rest, sys);
    }
    if (command == "connect" || command == "install")
        && (rest.is_empty() || has(rest, "--help") || has(rest, "-h"))
    {
        return install::run_install(None, rest, sys);
    }
    if command == "serve"
        && let Some(early) = serve::check_args(rest)
    {
        return early;
    }
    if command == "service"
        && let Some(early) = service::check_args(rest)
    {
        return early;
    }
    if command == "doctor"
        && let Some(early) = doctor::check_args(rest)
    {
        return early;
    }
    let explicit = explicit_config.is_some();
    let config_path = match explicit_config {
        Some(p) => p,
        None => match read_config_path(&[], &sys.cwd, &sys.home) {
            Ok(p) => p,
            Err(err) => return CommandResult::fail(vec![err.text().to_owned()]),
        },
    };
    if !explicit && !resolved(&sys.cwd, &config_path).exists() {
        if command == "connect" || command == "install" {
            return install::run_install(None, rest, sys);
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
    run_bound(command, rest, &cfg, &config_path, sys).await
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
        "serve" => serve::run_serve(cfg, rest, &sys.home).await,
        "service" => service::run_service(cfg, rest, config_path, sys).await,
        "doctor" => doctor::run_doctor_cli(cfg, rest, sys).await,
        _ => {
            let mut e = vec![format!("unknown command: {command}")];
            e.extend(usage());
            CommandResult {
                exit_code: 1,
                out: Vec::new(),
                err: e,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::strs;

    fn temp_sys(tag: &str) -> Sys {
        let dir = std::env::temp_dir().join(format!(
            "sa-dispatch-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let h = dir.to_string_lossy().into_owned();
        Sys {
            home: h.clone(),
            cwd: h,
            env: bfm_engine::core::compat::Env::new(),
        }
    }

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
        assert!(text.contains("  init                  set up local storage and config"));
        assert!(text.contains("  serve                 run the local server"));
        assert!(text.contains("  service <action>      manage the background service"));
        assert!(text.contains("  worker <action>       manage and inspect the memory worker"));
        assert!(text.contains("  import <source>       import memories and sessions"));
        assert!(text.contains("  connect <harness>     connect agent harnesses"));
        assert!(text.contains("  disconnect <harness>  disconnect agent harnesses"));
        assert!(text.contains("  doctor                check local setup"));
        assert!(text.contains("  update                update superaligned to the latest release"));
        assert!(text.contains("  recall <prompt>       recall memories for a prompt"));
        assert!(text.contains("  graph <action>        manage and query knowledge graphs"));
        assert!(!text.contains("mcp-bridge"), "{text}");
        assert!(!text.contains("  tools "), "{text}");
    }

    #[tokio::test]
    async fn unified_config_flag_works_before_or_after_command_and_help_needs_no_config() {
        let sys = temp_sys("cfg");
        let target = format!("{}/custom.toml", sys.home);

        let init = main_fn(
            &strs(&[
                "--config",
                &target,
                "init",
                "--database-url",
                "postgres://u@127.0.0.1:5432/bfm",
            ]),
            &sys,
        )
        .await;
        assert_eq!(init.exit_code, 0, "{:?}", init.err);
        assert!(Path::new(&target).exists());

        let connect = main_fn(
            &strs(&["connect", "cursor", &format!("--config={target}")]),
            &sys,
        )
        .await;
        assert_eq!(connect.exit_code, 0, "{:?}", connect.err);
        assert!(Path::new(&format!("{}/.cursor/mcp.json", sys.home)).exists());

        for cmd in [
            &["serve", "--help"][..],
            &["doctor", "--help"],
            &["service", "--help"],
            &["connect", "--help"],
            &["disconnect", "--help"],
            &["init", "--help"],
            &["update", "--help"],
            &["hook", "--help"],
            &["mcp", "--help"],
            &["worker", "--help"],
            &["worker", "status", "--help"],
            &["worker", "setup", "--help"],
            &["worker", "check", "--help"],
            &["worker", "logs", "--help"],
            &["worker", "retry", "--help"],
            &["import", "--help"],
        ] {
            let res = main_fn(&strs(cmd), &sys).await;
            assert_eq!(res.exit_code, 0, "{cmd:?}: {:?}", res.err);
        }

        for bad in [
            &["serve", "--bogus"][..],
            &["doctor", "--bogus"],
            &["service", "status", "--bogus"],
            &["init", "--path", &target],
            &["update", "--bogus"],
            &["worker", "status", "--bogus"],
            &["worker", "setup", "--bogus"],
            &["import", "openclaw", "--bogus"],
            &["mcp", "--bogus"],
        ] {
            let res = main_fn(&strs(bad), &sys).await;
            assert_eq!(res.exit_code, 1, "{bad:?}");
            assert!(
                res.err[0].contains("unknown flag:"),
                "{bad:?}: {:?}",
                res.err
            );
        }

        let _ = std::fs::remove_dir_all(&sys.home);
    }
}

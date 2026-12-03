use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};

use bfm_engine::core::compat::{Env, env_value};
use bfm_engine::service::config::load_config_file;
use rprompts::{
    LiveTerminal, LogOptions, MessageOptions, OptionItem, PromptError, Style, TerminalIo, cancel,
    confirm, intro_to, log, multiselect, outro, select, spinner, text,
};

use crate::commands::{init, install, service};
use crate::harness::detect::{HarnessStatus, display_name, path_with, status_all};
use crate::install_paths::default_url;
use crate::platform;
use crate::private_file::write_private;
use crate::result::CommandResult;
use crate::sys::Sys;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StorageChoice {
    Keep,
    LocalPg,
    Docker,
    ExistingUrl(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WizardPlan {
    pub storage: StorageChoice,
    pub install_service: bool,
    pub harnesses: Vec<&'static str>,
}

pub fn is_interactive(env: &Env) -> bool {
    if !io::stdout().is_terminal() {
        return false;
    }
    if env
        .get("CI")
        .is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
    {
        return false;
    }
    if env.get("SUPERALIGNED_NO_PROMPT").is_some_and(|v| v == "1")
        || env.get("BFM_NO_PROMPT").is_some_and(|v| v == "1")
    {
        return false;
    }
    #[cfg(unix)]
    {
        if io::stdin().is_terminal() {
            std::fs::File::open("/dev/fd/0")
                .or_else(|_| std::fs::File::open("/dev/tty"))
                .is_ok()
        } else {
            std::fs::File::open("/dev/tty").is_ok()
        }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn validate_pg_url(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.starts_with("postgres://") || trimmed.starts_with("postgresql://") {
        url::Url::parse(trimmed)
            .map(|_| ())
            .map_err(|e| format!("invalid URL: {e}"))
    } else {
        Err("must start with postgres:// or postgresql://".to_owned())
    }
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

fn detect_harnesses(sys: &Sys) -> Vec<HarnessStatus> {
    let cur = env_value(&sys.env, "PATH").unwrap_or_default();
    let path = path_with(&cur, platform::EXTRA_BIN_DIRS);
    let apps = app_dirs(&sys.home);
    let mut list = status_all(&sys.home, &sys.env, &apps, &path, false);
    list.sort_by_key(|h| (!h.found, !h.registered));
    list
}

pub fn prompt_plan<IO: TerminalIo + ?Sized>(
    io: &mut IO,
    target: &str,
    config_exists: bool,
    harnesses: &[HarnessStatus],
) -> Result<WizardPlan, PromptError> {
    let badge = rprompts::ansi::paint(&[Style::BgCyan, Style::Black], " Superaligned ", io.color());
    intro_to(io, badge, MessageOptions::new())?;

    let reconfigure = if config_exists {
        log::warn_to(
            io,
            format!("Found existing config at {target}"),
            &LogOptions::new(),
        )?;
        select("How should setup handle the existing config?")
            .option(
                OptionItem::new(false, "Keep existing config")
                    .hint("skip storage setup, configure service & agents"),
            )
            .option(OptionItem::new(true, "Reconfigure storage").hint("overwrite config file"))
            .interact_with(io)?
    } else {
        true
    };

    let storage = if !reconfigure {
        StorageChoice::Keep
    } else {
        let choice = select("Where should memories live?")
            .option(
                OptionItem::new(0u8, "Local PostgreSQL 18")
                    .hint("Docker-free, managed in ~/.superaligned (recommended)"),
            )
            .option(
                OptionItem::new(1u8, "Docker container")
                    .hint("postgres:18-alpine on 127.0.0.1:54329"),
            )
            .option(
                OptionItem::new(2u8, "Existing PostgreSQL URL")
                    .hint("connect to a PostgreSQL 18 server you already run"),
            )
            .interact_with(io)?;
        match choice {
            0 => StorageChoice::LocalPg,
            1 => StorageChoice::Docker,
            _ => {
                let url = text("PostgreSQL connection URL")
                    .placeholder("postgres://user:pass@127.0.0.1:5432/bfm")
                    .validate(validate_pg_url)
                    .interact_with(io)?;
                StorageChoice::ExistingUrl(url.trim().to_owned())
            }
        }
    };

    let svc_title = if cfg!(target_os = "macos") {
        "Run Superaligned automatically in the background? (launchd)"
    } else {
        "Run Superaligned automatically in the background? (systemd)"
    };
    let install_service = confirm(svc_title).initial_value(true).interact_with(io)?;

    let mut initial_harnesses = Vec::new();
    let mut agent_options = Vec::with_capacity(harnesses.len());
    for h in harnesses {
        let hint = match (h.found, h.registered) {
            (true, true) => "detected, connected",
            (true, false) => "detected",
            (false, true) => "connected",
            (false, false) => "not detected",
        };
        if h.found || h.registered {
            initial_harnesses.push(h.id);
        }
        agent_options.push(OptionItem::new(h.id, h.name).hint(hint));
    }
    let chosen_harnesses = multiselect("Which agents should connect to Superaligned?")
        .options(agent_options)
        .initial_values(initial_harnesses)
        .required(false)
        .interact_with(io)?;

    Ok(WizardPlan {
        storage,
        install_service,
        harnesses: chosen_harnesses,
    })
}

fn silent_exit(code: u32) -> CommandResult {
    CommandResult {
        exit_code: code,
        out: Vec::new(),
        err: Vec::new(),
    }
}

#[cfg(unix)]
pub async fn run_interactive(target: &str, sys: &Sys) -> CommandResult {
    let harnesses = detect_harnesses(sys);
    let config_exists = Path::new(target).exists();

    let plan = {
        let mut term = match LiveTerminal::enter() {
            Ok(t) => t,
            Err(PromptError::Io(e)) => return CommandResult::fail(vec![e.to_string()]),
            Err(PromptError::Cancelled) => {
                return CommandResult::fail(vec!["cancelled".to_owned()]);
            }
        };
        match prompt_plan(&mut term, target, config_exists, &harnesses) {
            Ok(p) => p,
            Err(PromptError::Cancelled) => {
                drop(term);
                let _ = cancel("Setup cancelled.");
                return silent_exit(130);
            }
            Err(PromptError::Io(e)) => {
                drop(term);
                let _ = log::error(e.to_string());
                let _ = cancel("Setup failed.");
                return silent_exit(1);
            }
        }
    };

    let target_path = Path::new(target);
    if let Some(parent) = target_path.parent()
        && !parent.as_os_str().is_empty()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        let _ = log::error(format!("Could not create {}: {e}", parent.display()));
        let _ = cancel("Setup failed.");
        return silent_exit(1);
    }

    match &plan.storage {
        StorageChoice::Keep => {
            let _ = log::step(format!("Keeping existing config at {target}"));
        }
        StorageChoice::LocalPg => {
            let mut s = spinner();
            s.start("Provisioning local PostgreSQL 18");
            let mut logs = Vec::new();
            let res = init::plain_pg_local_db(&sys.home, &mut logs).await;
            match res {
                Ok(dsn) => {
                    let body = init::render_config(&dsn);
                    if let Err(e) = write_private(target, &body) {
                        s.error(format!("Could not write {target}: {e}"));
                        let _ = cancel("Setup failed.");
                        return silent_exit(1);
                    }
                    s.stop(format!("PostgreSQL 18 ready, wrote {target} (mode 600)"));
                }
                Err(e) => {
                    s.error(e);
                    let _ = cancel(
                        "Setup failed. Re-run `superaligned init` to choose Docker or an existing URL.",
                    );
                    return silent_exit(1);
                }
            }
        }
        StorageChoice::Docker => {
            let mut s = spinner();
            s.start("Starting Docker PostgreSQL 18 container");
            let mut logs = Vec::new();
            let res = init::docker_local_db(&sys.home, &mut logs).await;
            match res {
                Ok(dsn) => {
                    let body = init::render_config(&dsn);
                    if let Err(e) = write_private(target, &body) {
                        s.error(format!("Could not write {target}: {e}"));
                        let _ = cancel("Setup failed.");
                        return silent_exit(1);
                    }
                    s.stop(format!(
                        "Docker PostgreSQL 18 ready, wrote {target} (mode 600)"
                    ));
                }
                Err(e) => {
                    s.error(e);
                    let _ = cancel("Setup failed.");
                    return silent_exit(1);
                }
            }
        }
        StorageChoice::ExistingUrl(dsn) => {
            let body = init::render_config(dsn);
            if let Err(e) = write_private(target, &body) {
                let _ = log::error(format!("Could not write {target}: {e}"));
                let _ = cancel("Setup failed.");
                return silent_exit(1);
            }
            let _ = log::step(format!("Saved PostgreSQL URL, wrote {target} (mode 600)"));
        }
    }

    let cfg = match load_config_file(target, &sys.env, true) {
        Ok(c) => c,
        Err(e) => {
            let _ = log::error(format!("Could not load {target}: {}", e.text()));
            let _ = cancel("Setup failed.");
            return silent_exit(1);
        }
    };
    let listen_port = u16::try_from(cfg.listen_port).unwrap_or(init::DEFAULT_LISTEN_PORT);
    if let Ok(Some(wp)) = init::ensure_worker_config(&sys.home, listen_port, false) {
        let _ = log::step(format!("Wrote {wp} (mode 600)"));
    }
    let base_url = default_url(&cfg);

    let mut service_running = false;
    if plan.install_service {
        let mut s = spinner();
        s.start("Starting Superaligned background service");
        let install_arg = vec!["install".to_owned()];
        let svc = service::run_service(&cfg, &install_arg, target, sys).await;
        if svc.exit_code == 0 {
            service_running = true;
            s.stop(format!("Background service listening on {base_url}"));
        } else {
            let msg = if svc.err.is_empty() {
                svc.out.join("; ")
            } else {
                svc.err.join("; ")
            };
            s.clear();
            let _ = log::warn(format!("Background service not started: {msg}"));
        }
    }

    if !plan.harnesses.is_empty() {
        let mut connected = Vec::new();
        for &id in &plan.harnesses {
            let args = vec![id.to_owned(), "--url".to_owned(), base_url.clone()];
            let r = install::run_install(Some(&cfg), &args, sys);
            let label = display_name(id).unwrap_or(id);
            if r.exit_code == 0 {
                connected.push(label);
            } else {
                let _ = log::warn(format!("Could not connect {label}: {}", r.err.join("; ")));
            }
        }
        if !connected.is_empty() {
            let _ = log::step(format!("Connected {}", connected.join(", ")));
        }
    }

    if service_running {
        let _ = outro("Setup complete. Try: superaligned recall \"what are we working on?\"");
    } else {
        let _ = outro("Setup complete. Start the server with: superaligned serve");
    }
    CommandResult::ok(Vec::new())
}

#[cfg(not(unix))]
pub async fn run_interactive(_target: &str, _sys: &Sys) -> CommandResult {
    CommandResult::fail(vec![
        "interactive setup requires a Unix TTY; pass --yes, --docker, or --database-url".to_owned(),
    ])
}

#[cfg(test)]
mod tests {
    use rprompts::TestIo;

    use super::*;

    fn sample_harnesses() -> Vec<HarnessStatus> {
        vec![
            HarnessStatus {
                id: "claude-code",
                name: "Claude Code",
                found: true,
                version: None,
                registered: false,
                config_path: "/h/.claude.json".to_owned(),
            },
            HarnessStatus {
                id: "codex",
                name: "Codex",
                found: false,
                version: None,
                registered: false,
                config_path: "/h/.codex/config.toml".to_owned(),
            },
        ]
    }

    #[test]
    fn fresh_wizard_defaults_to_local_pg_service_and_detected_agents() {
        let mut io = TestIo::new(b"\r\r\r".to_vec());
        let plan = prompt_plan(
            &mut io,
            "/h/.superaligned/bfm.toml",
            false,
            &sample_harnesses(),
        )
        .ok();
        assert_eq!(
            plan,
            Some(WizardPlan {
                storage: StorageChoice::LocalPg,
                install_service: true,
                harnesses: vec!["claude-code"],
            })
        );
        let rendered = io.plain_output();
        assert!(rendered.contains("┌   Superaligned "), "{rendered}");
        assert!(rendered.contains("Local PostgreSQL 18"), "{rendered}");
        assert!(rendered.contains("Claude Code"), "{rendered}");
    }

    #[test]
    fn existing_config_can_be_kept_and_custom_agents_picked() {
        let mut io = TestIo::new(b"\rn\r\x1b[B \r".to_vec());
        let plan = prompt_plan(
            &mut io,
            "/h/.superaligned/bfm.toml",
            true,
            &sample_harnesses(),
        )
        .ok();
        assert_eq!(
            plan,
            Some(WizardPlan {
                storage: StorageChoice::Keep,
                install_service: false,
                harnesses: vec!["claude-code", "codex"],
            })
        );
    }

    #[test]
    fn existing_postgres_url_prompt_validates_scheme() {
        let mut io = TestIo::new(
            b"\x1b[B\x1b[B\rbad\r\x7f\x7f\x7fpostgres://u@127.0.0.1:5432/bfm\r\ra\r".to_vec(),
        );
        let plan = prompt_plan(
            &mut io,
            "/h/.superaligned/bfm.toml",
            false,
            &sample_harnesses(),
        )
        .ok();
        assert_eq!(
            plan,
            Some(WizardPlan {
                storage: StorageChoice::ExistingUrl("postgres://u@127.0.0.1:5432/bfm".to_owned()),
                install_service: true,
                harnesses: vec!["claude-code", "codex"],
            })
        );
        assert!(
            io.plain_output()
                .contains("must start with postgres:// or postgresql://")
        );
    }

    #[test]
    fn ctrl_c_cancels_wizard_cleanly() {
        let mut io = TestIo::new(b"\x03".to_vec());
        let res = prompt_plan(
            &mut io,
            "/h/.superaligned/bfm.toml",
            false,
            &sample_harnesses(),
        );
        assert!(rprompts::is_cancel(&res));
    }
}
